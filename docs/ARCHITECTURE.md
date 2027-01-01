# forge-agent — Architecture v0.2 (Rust + modular add-ons)

**Status:** Active architecture  
**Audience:** Engineering team  
**Primary implementation:** Rust, on `tokio`. Linux and macOS  
**Initial product:** CLI-based autonomous coding agent harness  
**Signature add-on:** background sessions with visible state (§12.1)  
**Context add-ons:** prefix-cache-first context, output spillover, planning, skills, compaction (§8.4, §12.2, §13)  

---

## 1. Purpose

forge-agent is a provider-agnostic runtime for building terminal-based coding agents. Its job is to connect a language model to a controlled set of developer tools, maintain an agent session, enforce permissions, and expose the runtime through a CLI.

The first milestone is deliberately small: a user should be able to run a command such as:

```bash
forge "find the failing authentication test, fix it, and run the test again"
```

The harness should let the model inspect the repository, choose tools, edit files, execute permitted commands, observe results, continue reasoning, and finally return a concise result.

This document defines the boundaries for **v0.2**. It is intended to guide implementation rather than describe a finished product.

---

## 2. Goals

### v0.2 goals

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

### Non-goals for v0.2

Do **not** block the first release on:

- multi-agent orchestration
- graphical UI
- polished full-screen TUI
- a background daemon
- browser automation
- remote distributed execution
- long-term semantic memory
- marketplace/plugin ecosystem (a first version of plugins, skill install and a marketplace now exists; see `notes/plugins.md`)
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

The harness should have fewer capabilities that work predictably rather than many partially reliable features.

### 3.8 Waiting costs nothing

Background sessions await async I/O, channels and process handles. Nothing busy-polls.

### 3.9 The prompt prefix is stable

System rules, tool schemas and project instructions do not change within a session, so provider caches hit across turns. History is only appended to, except at a compaction (§12.2).

### 3.10 Add-ons layer on the core

Background sessions (the signature add-on), context handling, and isolation (OS sandbox, worktrees, subagents) are separate modules over the same runtime. None of them may require a second loop or bypass the permission path.

---

## 4. System overview

```text
CLI / attach view (ratatui)
       |
       |  direct call, or the session's own socket when detached
       v
Agent runtime  (one process per session, no daemon)
       |
       +--> Context builder: [immutable prefix] + [history] + [late reminders]
       |          |
       |          v
       |    Provider adapter --> LLM
       |
       v
Tool dispatcher
       |
       +--> schema validation and path checks
       +--> permission and sandbox policy (allow / ask / deny)
       +--> executor (async, spawn_blocking, or a PTY)
       +--> output shaper: inline summary + full log as an artifact
       |
       v
Events --> JSONL session store + renderer
```

The central design is a loop: **build context, call model, execute approved tools, append results, repeat**.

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
| Output Shaper | Bound inline output and write the full log to an artifact | Prompting the model |
| Sandbox | Confine child processes | Deciding what is allowed |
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

Capabilities: tool calling, streaming, reasoning, vision, maximum context tokens. `generate_streaming` also sends text as it arrives and still returns the whole reply, so the loop decides from that alone.

Provider adapters are responsible for:

- authentication
- endpoint configuration
- message conversion
- tool schema conversion (schemas arrive sorted by name)
- tool-call normalization
- streaming normalization
- usage/token extraction
- mapping vendor errors onto `ProviderError`

Order of adapters:

1. A scripted fake, for tests (built)
2. OpenAI-compatible Chat Completions, configured for Meta's Model API (built)
3. OpenAI's Responses API (built; docs/notes/responses-api.md)
4. Anthropic's Messages API (next)
5. Additional providers as needed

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
- `write_file` (built)
- `edit_file` (built)
- `list_directory` (built)
- `grep` (built)
- `find_files` (built)
- `bash` (built)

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

### 8.4 Output shaping

Command output can fill the context in one call.

- **Inline budget:** command results return about 6,000 bytes to the model, half from each end. `read_file` and `list_directory` page themselves and keep their own limit.
- **Spillover:** the full stdout and stderr go to `~/.forge-agent/sessions/<session_id>/artifacts/<tool_call_id>.log`, owner-only. The call id comes from the provider, so it is sanitized before it becomes a file name.
- **Summary:** exit code, byte and line counts, first and last part, and the artifact path (at most 50 MB is saved). Duration is on the `tool.result` event.
- **Reading it back:** `read_file` and `grep` may read the current session's artifacts, and nothing else outside the workspace. The access is read-only.

Artifacts stay outside the workspace because raw output can contain secrets that must not land in a repository.

---

## 9. File editing strategy

File modification is a high-value and high-risk part of a coding agent.

For now:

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

The first version does not need a perfect command parser, but permission logic must be centralized so it can improve independently.

### Administrator rights and shell mode

Built: the dispatcher refuses `sudo` and its relatives in every mode, `bypass` included, judging by the command's text. The person runs them in shell mode (`!`), which is not a tool and passes no permission check: the policy engine guards against the model, not against the person's own keyboard. See `notes/shell-mode.md`.

### Background commands

Built: with `background: true` a command belongs to a small runner process (`forge --task`) and not to the worker, so it outlives the run. Its output goes to a file under the session's artifacts. It passes the same permission check as any command. Offered only where a screen is open to hear that it ended. See `notes/background-tasks.md`.

### Without the OS sandbox

Every `bash` command asks in `WORK`, unless the user always allows it. `AUTO` judges a command by its text (`src/security/command.rs` and `destructive.rs`) and runs it without a question unless the text shows one of these:

- **It cannot be undone:** any `rm`, `git reset --hard`, `git clean`, a force push, `sudo`, `DROP TABLE`.
- **It reaches outside this machine:** `git push`, a publish, a deploy, an upload, `ssh`.
- **It names a secrets file or a protected folder**, which the file tools refuse outright.
- **It cannot be read:** an unclosed quote, `$TOOL --flag`, `curl ... | sh`.

With nobody to answer, a question is a refusal. Asking about every `rg` teaches people to press Enter without reading, and then the one that matters is not read either; that is why `AUTO` exists.

**This is not a boundary.** A "safe" build or test command runs arbitrary code from the repository, and that code can reach the network without any command that looks like an upload. Classification by command text is not a boundary on its own.

---

## 11. Permission model

Three modes:

| Mode | Allows |
|---|---|
| `PLAN` | Read, search, `load_skill`, `todo_write`. No repository changes and no shell side effects. |
| `WORK` | Workspace reads and edits, and safe local build and test commands. Asks before external effects (`git push`, uploads, deploys). |
| `AUTO` | Edits and commands without asking. Asks before what cannot be undone, what leaves this machine, and MCP tools. |

`--dangerously-skip-permissions` is a fourth, `BYPASS`: it asks nothing, and no key or message to a running session enters it. The user's `deny` and `ask` rules apply in every mode.

The `WORK` allowance for commands takes effect only when they are confined by the OS sandbox and the user has set `unasked` (§10, `notes/confinement.md`). As built, `WORK` also asks before each edit. The user can answer "always" to a command, which allows that exact text in that folder (`security::allow`).

```rust
pub enum PermissionDecision {
    Allow,
    Ask { reason: String },
    Deny { reason: String },
}
```

Permissions are enforced by the harness, never only described in the system prompt.

The user's own `deny` and `ask` rules for `bash` commands (`~/.forge-agent/permissions.json`) are applied after the mode and can only make its answer stricter. They match command text, so they stop accidents and are not a boundary (§10).

The user's hooks (`~/.forge-agent/hooks.json`) run programs after a tool call and at the final answer. The runtime runs them, records each as `hook.run`, and confines them when commands are confined. See `notes/hooks.md`.

Before the first change of a run, and at its end, the workspace is stored as a git tree in a repository of forge's own (`workspace.snapshot`). `forge undo` restores from it and records `workspace.undo`, which the model is told. See `notes/undo.md`.

### 11.1 Defence in depth

- **Policy layer:** paths resolved and confined to the workspace or worktree, and a decision before execution.
- **OS sandbox (checkpoint 5):** `bash` children get a sanitized environment, a restricted working directory, network restriction, and OS confinement (Landlock or Bubblewrap on Linux, Seatbelt on macOS). The sanitized environment keeps provider keys away from commands. Built for Linux with Bubblewrap, opt-in, see `notes/confinement.md`.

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

There is no `queued` state: with no daemon, nothing schedules sessions.

A session has an id and a name. The id is the log's file name and never changes. The name is derived from the log, never stored: the latest `session.rename` event, else the first message of the first run, cut to one line. A rename appends one event, is never sent to the model, and is refused while a worker holds the log (one writer); `notes/sessions.md` has the reasoning and the next step.

Built: one detached process per session (`--detach`), `forge ps` reading these files on demand, `forge attach` following the log, and a per-session Unix socket for approvals and cancellation (`forge cancel`). Where it differs from the plan: `attach` polls the log every 100 ms instead of using file notifications, and the socket carries approvals and cancellation only. There is no daemon. Rejected: a supervising daemon (its own lifecycle, shared failure) and tmux as the substrate (external dependency, and the log is needed anyway). Interactive commands used to run in a PTY owned by the session process (tools `pty_start`, `pty_write`, `pty_close`); that was removed, see `notes/pty-pane.md`. Commands now run through `bash` only.

The state of a background task is computed in the same way: its lock is held (running), `end.json` exists (ended), neither (lost). Its end is one `task.end` event, written by the worker and not by the runner, since a log has one writer. An idle session is woken by the screen with a run that has no `user.message`.

### 12.2 Compaction (planned)

Triggered when the context passes a threshold (75% of the model's window, at most 400k tokens, which is 40% of a 1M window). The log is never rewritten: each step appends an event, and the context builder reads it as an instruction about what to send.

0. **Old looks at web pages**, whatever the window: dropped in one group, a turn after the model was told to write down what it needs (`compaction::Leaving`, `notes/computer-use.md`).
1. **Prune tool output, no model call.** Older bulky results become stubs naming the artifact. Call names, arguments and recent turns stay.
2. **Summarize, only if still too large.** A checkpoint event records the goal, the TODO list, modified files, key decisions and unresolved errors.

Both change the prompt's prefix, so the cache breaks once at the compaction and holds again afterwards. A pruned or summarized stretch is not re-decided on later turns.

---

## 13. Context builder

The builder decides what the model sees on each iteration, in strict order of stability:

```text
1. Base system rules                      ┐
2. Tool schemas, sorted, + skill manifest ├ immutable prefix (cacheable)
3. Project instructions (AGENTS.md)       ┘
4. Session history                          append-only
5. Late reminders                           this request only
```

- Timestamps, git status, mode and TODO state never go in the prefix.
- Project instructions are read once at session start and recorded, so editing the file mid-session does not change the prefix.
- The provider adapter does not decide context policy.

Built today: all five layers. The skill manifest is recorded as `context.skills`, project instructions (at most 32 KiB) as `context.instructions`.

### 13.1 Late reminders

A `<system-reminder>` block at the end of the message list carries the permission mode, the TODO checklist, turn or token budget warnings, and workspace changes made outside the session.

Each reminder is logged as `context.reminder`, so a replay shows exactly what the model saw, and is left out of later requests. It is sent only when there is something to say: PLAN mode, an unfinished TODO list, 5 or fewer turns or 10 or fewer tool calls left. Outside changes to the workspace are not detected yet.

### 13.2 TODO and plan state

A `todo_write` tool (built) maintains items of `id`, `content` and `status` (`pending`, `in_progress`, `completed`). The list is derived from the log like any other session state and surfaced through the late reminder, so it survives compaction.

### 13.3 Skills

Built. The prefix holds only a manifest: each skill's name and a one-line trigger. `load_skill(name)` reads `.forge-agent/skills/<name>/SKILL.md`, or the user-level one, into the conversation when needed. Skills from a project are untrusted text and cannot change permissions.

### 13.4 Priority

```text
Harness safety and permission rules
        >
Project instructions
        >
Current user request
        >
Session history and tool results
```

Project instructions cannot override hard safety or permission rules.

---

## 14. Project instruction discovery

At session start, look for project guidance in a deterministic order, for example:

```text
<repo>/AGENTS.md
<repo>/.agent/AGENTS.md
<repo>/.agent/SYSTEM.md
```

Discovery stays simple for now. Later versions can support hierarchical instructions when working inside monorepos.

---

## 15. Event stream and presentation

The runtime emits semantic events and never prints.

```rust
enum EventPayload {
    RunStart, RunEnd,
    ProjectInstructions,
    SkillManifest, ContextReminder,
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

Commands, as built (every option and key is in `COMMANDS.md`; `forge --help` is the live text):

```bash
forge                              # no prompt: the full-screen interface (--plain: a line chat)
forge "explain this repository"    # one run
forge --model <MODEL> --mode plan|work|auto
forge --resume <session-id> "next message"
forge --detach "fix the failing test"
forge tui [--session <id>]         # the same screen, or watch one session
forge ps | attach <id> | cancel <id> | rename <id> <name...>
forge agents | update
forge plugin install|list|remove
forge skill install|list|remove
```

Interactive commands are the slash commands of the screen, listed in `COMMANDS.md` (`/help`, `/model`, `/connect`,
`/sessions`, `/new`, `/rename`, `/diff`, `/skills`, `/plugins`, `/config`, `/exit` and more). The earlier plan listed
`/mode`, `/status`, `/compact` and `/clear`; those do not exist as commands (the mode is a key, Shift+Tab, and
compaction is automatic).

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

The harness should collect enough information to debug agent behavior:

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
├── docs/
├── src/
│   ├── lib.rs
│   ├── main.rs, render.rs   # arguments and rendering only
│   ├── plugin_cli.rs, skill_cli.rs, marketplace.rs, plugins.rs   # plugins and skills: install, list, remove
│   ├── update.rs            # `forge update`
│   ├── agent/               # events, runtime, context, (compaction)
│   ├── providers/           # provider, fake, openai_compatible, openai_responses
│   ├── tools/               # one file per tool; registry, dispatcher, (output_shaper)
│   ├── security/            # permissions, paths, (sandbox)
│   ├── session/             # event log, store, state, name, control socket
│   └── tui/                 # the full-screen interface: chat, sessions, screens (/skills, /plugins, /config)
└── tests/
```

Names in parentheses do not exist yet. One package: a library and the `forge` binary. `npm/` and `scripts/` hold the install channels (`notes/distribution.md`).

---

## 22. Implementation checkpoints

### Checkpoint 1: cache-friendly read-only core

| Part | Status |
|---|---|
| Events, tool contract, registry, dispatcher, agent loop | built |
| Provider contract, fake provider, Meta adapter | built |
| Read-only permissions, secret-file refusal | built |
| JSONL store, session state | built |
| `read_file`, `list_directory`, CLI rendering | built |
| `find_files` | built |
| `grep` | built |
| Tool schemas sorted by name | built |
| `AGENTS.md` in the immutable prefix | built |

```bash
forge "inspect this repository and explain where authentication is implemented"
```

### Checkpoint 2: mutations, policy, output shaping

`edit_file`, `write_file`, `bash` (asks every time), `PLAN`/`WORK`/`AUTO`, approval flow, output shaping and artifacts, streaming.

```bash
forge "find the failing test, fix the problem, and run the relevant tests"
```

### Checkpoint 3: execution control

`todo_write`, late reminders, `load_skill`.

### Checkpoint 4: compaction and background sessions

Two-tier compaction, resume, `--detach`, `forge ps`, `forge attach`, `ratatui` view. (A PTY tool was built here and later removed; see `notes/pty-pane.md`.)

### Checkpoint 5: subagents and isolation

OS sandbox, after which `WORK` may run build and test commands unasked. A git worktree per parallel session (`.wt/<session-id>`). `subagent` for bounded jobs (explore, run tests, review) with restricted tools and a fresh context, returning only a summary.

Provider switching and persistent memory stay separate modules and block nothing above.

---

## 23. Initial technical decisions

| Decision | Choice | Reason |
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

These do not need to be answered before checkpoint 1, but should be tracked:

1. ~~Default provider and model?~~ Meta, `muse-ember-1.1`, the first model released as tested (docs/notes/releasing-models.md).
2. ~~SDK or raw HTTP?~~ Raw HTTP (`docs/notes/stack.md`).
3. What patch format should `edit_file` support first?
4. How should shell command classification work across Linux and macOS, and is Windows in scope?
5. What is the default tool-output truncation policy?
6. How should context compaction summarize old tool results?
7. Should Git checkpoints be automatic before a mutation run?
8. ~~When to sandbox?~~ Checkpoint 5; until then `WORK` asks about commands and `AUTO` judges them by their text (§10).
9. Do extensions run in-process or through a separate protocol?
10. Which public APIs should be considered stable for a future SDK?

---

## 25. Definition of success

The design is successful when the following workflow works reliably in a small repository:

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

Checkpoint 4: compaction, resume and background sessions.

