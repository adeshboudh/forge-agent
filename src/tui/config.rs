//! `/config`: the settings screen.
//!
//! One screen with **sections**, so a setting has a place to go. Today there are
//! two, Integrations and Display; a new one is a variant in [`Section`], a state
//! struct held by [`Config`], and an arm in the three `match`es below (title,
//! keys, lines). Nothing outside this file knows what the sections are: the app
//! only forwards keys and draws what [`Config::view`] returns.
//!
//! A section never keeps its own copy of a setting. It reads the real thing
//! (for Integrations, the profile files in `~/.forge-agent/agents`) when it
//! opens and after each change, so `/config` and a text editor cannot disagree.
//!
//! Boundary 3 still holds here: turning an integration on lets the model *ask*
//! to run a program. It does not approve anything.
//!
//! NAIVE: one list per section, no search, no scrolling past the screen. Fine
//! for three rows; a long section would need both.

use std::path::{Path, PathBuf};

use forge::agents::discover;
use forge::agents::integrations::{self, Row, State};
use forge::providers::selection::Selection;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::status::Level;

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Integrations,
    Display,
}

/// In the order the tabs are shown.
const SECTIONS: [Section; 2] = [Section::Integrations, Section::Display];

impl Section {
    fn title(self) -> &'static str {
        match self {
            Self::Integrations => "Integrations",
            Self::Display => "Display",
        }
    }
}

pub enum Next {
    Stay,
    Close,
}

pub struct Config {
    section: usize,
    integrations: Integrations,
    display: Display,
}

/// What the screens show. The setting lives in `settings.json`
/// (providers/selection.rs), read again on open, never cached here.
struct Display {
    settings: Selection,
    sel: usize,
    notice: Option<(String, Level)>,
}

struct Integrations {
    folder: PathBuf,
    rows: Vec<Row>,
    sel: usize,
    notice: Option<(String, Level)>,
}

impl Config {
    /// `dirs` is where to look for programs, `agents` the folder the profile
    /// files live in. Both are parameters so tests need not touch the machine.
    pub fn open(dirs: &[PathBuf], agents: &Path, forge_dir: &Path) -> Self {
        Self {
            display: Display {
                settings: Selection::in_dir(forge_dir),
                sel: 0,
                notice: None,
            },
            section: 0,
            integrations: Integrations {
                folder: agents.to_owned(),
                rows: integrations::rows(discover(dirs), agents),
                sel: 0,
                notice: None,
            },
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        match key.code {
            KeyCode::Esc => return Next::Close,
            KeyCode::Tab => self.section = (self.section + 1) % SECTIONS.len(),
            KeyCode::BackTab => {
                self.section = (self.section + SECTIONS.len() - 1) % SECTIONS.len();
            }
            _ => match SECTIONS[self.section] {
                Section::Integrations => self.integrations.on_key(key),
                Section::Display => self.display.on_key(key),
            },
        }
        Next::Stay
    }

    /// Title, lines, and which line to keep on screen: what `draw_overlay` takes.
    pub fn view(&self) -> (String, Vec<Line<'static>>, Option<usize>) {
        let mut tabs = Vec::new();
        for (i, section) in SECTIONS.iter().enumerate() {
            let style = if i == self.section {
                Style::new().fg(AMBER).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(DIM)
            };
            tabs.push(Span::styled(format!(" {} ", section.title()), style));
        }
        let mut lines = vec![Line::from(tabs), Line::raw("")];
        let (body, selected) = match SECTIONS[self.section] {
            Section::Integrations => self.integrations.lines(),
            Section::Display => self.display.lines(),
        };
        let selected = selected.map(|s| s + lines.len());
        lines.extend(body);
        let more = if SECTIONS.len() > 1 {
            " · Tab section"
        } else {
            ""
        };
        let keys = match SECTIONS[self.section] {
            Section::Integrations => "↑↓ pick · Space turn on or off",
            Section::Display => "↑↓ pick · Space turn on or off",
        };
        (
            format!(" settings · {keys}{more} · Esc close "),
            lines,
            selected,
        )
    }
}

impl Display {
    fn on_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Down => self.sel = 1 - self.sel,
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle(),
            _ => {}
        }
    }

    fn toggle(&mut self) {
        let (what, now, saved) = if self.sel == 0 {
            let now = !self.settings.show_workspace();
            (
                "branch and directory",
                now,
                self.settings.set_show_workspace(now),
            )
        } else {
            let now = !self.settings.message_spacing();
            (
                "space between messages",
                now,
                self.settings.set_message_spacing(now),
            )
        };
        self.notice = Some(match saved {
            Ok(()) => (
                format!("{what} {}", if now { "on" } else { "off" }),
                Level::Good,
            ),
            Err(e) => (e.to_string(), Level::Bad),
        });
    }

    fn lines(&self) -> (Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(DIM);
        let row = |on: bool, text: &str, picked: bool| {
            let line = format!(" {} {text}", if on { "[x]" } else { "[ ]" });
            if picked {
                Line::styled(line, Style::new().add_modifier(Modifier::REVERSED))
            } else {
                Line::raw(line)
            }
        };
        let mut lines = vec![
            Line::styled(" What the screens show. Read again every second.", dim),
            Line::styled(
                " Less than a blank line is the terminal's own line-height setting",
                dim,
            ),
            Line::styled(
                " (kitty cell_height, Alacritty offset.y, WezTerm line_height).",
                dim,
            ),
            Line::raw(""),
            row(
                self.settings.show_workspace(),
                "Show git branch and directory in the header",
                self.sel == 0,
            ),
            row(
                self.settings.message_spacing(),
                "Leave a blank line between messages",
                self.sel == 1,
            ),
        ];
        if let Some((text, level)) = &self.notice {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!(" {}", crate::render::one_line(text, 200)),
                Style::new().fg(level.color()),
            ));
        }
        (lines, Some(4 + self.sel))
    }
}

impl Integrations {
    fn on_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.sel = (self.sel + self.rows.len() - 1) % self.rows.len().max(1),
            KeyCode::Down => self.sel = (self.sel + 1) % self.rows.len().max(1),
            KeyCode::Char(' ') | KeyCode::Enter => {
                let Some(row) = self.rows.get_mut(self.sel) else {
                    return;
                };
                self.notice = Some(match integrations::toggle(row, &self.folder) {
                    Ok(text) => (text, Level::Good),
                    Err(text) => (text, Level::Bad),
                });
            }
            _ => {}
        }
    }

    fn lines(&self) -> (Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(DIM);
        let mut lines = vec![
            Line::styled(
                " Other agent programs forge can hand a job to. On means the model may",
                dim,
            ),
            Line::styled(
                " ask to run one; you still approve every launch. Nothing here is run.",
                dim,
            ),
            Line::raw(""),
        ];
        let mut selected = None;
        for (i, row) in self.rows.iter().enumerate() {
            let harness = row.found.harness;
            let (mark, tail) = match (&row.found.path, row.state) {
                (_, State::Customised) => ("[~]", "customised: edited by hand, left alone".into()),
                (Some(path), _) => (
                    "[ ]",
                    crate::render::one_line(&path.display().to_string(), 120),
                ),
                (None, _) => ("[ ]", "not found".to_owned()),
            };
            let mark = if row.state == State::On { "[x]" } else { mark };
            let style = if i == self.sel {
                selected = Some(lines.len());
                Style::new().add_modifier(Modifier::REVERSED)
            } else {
                Style::new()
            };
            lines.push(Line::styled(
                format!(" {mark} {:<12} {tail}", harness.name),
                style,
            ));
            lines.push(Line::styled(
                format!("     when run, {}", harness.posture),
                dim,
            ));
        }
        if let Some((text, level)) = &self.notice {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!(" {}", crate::render::one_line(text, 200)),
                Style::new().fg(level.color()),
            ));
        }
        (lines, selected)
    }
}

/// Where to look for programs on this machine: its PATH and where installers
/// put them. The caller of `Config::open` for real use.
pub fn search_dirs() -> Vec<PathBuf> {
    forge::agents::search_path(
        std::env::var_os("PATH"),
        forge::platform::home_dir().as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A folder holding a runnable `name`.
    fn bin_with(name: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(if cfg!(windows) {
            format!("{name}.cmd")
        } else {
            name.to_owned()
        });
        std::fs::write(&file, "echo hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    fn text(config: &Config) -> String {
        let (title, lines, _) = config.view();
        let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        format!("{title}\n{}", body.join("\n"))
    }

    #[test]
    fn space_turns_a_found_program_on_and_off_and_the_file_is_the_setting() {
        let bin = bin_with("claude");
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join("agents");
        let mut config = Config::open(&[bin.path().to_owned()], &agents, home.path());
        let shown = text(&config);
        assert!(shown.contains("[ ] Claude Code"), "{shown}");
        assert!(shown.contains("not found"), "codex is not here: {shown}");

        config.on_key(press(KeyCode::Char(' ')));
        assert!(text(&config).contains("[x] Claude Code"));
        assert!(agents.join("claude.md").is_file());
        // A second screen, opened fresh, reads the same truth from disk.
        let again = Config::open(&[bin.path().to_owned()], &agents, home.path());
        assert!(text(&again).contains("[x] Claude Code"));

        config.on_key(press(KeyCode::Char(' ')));
        assert!(text(&config).contains("[ ] Claude Code"));
        assert!(!agents.join("claude.md").exists());
    }

    #[test]
    fn a_program_that_is_not_here_is_refused_with_the_reason_on_screen() {
        let empty = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join("agents");
        let mut config = Config::open(&[empty.path().to_owned()], &agents, home.path());
        config.on_key(press(KeyCode::Enter));
        let shown = text(&config);
        assert!(shown.contains("cannot be turned on"), "{shown}");
        assert!(!agents.exists(), "refusing leaves no trace");
    }

    #[test]
    fn a_hand_edited_file_shows_as_customised_and_survives_the_toggle() {
        let bin = bin_with("claude");
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        let mine = "---\ndescription: mine\nharness: claude\n---\nmy words\n";
        std::fs::write(agents.join("claude.md"), mine).unwrap();
        let mut config = Config::open(&[bin.path().to_owned()], &agents, home.path());
        assert!(text(&config).contains("customised"));
        config.on_key(press(KeyCode::Char(' ')));
        assert!(text(&config).contains("left alone"));
        assert_eq!(
            std::fs::read_to_string(agents.join("claude.md")).unwrap(),
            mine
        );
    }

    #[test]
    fn arrows_pick_a_row_wrapping_round_and_esc_closes() {
        let bin = bin_with("opencode");
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join("agents");
        let mut config = Config::open(&[bin.path().to_owned()], &agents, home.path());
        config.on_key(press(KeyCode::Up)); // from the first row to the last: OpenCode
        config.on_key(press(KeyCode::Char(' ')));
        assert!(agents.join("opencode.md").is_file());
        assert!(!agents.join("claude.md").exists());
        // Tab moves to the next section, and round again at the end.
        assert!(matches!(config.on_key(press(KeyCode::Tab)), Next::Stay));
        assert!(
            text(&config).contains("Show git branch"),
            "{}",
            text(&config)
        );
        config.on_key(press(KeyCode::Tab));
        assert!(text(&config).contains("Other agent programs"));
        assert!(matches!(config.on_key(press(KeyCode::Esc)), Next::Close));
    }

    #[test]
    fn the_second_display_toggle_is_message_spacing_off_by_default_and_saved_separately() {
        let home = tempfile::tempdir().unwrap();
        let mut config = Config::open(&[], &home.path().join("agents"), home.path());
        config.on_key(press(KeyCode::Tab));
        config.on_key(press(KeyCode::Down));
        assert!(
            text(&config).contains("[ ] Leave a blank line"),
            "{}",
            text(&config)
        );
        config.on_key(press(KeyCode::Char(' ')));
        assert!(
            text(&config).contains("[x] Leave a blank line"),
            "{}",
            text(&config)
        );
        let saved = Selection::in_dir(home.path());
        assert!(saved.message_spacing());
        assert!(saved.show_workspace(), "the other toggle is untouched");
    }

    #[test]
    fn the_display_toggle_is_on_by_default_and_the_file_is_the_setting() {
        let home = tempfile::tempdir().unwrap();
        let mut config = Config::open(&[], &home.path().join("agents"), home.path());
        config.on_key(press(KeyCode::Tab));
        assert!(
            text(&config).contains("[x] Show git branch"),
            "{}",
            text(&config)
        );
        config.on_key(press(KeyCode::Char(' ')));
        let shown = text(&config);
        assert!(
            shown.contains("[ ] Show git branch") && shown.contains("branch and directory off"),
            "{shown}"
        );
        // Another handle on the same folder reads the same truth.
        assert!(!Selection::in_dir(home.path()).show_workspace());
        config.on_key(press(KeyCode::Enter));
        assert!(Selection::in_dir(home.path()).show_workspace());
    }
}
