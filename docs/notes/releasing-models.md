# Releasing a model

forge offers only models that we ran ourselves. The list is `RELEASED` in `src/providers/released.rs`.

## The rule

A candidate calls tools, thinks, and came out in the last six months (`released::candidate`, read from models.dev).
Candidates are then tested; passing the rule is not being tested. The first version asked for a window of 1,000,000 tokens
instead. That dropped Grok 4.5 to 4.7 (500,000) and kept the older 4.3. Variants made for one field (`-healthcare`) are left out.

1. Run the probe over a provider's candidates. It costs from under a cent to about 60 cents a model:
   `FORGE_PROVIDER=openai OPENAI_API_KEY=... cargo test --test release_real -- --ignored --nocapture`
2. Use the model for real work: `FORGE_UNTESTED=1 cargo run --release -- tui`, then `/connect`. With that variable every
   provider and model is offered. Give it at least one task that edits files and runs tests, one in the browser, and one
   long enough to be compacted. Try its lowest and highest `/thinking` level.
3. Read the session logs: errors, tool calls refused for bad arguments, a run that ended without an answer.
4. Add the line to `RELEASED` with the date. The best model of a provider goes first.

The same model through another host (OpenRouter, say) is another line and another test: the host changes the format.

## Where the first five stand (models.dev, 2027-01-01)

| Provider | Candidates | Protocol | State |
| --- | --- | --- | --- |
| Meta | Muse Ember 1.1, 1.0; Spark 1.3, 1.2; Wonder 1.0 (beta) | Chat Completions | `muse-ember-1.1` released: 62 runs, 526 tool calls here |
| OpenAI | GPT-5.6, GPT-6 to 6.3 families | Responses ([notes](responses-api.md)) | adapter written, not tested with a key |
| DeepSeek | `deepseek-flash`, `deepseek-v4-pro` | Chat Completions | no key yet |
| xAI (Grok) | `grok-4.7`, `grok-4.6`, `grok-4.5` | Chat Completions works, but xAI calls it deprecated | no key yet |
| Anthropic | Claude Opus 5 to 5.6, Sonnet 5.5 and 5.6, Haiku 5.5, Fable 5.1 and 5.2 | Messages | adapter missing |

- **Anthropic.** It has an endpoint in OpenAI's format, described as a way to test and compare models. It has no prompt
  caching ([docs](https://platform.claude.com/docs/en/api/openai-sdk)), and an agent sends its whole history again every
  turn, so without caching every turn is billed in full.
- **xAI.** Its docs recommend the Responses API; Chat Completions drops the model's thinking between turns
  ([docs](https://docs.x.ai/developers/model-capabilities/text/best-practices)).

So the Responses adapter may serve xAI too. To be tried when there is a key.

## Not blocked

`--model`, `FORGE_MODEL` and a model chosen with an earlier forge still work. The list decides what is offered.
OpenRouter, Groq and Ollama are still in the catalog for the same reason; they are offered once something of theirs is
tested.
