# AGENTS.md — forge-agent

Project instructions for any AI agent working in this repository.

> **This file is also a test fixture.** `docs/ARCHITECTURE.md` §14 specifies that the harness we are building discovers and loads `<repo>/AGENTS.md` as project instructions. Once checkpoint 1 is complete, forge-agent will read *this file*. Keep it well-formed — it is both documentation and the first real input to our own context builder.

---

## 1. What this project is

**forge-agent is an educational reimplementation of a production coding-agent harness.**

The deliverable is *understanding how production agents actually work* — the loop, the tool layer, the permission boundary, the session model, the context budget. Working code is how we prove the understanding is real, not the point in itself.

We are **not** inventing a new agent architecture. We are studying open-source agent harnesses, research papers, and vendor docs, then rebuilding those ideas from scratch in Rust so the mechanics stop being magic. Novel ideas are welcome *later*, once we can explain why the existing designs are the way they are. Replicate first, innovate second.

Concretely: if a design decision in this repo cannot be traced to (a) `docs/ARCHITECTURE.md`, (b) how a real system solves it, or (c) an explicit "we're deliberately doing the naive version first" note — it needs justification.

### Non-goals

- Shipping a competitive product
- Novelty for its own sake
- Feature breadth (see the milestones — depth first, always)
- Any of the v0.2 non-goals in `docs/ARCHITECTURE.md` §2

---

## 2. Ground rules

1. **`docs/ARCHITECTURE.md` is the spec.** Read it before writing code. Don't invent an alternative architecture. If it's ambiguous, §24 lists the known open questions — answer them explicitly rather than silently picking.
2. **Follow the milestone order** (§22). No jumping ahead to streaming, TUI, MCP, or sandboxing before the core loop is boring and reliable.
3. **Small, complete slices.** One component, understood end to end, beats four half-built ones. A slice isn't done until it runs and its events show up in the session log.
4. **Name the source.** When implementing something, say which real system it's modeled on and where it differs. "Standard practice" without a name is not a citation.
5. **Mark the simplifications.** When we do the naive version — and we will, often — leave a comment saying what production does instead and why we deferred it. These comments are the syllabus for later milestones.
6. **Prefer boring, inspectable choices.** JSONL over a database. Plain functions over frameworks. If you can't read it in a terminal, it's harder to learn from.

---

## 3. Naming

Project and package: **`forge-agent`**. CLI binary: **`forge`**. User config `~/.forge-agent/config.json`, project config `.forge-agent/config.json`.

`docs/ARCHITECTURE.md` is the single authoritative spec.

---

## 4. Architecture

Full spec: `docs/ARCHITECTURE.md`. Not duplicated here. The load-bearing summary:

The system is one loop — **build context → call model → execute approved tools → append results → repeat** (§6.2). Four boundaries keep it clean, and breaking any of them is the main review concern:

1. **The CLI is not the agent** (§15, §16). The runtime emits semantic `AgentEvent`s; the CLI only renders them. No provider calls or tool logic in command handlers.
2. **The runtime is provider-agnostic** (§7). Provider-specific code lives only in adapters. Adding a provider must not touch the runtime.
3. **The model never executes anything directly** (§8.2, §11). Registry lookup → validation → permission decision → execute → truncate → record. Permissions are enforced in code; a system prompt is not a security boundary.
4. **Sessions are events, not messages** (§12). JSONL, one event per line. This is what makes resume, replay, compaction, and cost accounting possible later.

---

## 5. Study corpus

Before building a component, look at how **at least two** real systems solve it. Write up what you find in `docs/notes/<topic>.md` — comparison first, then what we're picking and why.

**Coding-agent CLIs** — closest to what we're building; steal loop design, permission UX, session handling.
- **`pi`** — reportedly the whole terminal agent in under ~2,000 lines of readable TypeScript (the parts read so far are larger than that suggests), and the one open-source agent readable in a single pass. If that holds, it is the highest-value read in this corpus: small enough to hold entirely in your head. *Unverified — confirm early.* Note it ships without sub-agent orchestration yet benchmarks comparably to harnesses that have it.
- Gemini CLI (open source, TypeScript)
- OpenAI Codex CLI (open source, Rust: the closest to our stack; note its TS to Rust rewrite and *why*)
- opencode / Crush and similar open harnesses
- Claude Code — closed source, but its docs and observable behavior are a strong reference for permission modes, hooks, and session/compaction UX

**Benchmarks + autonomous SWE agents** — how agent capability gets measured, and agent-computer interface design.
- **Terminal-Bench** — the benchmark that matches what we are: a terminal agent. Our eventual scoring target (see `docs/notes/roadmap.md` §1).
- SWE-agent — the ACI thesis: *the interface you give the model matters as much as the model*. Directly relevant to our tool schema design.
- OpenHands (ex-OpenDevin) — sandboxing, runtime isolation, event stream architecture
- The SWE-bench harness itself — task formulation and eval mechanics

**Papers + protocol specs** — the theory under the engineering.
- ReAct (Yao et al., 2022) — interleaved reasoning + acting; the ancestor of our loop
- Reflexion — self-correction from execution feedback; why failed tool output goes back to the model
- Toolformer — how models learn to call tools at all
- SWE-bench (Jimenez et al., 2023) — task formulation and evaluation
- Anthropic, *Building Effective Agents* — loop vs. workflow, when an agent is the wrong answer
- Manus, on context engineering — compaction and summarization at long horizons
- Temporal's durable-execution model — the vocabulary for crash-resumable long-running work
- MCP specification — tool/resource protocol design
- Provider tool-calling docs (Anthropic, OpenAI) — the wire formats our adapters normalize

**Deliberately deferred:** Aider (repo-map, diff formats, git checkpointing) and Cline/Continue (approval UX, MCP in practice). Pull these in when checkpoint 2's `edit_file` gets hard — Aider's diff-format work is the best public reference for that specific problem.

---

## 6. Milestones

Five checkpoints, defined in `docs/ARCHITECTURE.md` §22 and not repeated here: **1** read-only core, **2** mutations and permissions, **3** execution control, **4** compaction and background sessions, **5** subagents and isolation.

**Beyond those:** `docs/notes/roadmap.md`: benchmark harness, crash durability, observability, model router. Backlog only.

Current status: **checkpoint 4 complete, with the `ratatui` view started**: bare `forge` (or `forge tui`) opens the full-screen interface: a chat that starts tasks, a watch pane that answers approvals, denies with a reason, cancels, scrolls and steers a running session, a sub-agents screen, `/sessions` (sessions have an id and a name, and can be renamed), `/skills`, `/plugins`, `/config` and `/connect`. Every CLI command, slash command and key is in `docs/COMMANDS.md`. Install channels (curl, PowerShell, npm, bun, Homebrew, Scoop, winget, AUR, Nix) are in `docs/notes/distribution.md`; most are files the release attaches, not yet published. `forge --plain` keeps the old line chat. To resume on another machine, read `HANDOFF.md` (a dated snapshot). Built: two-tier compaction, resume, `--detach`, `forge ps`, `forge attach`, `forge cancel`, `forge rename`, plugins and skills (`forge plugin`, `forge skill`). Next is checkpoint 5.

---

## 7. Repository conventions

```
docs/ARCHITECTURE.md     # the v0.2 spec, authoritative
docs/notes/              # study notes: how real systems solve X, what we picked
docs/notes/stack.md      # tooling decisions + rejected alternatives
docs/notes/roadmap.md    # post-v0.2 backlog
docs/superpowers/        # designs and implementation plans
src/                     # layout in ARCHITECTURE.md §21
tests/
```

**Commands** (Rust is pinned by `mise.toml`; prefix with `mise exec --` if `cargo` is not on `PATH`):

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo run -- "a prompt"
```

**Testing** (§20): the valuable tests are not UI tests. Drive the loop with a **fake provider** returning predetermined tool calls, then assert event order and resulting file state — deterministic, no model spend. Unit-test the safety-carrying boundaries: path restrictions, permission decisions, schema validation, provider normalization, config precedence, session serialization.

**Config precedence** (§17), lowest to highest: defaults < user config < project config < env vars < CLI flags. API keys come from the environment, never from committed config.
