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
    pub turns_total: u32,
    /// Time left and the whole budget, when the run has a wall-clock limit.
    pub time: Option<(std::time::Duration, std::time::Duration)>,
    /// This is the turn with no tools: the model must report.
    pub wrap_up: bool,
    pub calls_left: u32,
    /// What the finish gate found when the model last tried to end the run.
    pub unfinished: Option<String>,
    /// The background tasks that are running, one line each.
    pub tasks: Vec<String>,
    /// Page looks are about to be dropped: what to write down first.
    pub leaving: Option<String>,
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

fn is_test(command: &str) -> bool {
    let command = command.to_lowercase();
    TEST_WORDS.iter().any(|w| command.contains(w))
}

/// Whether these arguments of `bash` start a background task.
fn in_background(args: &Value) -> bool {
    args["background"] == true
}

/// Whether the result of a `bash` call says only that the command goes on: it was
/// started in the background, or the person moved it there.
pub fn only_started(args: &Value, output: Option<&str>) -> bool {
    in_background(args) || output.is_some_and(|o| o.starts_with(crate::tasks::MOVED))
}

/// The commands that passed, given that `command` did: itself, and what stands
/// before an `&&`. Models like to write `check && echo PASS`, and that succeeds
/// only if the check did.
///
/// What follows the `&&` must be plain. After `|| true` or `; echo` the whole
/// succeeds when the check fails, and a single `&` at the end succeeds before
/// anything has run.
pub fn shown_by(command: &str) -> impl Iterator<Item = &str> {
    let command = command.trim();
    let before = command.match_indices("&&").filter_map(move |(at, _)| {
        let rest = command[at..].replace("&&", "");
        (!rest.contains(['|', ';', '&', '\n'])).then(|| command[..at].trim())
    });
    std::iter::once(command).chain(before)
}

/// Why this `todo_write` must be refused, when it marks an item completed
/// whose check has not passed since the last file edit. `None` when it may go
/// ahead.
///
/// Only an item that is newly completed is held to it: one already completed in
/// the current list stays so after later edits. A step is done when it was
/// shown, not for ever.
///
/// NAIVE: a file changed by a shell command (`sed -i`) is not seen as an edit,
/// and the check must be a past `bash` command, or the start of one that proves
/// it (`shown_by`).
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
    // Started in the background since the last edit. That says nothing yet.
    let mut started: std::collections::HashSet<&str> = Default::default();
    for event in history {
        match &event.payload {
            EventPayload::ToolCall { id, tool, args } => {
                calls.insert(id, (tool, args));
            }
            EventPayload::ToolResult { id, ok: true, output, .. } => match calls.get(id.as_str()) {
                Some(("edit_file" | "write_file", _)) => {
                    passed.clear();
                    started.clear();
                }
                Some(("bash", args)) if only_started(args, output.as_deref()) => {
                    started.extend(args["command"].as_str());
                }
                Some(("bash", args)) => {
                    if let Some(command) = args["command"].as_str() {
                        passed.extend(shown_by(command).map(str::to_owned));
                    }
                }
                _ => {}
            },
            EventPayload::TaskEnd { command, exit_code: Some(0), .. }
                if started.contains(command.as_str()) =>
            {
                passed.extend(shown_by(command).map(str::to_owned));
            }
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
         your last file edit: {}. Run that command as it is written (only \
         `&& ...` may follow it), and mark the item completed once it passes.",
        stale.join("; ")
    ))
}

/// Why this `todo_write` must be refused, when it rewrites the list to make
/// the work look smaller or its proof weaker: an open item dropped, or the
/// `check` of an item removed or swapped for another command. Without this the
/// model can leave a hard item out, or replace `cargo test` with `true`, and
/// then mark the rest done. `None` when the list may go ahead.
///
/// Only a list written in the current run is protected. A new run starts from
/// a person's message, and that person may be changing course; the model alone
/// cannot start one. A worker run again with an answer is a new run too.
///
/// NAIVE: rewording an open item ("fix the bug" to "look at the bug") is not
/// caught, and the check's command is judged by its text, so a different
/// command that proves less is only stopped if it is named in place of the
/// original. Production harnesses keep the plan out of the model's hands
/// (the manager owns it); here the model owns it and this is the fence.
pub fn tampered(history: &[Event], args: &Value) -> Option<String> {
    let items: Vec<TodoItem> = serde_json::from_value(args["items"].clone()).ok()?;
    let this_run = history
        .iter()
        .rposition(|e| matches!(e.payload, EventPayload::RunStart { .. }))
        .map_or(history, |i| &history[i..]);
    // The call being judged is already in the log; only a list that was
    // accepted earlier in this run counts.
    if current_todos(this_run).is_empty() {
        return None;
    }
    let mut problems = Vec::new();
    for old in current_todos(history) {
        let now = items.iter().find(|i| i.id == old.id);
        match now {
            None if old.status != TodoStatus::Completed => problems.push(format!(
                "item {} is not finished and cannot be dropped: finish it",
                old.id
            )),
            Some(new) if old.check.is_some() && new.check != old.check => problems.push(format!(
                "item {} keeps its check `{}`: it cannot be removed or changed",
                old.id,
                old.check.as_deref().unwrap_or_default()
            )),
            _ => {}
        }
    }
    if problems.is_empty() {
        return None;
    }
    Some(format!(
        "Not recorded: {}. If the plan really changed, say so to the user and \
         let them start a new turn.",
        problems.join("; ")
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
    // Red then green: a test file written in this run, and whether a test run
    // failed after it was first written.
    let mut test_written = false;
    let mut red_seen = false;
    for event in history {
        match &event.payload {
            EventPayload::ToolCall { id, tool, args } => {
                calls.insert(id, (tool, args));
            }
            EventPayload::ToolResult { id, ok, output, .. } => {
                let Some((tool, args)) = calls.get(id.as_str()) else {
                    continue;
                };
                match *tool {
                    "edit_file" | "write_file" if *ok => {
                        edited_since = true;
                        // NAIVE: a path with "test" in it is a test file. It
                        // misses `spec/` and `check.py`, and hits `latest.rs`.
                        let path = args["path"].as_str().unwrap_or("").to_lowercase();
                        if path.contains("test") && !test_written {
                            test_written = true;
                            red_seen = false;
                        }
                    }
                    // The result says only that it started; `task.end` has the rest.
                    "bash" if *ok && only_started(args, output.as_deref()) => {
                        if is_test(args["command"].as_str().unwrap_or("")) {
                            edited_since = false;
                        }
                    }
                    "bash" => {
                        let command = args["command"].as_str().unwrap_or("");
                        if is_test(command) {
                            last_test = Some(*ok);
                            edited_since = false;
                            if test_written && !*ok {
                                red_seen = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            EventPayload::TaskEnd { command, exit_code: Some(code), person: false, .. } if is_test(command) => {
                last_test = Some(*code == 0);
                red_seen |= test_written && *code != 0;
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
    // The only way to know a test checks the change is to have seen it fail
    // first. This sees runs made by this agent only: a worker's runs are in its
    // own log, so for a manager this means the manager's own red run.
    if last_test == Some(true) && test_written && !red_seen {
        facts.push(
            "You wrote a test and it passed, but no test run failed after you wrote it, so it \
             may not test the change. Show it failing first."
                .into(),
        );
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
        // The others change nothing about what the model should do.
        PermissionMode::Work | PermissionMode::Auto | PermissionMode::Bypass => {}
    }
    let todos = current_todos(history);
    if todos.iter().any(|t| t.status != TodoStatus::Completed) {
        notes.push(format!("Your TODO list:\n{}", render(&todos)));
    }
    if !budget.tasks.is_empty() {
        notes.push(format!(
            "Running in the background (you are told when one ends, so do not wait or poll):\n{}",
            budget.tasks.join("\n")
        ));
    }
    if let Some(text) = &budget.unfinished {
        notes.push(text.clone());
    }
    if let Some(text) = &budget.leaving {
        notes.push(text.clone());
    }
    if budget.wrap_up {
        notes.push(
            "You are nearly out of turns, so no tools are offered on this one. Do not plan \
             more work. Say what is done and what is not, plainly."
                .into(),
        );
    } else if budget.turns_left == 1 {
        notes.push("This is your last turn: answer now, without calling tools.".into());
    } else if budget.turns_left * 5 <= budget.turns_total && budget.turns_left > FEW_TURNS {
        // The point of an early note: at the last turn nothing can be acted on.
        let open = unfinished(history);
        let open = if open.is_empty() {
            String::new()
        } else {
            format!(" Open: {}", open.join(" "))
        };
        notes.push(format!(
            "You have used 80% of your turns ({} left). Stop exploring. Finish the change you \
             have, run its check, and answer.{open}",
            budget.turns_left
        ));
    } else if budget.turns_left <= FEW_TURNS {
        notes.push(format!("Only {} turns are left.", budget.turns_left));
    }
    if let Some((left, total)) = budget.time
        && left * 5 <= total
    {
        let open = unfinished(history);
        let open = if open.is_empty() {
            String::new()
        } else {
            format!(" Open: {}", open.join(" "))
        };
        notes.push(format!(
            "About {} minute(s) of your time are left, then the run is stopped and whatever \
             is on disk is what you hand in. Finish the change you have and run its check.{open}",
            left.as_secs().div_ceil(60)
        ));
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
