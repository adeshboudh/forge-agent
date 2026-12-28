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
    ///
    /// The tail is at most half the threshold. On a small window a fixed
    /// 20k tail would be larger than the threshold itself, so the prompt would
    /// still be full after a compaction and be summarized again and again.
    pub fn new(context_window: u64) -> Self {
        let half = usize::try_from(threshold(context_window) / 2).unwrap_or(usize::MAX);
        Self {
            context_window,
            policy: PrunePolicy {
                keep_recent_tokens: half.min(20_000),
                clear_at_least: 5_000,
            },
        }
    }

    pub fn threshold(&self) -> u64 {
        threshold(self.context_window)
    }
}

/// Compaction starts here however large the window is: 40% of a 1M window.
/// Answers get worse and requests dearer with the number of tokens in the
/// prompt, not with the share of the window they fill.
/// NAIVE: a judgment call, not measured.
const MAX_THRESHOLD: u64 = 400_000;

/// The prompt size at which compaction starts (section 12.2): 75% of the
/// window, at most `MAX_THRESHOLD`. A short window runs out of room long
/// before its prompt is that large, and compacting it earlier would only buy
/// more summaries, each of which loses detail and breaks the provider's cache.
pub fn threshold(context_window: u64) -> u64 {
    (context_window / 4 * 3).min(MAX_THRESHOLD)
}

/// The size of the prompt the provider last reported, or `None` if there is no
/// measurement that still describes the history.
///
/// The provider reports the size of the request it just served, so the
/// newest results are not counted. A `usage` older than the last prune or
/// checkpoint describes a prompt that no longer exists, so it is ignored
/// until the next reply brings a fresh one.
pub fn measured_tokens(history: &[Event]) -> Option<u64> {
    history.iter().rev().find_map(|e| match &e.payload {
        EventPayload::Usage { input_tokens, .. } => Some(Some(*input_tokens)),
        EventPayload::ContextPruned { .. } | EventPayload::ContextCheckpoint { .. } => Some(None),
        _ => None,
    })?
}

/// Whether the last measurement is over the threshold. This fires about a
/// turn late, because the measurement does not include the newest results.
fn is_full(history: &[Event], config: &CompactionConfig) -> bool {
    measured_tokens(history).is_some_and(|used| used >= config.threshold())
}

/// Ids to prune now, or empty. Call before each model request.
pub fn prune_if_over(history: &[Event], config: &CompactionConfig) -> Vec<String> {
    if is_full(history, config) {
        plan_prune(history, &config.policy)
    } else {
        Vec::new()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Compaction {
    /// Tier 1: stop sending these tool results.
    Prune(Vec<String>),
    /// Tier 2: summarize everything before this seq.
    Checkpoint(u64),
}

/// What to do before the next model request, if anything. Cheap first: a
/// summary costs a model call and rewrites the prefix, so it is only worth it
/// once pruning has nothing left to remove.
pub fn plan_compaction(history: &[Event], config: &CompactionConfig) -> Option<Compaction> {
    if !is_full(history, config) {
        return None;
    }
    let ids = plan_prune(history, &config.policy);
    if !ids.is_empty() {
        return Some(Compaction::Prune(ids));
    }
    checkpoint_cut(history, &config.policy).map(Compaction::Checkpoint)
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
        // Only a `Stop` hook's output is a message of its own.
        EventPayload::HookRun {
            call_id: None,
            told: true,
            output,
            ..
        } => output.len(),
        _ => 0,
    };
    chars.div_ceil(4)
}

/// Index of the first event kept whole by either tier, at least
/// `keep_recent_tokens` of history and always the newest turn. 0 means the
/// whole history is still recent.
fn recent_tail_start(history: &[Event], keep_recent_tokens: usize) -> usize {
    let Some(last) = history.last() else {
        return 0;
    };

    // The newest turn's results have not reached the model yet, so they
    // cannot be dropped whatever the budget says. Turn numbers restart with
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
        if seen >= keep_recent_tokens {
            tail_start = i;
            break;
        }
    }
    tail_start.min(latest_turn_start)
}

/// A cut here never separates a tool call from its result, which pairs up
/// within one turn.
fn starts_a_turn(history: &[Event], i: usize) -> bool {
    i > 0
        && (history[i - 1].turn != history[i].turn
            || matches!(history[i].payload, EventPayload::RunStart { .. }))
}

/// `first_kept_seq` for a new checkpoint, or `None` when there is nothing
/// new to summarize. The cut is a turn start, so the kept tail is a little
/// longer than the budget, and it is always past the previous cut.
///
/// NAIVE: no cut inside a turn. One enormous turn cannot be split, where pi
/// summarizes the front of a split turn separately.
pub fn checkpoint_cut(history: &[Event], policy: &PrunePolicy) -> Option<u64> {
    let tail_start = recent_tail_start(history, policy.keep_recent_tokens);
    let previous_cut = history
        .iter()
        .rev()
        .find_map(|e| match &e.payload {
            EventPayload::ContextCheckpoint { first_kept_seq, .. } => Some(*first_kept_seq),
            _ => None,
        })
        .and_then(|seq| history.iter().position(|e| e.seq == seq))
        .unwrap_or(0);
    (previous_cut + 1..=tail_start)
        .rev()
        .find(|&i| starts_a_turn(history, i))
        .map(|i| history[i].seq)
}

/// Ids of the tool results to prune, oldest first. Empty means do nothing.
pub fn plan_prune(history: &[Event], policy: &PrunePolicy) -> Vec<String> {
    let tail_start = recent_tail_start(history, policy.keep_recent_tokens);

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
