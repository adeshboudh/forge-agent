//! Prints events. It decides how things look and nothing else.
//!
//! The answer goes to stdout and activity to stderr, so output can be piped.

use std::io::{IsTerminal, Stdout, Write, stdout};
use std::time::{Duration, SystemTime};

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::session::list::Listed;
use forge::tools::todo_write::{self, TodoItem};
use serde_json::Value;

/// Model and file text can contain terminal escape sequences that rewrite the
/// screen, so control characters are dropped before printing.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// Unicode characters that are not "control" characters but still change what
/// the reader sees: direction overrides reorder text ("Trojan Source") and
/// zero-width characters vanish.
fn reorders_or_hides(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// Text with what a terminal would act on, or not show, spelled out.
pub fn visible(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => c.to_string(),
            c if c.is_control() || reorders_or_hides(c) => c.escape_default().to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// Everything that will be acted on, in full: a person cannot approve what they
/// cannot see. Control characters are shown escaped, not dropped, so nothing
/// can hide.
pub fn preview(args: &Value) -> String {
    let Some(fields) = args.as_object() else {
        return visible(&args.to_string());
    };
    let mut out = Vec::new();
    for (name, value) in fields {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        out.push(format!("  {}:", visible(name)));
        out.extend(visible(&text).split('\n').map(|line| format!("  | {line}")));
    }
    out.join("\n")
}

/// Streams to a person watching. Piped output gets only the final answer, so
/// text is shown as it arrives only when stdout is a terminal.
pub struct Renderer<W> {
    out: W,
    live: bool,
    /// Whether the current message is already on screen.
    streamed: bool,
}

impl Renderer<Stdout> {
    pub fn stdout() -> Self {
        let out = stdout();
        let live = out.is_terminal();
        Self::new(out, live)
    }
}

impl<W: Write> Renderer<W> {
    fn new(out: W, live: bool) -> Self {
        Self {
            out,
            live,
            streamed: false,
        }
    }

    /// A closed pipe is not worth stopping the agent for, so write errors are
    /// ignored.
    pub fn render(&mut self, event: &Event) {
        match &event.payload {
            EventPayload::AssistantDelta { text } if self.live => {
                let _ = write!(self.out, "{}", clean(text));
                let _ = self.out.flush();
                self.streamed = true;
            }
            // Arrives between the last delta and the whole message, and shows
            // nothing, so it must not end the streamed line.
            EventPayload::Usage { .. } => {}
            EventPayload::AssistantMessage { .. } if self.streamed => {
                let _ = writeln!(self.out);
                self.streamed = false;
            }
            payload => {
                // A reply that broke off still needs its line ended.
                if std::mem::take(&mut self.streamed) {
                    let _ = writeln!(self.out);
                }
                match payload {
                    EventPayload::AssistantMessage {
                        text,
                        is_final: true,
                    } => {
                        let _ = writeln!(self.out, "{}", clean(text));
                    }
                    other => show(other),
                }
            }
        }
    }
}

/// What an event looks like as text, one string per `eprintln!`, so the CLI
/// and the terminal view say the same thing. A string may hold newlines.
/// The approval's `Allow? [y/N]` prompt is not here: it is the CLI's way of
/// asking, and the terminal view asks its own way.
pub fn describe(payload: &EventPayload) -> Vec<String> {
    match payload {
        // Final answers go to stdout, in `Renderer::render`.
        EventPayload::AssistantMessage { text, .. } => vec![clean(text)],
        EventPayload::ApprovalRequired {
            tool, args, reason, ..
        } => vec![
            format!("\n{} wants to run: {}", clean(tool), clean(reason)),
            preview(args),
        ],
        EventPayload::ProjectInstructions { paths, .. } => {
            vec![format!("using {}", clean(&paths.join(", ")))]
        }
        // The checklist is for the user as much as for the model.
        EventPayload::ToolCall { tool, args, .. }
            if tool == "todo_write"
                && let Ok(items) =
                    serde_json::from_value::<Vec<TodoItem>>(args["items"].clone()) =>
        {
            vec![clean(&todo_write::render(&items))]
        }
        EventPayload::ToolCall { tool, args, .. } => {
            let args: String = args.to_string().chars().take(200).collect();
            vec![format!("> {} {}", clean(tool), clean(&args))]
        }
        EventPayload::ToolResult {
            ok: false, error, ..
        } => {
            // Command output can be long; the model gets all of it.
            let start: Vec<&str> = error.as_deref().unwrap_or("").lines().take(5).collect();
            vec![format!("  failed: {}", clean(&start.join("\n  ")))]
        }
        EventPayload::ContextPruned { ids } => {
            vec![format!("context: removed {} old tool results", ids.len())]
        }
        EventPayload::ContextCheckpoint { .. } => {
            vec!["context: summarized the earlier conversation".into()]
        }
        EventPayload::Error { message, .. } => vec![format!("error: {}", clean(message))],
        EventPayload::SubagentStart {
            session, profile, ..
        } => {
            vec![format!("sub-agent {}: {}", clean(profile), clean(session))]
        }
        EventPayload::WorkspaceUndo {
            restored, removed, ..
        } => vec![format!(
            "undone: {} put back, {} deleted",
            restored.len(),
            removed.len()
        )],
        EventPayload::TaskEnd { command, outcome, person: true, .. } => {
            vec![format!("! {}: {outcome}", clean(command))]
        }
        EventPayload::TaskEnd { task, command, outcome, .. } => {
            vec![format!("background task {task} ended, {outcome}: {}", clean(command))]
        }
        // Silence is success. A complaint shows what the model was told.
        EventPayload::HookRun {
            hook,
            exit_code,
            error,
            output,
            told,
            ..
        } => match (error, exit_code) {
            (Some(why), _) => vec![format!("hook {}: {}", clean(hook), clean(why))],
            (None, Some(0)) => Vec::new(),
            (None, code) => {
                let sent = if *told { ", sent to the model" } else { "" };
                let mut text = format!("hook {}: exit code {}{sent}", hook, code.unwrap_or(-1));
                for line in output.lines().take(5) {
                    text.push_str("\n  ");
                    text.push_str(line);
                }
                vec![clean(&text)]
            }
        },
        EventPayload::ModeChange { from, to } => {
            vec![format!("mode: {} to {}", clean(from), clean(to))]
        }
        EventPayload::SessionRename { name } => vec![format!("named: {}", clean(name))],
        EventPayload::RunOpen { facts } => {
            let mut lines = vec!["left open:".to_owned()];
            lines.extend(facts.iter().map(|f| format!("  - {}", clean(f))));
            lines
        }
        EventPayload::RunEnd { reason } if *reason != StopReason::FinalResponse => {
            vec![format!("stopped: {reason:?}")]
        }
        EventPayload::RunEnd { .. }
        | EventPayload::ToolResult { .. }
        | EventPayload::RunStart { .. }
        | EventPayload::WorkspaceSnapshot { .. }
        | EventPayload::SkillManifest { .. }
        | EventPayload::ContextReminder { .. }
        | EventPayload::UserMessage { .. }
        | EventPayload::AssistantDelta { .. }
        | EventPayload::ToolOutput { .. }
        | EventPayload::ApprovalDecision { .. }
        | EventPayload::Usage { .. } => Vec::new(),
    }
}

fn show(payload: &EventPayload) {
    for line in describe(payload) {
        eprintln!("{line}");
    }
    if let EventPayload::ApprovalRequired {
        can_remember,
        covers,
        ..
    } = payload
    {
        let choices = match covers {
            Some(place) if *can_remember => {
                format!(
                    "[y] once  [a] always this session: {}  [N] no:",
                    clean(place)
                )
            }
            Some(place) => {
                format!("[y] yes, this session: {}  [N] no:", clean(place))
            }
            None if *can_remember => {
                "[y] once  [a] always, this command in this folder  [N] no:".to_owned()
            }
            _ => "[y/N]".to_owned(),
        };
        eprint!("Allow? {choices} ");
    }
}

/// "5m", "3h", "2d": the coarsest unit that fits, since the point is telling a
/// live session from one left alone last week.
pub fn age(since: Duration) -> String {
    let secs = since.as_secs();
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// The first line only, safe to print, cut to `max` characters. Session text
/// came from a model or a file, and a table row must stay one row.
pub fn one_line(text: &str, max: usize) -> String {
    let safe: String = clean(text)
        .chars()
        .filter(|c| !reorders_or_hides(*c))
        .collect();
    let line = safe.lines().next().unwrap_or("").replace('\t', " ");
    if line.chars().count() <= max {
        return line;
    }
    let cut: String = line.chars().take(max - 1).collect();
    format!("{cut}…")
}

/// Text pasted into the prompt: keeps the line breaks (they are part of what
/// was pasted), turns tabs into spaces, and drops what `one_line` drops: control
/// characters and the ones that reorder or hide. A terminal sends `\r\n` or
/// `\r` for a break, so those become `\n`.
pub fn paste_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .chars()
        .filter(|c| (!c.is_control() || *c == '\n') && !reorders_or_hides(*c))
        .collect()
}

/// The `forge ps` table. One unreadable log is a row saying so, not an error.
pub fn session_table(sessions: &[Listed], now: SystemTime) -> String {
    if sessions.is_empty() {
        return "no sessions\n".into();
    }
    let rows: Vec<[String; 5]> = sessions
        .iter()
        .map(|listed| {
            let id = one_line(&listed.id, 40);
            let age = age(now.duration_since(listed.modified).unwrap_or_default());
            match &listed.summary {
                Ok(s) => [
                    id,
                    s.state.label().into(),
                    age,
                    one_line(s.name.as_deref().unwrap_or(""), 50),
                    one_line(s.cwd.as_deref().unwrap_or(""), 200),
                ],
                Err(error) => [
                    id,
                    "unreadable".into(),
                    age,
                    one_line(&error.to_string(), 50),
                    String::new(),
                ],
            }
        })
        .collect();

    let header = ["ID", "STATE", "AGE", "NAME", "CWD"].map(String::from);
    // The last column is not padded, so a long path cannot widen the others.
    let widths: [usize; 4] = std::array::from_fn(|i| {
        rows.iter()
            .chain(std::iter::once(&header))
            .map(|row| row[i].chars().count())
            .max()
            .unwrap_or(0)
    });
    let mut out = String::new();
    for row in std::iter::once(&header).chain(&rows) {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(widths) {
            line.push_str(&format!("{cell:<width$}  "));
        }
        line.push_str(&row[4]);
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn pasted_text_keeps_its_breaks_and_loses_what_could_rewrite_the_screen() {
        assert_eq!(paste_text("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(paste_text("a\tb"), "a    b");
        // An escape sequence and a direction override are dropped.
        assert_eq!(paste_text("x\u{1b}[2Jy\u{202e}z"), "x[2Jyz");
    }

    use std::time::{Duration, SystemTime};

    use super::{Renderer, age, paste_text, preview, session_table};
    use forge::agent::events::{Event, EventPayload};
    use forge::session::SessionError;
    use forge::session::list::Listed;
    use forge::session::state::{SessionState, Summary};
    use serde_json::json;

    fn listed(id: &str, state: SessionState, cwd: &str, prompt: &str) -> Listed {
        Listed {
            id: id.into(),
            modified: SystemTime::now(),
            summary: Ok(Summary {
                state,
                name: Some(prompt.into()),
                cwd: Some(cwd.into()),
                prompt: Some(prompt.into()),
                model: None,
                turn: 0,
                context_window: None,
                context_tokens: None,
                recent: Vec::new(),
            }),
        }
    }

    fn table(rows: &[Listed]) -> String {
        session_table(rows, SystemTime::now())
    }

    fn shown(live: bool) -> String {
        let delta = |text: &str| EventPayload::AssistantDelta { text: text.into() };
        // The order the loop really emits.
        let payloads = [
            delta("a"),
            delta("b"),
            EventPayload::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_tokens: None,
                cost_usd: None,
                summary: false,
            },
            EventPayload::AssistantMessage {
                text: "ab".into(),
                is_final: true,
            },
        ];
        let mut renderer = Renderer::new(Vec::new(), live);
        for (seq, payload) in payloads.into_iter().enumerate() {
            renderer.render(&Event {
                seq: seq as u64,
                ts: String::new(),
                turn: 1,
                payload,
            });
        }
        String::from_utf8(renderer.out).unwrap()
    }

    #[test]
    fn a_streamed_answer_is_shown_once() {
        assert_eq!(shown(true), "ab\n");
        assert_eq!(shown(false), "ab\n");
    }

    #[test]
    fn an_approval_preview_hides_nothing() {
        let shown = preview(&json!({"content": "ok\u{1b}[2K\u{202e}txt\u{200b}\nlast"}));
        for hidden in ['\u{1b}', '\u{202e}', '\u{200b}'] {
            assert!(!shown.contains(hidden), "{shown:?}");
        }
        assert!(shown.contains("\\u{202e}"), "{shown}");
        assert!(shown.ends_with("  | last"), "{shown}");
    }

    /// An argument's *name* is the model's text too, and a person approving a
    /// call reads it.
    #[test]
    fn an_approval_preview_escapes_argument_names_too() {
        let shown = preview(&json!({"na\u{1b}[2Jme\u{202e}": "x"}));
        for hidden in ['\u{1b}', '\u{202e}'] {
            assert!(!shown.contains(hidden), "{shown:?}");
        }
        assert!(shown.contains("\\u{1b}"), "{shown}");
    }

    #[test]
    fn ages_are_short() {
        let at = |secs| age(Duration::from_secs(secs));
        assert_eq!(at(0), "0s");
        assert_eq!(at(59), "59s");
        assert_eq!(at(60), "1m");
        assert_eq!(at(3599), "59m");
        assert_eq!(at(3600), "1h");
        assert_eq!(at(86_399), "23h");
        assert_eq!(at(86_400 * 3), "3d");
    }

    #[test]
    fn the_table_has_a_header_and_a_row_per_session() {
        let out = table(&[
            listed("s1", SessionState::Completed, "/work/repo", "add a test"),
            listed("s2", SessionState::Interrupted, "/work/other", "fix it"),
        ]);
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(lines.len(), 3, "{out}");
        assert!(lines[0].starts_with("ID") && lines[0].contains("STATE"));
        assert!(lines[1].contains("s1") && lines[1].contains("completed"));
        assert!(lines[1].contains("add a test") && lines[1].contains("/work/repo"));
        assert!(lines[2].contains("interrupted"));
    }

    #[test]
    fn text_from_old_sessions_cannot_rewrite_the_screen() {
        let row = listed(
            "s1",
            SessionState::Completed,
            "/a\u{1b}[31m",
            "\u{1b}[2Jinnocent\nsecond line",
        );
        let out = table(&[row]);
        assert!(!out.contains('\u{1b}'), "raw escape reached the terminal");
        assert_eq!(out.lines().count(), 2, "a prompt with a newline is one row");
        assert!(!out.contains("second line"), "only the first line is shown");
    }

    #[test]
    fn long_prompts_are_cut_and_unreadable_logs_say_why() {
        let long = listed("long", SessionState::Completed, "/a", &"word ".repeat(100));
        let bad = Listed {
            id: "bad".into(),
            modified: SystemTime::now(),
            summary: Err(SessionError("bad line 1 in /x/bad.jsonl".into())),
        };
        let out = table(&[long, bad]);
        assert!(out.lines().all(|l| l.chars().count() < 200), "{out}");
        let row = out.lines().find(|l| l.contains("bad")).unwrap();
        assert!(
            row.contains("unreadable") && row.contains("bad line 1"),
            "{row}"
        );
    }

    #[test]
    fn an_empty_listing_says_so() {
        assert!(table(&[]).contains("no sessions"));
    }
}
