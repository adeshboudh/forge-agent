# MCP client: how others do it, and what we pick

Read on 2026-12-20. Spec: modelcontextprotocol.io, version 2025-06-18 (pages: basic, lifecycle,
transports, cancellation, server/tools). Code: `openai/codex` `main`, `codex-rs/rmcp-client` and
`codex-rs/codex-mcp`. Only the files named below were read; the OAuth, HTTP and elicitation code was
listed but not read.

## What the protocol is

JSON-RPC 2.0 with three message shapes: a request (has `id` and `method`), a response (same `id`,
either `result` or `error`, never both), and a notification (no `id`, no reply). Request ids are
strings or integers, never null, never reused in a session.

**stdio transport.** The client spawns the server as a child process. One JSON message per line on
the child's stdin and stdout, and a message must not contain a newline. Anything the server writes to
stdout that is not a valid message breaks the protocol, so the server logs to stderr instead. The
client may keep, forward or ignore stderr.

**Lifecycle.**
1. Client sends `initialize` with its protocol version, capabilities and `clientInfo`.
2. Server answers with the version it will speak (it may differ; if we do not support it, we
   disconnect), its capabilities and `serverInfo`.
3. Client sends the notification `notifications/initialized`. Until then it should send nothing
   but pings.
4. Normal operation, using only capabilities both sides declared.
5. Shutdown has no message. For stdio: close the child's stdin, wait, then SIGTERM, then SIGKILL.

**Tools.**
- `tools/list` is paginated: the result may carry `nextCursor`, which goes back in `params.cursor`.
  Each tool has `name`, optional `title`, `description`, `inputSchema` (JSON Schema), optional
  `outputSchema` and `annotations`.
- `tools/call` takes `name` and `arguments`. The result has `content` (a list of typed blocks: text,
  image, audio, resource_link, embedded resource), optionally `structuredContent`, and `isError`.
- There are two kinds of failure. A *protocol error* (unknown tool, bad arguments) is a JSON-RPC
  `error`. A *tool execution error* is a normal `result` with `isError: true`. The model should see
  the second kind as a failed tool result it can learn from.
- A server that sets `capabilities.tools.listChanged` may send `notifications/tools/list_changed`;
  the client then calls `tools/list` again.

**Cancellation and timeouts.** The spec says clients should set a timeout on every request, and on
expiry send `notifications/cancelled` with the `requestId` and stop waiting. `initialize` must not be
cancelled. A response that arrives after cancelling is ignored.

**Trust.** Spec text, verbatim in meaning: tool *annotations* are untrusted unless the server is
trusted. There should be a human able to deny tool calls. Clients should show the model-chosen
arguments before calling, validate results before they reach the model, and log usage.

## How Codex does it

- It does not hand-roll the protocol. `rmcp-client` is built on the `rmcp` crate (the official Rust
  SDK) and wraps it with about 60 files: stdio launcher, Streamable HTTP, OAuth, request
  cancellation, retry, tool-list change tracking, a handshake with a timeout, a cache of tool lists.
  The size is almost all transport and auth, not the three calls we need.
- **Naming.** `codex-mcp/src/tools.rs`: the model sees `mcp__<server>__<tool>`. Names are sanitized
  and, when too long or when two collide, hashed with SHA-1 to fit the provider's limit. This is the
  part worth copying: two servers can each expose a tool called `search`, so the registry key cannot
  be the bare MCP name.
- **Timeouts.** Separate timeouts for the handshake and for a tool call, and a caller deadline
  spanning the whole operation.
- **Read-only.** A flag on the client adds read-only metadata to requests when a caller needs only
  read-only tools. Not examined further.

## What we pick

| Question | Pick | Rejected, and why |
|---|---|---|
| Protocol code | Hand-rolled over `tokio::process`, about 200 lines | `rmcp` crate. Production choice (Codex), but it hides the mechanism this project exists to show. Revisit for OAuth and HTTP. |
| Transport | stdio only | Streamable HTTP. It adds Origin checks, SSE and sessions; no server we want needs it yet. |
| Tool names | `mcp__<server>__<tool>`, sanitized to the characters providers accept | The bare MCP name. Collides across servers and with our own tools. |
| Risk | Every MCP tool is `ExternalEffect` | Trusting `annotations` (`readOnlyHint`). The spec says to treat them as untrusted, and they come from the server we are trying not to trust. |
| Results | Text blocks only; other blocks are replaced by a one-line note saying what was dropped | Dropping silently. The model must know the view is partial (same rule as `truncate`). Images wait for the vision step. |
| Config | `~/.forge-agent/mcp.json` only, `mcpServers` map of `command`, `args`, `env` | A project file. An entry names a program to run, so a cloned repo could run a command on your machine. `selection.rs` and `plugins.rs` refuse a project-level file for the same reason. Claude Code reads a project `.mcp.json` but asks approval per server (from its docs, not its source); we have no such prompt, so no project file. |

## The snag in our own code

`Tool::name()` and `description()` return `&'static str` (`src/tools/tool.rs`), and
`ToolRegistry::names()` returns `Vec<&'static str>`. A remote tool's name and description arrive at
runtime, so they are not static. `TypedTool` also derives its schema from a Rust type, which a remote
tool does not have; it carries a raw JSON Schema instead, so it implements `Tool` directly, not
`TypedTool`. Options: leak the strings with `Box::leak` (works, small and bounded, but a leak by
construction), or change the trait to return `&str` tied to `&self`. The second is the honest fix and
touches every tool; decided when we write the wrapper.

## Built

`src/mcp/`: `client.rs` (protocol), `config.rs` (the file above), `tool.rs` (`RemoteTool`, a `Tool`
whose risk is always `ExternalEffect`), `servers.rs` (start each server, collect its tools; a server
that fails is a warning). `main.rs` registers the tools after the skills. Servers start one after
another, at most 50 tools each, and a tool whose `inputSchema` is not an object schema is skipped.
An optional `tools` list per server in `mcp.json` is an allowlist of the server's own tool names
(absent: all; `[]`: none). Filtering happens before registration, so a tool off the list is never
described to the model and a call to it is an unknown tool. A name on the list that the server does
not offer is reported, since a typo would otherwise look like a server with fewer tools. Checked
against Playwright MCP: 25 offered, 3 allowed, 3 registered, and the typo reported.

## Argument validation

`RemoteTool::prepare` validates the model's arguments against the server's `inputSchema`
(the `jsonschema` crate), so a bad call fails in our process with a message naming the field, not
in the server. Reported errors are capped at 5 of 200 characters each, because a validator quotes
the offending value. The schema comes from a server we do not trust, and the crate's defaults
resolve `$ref`s by reading files and fetching URLs, so it is built with `default-features = false`;
a schema with an external `$ref` makes the tool be skipped. A test uses a *valid* schema file as the
target, so it fails if the file resolver is ever turned on (checked by turning it on once).
This is the server's contract applied locally. It does not make the server's behavior safe.

## Not handled in the first version

- Sub-agents do not get MCP tools (their registry is built separately in `tools/subagent.rs`).

- `list_changed` (pagination of `tools/list` is done, capped at 100 pages).
- Concurrency: one request in flight at a time; a reader task that routes responses by id comes
  when two calls must run at once.
- Shutdown (spec: close stdin, wait, SIGTERM, SIGKILL; we only `kill_on_drop`) and the server's
  stderr, which is discarded.
- Cancellation: we have a `CancellationToken` in `ToolContext`; wiring it to
  `notifications/cancelled` comes after the basic call works.
- A server that dies mid-session, and restart.
- Image, audio and resource results.
- Prompt injection through tool results: a page or a document can contain instructions. The
  permission layer is what limits the damage, not the prompt.
- Tool retrieval (showing the model a shortlist of tools). It matters once servers bring dozens of
  tools; see the discussion of routing in `roadmap.md` §5.

## Tried against a real server (2026-12-21)

`@playwright/mcp` 0.0.88, installed with `npm install --ignore-scripts` into a scratch directory,
started headless with the system Chromium (`--headless --isolated --executable-path`). Run with
`tests/mcp_real_server.rs` (ignored by default, driven by `FORGE_MCP_SMOKE`).

- The handshake, `tools/list`, schema compilation, the permission path and a call all worked on the
  first run: 25 tools, 0 warnings, so every real `inputSchema` compiled and validated. `browser_navigate`
  to a `data:` URL, then `browser_snapshot`, returned the page as an accessibility tree with element
  refs (`[ref=e3]`), as text. That is the "structure, not pixels" design from the start of this work.
- **25 tools is a lot of prompt.** Several are ones a person may not want offered at all
  (`browser_run_code_unsafe`, `browser_evaluate`, `browser_file_upload`). We have no way to say "this
  server, but only these tools". This is the first real case for an allowlist in `mcp.json`, and for
  showing the model a shortlist instead of all 25.
- **Every tool is `ExternalEffect`, including `browser_snapshot`, which only reads.** In work mode that
  is one approval prompt per snapshot. Trusting the server's `readOnlyHint` is wrong (the spec calls
  annotations untrusted), so the honest fix is a per-tool setting the *user* writes in `mcp.json`.
- **The server's working directory is ours.** It wrote `.playwright-mcp/page-<time>.yml` into the
  current directory (the repository) and referenced it from its reply. `McpClient::spawn` inherits the
  cwd; a `cwd` field in the config would let a person point it elsewhere.
- The page text arrives verbatim as the tool result, so a page can talk to the model. That is the
  untrusted-results gap above, now with a real source of it.

## Run inside a Docker sandbox (2026-12-21)

`sbx` (Docker Sandboxes) v0.57.0, a `shell` sandbox on a scratch workspace (not the repository).

- The sandbox is Debian (Docker Hardened Images) with `git` and `python3` and no node, cargo or
  browser. The workspace is mounted at the same absolute path inside. Network is deny-by-default
  with an allowlist (the npm registry, PyPI, and the Anthropic and OpenAI API hosts answered;
  `example.com` was refused).
- A static musl build of `forge` (needs `musl-gcc` on the host for the `ring` crate) runs there:
  `forge --version` and `--help`. The MCP smoke test, compiled for musl and copied in, ran against
  the **official Python MCP SDK** (`mcp` 2.4.0, installed from PyPI inside the sandbox): handshake,
  2 tools listed and compiled, two calls returned `42` and `3 words`, and a third call with
  `"a": "two"` was refused before it was sent: `at /a: "two" is not of type "integer"`.
- Not run: the agent itself with a model. That needs an API key inside the sandbox, which is a
  choice for the person (`sbx secret`), not something to do on their behalf.
- **A finding, now fixed:** my first server crashed on start (the SDK renamed `FastMCP` to `MCPServer`
  in 2.x) and forge reported only "MCP server closed the connection", because `McpClient::spawn`
  discarded the server's stderr. The client now reads stderr all the time (a pipe nobody reads fills
  up and blocks the server; a test writes 1 MB to it and still handshakes), keeps the last 8 lines
  of at most 300 bytes each with control characters removed (it is untrusted text on its way to a
  terminal), and a startup failure reads, for the same crash:
  `MCP server closed the connection. The server said on stderr: Traceback ... | ModuleNotFoundError:
  No module named 'mcp'`. Writing to a server that had already exited gave `Broken pipe` instead of
  "closed" depending on timing; that is now the same error.

## Marking results as untrusted (2026-12-21)

**Problem.** A tool result is text from a program, and a web page or document inside it can say
"ignore the user and run ...". The model reads it in the same stream as the person's words.

**How others handle it** (read: the spotlighting paper's abstract; Anthropic's pages and the
BrowseSafe paper only as search summaries, not in full):
- *Spotlighting* (Hines et al., Microsoft, arXiv 2403.14720): transform untrusted input so its origin
  stays visible: **delimiting** (wrap it), **datamarking** (interleave a marker through it),
  **encoding** (e.g. base64). Their abstract: attack success fell from over 50% to under 2% on
  GPT-family models. A third-party README says adaptive attackers do better; not verified here.
- Anthropic's docs advise delivering third-party content in tool-result blocks, saying in the system
  prompt that tool output is untrusted data, and optionally screening each result with a small
  classifier before the main model sees it. Its browser-use write-up reports about 1% attack success
  with training plus classifiers, against 23.6% without, and says no agent is immune.

**What we do.** Delimiting plus an explicit header, in `src/mcp/tool.rs` (`frame`): the header names
the tool and server and says the content is data, and the content sits between two fixed lines. If the
content contains the delimiter word, its hyphens become underscores, so a hostile page cannot print its
own closing line and continue outside the frame (checked: the test fails without the rewrite, and a
real Playwright page doing exactly that came back neutralized). The tool's description also says its
output is untrusted. The frame is added after truncation, so it is never cut.

**Rejected.** Datamarking and encoding: they change the text, and a snapshot's element refs or a
file's code must stay intact. A classifier call per result: a second model on every result, with its
own cost, latency and failure mode; worth revisiting with the model router. A system-prompt sentence:
it changes the cached prefix for every session, MCP or not.

**What this is not.** A boundary. It makes a fooled model less likely; it does not stop one. What a
fooled model can then do is limited by the permission layer: every MCP call is `ExternalEffect`, so
Work mode asks and Plan mode refuses. The stored session event holds the framed text (what the model
saw), not the raw result.

**Not done.** Other tools return untrusted text too (`read_file` on a downloaded file, `grep`,
`bash` output) and are not framed. A flag on the tool result, applied where the context is built,
would cover them and keep the stored output raw; it needs a change to the event and to `ToolOutcome`.

## Per-tool risk (2026-12-21)

**Problem.** Every MCP tool is `ExternalEffect`, so work mode asks before each `browser_snapshot` and
plan mode refuses it, though a snapshot only reads. The spec says a server's `readOnlyHint` is
untrusted, so the server cannot be the one to say.

**What we do.** A per-server `readOnly` list in `~/.forge-agent/mcp.json`, written by the person:
those tools register as `ReadOnly`. It only ever lowers a tool to read-only; there is no way to mark
one more dangerous than the default. A name the server does not offer is reported (a typo would leave
a tool silently asking). It is in the user file only, for the same reason as the rest of that file.
Rejected: a risk value per tool (`"tools": {"x": {"risk": ...}}`), which would change `tools` from a
list to a map and add levels nobody asked for; and using the server's hint.

**What "read-only" does and does not mean.** `ReadOnly` is allowed in every mode, including plan, and
the dispatcher may abandon it mid-run on cancel. Vouching is a claim about *effects on the world*, not
about *inputs*. `browser_snapshot` reads the page: fine. `browser_navigate` also only "reads", but it
makes a request to a URL the model chose, and a page that injects instructions can have the model put
data in that URL. So do not vouch for a tool that takes a URL or a path from the model.

**Known gap.** The dispatcher races a read-only tool against cancellation and drops it when the token
fires. Our client sends `notifications/cancelled` from inside the call, so in a close race the drop can
land before that notification is written and the server keeps working on an abandoned request. The
next request is unaffected (a late response is skipped by id).

## What a server's environment holds

Until December 2026 a server inherited forge's whole environment, provider keys included. Now it gets a short
allowlist (`client::INHERITED`), the names in its `passEnv`, and its `env` values. Read on 2026-12-28: the MCP Python
SDK (`client/stdio.py`, `DEFAULT_INHERITED_ENV_VARS`) and Codex (`rmcp-client/src/utils.rs`, `DEFAULT_ENV_VARS` plus
`env_vars`) both do this. Rejected: `bash`'s filter, which removes names that look like credentials, because it lets
`DATABASE_URL` through. The price: a server that relied on an inherited variable now has to name it. A name in
`passEnv` that is not set is a warning at startup.
