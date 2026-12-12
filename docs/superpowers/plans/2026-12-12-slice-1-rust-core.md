# Slice 1: Rust core loop implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans. Execution is native (in session), one task per explained turn, per `CLAUDE.md`.

**Goal:** A Rust `forge` core whose agent loop runs end to end against a scripted provider, records a JSONL session, and is proven by deterministic tests.

**Architecture:** One Cargo package (library plus thin binary). The runtime emits events; the session store persists the durable ones; tools pass through prepare, permission, execute.

**Tech Stack:** Rust 1.100 (pinned via `mise.toml`), `tokio`, `tokio-util`, `serde`, `serde_json`, `schemars`, `clap`, `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-12-rust-migration-and-background-sessions-design.md`

## Global Constraints

- Agent loop, tool dispatch and permission engine are written by hand.
- Every naive choice gets a comment saying what production does instead.
- Limits: 30 turns, 100 tool calls, 20000 bytes of tool output.
- Wire names of events are unchanged from the TypeScript version.
- Run cargo as `mise exec -- cargo ...`.
- Verification for every task: `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`.
- No commits unless the owner asks. TypeScript files are deleted only in Task 6.

## Review Focus

- A log with a torn last line, reopened and appended to: the torn bytes are cut first, so the next event does not merge with them (Task 5).
- A second process opening a live session: it is refused (Task 5).
- A provider reply cut off by `max_tokens`: with no tool calls the run ends as `error`; with tool calls they are failed, not run (Task 4).
- `read_file` on a FIFO or device: an error result, never a hang (Task 2).
- A single line of many megabytes: memory stays bounded and output is truncated on a character boundary (Task 2).

---

### Task 1: Crate and events

**Files:** Create `Cargo.toml`, `src/lib.rs`, `src/main.rs`, `src/agent/mod.rs`, `src/agent/events.rs`, `tests/events.rs`. Modify `.gitignore` (add `target/`).

**Interfaces (produces):**
- `Event { seq: u64, ts: String, turn: u32, payload: EventPayload }`, payload flattened.
- `EventPayload`, serde tag `type`: `RunStart{input,cwd,provider,model}`, `RunEnd{reason}`, `UserMessage{text}`, `AssistantDelta{text}`, `AssistantMessage{text,is_final}` (wire `final`), `ToolCall{id,tool,args}`, `ToolOutput{id,chunk}`, `ToolResult{id,ok,output,error,duration_ms,truncated}`, `ApprovalRequired{id,tool,args,reason}`, `ApprovalDecision{id,decision,remembered}`, `Usage{input_tokens,output_tokens,cost_usd}`, `Error{message,category,recoverable}`.
- `StopReason`, `ErrorCategory` (snake_case), `ApprovalChoice{Allow,Deny}`.
- `EventPayload::is_durable(&self) -> bool`: exhaustive match, no wildcard arm.

- [x] Write tests: `streaming_deltas_are_not_persisted`, `messages_and_results_are_persisted`, `streamed_turn_collapses_to_durable_events` (`["run.start","assistant.message","run.end"]`), `wire_format_matches_the_typescript_log` (exact JSON with `final`, `durationMs`, `inputTokens`; absent options omitted), `unknown_event_type_is_rejected`.
- [x] `cargo test`: fails to compile (types missing).
- [x] Implement `events.rs`; `main.rs` parses an optional prompt with `clap`, then exits 2 saying no provider adapter exists yet.
- [x] Verification commands pass; `cargo run -- hello` exits 2 with that message.

### Task 2: Tool contract, paths, `read_file`

**Files:** Create `src/tools/{mod,tool,registry,read_file}.rs`, `src/security/{mod,paths}.rs`, `tests/{tools,paths,read_file}.rs`.

**Interfaces (produces):**
- `ToolRisk{ReadOnly,WorkspaceWrite,ExternalEffect,Destructive}`
- `ToolOutcome{ok,output,error,metadata}` with `ToolOutcome::success(String)`, `::fail(String)`
- `ToolContext{cwd,workspace_root: PathBuf, cancel: CancellationToken, max_output_bytes: usize}`
- `trait Tool: Send+Sync { name, description, risk, parameters() -> Value, prepare(self: Arc<Self>, Value) -> Result<Box<dyn Invocation>, String> }`
- `trait Invocation: Send { fn execute(self: Box<Self>, ctx: ToolContext) -> BoxFuture<'static, ToolOutcome> }`
- `trait TypedTool` with `type Args: DeserializeOwned + JsonSchema`, blanket-implemented into `Tool`
- `ToolRegistry::{register(Arc<dyn Tool>) -> Result<(), String>, get, names, schemas}`; `ToolSchema{name,description,parameters}`
- `truncate(&str, max_bytes) -> (String, bool)`
- `resolve_in_workspace(input: &str, root: &Path) -> Result<Resolved{absolute,relative}, String>`

- [x] Port every case in `tests/tools/*.test.ts` and `tests/security/paths.test.ts`, keeping names and messages. `ToolOutput` streaming is deferred to the `bash` task.
- [x] Add: `rejects_dangling_symlink_pointing_outside`, `rejects_symlink_loop`, `limit_above_5000_is_rejected`, `offset_zero_is_rejected`, `invalid_utf8_is_replaced_not_fatal`, `fifo_is_refused_without_blocking`, `huge_single_line_is_truncated_on_a_char_boundary`.
- [x] Tests fail, then implement. Path resolution: normalise `..` lexically, then walk components with `symlink_metadata`/`read_link` (at most 40 hops), and check containment on the result. `read_file` checks file type before opening and reads in chunks.
- [x] Verification commands pass.

### Task 3: Provider contract and fake

**Files:** Create `src/providers/{mod,provider,fake}.rs`, `tests/fake_provider.rs`.

**Interfaces (produces):**
- `ModelMessage{System,User,Assistant{content,tool_calls},Tool{tool_call_id,content,ok}}`
- `ModelToolCall{id,name,args: Value}`, `ModelRequest{messages,tools,model,max_tokens}`
- `ModelResponse{text,tool_calls,stop_reason: ModelStopReason,usage}`
- `trait LlmProvider: Send+Sync { id, capabilities, generate(ModelRequest, CancellationToken) -> BoxFuture<Result<ModelResponse, ProviderError>> }`
- `ProviderError{Auth,Transient,Cancelled,Other}`
- `FakeProvider::new(Vec<FakeTurn>)`, `requests()`, `remaining()`; helpers `says`, `calls_tool`, `calls_tools`

- [x] Port `tests/providers/fake.test.ts`; an exhausted script returns an error containing `script exhausted`.
- [x] Tests fail, then implement. Verification commands pass.

### Task 4: Permissions, dispatcher, loop

**Files:** Create `src/security/permissions.rs`, `src/tools/dispatcher.rs`, `src/agent/{runtime,context}.rs`, `tests/agent_loop.rs`.

**Interfaces (produces):**
- `decide(ToolRisk) -> PermissionDecision{Allow,Ask{reason},Deny{reason}}`: `ReadOnly` allows, everything else denies in slice 1.
- `build_messages(&[Event]) -> Vec<ModelMessage>`: groups tool calls with assistant text by `turn`.
- `trait EventLog { fn append(&mut self, turn, EventPayload) -> Result<Event, SessionError>; fn events(&self) -> &[Event]; }` with `MemoryLog`
- `Runtime::run(&self, input, log: &mut impl EventLog, render: mpsc::Sender<Event>, cancel) -> Result<StopReason, SessionError>`

- [x] Tests assert exact event type order for: `normal_run`, `unknown_tool`, `invalid_arguments`, `denied_tool`, `max_turns`, `max_tool_calls`, `provider_error`, `max_tokens_reply_is_an_error`, `cancel_mid_batch_still_answers_every_call`, `duplicate_call_ids_each_get_a_result`, `hung_renderer_does_not_block_cancellation`.
- [x] Tests fail, then implement. Order per call: record `tool.call`, lookup, prepare, decide, execute, truncate, record `tool.result`. Renderer send waits when the channel is full (the spec forbids losing durable events), and cancellation ends the wait.
- [x] Verification commands pass.

### Task 5: Session store and state

**Files:** Create `src/session/{mod,store,state}.rs`, `tests/session.rs`.

**Interfaces:**
- Consumes `EventLog`.
- Produces `JsonlSession::{create(dir,id), open(dir,id)}` (implements `EventLog`, holds `std::fs::File::try_lock`), `read_events(path)`, `SessionState{Running,WaitingApproval,Completed,Cancelled,Failed,Interrupted}`, `session_state(dir,id)`.

- [x] Tests: `round_trips_durable_events`, `deltas_are_not_written`, `seq_continues_after_reopen`, `torn_tail_is_cut_before_appending`, `bad_middle_line_is_an_error`, `second_writer_is_refused`, one test per state, `session_id_with_path_separator_is_rejected`, `loop_log_reads_back_equal`.
- [x] Tests fail, then implement. Verification commands pass.

### Task 6: Retire TypeScript and update docs

**Files:** Delete `src/**/*.ts`, `tests/**/*.ts`, `package.json`, `pnpm-lock.yaml`, `tsconfig.json`, `node_modules/`. Rewrite `docs/ARCHITECTURE.md`, `docs/notes/stack.md`; update `AGENTS.md`, `CLAUDE.md`, `docs/notes/roadmap.md`, `.gitignore`; add `README.md`.

- [x] Before deleting, check each TypeScript test name has a Rust counterpart or a stated reason.
- [x] `rg -i 'typescript|node|pnpm|zod|docx' -g '!docs/notes/source-video.md' -g '!docs/superpowers/**'` shows only deliberate history notes.
- [x] Verification commands pass.
