//! Late reminders (ARCHITECTURE.md section 13.1): short notes placed after the
//! history, for this request only.
//!
//! State that changes during a session cannot go in the system prompt, because
//! changing the start of the prompt throws away the provider's cache. A note at
//! the very end costs a few tokens and keeps the cache.
//!
//! NAIVE: does not notice files changed outside the session, and has no token
//! or cost budget to warn about.

use serde_json::Value;

use super::events::{Event, EventPayload};
use crate::security::permissions::PermissionMode;
use crate::tools::todo_write::{TodoItem, TodoStatus, render};

/// Warn once this few are left, counting the current one.
const FEW_TURNS: u32 = 5;
const FEW_CALLS: u32 = 10;

/// The list from the last `todo_write` that succeeded. It is read from the log
/// rather than held in the tool, so it survives a resume.
fn current_todos(history: &[Event]) -> Vec<TodoItem> {
    let mut todos = Vec::new();
    let mut pending: Option<(&str, &Value)> = None;
    for event in history {
        match &event.payload {
            EventPayload::ToolCall { id, tool, args } if tool == "todo_write" => {
                pending = Some((id, args));
            }
            EventPayload::ToolResult { id, ok, .. } => {
                if let Some((waiting, args)) = pending
                    && waiting == id
                {
                    if *ok && let Ok(items) = serde_json::from_value(args["items"].clone()) {
                        todos = items;
                    }
                    pending = None;
                }
            }
            _ => {}
        }
    }
    todos
}

pub struct Budget {
    pub turns_left: u32,
    pub calls_left: u32,
}

/// `None` when there is nothing the model needs to hear.
pub fn reminder(history: &[Event], mode: PermissionMode, budget: &Budget) -> Option<String> {
    let mut notes = Vec::new();
    match mode {
        PermissionMode::Plan => notes.push(
            "PLAN mode: changes and commands are refused. Investigate and describe a plan.".into(),
        ),
        // The default, and `full` and `sandbox` change nothing about what the
        // model should do.
        PermissionMode::Work | PermissionMode::Full | PermissionMode::Sandbox => {}
    }
    let todos = current_todos(history);
    if todos.iter().any(|t| t.status != TodoStatus::Completed) {
        notes.push(format!("Your TODO list:\n{}", render(&todos)));
    }
    if budget.turns_left == 1 {
        notes.push("This is your last turn: answer now, without calling tools.".into());
    } else if budget.turns_left <= FEW_TURNS {
        notes.push(format!("Only {} turns are left.", budget.turns_left));
    }
    if budget.calls_left <= FEW_CALLS {
        notes.push(format!("Only {} tool calls are left.", budget.calls_left));
    }
    if notes.is_empty() {
        return None;
    }
    Some(format!(
        "<system-reminder>\nA note from forge, not from the user.\n{}\n</system-reminder>",
        notes.join("\n")
    ))
}
