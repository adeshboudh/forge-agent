# Open questions, to discuss next

Written 2026-12-21, at the end of the MCP work (merged in PR #15). Neither question is decided.
Each lists what is already known, so the discussion can start from there.

## 1. Where does knowledge of a CLI (`gh`, `docker`, `kubectl`, ...) come from?

The agent can already run any CLI through `bash`. The question is how it *knows how to use one well*:
which subcommands, which flags, what a safe sequence looks like. Candidates that exist in this repo today:

| Source | What it is here | Cost / limit |
|---|---|---|
| **Skill** | A `SKILL.md` the model loads on demand with `load_skill`. Only a name and one-line trigger sit in the prompt; the body is read when needed. Built-in skills ship in the binary (`skills::BUILTIN`); the person's and the project's live under `.forge-agent/skills/`. See `docs/notes/skills.md`. | Text only. It teaches; it changes no permissions. |
| **Plugin** | A folder that bundles skills (`~/.forge-agent/plugins/<plugin>/skills/`). v1 loads **only the skills** from it; its hooks, MCP servers, commands and agents are listed as ignored and never run. See `docs/notes/plugins.md`. | A way to install and share skills, not a new capability. |
| **MCP server** | A program that wraps the CLI's job as structured tools (a GitHub MCP server, for example). See `docs/notes/mcp.md`. | Typed, validated arguments and an allowlist, but another process to run, and many tools in the prompt. |
| **`bash` plus `--help`** | The model reads the CLI's own help at run time. | No setup, but costs turns and tokens on every use. |
| **Training knowledge** | What the model already remembers. | Goes stale as a CLI changes. |

Things to settle:
- Which of these is right for `gh` specifically, and is the answer the same for every CLI?
- Does knowledge ship with forge (built-in skills), with the person (their folder), or with the project?
- A skill teaching `gh pr merge` does not make it safe: `bash` stays behind the permission layer. Should a skill be able to carry a list of commands that are safe to allow without asking (for example read-only `gh` subcommands)? That would be a new way to widen permissions from text, so it needs a trust rule like the one for plugins (user file only, not a project's).
- Does a plugin need to carry anything besides skills for this, or is "skills only" enough?

## 2. Would a small "system 1" decision model help the agent?

The idea: the main agent stays the large model, but a small, fast model handles choices that do not need
it, such as picking tools or routing a request.

What is established from the earlier discussion:
- I could not verify the three names raised ("Jev", "OpenAI decision maker", "Cohere decision maker") as
  real products. Nothing here depends on them; if there are links, bring them.
- There are three different jobs a small model could take, with very different risk:
  1. **Shrinking the tool menu** (tool retrieval): show the main agent a shortlist of tools. This is the
     one MCP made real: Playwright MCP offers 25 tools, and the `tools` allowlist in `mcp.json` is the
     manual version of it. Anthropic's tool search tool (`defer_loading`) is a vendor version.
  2. **Choosing a model per request** (routing): RouteLLM is the main published example. It is
     `docs/notes/roadmap.md` §5, and its prerequisites there are a benchmark harness and observability.
  3. **Making permission decisions**: not on the table. The permission layer stays in code.
- A small model choosing the tool *for* the main agent is the weak case: the right tool depends on the
  whole conversation, which only the main agent reads.

Things to settle:
- What counts as "helps"? Cost, latency, or success rate on tasks; and against what baseline? Without
  that we cannot tell a router that saves money from one that quietly loses accuracy. `docs/notes/swe-bench*.md`
  has our existing measurements.
- Is tool retrieval worth building now, given the allowlist already covers the one case we have?
- Does a router belong before or after the benchmark work it depends on?
- Sources to read before deciding (not read in full yet): the RouteLLM paper (arXiv 2406.18665), Anthropic's
  tool search tool docs, and how Codex and pi pick or limit tools.
