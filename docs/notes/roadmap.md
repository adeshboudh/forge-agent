# Post-v0.2 Roadmap

**Status:** backlog, not spec. `docs/ARCHITECTURE.md` defines v0.2 and stays authoritative. Nothing here starts before checkpoint 1 ships.

**Source:** ["How I Interview AI Engineers (And the Projects That'd Impress Me)"](https://www.youtube.com/watch?v=XRQ6YTdU0fU) — Harkirat, ~July 2026. Structured summary at [`source-video.md`](./source-video.md). The video frames five interview questions asked of candidates at a coding-agent company, plus seven projects worth building.

---

## The thesis

forge-agent is that video's **project #1** — a terminal agent. His claim about it:

> "building one is easy... Making sure your terminal agent is performing at par with claude code using the same model is the harder bit. So what I'd really urge you to do... is not just build this because that's the easy part — actually benchmark it against other agents and see if it's performing better or worse."

He estimates a readable terminal agent at under 2,000 lines (citing `pi`). `docs/ARCHITECTURE.md` describes approximately that.

**So the v0.2 spec gets us to the easy part.** That is fine and correct — you cannot measure an agent you have not built. But it means the spec is not the finish line, and everything on this list is downstream of checkpoint 1.

The one rule: **ship a working agent before building anything here.** An eval harness with no agent to evaluate impresses nobody, and every item below is more interesting than checkpoint 1 — which is exactly the trap.

---

## Ranked extensions

### 1. Benchmark harness (Terminal-Bench)

*Interview question: "How do you evaluate your agents?"*

The differentiator. Without it, every claim about forge-agent is subjective — "feels better" instead of "42% → 61%."

Target **Terminal-Bench** specifically, not SWE-bench: we are a terminal agent, and that is the matching benchmark. SWE-bench and its paper remain worth reading for task formulation and harness design.

- Run the same model through forge-agent and through a reference harness. The delta is *our harness quality*, isolated from model quality — the only honest way to know if our design choices are any good.
- Expect to score badly at first. That is the point; the gap is the curriculum.
- He notes `pi` lacks sub-agent orchestration yet scores comparably to harnesses that have it — a useful warning that feature count is not the lever.
- Secondary payoff: because we are provider-agnostic (§7), the same suite runs across DeepSeek / GPT / local Ollama for free. That comparison table is a real artifact almost no side project has.

**Touches:** §20 (testing — currently only harness correctness, nothing on agent quality). **Prereq:** checkpoint 1.

**Warning on cost:** he describes a 3-hour session that failed to even get eval tests running locally for one real repo. Budget accordingly. Start with a handful of tasks against a fixture repo we control, not a public benchmark.

---

### 2. Durability — resume from crash

*Interview question: "What happens if the server running your agent crashes?"*

Coding agents run 30 minutes to 2 hours. Long-running tasks are unusual in normal full-stack work, so this is where the interview separates people.

Our spec already has resume (§12, checkpoint 4) but frames it as a **UX convenience** — `forge --resume <session-id>` after the user quits. Durability is a different pressure: kill the process mid-tool-call, restart, continue from the last checkpoint without redoing work or corrupting state.

**The good news:** our event-sourced JSONL (§12) is already the right substrate. Every event appended to disk means the message history survives the process. We chose this correctly but never articulated *why* — the spec justifies events with "resume, replay, debugging, compaction, branching" and never mentions crash recovery.

- Reframe §12 to say durability explicitly.
- Test it properly: `SIGKILL` mid-run, restart, assert the run completes correctly.
- Study **Temporal**'s durable-execution model for the concept vocabulary. He flags mentioning Temporal as a positive interview signal.

**Touches:** §12, §18, checkpoint 4. **Prereq:** checkpoint 1.

---

### 3. Context compaction

*Interview question: "How do you do context management?"*

Ranked #3 of 5 in his list — higher than initially assumed here. Short conversations work fine on any decent model; it is exactly the long, gnarly tasks (the ones worth building an agent for) where context becomes the binding constraint.

Concerns: context rot, summarization vs. compaction, cost growth, what to evict and when. He notes that even with a 1M-token window, the question is what you do at 700–800k.

Reference: the Manus writeup on context engineering, plus published Claude Code compaction behavior.

**Touches:** §13 (context builder), checkpoint 4. **Prereq:** checkpoint 1 + something long enough to overflow.

---

### 4. Observability and reasoning traces

*Interview question: "What metrics do you observe as your application grows?"*

Traditional APM (Datadog, Prometheus, Grafana) does not answer agent questions: where did it fail, why did it fail, where did the tokens go, was the user satisfied with the output.

Our §19 lists the right raw fields — session id, turn, tool duration, token usage, permission decisions. Promote from log lines to a real capability:

- Per-run cost accounting, and budget caps that actually halt the loop (§6.3 already lists budget as a stopping condition — implement it)
- A replay view over the session JSONL: watch a run back, see where it went wrong
- Failure taxonomy: once eval + traces exist, categorize *how* runs fail — wrong file, malformed edit, gave up early, tool loop, context overflow. Nearly free once 1 and 4 exist, and the most senior-sounding artifact on this list.

**Touches:** §19, §12. **Prereq:** items 1 and 2.

---

### 5. Model router

*From his project #6. Speculative and unsolved — which is why it is interesting.*

Not OpenRouter-style fan-out. A router that inspects an incoming request and decides *which model it deserves* based on task complexity and remaining budget — cheap model for a rename, expensive model for a gnarly refactor.

Motivation is real: companies handing engineers unlimited agent credits are watching costs explode. Whoever solves this saves a lot of money.

Our provider abstraction (§7) makes this a natural extension that most projects cannot do cheaply — we already normalize across providers, so routing between them is a layer, not a rewrite.

**Touches:** §7, §17. **Prereq:** items 1 (you cannot tune a router without a way to measure it) and 4.

---

### 6. Software factory (an outer layer, not a deeper spawn tree)

*From a design discussion on 2026-12-19, not from the video. A sketch to think against, not a decision.*

The picture: forge running 24/7 as several role agents (a project manager, developers, a reviewer) that pick tickets from
GitHub or GitLab, split the work and hand it on. The tempting build is sub-agents that spawn sub-agents. The decision
is **not** to do that: spawning stays one level deep, and the manager re-divides a failed task itself (at most twice).
The reasons: each layer adds a loop, a brief that can be wrong and a
summary of any failure, and a blocked parent cannot be told anything.

What a factory needs is a different layer, which the `software-factory` skill in Matt Pocock's collection describes
(it is under `in-progress/`, so one design and not a standard; read at `6634aff`):

- **A run is one agent doing one task for one trigger**, on a disposable runner, treated as a black box. It never waits
  for a human; it ends, and a human's later change to the ticket starts a new run.
- **The tickets and the git host are the shared memory and the message bus.** Roles talk by issue comments, labels, PRs
  and reviews. The project-manager role does not spawn children: it files sub-tickets, and each one triggers a
  developer run. The tree exists, but as data that survives a crash and that a human can read and edit.
- **Brakes before accelerators:** automated checks, a separate review run, human review, a loop capped at a few tries,
  and one automated trigger added at a time.

How forge works at that level (what is there, what is not):

| Piece | State |
|---|---|
| A role | There already: a profile in `agents/*.md` (name, instructions, tools). A role is a profile plus a trigger. |
| A run's record | There already: a session, a JSONL event log. A ticket would carry the session id. |
| Resume | There already: a run for a ticket that was started before continues from its log. |
| Trigger and orchestrator | Missing: a process that watches the tracker and starts runs, and records what is queued, running, done. |
| Tracker adapter | Missing: read tickets and comments, file sub-tickets, comment, label. Probably the `gh` CLI first. |
| A headless run | Partly: `forge` has a worker mode, but approvals go to a TUI. A factory run sends them to a ticket comment. |
| Runner isolation | Missing: a git worktree per run, so two runs never share a working tree. |
| What stops two runs doing one job | Missing: a claim on the ticket (a label or assignee set before the run starts). |

The one thing to do now for this: the approval route being built for workers (worker, then manager, then the person)
should be an interface with several sinks (the manager's loop, the TUI, a ticket comment), so the factory adds a
sink instead of rewriting it.

**Touches:** §12 (sessions), §11 (approvals). **Prereq:** items 1 and 2, and a manager that decomposes well enough to
pass a real benchmark on its own; the factory multiplies whatever quality one run has.

---

## Already decided correctly

Worth stating out loud, because these are answers we happen to already have:

- **Event stream over CLI-scraping.** He contrasts Superset (spawns `claude`/`codex`/`devin` CLIs in terminal tabs, then reads their terminal output) against T3 Code (hooks the underlying agent and renders its own UI from the agent↔LLM message stream), and judges the T3 architecture better. Our §15/§16 boundary — runtime emits semantic events, UI renders them — is that architecture. A future GUI, web UI, or RPC server consumes our event stream rather than scraping our own terminal output.
- **Event-sourced sessions.** See item 2.

---

## Out of scope

Different projects, not extensions of this one:

- **Hosted sandbox infrastructure.** His interview question #1 — 100 concurrent users means 100 sandboxes, spin up/down, Firecracker/E2B microVMs — is the crux for a **hosted multi-tenant** system like Devin. forge-agent is a local CLI; the isolation boundary is the user's own machine. This is where our project ends and a different one begins, not a gap in ours. (Spec §2 already lists OS-level sandboxing as a non-goal; §24 Q8 tracks when to revisit.)
- **Slack + AI** (Buzz, PromptQL) — agents as workspace members
- **Personal agents** (Hermes, Cloudbot) — memory plus WhatsApp/Telegram/Slack integrations
- **Generative UI** learning tools
- **Multi-harness orchestrators** (Superset, T3 Code) — these consume coding agents; we are building the thing they consume. Relevant as architecture reading, not as scope.
