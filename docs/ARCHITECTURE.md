# forge-agent — Architecture v0.1

**Status:** Starting architecture  
**Renamed:** formerly "AIV Agent Harness" / `aiv-agent`. Package is now `forge-agent`, CLI binary `forge`. The sibling `.docx` export predates the rename and is no longer maintained.  
**Audience:** Engineering team  
**Primary implementation:** TypeScript + Node.js  
**Initial product:** CLI-based autonomous coding agent harness  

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

### Non-goals for v0.1

Do **not** block the first release on:

- multi-agent orchestration
- graphical UI
- polished full-screen TUI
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
| Event Bus | Stream runtime activity to consumers | Persistent business state |
| Config Loader | Merge defaults, user config, environment, project config | Runtime orchestration |

---

## 6. Agent runtime

### 6.1 Runtime contract

The runtime receives a user turn and owns the model/tool loop until one of the stopping conditions is reached.

Conceptual interface:

```ts
export interface AgentRuntime {
  run(input: AgentInput, session: AgentSession): AsyncIterable<AgentEvent>;
}
```

### 6.2 Core loop

```ts
while (!done) {
  const context = await contextBuilder.build(session);

  const response = await provider.generate({
    messages: context.messages,
    tools: toolRegistry.schemas(),
  });

  session.append(response.events);

  if (!response.toolCalls.length) {
    done = true;
    break;
  }

  for (const call of response.toolCalls) {
    const result = await toolDispatcher.execute(call, executionContext);
    session.append(result.event);
  }
}
```

The real implementation should also handle streaming, cancellation, retries, maximum turns, token limits, malformed tool calls, and provider errors.

### 6.3 Stopping conditions

The loop must stop when any of the following occurs:

- the model returns a final response with no tool calls
- the user cancels the run
- maximum agent turns are reached
- maximum tool calls are reached
- token/cost/runtime budget is reached
- an unrecoverable provider or harness error occurs
- policy explicitly blocks continuation

Never allow an accidental infinite tool loop.

---

## 7. Provider abstraction

The internal runtime should speak one normalized protocol.

```ts
export interface LLMProvider {
  id: string;

  generate(request: ModelRequest): Promise<ModelResponse>;

  stream?(request: ModelRequest): AsyncIterable<ModelStreamEvent>;

  capabilities(): ProviderCapabilities;
}
```

Suggested normalized capabilities:

```ts
interface ProviderCapabilities {
  toolCalling: boolean;
  streaming: boolean;
  reasoning: boolean;
  vision: boolean;
  maxContextTokens?: number;
}
```

Provider adapters are responsible for:

- authentication
- endpoint configuration
- message conversion
- tool schema conversion
- tool-call normalization
- streaming normalization
- usage/token extraction
- provider-specific errors

Initial adapters can be implemented in this order:

1. DeepSeek or OpenAI-compatible provider
2. OpenAI
3. Ollama / local OpenAI-compatible endpoint
4. Additional providers as needed

The agent runtime should not change when a new provider is added.

---

## 8. Tool system

### 8.1 Tool contract

```ts
export interface Tool<TArgs = unknown> {
  name: string;
  description: string;
  schema: JsonSchema;
  risk: ToolRisk;

  execute(args: TArgs, ctx: ToolContext): Promise<ToolResult>;
}
```

Recommended first tools:

- `read_file`
- `write_file`
- `edit_file`
- `list_directory`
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
Argument validation
   |
   v
Path / command normalization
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
Execute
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

### 8.3 Tool result format

Tool results should be structured even when the provider eventually receives text.

```ts
interface ToolResult {
  ok: boolean;
  output?: string;
  error?: string;
  metadata?: Record<string, unknown>;
}
```

Do not expose unlimited stdout or enormous files to the model. Add truncation and size limits early.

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

Recommended metadata:

```ts
interface Session {
  id: string;
  createdAt: string;
  updatedAt: string;
  cwd: string;
  provider: string;
  model: string;
  events: AgentEvent[];
}
```

Store sessions as JSONL initially. One event per line keeps append operations simple and makes debugging easy.

Example:

```json
{"type":"session.start","sessionId":"abc123","cwd":"/repo"}
{"type":"user.message","text":"fix the auth test"}
{"type":"assistant.text","text":"I will inspect the authentication code."}
{"type":"tool.call","id":"t1","tool":"grep","args":{"pattern":"authenticate"}}
{"type":"tool.result","id":"t1","ok":true,"output":"..."}
{"type":"assistant.final","text":"Fixed the timeout and tests pass."}
```

### Why events instead of only messages?

Events let us later implement:

- resume
- replay
- debugging
- analytics
- token/cost accounting
- context compaction
- branching
- alternate UIs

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

The agent runtime should emit semantic events rather than printing directly.

```ts
type AgentEvent =
  | { type: "run.start" }
  | { type: "assistant.delta"; text: string }
  | { type: "tool.start"; id: string; tool: string; args: unknown }
  | { type: "tool.output"; id: string; output: string }
  | { type: "tool.end"; id: string; ok: boolean }
  | { type: "approval.required"; request: ApprovalRequest }
  | { type: "usage"; inputTokens: number; outputTokens: number }
  | { type: "error"; message: string }
  | { type: "run.end" };
```

The CLI subscribes to these events and decides how they look on screen.

This is what later allows the same core runtime to power:

```text
CLI
TUI
VS Code extension
Web UI
RPC/headless server
Tests
```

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

A `--debug` mode can expose more diagnostics during development.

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

## 21. Recommended repository structure

```text
forge-agent/
├── AGENTS.md
├── ARCHITECTURE.md
├── README.md
├── package.json
├── tsconfig.json
│
├── src/
│   ├── agent/
│   │   ├── runtime.ts
│   │   ├── context-builder.ts
│   │   ├── events.ts
│   │   └── types.ts
│   │
│   ├── providers/
│   │   ├── provider.ts
│   │   ├── registry.ts
│   │   └── deepseek.ts
│   │
│   ├── tools/
│   │   ├── tool.ts
│   │   ├── registry.ts
│   │   ├── dispatcher.ts
│   │   ├── read-file.ts
│   │   ├── write-file.ts
│   │   ├── edit-file.ts
│   │   ├── grep.ts
│   │   ├── find-files.ts
│   │   └── bash.ts
│   │
│   ├── security/
│   │   ├── permissions.ts
│   │   ├── command-policy.ts
│   │   └── paths.ts
│   │
│   ├── session/
│   │   ├── session.ts
│   │   ├── jsonl-store.ts
│   │   └── compaction.ts
│   │
│   ├── config/
│   │   ├── config.ts
│   │   └── loader.ts
│   │
│   ├── cli/
│   │   ├── main.ts
│   │   ├── repl.ts
│   │   ├── renderer.ts
│   │   └── commands.ts
│   │
│   └── index.ts
│
└── tests/
    ├── agent/
    ├── tools/
    ├── security/
    └── fixtures/
```

This is a suggested starting layout, not a permanent API commitment.

---

## 22. First implementation slice

The first vertical slice should be intentionally narrow.

### Milestone A — read-only agent

Implement:

```text
CLI
Provider interface
one provider adapter
Agent loop
read_file
list_directory
grep
find_files
session events
```

Success condition:

```bash
forge "inspect this repository and explain where authentication is implemented"
```

### Milestone B — coding agent

Add:

```text
edit_file
write_file
bash
permission layer
approval flow
```

Success condition:

```bash
forge "find the failing test, fix the problem, and run the relevant tests"
```

### Milestone C — usable daily CLI

Add:

```text
streaming
resume
context compaction
AGENTS.md loading
model switching
better diffs
cancellation
usage reporting
```

Only after these milestones should the project invest heavily in a full-screen TUI, plugins/MCP, subagents, or advanced sandboxing.

---

## 23. Initial technical decisions

| Decision | v0.1 choice | Reason |
|---|---|---|
| Language | TypeScript | Fast iteration and strong ecosystem for CLI/provider integrations |
| Runtime | Node.js | Portable and simple development workflow |
| Session format | JSONL | Append-friendly, inspectable, easy to debug |
| UI | Standard CLI/REPL | Avoid TUI complexity before runtime is stable |
| Provider design | Adapter interface | Enables model/provider replacement |
| Tool validation | JSON Schema-compatible validation | Same schemas can be exposed to models |
| Editing | Dedicated edit/write tools | Safer and more observable than shell-only editing |
| Permissions | Central allow/ask/deny engine | Keeps security separate from prompting |
| Runtime output | Event stream | Decouples agent core from UI |

---

## 24. Open questions

These do not need to be answered before Milestone A, but should be tracked:

1. Which provider/model is the default for local development?
2. Do we use a provider SDK or raw HTTP adapters?
3. What patch format should `edit_file` support first?
4. How should shell command classification work across Windows/Linux/macOS?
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

Implement **Milestone A** before adding more architecture.

Recommended first files:

```text
src/agent/events.ts
src/agent/types.ts
src/providers/provider.ts
src/tools/tool.ts
src/tools/registry.ts
src/tools/read-file.ts
src/tools/list-directory.ts
src/agent/context-builder.ts
src/agent/runtime.ts
src/session/jsonl-store.ts
src/cli/main.ts
```

The first end-to-end target is:

```bash
forge "read package.json and explain what this project does"
```

Once that works through the complete CLI → runtime → provider → tool → session-event path, continue to Milestone B.
