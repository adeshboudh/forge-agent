//! Prints events. It decides how things look and nothing else.
//!
//! The answer goes to stdout and activity to stderr, so output can be piped.

use std::io::{IsTerminal, Stdout, Write, stdout};

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::tools::todo_write::{self, TodoItem};
use serde_json::Value;

/// Model and file text can contain terminal escape sequences that rewrite the
/// screen, so control characters are dropped before printing.
fn clean(text: &str) -> String {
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

/// Everything that will be acted on, in full: a person cannot approve what they
/// cannot see. Control characters are shown escaped, not dropped, so nothing
/// can hide.
fn preview(args: &Value) -> String {
    let visible = |text: &str| -> String {
        text.chars()
            .map(|c| match c {
                '\n' | '\t' => c.to_string(),
                c if c.is_control() || reorders_or_hides(c) => c.escape_default().to_string(),
                c => c.to_string(),
            })
            .collect()
    };
    let Some(fields) = args.as_object() else {
        return visible(&args.to_string());
    };
    let mut out = Vec::new();
    for (name, value) in fields {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        out.push(format!("  {name}:"));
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

fn show(payload: &EventPayload) {
    match payload {
        // Final answers go to stdout, in `Renderer::render`.
        EventPayload::AssistantMessage { text, .. } => eprintln!("{}", clean(text)),
        EventPayload::ApprovalRequired {
            tool, args, reason, ..
        } => {
            eprintln!("\n{} wants to run: {}", clean(tool), clean(reason));
            eprintln!("{}", preview(args));
            eprint!("Allow? [y/N] ");
        }
        EventPayload::ProjectInstructions { paths, .. } => {
            eprintln!("using {}", clean(&paths.join(", ")));
        }
        // The checklist is for the user as much as for the model.
        EventPayload::ToolCall { tool, args, .. }
            if tool == "todo_write"
                && let Ok(items) =
                    serde_json::from_value::<Vec<TodoItem>>(args["items"].clone()) =>
        {
            eprintln!("{}", clean(&todo_write::render(&items)));
        }
        EventPayload::ToolCall { tool, args, .. } => {
            let args: String = args.to_string().chars().take(200).collect();
            eprintln!("> {} {}", clean(tool), clean(&args));
        }
        EventPayload::ToolResult { ok, error, .. } => {
            if !ok {
                // Command output can be long; the model gets all of it.
                let start: Vec<&str> = error.as_deref().unwrap_or("").lines().take(5).collect();
                eprintln!("  failed: {}", clean(&start.join("\n  ")));
            }
        }
        EventPayload::ContextPruned { ids } => {
            eprintln!("context: removed {} old tool results", ids.len());
        }
        EventPayload::ContextCheckpoint { .. } => {
            eprintln!("context: summarized the earlier conversation");
        }
        EventPayload::Error { message, .. } => eprintln!("error: {}", clean(message)),
        EventPayload::RunEnd { reason } => {
            if *reason != StopReason::FinalResponse {
                eprintln!("stopped: {reason:?}");
            }
        }
        EventPayload::RunStart { .. }
        | EventPayload::SkillManifest { .. }
        | EventPayload::ContextReminder { .. }
        | EventPayload::UserMessage { .. }
        | EventPayload::AssistantDelta { .. }
        | EventPayload::ToolOutput { .. }
        | EventPayload::ApprovalDecision { .. }
        | EventPayload::Usage { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{Renderer, preview};
    use forge::agent::events::{Event, EventPayload};
    use serde_json::json;

    fn shown(live: bool) -> String {
        let delta = |text: &str| EventPayload::AssistantDelta { text: text.into() };
        // The order the loop really emits.
        let payloads = [
            delta("a"),
            delta("b"),
            EventPayload::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cost_usd: None,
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
}
