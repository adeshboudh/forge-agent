# Stack decisions

Every choice below records what we picked, what we rejected, and why. Written for a Python developer — TypeScript/Node specifics are anchored to their Python equivalents.

Answers `ARCHITECTURE.md` §24 Q2 (SDK vs raw HTTP). Everything else here is downstream of §23.

---

## Quick mapping

| TypeScript / Node | Python | Notes |
|---|---|---|
| Node.js | CPython | the runtime |
| pnpm | uv | fast, strict package manager |
| `package.json` | `pyproject.toml` | deps, scripts, metadata |
| `pnpm-lock.yaml` | `uv.lock` | pinned resolution |
| `node_modules/` | `.venv/site-packages` | already per-project; nothing to activate |
| `tsc --noEmit` | `mypy` / `pyright` | separate check, no runtime effect |
| **Zod** | **Pydantic** | runtime validation + schema generation |
| `node:test` | `pytest` | ours is stdlib |
| `node:util` `parseArgs` | `argparse` | stdlib both sides |
| `fetch` | `httpx` | stdlib in Node |
| `async` / `await` | `async` / `await` | same semantics |
| `AsyncIterable` | async generator | `yield` in an `async def` |
| structural typing | `typing.Protocol` | duck typing, not inheritance |

---

## Language: TypeScript

Set by `ARCHITECTURE.md` §23, but re-examined once it became clear the author's primary language is Python. Python would genuinely work — Typer, Pydantic, httpx, and asyncio cover everything in the spec, and week one would be faster.

**Kept TypeScript for one reason that outweighs the rest: the reference implementations are TypeScript.** `pi`, Gemini CLI, opencode, Codex CLI's original — reading them is the curriculum (`AGENTS.md` §5 requires studying two real systems per component). In Python we would translate rather than steal, paying friction on every component instead of once.

Secondary: for the portfolio framing in `source-video.md`, most AI-engineer candidates are Python-only. A working TypeScript harness reads as broader range.

**Exit ramp, so this is not a one-way door:** reassess after `events.ts` and the agent loop. If the language is the obstacle rather than the concepts, port — it is ~500 lines at that point and the architecture is language-agnostic by design.

## Runtime: Node 24, no build step

Node 24 strips TypeScript types natively, so `node src/cli/main.ts` runs a `.ts` file directly — the way `python main.py` always has. No tsup, no esbuild, no `dist/`, no stale-artifact class of bug.

**The catch:** stripping *erases*, it does not *compile*. No enums, no namespaces, no parameter properties, no decorators — anything needing codegen is out.

- `"erasableSyntaxOnly": true` in tsconfig, so violations surface at check time rather than run time
- `tsc --noEmit` remains the actual typechecker, exactly like running mypy

**Rejected Bun** (1.3.14 is installed and would work) — not on merit, on transfer. The reference implementations are Node, and lessons should port to them.

## Package manager: pnpm

Closest thing Node has to `uv`. Content-addressable global store plus hard links, so installs are fast and disk usage stays flat across projects.

The property that matters more here: **strict, non-flat `node_modules`**. npm hoists everything into one directory, so code can import a package it never declared — a phantom dependency that works locally and breaks for whoever clones the repo. pnpm links each package to only its declared deps, so the import fails immediately.

We claim a one-dependency budget below. pnpm makes that claim enforceable instead of aspirational.

Pin the version in `package.json` via the `packageManager` field so corepack reproduces it — the rough equivalent of pinning uv itself.

**Rejected npm** (lowest common denominator, but hoisting undermines the dependency discipline) and **Bun as package manager** (fast, but ties the dep story to a runtime we already declined).

## Validation: Zod — the one runtime dependency

TypeScript types are erased before execution, exactly like Python type hints. `path: string` in a signature does nothing at runtime; neither does `path: str`. So when a **model** sends `{"path": 42}`, the type system offers zero protection.

This is the same decision already familiar from Python: **Pydantic for untrusted input, type hints for everything else.** Zod for tool arguments, TS types for internal code.

```python
class ReadFileArgs(BaseModel):      # Python
    path: str
    max_lines: int = 100
```
```typescript
const ReadFileArgs = z.object({      // TypeScript
  path: z.string(),
  maxLines: z.number().default(100),
});
```

Zod specifically, rather than a hand-written JSON Schema file, because `z.toJSONSchema()` generates the schema we send the model *from the same declaration* that validates the response — the way Pydantic gives you `.model_json_schema()`. One source of truth, two consumers. This is what §23's "same schemas can be exposed to models" requires in practice.

**Rejected:** hand-written JSON Schema + `ajv` (two sources of truth, and the drift is silent — the model gets told about a parameter the validator never checks). Raw TS types (erased before the model's output arrives; useless here).

**The framing worth keeping:** model output is untrusted input, with the same posture as a form POST from a browser. The model is not inside the trust boundary — the same principle as §11's "permissions enforced in code, not in the prompt."

## Provider calls: raw `fetch`, no SDK

Answers §24 Q2. Node has `fetch` built in, and DeepSeek, Ollama, and vLLM all speak OpenAI-compatible, so one adapter covers several backends.

The real reason is pedagogical: an SDK hides exactly what this project exists to learn — how tool calls are encoded on the wire, how streaming deltas arrive, how usage is reported. **Cost:** we write our own retry and error handling, which §18 already puts on the syllabus.

## Everything else, deliberately boring

- **Tests:** `node:test` (stdlib, zero deps). Our assertions are mostly "did these events come out in this order," which needs no fixtures or mocking machinery. Revisit Vitest if watch mode and rich diffs start to matter.
- **CLI parsing:** `node:util` `parseArgs` (stdlib). §16's flag surface is small. Revisit commander at Milestone C if subcommands multiply.
- **Modules:** ESM. **TS config:** strict.
- **Colors:** none until the CLI renderer needs them; `picocolors` when it does.

## Dependency budget

**One runtime dependency (Zod) through Milestones A and B.**

If that number grows, something is wrong. `AGENTS.md` §2 bans libraries that make a core concept disappear — the agent loop, tool dispatch, and the permission engine are all core, and hand-rolling them is the entire point. Libraries are fine for genuinely peripheral things.
