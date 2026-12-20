---
name: test
description: "Use to write the failing test for one plan checkpoint before any code exists. Tests behavior, runs it red for the plan's reason, and hands over a test a worker cannot pass by cheating."
---

# Test

Write the test that a checkpoint's `Test first` names, before any code exists. The test is the contract the writer works to, so a weak one makes every later check meaningless. Write it yourself. Never hand it to the worker who will make it pass.

## 1. Read the checkpoint

Read its `Delivers`, `Test first`, `Done when` and the edge cases in `plan.md` that belong to it. If `Test first` is vague ("it works"), stop and ask: a test cannot check what nobody said. Read the tests nearby and copy their style, helpers, naming and location. Do not invent a new test setup.

## 2. Test behavior, not code

Go through the door the user uses: the function, command or screen they touch. Assert what they would see. Do not assert private names, call order or internal structure: those break on a correct refactor and pass on a wrong feature.

One reason to fail per test. Name the rule, not the function: `a_failed_send_keeps_the_form_open`. Use real things (a temp directory, the fake provider). Replace only what is outside the project: the network, the clock, a paid service.

## 3. Cover what the plan lists

One test for the main behavior, one for each edge case of this checkpoint, and one for the failure path (bad input, missing file, refusal). No more: every extra test is something the writer must satisfy and you must read.

## 4. Run it red, for the right reason

Run the command from `Done when`. The test must fail, and the failure must be the missing behavior: the assertion says what was expected and what was found, or the compiler names the one new item this checkpoint introduces.

- It passes already: it proves nothing. Either the behavior exists, so tell the user the checkpoint is not needed, or the test does not test it, so fix it.
- It fails for another reason (a typo, a wrong path, a missing import in the test): the test is broken. Fix it and run again.

## 5. After green, try to break it

When the writer's work is green, break the behavior on purpose: flip the condition or delete the line that does the work. Run the test. It must go red. Restore the change. If it stays green, the test does not check that line: strengthen it before you tick the box.

## 6. Hand over

Give the manager's brief: the test file, the test names, the exact command, and the first failing line of the red run. Say that the writer must not edit the test.

Never: a test that sleeps, depends on order, reaches the network, or asserts a value copied from the code's own output without checking it is right.
