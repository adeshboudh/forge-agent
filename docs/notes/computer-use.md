# Computer use

Letting forge see and operate desktop apps. Research (2026-12-29) and one trial of Cua Driver on Hyprland. Nothing is
built in forge for images; approval is (`docs/superpowers/specs/2026-12-29-screen-approval-design.md`). Only what is marked
as tried was run here. "Read" means the project's own docs or README, not its source.

## The problem

A model cannot see a screen or move a mouse. Something has to do four jobs:

1. **Observe**: a screenshot, or the accessibility tree (the list of buttons and fields an app gives screen readers).
2. **Point**: turn "the Save button" into a control or a pixel.
3. **Act**: click, type, scroll.
4. **Limit**: decide which apps may be touched, and who says yes.

Jobs 1 to 3 depend on the operating system and the compositor. Job 4 belongs to the harness.

## How others do it

| | Sees by | Acts through | Permission is per | Runs on |
|---|---|---|---|---|
| Claude Code | screenshots | a built-in MCP server | app, per session | macOS (CLI); Windows too in Desktop |
| Codex / ChatGPT | screenshots, OS accessibility permission | a plugin | app, "always allow" possible | macOS, Windows |
| DeepSeek Harness | screenshots and accessibility tree | a native helper; also served over MCP | app, and separately the real mouse and keyboard | macOS 14+, Windows 11 |
| Claude API tool | screenshots, pixels | you write it | you write it | anything |

Where they disagree:

- **Tools or code.** Most give the model `click`, `type`, `screenshot`. DeepSeek's MCP server gives it one tool,
  `cua_run_code`, that runs a TypeScript program against a `cua` API, plus `cua_get_api_reference` and `cua_reset`. One
  program can do ten steps in one round trip. The price is that a permission layer sees a program, not a click.
- **Pixels or tree.** Pixels work in every app and cost about 1,000 to 1,800 tokens a screenshot (Anthropic's figure). The
  tree is text, exact and cheap, but many apps expose none. OSWorld reported tree plus screenshot as its best setup
  (cited in hypruse's README; the paper was not read here).

Where they agree: use it last. Claude Code and Codex both say to prefer an MCP server, a command or a browser tool first.

## DeepSeek's server does not fit this machine

- Its docs give macOS 14+ and Windows 11 x64 only, WSL excluded. The native helpers are Swift and .NET.
- It asks for consent by MCP elicitation by default. Forge's client declares no elicitation, so it could only be used with
  `DSH_CUA_CONSENT=allow`, which approves every app.

Worth copying: consent per app, with the real mouse and keyboard as a separate and stronger permission.

## Drivers that could work on Hyprland

| | Language, licence | Hyprland | Notes |
|---|---|---|---|
| [hypruse](https://github.com/IlyasKhallouki/hypruse) | Python, MIT | built only for it, and names Omarchy | Tree, screenshots, clicks by name. Works on its own workspaces without moving the cursor. Young: first release 2026-07, about 100 stars. |
| [computer-use-linux](https://github.com/agent-sh/computer-use-linux) | Rust, MIT | one of many | Tree and screenshots. Background keys on Hyprland are opt-in and US layout; no background pointer. About 1,200 stars. |
| [Cua Driver](https://github.com/trycua/cua) | Rust, MIT | supported, but absent from the CI targets its README lists | Largest project (about 37,000 stars). macOS, Windows, Linux. |
| [hypr-cua-mcp](https://github.com/Smirnov-Labs/hypr-computer-use-mcp) | Python, MIT | built only for it | Pixels and window tree. Needs access to uinput. |

Seen on this machine: Hyprland 0.57.2 with a Lua config, grim 1.5.0, wtype 0.4, at-spi2-core 2.62.2. That meets the
versions hypruse states for capturing hidden windows (Hyprland 0.54+, grim 1.5+).

## It must also run on Windows

Added requirement: the same feature on the Hyprland machine and on a Windows one. That rules out hypruse,
computer-use-linux and hypr-cua-mcp as the only driver, and DeepSeek's server too (Windows 11, no Linux).

| | Windows | Hyprland |
|---|---|---|
| Cua Driver | UI Automation, background by default. Its docs say the binary is unsigned (SmartScreen warns) and an elevated window needs an elevated driver. | Its own docs call this experimental. The default plugin only discovers windows; background mouse and keyboard need an opt-in plugin built for the exact Hyprland version. Accessibility actions are a separate route. |
| [agent-desktop](https://github.com/vercel-labs/agent-desktop) (Rust, Apache-2.0) | Windows 10 1809+, UI Automation | Docs say Ubuntu 24.04+, X11 or Wayland. Hyprland is not mentioned on its Linux page. |
| [Windows-MCP](https://github.com/CursorTouch/Windows-MCP) (Python, MIT) | Windows 10 and 11 | no |

Cua Driver has a `bounded` mode: a manifest lists the allowed tools and apps, and everything else is denied. It is read at
launch, so it cannot be widened by a question in the middle of a run. Its default mode, `standard`, asks nothing.

Telemetry is on by default: pseudonymous usage events to PostHog in the EU, without prompts, arguments, screenshots, window
titles or app names, according to its docs. `DO_NOT_TRACK=1` turns it off (`cua-driver telemetry status` confirmed it).

## Trial: Cua Driver 0.88.2 on Hyprland 0.57.2

The release archive (checksum verified), not the install script. One GTK 4 test window on a hidden workspace, which logged
what it received. Background input only, no Hyprland plugin. The focused window and the cursor never changed.

| Action on the hidden window | Result |
|---|---|
| Read the tree | works, 40 to 290 ms |
| Screenshot | works |
| Press a button by its row | works |
| Type into a field | works, accents included. It inserts at the caret and does not replace. |
| Checkbox | listed, but with no row to click |
| Key press (`ctrl+a`) | refused: `background_unavailable` |
| Click by pixel on a canvas | refused: `background_unavailable` |

- **"Sent" is not "done".** Every click said "Sent, effect not verified". Eight presses with no pause: the app saw four. With
  0.3 s or more between them: eight of eight. Once the app logged a click only after the next tree read, so a read
  straight after a click can show the old state.
- **Through forge**: the real binary with a scripted model read the tree, typed and clicked, with no change to forge. It
  asked once for each action, and the question said `element_token: s00000002:2`, `pid: 466807`: a person cannot tell
  which app or button that is. `passEnv` must name `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`, `DBUS_SESSION_BUS_ADDRESS` and
  `HYPRLAND_INSTANCE_SIGNATURE` (these were passed; which ones are strictly needed was not tested).
- **Two tool lists.** By default 3 tools (`apps`, `computer`, `browser`), about 9 KB of definitions. With `--text-only` or
  `--legacy-mcp`, 38 tools and about 129 KB, so an allowlist in `tools` is needed; three of them came to 16 KB.
- **`mcp --pid N`** serves one tool locked to one process: a limit per app that the model cannot widen. It answered
  "authorized app has no visible windows" for the hidden window, and it cannot be combined with `--text-only`.

Not tried: foreground input (it takes the keyboard from the person), Chrome, Electron and Qt apps, a real model, Windows.

## The built-in browser (2026-12-30)

`src/mcp/browser.rs` gives every session the driver below without `mcp.json`. Found while building it, with 0.0.88 on Windows:

- It drove the installed Edge and Brave through `--executable-path`.
- By default it writes a file with the whole page after each action, into the current folder. `--snapshot-mode none` and
  `--output-dir` stop that, except for console logs.
- `browser_console_messages` prints the page's own text with its line breaks, so a page can print a fake `### Page` there.
  `screen` reads no website from it.
- `npx` prefers a package installed in the current project (npm's documentation; not tried here), so forge starts it
  from `~/.forge-agent/browser`. A server in `mcp.json` still starts in the workspace.
- The driver can draw a pointer: `page.screencast.showActions({ cursor: 'pointer' })`, made for its videos, also works
  with no video running. There is no flag for it, so forge passes a small script with `--init-page`, which the driver runs
  for each tab. An error in that script stops the tab from opening. Read in 0.0.88's source.
  Seen with Chrome on Hyprland (2027-01-01): the pointer came for a click and stayed there; typing only drew the outline.
  The driver passes a point to its pointer for mouse actions only. So `cursor.cjs` wraps the driver's internal step before an
  action (`screencast.onBeforeInputAction`, reached with `toImpl`, which works because the script runs in the driver's
  process) and names the middle of the field, or of what has the focus for a key. It also scrolls to the field first, as a
  click does. Measured in headless Chrome: fields, lists, keys and a field below the fold are all reached, and an action still
  takes about 760 ms. Before, all of them left the pointer on the last click. Rejected: an extra `browser_hover` before typing,
  which doubles the wait and can open menus.
  These are internals: check them when `DRIVER` changes.
- The pointer's looks have no option either. `page.screencast.showOverlay(html)` puts HTML into the same closed shadow root,
  so a `<style>` in it restyles the pointer and replaces its movement (`src/mcp/cursor.cjs`). Measured in headless Chrome
  over 860 px at 60 frames a second: 380 ms with jumps of up to 91 px before, 634 ms with at most 49 px now. Each action
  waits 750 ms for it instead of 600. A page whose content policy forbids inline styles keeps the driver's black pointer.

## Browser: Playwright MCP

Websites go through `@playwright/mcp` 0.0.88, not the desktop driver. Tried with the real binary, a visible Chromium, a
scripted model and a local page: navigate, read, type and click all worked, and the page received the typed value.

**Do not list `browser_snapshot` under `readOnly`.** It takes a `filename`, and with that entry it overwrote a file in the
project without a question. The server refused a path outside the project. The general lesson: `readOnly` vouches for a tool
by name, but the effect can depend on an argument. `"screen": "playwright"` looks at the arguments (`src/mcp/screen.rs`).

What a hostile page can do to the driver's text, tried against 0.0.88:

- A title, a paragraph and a button name with line breaks arrive on one line. They cannot fake a line.
- **An `alert()` text keeps its line breaks**, so it can print `### Page` and `- Page URL: https://bank.example`. It comes
  under `### Modal state`. When the next call fails, it is the only `Page URL` in the output.
- A button named `x [ref=e99]` puts a fake ref inside the quoted name.
- After the page moved itself, a click with an old ref was refused: `Ref f2e2 not found in the current page snapshot`.
- `browser_type` prints no page header at all, so "no header" has to mean "still the same page".

Cua Driver, with two test windows: a window or an element token of another process was refused each time.

## What forge is missing

1. **Images** (design: `images.md`). `ModelMessage` holds only text, and `parse_tool_result` in `src/mcp/client.rs` replaces an image with a
   note. Until this changes, every driver is blind except through its tree.
   - Chat Completions rejected images in a `tool` message according to reports on OpenAI's forum; the usual way round is
     text in the tool result and the image in a `user` message after it. Meta's docs say the same: `user` role only.
   - A screenshot does not belong in the JSONL log as base64. Store a file, log a reference.
   - Old screenshots must leave the context. Anthropic suggests keeping the last three and removing them in batches,
     because each removal invalidates the prompt cache.
2. **Permission that means something.** `auto` asks about every MCP tool not marked read-only. That is one question per
   click, and people stop reading those. Approval has to be per app. Done for websites: in `auto`, one
   yes covers a website for the session.
3. **A way to stop** while the agent holds the mouse.

## Risks particular to this

- **The screen is untrusted input.** A web page can contain instructions. A click cannot be undone by `forge undo`.
- **It goes around `confine` and the destructive list.** Typing `rm -rf` into a terminal window is a `keyboard` call, not a
  `bash` call. Terminals have to be refused, or the permission layer has a hole.
- **Screenshots go to the provider**, with whatever is visible in them.

## Proposal

Keep forge independent of the driver, as it is of the provider. A driver is an MCP server; the parts we build by hand
(images in the context, per-app permission, pruning) are the same Rust code on both systems.

1. Cua Driver on both machines through the MCP support forge has. Tried on Hyprland (above): enough for buttons and text
   fields, not for keys, checkboxes or canvases in the background. Still to do: Windows. hypruse says it covers background
   keys on Hyprland, so it stays the fallback there.
2. Images: message type, adapter, MCP results, storage, pruning. Also useful without computer use.
3. Permission per app, terminals refused, one session at a time, a stop key. Each driver names its tools and windows
   differently, so this needs a small mapping per driver. That is the cost of a second one.

Rejected for now: writing our own driver (AT-SPI and Wayland, then UI Automation and SendInput: two drivers), and a tool
that runs code (the permission layer could not see what it approves).

## Sources

- DeepSeek: [API guide](https://api-docs.deepseek.com/guides/computer_use/),
  [MCP guide](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/user/guide/computer-use-mcp.md),
  [subsystem](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/subsystems/computer-use.md),
  [package](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/computer-use/cua-mcp/README.md)
- [Claude Code](https://code.claude.com/docs/en/computer-use), [Codex](https://developers.openai.com/codex/app/computer-use),
  [Claude API tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool)
- [Images in tool messages](https://community.openai.com/t/gpt4-o-support-for-image-urls-as-tool-responses/907546)

## Asking by risk (2027-01-01)

Asking once per website still asked about puzzles, and a yes for a website also covered its "Pay" button. So the built-in
browser now asks by what a step could cost (`src/mcp/risk.rs`).

| | Who judges | What always asks |
|---|---|---|
| **Gemini API** ([computer use](https://ai.google.dev/gemini-api/docs/computer-use)) | a safety system beside the model; each action is allowed, `require_confirmation` or blocked | what that system says; the app has to ask |
| **Claude in Chrome** ([permissions](https://support.claude.com/en/articles/12902446-claude-in-chrome-permissions-guide)) | in its automatic mode a safety check screens each action | sensitive information, authorizations, permanent deletion; purchases and new accounts are not done at all |
| **OpenAI** ([Operator system card](https://openai.com/index/operator-system-card)) | the model is trained to confirm | purchases, sending email, deleting; it names prompt injection as an open weakness |

(From search summaries of these pages, not a full read.) They disagree on **who judges**: a second system, or the model itself.

Ours: the model judges each step in a required `risk` argument, and fixed rules in forge judge it too. **Either can raise the
risk, neither can lower it**, as with `bash`, where two readers judge a command. A page can talk the model into "low", so the
model alone would be no check at all; the rules alone know some English words and nothing of what a step is for.

- Rejected: a second model per step. It catches more, and costs a request and a wait for each click. It can replace
  `risk::seen` later.
- Rejected: the same for drivers from `mcp.json`. Those may be signed in to everything; they keep asking per website.
- What is given up: a page on the internet can be opened without a question, so a few words of private data could leave in
  an address or a search field unseen. Keys, card numbers and long texts are caught.
- Not tested: how well a real model judges. Read `risk` in the session logs.

## Several steps in one call (2027-01-01)

Measured in two sessions that played Loldle with `muse-ember-1.1`: a guess took five calls (type, snapshot, click or Enter,
snapshot, screenshot). The browser needed about a second for each; the model took 1 to 4 s between calls early on and 10 to
30 s later, with the prompt grown from 9k to 42k tokens. It never sent two calls in one reply.

`browser_batch` (`src/mcp/batch.rs`) runs a list of steps in order, as the tool of that name in Claude in Chrome does. Each
step goes through the dispatcher's own check when its turn comes. The first one that fails, or that a person has to
allow, ends the batch.

- Rejected: one question for the whole batch. The steps act on pages nobody has seen yet.
- Rejected: only telling the model to send several calls in one reply. Forge runs those too, but after a failure the rest
  would still run.

## Forgetting old pages (2027-01-01)

A page has to be read once before anyone can say what on it matters, and only the model can say it. In the measured session
it wrote something down in 6 of 28 replies, so dropping pages silently would lose what it had learned.

1. Old looks (snapshots, screenshots, batches), without the newest 3, reach 15,000 tokens.
2. The next request still has all of them, plus a late reminder: these go after your reply, write down what you need.
3. After a reply with text they are dropped (`context.pruned`). After one without text the model is told once more; then
   they go anyway. The session file keeps everything.

The threshold is high because of the prompt cache. Late requests were 99% cached (41,460 of 41,821 tokens). The one drop in
that session made the next request cost $0.0027 instead of $0.00025. So this keeps long visits inside the window; it does
not make short ones cheaper. Replayed on three recorded games, it would have fired in one, at turn 22.

- Rejected: a second model that summarizes each page. It costs a call per page and does not know what the task needs next.
- Rejected: dropping each page as the next one arrives. That loses the cache on every step.
- NAIVE: any text in the reply counts as notes; whether they are good is not checked.
- The general rule for a nearly full window (ARCHITECTURE 12.2) still drops old results without a warning.
