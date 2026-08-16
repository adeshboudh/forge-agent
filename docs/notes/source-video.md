# Source: "How I Interview AI Engineers (And the Projects That'd Impress Me)"

Harkirat, ~July 2026 — [video](https://www.youtube.com/watch?v=XRQ6YTdU0fU)

Structured summary of the video that motivated `docs/notes/roadmap.md`. The framing: interviewing a candidate for a coding-agent company that recently raised $15M, plus projects worth building to break into applied AI.

The raw auto-transcript was committed to git history (`transcript.md`) and then removed — it was unpunctuated speech-to-text with heavy garbling. Names below are corrected: "Sweet Bench" → SWE-bench, "E files"/"evalues" → evals, "Manis" → Manus, "Devon" → Devin, "Lord Code"/"quot agent" → Claude Code. Where a term stayed genuinely ambiguous it is marked *(unclear)*.

---

## The five interview questions

Framed around building a Devin-like product: user points the agent at a GitHub issue, watches a live timeline of the agent starting a terminal, reading/editing files, running builds, committing.

**1. What services do you need? What does the architecture look like?**
Deliberately the easy opener. Front end and back end are conventional. The LLM calls ride on a provider, so that scaling is someone else's problem. The one genuinely hard part is **sandboxes**: 100 concurrent users means ~100 live sandboxes where agents run and commits originate. How do you spin them up and tear them down? *"That's the only infra heavy challenge over here."* The question is really testing whether the candidate identifies sandboxing as the crux at all.

**2. What happens if the server running your agent crashes?**
His most interesting question. Long-running tasks are rare in normal full-stack work, but coding agents run 30 minutes to 2 hours. You need **durability across sessions** — resume from a checkpoint when infrastructure dies. The leverage: agent↔LLM interaction is a long back-and-forth, so if you have persisted the message history, any other part of your infrastructure can pick the conversation back up. He flags mentioning **Temporal** and its durability model as a positive signal.

**3. How do you do context management?**
Short conversations work fine on any decent model. Long ones — big features, gnarly issues — are where it breaks. Compaction and summarization are the standard techniques. Concerns: context rot, cost. Even with a 1M-token window, the question is what happens at 700–800k. Reference: the Manus writeup on context engineering, and what Claude Code does.

**4. How do you evaluate your agents?**
*"This is probably something you've never thought of in a side project."* The core demand is **objective, not subjective** measurement: before shipping a new agent version or swapping models, how do you know output actually improved? SWE-bench and newer benchmarks give a deterministic read on whether a model *or a model harness* is improving. His prediction: eventually every company writes its own evals on its own data. Called *"a very niche skill right now"* that becomes widespread.

**5. What metrics do you observe as your application grows?**
Pre-AI observability (New Relic, Datadog, Prometheus, Grafana) doesn't answer agent questions. What you need instead: is the agent failing, and where; what went wrong; are users happy with the output; the actual reasoning traces behind a given output. Also operational failover — if an infra provider is down or GPUs are unavailable, auto-switch. Notes Neatlogs as an agent/LLM observability vendor, with Datadog moving into the space.

---

## The seven projects

**1. Terminal agent** — *this is forge-agent.*
Building one is easy: he cites `pi` as under ~2,000 lines of readable TypeScript. The hard part is making it perform *at par with Claude Code on the same model*.

> "So what I'd really urge you to do... is not just build this because that's the easy part — actually benchmark it against other agents and see if it's performing better or worse, and if it is performing worse, which it probably will, what techniques can you use to rank up over there."

Notes that `pi` ships **without** sub-agent orchestration — which Claude Code and Codex both have — yet performs comparably on Terminal-Bench. Useful evidence that feature count is not the lever.

**2. Personal agents (Hermes, Cloudbot)**
Heavy on memory plus integrations to WhatsApp/Telegram/Slack. More full-stack challenge than agent challenge: wire up services, let the agent make autonomous decisions over time. Most are open source.

**3. Slack + AI (Buzz, PromptQL)**
Buzz is from Block (Jack Dorsey), open source, written in Rust — he suggests it as approachable Rust for anyone wanting to contribute. The idea: an AI-native workspace where agents are *members* you can tag, not tools you invoke. A front-end expert agent, an essay-writing agent, etc. More fluid than orchestrating agents through a terminal. Speculative, but potentially big.

**4. Multi-harness orchestrators (Superset, T3 Code)**
Desktop/mobile apps for spawning coding agents — assign issue 1 to Claude Code, issue 2 to Codex, issue 3 to Devin, from one UI. **The architectural contrast is the valuable part:**
- *Superset* spawns the actual vendor CLIs in terminal tabs and surfaces their terminal output. Mostly a full-stack problem, *"not really an agents or an AI challenge at all."*
- *T3 Code* starts the underlying agent and hooks into it, rendering its own UI from the agent↔LLM message stream. Teaches you what messages a coding agent actually emits.

He judges the T3 Code architecture better and says a follow-up video builds one. Both open source.

**5. Generative UI learning tool**
Generates a personalized course — slides, structure, a tutor agent to talk to. He's skeptical of the product (tried it, bounced off, wants human accountability) but likes the technique: users generating their own UI instead of consuming static content.

**6. Model router**
Not OpenRouter-style fan-out — a router smart enough to decide *which model a request deserves* based on task complexity and the user's remaining credits, and to block off-policy personal use. Motivation: companies handing engineers unlimited agent credits are watching costs explode (cites Uber dialing back AI usage). Explicitly unsolved: *"whoever does solve this is going to save companies a lot of money and make a lot of money in the process."*

**7. Benchmarking a specific codebase**
Write evals for a real open-source repo. His warning is the useful part: a planned 2-hour cohort session on building evals for dub.sh ran 3 hours and *"we were barely able to even start the tests locally."* Setting up the codebase alone was the obstacle; writing a thousand representative evals is a different order of work. His broader prediction — engineers will increasingly write evals and RL environments rather than fixing issues directly, because the evals train models that fix issues better than humans do.

---

## Adjacent class topics

Five topics from the referenced cohort, useful as a map of the field:

- **Memory** — how an agent remembers you, its past actions, and learns from them
- **Firecracker** — the microVM tech behind AWS Lambda and E2B; building sandbox clusters from scratch
- **Context engineering** — context rot, compaction, cost control at long horizons
- **Evals and RL environments** — building SWE-bench-like harnesses; what data-lab work actually involves
- **Cloud agents** — how Devin works, how Claude Code's remote control works

---

## What we took

Items 1–5 of `docs/notes/roadmap.md` come from questions 2–5 and project 6, plus the benchmarking thesis in projects 1 and 7.

Deliberately **not** taken: hosted sandbox infrastructure (question 1) is the crux for a multi-tenant hosted product; forge-agent is a local CLI where the isolation boundary is the user's own machine. Projects 2, 3, 4, and 5 are separate products, not extensions of this one — though project 4's architectural contrast is worth remembering, since our event-stream design (`ARCHITECTURE.md` §15) already takes the T3 Code side of it.
