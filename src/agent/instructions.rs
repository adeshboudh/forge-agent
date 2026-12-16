//! Project instructions such as `AGENTS.md` (ARCHITECTURE.md section 14).
//!
//! These go to the model on every request, so they are read through the same
//! path check as any tool: a symlinked `AGENTS.md` must not send a key or a
//! file from outside the workspace.
//!
//! NAIVE: workspace root only. Codex walks from the repository root down to the
//! current directory, and skips projects the user has not marked as trusted.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::security::paths::resolve_in_workspace;
use crate::tools::tool::truncate;

const FILES: [&str; 3] = ["AGENTS.md", ".agent/AGENTS.md", ".agent/SYSTEM.md"];
/// Codex budgets 32 KiB for these as well.
const MAX_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instructions {
    pub paths: Vec<String>,
    pub text: String,
}

pub fn load(workspace: &Path) -> Option<Instructions> {
    let mut paths = Vec::new();
    let mut text = String::new();
    for name in FILES {
        let found = match resolve_in_workspace(name, workspace) {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(name, %error, "project instructions refused by the path check");
                continue;
            }
        };
        if !found.absolute.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        // One byte past the budget is enough to know it was exceeded.
        let read = File::open(&found.absolute)
            .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes));
        if read.is_err() {
            continue;
        }
        paths.push(name.to_owned());
        text.push_str(&format!(
            "--- {name} ---\n{}\n",
            String::from_utf8_lossy(&bytes)
        ));
    }
    if paths.is_empty() {
        return None;
    }
    let (text, _) = truncate(&text, MAX_BYTES);
    Some(Instructions { paths, text })
}
