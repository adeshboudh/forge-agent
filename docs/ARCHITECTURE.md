# forge-agent — Architecture v0.1

**Status:** Starting architecture  
**Audience:** Engineering team  
**Primary implementation:** Rust, on `tokio`. Linux and macOS  
**Initial product:** CLI-based autonomous coding agent harness  
**Signature add-on:** background sessions with visible state (§12.1)  

---

## 1. Purpose

forge-agent is a provider-agnostic runtime for building terminal-based coding agents. Its job is to connect a language model to a controlled set of developer tools, maintain an agent session, enforce permissions, and expose the runtime through a CLI.

The first milestone is deliberately small: a user should be able to run a command such as:

```bash
forge "find the failing authentication test, fix it, and run the test again"
```

The harness should let the model inspect the repository, choose tools, edit files, execute permitted commands, observe results, continue reasoning, and finally return a concise result.

This document defines the boundaries for **v0.1**. It is intended to guide implementation rather than describe a finished product.

---

## 2. Goals

### v0.1 goals

1. Run an interactive or one-shot coding agent from the terminal.
2. Support multiple model providers through one internal provider contract.
3. Give the model a small, controlled set of repository and shell tools.
4. Execute every tool through a central registry and permission layer.
5. Maintain a structured session/event history.
6. Stream agent activity to the CLI without coupling the runtime to terminal rendering.
7. Load project-level instructions such as `AGENTS.md`.
8. Fail safely and provide enough diagnostics for development.
9. Use near-zero CPU while idle and bounded memory in long sessions.
10. Run sessions in the background and report their state (after the core loop).

### Non-goals for v0.1

Do **not** block the first release on:

- multi-agent orchestration
- graphical UI
- polished full-screen TUI
- a background daemon
- browser automation
- remote distributed execution
- long-term semantic memory
- marketplace/plugin ecosystem
- automatic Git push/merge
- complex OS-level sandboxing on every platform

These can be added after the core loop is reliable.

---

## 3. Architectural principles

### 3.1 The agent core is provider-agnostic

The runtime must not contain DeepSeek-, OpenAI-, Anthropic-, Gemini-, Ollama-, or vLLM-specific logic. Provider-specific request/response formats belong in adapters.

### 3.2 The UI is not the agent

The CLI/TUI only sends input and renders events. Agent behavior belongs in the runtime.

### 3.3 The model never executes tools directly

The model proposes tool calls. The harness validates, authorizes, executes, captures, and returns the result.

### 3.4 Every capability is a tool

Repository reads, edits, search, shell execution, Git operations, and future browser/MCP capabilities all use a common tool contract.

### 3.5 Dangerous operations are policy decisions

Permission checks occur before execution. The model cannot bypass them through prompting.

### 3.6 Sessions are first-class data

The system stores structured events, not only the final assistant response. This enables resume, debugging, replay, compaction, and future branching.

### 3.7 Prefer a small reliable core

v0.1 should have fewer capabilities that work predictably rather than many partially reliable features.

---

## 4. System overview

```text
User
  |
  v
CLI / REPL
  |
  v
Agent Session
  |
  v
Agent Runtime / Loop
  |
  +---------------------> Context Builder
  |                           |
  |                           v
  |                     Provider Adapter
  |                           |
  |                           v
  |                          LLM
  |                           |
  |                    response/tool call
  |                           |
  v                           v
Tool Dispatcher <------- Tool Request
  |
  v
Schema Validation
  |
  v
Permission / Approval
  |
  v
Tool Executor
  |
  v
Tool Result
  |
  +-------------------------> Agent Loop

All meaningful activity -> Event Stream -> Session Store + CLI Renderer
```

The central design is a loop: **build context → call model → execute approved tools → append results → repeat**.

---

## 5. Major components

| Component | Responsibility | Must not own |
|---|---|---|
| CLI / REPL | Parse commands, accept input, display events | Agent reasoning or provider-specific logic |
| Agent Runtime | Coordinate the loop and stopping conditions | Terminal rendering or direct OS access |
| Context Builder | Assemble system prompt, history, project instructions, tool descriptions | Model API calls |
| Provider Adapter | Translate internal requests to a provider API and normalize responses | Tool execution |
| Tool Registry | Register tools, expose schemas, locate implementations | Permission policy |
| Permission Layer | Decide allow / ask / deny | Tool business logic |
| Tool Executor | Execute validated tool calls in a controlled context | LLM calls |
| Session Store | Persist events and metadata | Agent decision-making |
| Event channel | Carry runtime activity to the renderer | Persistent business state |
| Config Loader | Merge defaults, user config, environment, project config | Runtime orchestration |

---

## 6. Agent runtime

### 6.1 Runtime contract

The runtime receives a user turn and owns the model/tool loop until a stopping condition is reached.

```rust
pub async fn run<L: EventLog>(
    &self,
    input: &str,
    log: &mut L,
    render: mpsc::Sender<Event>,
    cancel: CancellationToken,
) -> Result<StopReason, SessionError>;
```

`Err` means the log itself failed. Every other problem is recorded as events and ends with a reason.

### 6.2 Core loop

```text
record run.start, user.message
loop:
    stop if cancelled or out of turns
    messages = build_messages(log)          # the log is the only history
    response = provider.generate(messages, tool schemas, cancel)
    if no tool calls: record the final answer, stop
    for each call:
        record tool.call
        dispatch: lookup, validate, permit, execute, truncate
        record tool.result                  # even when refused or cancelled
record run.end
```

A reply cut off by the output limit is never executed: with tool calls, each gets a failed result and the loop continues; without any, the run ends as an error.

### 6.3 Stopping conditions

- the model returns a final response with no tool calls
- the user cancels the run
- maximum agent turns are reached (default 30)
- maximum tool calls are reached (default 100)
- token/cost/runtime budget is reached (not built yet)
- an unrecoverable provider or harness error occurs
- policy explicitly blocks continuation

Never allow an accidental infinite tool loop.

### 6.4 Runtime and resource rules

- A current-thread `tokio` runtime. No polling loops: waiting is always an await on a channel, socket, child process or file notification.
- Cancellation is a `CancellationToken`, observed with `select!`, including while the provider or a tool is busy.
- Channels are bounded. An event is written to the log before it is offered to the renderer. A full channel makes the loop wait; cancellation ends the wait.
- Blocking or CPU-heavy work (file scans, search) runs in `spawn_blocking`.
- Tool output and scrollback are capped. Large files are streamed, not loaded.

---

## 7. Provider abstraction

The runtime speaks one normalized protocol.

```rust
pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> ProviderCapabilities;
    fn generate(&self, request: ModelRequest, cancel: CancellationToken) -> GenerateFuture<'_>;
}
```

Capabilities: tool calling, streaming, reasoning, vision, maximum context tokens. Streaming gets its own method when the CLI can render it.

Provider adapters are responsible for:

- authentication
- endpoint configuration
- message conversion
- tool schema conversion
- tool-call normalization
- streaming normalization
- usage/token extraction
- mapping vendor errors onto `ProviderError`

Order of adapters:

1. A scripted fake, for tests (built)
2. OpenAI-compatible Chat Completions, configured for Meta's Model API (built)
3. Additional providers as needed

The agent runtime should not change when a new provider is added.

---

## 8. Tool system

### 8.1 Tool contract

A tool author implements a typed trait; every such tool is automatically usable as an untyped one.

```rust
pub trait TypedTool: Send + Sync + 'static {
    type Args: DeserializeOwned + JsonSchema + Send + 'static;
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn risk(&self) -> ToolRisk;
    fn validate(&self, args: &Self::Args) -> Result<(), String>;
    fn run(&self, args: Self::Args, ctx: ToolContext) -> impl Future<Output = ToolOutcome> + Send;
}
```

The registry holds the object-safe `Tool` trait, which splits `prepare` (parse and validate, runs nothing) from `Invocation::execute`. The permission decision happens between them.

One `Args` type yields both the schema sent to the model and the parser. A schema range only describes a limit; `validate` or the type must enforce it.

Recommended first tools:

- `read_file` (built)
- `write_file`
- `edit_file`
- `list_directory` (built)
- `grep`
- `find_files`
- `bash`

### 8.2 Tool execution flow

```text
LLM tool call
   |
   v
Tool Registry lookup
   |
   v
Argument validation (prepare)
   |
   v
Permission evaluation
   |
   +---- DENY ------> return blocked result
   |
   +---- ASK -------> request user approval
   |
   +---- ALLOW
   v
Execute (path and command normalization happen here or in prepare)
   |
   v
Normalize/truncate result
   |
   v
Record event
   |
   v
Return result to model
```

Path-taking tools must resolve paths through `security::paths`, which follows symlinks one component at a time and refuses files that look like secrets by name. A tool that walks directories must apply the same check to each file it finds.

### 8.3 Tool result format

```rust
pub struct ToolOutcome {
    pub ok: bool,
    pub output: Option<String>,
    pub error: Option<String>,
    pub metadata: Option<Value>,
}
```

Do not expose unlimited output to the model. Tools bound themselves, the dispatcher has a backstop, and truncation is always stated in the text.

---

## 9. File editing strategy

File modification is a high-value and high-risk part of a coding agent.

For v0.1:

- `read_file` returns line-aware text with sensible size limits.
- `write_file` creates or replaces a complete file only after path validation.
- `edit_file` performs explicit, deterministic replacements or patch application.
- every write should emit a change event
- writes should be limited to the active workspace unless explicitly approved

Avoid letting the model produce arbitrary shell redirections as the primary editing mechanism. A dedicated edit tool gives the harness better validation, diffs, logging, and future rollback support.

---

## 10. Shell execution

The `bash` tool should be treated as a privileged capability.

Example risk classification:

| Class | Examples | Default |
|---|---|---|
| Read-only | `pwd`, `ls`, `git status`, tests that do not mutate source | Allow |
| Workspace mutation | package install, formatter, generated files | Ask or configurable |
| External side effect | network upload, Git push, deployment | Ask |
| Destructive / privilege | `rm -rf`, `sudo`, force push | Deny or explicit strong approval |

The policy engine should evaluate the parsed command, working directory, environment, and current permission mode.

v0.1 does not need a perfect command parser, but permission logic must be centralized so it can improve independently.

---

## 11. Permission model

Start with three modes:

### PLAN

Read/search only. No repository mutation or shell side effects.

### WORK

Allow normal workspace edits and safe development commands. Ask before operations classified as externally impactful or destructive.

### FULL

Broader execution privileges, but hard-deny rules may still apply.

Conceptual decision:

```ts
type PermissionDecision =
  | { type: "allow" }
  | { type: "ask"; reason: string }
  | { type: "deny"; reason: string };
```

Permissions must be enforced by the harness, never only described in the system prompt.

---

## 12. Session and event model

A session represents one continuous agent workspace conversation.

One event per line, in `~/.forge-agent/sessions/<id>.jsonl`. Each carries `seq`, `ts` and `turn`; `cwd`, provider and model are recorded in `run.start`. Files are readable by the owner only.

A newline commits a line. Reopening cuts an unfinished tail; a finished line that does not parse is an error. Transient events (streaming deltas, live tool output) are never written and do not use up a `seq`. Nothing calls `fsync` yet.

Example:

```json
{"type":"run.start","input":"fix the auth test","cwd":"/repo","provider":"fake","model":"fake-1"}
{"type":"user.message","text":"fix the auth test"}
{"type":"assistant.message","text":"I will inspect the authentication code."}
{"type":"tool.call","id":"t1","tool":"grep","args":{"pattern":"authenticate"}}
{"type":"tool.result","id":"t1","ok":true,"output":"..."}
{"type":"run.end","reason":"final_response"}
```

### Why events instead of only messages?

Events let us later implement:

- resume and crash recovery
- replay
- debugging
- analytics
- token/cost accounting
- context compaction
- branching
- alternate UIs

### 12.1 Session state and background sessions

State is computed from the log and an exclusive lock on `<id>.lock`, never stored. It describes the latest run.

| State | Condition |
|---|---|
| `running` | lock held, no unanswered `approval.required` |
| `waiting_approval` | lock held, unanswered `approval.required` |
| `completed` | `run.end` with `final_response` |
| `cancelled` | `run.end` with `cancelled` |
| `failed` | `run.end` with any other reason |
| `interrupted` | no `run.end` and lock free |

Planned: one detached process per session, `forge ps` reading these files on demand, `forge attach` following the log through file notifications, and a per-session Unix socket for approvals and cancellation. There is no daemon. Rejected: a supervising daemon (its own lifecycle, shared failure) and tmux as the substrate (external dependency, and the log is needed anyway). `portable-pty` is only needed if `bash` must give a child a terminal.


---

## 13. Context builder

The context builder determines what the model sees on each loop iteration.

Inputs may include:

1. base system instructions
2. selected permission mode
3. project instructions (`AGENTS.md`)
4. relevant session history
5. summarized/compacted older history
6. registered tool schemas
7. current workspace metadata

The provider adapter should not decide application-level context policy.

### Context priority

```text
Harness safety/system rules
        >
Project instructions
        >
Current user request
        >
Session history/tool results
```

Project instructions cannot override hard harness safety or permission rules.

---

## 14. Project instruction discovery

At session start, look for project guidance in a deterministic order, for example:

```text
<repo>/AGENTS.md
<repo>/.agent/AGENTS.md
<repo>/.agent/SYSTEM.md
```

v0.1 should keep discovery simple. Later versions can support hierarchical instructions when working inside monorepos.

---

## 15. Event stream and presentation

The runtime emits semantic events and never prints.

```rust
enum EventPayload {
    RunStart, RunEnd,
    UserMessage, AssistantDelta, AssistantMessage,
    ToolCall, ToolOutput, ToolResult,
    ApprovalRequired, ApprovalDecision,
    Usage, Error,
}
```

Each variant has fields and is tagged `type` on the wire (`run.start`, `tool.call`, ...). The CLI decides how they look. The same stream can power a TUI, an editor extension, a web UI, a headless server and tests.

---

## 16. CLI boundary

The CLI package is responsible for:

- argument parsing
- interactive REPL
- slash commands
- keyboard cancellation
- approval prompts
- event rendering
- selecting model/provider/session

Suggested v0.1 commands:

```bash
forge
forge "explain this repository"
forge -p "fix the failing test"
forge --model deepseek/<model>
forge --resume <session-id>
forge --detach "fix the failing test"
forge ps
forge attach <session-id>
```

Suggested interactive commands:

```text
/help
/model
/mode
/status
/new
/resume
/compact
/clear
/exit
```

Do not place provider HTTP calls or tool logic inside CLI command handlers.

---

## 17. Configuration

Use layered configuration with predictable precedence:

```text
Built-in defaults
   <
User config
   <
Project config
   <
Environment variables
   <
CLI flags
```

Possible user config location:

```text
~/.forge-agent/config.json
```

Possible project config:

```text
.forge-agent/config.json
```

Example:

```json
{
  "provider": "deepseek",
  "model": "default",
  "permissionMode": "work",
  "maxTurns": 30,
  "toolOutputLimit": 20000
}
```

Secrets such as API keys must come from environment variables or a dedicated secure credential mechanism, not committed project configuration.

---

## 18. Error handling

Separate errors into categories:

- provider/authentication errors
- rate-limit/transient provider errors
- malformed model/tool-call errors
- validation errors
- permission denials
- tool execution errors
- filesystem errors
- cancellation/timeouts
- internal harness bugs

A tool failure is usually data for the agent, not necessarily a reason to crash the entire run. For example, a failed test command should return its exit code/output to the model so it can continue.

Internal invariants and corrupted session state should fail loudly.

---

## 19. Observability

v0.1 should collect enough information to debug agent behavior:

- session ID
- provider/model
- turn number
- tool name and duration
- tool exit status
- token usage when available
- retry count
- permission decisions
- model latency

Do not log secrets or unrestricted file contents by default.

Diagnostics go through `tracing` to stderr. A `--debug` mode can expose more during development.

---

## 20. Testing strategy

The most important tests are not UI tests.

### Unit tests

- provider normalization
- tool schema validation
- path restrictions
- permission decisions
- config precedence
- session serialization

### Agent-loop tests

Use a fake provider that returns predetermined tool calls.

Example test:

```text
Fake model -> read_file
Harness executes read_file
Fake model -> edit_file
Harness applies edit
Fake model -> bash(test)
Harness executes test
Fake model -> final answer
Assert event order and resulting file
```

This lets us test the harness deterministically without paying for model calls.

### Integration tests

Run against a small fixture repository and optionally a real provider behind an explicit environment flag.

---

## 21. Repository structure

```text
forge-agent/
├── AGENTS.md
├── README.md
├── Cargo.toml
├── mise.toml
├── docs/            # this file, study notes, designs and plans
├── src/
│   ├── lib.rs
│   ├── main.rs      # argument parsing and rendering only
│   ├── agent/       # events, runtime, context
│   ├── providers/   # provider, fake
│   ├── tools/       # tool, registry, dispatcher, read_file
│   ├── security/    # permissions, paths
│   └── session/     # event log, store, state
└── tests/
```

One package: a library and the `forge` binary. A workspace split is mechanical if it becomes useful.

---

## 22. Milestones

### Milestone A: read-only agent

| Part | Status |
|---|---|
| Events, tool contract, registry, `read_file`, path containment | built |
| Provider contract, fake provider | built |
| Permissions (read-only), dispatcher, agent loop | built |
| JSONL session store, session state | built |
| OpenAI-compatible adapter (Meta) | built |
| `list_directory` | built |
| `grep`, `find_files` | next |
| CLI rendering | built |

```bash
forge "inspect this repository and explain where authentication is implemented"
```

### Milestone B: coding agent

`edit_file`, `write_file`, `bash`, permission modes, approval flow.

```bash
forge "find the failing test, fix the problem, and run the relevant tests"
```

### Milestone C: background sessions

`--detach`, `forge ps`, `forge attach`, approvals over the session socket (§12.1). Comes after B because `waiting_approval` needs approvals to exist.

### Milestone D: usable daily CLI

Streaming, resume, context compaction, `AGENTS.md` loading, model switching, diffs, cancellation from the keyboard, usage reporting, fleet view (`ratatui`).

Provider switching, persistent memory and stricter sandboxing or worktrees stay separate modules and block nothing above.

---

## 23. Initial technical decisions

| Decision | v0.1 choice | Reason |
|---|---|---|
| Language | Rust | Single binary, low idle footprint, suited to long-running background sessions |
| Async runtime | `tokio`, current-thread | Event-driven waiting and cancellation |
| Session format | JSONL | Append-friendly, inspectable, easy to debug |
| UI | Standard CLI/REPL | Avoid TUI complexity before runtime is stable |
| Provider design | Adapter trait, raw HTTP | Enables model/provider replacement |
| Tool validation | `serde` types plus `schemars` schemas | One declaration validates and describes |
| Editing | Dedicated edit/write tools | Safer and more observable than shell-only editing |
| Permissions | Central allow/ask/deny engine | Keeps security separate from prompting |
| Runtime output | Event stream | Decouples agent core from UI |

---

## 24. Open questions

These do not need to be answered before Milestone A, but should be tracked:

1. ~~Default provider and model?~~ Meta, `muse-spark-1.3-contributor` (its content may be used for training).
2. ~~SDK or raw HTTP?~~ Raw HTTP (`docs/notes/stack.md`).
3. What patch format should `edit_file` support first?
4. How should shell command classification work across Linux and macOS, and is Windows in scope?
5. What is the default tool-output truncation policy?
6. How should context compaction summarize old tool results?
7. Should Git checkpoints be automatic before a mutation run?
8. At what stage do we introduce OS-level sandboxing?
9. Do extensions run in-process or through a separate protocol?
10. Which public APIs should be considered stable for a future SDK?

---

## 25. Definition of v0.1 success

v0.1 is successful when the following workflow works reliably in a small repository:

```text
User asks for a code change
        ↓
Agent searches repository
        ↓
Agent reads relevant files
        ↓
Agent proposes an edit tool call
        ↓
Harness validates + authorizes edit
        ↓
Agent runs relevant tests through bash tool
        ↓
Agent observes failure/success
        ↓
Agent can iterate if necessary
        ↓
Agent returns a concise final result
        ↓
Session can be inspected and resumed
```

If this works without the CLI containing agent logic, without the model directly controlling the OS, and without provider-specific code leaking into the runtime, the architecture is on the right foundation.

---

## 26. Next action

Finish Milestone A: add `grep` and `find_files`. The first end-to-end target is:

```bash
forge "read Cargo.toml and explain what this project does"
```
