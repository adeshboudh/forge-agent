# A last look at the terminal interface

Method: drive the real program in a pseudo-terminal against a mock model, render each screen in colour as a picture, and
look at it. Unit tests check that a text is there; they do not show that it is ugly, cut or said twice.

## What was wrong, and the choice made

- **Steps showed JSON.** Verbose mode became the default, so the raw arguments of `todo_write`, `ask_user` and
  `edit_file` were in every chat. `steps.rs` now has a reading form for those and `write_file`. Rejected: one for every
  tool. Most have a few short arguments, and `name: value` is enough for them. A form is used only if it shows every
  argument; otherwise the arguments appear as they came, so nothing is hidden.
- **Tables were raw.** Rows are drawn one at a time without their neighbours (`markdown.rs`), so each row carries the
  widths of all columns, worked out once when the message is classified. With little room the widest column shrinks
  first and its cells wrap; below 4 cells a column, the table is shown as written. NAIVE: no centred columns.
- **Words from the code** (`ended: NeedsInput`) became words for a person, and the mark in the top line no longer
  shows a failure when the agent only asks something.
- **The top line cut its messages.** The session id, then the name, now gives way before a message is cut.
- **The load was shown twice** under 100 columns; only the footer has it now.

## Left as it is

The input box, the permission box, the diff, the to-do page and the shell view.
