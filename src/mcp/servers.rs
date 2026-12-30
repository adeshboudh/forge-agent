//! Start every configured server and turn its tools into `Tool`s.
//!
//! A server that fails to start, or answers badly, costs a warning, not the
//! run: the agent is still useful without it, and a person's `mcp.json` with
//! one broken entry should not take down their other servers or `forge` itself.
//!
//! NAIVE: servers start one after another, so startup waits for the slowest
//! in turn. Production starts them in parallel and lets a session begin before
//! the slow ones are ready. Also: the model sees no tools from a server until
//! it has fully started, and `list_changed` is not watched.

use std::sync::Arc;

use tokio::process::{ChildStdin, ChildStdout};

use super::client::{McpClient, McpTool};
use super::config::ServerConfig;
use super::screen::Screen;
use super::tool::{Connection, RemoteTool};
use crate::tools::tool::Tool;

/// A server with hundreds of tools would flood every request. Past this, the
/// rest are dropped with a warning. The real answer is to show the model a
/// shortlist (tool search / retrieval), which is a later slice.
const MAX_TOOLS_PER_SERVER: usize = 50;

const MAX_STDERR_IN_WARNING: usize = 600;

#[derive(Default)]
pub struct Started {
    pub tools: Vec<Arc<dyn Tool>>,
    /// One line each, for the person.
    pub warnings: Vec<String>,
}

pub async fn start(servers: &[ServerConfig]) -> Started {
    let mut started = Started::default();
    for server in servers {
        match connect(server).await {
            Ok((tools, mut notes)) => {
                started.tools.extend(tools);
                started.warnings.append(&mut notes);
            }
            Err(error) => started
                .warnings
                .push(format!("mcp server \"{}\": {error}", server.name)),
        }
    }
    started
}

/// The error, plus what the server said on stderr, on one line. A server's
/// text is capped here as well as when it was read.
pub(super) fn explain(error: String, stderr: Vec<String>) -> String {
    if stderr.is_empty() {
        return error;
    }
    let mut said = stderr.join(" | ");
    if said.len() > MAX_STDERR_IN_WARNING {
        said.truncate(said.floor_char_boundary(MAX_STDERR_IN_WARNING));
        said.push_str("...");
    }
    format!("{error}. The server said on stderr: {said}")
}

/// Names a person's list mentions that the server does not offer. A typo would
/// otherwise look like a server with fewer tools, or a tool that quietly keeps
/// asking for approval.
fn missing_names(server: &str, field: &str, listed: &[McpTool], names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|wanted| !listed.iter().any(|t| &t.name == *wanted))
        .map(|wanted| {
            format!(
                "mcp server \"{server}\": {field} names \"{wanted}\", which the server does not offer"
            )
        })
        .collect()
}

/// Apply the person's allowlist. Runs before anything is registered, so a tool
/// that is not allowed never reaches the model or the registry. A name on the
/// list that the server does not offer is said aloud: a typo would otherwise
/// look like a server with fewer tools.
fn select_tools(
    server: &str,
    listed: Vec<McpTool>,
    allow: Option<&[String]>,
) -> (Vec<McpTool>, Vec<String>) {
    let Some(allow) = allow else {
        return (listed, Vec::new());
    };
    let notes = missing_names(server, "tools", &listed, allow);
    let kept: Vec<McpTool> = listed
        .into_iter()
        .filter(|t| allow.contains(&t.name))
        .collect();
    (kept, notes)
}

async fn connect(server: &ServerConfig) -> Result<(Vec<Arc<dyn Tool>>, Vec<String>), String> {
    let mut client: McpClient<ChildStdout, ChildStdin> =
        McpClient::spawn(&server.command, &server.args, &server.env, &server.pass_env, None)
            .map_err(|e| format!("cannot start \"{}\": {e}", server.command))?;
    let listed = match async {
        client.initialize().await?;
        client.list_tools().await
    }
    .await
    {
        Ok(listed) => listed,
        // "closed the connection" alone does not say why. The server's own last
        // words usually do.
        Err(error) => return Err(explain(error.to_string(), client.stderr_tail().await)),
    };

    let mut notes = missing_names(&server.name, "readOnly", &listed, &server.read_only);
    notes.extend(
        server
            .pass_env
            .iter()
            .filter(|name| std::env::var_os(name).is_none())
            .map(|name| {
                format!(
                    "mcp server \"{}\": passEnv names \"{name}\", which is not set",
                    server.name
                )
            }),
    );
    let (listed, more) = select_tools(&server.name, listed, server.tools.as_deref());
    notes.extend(more);
    if listed.len() > MAX_TOOLS_PER_SERVER {
        notes.push(format!(
            "mcp server \"{}\" has {} tools; only the first {MAX_TOOLS_PER_SERVER} are offered",
            server.name,
            listed.len()
        ));
    }
    let shared = Connection::open(client);
    let screen = server.screen.map(|driver| Arc::new(Screen::new(driver)));
    if screen.is_some() && !server.read_only.is_empty() {
        notes.push(format!(
            "mcp server \"{}\": readOnly is ignored, because \"screen\" judges each call",
            server.name
        ));
    }
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    for tool in listed.into_iter().take(MAX_TOOLS_PER_SERVER) {
        let read_only = screen.is_none() && server.read_only.contains(&tool.name);
        match RemoteTool::new(&server.name, tool, shared.clone(), read_only, screen.clone()) {
            Ok(tool) => tools.push(Arc::new(tool)),
            Err(note) => notes.push(format!("mcp server \"{}\": {note}", server.name)),
        }
    }
    Ok((tools, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> McpTool {
        McpTool {
            name: name.into(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
        }
    }

    fn names(tools: &[McpTool]) -> Vec<&str> {
        tools.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn no_list_keeps_everything_and_says_nothing() {
        let (kept, notes) = select_tools("s", vec![tool("a"), tool("b")], None);
        assert_eq!(names(&kept), ["a", "b"]);
        assert!(notes.is_empty());
    }

    #[test]
    fn a_list_keeps_only_what_it_names_and_an_empty_list_keeps_nothing() {
        let all = || vec![tool("a"), tool("b"), tool("c")];
        let (kept, notes) = select_tools("s", all(), Some(&["c".into(), "a".into()]));
        // The server's order stays, not the list's: the prompt prefix is cached.
        assert_eq!(names(&kept), ["a", "c"]);
        assert!(notes.is_empty());
        let (kept, _) = select_tools("s", all(), Some(&[]));
        assert!(kept.is_empty());
    }

    #[test]
    fn a_name_the_server_does_not_offer_is_reported() {
        let (kept, notes) = select_tools("s", vec![tool("a")], Some(&["a".into(), "typo".into()]));
        assert_eq!(names(&kept), ["a"]);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("typo"), "{notes:?}");
    }
}
