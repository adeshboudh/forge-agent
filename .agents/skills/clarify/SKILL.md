---
name: clarify
description: "Use before building anything beyond a small change. Sizes the change, asks the user one question at a time, names new features, and ends with a design the user approves."
---

# Clarify

Decide what to build before any code exists. Needs a live user: if nobody can answer, say what is missing and stop.

## 1. Size it

Use the size the user gave. If none, guess from the request, the project and the code it touches, and say your read in one line so they can correct it. Signals: how many files, whether it adds a concept that needs a name, whether it changes how pieces fit, how hard it is to undo. If torn between two sizes, take the bigger.

- **Small**: one file or one obvious change. Skip the rest of this skill: make the change, show it, run the check.
- **Medium**: a few files, a clear goal. Steps 2, 3 and 6, briefly.
- **Big**: a feature from scratch, or a change to how pieces fit. Every step.

## 2. Look before you ask

Read `GLOSSARY.md`, `docs/adr/`, `docs/notes/`, `docs/work/` and the code the request touches. Never ask the user a fact you can read. Ask only for decisions.

## 3. Ask

Open with one sentence: what you think they want, and what is still missing.

With the `ask_user` tool, put your questions on the user's screen: one to four at once, two to four options each with a line on what it means, your recommended option first. Put in one call only questions that do not depend on each other. Do nothing after calling it: your work stops, and their answers arrive as their next message.

Without it, ask in text, one at a time:

```
Q: <one question>
GUESS: <your answer and why>
```

Word it so "yes" accepts your guess. Ask the question that does not depend on one still open.

If an answer sounds right but may not be wanted ("scalable", "clean", "the standard way"), ask: *if you did not have to justify it, what would you want?*

Stop asking when you can predict their reaction to your next three questions. If several rounds pass and you still cannot, say so and ask to step back.

## 4. Name what is new

Propose a short name for each new feature or concept. Once approved, add it to `GLOSSARY.md` with its meaning and no implementation details. Use the same name in code, tests and tickets, so one search finds it.

## 5. Approaches (big only)

Give two or three ways, what each costs, and the one you would pick. The user chooses.

## 6. Restate, then wait for a yes

```
Outcome:      <one line>
For:          <who>
Done when:    <the check that proves it, in words>
Constraint:   <the binding limit>
Names:        <new terms>
Approach:     <chosen way, and the rejected one>
Out of scope: <what we are not doing>
```

Only an explicit yes counts. "Whatever you think", "sounds good" and silence do not: ask what they would change, or offer two concrete options.

## 7. Stop

After the yes, save the design as `docs/work/<name>/design.md` (big) and end your turn. Do not plan or build in the same turn. The next step is `plan`.
