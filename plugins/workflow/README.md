# workflow

Three skills for planned work, in the order you use them:

- `workflow:clarify` asks what is missing, names what is new, and restates the task until you say yes.
- `workflow:plan` turns the agreed design into checkpoints and, after your yes, tickets.
- `workflow:manager` runs the plan one checkpoint at a time. It is user-only: start it with `/skill workflow:manager`, the model cannot load it on its own.

Files go under `docs/work/<name>/` in your project.

## Install

Copy the folder to your own forge folder (never into a project, which cannot bring plugins):

    cp -r plugins/workflow ~/.forge-agent/plugins/workflow

The folder name is the plugin's name, so keep it `workflow`: the skills refer to each other as `workflow:plan`.

## What it needs

`manager` starts workers with `spawn_subagent`, so it needs two profiles in `~/.forge-agent/agents/`: one that may edit (the writer) and one that is read-only (the reviewer). A plugin cannot ship profiles yet; `manager` tells you which to add if they are missing.

Hooks, commands and MCP servers are not part of this plugin, and forge would not load them from one.

## Profiles

`profiles/writer.md` and `profiles/reviewer.md` are the two sub-agent profiles the `manager` skill uses. A plugin cannot install a profile (a profile chooses which tools a worker has, so only you may add one). Copy them yourself:

```
cp plugins/workflow/profiles/*.md ~/.forge-agent/agents/
```

The writer may read and edit files but has no shell: the manager runs the test and sends the first failing line back. The reviewer cannot edit.
