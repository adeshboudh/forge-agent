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
    /// What the finish gate found when the model last tried to end the run.
    pub unfinished: Option<String>,
}

/// Command words that make a shell command count as a test run.
///
/// NAIVE: matched on the command's text. A script named `check.sh` is missed
/// and `echo pytest` is a false hit. The fix is for the model to name the
/// command of a step's check (docs/notes/goals-and-checks.md, part 3).
const TEST_WORDS: [&str; 12] = [
    "pytest",
    "unittest",
    "runtests",
    "tox",
    "cargo test",
    "cargo nextest",
    "go test",
    "npm test",
    "pnpm test",
    "yarn test",
    "make test",
    "mvn test",
];

/// Why this `todo_write` must be refused, when it marks an item completed
/// whose check has not passed since the last file edit. `None` when it may go
/// ahead.
///
/// Only an item that is newly completed is held to it: one already completed in
/// the current list stays so after later edits. A step is done when it was
/// shown, not for ever.
///
/// NAIVE: a file changed by a shell command (`sed -i`) is not seen as an edit,
/// and the check must match a past `bash` command exactly.
pub fn stale_check(history: &[Event], args: &Value) -> Option<String> {
    let items: Vec<TodoItem> = serde_json::from_value(args["items"].clone()).ok()?;
    let before = current_todos(history);
    let newly_done = |item: &&TodoItem| {
        item.status == TodoStatus::Completed
            && !before
                .iter()
                .any(|b| b.id == item.id && b.status == TodoStatus::Completed)
    };
    let wanted: Vec<(&str, &str)> = items
        .iter()
        .filter(newly_done)
        .filter_map(|i| Some((i.id.as_str(), i.check.as_deref()?)))
        .collect();
    if wanted.is_empty() {
        return None;
    }
    // For each command: has it succeeded since the last successful edit?
    let mut calls: std::collections::HashMap<&str, (&str, &Value)> = Default::default();
    let mut passed: std::collections::HashSet<String> = Default::default();
    for event in history {
        match &event.payload {
            EventPayload::ToolCall { id, tool, args } => {
                calls.insert(id, (tool, args));
            }
            EventPayload::ToolResult { id, ok: true, .. } => match calls.get(id.as_str()) {
                Some(("edit_file" | "write_file", _)) => passed.clear(),
                Some(("bash", args)) => {
                    if let Some(command) = args["command"].as_str() {
                        passed.insert(command.trim().to_owned());
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    let stale: Vec<String> = wanted
        .iter()
        .filter(|(_, command)| !passed.contains(command.trim()))
        .map(|(id, command)| format!("item {id}: `{command}`"))
        .collect();
    if stale.is_empty() {
        return None;
    }
    Some(format!(
        "Not recorded: these items have a check that has not succeeded since \
         your last file edit: {}. Run the check, and mark the item completed \
         once it passes.",
        stale.join("; ")
    ))
}

/// The finish gate (docs/notes/goals-and-checks.md, part 1): facts, read from
/// the log, that say the model is ending a run with work open. Empty when
/// there is nothing to say.
///
/// A missing test run is not a fact: a run that never ran tests may have had
/// none to run. Only a test run that is stale or failed counts.
pub fn unfinished(history: &[Event]) -> Vec<String> {
    let mut facts = Vec::new();
    let open = current_todos(history)
        .iter()
        .filter(|t| t.status != TodoStatus::Completed)
        .count();
    if open > 0 {
        facts.push(format!(
            "{open} item(s) on your TODO list are not finished."
        ));
    }

    let mut calls: std::collections::HashMap<&str, (&str, &Value)> = Default::default();
    // None: no test run yet. Some(true): the last one passed.
    let mut last_test: Option<bool> = None;
    let mut edited_since = false;
    for event in history {
        match &event.payload {
            EventPayload::ToolCall { id, tool, args } => {
                calls.insert(id, (tool, args));
            }
            EventPayload::ToolResult { id, ok, .. } => {
                let Some((tool, args)) = calls.get(id.as_str()) else {
                    continue;
                };
                match *tool {
                    "edit_file" | "write_file" if *ok => edited_since = true,
                    "bash" => {
                        let command = args["command"].as_str().unwrap_or("").to_lowercase();
                        if TEST_WORDS.iter().any(|w| command.contains(w)) {
                            last_test = Some(*ok);
                            edited_since = false;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    match last_test {
        Some(false) => facts.push("Your last test run failed.".into()),
        Some(true) if edited_since => {
            facts.push("You changed files after your last test run.".into());
        }
        _ => {}
    }
    facts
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
    if let Some(text) = &budget.unfinished {
        notes.push(text.clone());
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
