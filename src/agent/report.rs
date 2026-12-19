//! What a worker did, as the log shows it (not as the worker says it).
//!
//! A manager that keeps its own context small reads a short report and acts on
//! it. A report written by the worker is a claim: "fixed, tests pass" costs the
//! worker nothing to write whether or not it is so. This is the record next to
//! the claim, computed from the worker's own events, which it cannot edit.
//!
//! NAIVE: only what the tools' events say. Whether an edit was the *right* one
//! is for the manager's own checks to show. Workers have no `bash`, so there is
//! no test result here; the manager runs the checks.

use std::collections::{BTreeMap, HashMap};

use super::events::{Event, EventPayload};

/// A short block of facts for the manager, to follow the worker's report.
pub fn facts(history: &[Event]) -> String {
    let mut calls: HashMap<&str, (&str, &serde_json::Value)> = HashMap::new();
    let mut changed: BTreeMap<String, u32> = BTreeMap::new();
    let (mut read, mut total, mut failed, mut refused_edits) = (0u32, 0u32, 0u32, 0u32);
    for event in history {
        match &event.payload {
            EventPayload::ToolCall { id, tool, args } => {
                calls.insert(id, (tool, args));
            }
            EventPayload::ToolResult { id, ok, .. } => {
                let Some((tool, args)) = calls.get(id.as_str()) else {
                    continue;
                };
                total += 1;
                failed += u32::from(!ok);
                let editing = matches!(*tool, "edit_file" | "write_file");
                if editing && *ok {
                    let path = args["path"].as_str().unwrap_or("?").to_owned();
                    *changed.entry(path).or_default() += 1;
                } else if editing {
                    refused_edits += 1;
                } else if *ok && matches!(*tool, "read_file") {
                    read += 1;
                }
            }
            _ => {}
        }
    }
    let files = if changed.is_empty() {
        "none".to_owned()
    } else {
        changed
            .iter()
            .map(|(path, n)| format!("{path} ({n} edit{})", if *n == 1 { "" } else { "s" }))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut text = format!(
        "--- forge's record of this worker, from its log and not its words ---\n\
         files changed: {files}\nfiles read: {read}\ntool calls: {total}, {failed} failed"
    );
    if refused_edits > 0 {
        text.push_str(&format!("\nedits that did not go through: {refused_edits}"));
    }
    text
}
