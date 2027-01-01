//! `/config`: the settings, in the main pane where the chat is.
//!
//! Tabs, a search line, and one row per setting with its value beside it, after
//! Claude Code's settings. It was a box over the middle of the chat. A page in
//! the pane has room to grow, and the side panel stays in sight.
//!
//! A setting belongs to a **section**, its tab. A new one is an [`Item`] in
//! [`Config::items`] and an arm in [`Config::toggle`]; nothing outside this file
//! knows what the sections are. The app forwards keys and clicks and gives a
//! place to draw in.
//!
//! No setting is kept here. The real thing (the profile files in
//! `~/.forge-agent/agents`, and `settings.json`) is read when drawing, so
//! `/config` and a text editor cannot disagree.
//!
//! Boundary 3 still holds here: turning an integration on lets the model *ask*
//! to run a program. It does not approve anything.
//!
//! NAIVE: every setting is on or off. One with several values would need a list
//! to pick from behind its row.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use forge::agents::discover;
use forge::agents::integrations::{self, Row, State};
use forge::providers::selection::Selection;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::draft::Draft;
use super::select::contains;
use super::status::Level;
use super::watch::{AMBER, DIM, FAINT, ME_BG};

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

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    Close,
}

/// One setting as its row shows it.
struct Item {
    section: Section,
    /// Which one of its section: what `toggle` is told.
    at: usize,
    name: String,
    value: &'static str,
    /// What it does, said under the list while it is picked.
    about: String,
}

/// What a click does.
#[derive(Clone, Copy)]
enum Target {
    Tab(usize),
    Row(usize),
}

pub struct Config {
    section: usize,
    /// The row picked, of those shown.
    sel: usize,
    /// What is searched for. While there is any, every tab is searched.
    search: Draft,
    /// Said after a change, until another row is picked.
    notice: Option<(String, Level)>,
    settings: Selection,
    /// The folder the profile files live in.
    folder: PathBuf,
    programs: Vec<Row>,
    /// Where everything was drawn, for the mouse.
    places: RefCell<Vec<(Rect, Target)>>,
}

impl Config {
    /// `dirs` is where to look for programs, `agents` the folder the profile
    /// files live in. Both are parameters so tests need not touch the machine.
    pub fn open(dirs: &[PathBuf], agents: &Path, forge_dir: &Path) -> Self {
        Self {
            section: 0,
            sel: 0,
            search: Draft::default(),
            notice: None,
            settings: Selection::in_dir(forge_dir),
            folder: agents.to_owned(),
            programs: integrations::rows(discover(dirs), agents),
            places: RefCell::default(),
        }
    }

    /// The rows to show: the open tab's, or every tab's that match the search.
    fn items(&self) -> Vec<Item> {
        let on = |on: bool| if on { "on" } else { "off" };
        let mut items: Vec<Item> = self
            .programs
            .iter()
            .enumerate()
            .map(|(at, row)| Item {
                section: Section::Integrations,
                at,
                name: row.found.harness.name.to_owned(),
                value: match (row.state, &row.found.path) {
                    (State::Customised, _) => "customised",
                    (State::On, _) => "on",
                    (State::Off, None) => "not found",
                    (State::Off, Some(_)) => "off",
                },
                about: format!(
                    "Another agent program that forge can hand a job to. On means that the model may ask to \
                     run it; you still approve every launch. Once started, it {}.{}",
                    row.found.harness.posture,
                    match (&row.found.path, row.state) {
                        (_, State::Customised) => " Its file was edited by hand, so it is left alone.".to_owned(),
                        (Some(path), _) => format!(" Found at {}", path.display()),
                        (None, _) => String::new(),
                    }
                ),
            })
            .collect();
        let display = [
            (
                "Branch and directory",
                self.settings.show_workspace(),
                "Show the git branch and the directory in the header.",
            ),
            (
                "Space between messages",
                self.settings.message_spacing(),
                "Leave a blank line between messages. For less than a whole line, use your terminal's own \
                 line height (kitty cell_height, Alacritty offset.y, WezTerm line_height).",
            ),
            (
                "Verbose output",
                self.settings.verbose(),
                "Show every step of the agent with all of its command and output. Off shows a few lines of \
                 each; a click on a step shows the rest.",
            ),
        ];
        items.extend(display.into_iter().enumerate().map(|(at, (name, value, about))| Item {
            section: Section::Display,
            at,
            name: name.to_owned(),
            value: on(value),
            about: about.to_owned(),
        }));
        let wanted = self.search.expanded().trim().to_lowercase();
        items.retain(|item| {
            if wanted.is_empty() {
                item.section == SECTIONS[self.section]
            } else {
                item.name.to_lowercase().contains(&wanted)
            }
        });
        items
    }

    fn toggle(&mut self) {
        let items = self.items();
        let Some(item) = items.get(self.sel) else {
            return;
        };
        let saved = match item.section {
            Section::Integrations => integrations::toggle(&mut self.programs[item.at], &self.folder),
            Section::Display => {
                let now = item.value != "on";
                let saved = match item.at {
                    0 => self.settings.set_show_workspace(now),
                    1 => self.settings.set_message_spacing(now),
                    _ => self.settings.set_verbose(now),
                };
                saved
                    .map(|()| format!("{} is {}", item.name, if now { "on" } else { "off" }))
                    .map_err(|e| e.to_string())
            }
        };
        self.notice = Some(match saved {
            Ok(text) => (text, Level::Good),
            Err(text) => (text, Level::Bad),
        });
    }

    fn pick(&mut self, down: bool) {
        let count = self.items().len().max(1);
        self.sel = (self.sel + if down { 1 } else { count - 1 }) % count;
        self.notice = None;
    }

    fn open_tab(&mut self, section: usize) {
        self.section = section % SECTIONS.len();
        self.search.clear();
        self.sel = 0;
        self.notice = None;
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        let chord = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            // Inside out, as everywhere: first the search, then the page.
            KeyCode::Esc if !self.search.is_empty() => {
                self.search.clear();
                self.sel = 0;
            }
            KeyCode::Esc => return Next::Close,
            KeyCode::Tab | KeyCode::Right => self.open_tab(self.section + 1),
            KeyCode::BackTab | KeyCode::Left => self.open_tab(self.section + SECTIONS.len() - 1),
            KeyCode::Up => self.pick(false),
            KeyCode::Down => self.pick(true),
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle(),
            KeyCode::Char(c) if !chord => {
                self.search.push(c);
                self.sel = 0;
                self.notice = None;
            }
            KeyCode::Backspace => {
                self.search.pop();
                self.sel = 0;
                self.notice = None;
            }
            _ => {}
        }
        Next::Stay
    }

    pub fn on_wheel(&mut self, up: bool) {
        self.pick(!up);
    }

    pub fn on_click(&mut self, at: (u16, u16)) {
        let hit = self.places.borrow().iter().find(|(r, _)| contains(*r, at)).map(|p| p.1);
        match hit {
            Some(Target::Tab(section)) => self.open_tab(section),
            Some(Target::Row(row)) => {
                self.sel = row;
                self.toggle();
            }
            None => {}
        }
    }

    pub fn clickable(&self) -> Vec<Rect> {
        self.places.borrow().iter().map(|p| p.0).collect()
    }

    /// `waiting`: the agent has a question open, which this page covers.
    pub fn draw(&self, frame: &mut Frame, area: Rect, waiting: bool) {
        let mut places = Vec::new();
        frame.render_widget(Clear, area);
        // Blank lines are the first to go on a short screen.
        let gap = u16::from(area.height >= 14);
        let [rule, tabs, _, search, _, body, hint] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(gap),
            Constraint::Length(1),
            Constraint::Length(gap),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        let dim = Style::new().fg(DIM);
        let line = "─".repeat(rule.width as usize);
        frame.render_widget(Paragraph::new(Line::styled(line, Style::new().fg(FAINT))), rule);

        let searching = !self.search.is_empty();
        let mut x = tabs.x + 1;
        for (i, section) in SECTIONS.iter().enumerate() {
            let title = format!(" {} ", section.title());
            let place = Rect { x, width: title.chars().count() as u16, ..tabs }.intersection(tabs);
            let style = if i == self.section && !searching {
                Style::new().bg(AMBER).fg(super::status::INK).add_modifier(Modifier::BOLD)
            } else {
                dim
            };
            frame.render_widget(Paragraph::new(Span::styled(title, style)), place);
            x = place.x + place.width + 1;
            places.push((place, Target::Tab(i)));
        }

        let sign = Span::styled(" ⌕ ", Style::new().fg(AMBER));
        let typed = if searching {
            let room = (search.width as usize).saturating_sub(4).max(1);
            self.search.lines(room, 1, Style::new(), sign).remove(0)
        } else {
            // The cursor stands on the hint's first letter.
            let cursor = Style::new().add_modifier(Modifier::REVERSED);
            Line::from(vec![sign, Span::styled("S", cursor), Span::styled("earch settings…", dim)])
        };
        frame.render_widget(Paragraph::new(typed), search);

        let items = self.items();
        let sel = self.sel.min(items.len().saturating_sub(1));
        let room = (body.width as usize).saturating_sub(4).max(1);
        let (about, style) = match (&self.notice, items.get(sel)) {
            (Some((text, level)), _) => (text.as_str(), Style::new().fg(level.color())),
            (None, Some(item)) => (item.about.as_str(), dim),
            (None, None) => ("No setting has that in its name.", dim),
        };
        let about = super::ask::wrap(&crate::render::one_line(about, 600), room);
        // The list keeps the picked row in sight above what is said about it.
        let rows = (body.height as usize).saturating_sub(about.len() + 1).clamp(1, items.len().max(1));
        let skip = (sel + 1).saturating_sub(rows);
        let names = items.iter().map(|i| i.name.chars().count()).max().unwrap_or(0) + 4;
        let names = names.max(28).min((body.width as usize * 2 / 3).max(1));
        let mut lines = Vec::new();
        for (n, item) in items.iter().enumerate().skip(skip).take(rows) {
            let picked = n == sel;
            let name: String = item.name.chars().take(names - 1).collect();
            let value = match item.value {
                "on" => Style::new(),
                _ => dim,
            };
            let mut spans = vec![
                Span::styled(if picked { " ❯ " } else { "   " }, Style::new().fg(AMBER)),
                Span::raw(format!("{name:<names$}")),
                Span::styled(item.value, value),
            ];
            if searching {
                spans.push(Span::styled(format!("   {}", item.section.title()), Style::new().fg(FAINT)));
            }
            let mut line = Line::from(spans);
            if picked {
                line = line.patch_style(Style::new().bg(ME_BG).add_modifier(Modifier::BOLD));
            }
            let place = Rect { y: body.y + lines.len() as u16, height: 1, ..body }.intersection(body);
            if place.height > 0 {
                if picked {
                    frame.buffer_mut().set_style(place, Style::new().bg(ME_BG));
                }
                places.push((place, Target::Row(n)));
            }
            lines.push(line);
        }
        if !items.is_empty() {
            lines.push(Line::raw(""));
        }
        lines.extend(about.into_iter().map(|l| Line::styled(format!("   {l}"), style)));
        frame.render_widget(Paragraph::new(lines), body);

        let hints = if waiting {
            Line::styled(" The agent is waiting for your answer · Esc goes back to it", Style::new().fg(AMBER))
        } else {
            let esc = if searching { "Esc clear search" } else { "Esc go back" };
            Line::styled(format!(" ↑↓ pick · Space change · Tab switch tabs · {esc}"), dim)
        };
        frame.render_widget(Paragraph::new(hints), hint);
        *self.places.borrow_mut() = places;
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
        sized(config, 100, 30)
    }

    fn sized(config: &Config, width: u16, height: u16) -> String {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| config.draw(f, f.area(), false)).unwrap();
        crate::tui::text(terminal.backend().buffer())
    }

    /// The value shown beside a setting.
    fn value(config: &Config, name: &str) -> String {
        let shown = text(config);
        let line = shown.lines().find(|l| l.contains(name)).unwrap_or_else(|| panic!("{name}: {shown}"));
        line.split(name).nth(1).unwrap().trim().to_owned()
    }

    #[test]
    fn space_turns_a_found_program_on_and_off_and_the_file_is_the_setting() {
        let bin = bin_with("claude");
        let home = tempfile::tempdir().unwrap();
        let agents = home.path().join("agents");
        let mut config = Config::open(&[bin.path().to_owned()], &agents, home.path());
        assert_eq!(value(&config, "Claude Code"), "off");
        assert_eq!(value(&config, "Codex"), "not found");

        config.on_key(press(KeyCode::Char(' ')));
        assert_eq!(value(&config, "Claude Code"), "on");
        assert!(agents.join("claude.md").is_file());
        // A second screen, opened fresh, reads the same truth from disk.
        let again = Config::open(&[bin.path().to_owned()], &agents, home.path());
        assert_eq!(value(&again, "Claude Code"), "on");

        config.on_key(press(KeyCode::Char(' ')));
        assert_eq!(value(&config, "Claude Code"), "off");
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
            text(&config).contains("Branch and directory"),
            "{}",
            text(&config)
        );
        config.on_key(press(KeyCode::Tab));
        assert!(text(&config).contains("Another agent program"));
        assert!(matches!(config.on_key(press(KeyCode::Esc)), Next::Close));
    }

    #[test]
    fn each_display_setting_is_saved_by_itself_and_the_file_is_the_setting() {
        let home = tempfile::tempdir().unwrap();
        let mut config = Config::open(&[], &home.path().join("agents"), home.path());
        let saved = || {
            let s = Selection::in_dir(home.path());
            (s.show_workspace(), s.message_spacing(), s.verbose())
        };
        config.on_key(press(KeyCode::Tab));
        assert_eq!(saved(), (true, true, true), "all on to begin with");
        assert_eq!(value(&config, "Branch and directory"), "on");
        config.on_key(press(KeyCode::Char(' ')));
        assert_eq!(value(&config, "Branch and directory"), "off");
        assert!(text(&config).contains("Branch and directory is off"));
        config.on_key(press(KeyCode::Down));
        config.on_key(press(KeyCode::Enter));
        assert_eq!(value(&config, "Space between messages"), "off");
        config.on_key(press(KeyCode::Down));
        config.on_key(press(KeyCode::Enter));
        assert_eq!(value(&config, "Verbose output"), "off");
        assert_eq!(saved(), (false, false, false));
    }

    #[test]
    fn typing_searches_every_tab_and_esc_goes_back_one_step_at_a_time() {
        let home = tempfile::tempdir().unwrap();
        let mut config = Config::open(&[], &home.path().join("agents"), home.path());
        for c in "VERB".chars() {
            config.on_key(press(KeyCode::Char(c)));
        }
        let shown = text(&config);
        println!("{shown}");
        assert!(shown.contains("⌕ VERB") && !shown.contains("Claude Code"), "{shown}");
        config.on_key(press(KeyCode::Enter));
        assert!(!Selection::in_dir(home.path()).verbose(), "from the other tab");
        config.on_key(press(KeyCode::Char('x')));
        assert!(text(&config).contains("No setting has that"));
        config.on_key(press(KeyCode::Enter));
        assert_eq!(config.on_key(press(KeyCode::Esc)), Next::Stay);
        assert!(text(&config).contains("Search settings…") && text(&config).contains("Claude Code"));
        assert_eq!(config.on_key(press(KeyCode::Esc)), Next::Close);
    }

    #[test]
    fn a_click_opens_a_tab_and_changes_a_setting() {
        let home = tempfile::tempdir().unwrap();
        let mut config = Config::open(&[], &home.path().join("agents"), home.path());
        let find = |config: &Config, what: &str| {
            let shown = text(config);
            let (y, line) = shown.lines().enumerate().find(|(_, l)| l.contains(what)).unwrap();
            (line[..line.find(what).unwrap()].chars().count() as u16, y as u16)
        };
        config.on_click(find(&config, "Display"));
        config.on_click(find(&config, "Verbose output"));
        assert!(!Selection::in_dir(home.path()).verbose());
        config.on_click((50, 29));
        assert!(!Selection::in_dir(home.path()).verbose(), "beside everything");
    }

    #[test]
    fn a_small_pane_keeps_the_picked_row_in_sight() {
        let home = tempfile::tempdir().unwrap();
        let mut config = Config::open(&[], &home.path().join("agents"), home.path());
        config.on_key(press(KeyCode::Tab));
        config.on_key(press(KeyCode::Up));
        for (width, height) in [(40, 12), (60, 9), (30, 10)] {
            let shown = sized(&config, width, height);
            assert!(shown.contains("❯ Verbose"), "{width}x{height}\n{shown}");
        }
        for (width, height) in [(1, 1), (4, 3), (200, 2)] {
            sized(&config, width, height);
        }
    }
}
