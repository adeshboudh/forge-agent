# Spec: approval for browsers and desktop apps

Status: built on `feat/screen-approval` after "go ahead and build it" (2026-12-29). The design was not reviewed
separately; every item marked **(call)** is a choice the builder made. Background: `docs/notes/computer-use.md`.

## Intent

A person can tell what a click will do, and says yes to a website or an app instead of to every click.

## What is wrong today

Forge knows an MCP tool only by name. The question for a click reads `element_token: s00000002:2, pid: 466807`. `readOnly`
trusts a name although the effect can depend on an argument: `browser_snapshot` with a `filename` overwrote a project file.
And every click asks, which teaches people to stop reading.

## Approaches

1. **Forge knows a few drivers (chosen).** The person writes `"screen": "playwright"` or `"cua"` on a server. A small table
   per driver says which tools and arguments forge understands. Costs: a table to maintain for each driver.
2. **Patterns in `mcp.json`** (tool, argument, allow). Works for any server, but the person has to write security rules, and
   a pattern cannot know which site the browser is on.
3. **Let the driver decide** (Cua's `bounded` manifest, `--pid`). Enforced below forge, but fixed at launch, different for
   each driver, and absent in Playwright. Good as a second layer.

## Behavior

- The question names the action, the control and the place: `click button "Save" on http://localhost:8080`.
- **"Always" covers one website (scheme, host, port) or one running process**, until this forge process ends. It is not
  saved **(call)**: Claude Code also grants apps per session.
- A page snapshot does not ask. A snapshot with `filename`, or any argument forge does not know, asks every time.
- Anything not in the table asks every time, as today.
- Terminals are refused in every mode except bypass: typing `rm` into a terminal goes around the `bash` checks.
- `readOnly` is ignored on a server with `screen`: the table is more exact.
- `plan` still refuses all of it except the page snapshot.

## Where the facts come from

What a yes covers must not depend on text a page or an app can write.

- **Website:** the `Page URL` line of the last result. A page's `alert()` text can contain a fake one (tried), so nothing
  after `### Modal state` is read. A successful call without any header, such as typing, keeps the website. Anything else but exactly one `### Page` means "unknown", which asks every time.
- **App:** the process id in the call, looked up by forge in the operating system, with its start time, so a reused id is a
  different app. The driver refuses a window or element of another process (tried).
- **Control names** come from the last snapshot. They are shown, never used to decide. An element inside a frame from
  another page, or one that is not in the last snapshot, is not covered by a yes to the website.

## Not in this step

Images, a stop key, one session at a time on the desktop, and macOS process lookup (there, apps ask every time).
