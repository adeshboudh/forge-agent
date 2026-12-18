//! `edit_file`: replace one exact piece of text (ARCHITECTURE.md section 9).
//!
//! The text must occur exactly once. A match that fails loudly costs a turn; a
//! guess that lands in the wrong place costs the user's code.
//!
//! NAIVE: one replacement per call and no fuzzy matching. pi takes several
//! edits at once and falls back to a whitespace-tolerant match.

use std::fs;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::atomic;
use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::agent::events::EditSite;
use crate::security::paths::resolve_for_write;

const MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
pub struct EditFileArgs {
    /// File path, relative to the workspace root.
    path: String,
    /// Exact text to replace, without line numbers. Must occur exactly once.
    old_text: String,
    /// Text to put in its place.
    new_text: String,
}

pub struct EditFile;

impl TypedTool for EditFile {
    type Args = EditFileArgs;

    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn description(&self) -> &'static str {
        "Replace an exact piece of text in a file. old_text must match the \
         file exactly, including indentation, and occur exactly once."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::WorkspaceWrite
    }

    fn validate(&self, args: &EditFileArgs) -> Result<(), String> {
        if args.old_text.is_empty() {
            Err("old_text: must not be empty; use write_file to create a file".into())
        } else if args.old_text == args.new_text {
            Err("old_text and new_text are identical".into())
        } else {
            Ok(())
        }
    }

    async fn run(&self, args: EditFileArgs, ctx: ToolContext) -> ToolOutcome {
        tokio::task::spawn_blocking(move || edit(&args, &ctx))
            .await
            .unwrap_or_else(|e| ToolOutcome::fail(format!("edit_file crashed: {e}")))
    }
}

fn edit(args: &EditFileArgs, ctx: &ToolContext) -> ToolOutcome {
    let path = &args.path;
    let found = match resolve_for_write(path, &ctx.workspace_root) {
        Ok(found) => found,
        Err(reason) => return ToolOutcome::fail(reason),
    };
    match found.absolute.metadata() {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES => {}
        Ok(meta) if meta.is_file() => return ToolOutcome::fail(format!("{path} is too large")),
        _ => return ToolOutcome::fail(format!("No such file: {path}")),
    }
    let bytes = match fs::read(&found.absolute) {
        Ok(bytes) => bytes,
        Err(e) => return ToolOutcome::fail(format!("Cannot read {path}: {e}")),
    };
    // Lossy decoding would silently corrupt the bytes we did not mean to touch.
    let Ok(content) = String::from_utf8(bytes) else {
        return ToolOutcome::fail(format!("{path} is not valid UTF-8, so it is not edited"));
    };

    match content.matches(&args.old_text).count() {
        1 => {}
        0 => {
            let hint = if content.contains("\r\n") && !args.old_text.contains('\r') {
                " The file uses CRLF line endings, so include \\r before each \\n."
            } else {
                " Read the file again and copy the text exactly."
            };
            return ToolOutcome::fail(format!("old_text was not found in {path}.{hint}"));
        }
        times => {
            return ToolOutcome::fail(format!(
                "old_text occurs {times} times in {path}. Include surrounding lines to make it unique."
            ));
        }
    }
    // Where it lands, for the log. The match is unique (checked above).
    let site = content
        .find(&args.old_text)
        .map(|at| edit_site(&content, at, &args.old_text));
    let updated = content.replacen(&args.old_text, &args.new_text, 1);
    if ctx.cancel.is_cancelled() {
        return ToolOutcome::fail("cancelled before writing");
    }
    if let Err(e) = atomic::replace(&found.absolute, updated.as_bytes()) {
        return ToolOutcome::fail(format!("Cannot write {path}: {e}"));
    }
    ToolOutcome {
        metadata: Some(json!({
            "path": crate::platform::slashed(&found.relative),
            "site": site,
        })),
        ..ToolOutcome::success(format!("Edited {path}"))
    }
}

/// Where `old` (found at byte `at` of `content`) sits: its first line, and up
/// to three whole lines above and below. A line is cut at 300 characters, since
/// this goes in the log. NAIVE: an edit that starts or ends mid-line still
/// reports whole context lines, so the line the edit starts on is the one it
/// touches, not an exact column.
fn edit_site(content: &str, at: usize, old: &str) -> EditSite {
    let cut = |l: &str| l.chars().take(300).collect::<String>();
    let line = content[..at].matches('\n').count() as u64 + 1;
    let line_start = content[..at].rfind('\n').map_or(0, |i| i + 1);
    let mut before: Vec<String> = content[..line_start]
        .lines()
        .rev()
        .take(3)
        .map(cut)
        .collect();
    before.reverse();
    let end = at + old.len();
    let after_start = if old.ends_with('\n') {
        end
    } else {
        content[end..]
            .find('\n')
            .map_or(content.len(), |i| end + i + 1)
    };
    let after = content[after_start..].lines().take(3).map(cut).collect();
    EditSite {
        line,
        before,
        after,
    }
}

#[cfg(test)]
mod site_tests {
    use super::edit_site;

    const FILE: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";

    #[test]
    fn a_site_has_the_line_and_three_lines_either_side() {
        let at = FILE.find("four").unwrap();
        let site = edit_site(FILE, at, "four\n");
        assert_eq!(site.line, 4);
        assert_eq!(site.before, ["one", "two", "three"]);
        assert_eq!(site.after, ["five", "six", "seven"]);
    }

    #[test]
    fn near_the_edges_there_is_less_context_and_a_mid_line_edit_skips_the_rest_of_its_line() {
        let site = edit_site(FILE, 0, "one");
        assert_eq!((site.line, site.before.len()), (1, 0));
        assert_eq!(site.after[0], "two", "the rest of line one is not context");
        let at = FILE.find("seven").unwrap();
        let last = edit_site(FILE, at, "seven\n");
        assert_eq!((last.line, last.after.len()), (7, 0));
    }
}
