//! `list_directory`: the names in one directory, so the model can find its way.
//!
//! It shows names only, so secret files are listed (their contents stay
//! refused). Symlinks are marked and not followed, which reveals nothing about
//! what lies beyond them.
//!
//! NAIVE: `.gitignore` is not applied here, so `target/` shows up. It is one
//! line, and hiding it could confuse a model looking for build output.

use std::fs;
use std::io::ErrorKind;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::listing::{Listing, escape};
use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::security::paths::{Resolved, resolve_in_workspace};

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

    let mut listing = Listing::default();
    for entry in entries {
        if ctx.cancel.is_cancelled() {
            return ToolOutcome::fail("cancelled");
        }
        let Ok(entry) = entry else { continue };
        let name = escape(&entry.file_name().to_string_lossy());
        let mark = match entry.file_type() {
            Ok(kind) if kind.is_dir() => "/",
            Ok(kind) if kind.is_symlink() => "@",
            _ => "",
        };
        listing.add(&name, format!("{name}{mark}"));
    }

    let (mut output, truncated) = listing.render(ctx.max_output_bytes, "entries");
    if listing.total == 0 {
        output = "(empty directory)".into();
    }

    ToolOutcome {
        metadata: Some(json!({
            "path": crate::platform::slashed(&relative),
            "totalEntries": listing.total,
            "truncated": truncated,
        })),
        ..ToolOutcome::success(output)
    }
}
