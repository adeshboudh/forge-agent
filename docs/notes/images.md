# Images in the context: letting the model see a page

Status: **all 4 steps built** (2027-01-01). The check at the end, with a real model, is still to do. Spec: `docs/ARCHITECTURE.md` §7, §8, §12, §13.

## Why

Session `1798779452129-229870`, "solve todays loldle". Loldle answers a guess with colored tiles. The snapshot is the
accessibility tree, so the model read `Female, Middle, Vastayan, ...` and no colors. It could not play on, and took the
answer from the site's API instead. The prompt now says to stop and report in such a case; this note is about the cause.
The same gap hides overlapping buttons, white text on white, and broken layouts when it checks its own work.

## What others do (source read 2027-01-01)

| | Where the image goes | Who looks | Model without vision |
|---|---|---|---|
| **pi** (`packages/ai/src/api/openai-completions.ts`) | Tool message says "(see attached image)"; one `user` message with the images follows **all** tool results of the turn | the main model | image replaced by "(tool image omitted: model does not support images)" |
| **Codex** (`core/src/tools/handlers/view_image.rs`, `image_preparation.rs`) | in the tool's own output (Responses API allows it), as a data URL, resized | the main model | the call fails with a message to the model |
| **Gemini CLI** (`packages/core/src/agents/browser/analyzeScreenshot.ts`) | never enters the main conversation | a separate computer-use model gets the screenshot and a question, and answers in text | not affected |

They disagree on **who looks**. Gemini's way keeps the context small and lets a text-only model work, but the main model
gets a description, and a description leaves out whatever nobody asked about. pi and Codex show it the picture.

## What our provider allows

Meta (`dev.meta.ai/docs/media-understanding`, `.../file-handling`):

- "Only include images in `user`-role messages. The model does not process images attached to other roles." No error is
  promised, so an image in a `tool` message could be ignored silently.
- Base64 data URL in `image_url`. At most 50 images; 50 MB inline. PNG, JPEG, GIF, WebP.
- "~1280px image adds roughly 1,300-1,500 tokens".

Every Muse text model takes images, `muse-ember-1.1` included; `deepseek-v4-pro` does not (models.dev, `modalities.input`).
OpenAI's forum has reports of images refused in `tool` messages. So: images go in a `user` message.

## Design

1. **Tool.** Offer the driver's `browser_take_screenshot` with `target` and `fullPage` only. `filename` stays out, since it
   writes files. To `screen` it is a read, like the snapshot. The model asks for one when looks matter.
   *(Built: `browser_take_screenshot`.)*
2. **Log.** The image is a file in the session's `artifacts` folder. `tool.result` has an optional `pictures` list: file
   name, type, size. No base64 in the JSONL. Old logs still parse. A missing file becomes a note, not an error. *(Built:
   `session::pictures`. The type is read from the bytes, not believed from the server. The log can name a file in that
   folder and nothing else, so an edited log cannot make forge send a private file. At most 4 per call, 5 MB each.)*
3. **Message.** `ModelMessage::Tool` gets `images`. The context builder stays a pure function of the log and passes
   references; the runtime loads the bytes just before the request. An adapter never reads session files. *(Built:
   `build_messages_with` is given a function that loads a picture or says why not.)*
4. **Wire.** As pi: after the last tool result of the turn, one `user` message with a label and the images. That is an
   adapter matter (boundary 2): one for an API that takes images in tool results would put them there. *(Built:
   `encode_messages`; each call's images follow a label with that call's id.)*
5. **Which models.** models.dev publishes `modalities.input` and we already download that file for prices. No `image`, or
   unknown: the tool is not offered. After a switch to such a model, older images become a note. *(Built: the note;
   `PriceBook::sees_images` is asked for each request. `ProviderCapabilities::vision` is per provider, the wrong level,
   and stays unused.)*
6. **Pruning.** `compaction` counts characters, so an image must count as about 1,500 tokens. Keep the newest few images and
   drop older ones in batches, recorded as an event, because each change of an old message loses the prompt cache.
   *(Built: `compaction::plan_picture_prune`. Past 12 pictures, all but the newest 4 go, recorded as `context.pruned`. It
   does not wait for a full window: 40% of a 1M window holds over 200 pictures, and Meta takes 50. The newest turn's are
   never dropped, since the model has not seen them. A summary does not include pictures.)*

## Risks

- **A page's picture arrives in the `user` role**, the one the model trusts most, and text in an image can hold
  instructions. The label says it is data a tool returned. That lowers the chance and is no boundary; the permission
  layer is. This is the cost of point 4.
- **What is on the page goes to the provider.** The built-in browser is signed in nowhere. A server from `mcp.json` may not
  be, so its screenshots are not part of the first version. *(Built: `RemoteTool::with_pictures`, which only the built-in
  browser gets. Everyone else's pictures are a note, as before.)*

## Rejected

- **A second model that describes the picture** (Gemini): a second provider call, and the description loses details.
- **A screenshot after every action**: about 1,500 tokens each, most of them never needed.
- **Reading colors as text** (computed styles through `browser_evaluate`): runs code in the page, and sees no overlap.

## Order of work

1. Message type, adapter, which models. *Done.* The real call (`tests/images_real.rs`, needs a key) named all four tile
   colors in order on `muse-ember-1.1`, 2027-01-01.
2. MCP results with images, stored as files, referenced from the log; resume works. *Done:* `tests/pictures.rs`.
3. The screenshot tool, and the prompt's "colors and layout were not checked" changed to match. *Done.*
4. Pruning and counting. *Done:* `tests/prune_plan.rs`, `tests/pictures.rs`.

Done when: on a local page with a button hidden under another, the model finds it; and it can tell the tile colors after
one Loldle guess.
