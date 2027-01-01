//! Making a log that a dead process left behind safe to continue.
//!
//! A tool call and its result are two events, and nothing makes the pair
//! atomic: a crash between them leaves a call the model asked for with no
//! answer, and providers refuse such a history. This is the durable-execution
//! problem (Temporal's vocabulary): we cannot know whether the effect happened.
//!
//! We choose at-most-once. The call is never run again, because rerunning a
//! `bash` or `write_file` that had already taken effect is worse than telling
//! the model the truth and letting it check.

use std::collections::HashSet;

use crate::agent::events::{ApprovalChoice, Event, EventPayload};

const WAITING: &str = "not run: the session ended while this call was waiting for approval";
const DECLINED: &str = "not run: the user declined this call before the session ended";
const UNKNOWN: &str = "the session ended before this call's result was recorded. It may have run \
    completely, partly or not at all, so check before repeating it";

/// A failed result for every call that has none, with the turn of its call.
/// Empty when the log is whole.
pub fn answer_dangling_calls(history: &[Event]) -> Vec<(u32, EventPayload)> {
    let answered: HashSet<&str> = history
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let asked: HashSet<&str> = history
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ApprovalRequired { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let decision = |id: &str| {
        history.iter().find_map(|e| match &e.payload {
            EventPayload::ApprovalDecision {
                id: d, decision, ..
            } if d == id => Some(*decision),
            _ => None,
        })
    };

    history
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolCall { id, .. } if !answered.contains(id.as_str()) => {
                let error = match decision(id) {
                    Some(ApprovalChoice::Deny) => DECLINED,
                    // Asked and never answered: the call was still waiting.
                    None if asked.contains(id.as_str()) => WAITING,
                    // Approved, or needed no approval.
                    _ => UNKNOWN,
                };
                Some((
                    e.turn,
                    EventPayload::ToolResult {
                        id: id.clone(),
                        ok: false,
                        output: None,
                        error: Some(error.into()),
                        duration_ms: 0,
                        truncated: false,
                        site: None,
                        pictures: vec![],
                    },
                ))
            }
            _ => None,
        })
        .collect()
}
