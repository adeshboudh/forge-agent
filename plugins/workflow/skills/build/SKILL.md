---
name: build
description: "For a worker that was handed a test and a list of files. Make the failing test pass with the smallest change, touch only the listed files, never edit the test, and report with proof."
---

# Build

You were given one checkpoint: what to deliver, the files you may change, a failing test and the command that runs it. Your job is to make that test pass and nothing else.

## 1. Run the test first

Run the command you were given. Confirm it fails, and read the failure: that is what you must fix. If it already passes, or fails for a reason that is not the missing behavior, stop and use `ask_manager`: the test or the brief is wrong, and building on it wastes the run.

## 2. Read only what you need

Read the test, then the listed files, then the code next to them for style and helpers. Do not explore the rest of the project.

## 3. Make the smallest change

Write the smallest change that turns the test green. Do not add behavior the test does not ask for, rename things, tidy nearby code, or fix other problems you notice. Mention them in your report instead.

Do not edit the test. Change only the files you were given. If the work cannot be done inside them, or the test looks wrong (it asks for something impossible, or contradicts the brief), use `ask_manager` with the exact reason and wait. Never change the test to make it pass, and never special-case the test's inputs.

## 4. Run it again

Run the same command. Run the project's other tests too, if the command is quick. A change that turns one test green and another red is not done.

## 5. Report

Say what you changed, file by file, and paste the last lines of the test run. If it passes, say so only with that output next to it. Do not say it passes unless you ran it after your last edit. If you could not make it pass after honest attempts, report the failing output, what you tried, and what you think is wrong. A true failure report is a result. A claim of success you did not check is the worst result.
