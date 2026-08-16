# AGENTS.md — forge-agent

Project instructions for any AI agent working in this repository.

> **This file is also a test fixture.** `docs/ARCHITECTURE.md` §14 specifies that the harness we are building discovers and loads `<repo>/AGENTS.md` as project instructions. Once Milestone C lands, forge-agent will read *this file*. Keep it well-formed — it is both documentation and the first real input to our own context builder.

---

## 1. What this project is

**forge-agent is an educational reimplementation of a production coding-agent harness.**

The deliverable is *understanding how production agents actually work* — the loop, the tool layer, the permission boundary, the session model, the context budget. Working code is how we prove the understanding is real, not the point in itself.

We are **not** inventing a new agent architecture. We are studying open-source agent harnesses, research papers, and vendor docs, then rebuilding those ideas from scratch in TypeScript so the mechanics stop being magic. Novel ideas are welcome *later*, once we can explain why the existing designs are the way they are. Replicate first, innovate second.

Concretely: if a design decision in this repo cannot be traced to (a) `docs/ARCHITECTURE.md`, (b) how a real system solves it, or (c) an explicit "we're deliberately doing the naive version first" note — it needs justification.

### Non-goals

- Shipping a competitive product
- Novelty for its own sake
- Feature breadth (see the milestones — depth first, always)
- Any of the v0.1 non-goals in `docs/ARCHITECTURE.md` §2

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

`docs/ARCHITECTURE.md` has been updated to match, and is the single authoritative spec. The only surviving `aiv-agent` mention is the rename note in its header, which is deliberate.

A `.docx` export of the same document was removed in commit `bd49496` — verified to contain no unique content — and is recoverable from `0839044` if ever needed.

---

## 4. Architecture

Full spec: `docs/ARCHITECTURE.md`. Not duplicated here. The load-bearing summary:

The system is one loop — **build context → call model → execute approved tools → append results → repeat** (§6.2). Four boundaries keep it clean, and breaking any of them is the main review concern:

1. **The CLI is not the agent** (§15, §16). The runtime emits semantic `AgentEvent`s; the CLI only renders them. No provider calls or tool logic in command handlers.
2. **The runtime is provider-agnostic** (§7). Provider-specific code lives only in adapters. Adding a provider must not touch the runtime.
3. **The model never executes anything directly** (§8.2, §11). Registry lookup → validation → normalization → permission decision → execute → truncate → record. Permissions are enforced in code; a system prompt is not a security boundary.
4. **Sessions are events, not messages** (§12). JSONL, one event per line. This is what makes resume, replay, compaction, and cost accounting possible later.

---

## 5. Study corpus

Before building a component, look at how **at least two** real systems solve it. Write up what you find in `docs/notes/<topic>.md` — comparison first, then what we're picking and why.

**Coding-agent CLIs** — closest to what we're building; steal loop design, permission UX, session handling.
- **`pi`** — reportedly the whole terminal agent in under ~2,000 lines of readable TypeScript, and the one open-source agent readable in a single pass. If that holds, it is the highest-value read in this corpus: same stack, small enough to hold entirely in your head. *Unverified — confirm early.* Note it ships without sub-agent orchestration yet benchmarks comparably to harnesses that have it.
- Gemini CLI (open source, TypeScript + Node — same stack as us)
- OpenAI Codex CLI (open source; note the TS → Rust rewrite and *why*)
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

**Deliberately deferred:** Aider (repo-map, diff formats, git checkpointing) and Cline/Continue (approval UX, MCP in practice). Pull these in when Milestone B's `edit_file` gets hard — Aider's diff-format work is the best public reference for that specific problem.

---

## 6. Milestones

Per `docs/ARCHITECTURE.md` §22. Each milestone has a success command that must actually run.

- **A — read-only agent.** CLI, provider interface + one adapter, agent loop, `read_file` / `list_directory` / `grep` / `find_files`, session events.
  → `forge "read package.json and explain what this project does"`
- **B — coding agent.** `edit_file`, `write_file`, `bash`, permission layer, approval flow.
  → `forge "find the failing test, fix the problem, and run the relevant tests"`
- **C — usable daily CLI.** Streaming, resume, compaction, `AGENTS.md` loading, model switching, diffs, cancellation, usage reporting.

**After C:** `docs/notes/roadmap.md` — benchmark harness, crash durability, compaction, observability, model router. Backlog only. Nothing there starts before A ships; every item on it is more interesting than Milestone A, which is precisely the trap.

Current status: **pre-Milestone A.** Git initialized (branch `master`), docs and agent instructions in place. No source tree, no `package.json`, no test runner yet — the first scaffold is Milestone A.

---

## 7. Repository conventions

```
docs/ARCHITECTURE.md   # the v0.1 spec — authoritative
docs/notes/            # study notes: how real systems solve X, what we picked
docs/notes/stack.md        # tooling decisions + rejected alternatives
docs/notes/roadmap.md      # post-v0.1 backlog (deliberately outside the spec)
docs/notes/source-video.md # source material the roadmap derives from
src/                   # target layout in ARCHITECTURE.md §21
tests/
```

**Commands:** none exist yet — nothing is scaffolded. Stack is TypeScript on **Node 24** with **pnpm**; full reasoning and rejected alternatives in `docs/notes/stack.md`. Node 24 strips types natively, so there is no build step: `.ts` files run directly and `tsc --noEmit` is a separate check. Verify against the real `package.json` once it exists rather than assuming.

**Testing** (§20): the valuable tests are not UI tests. Drive the loop with a **fake provider** returning predetermined tool calls, then assert event order and resulting file state — deterministic, no model spend. Unit-test the safety-carrying boundaries: path restrictions, permission decisions, schema validation, provider normalization, config precedence, session serialization.

**Config precedence** (§17), lowest to highest: defaults < user config < project config < env vars < CLI flags. API keys come from the environment, never from committed config.
