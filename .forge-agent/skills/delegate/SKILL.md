---
description: Start another agent program in a pane and get its report back through files.
---

# Delegate to a sub-agent

The pane runs the sub-agent; the files carry the task there and the
report back. Forge itself has no reporting channel: nothing the
sub-agent does inside its pane comes back to you except what you read
from the report file. Agree on the file paths before you start it.

1. Write a brief file, e.g. `briefs/<task>.md`: the goal, the
   constraints, and the report path it must write, e.g.
   `briefs/<task>-report.md`. Keep it self-contained.
2. Point at it by path, not by copy: tell the sub-agent the brief's
   path and the report path. Context pointers, not pasted text.
3. Start it in a pane: `pane_run` (or `pane_create` / `pane_split`)
   with the agent program. Approval will say the pane is ungoverned;
   that is normal. A pane running an agent stays marked ungoverned.
4. Wait: `pane_wait` for the report file's arrival line, or for the
   screen to go quiet. Then read only the report file.
5. If no report appears, `pane_read` the screen to see what it is
   doing. Your writes to its pane are never refused for typing.

Close the pane when done. Do not ask the sub-agent to report through
any channel but the report file: there is none.
