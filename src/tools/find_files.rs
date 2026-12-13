//! `find_files`: find files by glob, without listing every directory.
//!
//! Walking uses `ignore`, the walker inside ripgrep, so `.gitignore` is
//! honoured and build output does not bury the answer. Names only: contents
//! are never opened.
//!
//! NAIVE: the whole tree is walked to count matches, and results sort by path.
//! Gemini CLI puts recently modified files first, which is often what the
//! model wants.

use std::path::Path;

use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::listing::{Listing, escape};
use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::security::paths::{Resolved, is_private_dir, resolve_in_workspace};

#[derive(Deserialize, JsonSchema)]
pub struct FindFilesArgs {
    /// Glob such as `*.rs` or `src/**/*.toml`. Without a `/` it matches file
    /// names at any depth.
    pattern: String,
    /// Directory to search, relative to the workspace root. Defaults to the root.
    path: Option<String>,
}

pub struct FindFiles;

impl TypedTool for FindFiles {
    type Args = FindFilesArgs;

    fn name(&self) -> &'static str {
        "find_files"
    }

    fn description(&self) -> &'static str {
        "Find files by glob pattern. Returns paths relative to the workspace \
         root. Files ignored by .gitignore are skipped."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn validate(&self, args: &FindFilesArgs) -> Result<(), String> {
        if args.pattern.is_empty() {
            return Err("pattern: must not be empty".into());
        }
        Ok(())
    }

    async fn run(&self, args: FindFilesArgs, ctx: ToolContext) -> ToolOutcome {
        tokio::task::spawn_blocking(move || find(&args, &ctx))
            .await
            .unwrap_or_else(|e| ToolOutcome::fail(format!("find_files crashed: {e}")))
    }
}

fn matcher(pattern: &str) -> Result<GlobMatcher, globset::Error> {
    // `*` stops at `/`, as in a shell; `**` crosses directories.
    Ok(GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()?
        .compile_matcher())
}

fn find(args: &FindFilesArgs, ctx: &ToolContext) -> ToolOutcome {
    let matcher = match matcher(&args.pattern) {
        Ok(matcher) => matcher,
        Err(e) => return ToolOutcome::fail(format!("invalid pattern: {e}")),
    };
    let by_name = !args.pattern.contains('/');
    let path = match args.path.as_deref() {
        None | Some("") => ".",
        Some(path) => path,
    };
    let Resolved { absolute, relative } = match resolve_in_workspace(path, &ctx.workspace_root) {
        Ok(found) => found,
        Err(reason) => return ToolOutcome::fail(reason),
    };
    if !absolute.exists() {
        return ToolOutcome::fail(format!("Directory not found: {path}"));
    }
    if !absolute.is_dir() {
        return ToolOutcome::fail(format!("{path} is not a directory."));
    }
    // Where results start from, as the model would write it.
    let prefix = if relative == Path::new(".") {
        Path::new("")
    } else {
        relative.as_path()
    };

    let walker = WalkBuilder::new(&absolute)
        // Dotfiles such as `.github/` matter.
        .hidden(false)
        .require_git(false)
        // The same result on every machine.
        .git_global(false)
        .follow_links(false)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0 || (name != ".git" && !is_private_dir(&name))
        })
        .build();

    let mut listing = Listing::default();
    for entry in walker {
        if ctx.cancel.is_cancelled() {
            return ToolOutcome::fail("cancelled");
        }
        // An unreadable directory should not fail the whole search.
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(inside) = entry.path().strip_prefix(&absolute) else {
            continue;
        };
        let target = if by_name {
            Path::new(entry.file_name())
        } else {
            inside
        };
        if matcher.is_match(target) {
            let shown = escape(&prefix.join(inside).to_string_lossy());
            listing.add(&shown, shown.clone());
        }
    }

    let (mut output, truncated) = listing.render(ctx.max_output_bytes, "files");
    if listing.total == 0 {
        output = format!("No files match {}", escape(&args.pattern));
    }
    ToolOutcome {
        metadata: Some(json!({
            "totalMatches": listing.total,
            "truncated": truncated,
        })),
        ..ToolOutcome::success(output)
    }
}
