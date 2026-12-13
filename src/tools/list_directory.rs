//! `list_directory`: the names in one directory, so the model can find its way.
//!
//! It shows names only, so secret files are listed (their contents stay
//! refused). Symlinks are marked and not followed, which reveals nothing about
//! what lies beyond them.
//!
//! NAIVE: no `.gitignore` support, so `target/` shows up. Gemini CLI filters
//! it. That arrives with `grep`, where it matters far more.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::security::paths::{Resolved, resolve_in_workspace};

const MAX_ENTRIES: usize = 500;

#[derive(Deserialize, JsonSchema)]
pub struct ListDirectoryArgs {
    /// Directory, relative to the workspace root. Defaults to the root.
    path: Option<String>,
}

pub struct ListDirectory;

impl TypedTool for ListDirectory {
    type Args = ListDirectoryArgs;

    fn name(&self) -> &'static str {
        "list_directory"
    }

    fn description(&self) -> &'static str {
        "List one directory, not recursively. Entries are sorted; a trailing / \
         marks a directory and @ a symlink."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    async fn run(&self, args: ListDirectoryArgs, ctx: ToolContext) -> ToolOutcome {
        let path = args
            .path
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| ".".into());
        tokio::task::spawn_blocking(move || list(&path, &ctx))
            .await
            .unwrap_or_else(|e| ToolOutcome::fail(format!("list_directory crashed: {e}")))
    }
}

fn list(path: &str, ctx: &ToolContext) -> ToolOutcome {
    let Resolved { absolute, relative } = match resolve_in_workspace(path, &ctx.workspace_root) {
        Ok(found) => found,
        Err(reason) => return ToolOutcome::fail(reason),
    };
    let entries = match fs::read_dir(&absolute) {
        Ok(entries) => entries,
        Err(e) => {
            return ToolOutcome::fail(match e.kind() {
                ErrorKind::NotFound => format!("Directory not found: {path}"),
                ErrorKind::NotADirectory => {
                    format!("{path} is not a directory. Use read_file instead.")
                }
                _ => format!("Cannot list {path}: {e}"),
            });
        }
    };

    // Only the first names in order are kept, however large the directory is.
    let mut first: BTreeSet<(String, String)> = BTreeSet::new();
    let mut total = 0usize;
    for entry in entries {
        if ctx.cancel.is_cancelled() {
            return ToolOutcome::fail("cancelled");
        }
        let Ok(entry) = entry else { continue };
        // A newline in a file name must not look like a second entry.
        let name: String = entry
            .file_name()
            .to_string_lossy()
            .chars()
            .map(|c| {
                if c.is_control() {
                    c.escape_default().to_string()
                } else {
                    c.to_string()
                }
            })
            .collect();
        let mark = match entry.file_type() {
            Ok(kind) if kind.is_dir() => "/",
            Ok(kind) if kind.is_symlink() => "@",
            _ => "",
        };
        total += 1;
        first.insert((name.to_lowercase(), format!("{name}{mark}")));
        if first.len() > MAX_ENTRIES {
            first.pop_last();
        }
    }

    let mut output = String::new();
    let mut shown = 0usize;
    for (_, line) in &first {
        if output.len() + line.len() + 1 > ctx.max_output_bytes {
            break;
        }
        if shown > 0 {
            output.push('\n');
        }
        output.push_str(line);
        shown += 1;
    }
    let truncated = shown < total;
    if total == 0 {
        output = "(empty directory)".into();
    } else if truncated {
        output.push_str(&format!("\n\n[showing {shown} of {total} entries]"));
    }

    ToolOutcome {
        metadata: Some(json!({
            "path": relative.to_string_lossy(),
            "totalEntries": total,
            "truncated": truncated,
        })),
        ..ToolOutcome::success(output)
    }
}
