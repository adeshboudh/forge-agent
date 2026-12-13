//! Prints events. It decides how things look and nothing else.
//!
//! The answer goes to stdout and activity to stderr, so output can be piped.

use forge::agent::events::{Event, EventPayload, StopReason};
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

pub fn render(event: &Event) {
    match &event.payload {
        EventPayload::AssistantMessage { text, is_final } => {
            if *is_final {
                println!("{}", clean(text));
            } else {
                eprintln!("{}", clean(text));
            }
        }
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
        EventPayload::Error { message, .. } => eprintln!("error: {}", clean(message)),
        EventPayload::RunEnd { reason } => {
            if *reason != StopReason::FinalResponse {
                eprintln!("stopped: {reason:?}");
            }
        }
        EventPayload::RunStart { .. }
        | EventPayload::UserMessage { .. }
        | EventPayload::AssistantDelta { .. }
        | EventPayload::ToolOutput { .. }
        | EventPayload::ApprovalDecision { .. }
        | EventPayload::Usage { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::preview;
    use serde_json::json;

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
