//! `todo_write`: the model's own checklist (ARCHITECTURE.md section 13.2).
//!
//! The tool changes nothing and remembers nothing. The call is the state: it
//! is already in the session log, so the runtime reads the latest list from
//! there, and resume and compaction need no second copy.
//!
//! Each call replaces the whole list, as in Codex's `update_plan` and Gemini
//! CLI's `write_todos`. Add and toggle actions (pi's example `todo`) cost fewer
//! tokens per update, but the model must then track ids across turns.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};

// The list is repeated in the reminder on every request, so it has to stay small.
const MAX_ITEMS: usize = 30;
const MAX_ID_CHARS: usize = 20;
const MAX_CONTENT_CHARS: usize = 200;
const MAX_CHECK_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TodoItem {
    /// Short label, unique in the list, such as "1". Keep it across updates.
    pub id: String,
    /// The task, as one line of at most 200 characters.
    pub content: String,
    pub status: TodoStatus,
    /// A shell command whose success shows this item is done, such as a test
    /// run. Optional. An item with one cannot be marked completed until the
    /// command has succeeded since the last file edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct TodoWriteArgs {
    /// The whole list, in order. It replaces the previous one; [] clears it.
    items: Vec<TodoItem>,
}

pub struct TodoWrite;

impl TypedTool for TodoWrite {
    type Args = TodoWriteArgs;

    fn name(&self) -> &'static str {
        "todo_write"
    }

    fn description(&self) -> &'static str {
        "Record your task list for the current work. Each call replaces the \
         whole list, so send every item, including finished ones. Use it when \
         a task needs three or more steps, or the user asks for several \
         things. Do not use it for a question or a change you can finish in \
         one or two steps. Keep one item in_progress while you work on it, and \
         mark it completed as soon as it is done, not in a batch at the end. \
         Mark an item completed only if it really is. \
         Give an item a check (a shell command, such as a test run) when one \
         can show it is done: it is refused as completed until that exact \
         command has run and succeeded since your last file edit."
    }

    // It touches neither the workspace nor anything outside it, so it is also
    // allowed in PLAN mode (section 10).
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn validate(&self, args: &TodoWriteArgs) -> Result<(), String> {
        check(&args.items)
    }

    async fn run(&self, args: TodoWriteArgs, _ctx: ToolContext) -> ToolOutcome {
        if args.items.is_empty() {
            // An empty result reads like a failure.
            return ToolOutcome::success("Todo list cleared.");
        }
        ToolOutcome::success(render(&args.items))
    }
}

/// The checklist, one line per item. Empty for an empty list.
pub fn render(items: &[TodoItem]) -> String {
    let lines: Vec<String> = items
        .iter()
        .map(|item| {
            let mark = match item.status {
                TodoStatus::Pending => ' ',
                TodoStatus::InProgress => '>',
                TodoStatus::Completed => 'x',
            };
            match &item.check {
                Some(command) => {
                    format!("[{mark}] {}: {} (check: {command})", item.id, item.content)
                }
                None => format!("[{mark}] {}: {}", item.id, item.content),
            }
        })
        .collect();
    lines.join("\n")
}

fn check(items: &[TodoItem]) -> Result<(), String> {
    if items.len() > MAX_ITEMS {
        return Err(format!(
            "items: {} items, the limit is {MAX_ITEMS}. Merge small steps or \
             drop completed ones.",
            items.len()
        ));
    }
    let mut ids = HashSet::new();
    let mut active = 0;
    for (i, item) in items.iter().enumerate() {
        line(&item.id, MAX_ID_CHARS).map_err(|why| format!("items[{i}].id: {why}"))?;
        line(&item.content, MAX_CONTENT_CHARS)
            .map_err(|why| format!("items[{i}].content: {why}"))?;
        if !ids.insert(item.id.as_str()) {
            return Err(format!(
                "items[{i}].id: \"{}\" is used twice. Give each item its own id.",
                item.id
            ));
        }
        if let Some(command) = &item.check {
            line(command, MAX_CHECK_CHARS).map_err(|why| format!("items[{i}].check: {why}"))?;
        }
        active += usize::from(item.status == TodoStatus::InProgress);
    }
    if active > 1 {
        return Err(format!(
            "items: {active} items are in_progress. Leave only the one you are \
             working on now and set the others to pending."
        ));
    }
    Ok(())
}

/// One printable line. A line break would forge checklist lines, and an escape
/// sequence could rewrite the user's terminal.
fn line(text: &str, max_chars: usize) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("is empty. Write some text.".into());
    }
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err("must be a single line, without tabs or control characters.".into());
    }
    let chars = text.chars().count();
    if chars > max_chars {
        return Err(format!(
            "{chars} characters, the limit is {max_chars}. Shorten it."
        ));
    }
    Ok(())
}
