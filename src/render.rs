//! Prints events. It decides how things look and nothing else.
//!
//! The answer goes to stdout and activity to stderr, so output can be piped.

use forge::agent::events::{Event, EventPayload, StopReason};

/// Model and file text can contain terminal escape sequences that rewrite the
/// screen, so control characters are dropped before printing.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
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
        EventPayload::ProjectInstructions { paths, .. } => {
            eprintln!("using {}", clean(&paths.join(", ")));
        }
        EventPayload::ToolCall { tool, args, .. } => {
            let args: String = args.to_string().chars().take(200).collect();
            eprintln!("> {} {}", clean(tool), clean(&args));
        }
        EventPayload::ToolResult { ok, error, .. } => {
            if !ok {
                eprintln!("  failed: {}", clean(error.as_deref().unwrap_or("")));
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
        | EventPayload::ApprovalRequired { .. }
        | EventPayload::ApprovalDecision { .. }
        | EventPayload::Usage { .. } => {}
    }
}
