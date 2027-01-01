//! Slash commands: the `/` popup (docs/notes/tui-commands.md).
//!
//! Pure: this decides which commands match a draft and draws the list. What a
//! command *does* is the App's business (it owns the screens and the socket).
//!
//! Boundary 3: a line that starts with `/` is never sent to the model. It is a
//! command or an "unknown command" notice. `//` is the escape for a message
//! that really starts with a slash.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    Help,
    Keybindings,
    Config,
    Connect,
    Model,
    Thinking,
    New,
    Plugins,
    Questions,
    Sessions,
    Rename,
    Skill,
    Skills,
    Stats,
    Subagents,
    Tasks,
    Todos,
    Undo,
    Diff,
    Cancel,
    Exit,
}

pub struct Command {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub help: &'static str,
    pub cmd: Cmd,
    /// Needs a watched session (there is nothing to cancel on the start screen).
    pub in_session: bool,
}

/// Alphabetical, as opencode lists them.
pub const ALL: &[Command] = &[
    Command {
        name: "cancel",
        aliases: &["stop"],
        help: "stop the current run (the session stays)",
        cmd: Cmd::Cancel,
        in_session: true,
    },
    Command {
        name: "config",
        aliases: &["settings"],
        help: "settings: what the screen shows, which other agents forge may use",
        cmd: Cmd::Config,
        in_session: false,
    },
    Command {
        name: "connect",
        aliases: &["login"],
        help: "add a provider: pick it, paste its key, choose a model",
        cmd: Cmd::Connect,
        in_session: false,
    },
    Command {
        name: "diff",
        aliases: &["changes"],
        help: "show the files the agent changed",
        cmd: Cmd::Diff,
        in_session: true,
    },
    Command {
        name: "exit",
        aliases: &["quit"],
        help: "leave; the session keeps running",
        cmd: Cmd::Exit,
        in_session: false,
    },
    Command {
        name: "help",
        aliases: &["?"],
        help: "commands and keys",
        cmd: Cmd::Help,
        in_session: false,
    },
    Command {
        name: "keybindings",
        aliases: &["keys", "shortcuts"],
        help: "keyboard shortcuts",
        cmd: Cmd::Keybindings,
        in_session: false,
    },
    Command {
        name: "model",
        aliases: &["models"],
        help: "choose another model from the connected provider",
        cmd: Cmd::Model,
        in_session: false,
    },
    Command {
        name: "new",
        aliases: &[],
        help: "start another task (this session keeps running)",
        cmd: Cmd::New,
        in_session: true,
    },
    Command {
        name: "plugins",
        aliases: &["plugin"],
        help: "see installed plugins; turn one on or off",
        cmd: Cmd::Plugins,
        in_session: false,
    },
    Command {
        name: "questions",
        aliases: &["ask"],
        help: "show the agent's open questions again",
        cmd: Cmd::Questions,
        in_session: true,
    },
    Command {
        name: "rename",
        aliases: &[],
        help: "name this session: /rename <name>",
        cmd: Cmd::Rename,
        in_session: true,
    },
    Command {
        name: "sessions",
        aliases: &["resume"],
        help: "switch to another session",
        cmd: Cmd::Sessions,
        in_session: false,
    },
    Command {
        name: "skill",
        aliases: &[],
        help: "start a skill yourself: /skill <name>",
        cmd: Cmd::Skill,
        in_session: false,
    },
    Command {
        name: "skills",
        aliases: &[],
        help: "see installed skills; install more",
        cmd: Cmd::Skills,
        in_session: false,
    },
    Command {
        name: "stats",
        aliases: &["usage", "cost"],
        help: "tokens used and what they cost, day by day",
        cmd: Cmd::Stats,
        in_session: false,
    },
    Command {
        name: "subagents",
        aliases: &["agents", "workers"],
        help: "the sub-agents this session started",
        cmd: Cmd::Subagents,
        in_session: true,
    },
    Command {
        name: "tasks",
        aliases: &["background", "bashes"],
        help: "commands in the background: read a log, end one",
        cmd: Cmd::Tasks,
        in_session: false,
    },
    Command {
        name: "thinking",
        aliases: &["effort", "variants"],
        help: "how hard the model thinks before it answers",
        cmd: Cmd::Thinking,
        in_session: false,
    },
    Command {
        name: "todos",
        aliases: &["todo"],
        help: "the agent's to-do list: every item, its check and its time",
        cmd: Cmd::Todos,
        in_session: true,
    },
    Command {
        name: "undo",
        aliases: &["rewind"],
        help: "take back what the last run did to the files; asks first",
        cmd: Cmd::Undo,
        in_session: true,
    },
];

/// What follows the slash, when the draft is a command being typed: starts
/// with one `/` and has no space yet (after a space it is an argument, and we
/// only `/skill` takes one, see `skill_arg`).
pub fn query(draft: &str) -> Option<&str> {
    let rest = draft.strip_prefix('/')?;
    (!rest.starts_with('/') && !rest.contains(char::is_whitespace)).then_some(rest)
}

/// The skill name in a finished `/skill <name>` line: one word after the
/// command, nothing else. This is the one command that takes an argument, so
/// `query` (which stops at the first space) never sees it.
pub fn skill_arg(draft: &str) -> Option<&str> {
    let name = draft.strip_prefix("/skill ")?.trim();
    (!name.is_empty() && !name.contains(char::is_whitespace)).then_some(name)
}

/// The name in a finished `/rename <name>` line: everything after the command,
/// which may hold spaces (a name is a phrase). Like `skill_arg`, the popup never
/// sees it, because `query` stops at the first space.
pub fn rename_arg(draft: &str) -> Option<&str> {
    let name = draft.strip_prefix("/rename ")?.trim();
    (!name.is_empty()).then_some(name)
}

/// The commands `query` matches, best first. NAIVE: names (and aliases) that
/// start with it, then ones that contain it in the name or description.
/// opencode uses a fuzzy scorer; six commands do not need one.
pub fn matching(query: &str, in_session: bool) -> Vec<&'static Command> {
    let q = query.to_lowercase();
    let usable = |c: &&Command| in_session || !c.in_session;
    let named = |c: &Command| c.name.starts_with(&q) || c.aliases.iter().any(|a| a.starts_with(&q));
    let mut out: Vec<&Command> = ALL.iter().filter(usable).filter(|c| named(c)).collect();
    out.extend(
        ALL.iter()
            .filter(usable)
            .filter(|c| !named(c) && (c.name.contains(&q) || c.help.contains(&q))),
    );
    out
}

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);

/// `text` in at most `width` cells, ending in `…` if that is not all of it.
pub(super) fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let short: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{}…", short.trim_end())
}

/// The list as a pop-up sitting on top of `input`, inside `within`.
pub fn draw_popup(
    frame: &mut Frame,
    within: Rect,
    input: Rect,
    found: &[&Command],
    selected: usize,
) {
    let rows = found.len().clamp(1, 8) as u16;
    // Only the list: no frame and no title. The keys are in the footer.
    let height = rows.min(input.y.saturating_sub(within.y));
    if height < 1 {
        return;
    }
    let width = within.width.saturating_sub(2).min(84);
    let area = Rect {
        x: input.x,
        y: input.y - height,
        width,
        height,
    };
    // Room between the name and what it does: the longest name plus a gap.
    let pad = found.iter().map(|c| c.name.len()).max().unwrap_or(0) + 6;
    let lines: Vec<Line> = if found.is_empty() {
        vec![Line::styled("no such command", Style::new().fg(DIM))]
    } else {
        // Scroll so the selected row stays visible.
        let first = selected.saturating_sub(rows as usize - 1);
        found
            .iter()
            .enumerate()
            .skip(first)
            .take(rows as usize)
            .map(|(i, c)| {
                let on = i == selected;
                let name = Style::new().fg(AMBER);
                let help = Style::new().fg(DIM);
                let (name, help) = if on {
                    (
                        name.add_modifier(Modifier::REVERSED),
                        help.add_modifier(Modifier::REVERSED),
                    )
                } else {
                    (name, help)
                };
                let name_cell = format!(" /{:<w$}", c.name, w = pad - 1);
                let room = (area.width as usize).saturating_sub(name_cell.chars().count() + 1);
                let help_cell = format!("{} ", fit(c.help, room));
                // The highlight is a band across the whole popup, not just
                // under the text.
                let fill = (area.width as usize)
                    .saturating_sub(name_cell.chars().count() + help_cell.chars().count());
                let fill = Span::styled(" ".repeat(fill), help);
                Line::from(vec![
                    Span::styled(name_cell, name),
                    Span::styled(help_cell, help),
                    fill,
                ])
            })
            .collect()
    };
    // Clear the rows across the whole column, not only under the list: the
    // transcript behind would otherwise show its line ends beside the popup.
    let cleared = Rect {
        width: within.right().saturating_sub(area.x).max(area.width),
        ..area
    };
    frame.render_widget(Clear, cleared);
    frame.render_widget(Paragraph::new(lines), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(q: &str, in_session: bool) -> Vec<&'static str> {
        matching(q, in_session).iter().map(|c| c.name).collect()
    }

    #[test]
    fn a_slash_alone_lists_every_command_alphabetically() {
        assert_eq!(
            names("", true),
            [
                "cancel",
                "config",
                "connect",
                "diff",
                "exit",
                "help",
                "keybindings",
                "model",
                "new",
                "plugins",
                "questions",
                "rename",
                "sessions",
                "skill",
                "skills",
                "stats",
                "subagents",
                "tasks",
                "thinking",
                "todos",
                "undo"
            ]
        );
    }

    #[test]
    fn names_that_start_with_it_come_before_ones_that_only_contain_it() {
        // "ses" starts "sessions" and is only inside the others' descriptions
        // ("session keeps running"), so they come after.
        let found = names("ses", true);
        assert_eq!(found[0], "sessions", "the name match leads: {found:?}");
        assert!(found.len() > 1, "descriptions follow: {found:?}");
        // "run" is in no name, only in descriptions.
        assert_eq!(names("run", true), ["cancel", "exit", "new", "undo"]);
    }

    #[test]
    fn an_alias_finds_its_command() {
        assert_eq!(names("quit", true), ["exit"]);
        assert_eq!(names("settings", true), ["config"]);
        assert_eq!(names("stop", true), ["cancel"]);
    }

    #[test]
    fn commands_that_need_a_session_are_hidden_without_one() {
        assert_eq!(
            names("", false),
            [
                "config",
                "connect",
                "exit",
                "help",
                "keybindings",
                "model",
                "plugins",
                "sessions",
                "skill",
                "skills",
                "stats",
                "tasks",
                "thinking"
            ]
        );
    }

    #[test]
    fn only_a_single_leading_slash_with_no_space_is_a_command_being_typed() {
        assert_eq!(query("/he"), Some("he"));
        assert_eq!(query("/"), Some(""));
        assert_eq!(query("hello /x"), None);
        assert_eq!(query("//literal"), None, "// escapes to a message");
        assert_eq!(query("/tmp/x is broken"), None, "a space ends the command");
    }
}

#[cfg(test)]
mod skill_arg_tests {
    use super::skill_arg;

    #[test]
    fn only_a_finished_skill_line_has_an_argument() {
        assert_eq!(skill_arg("/skill manager"), Some("manager"));
        assert_eq!(skill_arg("/skill  manager "), Some("manager"));
        for draft in [
            "/skill",
            "/skill ",
            "/skill a b",
            "/skills x",
            "skill x",
            "//skill x",
        ] {
            assert_eq!(skill_arg(draft), None, "{draft}");
        }
    }
}
