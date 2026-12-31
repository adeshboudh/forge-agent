# Sub-agents: how three real harnesses do them, and what that means for forge

Research for ARCHITECTURE checkpoint 5 (`subagent`). The question that started it: can a sub-agent use a
different model, and a different provider, from the main agent? Nothing is built yet; this note is what to decide on.

**What I read, and how well.** Docs pages only, fetched 2026-12-16 by fetch agents. I did not read any source code, so
this says what each project *documents*, not what it *does*.

| Source | How much was verbatim |
|---|---|
| Claude Code, `code.claude.com/docs/en/sub-agents` | First ~40k of 113k characters verbatim (definition, model, tools). Nesting, concurrency, transcripts and context come from a model-written summary of the rest. |
| opencode, `opencode.ai/docs/agents` and `/config` | Both pages in full. |
| Codex, `developers.openai.com/codex/multi-agent` (redirects to `learn.chatgpt.com`) and the config reference | Mostly a model-written summary; the repo's `docs/config.md` is a 15-line pointer and says nothing about agents. Treat every Codex claim below as unconfirmed until re-read. |

Where a claim below is from a summary, it is marked *(summary)*.

## What all three do the same

- **A sub-agent is a definition in a file or config entry**: a name, a description the calling model reads to choose,
  an optional model, tool or permission limits, and a system prompt. Claude Code and opencode use Markdown with
  frontmatter, project folder beating user folder; Codex uses `agents.<name>.config_file` *(summary)*.
- **It starts fresh.** A new context holding its own system prompt plus basic environment details, not the
  conversation. Claude Code adds CLAUDE.md and a git snapshot for most agents *(summary)*; opencode still adds project
  instructions and skills.
- **The model that calls it chooses *which agent*, by name.** The description exists for that choice (opencode: "shown to
  the model choosing which agent to launch").
- **What comes back is a report, not the transcript.** Codex advises "summaries from subagents instead of raw
  intermediate output" *(summary)*; Claude Code warns many detailed results "can consume significant context".
- **A default model is "same as the parent".** Claude Code: "By default, a subagent you define runs on the same model
  as the conversation that starts it." opencode: "inherits the parent session's model when none is configured." Codex:
  inherits unless `agents.default_subagent_model` is set *(summary)*.

## Where they disagree (the real design tension)

1. **Can the calling model pick the model?**
   - Claude Code: yes, per call. Precedence is the per-invocation `model` parameter, then the file's `model`, then an
     environment variable, then the parent's. On the Agent tool the parameter "takes a model alias, not a full model ID".
   - Codex: "An explicit spawn model takes precedence" *(summary)*, so also yes; the call's schema was not shown.
   - opencode: the parent chooses an agent; the model belongs to the agent definition. Which agents the parent may launch
     is itself a permission rule (`subagent` action).
2. **Can the provider differ from the parent's?**
   - Codex: no. "They inherit the parent's permissions, provider, and MCP servers; a custom agent file can't override
     those settings" *(summary)*.
   - opencode: the model string is `provider/model` (`anthropic/claude-sonnet-5-5#high`), so a different provider is
     expressible, but the pages never say that a sub-agent may use another provider than its parent. I would not claim it.
   - Claude Code: the documented values are aliases (`sonnet`, `opus`, `haiku`, `fable`), a full ID the `--model` flag
     accepts, or `inherit`. Nothing about another vendor's models.
   - So **none of the three documents "this sub-agent runs on a different vendor" as a feature.** That is a gap forge can
     fill on purpose, and also a sign to be careful: nobody here has shown it is safe or useful.
3. **Whose permissions does the child run under?**
   - Claude Code and Codex: the parent's. Claude Code: a sub-agent "inherits the parent conversation's permission rules"
     (it can add a `permissionMode`, but under bypass/accept-edits/auto the parent's mode wins) and background ones "surface
     every permission prompt in your main session" *(summary)*. Codex: "inherit the parent turn's current sandbox and
     approval settings... A custom agent file can't replace those settings" *(summary)*.
   - opencode: "the child uses its own configured permissions" (`allow` / `ask` / `deny` rules, last match wins). How an
     `ask` reaches the person is not stated.
4. **Foreground or background.** opencode: "always run in the background"; parent "receives a report when a child goes
   idle". Claude Code: custom sub-agents "already start in the background" by default. Forge's plan was a blocking call.
5. **Depth and concurrency.** opencode: depth 2 by default (`experimental.subagent_depth`; "those cannot start any
   more"). Claude Code: up to three layers *(summary)*, "at least 20" at once *(summary)*. Codex:
   `agents.max_concurrent_threads_per_session`, depth not stated.

## Not answered by any of them

- **Cost attribution.** Claude Code says a sub-agent's requests "count toward the same usage limits"; no per-sub-agent
  breakdown is stated. opencode and Codex: not stated.
- **How an approval question from a child reaches the person** (opencode), and what the person sees while it runs.
- **What happens when a different vendor's model cannot do tool calls.** Everything assumes the model can.
- **Where the child's transcript lives**, except Claude Code *(summary)*: one JSONL per sub-agent under the session's
  folder, kept 30 days by default.

## What this means for forge (proposed, not decided)

These follow the grilled decisions already made about forge's four boundaries, and where I part from the field I say why.

1. **Profiles are files the person writes**, like skills (`.forge-agent/agents/<name>.md`, project beats user): name,
   description, `model: provider/model`, a tool allowlist, the body as instructions. Follows opencode's format, since it
   is the only one of the three whose model string can name a provider.
2. **The calling model chooses a profile name and writes the brief. Nothing else.** I am deliberately *not* copying
   Claude Code's and Codex's per-call model override. A per-call choice of model means the model decides where your code
   goes and what it costs; with several vendors connected that is a privacy and spend decision, which should be the
   person's, made once in a file they can read. Cost of this choice: less flexible than the field.
3. **Permissions are inherited and can only be narrowed** (Claude Code and Codex's rule, not opencode's). A profile may
   remove tools; it may not add power the parent lacks, and its approval questions go to the person through the same
   path. This is boundary 3 applied to a second loop.
4. **Provider comes from stored credentials**, never from the profile file. The profile says `groq/llama-…`; the key
   is looked up from the credential store that `/connect` already fills. A profile naming a provider with no stored key
   is refused at spawn with a message that says which `/connect` to run. No key ever appears in a profile, the brief,
   the child's log or an error.
5. **A profile's model must have passed the tool-calling probe** (`providers::qualify`) or the spawn is refused.
6. **Sessions are events (boundary 4).** The child gets its own session log; the parent's log gets `subagent.start` and
   `subagent.end` with the capped summary and the child's session id. Cost is already keyed by provider and model in the
   `PriceBook`, so per-profile spend is a sum over the child logs.
7. **First version: blocking, depth 1, read-only profiles.** The three systems all went background and nested; that
   needs a second approval channel and a place in the TUI. We start with the toy and say so in the code.

## Open questions for the next step

- How does an approval from a child run reach `forge tui` and `forge attach`, which today watch one session by id?
- Does the child's token usage count toward the parent's context-usage figure in the sidebar? (It should not; its
  cost should.)
- If a profile's provider is the one currently connected, do we share the connection or open another? (Sharing is
  simpler; a different model still needs its own request settings.)
- What does the parent see if the child hits its step limit? opencode removes tools on the last step and asks the model
  to summarise; that is worth copying.

## External agents: what the installed tools say about themselves (2026-12-16)

Decided: native sub-agents are the default; external ones (Claude Code, Codex, OpenCode first, more later) are added by
the person as profiles. Discovery finds them; it never runs them and never enables them (`src/agents/mod.rs`,
`forge agents`). On the machine this was written on, all three are installed (Windows: `claude.cmd` from npm,
`codex.exe`, `opencode.exe` in `~/.opencode/bin`); the copies visible in WSL are shims of the Windows ones.

Read from each tool's own `--help` (not run on any task, so nothing here shows how they behave):

| | Headless | Permission posture on the command line | Output | Other flags that matter |
|---|---|---|---|---|
| Claude Code | `claude -p "<prompt>"` | `--permission-mode` (`plan`, `manual`, `dontAsk`, `acceptEdits`, `auto`, `bypassPermissions`), `--tools "<list>"` or `--restricted`, `--allowed-tools`, `--disallowed-tools` | `--output-format text\|json\|stream-json` | `--model`, `--max-budget-usd`, `--no-session-persistence`, `--bare` |
| Codex | `codex exec "<prompt>"` (prompt may come from stdin) | `-s read-only\|workspace-write\|danger-full-access`; `--dangerously-bypass-approvals-and-sandbox` exists | `--json` (JSONL events), `-o <file>` writes the last message | `-m`, `-C <dir>`, `--ephemeral`, `--skip-git-repo-check`, `--ignore-user-config` |
| OpenCode | `opencode run "<message>"` | no sandbox flag; `--auto` approves everything not explicitly denied ("dangerous!"); `--agent <name>` picks an agent whose own permission rules apply | `--format default\|json` (raw events) | `-m provider/model`, `--dir`, `--variant` |

What this means for the launcher:

- **A headless agent cannot ask anyone anything.** So its permission posture has to be set before it starts, by us, from
  the profile. For Claude Code and Codex there is a read-only setting (`--permission-mode plan` with a tool list, and
  `-s read-only`); the first version of an external profile should use exactly that and nothing wider.
- **OpenCode has no equivalent switch on `run`.** What it does with a permission it was not told about, when nobody is
  there to answer, is not in the help and I did not test it. Until that is checked, an OpenCode profile can only be as
  safe as the agent definition the person chose with `--agent`; do not offer `--auto` from a template.
- **Final output is easy to capture** (`-o` for Codex, `--output-format json` for Claude Code), but each tool has its
  own shape, so the launcher needs a small adapter per harness. That is the table in `src/agents/mod.rs` growing.
- **Not checked at all:** whether any of the three honours a read-only posture when the prompt tells it to write; how
  Windows quoting treats a multi-line prompt through the `.cmd` shim; cost, which forge cannot see.

## Step 1 built: the profile file and loader (2026-12-16)

`src/agents/profile.rs`, shown by `forge agents`. A profile is `~/.forge-agent/agents/<name>.md`: a `---` header of
`key: value` lines (`description`, `model`, `tools`, `harness`) and a body of instructions. `harness:` makes it external;
without it, it is native. Reads and checks files only; starts nothing.

- **Correction to the proposal above.** I first wrote "project beats user". That is wrong for anything that can run a
  program or choose a provider: a cloned repository could ship a profile that hands the model a launcher, or sends your
  code to a vendor the repository picked. Only the user's own folder is read. Project profiles need a trust step, and
  that is not built.
- **Unknown or repeated lines are errors.** Skills ignore what they do not know; here `modle: ...` would quietly run an
  agent chosen for its model on the main agent's model.
- **Models.** Native: `provider/model` with a provider from `providers::catalog` (`meta`, `openai`, `openrouter`,
  `deepseek`, `groq`, `ollama`), split at the first slash, so OpenRouter's `anthropic/claude-...` ids work. External:
  one plain word in the harness's own spelling. Neither may start with `-` (a program would read it as a flag).
- **Custom commands are refused for now**, with the three known harnesses named in the message. A profile for an
  unknown program must say how to run it headlessly, and that format is not designed.
- **A file that is not a profile is reported, not hidden**, and does not hide the good ones.
- **Not checked here, on purpose:** whether `tools` names exist or are read-only (it depends on the parent's tools at the
  moment of use), and whether the provider has a stored key.

## What a worker knows, and what its manager keeps (2026-12-30)

- **In:** the project's rules (`AGENTS.md`, the parent's loaded copy), the profile's instructions and the brief. Not the
  conversation, and not the skills. Until now the rules were missing, so a worker could break conventions its manager
  follows. They cost up to 32 KiB of each worker's context.
- **Out:** the report, at most 8,000 bytes, then forge's own record of the worker's log (`agent/report.rs`).
- **When the manager's history is summarized:** a report is cut to 2,000 characters like any tool output, but the record
  is kept apart from the cut, and the worker's changed files join "Files touched". The list is read back from the
  record's text, so no event changed and older logs work.
- **Not built:** compaction inside a worker, resuming one that has finished, naming its session in a finished report,
  and anything shared between workers.
