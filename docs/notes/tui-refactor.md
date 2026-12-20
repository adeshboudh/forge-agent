# TUI refactor from the Stitch mocks (2026-12-18)

Source: `stitch_modern_terminal_dashboard_ui.zip` (design system + 7 HTML mocks, read as data).
The palette already matches `src/tui/watch.rs:55-65`; this is layout and information, not colour.

## Screen 1: watching a session (`forge_tui_watching_session`)

Current output at 110x30, same scenario as the mock (rendered by a throwaway test, not kept):

```
✦  forge  session 1111-1                                                    · glm-5
 › add a --no-color flag to forge ps and cover it with a test           │ sidebar
 I'll start by finding where ps renders its table.
 ▸ grep session_table ✓
 ▸ read_file src/render.rs ✓
 ▸ edit_file src/render.rs ✓
 ▸ bash cargo test --lib render:: ✓
 The table is built in one place. I'll add the flag to the CLI ...
 ▸ bash cargo test --test ps_no_color ⠋
┌─────────────────────────────────────┐
│› ▏ message the agent while it works │
└─────────────────────────────────────┘
```

| Part | Mock | Now | Needs |
|---|---|---|---|
| Header, left | mark, `forge`, `session <id>`, `│`, status pill `⚒ ✦ · forging · turn 3` | Spark, `forge`, `session <id>` | turn count and a worded status in the pill |
| Header, right | `◈ 12.4k tokens`, `◆ glm-5 · work` | model only (tokens, mode are in the sidebar) | tokens and mode on the header |
| Tool rows | grouped under the message that asked, tree glyphs `├─` `╰─`, tool-name column aligned, **result summary right-aligned** (`✓ 4 matches`, `✓ 212 lines`, `✓ +9 −2`, `✓ allowed by you`) | `▸ tool target ✓`, no summary, no tree | a one-line summary per tool result |
| Command output | bash output in a raised block under its row | not shown | capture of the tail of the output |
| Prompt bubble | raised block, inline highlight (`--no-color` amber, `forge ps` blue) | plain `›` row | inline-code styling |
| Active step | braille spinner, text, block cursor | spinner on the tool row | optional |
| Input | amber-bordered box, `send` chip | bordered box, placeholder | the chip only |
| Footer | keycaps (`Enter send`, `↑↓ scroll`) and live telemetry | keycaps in `status.rs` | check |
| Sidebar | none in this mock; `FILES CHANGED` appears only in the diff mocks | always on, wide screens | decide with the diff screen |

Not reproducible in a terminal: 6px/8px corner radii, hover states, the 1px glow ring, JetBrains Mono. Approximated or dropped.

## Order
1. Tool rows (tree, aligned name, right-aligned summary). Most visible, and the data work (summaries) is reused by every other screen.
2. Command output block.
3. Header (turn, tokens, mode, status pill).
4. Prompt bubble, send chip.
Then approval + diff, start screen, animations. Subagents screen waits for the launcher.
