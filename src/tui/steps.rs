//! What each step of the agent asked for and what came back, under its line.
//!
//! Two sizes of the same thing: a few lines however long the output was, or all
//! of it. Verbose mode starts every step in full, the normal mode starts them
//! short, and a click changes one step to the other size.
//!
//! The few lines are worked out once, when the result arrives, and not
//! while drawing: counting how tall the transcript is asks for every row's
//! lines, and splitting every output again each time would make scrolling a
//! long session slow.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use serde_json::Value;

use super::watch::{AMBER, FAINT, OUT_BG, OUT_LINES, command_tail, output_line, wrap};
use crate::render::{one_line, paste_text, preview};

/// The most lines of a command shown in its block.
const ASKED_LINES: usize = 3;

/// What a step asked for and what came back, whole, with its short form.
#[derive(Debug)]
pub(super) struct Step {
    tool: String,
    args: Value,
    result: Option<String>,
    /// The start of the command, or the arguments its one-line row leaves out.
    asked: String,
    /// The few lines of the result, how many are left out, and whether those
    /// come before them (the end of a command says how it went) or after.
    lines: Vec<String>,
    hidden: usize,
    at_end: bool,
    /// While it runs: the newest lines of output, and how long it has taken.
    live: Vec<String>,
    /// What a click made of it: in full or short. Until then the mode decides.
    clicked: Option<bool>,
}

impl Step {
    pub fn new(tool: &str, args: &Value) -> Self {
        Self {
            tool: one_line(tool, 40),
            args: args.clone(),
            result: None,
            asked: asked(tool, args),
            lines: Vec::new(),
            hidden: 0,
            at_end: false,
            live: Vec::new(),
            clicked: None,
        }
    }

    fn is_open(&self, verbose: bool) -> bool {
        self.clicked.unwrap_or(verbose)
    }

    pub fn toggle(&mut self, verbose: bool) {
        self.clicked = Some(!self.is_open(verbose));
    }

    /// `true` if this looks different now.
    pub fn goes_on(&mut self, live: Vec<String>) -> bool {
        let new = self.result.is_none() && self.live != live;
        if new {
            self.live = live;
        }
        new
    }

    /// The result came: `text` is the output, or the error of a failed step.
    pub fn finished(&mut self, text: &str) {
        self.at_end = text.starts_with("exit code ");
        (self.lines, self.hidden) = if self.at_end {
            let (mut lines, hidden) = command_tail(text);
            let code = text.lines().next().unwrap_or("");
            if code != "exit code 0" {
                lines.insert(0, one_line(code, 80));
            }
            (lines, hidden)
        } else {
            let all = text.trim_end().lines();
            let hidden = all.clone().count().saturating_sub(OUT_LINES);
            (all.take(OUT_LINES).map(|l| one_line(l, 400)).collect(), hidden)
        };
        self.result = Some(text.to_owned());
    }

    /// The block under the step's own line, `title`, which may already say all
    /// there is to the command.
    pub fn block(&self, title: &Line, prefix: &str, width: usize, verbose: bool) -> Vec<Line<'static>> {
        let room = width.saturating_sub(prefix.chars().count()).max(1);
        if self.is_open(verbose) {
            return self.all(prefix, width, room, verbose);
        }
        let mut out = Vec::new();
        let mut cut = self.lines.iter().any(|l| l.chars().count() > room);
        if !self.asked.is_empty() && !title.to_string().contains(&self.asked) {
            let sign = if self.tool == "bash" { "$ " } else { "  " };
            let pieces: Vec<String> = self
                .asked
                .split('\n')
                .flat_map(|line| wrap(line, room.saturating_sub(2).max(1)))
                .collect();
            cut |= pieces.len() > ASKED_LINES;
            for (n, piece) in pieces.into_iter().take(ASKED_LINES).enumerate() {
                out.push(asked_line(prefix, if n == 0 { sign } else { "  " }, piece, room));
            }
        }
        if self.result.is_none() {
            if cut {
                out.push(output_line(prefix, "… click to see it all", width));
            }
            out.extend(self.live.iter().map(|l| output_line(prefix, l, width)));
            return out;
        }
        if self.lines.is_empty() && verbose {
            out.push(output_line(prefix, "(no output)", width));
        }
        let mut lines: Vec<Line> = self.lines.iter().map(|l| output_line(prefix, l, width)).collect();
        let note = match (self.hidden, self.at_end) {
            (0, _) if cut => Some("… click to see it all".to_owned()),
            (0, _) => None,
            (n, true) => Some(format!("… {n} earlier lines · click to see them")),
            (n, false) => Some(format!("… {n} more lines · click to see them")),
        };
        if let Some(note) = note {
            let line = output_line(prefix, &note, width);
            if self.hidden > 0 && self.at_end {
                // Where the lines are missing: after an `exit code` line.
                let at = lines.len().saturating_sub(OUT_LINES);
                lines.insert(at, line);
            } else {
                lines.push(line);
            }
        }
        out.extend(lines);
        out
    }

    /// The opened block: everything, wrapped instead of cut.
    fn all(&self, prefix: &str, width: usize, room: usize, verbose: bool) -> Vec<Line<'static>> {
        let bash = self.tool == "bash";
        let asked = match self.args["command"].as_str() {
            Some(command) if bash => command.to_owned(),
            _ => preview(&self.args),
        };
        let mut out = Vec::new();
        for (n, piece) in whole(&asked, room.saturating_sub(2).max(1)).into_iter().enumerate() {
            out.push(asked_line(prefix, if n == 0 && bash { "$ " } else { "  " }, piece, room));
        }
        let result = match self.result.as_deref() {
            None if self.live.is_empty() => vec!["still running".to_owned()],
            None => self.live.clone(),
            Some(text) if text.trim().is_empty() => vec!["(no output)".to_owned()],
            Some(text) => whole(text, room),
        };
        out.extend(result.iter().map(|l| output_line(prefix, l, width)));
        if !verbose {
            out.push(output_line(prefix, "▴ click to close", width));
        }
        out
    }
}

/// A line of the command, brighter than what it printed.
fn asked_line(prefix: &str, sign: &'static str, piece: String, room: usize) -> Line<'static> {
    let base = Style::new().bg(OUT_BG);
    let pad = room.saturating_sub(2 + Span::raw(piece.as_str()).width());
    Line::from(vec![
        Span::styled(prefix.to_owned(), Style::new().fg(FAINT)),
        Span::styled(sign, base.fg(AMBER)),
        Span::styled(piece, base),
        Span::styled(" ".repeat(pad), base),
    ])
}

/// Untrusted text in full, wrapped, without what a terminal would act on.
fn whole(text: &str, width: usize) -> Vec<String> {
    let text = paste_text(text);
    let lines = text.trim_end().split('\n');
    lines.flat_map(|line| wrap(line, width)).collect()
}

/// The start of what was asked. For a command, its text; for another tool, the
/// arguments that the one-line row does not show.
fn asked(tool: &str, args: &Value) -> String {
    if tool == "bash" {
        let command = args["command"].as_str().unwrap_or("").trim();
        // One line more than is shown, so the block knows that it was cut.
        let lines = command.lines().take(ASKED_LINES + 1);
        return lines.map(|l| one_line(l, 400)).collect::<Vec<_>>().join("\n");
    }
    let Some(fields) = args.as_object() else {
        return String::new();
    };
    // Lists (a batch's steps, a question's choices) are unreadable on one line;
    // the full size has them.
    let said = ["path", "command", "pattern", "query", "name"]
        .into_iter()
        .find(|key| args.get(key).is_some_and(Value::is_string));
    let rest = fields
        .iter()
        .filter(|(key, value)| Some(key.as_str()) != said && !value.is_array() && !value.is_object());
    rest.map(|(key, value)| {
        let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
        let more = if text.trim_end().contains('\n') { " …" } else { "" };
        format!("{}: {}{more}", one_line(key, 40), one_line(&text, 120))
    })
    .collect::<Vec<_>>()
    .join(", ")
}
