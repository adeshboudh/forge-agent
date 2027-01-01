//! Writing the tier 2 summary (ARCHITECTURE.md section 12.2).
//!
//! One extra model call, same provider and model as the run, no tools. The
//! older conversation goes in as a single serialized transcript, as in pi
//! (`docs/notes/compaction.md`), not as live history, as in Codex. That keeps
//! the request small by construction and lets us cut tool output. The price is
//! that it cannot reuse the prompt cache, so each summary is billed in full.
//! NAIVE: acceptable while summaries are rare.

use std::collections::HashSet;

use tokio_util::sync::CancellationToken;

use super::events::{Event, EventPayload};
use super::report;
use crate::providers::provider::{
    LlmProvider, ModelMessage, ModelRequest, ModelResponse, ModelStopReason, ModelUsage, ProviderError,
};

const SYSTEM: &str = "You write a context checkpoint for a coding agent that is running out of \
    context window. The agent will continue the work from your notes alone, so keep exact file \
    paths, function names, commands and error messages. Do not call tools. Do not continue the \
    conversation; summarize it.";

const FORMAT: &str = "Write the checkpoint in exactly this format, each section short:\n\
    ## Goal\nWhat the user asked for, in their terms.\n\
    ## Constraints and preferences\nWhat the user or project said to do or avoid, or (none).\n\
    ## Progress\nWhat is done, in progress and blocked.\n\
    ## Key decisions\nEach with its reason.\n\
    ## Unresolved errors\nFailures not yet fixed, with the exact message, or (none).\n\
    ## Next steps\nOrdered.";

const UPDATE: &str = "<previous-summary> is your earlier checkpoint. Update it with the new \
    conversation: keep what still matters, move finished work to done, drop what no longer \
    applies.";

/// Tool output is cut to this many characters in the transcript. pi uses the
/// same figure. Bounds the request however large the older history is.
const RESULT_LIMIT: usize = 2000;

/// Starts the computed file lists. Everything from here on is ours, not the
/// model's, so it is stripped before an old summary is sent back for updating.
const FILES_MARKER: &str = "\n\n## Files touched";

fn cut(text: &str) -> String {
    match text.char_indices().nth(RESULT_LIMIT) {
        None => text.to_owned(),
        Some((end, _)) => format!(
            "{}... [{} more characters]",
            &text[..end],
            text[end..].chars().count()
        ),
    }
}

/// A worker's report is cut like any output, but forge's record of what it
/// really did comes last and must not be what the cut removes.
fn cut_report(text: &str) -> String {
    let (words, record) = report::split(text);
    format!("{}\n{}", cut(words.trim_end()), cut(record))
}

/// The ids of the `subagent` calls.
fn subagent_calls(events: &[Event]) -> HashSet<&str> {
    events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolCall { id, tool, .. } if tool == "subagent" => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

fn transcript(events: &[Event]) -> String {
    let workers = subagent_calls(events);
    let mut out = String::new();
    for event in events {
        match &event.payload {
            EventPayload::UserMessage { text } => out.push_str(&format!("[User]: {text}\n")),
            EventPayload::WorkspaceUndo {
                restored, removed, ..
            } => out.push_str(&format!(
                "[User undid the last run's file changes]: put back {}; deleted {}\n",
                cut(&restored.join(", ")),
                cut(&removed.join(", "))
            )),
            EventPayload::TaskEnd { task, command, outcome, tail, .. } => out.push_str(&format!(
                "[Background task {task} ended]: `{command}`: {outcome}\n{}\n",
                cut(tail)
            )),
            EventPayload::HookRun {
                call_id: None,
                told: true,
                hook,
                output,
                ..
            } => out.push_str(&format!(
                "[The user's check `{hook}` failed]: {}\n",
                cut(output)
            )),
            EventPayload::AssistantMessage { text, .. } if !text.is_empty() => {
                out.push_str(&format!("[Assistant]: {text}\n"));
            }
            EventPayload::ToolCall { tool, args, .. } => {
                out.push_str(&format!("[Tool call]: {tool}({args})\n"));
            }
            EventPayload::ToolResult {
                id,
                ok,
                output,
                error,
                ..
            } => {
                let text = output.as_deref().or(error.as_deref()).unwrap_or_default();
                let label = if *ok { "Tool result" } else { "Tool error" };
                let text = if workers.contains(id.as_str()) {
                    cut_report(text)
                } else {
                    cut(text)
                };
                out.push_str(&format!("[{label}]: {text}\n"));
            }
            _ => {}
        }
    }
    out
}

/// Files the agent read and changed, from the calls themselves. Computed from
/// the whole log each time, which is why chained summaries lose none: pi has
/// to carry the lists forward because it keeps no complete record. A worker's
/// calls are in its own log, so its changes come from forge's record of it.
fn files_touched(events: &[Event]) -> String {
    let workers = subagent_calls(events);
    let (mut read, mut modified) = (Vec::new(), Vec::new());
    for event in events {
        if let EventPayload::ToolCall { tool, args, .. } = &event.payload
            && let Some(path) = args["path"].as_str()
        {
            match tool.as_str() {
                "read_file" => read.push(path),
                "edit_file" | "write_file" => modified.push(path),
                _ => {}
            }
        } else if let EventPayload::ToolResult {
            id, output, error, ..
        } = &event.payload
            && workers.contains(id.as_str())
            && let Some(text) = output.as_deref().or(error.as_deref())
        {
            modified.extend(report::changed_files(report::split(text).1));
        }
    }
    let unique = |paths: Vec<&str>, skip: &HashSet<&str>| -> Vec<String> {
        let mut seen = HashSet::new();
        paths
            .into_iter()
            .filter(|p| !skip.contains(p) && seen.insert(*p))
            .map(str::to_owned)
            .collect()
    };
    let modified_set: HashSet<&str> = modified.iter().copied().collect();
    let read = unique(read, &modified_set);
    let modified = unique(modified, &HashSet::new());

    let mut out = String::new();
    if !modified.is_empty() {
        out.push_str(&format!("\nModified: {}", modified.join(", ")));
    }
    if !read.is_empty() {
        out.push_str(&format!("\nRead: {}", read.join(", ")));
    }
    if out.is_empty() {
        out
    } else {
        format!("{FILES_MARKER}{out}")
    }
}

/// What came of asking for a summary.
pub struct Written {
    pub text: Result<String, ProviderError>,
    /// What the request used. Also there for an answer that was refused below:
    /// the provider bills that one too.
    pub usage: Option<ModelUsage>,
}

impl From<ProviderError> for Written {
    fn from(error: ProviderError) -> Self {
        Self { text: Err(error), usage: None }
    }
}

/// The text for a `context.checkpoint` that keeps everything from `cut_seq`.
///
/// Fails rather than returning a partial summary: a cut-off one would quietly
/// drop context, and the caller can carry on without it.
pub async fn write_checkpoint(
    provider: &dyn LlmProvider,
    model: &str,
    history: &[Event],
    cut_seq: u64,
    cancel: CancellationToken,
) -> Written {
    let Some(end) = history.iter().position(|e| e.seq == cut_seq) else {
        return ProviderError::Other("the checkpoint cut is not in the log".into()).into();
    };
    // Chain on the newest checkpoint: only what came after its cut is new.
    let previous = history.iter().rev().find_map(|e| match &e.payload {
        EventPayload::ContextCheckpoint {
            summary,
            first_kept_seq,
        } => Some((summary, *first_kept_seq)),
        _ => None,
    });
    let start = previous
        .and_then(|(_, seq)| history.iter().position(|e| e.seq == seq))
        .unwrap_or(0);

    let mut content = String::new();
    if let Some((summary, _)) = previous {
        let notes = summary.split(FILES_MARKER).next().unwrap_or(summary);
        content.push_str(&format!(
            "<previous-summary>\n{notes}\n</previous-summary>\n\n"
        ));
    }
    content.push_str(&format!(
        "<conversation>\n{}</conversation>\n\n{FORMAT}",
        transcript(&history[start..end])
    ));
    if previous.is_some() {
        content.push_str(&format!("\n\n{UPDATE}"));
    }

    let request = ModelRequest {
        messages: vec![
            ModelMessage::System {
                content: SYSTEM.into(),
            },
            ModelMessage::User { content },
        ],
        tools: Vec::new(),
        model: model.into(),
        max_tokens: None,
        effort: None,
    };
    let response = match provider.generate(request, cancel).await {
        Ok(response) => response,
        Err(error) => return error.into(),
    };
    Written {
        text: checked(&response).map(|text| format!("{text}{}", files_touched(&history[..end]))),
        usage: response.usage,
    }
}

/// The summary in the reply, if it is a whole one.
fn checked(response: &ModelResponse) -> Result<&str, ProviderError> {
    let text = response.text.trim();
    if response.stop_reason != ModelStopReason::Stop || !response.tool_calls.is_empty() {
        return Err(ProviderError::Other(format!(
            "the summary was not finished: {:?}",
            response.stop_reason
        )));
    }
    if text.is_empty() {
        return Err(ProviderError::Other("the summary was empty".into()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_check_survives_into_the_summary() {
        let event = Event {
            seq: 1,
            ts: String::new(),
            turn: 1,
            payload: EventPayload::HookRun {
                on: "Stop".into(),
                hook: "cargo test".into(),
                call_id: None,
                exit_code: Some(101),
                error: None,
                output: "2 failed".into(),
                duration_ms: 1,
                told: true,
            },
        };
        let text = transcript(&[event]);
        assert!(
            text.contains("cargo test") && text.contains("2 failed"),
            "{text}"
        );
    }
}
