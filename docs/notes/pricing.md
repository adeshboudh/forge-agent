# Model pricing: where the numbers come from

Source read: `anomalyco/opencode` `packages/core/src/models-dev.ts`. opencode
does not keep its own price list. It decodes **models.dev** (`/api.json`, one
public JSON of providers -> models -> `cost`, USD per 1M tokens) and ships a
bundled snapshot so it works offline. Each message records its own cost when
it is produced.

I checked models.dev against our catalog: it has `meta` (including the
`-contributor` ids), `openai`, `openrouter`, `deepseek` and `groq`, with
`input`, `output`, and often `cache_read` (some also `cache_write`,
`reasoning`, and `tiers` for long contexts). Ids match what the providers'
`/models` return, so lookup is by exact `(provider, model)`.

Alternatives passed on:
- a price table in our source: `catalog.rs` already says why not ("a wrong
  entry would pass for knowledge"), and prices change faster than releases.
- the providers' own `/models`: only OpenRouter returns prices there.

## Choices

- Cost is computed when the response arrives and **recorded in the event**
  (`usage.costUsd`), so a later price change never rewrites history. That is
  what opencode does per message, and "sessions are events".
- OpenAI-style counting: `prompt_tokens` *includes* the cached tokens, so
  fresh input = input - cached, billed at the input rate; cached at
  `cache_read` (or the full input rate when the provider publishes no cache
  discount); output at the output rate. Anthropic counts differently, which
  matters when that adapter exists.
- NAIVE: long-context `tiers` are ignored (base price), `cache_write` and a
  separate `reasoning` rate are ignored (Chat Completions does not report
  cache writes, and reasoning is inside `completion_tokens`), and there is no
  bundled snapshot: with no cache file yet, cost is simply absent, never zero.
- A model with no published price has `costUsd` absent. Absent is not free.
  Only `ollama` (local) is priced at zero.
