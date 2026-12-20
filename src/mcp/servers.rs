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
use tokio::sync::Mutex;

use super::client::McpClient;
use super::config::ServerConfig;
use super::tool::RemoteTool;
use crate::tools::tool::Tool;

/// A server with hundreds of tools would flood every request. Past this, the
/// rest are dropped with a warning. The real answer is to show the model a
/// shortlist (tool search / retrieval), which is a later slice.
const MAX_TOOLS_PER_SERVER: usize = 50;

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

async fn connect(server: &ServerConfig) -> Result<(Vec<Arc<dyn Tool>>, Vec<String>), String> {
    let mut client: McpClient<ChildStdout, ChildStdin> =
        McpClient::spawn(&server.command, &server.args, &server.env)
            .map_err(|e| format!("cannot start \"{}\": {e}", server.command))?;
    client.initialize().await.map_err(|e| e.to_string())?;
    let listed = client.list_tools().await.map_err(|e| e.to_string())?;

    let mut notes = Vec::new();
    if listed.len() > MAX_TOOLS_PER_SERVER {
        notes.push(format!(
            "mcp server \"{}\" has {} tools; only the first {MAX_TOOLS_PER_SERVER} are offered",
            server.name,
            listed.len()
        ));
    }
    let shared = Arc::new(Mutex::new(client));
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    for tool in listed.into_iter().take(MAX_TOOLS_PER_SERVER) {
        match RemoteTool::new(&server.name, tool, shared.clone()) {
            Ok(tool) => tools.push(Arc::new(tool)),
            Err(note) => notes.push(format!("mcp server \"{}\": {note}", server.name)),
        }
    }
    Ok((tools, notes))
}
