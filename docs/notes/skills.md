# Skills: how real harnesses do it

Sources, read on 2026-12-14 from each repository's `main` branch (not pinned to
a commit).

- pi (`badlogic/pi-mono`): `packages/coding-agent/src/core/skills.ts`,
  `packages/coding-agent/docs/skills.md`
- Gemini CLI (`google-gemini/gemini-cli`): `packages/core/src/skills/skillLoader.ts`,
  `skillManager.ts`, `packages/core/src/tools/activate-skill.ts`
- Codex (`openai/codex`): `codex-rs/ext/skills/src/loader/discovery.rs`,
  `loader/metadata.rs`, `catalog_prompt.rs`, `prompt_catalog/budget.rs`

All three use a directory holding `SKILL.md`, list name and description up
front, and read the body only when needed.

| | pi | Gemini CLI | Codex |
|---|---|---|---|
| How the body loads | the ordinary `read` tool, on a path in the prompt | `activate_skill(name)` | a read tool (`skills.read`) or the listed path |
| Name | frontmatter, else directory; problems only warn | frontmatter, path characters replaced | not checked in the files read |
| Missing description | not loaded | not loaded (no frontmatter) | not checked in the files read |
| Search | recursive, honours ignore files | `SKILL.md` and `*/SKILL.md` | walk with depth, directory and entry limits |
| Symlinks | followed | no explicit check | directory links followed, except bundled skills |
| Prompt budget | none seen; description max 1024 (warns) | none seen | a token or character budget; rows are cut to fit |

Where they disagree:

- **Path or name.** pi puts file paths in the prompt and needs no skill tool.
  Gemini takes a name, can then ask the user to confirm, and afterwards adds the
  skill's directory to the workspace so bundled files can be read.
- **Precedence.** Gemini: built-in < extension < user < workspace. pi keeps the
  first one found, and `loadSkills` with default directories adds user before
  project, so the user wins there.
- **Trust.** Gemini loads no workspace skills from an untrusted folder. The pi
  and Codex files read here have no such check; whether their callers do was not
  checked.

Not checked: opencode, Claude Code, Codex's name and description validation
(it is in another crate), and how pi's resource loader orders paths.

## What we picked

- `load_skill(name)`, like Gemini. The model never supplies a path, and the tool
  works for user skills outside the workspace, which `read_file` refuses.
  Rejected: pi's way, which would need a hole in the workspace boundary.
- Project beats user, like Gemini, so a repository can specialise a skill. The
  price: a repository can replace the text behind a name the user trusts.
- Flat `skills/<name>/SKILL.md`, directory name is the skill name, so the name
  is validated without reading the file.
- Fixed caps (50 skills, 200 characters each) instead of Codex's token budget.
  A project with many skills can push out user skills that sort after them.
- Every read goes through `skills::read`: project files get the workspace path
  check, user files may be links but not to secrets.

## Not done yet

- Folder trust, as in Gemini.
- Bundled files next to `SKILL.md`. They work for project skills through
  `read_file`; for user skills they cannot be read.
- YAML frontmatter, reload during a session, warnings for skipped skills.
