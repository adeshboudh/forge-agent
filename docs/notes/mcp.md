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
| Config | A `mcp_servers` table in `.forge-agent/config.json`: name, command, args, env | Auto-discovery. A project file that starts programs is a code-execution surface, so a server only starts if the user configured it. |

## The snag in our own code

`Tool::name()` and `description()` return `&'static str` (`src/tools/tool.rs`), and
`ToolRegistry::names()` returns `Vec<&'static str>`. A remote tool's name and description arrive at
runtime, so they are not static. `TypedTool` also derives its schema from a Rust type, which a remote
tool does not have; it carries a raw JSON Schema instead, so it implements `Tool` directly, not
`TypedTool`. Options: leak the strings with `Box::leak` (works, small and bounded, but a leak by
construction), or change the trait to return `&str` tied to `&self`. The second is the honest fix and
touches every tool; decided when we write the wrapper.

## Not handled in the first version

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
