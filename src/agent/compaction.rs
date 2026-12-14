//! Compaction tier 1 (ARCHITECTURE.md section 12.2): choose which old tool
//! results to stop sending. No model call.
//!
//! Prior art, see `docs/notes/compaction.md`: pi keeps the newest
//! `keepRecentTokens` and cuts before that; Anthropic's `clear_tool_uses` has
//! `clear_at_least` so a cache-breaking edit is worth its price.
//!
//! This only decides. The caller records the answer as `context.pruned`, and
//! `context::build_messages` applies it.

use std::collections::{HashMap, HashSet};

use super::events::{Event, EventPayload};

/// Tools whose output can be had again by repeating the call. `bash` is left
/// out because rerunning a command is neither safe nor reproducible, and
/// `load_skill` because its output is instructions, not data.
/// NAIVE: a fixed list. Tools declaring this themselves comes when there are
/// enough of them to be annoying.
const RERUNNABLE: [&str; 4] = ["read_file", "grep", "find_files", "list_directory"];

#[derive(Debug, Clone, Copy)]
pub struct PrunePolicy {
    /// Recent history kept whole. A floor, not a cap: the newest turn is
    /// kept even when it alone is larger.
    pub keep_recent_tokens: usize,
    /// Every prune changes the prefix and so breaks the provider's cache once.
    /// Below this saving it is not worth doing.
    pub clear_at_least: usize,
}

/// When and how much to prune. Absent from the run config means never: the
/// provider does not report its window, so a default would be a guess.
#[derive(Debug, Clone, Copy)]
pub struct CompactionConfig {
    /// The model's context window in tokens.
    pub context_window: u64,
    pub policy: PrunePolicy,
}

impl CompactionConfig {
    /// NAIVE: the tail (pi's `keepRecentTokens`) and the minimum saving (the
    /// example in Anthropic's context-editing docs) are borrowed, not tuned.
    pub fn new(context_window: u64) -> Self {
        Self {
            context_window,
            policy: PrunePolicy {
                keep_recent_tokens: 20_000,
                clear_at_least: 5_000,
            },
        }
    }

    /// 75% of the window (section 12.2).
    fn threshold(&self) -> u64 {
        self.context_window / 4 * 3
    }
}

/// Ids to prune now, or empty. Call before each model request.
///
/// The provider reports the size of the request it just served, so the
/// newest results are not counted: this fires about a turn late. A `usage`
/// older than the last prune describes a prompt that no longer exists, so it
/// is ignored, and nothing happens until the next reply brings a fresh one.
pub fn prune_if_over(history: &[Event], config: &CompactionConfig) -> Vec<String> {
    let measured = history.iter().rev().find_map(|e| match &e.payload {
        EventPayload::Usage { input_tokens, .. } => Some(Some(*input_tokens)),
        EventPayload::ContextPruned { .. } => Some(None),
        _ => None,
    });
    match measured {
        Some(Some(used)) if used >= config.threshold() => plan_prune(history, &config.policy),
        _ => Vec::new(),
    }
}

/// NAIVE: 4 characters to a token, as pi does. A tokenizer, or the provider's
/// own `usage` numbers, would be closer.
fn tokens(payload: &EventPayload) -> usize {
    let chars = match payload {
        EventPayload::UserMessage { text } | EventPayload::AssistantMessage { text, .. } => {
            text.len()
        }
        EventPayload::ToolCall { args, .. } => args.to_string().len(),
        EventPayload::ToolResult { output, error, .. } => {
            output.as_deref().or(error.as_deref()).map_or(0, str::len)
        }
        _ => 0,
    };
    chars.div_ceil(4)
}

/// Ids of the tool results to prune, oldest first. Empty means do nothing.
pub fn plan_prune(history: &[Event], policy: &PrunePolicy) -> Vec<String> {
    let Some(last) = history.last() else {
        return Vec::new();
    };

    // The newest turn's results have not reached the model yet, so they
    // cannot be pruned whatever the budget says. Turn numbers restart with
    // each run, so a run start also ends the turn.
    let latest_turn_start = history
        .iter()
        .rposition(|e| matches!(e.payload, EventPayload::RunStart { .. }) || e.turn != last.turn)
        .map_or(0, |i| i + 1);

    // Walk back until the recent tail is as large as asked.
    let mut seen = 0;
    let mut tail_start = 0;
    for (i, event) in history.iter().enumerate().rev() {
        seen += tokens(&event.payload);
        if seen >= policy.keep_recent_tokens {
            tail_start = i;
            break;
        }
    }
    let tail_start = tail_start.min(latest_turn_start);

    let mut tool_of: HashMap<&str, &str> = HashMap::new();
    let mut already: HashSet<&str> = HashSet::new();
    for event in history {
        match &event.payload {
            EventPayload::ToolCall { id, tool, .. } => {
                tool_of.insert(id, tool);
            }
            EventPayload::ContextPruned { ids } => already.extend(ids.iter().map(String::as_str)),
            _ => {}
        }
    }

    let mut ids = Vec::new();
    let mut saved = 0;
    for event in &history[..tail_start] {
        if let EventPayload::ToolResult { id, ok: true, .. } = &event.payload
            && tool_of
                .get(id.as_str())
                .is_some_and(|t| RERUNNABLE.contains(t))
            && !already.contains(id.as_str())
        {
            saved += tokens(&event.payload);
            ids.push(id.clone());
        }
    }
    if saved < policy.clear_at_least {
        ids.clear();
    }
    ids
}
