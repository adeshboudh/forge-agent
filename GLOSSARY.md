# Glossary

> **Parked (2026-12-16).** The terms below (server, space, tab, pane) belong to the workspace design, which is set aside (ADR 0001). The code lives at the tag `parked/workspace-tui`; `feat/rust-core` does not use these terms yet.

**Server**
The one long-lived forge process per user. It owns every space, shell and agent. Closing the terminal does not stop it.

**Space**
A folder, its tabs and panes, and the one main agent attached to it. Several spaces can be open at once, including on the same folder.
_Avoid_: workspace, project

**Tab**
One page inside a space. It is shown in the top bar and holds one arrangement of panes.
_Avoid_: window

**Pane**
A rectangle inside a tab. It shows one thing: a shell, the chat, or another agent's program. The person and the agent see the same screen in it.

**Pane kind**
What a pane is running right now: a **shell** waiting at a prompt, a **command** that will finish, a **server** that is listening on a port, or an **agent**. It is observed, not declared, so it can change while the pane lives.

**Controlling client**
The one terminal attached to the server at a time. It sets the pane sizes. A second one attaching takes over.

**Session**
An agent conversation and its event log. Its id is the log's file name and never changes; its name is derived from the log (a rename, else the first message) and a person can change it. A space has one current session. Starting a new one leaves the old one resumable.
_Avoid_: using it for a space or a terminal

**Main agent**
The forge agent attached to a space.

**External agent**
Another agent program (such as Claude Code or Codex) running in a pane that the main agent started and gave a task. Forge does not govern what it does inside its pane, and it uses whatever model and provider that program chooses.
_Avoid_: sub-agent (that word is for the next entry)

**Sub-agent**
A second run of forge's own agent loop that the main agent starts for one bounded job. It begins with a fresh context holding only the brief, may use a different model or provider from the main agent, uses only the tools its profile allows, and hands back a summary. It is governed like the main agent: its tool calls go through the same permission path.

**Profile**
A person-written description of a kind of sub-agent: which provider and model it uses, which tools it may use, and its instructions. The main agent chooses a profile by name and can neither create one nor change it.

**Terminal**
A program the agent started that behaves as if someone ran it at a keyboard and screen: it can ask questions, redraw, or run until stopped. The agent reads its screen and types into it. A person watching the session sees the same terminal. Not a pane: that term is parked with the workspace design.
_Avoid_: pane, pty (in prose; `pty_start` and the other tool names keep the word)

**Terminal log**
The plain text a terminal has finished printing, kept so the agent can search it after it has scrolled out of view. It holds finished lines only, not the part of the screen still changing, and not a full-screen program's picture. It lasts no longer than the session that started the terminal, and only recent output is kept: older output is dropped.

**Goal**
What the person asked for, restated so that anyone can tell whether it is done: something that fails now and should pass at the end, and what must keep passing. The agent states it at the start of a piece of work, and the person can correct it.

**Step**
One item in the agent's task list: a part of the goal that can be finished and shown to be finished. It is open, in progress or finished, and may carry a check.
_Avoid_: checkpoint (it also means a saved state to return to), todo (that is the tool's name)

**Check**
A command whose result says whether a goal or a step holds, such as a test run. A step carrying a check is not finished until the check has passed **since the last edit**: an older pass says nothing about code that has changed since.
_Avoid_: test (a check may be a test, but also a build or a script)

