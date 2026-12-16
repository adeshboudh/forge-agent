//! `write_file`: create a file, or replace all of one.

use std::fs;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::atomic;
use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::security::paths::resolve_for_write;

const MAX_BYTES: usize = 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
pub struct WriteFileArgs {
    /// File path, relative to the workspace root.
    path: String,
    /// The whole new content of the file.
    content: String,
}

pub struct WriteFile;

impl TypedTool for WriteFile {
    type Args = WriteFileArgs;

    fn name(&self) -> &'static str {
        "write_file"
    }

    fn description(&self) -> &'static str {
        "Create a file, or replace its entire content. To change part of an \
         existing file, use edit_file."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::WorkspaceWrite
    }

    fn validate(&self, args: &WriteFileArgs) -> Result<(), String> {
        if args.content.len() > MAX_BYTES {
            return Err(format!("content: larger than {MAX_BYTES} bytes"));
        }
        Ok(())
    }

    async fn run(&self, args: WriteFileArgs, ctx: ToolContext) -> ToolOutcome {
        tokio::task::spawn_blocking(move || write(&args, &ctx))
            .await
            .unwrap_or_else(|e| ToolOutcome::fail(format!("write_file crashed: {e}")))
    }
}

fn write(args: &WriteFileArgs, ctx: &ToolContext) -> ToolOutcome {
    let path = &args.path;
    let found = match resolve_for_write(path, &ctx.workspace_root) {
        Ok(found) => found,
        Err(reason) => return ToolOutcome::fail(reason),
    };
    let existed = match found.absolute.metadata() {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => return ToolOutcome::fail(format!("{path} is not a regular file")),
        Err(_) => false,
    };
    if ctx.cancel.is_cancelled() {
        return ToolOutcome::fail("cancelled before writing");
    }
    let written = found
        .absolute
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| atomic::replace(&found.absolute, args.content.as_bytes()));
    if let Err(e) = written {
        return ToolOutcome::fail(format!("Cannot write {path}: {e}"));
    }
    let verb = if existed { "Overwrote" } else { "Created" };
    ToolOutcome {
        metadata: Some(json!({ "path": crate::platform::slashed(&found.relative) })),
        ..ToolOutcome::success(format!(
            "{verb} {path} ({} lines)",
            args.content.lines().count()
        ))
    }
}
