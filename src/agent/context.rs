//! Turns the event log into what the model sees (ARCHITECTURE.md section 13).
//!
//! The log is the only history. Nothing keeps a second message list that could
//! drift from it, so resume comes almost for free.
//!
//! NAIVE: sends everything. Compaction and token budgets come later, as does
//! loading `AGENTS.md`.

use super::events::{Event, EventPayload};
use crate::providers::provider::{ModelMessage, ModelToolCall};

pub const SYSTEM_PROMPT: &str = "You are forge, a coding agent working inside the user's \
    repository. Use the tools to inspect it before answering. Answer concisely.";

pub fn build_messages(history: &[Event]) -> Vec<ModelMessage> {
    let mut messages = vec![ModelMessage::System {
        content: SYSTEM_PROMPT.into(),
    }];
    // The assistant message of the turn being rebuilt, as (turn, index).
    let mut open: Option<(u32, usize)> = None;

    for event in history {
        match &event.payload {
            EventPayload::UserMessage { text } => {
                open = None;
                messages.push(ModelMessage::User {
                    content: text.clone(),
                });
            }
            EventPayload::AssistantMessage { text, .. } => {
                open = Some((event.turn, messages.len()));
                messages.push(ModelMessage::Assistant {
                    content: text.clone(),
                    tool_calls: Vec::new(),
                });
            }
            EventPayload::ToolCall { id, tool, args } => {
                let index = match open {
                    Some((turn, index)) if turn == event.turn => index,
                    // A turn with calls and no text.
                    _ => {
                        open = Some((event.turn, messages.len()));
                        messages.push(ModelMessage::Assistant {
                            content: String::new(),
                            tool_calls: Vec::new(),
                        });
                        messages.len() - 1
                    }
                };
                if let ModelMessage::Assistant { tool_calls, .. } = &mut messages[index] {
                    tool_calls.push(ModelToolCall {
                        id: id.clone(),
                        name: tool.clone(),
                        args: args.clone(),
                    });
                }
            }
            EventPayload::ToolResult {
                id,
                ok,
                output,
                error,
                ..
            } => messages.push(ModelMessage::Tool {
                tool_call_id: id.clone(),
                content: output.clone().or_else(|| error.clone()).unwrap_or_default(),
                ok: *ok,
            }),
            // A new run restarts turn numbers.
            EventPayload::RunStart { .. } => open = None,
            EventPayload::RunEnd { .. }
            | EventPayload::AssistantDelta { .. }
            | EventPayload::ToolOutput { .. }
            | EventPayload::ApprovalRequired { .. }
            | EventPayload::ApprovalDecision { .. }
            | EventPayload::Usage { .. }
            | EventPayload::Error { .. } => {}
        }
    }
    messages
}
