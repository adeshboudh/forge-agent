---
name: plan
description: "Use after the user approves a design. Splits it into checkpoints that each carry their test first, orders them, gets the user's yes, then files one ticket per checkpoint."
---

# Plan

Turn an approved design into checkpoints a worker can build and a check can prove. Write no code.

Start from `docs/work/<name>/design.md`. If it is missing, or the user has not said yes to it, load `workflow:clarify` instead.

**Small**: no plan, do the change. **Medium**: steps 1 to 4 and 6, short, no tickets unless asked. **Big**: every step.

## 1. Read

Read the design, `GLOSSARY.md`, `docs/adr/` and the code it touches. Note what depends on what and what you do not know yet. Use the glossary's names.

If `docs/work/<name>/plan.md` exists with unchecked boxes and this is different work, stop and ask. Never overwrite a plan that may be mid-build.

## 2. Slice

Cut the work into **checkpoints**: each a narrow path through every layer, finished and showable on its own.

- Prefactor first: make the change easy, then make the easy change.
- A wide rename that breaks many call sites at once: add the new form beside the old, move callers in batches, delete the old form last.
- Risky or unknown parts go early, while a failure is cheap.
- Too big if it touches more than about five files, needs more than three acceptance bullets, or has "and" in its title. Split it.

## 3. Write each checkpoint

```
### N. <title, in glossary names>
Delivers:     <behaviour, from the user's side>
Blocked by:   <checkpoint numbers, or none>
Test first:   <test name, what it asserts, why it fails today>
Files:        <files it may change; a worker edits nothing else>
Done when:    <the command that must pass>
- [ ] <acceptance bullet>
```

The test comes first because a test that never failed proves nothing. Checkpoints that share a file are ordered, never run side by side.

Then add **Edge cases**: three to five conditions the design implies but no test covers, each with what a reasonable person would expect, each given to the checkpoint that owns it.

## 4. Save and show

Save `docs/work/<name>/plan.md`: goal and done-when on top, then the checkpoints. Only the manager ticks a box, after its check has passed. Show the user a numbered list (title, blocked by, what it delivers) and ask whether the grain and the blocking edges are right. Only an explicit yes counts.

## 5. Tickets (big, after the yes)

In the message that asks for the yes, say how many tickets you will create and where, so the yes covers it. Then follow `docs/agents/issue-tracker.md` and `docs/agents/triage-labels.md`: one ticket per checkpoint, blockers first, label `ready-for-agent`, blocking edges as the tracker supports. A ticket holds the behaviour, acceptance bullets and test, with no file paths or code. Write each ticket number back into `plan.md`. Never close or edit a parent issue.

## 6. Stop

End your turn. The next step is `workflow:manager` for big work, or build directly for medium.
