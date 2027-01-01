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

use forge::tools::ask_user;
use forge::tools::todo_write::{TodoItem, TodoStatus};

use super::changes::{Kind, diff_lines};
use super::watch::{AMBER, DIM, FAINT, GREEN, OUT_BG, OUT_LINES, RED, command_tail, output_line, wrap};
use crate::render::{one_line, paste_text};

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
    /// What was asked for in a form made for reading, for the tools that have
    /// one. Everything else is shown as its arguments.
    form: Option<Vec<Said>>,
    /// The few lines of the result, how many are left out, and whether those
    /// come before them (the end of a command says how it went) or after.
    lines: Vec<String>,
    hidden: usize,
    at_end: bool,
    /// While it runs: the newest lines of output, and how long it has taken.
    live: Vec<String>,
    /// The run ended without a result, as when the agent asked a question.
    over: bool,
    /// It waits for a person to allow it.
    pub waiting: bool,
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
            form: form(tool, args),
            lines: Vec::new(),
            hidden: 0,
            at_end: false,
            live: Vec::new(),
            over: false,
            waiting: false,
            clicked: None,
        }
    }

    fn is_open(&self, verbose: bool) -> bool {
        self.clicked.unwrap_or(verbose)
    }

    pub fn toggle(&mut self, verbose: bool) {
        self.clicked = Some(!self.is_open(verbose));
    }

    /// The run is over. A later one may still bring the result.
    pub fn run_ended(&mut self) {
        self.over = self.result.is_none();
    }

    /// `true` if this looks different now.
    pub fn goes_on(&mut self, live: Vec<String>) -> bool {
        let new = self.result.is_none() && self.live != live;
        if new {
            self.live = live;
        }
        new
    }

    /// The result came: `text` is the output, or the error if it is not `ok`.
    pub fn finished(&mut self, text: &str, ok: bool) {
        // These answer the model with what the form already shows.
        let text = if ok && self.form.is_some() { "" } else { text };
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
            return self.all(title, prefix, width, room, verbose);
        }
        let mut out = Vec::new();
        let mut cut = self.lines.iter().any(|l| l.chars().count() > room);
        if let Some(form) = &self.form {
            let mut rows: Vec<Line> = form.iter().flat_map(|said| said.rows(prefix, room)).collect();
            let more = rows.len().saturating_sub(OUT_LINES);
            rows.truncate(OUT_LINES);
            out.extend(rows);
            if more > 0 {
                out.push(output_line(prefix, &format!("… {more} more lines · click to see them"), width));
            }
        } else if !self.asked.is_empty() && !title.to_string().contains(&self.asked) {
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
        if self.lines.is_empty() && verbose && self.form.is_none() {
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
    fn all(&self, title: &Line, prefix: &str, width: usize, room: usize, verbose: bool) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        match &self.form {
            Some(form) => out.extend(form.iter().flat_map(|said| said.rows(prefix, room))),
            None => {
                let bash = self.tool == "bash";
                let wide = room.saturating_sub(2).max(1);
                let asked = whole_args(&self.tool, &self.args, &title.to_string());
                for (n, piece) in asked.iter().flat_map(|text| whole(text, wide)).enumerate() {
                    out.push(asked_line(prefix, if n == 0 && bash { "$ " } else { "  " }, piece, room));
                }
            }
        }
        let result = match self.result.as_deref() {
            None if self.over => vec!["no result yet".to_owned()],
            None if self.waiting => vec!["waiting for you".to_owned()],
            None if self.live.is_empty() => vec!["still running".to_owned()],
            None => self.live.clone(),
            Some(text) if text.trim().is_empty() && self.form.is_some() => Vec::new(),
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

/// Some text of a form: a mark, and the text beside it.
#[derive(Debug)]
struct Said {
    mark: Span<'static>,
    text: String,
    style: Style,
    /// Cut where the line ends, like code, and not between two words.
    code: bool,
}

impl Said {
    fn rows(&self, prefix: &str, room: usize) -> Vec<Line<'static>> {
        let base = Style::new().bg(OUT_BG);
        let lead = self.mark.width();
        let wide = room.saturating_sub(lead).max(1);
        let pieces = if self.code { wrap(&self.text, wide) } else { super::ask::wrap(&self.text, wide) };
        let row = |(n, piece): (usize, String)| {
            let pad = wide.saturating_sub(Span::raw(piece.as_str()).width());
            Line::from(vec![
                Span::styled(prefix.to_owned(), Style::new().fg(FAINT)),
                match n {
                    0 => Span::styled(self.mark.content.clone(), base.patch(self.mark.style)),
                    _ => Span::styled(" ".repeat(lead), base),
                },
                Span::styled(piece, base.patch(self.style)),
                Span::styled(" ".repeat(pad), base),
            ])
        };
        pieces.into_iter().enumerate().map(row).collect()
    }
}

/// The reading form of a call: an edit as its diff, a to-do list as a list,
/// questions as questions. `None` for other tools, and for arguments that are
/// not what the tool takes: those are shown as they came.
fn form(tool: &str, args: &Value) -> Option<Vec<Said>> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let code = |mark: &'static str, text: &str, color| Said {
        mark: Span::styled(mark, Style::new().fg(color)),
        text: one_line(text, 4000),
        style: Style::new().fg(color),
        code: true,
    };
    // Nothing may be left out without a word, so not with an argument that the
    // form does not show.
    let only = |known: &[&str]| args.as_object().is_some_and(|all| all.keys().all(|key| known.contains(&key.as_str())));
    match tool {
        "edit_file" if only(&["path", "old_text", "new_text"]) => {
            let lines = diff_lines(text("old_text")?, text("new_text")?);
            let lines = lines.iter().map(|line| match line.kind {
                Kind::Same => code("  ", &line.text, DIM),
                Kind::Add => code("+ ", &line.text, GREEN),
                Kind::Del => code("- ", &line.text, RED),
            });
            Some(lines.collect())
        }
        "write_file" if only(&["path", "content"]) => {
            Some(text("content")?.lines().map(|line| code("+ ", line, GREEN)).collect())
        }
        "todo_write" => {
            let items: Vec<TodoItem> = serde_json::from_value(args.get("items")?.clone()).ok()?;
            Some(items.iter().flat_map(todo).collect())
        }
        "ask_user" => {
            let mut out = Vec::new();
            for question in ask_user::parse(args)? {
                out.push(Said {
                    mark: Span::styled("? ", Style::new().fg(AMBER)),
                    text: one_line(&question.question, 400),
                    style: Style::new(),
                    code: false,
                });
                out.extend(question.options.iter().map(|option| {
                    let about = one_line(&option.description, 400);
                    let label = one_line(&option.label, 100);
                    Said {
                        mark: Span::styled("  · ", Style::new().fg(FAINT)),
                        text: if about.trim().is_empty() { label } else { format!("{label}: {about}") },
                        style: Style::new().fg(DIM),
                        code: false,
                    }
                }));
            }
            Some(out)
        }
        _ => None,
    }
}

/// An item of the list with its check, in the colours of the side panel.
fn todo(item: &TodoItem) -> Vec<Said> {
    let (dot, dot_color, style) = match item.status {
        TodoStatus::Completed => ("● ", GREEN, Style::new().fg(DIM)),
        TodoStatus::InProgress => ("● ", AMBER, Style::new()),
        TodoStatus::Pending => ("○ ", DIM, Style::new()),
    };
    let mut out = vec![Said {
        mark: Span::styled(dot, Style::new().fg(dot_color)),
        text: one_line(&item.content, 1000),
        style,
        code: false,
    }];
    out.extend(item.check.as_ref().map(|check| Said {
        mark: Span::raw("  "),
        text: format!("check: {}", one_line(check, 1000)),
        style: Style::new().fg(FAINT),
        code: false,
    }));
    out
}

/// What a tool without a target of its own is about, for its one-line row.
pub(super) fn about(tool: &str, args: &Value) -> Option<String> {
    match tool {
        "todo_write" => {
            let items: Vec<TodoItem> = serde_json::from_value(args.get("items")?.clone()).ok()?;
            let done = items.iter().filter(|i| i.status == TodoStatus::Completed).count();
            Some(if items.is_empty() { "cleared".into() } else { format!("{done} of {} done", items.len()) })
        }
        "ask_user" => {
            let count = ask_user::parse(args)?.len();
            Some(format!("{count} question{}", if count == 1 { "" } else { "s" }))
        }
        _ => None,
    }
}

/// All the arguments, as text to wrap, without one that `title` shows whole.
fn whole_args(tool: &str, args: &Value, title: &str) -> Vec<String> {
    let Some(fields) = args.as_object() else {
        return vec![args.to_string()];
    };
    let in_title = |value: &Value| {
        let text = value.as_str().unwrap_or_default().trim();
        !text.is_empty() && !text.contains('\n') && title.contains(&one_line(text, 4000))
    };
    if tool == "bash"
        && let Some(command) = args["command"].as_str()
    {
        return if in_title(&args["command"]) { Vec::new() } else { vec![command.to_owned()] };
    }
    let shown = target_key(args);
    let fields = fields.iter().filter(|(key, value)| !(shown == Some(key.as_str()) && in_title(value)));
    let text = |(key, value): (&String, &Value)| {
        let key = one_line(key, 200);
        match value {
            Value::String(text) if !text.contains('\n') => format!("{key}: {text}"),
            Value::String(text) => format!("{key}:\n{}", indented(text)),
            Value::Array(_) | Value::Object(_) => {
                let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
                format!("{key}:\n{}", indented(&text))
            }
            _ => format!("{key}: {value}"),
        }
    };
    fields.map(text).collect()
}

fn indented(text: &str) -> String {
    text.split('\n').map(|line| format!("  {line}")).collect::<Vec<_>>().join("\n")
}

/// The argument that the one-line row shows.
fn target_key(args: &Value) -> Option<&'static str> {
    ["path", "command", "pattern", "query", "name"]
        .into_iter()
        .find(|key| args.get(key).is_some_and(Value::is_string))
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
    let said = target_key(args);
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
