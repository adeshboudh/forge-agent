//! A remote MCP tool as a `Tool`: the point where the model's call crosses
//! into someone else's process, so it goes through the same
//! registry -> prepare -> permission -> execute path as `bash` (boundary 3).
//!
//! Unlike our own tools there is no Rust type behind the arguments, so this
//! implements `Tool` directly and hands the server's JSON Schema to the model
//! as it is (`TypedTool` derives the schema from a type and cannot).
//!
//! NAIVE: `prepare` checks that the arguments are a JSON object and nothing
//! more. It does *not* validate them against the server's `inputSchema`; the
//! server is trusted to reject bad input, which is the opposite of what the
//! architecture asks of a boundary. A JSON Schema validator (the `jsonschema`
//! crate) closes this; deferred to keep this slice about the wiring.

use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;

use super::client::{McpClient, McpError, McpTool};
use crate::tools::tool::{
    BoxFuture, Invocation, Tool, ToolContext, ToolOutcome, ToolRisk, truncate,
};

/// Providers cap tool names (64 characters at OpenAI and Anthropic, from their
/// docs). A longer name is refused here rather than failing every request.
const MAX_TOOL_NAME: usize = 64;
/// A server's description is prompt surface it controls. Bounded.
const MAX_DESCRIPTION: usize = 1024;

/// One connection, shared by every tool of that server. The client has one
/// request in flight at a time (see `client.rs`), so two calls take turns.
pub type Shared<R, W> = Arc<Mutex<McpClient<R, W>>>;

/// `mcp__<server>__<tool>`. Two servers can both have a `search`, and a server
/// can have a tool named like one of ours, so the bare name cannot be the key.
/// Characters providers reject become `_`. Codex hashes on a collision; we do
/// not, because the registry refuses a duplicate and says so.
pub fn qualified_name(server: &str, tool: &str) -> Result<String, String> {
    let clean: String = tool
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = format!("mcp__{server}__{clean}");
    if clean.is_empty() || name.len() > MAX_TOOL_NAME {
        return Err(format!(
            "tool \"{tool}\" of server \"{server}\" skipped: its name does not fit in {MAX_TOOL_NAME} characters as {name}"
        ));
    }
    Ok(name)
}

pub struct RemoteTool<R, W> {
    qualified: String,
    remote_name: String,
    description: String,
    schema: Value,
    client: Shared<R, W>,
}

impl<R, W> RemoteTool<R, W> {
    pub fn new(server: &str, tool: McpTool, client: Shared<R, W>) -> Result<Self, String> {
        let qualified = qualified_name(server, &tool.name)?;
        // Providers need an object schema at the top.
        if tool.input_schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err(format!(
                "{qualified} skipped: its inputSchema is not an object schema"
            ));
        }
        let mut description = tool.description;
        if description.len() > MAX_DESCRIPTION {
            description.truncate(description.floor_char_boundary(MAX_DESCRIPTION));
        }
        Ok(Self {
            // Said in the description too, so the model knows where a tool lives.
            description: format!("[MCP server \"{server}\"] {description}"),
            qualified,
            remote_name: tool.name,
            schema: tool.input_schema,
            client,
        })
    }
}

impl<R, W> Tool for RemoteTool<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn name(&self) -> &str {
        &self.qualified
    }

    fn description(&self) -> &str {
        &self.description
    }

    /// Never `ReadOnly`, whatever the server's annotations claim: the spec says
    /// annotations are untrusted unless the server is, and the dispatcher only
    /// lets read-only tools be abandoned mid-run.
    fn risk(&self) -> ToolRisk {
        ToolRisk::ExternalEffect
    }

    fn parameters(&self) -> Value {
        self.schema.clone()
    }

    fn prepare(self: Arc<Self>, args: Value) -> Result<Box<dyn Invocation>, String> {
        if !args.is_object() {
            return Err(format!(
                "Invalid arguments for {}: expected a JSON object",
                self.qualified
            ));
        }
        Ok(Box::new(Call { tool: self, args }))
    }
}

struct Call<R, W> {
    tool: Arc<RemoteTool<R, W>>,
    args: Value,
}

impl<R, W> Invocation for Call<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<ToolOutcome> {
        Box::pin(async move {
            // Waiting for another call to finish must be cancellable too.
            let mut client = tokio::select! {
                guard = self.tool.client.lock() => guard,
                () = ctx.cancel.cancelled() => return ToolOutcome::fail("cancelled"),
            };
            let result = client
                .call_tool(&self.tool.remote_name, self.args, &ctx.cancel)
                .await;
            match result {
                Ok(result) => {
                    let (text, _) = truncate(&result.text, ctx.max_output_bytes);
                    if result.is_error {
                        ToolOutcome::fail(text)
                    } else if text.is_empty() {
                        ToolOutcome::success("(the tool returned no text)")
                    } else {
                        ToolOutcome::success(text)
                    }
                }
                Err(McpError::Cancelled) => ToolOutcome::fail("cancelled"),
                Err(error) => ToolOutcome::fail(error.to_string()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_qualified_and_cleaned() {
        assert_eq!(
            qualified_name("fs", "read_file").unwrap(),
            "mcp__fs__read_file"
        );
        assert_eq!(
            qualified_name("fs", "read file!").unwrap(),
            "mcp__fs__read_file_"
        );
    }

    #[test]
    fn a_name_too_long_for_providers_is_refused_not_cut() {
        let long = "x".repeat(70);
        assert!(qualified_name("fs", &long).unwrap_err().contains("64"));
        assert!(qualified_name("fs", "").is_err());
    }
}
