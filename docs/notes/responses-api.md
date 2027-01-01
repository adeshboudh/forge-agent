# OpenAI's Responses API

Read 2027-01-01 in OpenAI's guides on [moving to Responses](https://developers.openai.com/api/docs/guides/migrate-to-responses),
[reasoning](https://developers.openai.com/api/docs/guides/reasoning) and
[function calling](https://developers.openai.com/api/docs/guides/function-calling). The adapter is
`src/providers/openai_responses.rs`; `catalog.rs` says which provider speaks which protocol.

## Why a second adapter

From GPT-5.4 on, Chat Completions refuses tools together with thinking
([report](https://github.com/danny-avila/LibreChat/issues/14231)).

## What differs from Chat Completions

| | Chat Completions | Responses |
| --- | --- | --- |
| A reply is | one message with text and calls | a list of items: thinking, messages, calls |
| Thinking between turns | dropped | sent back, encrypted |
| Pictures from a tool | in a user message, which the model trusts most | in the tool's result |
| Tool schemas | loose by default | strict by default; we send `strict: false` |
| Kept by OpenAI | no, unless asked | yes, unless `store: false`, which we always send |
| The end of a stream | `finish_reason`, `[DONE]` | `response.completed`, `.incomplete` or `.failed` |

## Where the thinking is kept

OpenAI wants every item of a reply back with the results of its calls. Our neutral message has no place for thinking.

- **Chosen:** the adapter remembers the items by the id of the reply's first call, and sends them again when that call is
  in the history. Nothing outside the adapter knows.
- **Rejected:** a field for it in `ModelMessage` and in the log. pi and Codex do that (from memory, not looked up this time), and it survives a
  restart. It also
  puts one vendor's format in every layer. It becomes worth it when the Anthropic adapter needs the same.

## NAIVE

- Thinking is lost between runs, as each message starts a new worker.
- `prompt_cache_key` is not sent. OpenAI says that it matters for models before GPT-5.6.
- From GPT-5.6 on, writing to the cache costs 1.25 times the input price. forge counts it as normal input, so the cost
  shown is a little low.
- Tested against a mock server only, until `release_real` is run with a key.
