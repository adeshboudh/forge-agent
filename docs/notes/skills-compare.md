# Three skill collections, compared for forge's task decomposition

Read on 2026-12-19 from each repository's default branch, cloned shallow into the scratchpad (not run, only read):

| Collection | Commit | Skills | Licence |
|---|---|---|---|
| `obra/superpowers` | `522986d` | 15 (`skills/`) | MIT |
| `addyosmani/agent-skills` | `57d90c8` | 25 (`skills/`), plus 5 agent personas and 10 commands | MIT |
| `mattpocock/skills` | `6634aff` | 40 (`engineering/`, `productivity/`, `misc/`, `in-progress/`) | MIT |

Read in full: Superpowers `subagent-driven-development` (and its `references/fix-loop.md`), Pocock `to-tickets` and
`implement-spec`, Addy `planning-and-task-breakdown`. The rest only by their descriptions. Nothing below is claimed about
a skill not listed here.

## What each says about decomposition and delegation

- **Superpowers, `subagent-driven-development`.** A fresh implementer per task that never inherits the controller's
  history ("you construct exactly what they need"), a spec-and-quality review after each task, a final review of the
  whole branch. The controller keeps a **ledger file**, because "conversation memory does not survive compaction" and
  controllers that lost their place re-dispatched finished tasks. It does not pause for the human: "a running plan does
  not wait on a human". Only four things stop it: an irreversible or destructive operation, a security-sensitive
  action, a side effect outside the worktree (merge, push, publish), and a plan so broken every path is a guess.
- **Superpowers, fix loop.** On a failed review: rounds 1-3 send the findings back to the *same* implementer, rounds 4-5
  use a fresh implementer on a stronger model, and after round 5 a breaker makes the controller rule on each open
  finding. It never splits the task. Failure is answered with the same task, retried, then escalated.
- **Pocock, `to-tickets`.** Vertical "tracer-bullet" slices, each sized for one fresh context window, each listing the
  tickets that *block* it. Work is a graph with a **frontier** (tickets whose blockers are done). A wide mechanical
  change is the exception and goes expand, then migrate in batches, then contract.
- **Pocock, `implement-spec`.** The manager delegates all hands-on work, communicates "through context pointers"
  (paths to the spec, tickets and notes) instead of copies, runs an implementer per ticket **in its own git worktree**,
  and uses a separate merger subagent.
- **Addy, `planning-and-task-breakdown`.** Plan in read-only mode, map a dependency graph, slice vertically, and write
  each task with acceptance criteria, verification, dependencies and **files likely touched**, sized XS to L, with a
  checkpoint every 2-3 tasks. It is the closest match to the "file-isolated subtasks" in the spec.

## Where they overlap (one skill per phase, not three)

| Phase | Candidates |
|---|---|
| Clarify | Superpowers `brainstorming`, Pocock `grilling`, Addy `interview-me` |
| Spec | Addy `spec-driven-development`, Pocock `to-spec` |
| Decompose | Addy `planning-and-task-breakdown`, Pocock `to-tickets`, Superpowers `writing-plans` |
| Execute | Superpowers `subagent-driven-development`, Pocock `implement-spec`, Addy `incremental-implementation` |
| Test | `test-driven-development` (Superpowers and Addy), `tdd` (Pocock) |
| Debug | Superpowers `systematic-debugging`, Pocock `diagnosing-bugs`, Addy `debugging-and-error-recovery` |
| Review | Superpowers `requesting`/`receiving-code-review`, Pocock `code-review`, Addy `code-review-and-quality` |

## What does not carry over

- **`using-superpowers`** tells the model to invoke a skill on a 1% chance it applies, before any reply. forge loads a
  skill when the model asks (`load_skill`), and a rule like that would load skills on every turn.
- **"Do not pause to check in"** (Superpowers) conflicts with `CLAUDE.md`'s explain-then-write teaching rule. Our rule
  has to win, so a vendored copy needs that line changed, and then it is no longer the upstream text.
- **forge's limits** (`src/skills.rs`): at most 50 skills, a name up to 64 characters, a description up to 200, and a
  body up to 20,000. The three collections are about 80 skills, and the manifest of every skill goes into every
  prompt. So the answer is a chosen handful, not all of them.
- **Worktrees and a ledger** (both Superpowers and Pocock) need git and a plan file. forge has the session log and
  `todo_write` (state derived from the log), which already play the ledger's part.

## Not checked

How any of them behave when run. Whether `agents/` in Addy's collection (personas) fits a worker's brief. The rest of
each collection's skills beyond their descriptions.
