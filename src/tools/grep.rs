//! `grep`: search file contents.
//!
//! This returns contents, not just names, so every file is checked with
//! `is_secret` before it is opened.
//!
//! Matching uses the `regex` crate, which runs in time proportional to the
//! input. A pattern from the model cannot hang it by backtracking, which
//! Python's `re` allows.
//!
//! NAIVE: one thread, no context lines, and files over 5 MB are skipped.
//! pi shells out to ripgrep, which searches in parallel.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use globset::{GlobBuilder, GlobMatcher};
use regex::{Regex, RegexBuilder};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::listing::escape;
use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use super::walk::walk;
use crate::security::paths::{Resolved, is_secret, resolve_for_read};

const MAX_MATCHES: usize = 100;
const MAX_LINE_CHARS: usize = 500;
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
const BINARY_PROBE: usize = 8192;

#[derive(Deserialize, JsonSchema)]
pub struct GrepArgs {
    /// Regular expression to search for.
    pattern: String,
    /// File or directory, relative to the workspace root. Defaults to the root.
    path: Option<String>,
    /// Only search files matching this glob, such as `*.rs`.
    glob: Option<String>,
    /// Match regardless of case.
    #[serde(default)]
    ignore_case: bool,
}

pub struct Grep;

impl TypedTool for Grep {
    type Args = GrepArgs;

    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> &'static str {
        "Search file contents with a regular expression. Returns path:line: \
         text. Files ignored by .gitignore are skipped."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn validate(&self, args: &GrepArgs) -> Result<(), String> {
        if args.pattern.is_empty() {
            return Err("pattern: must not be empty".into());
        }
        Ok(())
    }

    async fn run(&self, args: GrepArgs, ctx: ToolContext) -> ToolOutcome {
        tokio::task::spawn_blocking(move || search(&args, &ctx))
            .await
            .unwrap_or_else(|e| ToolOutcome::fail(format!("grep crashed: {e}")))
    }
}

#[derive(Default)]
struct Found {
    lines: Vec<String>,
    total: usize,
    too_large: usize,
}

fn filter(glob: &str) -> Result<GlobMatcher, globset::Error> {
    Ok(GlobBuilder::new(glob)
        .literal_separator(true)
        .build()?
        .compile_matcher())
}

/// Read one file, adding its matches. An unreadable or binary file adds none.
fn search_file(path: &Path, shown_as: &str, pattern: &Regex, ctx: &ToolContext, found: &mut Found) {
    let Ok(file) = File::open(path) else { return };
    if file.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
        found.too_large += 1;
        return;
    }
    let mut reader = BufReader::new(file.take(MAX_FILE_BYTES));
    let binary = reader
        .fill_buf()
        .is_ok_and(|start| start.iter().take(BINARY_PROBE).any(|&b| b == 0));
    if binary {
        return;
    }

    let mut line = Vec::new();
    for number in 1.. {
        line.clear();
        if ctx.cancel.is_cancelled() || !matches!(reader.read_until(b'\n', &mut line), Ok(1..)) {
            break;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        if !pattern.is_match(text) {
            continue;
        }
        found.total += 1;
        if found.lines.len() < MAX_MATCHES {
            let mut clipped: String = text.chars().take(MAX_LINE_CHARS).collect();
            if clipped.len() < text.len() {
                clipped.push('…');
            }
            found.lines.push(format!("{shown_as}:{number}: {clipped}"));
        }
    }
}

fn search(args: &GrepArgs, ctx: &ToolContext) -> ToolOutcome {
    let pattern = match RegexBuilder::new(&args.pattern)
        .case_insensitive(args.ignore_case)
        .build()
    {
        Ok(pattern) => pattern,
        Err(e) => return ToolOutcome::fail(format!("invalid pattern: {e}")),
    };
    let only = match args.glob.as_deref().filter(|g| !g.is_empty()).map(filter) {
        Some(Err(e)) => return ToolOutcome::fail(format!("invalid glob: {e}")),
        Some(Ok(matcher)) => Some(matcher),
        None => None,
    };
    let path = args
        .path
        .as_deref()
        .filter(|p| !p.is_empty())
        .unwrap_or(".");
    let Resolved { absolute, relative } =
        match resolve_for_read(path, &ctx.workspace_root, ctx.artifacts_dir.as_deref()) {
            Ok(resolved) => resolved,
            Err(reason) => return ToolOutcome::fail(reason),
        };
    // Opening a FIFO would block, so only directories and regular files.
    if !absolute.is_dir() && !absolute.is_file() {
        return ToolOutcome::fail(format!("Path not found: {path}"));
    }
    let prefix = if relative == Path::new(".") {
        Path::new("")
    } else {
        relative.as_path()
    };

    let mut found = Found::default();
    for entry in walk(&absolute) {
        if ctx.cancel.is_cancelled() {
            return ToolOutcome::fail("cancelled");
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(inside) = entry.path().strip_prefix(&absolute) else {
            continue;
        };
        // Empty when `path` names a file rather than a directory.
        let from_root = if inside.as_os_str().is_empty() {
            prefix.to_path_buf()
        } else {
            prefix.join(inside)
        };
        if is_secret(&from_root) {
            continue;
        }
        if let Some(only) = &only {
            let by_name = !args.glob.as_deref().unwrap_or("").contains('/');
            let target = if by_name {
                Path::new(entry.file_name())
            } else {
                inside
            };
            if !only.is_match(target) {
                continue;
            }
        }
        let shown_as = escape(&crate::platform::slashed(&from_root));
        search_file(entry.path(), &shown_as, &pattern, ctx, &mut found);
    }
    report(args, found, ctx.max_output_bytes)
}

fn report(args: &GrepArgs, found: Found, max_bytes: usize) -> ToolOutcome {
    let mut output = String::new();
    let mut shown = 0;
    for line in &found.lines {
        if output.len() + line.len() + 1 > max_bytes {
            break;
        }
        if shown > 0 {
            output.push('\n');
        }
        output.push_str(line);
        shown += 1;
    }
    let truncated = shown < found.total;
    if found.total == 0 {
        output = format!("No matches for {}", escape(&args.pattern));
    } else if truncated {
        output.push_str(&format!("\n\n[showing {shown} of {} matches]", found.total));
    }
    if found.too_large > 0 {
        let files = if found.too_large == 1 {
            "file"
        } else {
            "files"
        };
        output.push_str(&format!(
            "\n\n[skipped {} {files} over 5 MB]",
            found.too_large
        ));
    }
    ToolOutcome {
        metadata: Some(json!({ "totalMatches": found.total, "truncated": truncated })),
        ..ToolOutcome::success(output)
    }
}
