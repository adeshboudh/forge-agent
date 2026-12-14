# Compaction: how real systems do it

Context for checkpoint 4 (`docs/ARCHITECTURE.md` §12.2, §13). Sources were read on 2026-12-14 through a fetch
agent. Items marked **unconfirmed** were not seen in source and must not be repeated as fact.

## The problem

Every request re-sends the whole history, so cost and latency grow with it, and quality drops before the window is
full ("context rot"). Compaction decides what the model stops seeing. Two things make it hard:

1. Summaries are lossy, and nobody can tell in advance which old detail matters ten steps later.
2. Any change to the prompt's prefix invalidates the provider's prompt cache from that point on.

## What the sources do

### pi (`packages/coding-agent/src/core/compaction/compaction.ts`, `docs/compaction.md`)

- Trigger: `contextTokens > contextWindow - reserveTokens`. Defaults `reserveTokens: 16384`, `keepRecentTokens: 20000`.
- `contextTokens` is the last assistant message's reported usage plus a `chars/4` estimate for what came after.
  Usage is distrusted if a compaction came after it, because the numbers describe a prompt that no longer exists.
- Cut point: walk back from the newest entry summing estimated tokens until `keepRecentTokens`, then take the nearest
  valid cut at or after that. Tool results are never a cut point, so a call and its result stay together.
- It may cut mid-turn. The split-off turn prefix is summarized separately and merged.
- Storage: the log is not rewritten. A `compaction` entry with `summary` and `firstKeptEntryId` is appended, and the
  rebuilt context is system prompt, summary, then messages from `firstKeptEntryId` on.
- Chaining: the next compaction gets the previous summary in `<previous-summary>` and an "update" prompt that says to
  preserve existing information. Read and modified file lists carry forward in `details`.
- Summary format: Goal, Constraints & Preferences, Progress (Done / In Progress / Blocked), Key Decisions, Next Steps,
  Critical Context. Tool results are cut to 2000 chars in the text being summarized. A partial summary is never stored.
- Overflow recovery: a provider overflow error triggers one compact-and-retry.

### Codex CLI (`codex-rs/core/src/compact.rs`, local path only)

- The summarization prompt is a plain user message appended to the full history: "You are performing a CONTEXT
  CHECKPOINT COMPACTION. Create a handoff summary for another LLM that will resume the task." It asks for progress and
  decisions, constraints, next steps, and critical data.
- After compaction the old history is replaced (`replace_compacted_history`), not kept beside the new one. What
  survives: always-retained items, the most recent user messages up to `COMPACT_USER_MESSAGE_MAX_TOKENS = 20_000`
  (newest first, the oldest kept one may be truncated), and the summary as the last item, injected as a *user*
  message. Assistant messages and tool traffic are not carried over.
- If the compaction request itself overflows, it drops the oldest history item and retries, "to preserve cache
  (prefix-based)".
- **Unconfirmed:** the trigger threshold and how it is computed (not in `compact.rs`), the remote compaction path, and
  `compact_retained_tool_outputs`, so whether tool output is pruned before the threshold is unknown.

### Manus ("Context Engineering for AI Agents", 2025-07-18)

- KV-cache hit rate is "the single most important metric" for a production agent. Input to output is about 100:1.
  Cached input costs 0.30 USD/MTok against 3 USD/MTok uncached on Claude Sonnet.
- Rules: stable prefix, append-only context, deterministic serialization, no mid-run tool changes.
- Compaction should be *restorable*: drop a page's content but keep its URL, drop a document but keep its path.
  Irreversible compression carries risk, since you cannot predict which observation matters later.
- Keep failures in context: "Erasing failure removes evidence."
- The post does not name summarization as a separate technique. The contrast with compaction is implied.

### Anthropic API (context editing, beta header `context-management-2025-06-27`)

- `clear_tool_uses_20250919` clears the oldest tool results first once input passes a trigger, and replaces each with
  placeholder text. Knobs: `trigger`, `keep` (recent tool uses), `clear_at_least`, `exclude_tools`, `clear_tool_inputs`
  (default false, so call arguments stay).
- The docs say clearing "invalidates cached prompt prefixes", so `clear_at_least` exists to make each break worth it.
- Server-side summarizing compaction exists separately (on-demand and threshold forms, beta).
- **Unconfirmed:** the literal placeholder string, and the default values (the 30000 / 3 / 5000 seen are example
  values), and the compaction sub-pages were not read.

## Where they disagree

| Question | pi | Codex | Manus | Anthropic API |
|---|---|---|---|---|
| History after compaction | kept in log, projection skips it | replaced | restorable references | client keeps full history |
| What survives | tail of ~20k tokens, whole turns | user messages up to 20k tokens | n/a | last N tool uses |
| Tool traffic | kept in the tail | dropped | dropped but restorable | cleared, call args kept |
| Summary role | mid-prompt entry | final user message | n/a | n/a |

The first row is the one that matters for us. The spec (§12.2) already picked pi's side: the log is never rewritten.
That also fits §12 ("sessions are events, not messages").

## Not yet decided for forge

See the design discussion in the session. Open: where the context window size comes from, how the trigger is
measured, and what the pruning stub says.
