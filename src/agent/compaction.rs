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
/// until the next reply brings a fresh one. The request that wrote a checkpoint
/// had a prompt of its own, so it measures nothing here.
pub fn measured_tokens(history: &[Event]) -> Option<u64> {
    history.iter().rev().find_map(|e| match &e.payload {
        EventPayload::Usage { input_tokens, summary: false, .. } => Some(Some(*input_tokens)),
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

/// Old pictures go when more than this many are in the context, whatever the
/// window. Each is paid for again in every request, and Meta refuses a request
/// with more than 50.
/// NAIVE: both numbers are judgment calls, not measured.
const MAX_PICTURES: usize = 12;
/// What is left then. The distance between the two is the point: dropping one
/// picture for each new one would change the prefix, and so lose the
/// provider's cache, on every screenshot.
const KEEP_PICTURES: usize = 4;

/// What one picture adds. Meta: a 1280 px image is 1,300 to 1,500 tokens.
/// NAIVE: the same for every size and every provider.
const PICTURE_TOKENS: usize = 1_500;

/// Ids of the results whose pictures are to go now, oldest first, or empty.
/// Apart from `plan_compaction`, because it needs no known window.
pub fn plan_picture_prune(history: &[Event]) -> Vec<String> {
    // Behind a summary or already pruned: not sent, so not counted.
    let first_kept = history.iter().rev().find_map(|e| match &e.payload {
        EventPayload::ContextCheckpoint { first_kept_seq, .. } => Some(*first_kept_seq),
        _ => None,
    });
    let already = pruned_ids(history);
    // The newest turn's pictures have not been looked at yet.
    let unseen = recent_tail_start(history, 0);
    let mut kept = 0;
    let mut total = 0;
    let mut ids = Vec::new();
    for (i, event) in history.iter().enumerate().rev() {
        if first_kept.is_some_and(|seq| event.seq < seq) {
            break;
        }
        if let EventPayload::ToolResult { id, pictures, .. } = &event.payload
            && !pictures.is_empty()
            && !already.contains(id.as_str())
        {
            total += pictures.len();
            if i >= unseen || kept + pictures.len() <= KEEP_PICTURES {
                kept += pictures.len();
            } else {
                ids.push(id.clone());
            }
        }
    }
    if total <= MAX_PICTURES {
        ids.clear();
    }
    ids.reverse();
    ids
}

/// Old looks at web pages are dropped together once they come to this many
/// tokens. High on purpose: what stays the same is cached and nearly free, and a
/// drop makes the provider read everything after it again. In a measured session
/// the request after a drop cost ten times the one before.
const MAX_OLD_PAGES: usize = 15_000;
/// The newest looks always stay: what the page is now, and what it was before.
const KEEP_PAGES: usize = 3;

/// Whether a tool's result is a look at a web page: true once, and out of date
/// as soon as the page changes.
pub fn is_page_look(tool: &str) -> bool {
    ["browser_snapshot", "browser_take_screenshot", "browser_batch"]
        .iter()
        .any(|name| tool.ends_with(name))
}

/// Ids of the page looks that should go, oldest first, or empty.
///
/// Unlike the other plans this one is not carried out at once. Only the model
/// knows what on those pages mattered, and it often acts without writing that
/// down. So the loop tells it first, while the pages can still be read, and
/// drops them a turn later (see `Leaving`).
pub fn plan_page_prune(history: &[Event]) -> Vec<String> {
    let first_kept = history.iter().rev().find_map(|e| match &e.payload {
        EventPayload::ContextCheckpoint { first_kept_seq, .. } => Some(*first_kept_seq),
        _ => None,
    });
    let already = pruned_ids(history);
    let looks: HashSet<&str> = history
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolCall { id, tool, .. } if is_page_look(tool) => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let unseen = recent_tail_start(history, 0);
    let mut kept = 0;
    let mut tokens = 0;
    let mut ids = Vec::new();
    for (i, event) in history.iter().enumerate().rev() {
        if first_kept.is_some_and(|seq| event.seq < seq) {
            break;
        }
        let EventPayload::ToolResult {
            id,
            output,
            error,
            pictures,
            ..
        } = &event.payload
        else {
            continue;
        };
        if !looks.contains(id.as_str()) || already.contains(id.as_str()) {
            continue;
        }
        if i >= unseen || kept < KEEP_PAGES {
            kept += 1;
            continue;
        }
        let text = output.as_ref().or(error.as_ref()).map_or(0, String::len);
        tokens += text / 4 + pictures.len() * PICTURE_TOKENS;
        ids.push(id.clone());
    }
    if tokens < MAX_OLD_PAGES {
        ids.clear();
    }
    ids.reverse();
    ids
}

/// Page looks the model has been told about and that go next.
///
/// Held by the loop, not recorded: a session resumed in between plans again and
/// tells the model again, which is safe.
#[derive(Debug, Default)]
pub struct Leaving {
    ids: Vec<String>,
    told: u32,
}

impl Leaving {
    /// Once per turn, before the request. Returns the ids to drop now.
    ///
    /// NAIVE: any text in the reply counts as the notes that were asked for.
    /// A reply without text gets one more chance; then the pages go anyway, or a
    /// silent model would keep them for ever.
    pub fn step(&mut self, history: &[Event], turn: u32) -> Vec<String> {
        let wrote = history.iter().rev().take_while(|e| e.turn + 1 >= turn).any(|e| {
            matches!(&e.payload, EventPayload::AssistantMessage { text, .. }
                if e.turn + 1 == turn && !text.trim().is_empty())
        });
        if self.told > 0 && (wrote || self.told >= 2) {
            return std::mem::take(self).ids;
        }
        if self.told == 0 {
            self.ids = plan_page_prune(history);
        }
        Vec::new()
    }

    /// What to tell the model with this request, if pages are about to go.
    pub fn note(&mut self) -> Option<String> {
        if self.ids.is_empty() {
            return None;
        }
        self.told += 1;
        Some(format!(
            "Your {} oldest looks at web pages (snapshots and screenshots) are removed from this \
             conversation after your reply; the newest {KEEP_PAGES} stay. Only what you write \
             down survives. So before your next tool call, write the facts from them that you still \
             need: findings, values, addresses, what you ruled out. Leave out the rest. If you \
             need nothing from them, say so in a few words.",
            self.ids.len()
        ))
    }
}

fn pruned_ids(history: &[Event]) -> HashSet<&str> {
    let ids = history.iter().filter_map(|e| match &e.payload {
        EventPayload::ContextPruned { ids } => Some(ids),
        _ => None,
    });
    ids.flatten().map(String::as_str).collect()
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
        EventPayload::ToolResult {
            output,
            error,
            pictures,
            ..
        } => {
            let text = output.as_deref().or(error.as_deref()).map_or(0, str::len);
            text + pictures.len() * PICTURE_TOKENS * 4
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
    let already = pruned_ids(history);
    for event in history {
        if let EventPayload::ToolCall { id, tool, .. } = &event.payload {
            tool_of.insert(id, tool);
        }
    }

    let mut ids = Vec::new();
    let mut saved = 0;
    for event in &history[..tail_start] {
        // A picture can be taken again too, though of the page as it is then.
        if let EventPayload::ToolResult {
            id,
            ok: true,
            pictures,
            ..
        } = &event.payload
            && (!pictures.is_empty()
                || tool_of
                    .get(id.as_str())
                    .is_some_and(|t| RERUNNABLE.contains(t)))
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
