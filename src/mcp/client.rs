//! A stdio MCP client: JSON-RPC 2.0, one message per line (spec 2025-06-18,
//! "Transports" and "Lifecycle").
//!
//! TOY VERSION, on purpose. This client has one request in flight at a time:
//! `request` writes a line, then reads lines until the matching response
//! arrives. Production clients (Codex's `rmcp-client`, built on the `rmcp`
//! crate) run a reader task that routes each response to its caller by id,
//! because a server may send notifications or requests at any moment and
//! several tool calls may be running at once. We defer that until something
//! needs two calls at once (subagents, checkpoint 5).
//!
//! Also deferred: shutdown (the spec says close stdin, wait, SIGTERM,
//! SIGKILL; we only `kill_on_drop`), reading the server's stderr, and
//! answering server-initiated requests such as `ping`.

use std::fmt;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

/// The one protocol version we speak. If the server answers with another, the
/// spec says the client SHOULD disconnect, and we do.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// The spec says every request SHOULD have a timeout. Without one, a hung
/// server hangs the whole agent.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// A tool call can legitimately run for a while (a build, a page load), so it
/// gets longer than the handshake and the listing. Codex also keeps these
/// separate. 120s is our guess, not a number taken from a source.
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Guards against a server that returns `nextCursor` forever.
const MAX_LIST_PAGES: usize = 100;

#[derive(Debug)]
pub enum McpError {
    Io(std::io::Error),
    /// The server closed its stdout.
    Closed,
    /// A line that is not JSON, or JSON that is not the message we expected.
    Protocol(String),
    /// The server answered with a JSON-RPC `error` object.
    Rpc {
        code: i64,
        message: String,
    },
    Timeout(String),
    /// The caller's token fired while the request was in flight.
    Cancelled,
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "MCP I/O error: {e}"),
            Self::Closed => write!(f, "MCP server closed the connection"),
            Self::Protocol(m) => write!(f, "MCP protocol error: {m}"),
            Self::Rpc { code, message } => write!(f, "MCP server error {code}: {message}"),
            Self::Timeout(method) => write!(f, "MCP request \"{method}\" timed out"),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for McpError {}

impl From<std::io::Error> for McpError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// A tool as the server describes it. Everything here is untrusted text: the
/// description is prompt surface and the schema is whatever the server says.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    /// A raw JSON Schema. Unlike our own tools there is no Rust type behind it.
    pub input_schema: Value,
}

/// What `tools/call` returned, reduced to what the model can be shown today.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolResult {
    /// Text blocks joined, plus a one-line note for any block we could not
    /// show. The model must know its view is partial.
    pub text: String,
    /// The tool ran and reported a failure (`isError: true`). A protocol-level
    /// failure is `McpError::Rpc` instead; the model should treat both as a
    /// failed call, but they mean different things to a person debugging.
    pub is_error: bool,
}

#[derive(Deserialize)]
struct RawTool {
    name: String,
    description: Option<String>,
    #[serde(rename = "inputSchema")]
    input_schema: Option<Value>,
}

#[derive(Deserialize)]
struct ListResult {
    tools: Vec<RawTool>,
    #[serde(rename = "nextCursor")]
    next_cursor: Option<String>,
}

/// Generic over the byte streams so tests can use an in-memory pipe instead of
/// a child process: the same idea as injecting a fake provider into the loop.
pub struct McpClient<R, W> {
    lines: Lines<BufReader<R>>,
    writer: W,
    next_id: u64,
    timeout: Duration,
    call_timeout: Duration,
    /// Set by `initialize`. The spec says to use only negotiated capabilities.
    server_has_tools: bool,
    /// Held so `kill_on_drop` fires when the client is dropped.
    _child: Option<Child>,
}

impl McpClient<ChildStdout, ChildStdin> {
    /// Starts `program` and talks to it over its stdin and stdout.
    pub fn spawn(
        program: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> Result<Self, McpError> {
        let mut command = Command::new(program);
        command
            .args(args)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            // Toy: discarded. A pipe nobody reads fills up and blocks the child.
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().ok_or(McpError::Closed)?;
        let stdout = child.stdout.take().ok_or(McpError::Closed)?;
        Ok(Self::from_streams(stdout, stdin, Some(child)))
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> McpClient<R, W> {
    pub fn from_streams(reader: R, writer: W, child: Option<Child>) -> Self {
        Self {
            lines: BufReader::new(reader).lines(),
            writer,
            next_id: 1,
            timeout: DEFAULT_TIMEOUT,
            call_timeout: DEFAULT_CALL_TIMEOUT,
            server_has_tools: false,
            _child: child,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// The handshake: `initialize`, check the version, then the `initialized`
    /// notification. Nothing else may be sent before it completes.
    pub async fn initialize(&mut self) -> Result<(), McpError> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    // We offer nothing: no roots, no sampling, no elicitation.
                    // A server must not send requests for what we did not declare.
                    "capabilities": {},
                    "clientInfo": { "name": "forge", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await?;
        let version = result.get("protocolVersion").and_then(Value::as_str);
        if version != Some(PROTOCOL_VERSION) {
            return Err(McpError::Protocol(format!(
                "server speaks protocol version {version:?}, we speak {PROTOCOL_VERSION}"
            )));
        }
        self.server_has_tools = result.pointer("/capabilities/tools").is_some();
        self.notify("notifications/initialized", json!({})).await
    }

    /// Every page of `tools/list`.
    pub async fn list_tools(&mut self) -> Result<Vec<McpTool>, McpError> {
        if !self.server_has_tools {
            return Err(McpError::Protocol(
                "server did not declare the tools capability".into(),
            ));
        }
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.request("tools/list", params).await?;
            let page: ListResult = serde_json::from_value(result)
                .map_err(|e| McpError::Protocol(format!("bad tools/list result: {e}")))?;
            tools.extend(page.tools.into_iter().map(|t| {
                McpTool {
                    name: t.name,
                    description: t.description.unwrap_or_default(),
                    input_schema: t
                        .input_schema
                        .unwrap_or_else(|| json!({ "type": "object" })),
                }
            }));
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(tools),
            }
        }
        Err(McpError::Protocol(format!(
            "tools/list still had a next page after {MAX_LIST_PAGES} pages"
        )))
    }

    /// Runs one tool. `Err` means the exchange itself failed (timeout, closed
    /// pipe, a JSON-RPC error such as an unknown tool). `Ok` with `is_error`
    /// means the tool ran and said it failed.
    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
        cancel: &CancellationToken,
    ) -> Result<McpToolResult, McpError> {
        if !self.server_has_tools {
            return Err(McpError::Protocol(
                "server did not declare the tools capability".into(),
            ));
        }
        let result = self
            .request_with_timeout(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
                self.call_timeout,
                Some(cancel),
            )
            .await?;
        Ok(parse_tool_result(&result))
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        self.request_with_timeout(method, params, self.timeout, None)
            .await
    }

    async fn request_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        let waiting = async {
            tokio::time::timeout(timeout, self.read_response(id))
                .await
                .map_err(|_elapsed| McpError::Timeout(method.to_owned()))
        };
        let waited = match cancel {
            Some(token) => tokio::select! {
                r = waiting => r,
                () = token.cancelled() => Err(McpError::Cancelled),
            },
            None => waiting.await,
        };
        match waited {
            Ok(outcome) => outcome,
            Err(stop) => {
                // Spec: on timeout or cancel, tell the server and stop waiting.
                // The one request that must never be cancelled is `initialize`.
                if method != "initialize" {
                    let reason = if matches!(stop, McpError::Cancelled) {
                        "cancelled by the caller"
                    } else {
                        "timed out"
                    };
                    let _ = self
                        .notify(
                            "notifications/cancelled",
                            json!({ "requestId": id, "reason": reason }),
                        )
                        .await;
                }
                Err(stop)
            }
        }
    }

    /// Reads lines until the response with this id. Cancel-safe: if the timeout
    /// drops this future, `next_line` has not consumed a partial line.
    async fn read_response(&mut self, id: u64) -> Result<Value, McpError> {
        loop {
            let line = self.lines.next_line().await?.ok_or(McpError::Closed)?;
            let message: Value = serde_json::from_str(&line)
                .map_err(|e| McpError::Protocol(format!("not JSON ({e}): {line}")))?;
            // A message with a `method` is a notification or a request *from*
            // the server, never a response to us, even if its id equals ours.
            if message.get("method").is_some() || message.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(McpError::Rpc {
                    code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                });
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| McpError::Protocol("response has neither result nor error".into()));
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), McpError> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    async fn send(&mut self, message: &Value) -> Result<(), McpError> {
        // `to_string` is compact and escapes newlines inside strings, so one
        // message is always one line, which is what the transport requires.
        let mut line = message.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await?;
        self.writer.flush().await?;
        Ok(())
    }
}

/// The server's `content` array is untrusted. Text blocks are kept; any other
/// kind (image, audio, resource) is counted and named in a note, because we
/// cannot pass it to the model yet and silence would look like "no output".
fn parse_tool_result(result: &Value) -> McpToolResult {
    let mut texts: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for block in result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match (block.get("type").and_then(Value::as_str), block.get("text")) {
            (Some("text"), Some(Value::String(text))) => texts.push(text.clone()),
            (kind, _) => skipped.push(kind.unwrap_or("unknown").to_owned()),
        }
    }
    // The spec says a tool with structured output SHOULD also send it as text.
    // If one did not, the structured value is better than nothing.
    if texts.is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        texts.push(structured.to_string());
    }
    if !skipped.is_empty() {
        texts.push(format!(
            "[{} content block(s) not shown ({}): only text is supported so far]",
            skipped.len(),
            skipped.join(", ")
        ));
    }
    McpToolResult {
        text: texts.join("\n"),
        is_error: result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf, split};

    type Client = McpClient<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>;

    /// A scripted server on the other end of an in-memory pipe. Returns the
    /// client and a handle that yields the server's view of the conversation:
    /// `<-` is a line it received, `->` a line it sent.
    fn fake_server(silent_after_init: bool) -> (Client, tokio::task::JoinHandle<Vec<String>>) {
        let (client_end, server_end) = tokio::io::duplex(8192);
        let (cr, cw) = split(client_end);
        let (sr, mut sw) = split(server_end);
        let handle = tokio::spawn(async move {
            let mut trace = Vec::new();
            let mut lines = BufReader::new(sr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                trace.push(format!("<- {line}"));
                let msg: Value = serde_json::from_str(&line).unwrap();
                let (Some(method), id) = (msg["method"].as_str(), msg.get("id")) else {
                    continue;
                };
                let mut replies: Vec<Value> = Vec::new();
                match (method, msg.get("params").and_then(|p| p.get("cursor"))) {
                    ("initialize", _) => replies.push(json!({"jsonrpc":"2.0","id":id,"result":{
                        "protocolVersion": PROTOCOL_VERSION,
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {"name": "fake", "version": "0"}}})),
                    ("tools/call", _) => {
                        let name = msg["params"]["name"].as_str().unwrap_or("");
                        replies.push(match name {
                            "echo" => json!({"jsonrpc":"2.0","id":id,"result":{"content":[
                                {"type":"text","text": msg["params"]["arguments"]["q"].clone()}]}}),
                            "boom" => json!({"jsonrpc":"2.0","id":id,"result":{
                                "isError": true,
                                "content":[{"type":"text","text":"rate limited"}]}}),
                            "pic" => json!({"jsonrpc":"2.0","id":id,"result":{"content":[
                                {"type":"text","text":"here"},
                                {"type":"image","data":"AAAA","mimeType":"image/png"}]}}),
                            // Never answers: for the cancellation test.
                            "hang" => continue,
                            _ => json!({"jsonrpc":"2.0","id":id,"error":{
                                "code":-32602,"message":"Unknown tool: nope"}}),
                        });
                    }
                    ("tools/list", _) if silent_after_init => continue,
                    // A notification arrives *before* the response: the client must skip it.
                    ("tools/list", None) => {
                        replies.push(json!({"jsonrpc":"2.0","method":"notifications/message","params":{"data":"hi"}}));
                        replies.push(json!({"jsonrpc":"2.0","id":id,"result":{
                            "tools": [{"name":"search","description":"find","inputSchema":{"type":"object","properties":{"q":{"type":"string"}}}}],
                            "nextCursor": "page2"}}));
                    }
                    ("tools/list", Some(_)) => replies
                        .push(json!({"jsonrpc":"2.0","id":id,"result":{
                        "tools": [{"name":"fetch"}]}})),
                    _ => {}
                }
                for reply in replies {
                    let text = reply.to_string();
                    trace.push(format!("-> {text}"));
                    sw.write_all(format!("{text}\n").as_bytes()).await.unwrap();
                }
            }
            trace
        });
        (McpClient::from_streams(cr, cw, None), handle)
    }

    #[tokio::test]
    async fn handshake_then_two_pages_of_tools() {
        let (mut client, server) = fake_server(false);
        client.initialize().await.unwrap();
        let tools = client.list_tools().await.unwrap();
        drop(client); // closes the pipe, which ends the fake server's loop
        let trace = server.await.unwrap();
        for line in &trace {
            println!("{line}");
        }

        let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["search", "fetch"]);
        // A tool with no description or schema still gets usable defaults.
        assert_eq!(tools[1].description, "");
        assert_eq!(tools[1].input_schema, json!({"type": "object"}));

        // The order is the point: initialize, its response, `initialized`,
        // and only then tools/list.
        let received: Vec<_> = trace
            .iter()
            .filter(|l| l.starts_with("<-"))
            .map(|l| {
                let v: Value = serde_json::from_str(&l[3..]).unwrap();
                v["method"].as_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(
            received,
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/list"
            ]
        );
    }

    #[tokio::test]
    async fn a_silent_server_times_out_and_is_told_to_cancel() {
        let (client, server) = fake_server(true);
        let mut client = client.with_timeout(Duration::from_millis(100));
        client.initialize().await.unwrap();
        let err = client.list_tools().await.unwrap_err();
        assert!(
            matches!(err, McpError::Timeout(ref m) if m == "tools/list"),
            "{err}"
        );
        drop(client);
        let trace = server.await.unwrap();
        for line in &trace {
            println!("{line}");
        }
        let last = trace.last().unwrap();
        assert!(last.contains("notifications/cancelled") && last.contains("\"requestId\":2"));
    }

    #[tokio::test]
    async fn call_tool_returns_text_and_the_three_kinds_of_failure() {
        let (mut client, server) = fake_server(false);
        client.initialize().await.unwrap();

        let ok = client
            .call_tool("echo", json!({"q": "hello"}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            ok,
            McpToolResult {
                text: "hello".into(),
                is_error: false
            }
        );

        // The tool ran and said it failed: Ok, with the flag set.
        let failed = client
            .call_tool("boom", json!({}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            failed,
            McpToolResult {
                text: "rate limited".into(),
                is_error: true
            }
        );

        // An image cannot be shown yet. The model is told, not left guessing.
        let mixed = client
            .call_tool("pic", json!({}), &CancellationToken::new())
            .await
            .unwrap();
        assert!(!mixed.is_error);
        assert_eq!(
            mixed.text,
            "here\n[1 content block(s) not shown (image): only text is supported so far]"
        );

        // The exchange failed: Err, not a tool result.
        let err = client
            .call_tool("nope", json!({}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, McpError::Rpc { code: -32602, .. }), "{err}");

        drop(client);
        for line in server.await.unwrap() {
            println!("{line}");
        }
    }

    #[tokio::test]
    async fn cancelling_a_call_tells_the_server_and_returns_at_once() {
        let (mut client, server) = fake_server(false);
        client.initialize().await.unwrap();
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            trigger.cancel();
        });
        let started = std::time::Instant::now();
        let err = client
            .call_tool("hang", json!({}), &cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, McpError::Cancelled), "{err}");
        // Well under the 120s call timeout: the token, not the clock, ended it.
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(client);
        let trace = server.await.unwrap();
        let last = trace.last().unwrap();
        assert!(last.contains("notifications/cancelled") && last.contains("\"requestId\":2"));
    }

    #[tokio::test]
    async fn call_tool_before_initialize_is_refused_without_sending_anything() {
        let (mut client, server) = fake_server(false);
        let err = client
            .call_tool("echo", json!({}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, McpError::Protocol(_)), "{err}");
        drop(client);
        assert!(server.await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_different_protocol_version_is_refused() {
        let (client_end, server_end) = tokio::io::duplex(1024);
        let (cr, cw) = split(client_end);
        let (sr, mut sw) = split(server_end);
        tokio::spawn(async move {
            let mut lines = BufReader::new(sr).lines();
            lines.next_line().await.unwrap();
            let reply = json!({"jsonrpc":"2.0","id":1,"result":{
                "protocolVersion":"2024-11-05","capabilities":{}}});
            sw.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        });
        let mut client = McpClient::from_streams(cr, cw, None);
        let err = client.initialize().await.unwrap_err();
        assert!(
            matches!(err, McpError::Protocol(ref m) if m.contains("2024-11-05")),
            "{err}"
        );
    }

    /// The real thing: a child process, a real stdin and stdout. The "server"
    /// is a shell script that answers by line number, so it only works because
    /// our ids are 1 and 2, but it proves `spawn` wires the pipes correctly.
    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_talks_to_a_real_child_process() {
        let script = r#"
            read line
            printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"sh","version":"0"}}}'
            read line
            read line
            printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo"}]}}'
        "#;
        let mut client =
            McpClient::spawn("sh", &["-c".to_owned(), script.to_owned()], &[]).unwrap();
        client.initialize().await.unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
    }
}
