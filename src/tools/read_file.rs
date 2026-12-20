//! `read_file` (ARCHITECTURE.md section 9): line-numbered text with size limits.
//!
//! Numbering lines gives the model a way to point at a place in a file, which
//! `edit_file` will need. The file is scanned in chunks and only the part that
//! can be shown is kept, so memory does not grow with file size.

use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind};
use std::num::NonZeroU32;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool, truncation_notice};
use crate::security::paths::{Resolved, resolve_for_read};

const DEFAULT_LIMIT: u32 = 500;
const MAX_LIMIT: u32 = 5000;
/// git's heuristic: a NUL byte in the first 8 KiB means binary.
const BINARY_PROBE: usize = 8192;

#[derive(Deserialize, JsonSchema)]
pub struct ReadFileArgs {
    /// File path, relative to the workspace root.
    path: String,
    /// 1-based line number to start reading from. Defaults to the first line.
    offset: Option<NonZeroU32>,
    /// Maximum number of lines to return. Defaults to 500, at most 5000.
    #[schemars(range(max = 5000))]
    limit: Option<NonZeroU32>,
}

pub struct ReadFile;

impl TypedTool for ReadFile {
    type Args = ReadFileArgs;

    fn name(&self) -> &'static str {
        "read_file"
    }

    fn description(&self) -> &'static str {
        "Read a text file from the workspace. Returns the contents with 1-based \
         line numbers. Use offset and limit to page through large files."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn validate(&self, args: &ReadFileArgs) -> Result<(), String> {
        match args.limit {
            Some(limit) if limit.get() > MAX_LIMIT => {
                Err(format!("limit: must be at most {MAX_LIMIT}"))
            }
            _ => Ok(()),
        }
    }

    async fn run(&self, args: ReadFileArgs, ctx: ToolContext) -> ToolOutcome {
        // Disk reads block, so they leave the async thread.
        tokio::task::spawn_blocking(move || read(&args, &ctx))
            .await
            .unwrap_or_else(|e| ToolOutcome::fail(format!("read_file crashed: {e}")))
    }
}

/// The requested lines, as far as they can fit in the output.
#[derive(Default)]
struct Window {
    total_lines: u64,
    /// Kept lines, each possibly cut short.
    lines: Vec<Vec<u8>>,
    /// Lines in the requested range, kept or not.
    selected: u64,
    /// Their full length in bytes, for the truncation notice.
    selected_bytes: u64,
}

fn scan(
    reader: &mut impl BufRead,
    start: u64,
    limit: u64,
    ctx: &ToolContext,
) -> std::io::Result<Option<Window>> {
    // A little past the budget, so a cut line is still detected as too long.
    let cap = ctx.max_output_bytes.saturating_add(4);
    let mut window = Window::default();
    let mut kept = 0usize;
    let mut current = Vec::new();
    let mut current_len = 0u64;
    let mut probed = 0usize;

    loop {
        if ctx.cancel.is_cancelled() {
            return Err(std::io::Error::other("cancelled"));
        }
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let probe = chunk.len().min(BINARY_PROBE - probed);
        if chunk[..probe].contains(&0) {
            return Ok(None);
        }
        probed += probe;

        // Each piece ends at a newline or at the end of the chunk.
        for piece in chunk.split_inclusive(|&b| b == b'\n') {
            let ended = piece.ends_with(b"\n");
            let body = &piece[..piece.len() - usize::from(ended)];
            let number = window.total_lines + 1;
            let wanted = number >= start && number - start < limit;

            current_len += body.len() as u64;
            if wanted && kept < cap {
                let take = body.len().min(cap - kept);
                current.extend_from_slice(&body[..take]);
                kept += take;
            }
            if ended {
                finish_line(
                    &mut window,
                    &mut current,
                    &mut current_len,
                    wanted,
                    kept,
                    cap,
                );
            }
        }
        let used = chunk.len();
        reader.consume(used);
    }

    // A last line with no newline still counts; a trailing newline adds nothing.
    if current_len > 0 {
        let number = window.total_lines + 1;
        let wanted = number >= start && number - start < limit;
        finish_line(
            &mut window,
            &mut current,
            &mut current_len,
            wanted,
            kept,
            cap,
        );
    }
    Ok(Some(window))
}

fn finish_line(
    window: &mut Window,
    current: &mut Vec<u8>,
    current_len: &mut u64,
    wanted: bool,
    kept: usize,
    cap: usize,
) {
    window.total_lines += 1;
    if wanted {
        window.selected += 1;
        window.selected_bytes += *current_len;
        if kept < cap || !current.is_empty() {
            window.lines.push(std::mem::take(current));
        }
    }
    current.clear();
    *current_len = 0;
}

/// `cat -n` style. Returns the text, the lines shown and whether it was cut.
fn render(window: &Window, start: u64, max_bytes: usize) -> (String, u64, bool) {
    let last = start + window.selected.saturating_sub(1);
    let width = last.to_string().len();
    let mut body = String::new();
    let mut shown = 0u64;

    for (i, line) in window.lines.iter().enumerate() {
        let separator = if i == 0 { "" } else { "\n" };
        let text = String::from_utf8_lossy(line);
        let row = format!("{separator}{:>width$}\t{text}", start + i as u64);
        if body.len() + row.len() > max_bytes {
            // Show part of an oversized first line rather than nothing.
            // NAIVE: offsets count lines, so the rest of it is unreachable.
            if shown == 0 {
                body.push_str(&row[..row.floor_char_boundary(max_bytes)]);
                shown = 1;
            }
            break;
        }
        body.push_str(&row);
        shown += 1;
    }

    // Size of the whole window had it all been rendered.
    let prefixes = window.selected * (width as u64 + 1) + window.selected.saturating_sub(1);
    let full = window.selected_bytes + prefixes;
    let cut = full > max_bytes as u64;
    if cut {
        body.push_str(&truncation_notice(full, max_bytes));
    }
    (body, shown, cut)
}

fn read(args: &ReadFileArgs, ctx: &ToolContext) -> ToolOutcome {
    let path = &args.path;
    let Resolved { absolute, relative } =
        match resolve_for_read(path, &ctx.workspace_root, ctx.artifacts_dir.as_deref()) {
            Ok(found) => found,
            Err(reason) => return ToolOutcome::fail(reason),
        };
    let io_failure = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => ToolOutcome::fail(format!("File not found: {path}")),
        ErrorKind::PermissionDenied => ToolOutcome::fail(format!("Permission denied: {path}")),
        _ => ToolOutcome::fail(format!("Cannot read {path}: {e}")),
    };

    let meta = match absolute.metadata() {
        Ok(meta) => meta,
        Err(e) => return io_failure(e),
    };
    if meta.is_dir() {
        // Naming the alternative stops the model reaching for `ls` in a shell.
        return ToolOutcome::fail(format!(
            "{path} is a directory. Use list_directory instead."
        ));
    }
    // Checked before opening: opening a FIFO blocks until someone writes.
    if !meta.is_file() {
        return ToolOutcome::fail(format!("{path} is not a regular file."));
    }

    let start = args.offset.map_or(1, |n| u64::from(n.get()));
    let limit = u64::from(args.limit.map_or(DEFAULT_LIMIT, NonZeroU32::get));
    let scanned =
        File::open(&absolute).and_then(|file| scan(&mut BufReader::new(file), start, limit, ctx));
    let window = match scanned {
        Ok(Some(window)) => window,
        Ok(None) => {
            return ToolOutcome::fail(format!(
                "{path} appears to be a binary file ({} bytes).",
                meta.len()
            ));
        }
        Err(e) => return io_failure(e),
    };

    let total = window.total_lines;
    if total > 0 && start > total {
        return ToolOutcome::fail(format!(
            "offset {start} is past the end of {path} ({total} lines)."
        ));
    }

    let (mut output, shown, truncated) = render(&window, start, ctx.max_output_bytes);
    if total == 0 {
        output = "(empty file)".into();
    }
    // Counted from what was shown, not requested, so no line is skipped.
    let end = start + shown.saturating_sub(1);
    if shown > 0 && end < total {
        output.push_str(&format!(
            "\n\n[showing lines {start}-{end} of {total}; read again with offset {} for more]",
            end + 1
        ));
    }

    ToolOutcome {
        metadata: Some(json!({
            "path": crate::platform::slashed(&relative),
            "totalLines": total,
            "shownLines": shown,
            "truncated": truncated,
        })),
        ..ToolOutcome::success(output)
    }
}
