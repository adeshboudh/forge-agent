# How hard the model thinks

Reasoning models take a setting for how much to think before they answer. More is slower and costs more, because the
thinking is billed as output.

## How others do it

- **opencode** calls them *variants*: named presets of one model, written `provider/model#high`, switched with a key
  (`variant_cycle`). The newer settings build them from what a model supports: an on/off switch, named efforts, or a
  token budget. A person can add their own. ([docs](https://opencode.ai/docs/models))
- **models.dev** lists, for each model, `reasoning_options`: `effort` with its values, or `toggle`. Read 2027-01-01,
  the values differ a lot: Meta's Muse models take `minimal` to `xhigh` or `max`, some OpenAI models start at `medium`,
  some OpenRouter ones have only `low`, `high`, `max`.

## What forge does

- The levels come from models.dev, in the file forge already keeps for prices (`pricing.rs`, `efforts`). Rejected: a
  fixed low/medium/high for every model. A word that a model does not know makes the provider refuse the request.
- The choice is kept per model in `settings.json` (`thinking`), because the words differ per model. Nothing chosen sends
  nothing, and the model decides.
- It travels beside the model in the `Switchboard`, so sub-agents use it too. The adapter writes it as
  `reasoning_effort`; the runtime only carries a word. `run.start` records it as `effort`.
- A worker reads settings when it starts and serves one run, so a change applies to the next message, as `/model` does.

## NAIVE

- Models with only an on/off switch or a token budget are not offered: Chat Completions has no common parameter for them.
- No `--effort` flag, no level per sub-agent profile, no key to switch levels.
- Summaries for compaction and the quick test after picking a model do not use the level.
- Checked against a mock server only. Meta's acceptance is from models.dev and
  [LiteLLM's page](https://docs.litellm.ai/blog/muse_spark_1_3), which lists `minimal` to `xhigh` for Muse Spark 1.3 and
  says that `max` was not available yet, where models.dev lists it.
