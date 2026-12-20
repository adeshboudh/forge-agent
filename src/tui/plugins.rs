//! `/plugins`: see what is installed under `~/.forge-agent/plugins/` and switch
//! a plugin on or off, from the keyboard. Claude Code's `/plugin` screen is the
//! model (list, then a detail page with actions); this is the first slice of it.
//!
//! NAIVE: list, detail, on/off, uninstall, and install from a folder on this
//! machine. No download, no git, no marketplace, no update. Marketplaces exist
//! online; each is a way to get a folder, which can sit in front of this later.
//! The path is typed: pasting is not wired into overlays (Ctrl+V reads the
//! clipboard into the input line only), so a terminal's own paste arrives as
//! keys, which works.
//!
//! Uninstall is two presses of `u` in a row (any other key cancels). That is a
//! guard against a slip, not against a person who means it: there is no trash.
//!
//! The screen holds no state of its own about what is on: `d` writes the user's
//! `plugins.json` (plugins.rs) and the rows are read again from disk, so what is
//! shown is what the next session will load. A session that is already running
//! keeps the skill list it started with (it is part of the cached prompt), which
//! the screen says.

use std::path::{Path, PathBuf};

use forge::plugins::{self, Plugin};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::status::Level;

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    Close,
}

pub struct Plugins {
    home: PathBuf,
    rows: Vec<Row>,
    sel: usize,
    /// The detail page of the picked plugin.
    detail: bool,
    /// The plugin `u` was pressed on once. Any other key drops it, so deleting
    /// takes two presses in a row on the same row.
    pending: Option<String>,
    mode: Mode,
    notice: Option<(String, Level)>,
}

/// What the keys mean right now.
enum Mode {
    List,
    /// Typing a folder path to install from.
    Prompt(String),
    /// The folder was read and nothing copied; Enter copies it.
    Confirm {
        typed: String,
        preview: plugins::Preview,
        path: PathBuf,
        name: Option<String>,
    },
}

struct Row {
    plugin: Plugin,
    skills: Vec<String>,
}

impl Plugins {
    /// `home` is the person's home folder. A parameter so tests need not touch the machine.
    pub fn open(home: &Path) -> Self {
        Self {
            home: home.to_owned(),
            rows: load(home),
            sel: 0,
            detail: false,
            pending: None,
            mode: Mode::List,
            notice: None,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        match &self.mode {
            Mode::Prompt(_) => return self.on_prompt_key(key),
            Mode::Confirm { .. } => return self.on_confirm_key(key),
            Mode::List => {}
        }
        let pending = self.pending.take();
        // A notice is about the plugin it was made on; moving on drops it.
        if !matches!(key.code, KeyCode::Char('d' | 'u')) {
            self.notice = None;
        }
        match key.code {
            KeyCode::Esc if self.detail => self.detail = false,
            KeyCode::Esc => return Next::Close,
            KeyCode::Char('i') if !self.detail => self.mode = Mode::Prompt(String::new()),
            _ if self.rows.is_empty() => {}
            KeyCode::Up if !self.detail => self.sel = (self.sel + self.rows.len() - 1) % self.rows.len(),
            KeyCode::Down if !self.detail => self.sel = (self.sel + 1) % self.rows.len(),
            KeyCode::Enter if !self.detail => self.detail = true,
            KeyCode::Char('d') => self.toggle(),
            KeyCode::Char('u') => self.uninstall(pending),
            _ => {}
        }
        Next::Stay
    }

    fn on_prompt_key(&mut self, key: KeyEvent) -> Next {
        let Mode::Prompt(text) = &mut self.mode else {
            return Next::Stay;
        };
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::List;
                self.notice = None;
            }
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) if !c.is_control() => text.push(c),
            KeyCode::Enter if !text.trim().is_empty() => {
                let typed = text.clone();
                let (path, name) = parse_target(&typed, &self.home);
                match plugins::preview(&self.home, &path, name.as_deref()) {
                    Ok(preview) => {
                        self.notice = None;
                        self.mode = Mode::Confirm { typed, preview, path, name };
                    }
                    // Stay in the prompt with the text, so a typo is fixed, not retyped.
                    Err(why) => self.notice = Some((why, Level::Bad)),
                }
            }
            _ => {}
        }
        Next::Stay
    }

    fn on_confirm_key(&mut self, key: KeyEvent) -> Next {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::List;
                self.notice = None;
            }
            KeyCode::Enter => {
                let Mode::Confirm { typed, path, name, .. } =
                    std::mem::replace(&mut self.mode, Mode::List)
                else {
                    return Next::Stay;
                };
                match plugins::install(&self.home, &path, name.as_deref()) {
                    Ok(done) => {
                        self.rows = load(&self.home);
                        self.sel = self
                            .rows
                            .iter()
                            .position(|r| r.plugin.name == done.name)
                            .unwrap_or(0);
                        self.detail = false;
                        let mut said = format!(
                            "Installed {} ({}). It is on; a new session picks it up.",
                            done.name,
                            skill_count(done.skills.len())
                        );
                        if !done.ignored.is_empty() {
                            said.push_str(&format!("\nNot loaded: {}.", done.ignored.join(", ")));
                        }
                        self.notice = Some((said, Level::Good));
                    }
                    Err(why) => {
                        // Back to the prompt with the same text.
                        self.mode = Mode::Prompt(typed);
                        self.notice = Some((why, Level::Bad));
                    }
                }
            }
            _ => {}
        }
        Next::Stay
    }

    /// First press asks, second (on the same plugin, nothing in between) deletes.
    fn uninstall(&mut self, pending: Option<String>) {
        let row = &self.rows[self.sel];
        let name = row.plugin.name.clone();
        if pending.as_deref() != Some(name.as_str()) {
            self.notice = Some((
                format!(
                    "Delete {name} ({}) from disk? It cannot be undone.\nPress u again to delete it. Any other key cancels.",
                    skill_count(row.skills.len())
                ),
                Level::Bad,
            ));
            self.pending = Some(name);
            return;
        }
        self.notice = Some(match plugins::uninstall(&self.home, &name) {
            Ok(()) => (
                format!("Uninstalled {name}. A session already running may still list its skills."),
                Level::Good,
            ),
            Err(why) => (why, Level::Bad),
        });
        self.rows = load(&self.home);
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        self.detail = false;
    }

    fn toggle(&mut self) {
        let plugin = &self.rows[self.sel].plugin;
        let (name, now_on) = (plugin.name.clone(), !plugin.enabled);
        self.notice = Some(match plugins::set_enabled(&self.home, &name, now_on) {
            Ok(()) => (
                format!(
                    "{name} is {}. A new session picks it up; this one keeps the skills it started with.",
                    if now_on { "on" } else { "off" }
                ),
                Level::Good,
            ),
            Err(why) => (why, Level::Bad),
        });
        // Read from disk again: what is shown is what was saved.
        self.rows = load(&self.home);
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
    }

    /// Title, lines, and which line to keep on screen: what `draw_overlay` takes.
    pub fn view(&self) -> (String, Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(DIM);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut selected = None;
        if let Mode::Prompt(text) = &self.mode {
            lines.push(Line::raw(" Install a plugin from a folder on this machine."));
            lines.push(Line::styled(
                " Type its path. ~ is your home. Add \" as some-name\" to name it.",
                dim,
            ));
            lines.push(Line::raw(""));
            // The end of the path is what is being typed, so keep that visible.
            let room = 92;
            let n = text.chars().count();
            let shown: String = text.chars().skip(n.saturating_sub(room)).collect();
            lines.push(Line::from(vec![
                Span::styled(" › ", Style::new().fg(AMBER)),
                Span::raw(shown),
                Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
            ]));
        } else if let Mode::Confirm { preview, path, .. } = &self.mode {
            self.confirm_lines(&mut lines, preview, path);
        } else if self.rows.is_empty() {
            lines.push(Line::styled(
                format!(
                    " No plugins in ~/{}. Press i to install one from a folder.",
                    plugins::DIR
                ),
                dim,
            ));
        } else if self.detail {
            self.detail_lines(&mut lines);
        } else {
            for (i, row) in self.rows.iter().enumerate() {
                if i == self.sel {
                    selected = Some(i);
                }
                lines.push(self.row_line(i, row));
            }
        }
        if let Some((text, level)) = &self.notice {
            lines.push(Line::raw(""));
            let colour = match level {
                Level::Bad => Color::Rgb(0xe0, 0x6c, 0x5a),
                _ => Color::Rgb(0x8f, 0xbf, 0x7f),
            };
            for part in text.split('\n') {
                lines.push(Line::styled(
                    format!(" {}", crate::render::one_line(part, 200)),
                    Style::new().fg(colour),
                ));
            }
        }
        let keys = if matches!(self.mode, Mode::Prompt(_)) {
            "Enter look at it · Esc back"
        } else if matches!(self.mode, Mode::Confirm { .. }) {
            "Enter install · Esc cancel"
        } else if self.detail {
            "d on/off · u uninstall · Esc back"
        } else {
            "↑↓ pick · Enter details · d on/off · u uninstall · i install · Esc close"
        };
        (format!(" plugins · {keys} "), lines, selected)
    }

    fn confirm_lines(&self, lines: &mut Vec<Line<'static>>, p: &plugins::Preview, path: &Path) {
        let dim = Style::new().fg(DIM);
        lines.push(Line::styled(
            format!(" Install {}?", p.name),
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::styled(
            format!(" From {}", crate::render::one_line(&path.display().to_string(), 88)),
            dim,
        ));
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!(" {}", skill_count(p.skills.len())), dim));
        for skill in p.skills.iter().take(8) {
            lines.push(Line::raw(format!("   {}", crate::render::one_line(skill, 90))));
        }
        if p.skills.len() > 8 {
            lines.push(Line::styled(format!("   and {} more", p.skills.len() - 8), dim));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!(" {} files, {} KB copied; nothing in it is run.", p.files, p.bytes.div_ceil(1024)),
            dim,
        ));
        if !p.ignored.is_empty() {
            lines.push(Line::styled(
                format!(" Not loaded: {} (they run programs).", p.ignored.join(", ")),
                Style::new().fg(Color::Rgb(0xe0, 0xb0, 0x5a)),
            ));
        }
        for left_out in p.skipped.iter().take(3) {
            lines.push(Line::styled(
                format!(" Left out: {}", crate::render::one_line(left_out, 85)),
                dim,
            ));
        }
        if p.skipped.len() > 3 {
            lines.push(Line::styled(format!(" Left out: {} more", p.skipped.len() - 3), dim));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            " Its skills are instructions your model will follow. Read them before you install.",
            Style::new().fg(Color::Rgb(0xe0, 0x6c, 0x5a)),
        ));
    }

    fn row_line(&self, i: usize, row: &Row) -> Line<'static> {
        let p = &row.plugin;
        let style = if i == self.sel {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        let count = skill_count(row.skills.len());
        let mut text = format!(
            " {:<16} {:<8} {count:<9} {}",
            p.name,
            p.version.as_deref().unwrap_or("-"),
            if p.enabled { "on" } else { "off" },
        );
        if !p.ignored.is_empty() {
            text.push_str(&format!("  · {} not loaded", p.ignored.join(", ")));
        }
        Line::styled(text, style)
    }

    fn detail_lines(&self, lines: &mut Vec<Line<'static>>) {
        let dim = Style::new().fg(DIM);
        let Row { plugin, skills } = &self.rows[self.sel];
        let field = |label: &str, value: String| {
            Line::from(vec![
                Span::styled(format!(" {label:<9}"), dim),
                Span::raw(value),
            ])
        };
        lines.push(Line::styled(
            format!(" {}", plugin.name),
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
        ));
        lines.push(field("Status", if plugin.enabled { "on" } else { "off" }.into()));
        lines.push(field("Version", plugin.version.clone().unwrap_or_else(|| "-".into())));
        lines.push(field("Folder", plugin.root.display().to_string()));
        lines.push(Line::raw(""));
        lines.push(Line::raw(format!(" {}", plugin.description)));
        lines.push(Line::raw(""));
        lines.push(Line::styled(" Skills", dim));
        for skill in skills {
            lines.push(Line::raw(format!("   {skill}")));
        }
        if !plugin.ignored.is_empty() {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!(
                    " Not loaded: {}. Forge loads skills only; these run programs.",
                    plugin.ignored.join(", ")
                ),
                Style::new().fg(Color::Rgb(0xe0, 0xb0, 0x5a)),
            ));
        }
    }
}

/// `~/x` is the person's home; `... as name` gives the plugin a name. A relative
/// path means relative to where forge was started.
fn parse_target(typed: &str, home: &Path) -> (PathBuf, Option<String>) {
    let typed = typed.trim();
    let (path, name) = match typed.rsplit_once(" as ") {
        Some((path, name)) => (path.trim(), Some(name.trim().to_owned())),
        None => (typed, None),
    };
    let path = if path == "~" {
        home.to_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        let p = PathBuf::from(path);
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir().unwrap_or_default().join(p)
        }
    };
    (path, name)
}

fn skill_count(n: usize) -> String {
    format!("{n} skill{}", if n == 1 { "" } else { "s" })
}

fn load(home: &Path) -> Vec<Row> {
    plugins::scan(home)
        .into_iter()
        .map(|plugin| Row {
            skills: plugins::skills_of(&plugin)
                .into_iter()
                .map(|s| s.name)
                .collect(),
            plugin,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn install(home: &std::path::Path, name: &str, manifest: &str, skills: &[&str]) {
        let root = home.join(forge::plugins::DIR).join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("plugin.json"), manifest).unwrap();
        for skill in skills {
            let dir = root.join("skills").join(skill);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), "---\ndescription: d\n---\nbody\n").unwrap();
        }
    }

    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        install(
            home.path(),
            "acme",
            r#"{"description":"Acme tools","version":"1.2.0"}"#,
            &["go", "stop"],
        );
        install(
            home.path(),
            "beta",
            r#"{"description":"Beta","hooks":{}}"#,
            &["run"],
        );
        home
    }

    fn text(screen: &Plugins) -> String {
        let (title, lines, _) = screen.view();
        let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        format!("{title}\n{}", body.join("\n"))
    }

    #[test]
    fn the_list_says_what_each_plugin_is_and_what_forge_will_not_load() {
        let home = home();
        let screen = Plugins::open(home.path());
        let shown = text(&screen);
        assert!(shown.contains("acme"), "{shown}");
        assert!(shown.contains("1.2.0"), "{shown}");
        assert!(shown.contains("2 skills"), "{shown}");
        assert!(shown.contains("1 skill"), "{shown}");
        assert!(shown.contains("on"), "{shown}");
        // beta ships hooks: said on its row, so installing never looks like more than it does.
        let beta = shown.lines().find(|l| l.contains("beta")).unwrap();
        assert!(beta.contains("hooks not loaded"), "{beta}");
        let acme = shown.lines().find(|l| l.contains("acme")).unwrap();
        assert!(!acme.contains("not loaded"), "{acme}");
    }

    #[test]
    fn up_and_down_wrap_and_the_screen_says_which_row_is_picked() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        let picked = |s: &Plugins| s.view().2;
        let first = picked(&screen);
        screen.on_key(press(KeyCode::Down));
        assert_ne!(picked(&screen), first);
        screen.on_key(press(KeyCode::Down));
        assert_eq!(picked(&screen), first, "two plugins: down twice wraps");
        screen.on_key(press(KeyCode::Up));
        assert_ne!(picked(&screen), first);
    }

    #[test]
    fn enter_opens_the_detail_and_esc_goes_back_before_it_closes() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        assert_eq!(screen.on_key(press(KeyCode::Enter)), Next::Stay);
        let shown = text(&screen);
        assert!(shown.contains("Acme tools"), "{shown}");
        assert!(shown.contains("acme:go"), "{shown}");
        assert!(shown.contains("acme:stop"), "{shown}");
        assert!(shown.contains(&home.path().display().to_string()), "{shown}");
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Stay);
        assert!(text(&screen).contains("beta"), "back on the list");
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Close);
    }

    #[test]
    fn d_switches_a_plugin_off_and_on_and_the_file_is_the_setting() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('d')));
        let acme = text(&screen);
        let acme = acme.lines().find(|l| l.contains("acme")).unwrap().to_owned();
        assert!(acme.contains("off"), "{acme}");
        assert!(
            forge::plugins::disabled(home.path()).contains("acme"),
            "written to the user's file, not kept in memory"
        );
        // Said once, because the running session's skill list does not change.
        let shown = text(&screen);
        assert!(shown.contains("new session"), "{shown}");
        screen.on_key(press(KeyCode::Char('d')));
        assert!(forge::plugins::disabled(home.path()).is_empty());
        let on = text(&screen);
        assert!(on.lines().find(|l| l.contains("acme")).unwrap().contains("on"), "{on}");
    }

    #[test]
    fn a_settings_file_that_cannot_be_read_is_said_and_nothing_is_changed() {
        let home = home();
        std::fs::write(home.path().join(".forge-agent/plugins.json"), "oops").unwrap();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('d')));
        let shown = text(&screen);
        assert!(shown.contains("plugins.json"), "{shown}");
        assert_eq!(
            std::fs::read_to_string(home.path().join(".forge-agent/plugins.json")).unwrap(),
            "oops"
        );
        let acme = shown.lines().find(|l| l.contains("acme")).unwrap();
        assert!(!acme.contains("off"), "{acme}");
    }

    #[test]
    fn the_on_off_column_lines_up_whatever_the_skill_count() {
        let home = home();
        let screen = Plugins::open(home.path());
        let shown = text(&screen);
        let col = |name: &str| {
            let line = shown.lines().find(|l| l.contains(name)).unwrap();
            line.rfind(" on").unwrap()
        };
        assert_eq!(col("acme"), col("beta"), "{shown}");
    }

    #[test]
    fn a_notice_about_one_plugin_is_gone_once_you_look_at_another() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('d')));
        assert!(text(&screen).contains("acme is off"));
        screen.on_key(press(KeyCode::Down));
        assert!(!text(&screen).contains("acme is off"), "{}", text(&screen));
        screen.on_key(press(KeyCode::Char('d')));
        screen.on_key(press(KeyCode::Enter));
        assert!(!text(&screen).contains("is off."), "the detail page opens clean");
    }

    fn folder(home: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
        home.path().join(forge::plugins::DIR).join(name)
    }

    #[test]
    fn u_asks_first_and_a_second_u_deletes_the_folder() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('u')));
        assert!(folder(&home, "acme").is_dir(), "the first u deletes nothing");
        let shown = text(&screen);
        assert!(shown.contains("Press u again"), "{shown}");
        assert!(shown.contains("acme"), "it says which one: {shown}");
        screen.on_key(press(KeyCode::Char('u')));
        assert!(!folder(&home, "acme").exists());
        assert!(folder(&home, "beta").is_dir());
        let shown = text(&screen);
        assert!(shown.contains("Uninstalled acme"), "{shown}");
        assert!(
            !shown.lines().any(|l| l.trim_start().starts_with("acme")),
            "gone from the list: {shown}"
        );
    }

    /// The box is 100 columns; a longer line is cut at its edge, so the part of
    /// the warning that says "cannot be undone" would be lost.
    #[test]
    fn every_line_of_the_confirmation_fits_inside_the_box() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('u')));
        let shown = text(&screen);
        for line in shown.lines().skip(1) {
            assert!(line.chars().count() <= 98, "{} cols: {line}", line.chars().count());
        }
        assert!(shown.contains("cannot be undone"), "{shown}");
    }

    #[test]
    fn any_other_key_between_the_two_presses_cancels_it() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('u')));
        screen.on_key(press(KeyCode::Down));
        // This u is a first one again, on beta.
        screen.on_key(press(KeyCode::Char('u')));
        assert!(folder(&home, "acme").is_dir() && folder(&home, "beta").is_dir());
        assert!(text(&screen).contains("beta"), "{}", text(&screen));
        assert!(text(&screen).contains("Press u again"));
        // And d is not a yes.
        screen.on_key(press(KeyCode::Char('d')));
        screen.on_key(press(KeyCode::Char('u')));
        assert!(folder(&home, "beta").is_dir());
    }

    #[test]
    fn uninstalling_from_the_detail_page_goes_back_to_the_list() {
        let home = home();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Enter));
        screen.on_key(press(KeyCode::Char('u')));
        screen.on_key(press(KeyCode::Char('u')));
        assert!(!folder(&home, "acme").exists());
        let shown = text(&screen);
        assert!(shown.contains("beta") && !shown.contains("Skills\n"), "{shown}");
    }

    #[test]
    fn removing_the_last_plugin_leaves_the_empty_screen_and_u_does_nothing_there() {
        let home = tempfile::tempdir().unwrap();
        install(home.path(), "solo", "{}", &["go"]);
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('u')));
        screen.on_key(press(KeyCode::Char('u')));
        assert!(text(&screen).contains(".forge-agent/plugins"), "{}", text(&screen));
        screen.on_key(press(KeyCode::Char('u')));
        screen.on_key(press(KeyCode::Char('u')));
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Close);
    }

    // Install from a folder on this machine: `i`, type a path, Enter to look,
    // Enter again to copy.

    fn type_text(screen: &mut Plugins, text: &str) {
        for c in text.chars() {
            screen.on_key(press(KeyCode::Char(c)));
        }
    }

    /// `<dir>/<name>/skills/<skill>/SKILL.md`, plus a hooks folder if asked.
    fn source(dir: &std::path::Path, name: &str, skills: &[&str], hooks: bool) -> std::path::PathBuf {
        let root = dir.join(name);
        for skill in skills {
            let d = root.join("skills").join(skill);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("SKILL.md"), "---\ndescription: d\n---\nbody\n").unwrap();
        }
        if hooks {
            std::fs::create_dir_all(root.join("hooks")).unwrap();
        }
        root
    }

    #[test]
    fn i_opens_a_path_prompt_even_with_no_plugins_and_letters_go_into_it() {
        let home = tempfile::tempdir().unwrap();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        // d, u and i are keys on the list; here they are letters of a path.
        type_text(&mut screen, "/dui");
        let shown = text(&screen);
        assert!(shown.contains("/dui"), "{shown}");
        assert!(!home.path().join(".forge-agent/plugins.json").exists());
        screen.on_key(press(KeyCode::Backspace));
        assert!(text(&screen).contains("/du") && !text(&screen).contains("/dui"));
        // Esc leaves the prompt, not the screen.
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Stay);
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Close);
    }

    #[test]
    fn a_path_is_looked_at_first_and_only_a_second_enter_copies_it() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let src = source(other.path(), "acme", &["go", "stop"], true);
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &src.display().to_string());
        screen.on_key(press(KeyCode::Enter));
        let shown = text(&screen);
        assert!(shown.contains("Install acme"), "{shown}");
        assert!(shown.contains("acme:go") && shown.contains("acme:stop"), "{shown}");
        assert!(shown.contains("hooks"), "what will not load is named: {shown}");
        assert!(shown.contains("instructions your model will follow"), "{shown}");
        assert!(!home.path().join(forge::plugins::DIR).join("acme").exists());

        screen.on_key(press(KeyCode::Enter));
        assert!(home.path().join(forge::plugins::DIR).join("acme/skills/go/SKILL.md").exists());
        let shown = text(&screen);
        assert!(shown.contains("Installed acme"), "{shown}");
        assert!(shown.lines().any(|l| l.trim_start().starts_with("acme") && l.contains("2 skills")), "{shown}");
    }

    #[test]
    fn esc_at_the_confirmation_installs_nothing() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let src = source(other.path(), "acme", &["go"], false);
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &src.display().to_string());
        screen.on_key(press(KeyCode::Enter));
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Stay);
        assert!(!home.path().join(forge::plugins::DIR).join("acme").exists());
        assert!(!text(&screen).contains("Install acme"));
    }

    #[test]
    fn a_path_that_cannot_be_installed_says_why_and_keeps_what_was_typed() {
        let home = tempfile::tempdir().unwrap();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, "/no/such/folder");
        screen.on_key(press(KeyCode::Enter));
        let shown = text(&screen);
        assert!(shown.contains("cannot read"), "{shown}");
        assert!(shown.contains("/no/such/folder"), "the text is still there to fix: {shown}");
    }

    #[test]
    fn as_gives_a_folder_a_name_it_could_not_have_and_tilde_means_home() {
        let home = tempfile::tempdir().unwrap();
        // Inside the fake home, so ~/clones/My.Plugin finds it.
        let src = source(&home.path().join("clones"), "My.Plugin", &["go"], false);
        assert!(src.is_dir());
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, "~/clones/My.Plugin");
        screen.on_key(press(KeyCode::Enter));
        assert!(text(&screen).contains("name"), "the name is refused: {}", text(&screen));
        type_text(&mut screen, " as my-plugin");
        screen.on_key(press(KeyCode::Enter));
        assert!(text(&screen).contains("Install my-plugin"), "{}", text(&screen));
        screen.on_key(press(KeyCode::Enter));
        assert!(home.path().join(forge::plugins::DIR).join("my-plugin").is_dir());
    }

    #[test]
    fn the_prompt_and_the_confirmation_fit_inside_the_box() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let names: Vec<String> = (0..12).map(|i| format!("a-skill-with-a-long-name-{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let src = source(other.path(), "acme", &refs, true);
        std::fs::write(src.join(".npmrc"), "x").unwrap();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &"x".repeat(150));
        for line in text(&screen).lines().skip(1) {
            assert!(line.chars().count() <= 98, "prompt {} cols: {line}", line.chars().count());
        }
        for _ in 0..150 {
            screen.on_key(press(KeyCode::Backspace));
        }
        type_text(&mut screen, &src.display().to_string());
        screen.on_key(press(KeyCode::Enter));
        let shown = text(&screen);
        assert!(shown.contains("Install acme"), "{shown}");
        for line in shown.lines().skip(1) {
            assert!(line.chars().count() <= 98, "confirm {} cols: {line}", line.chars().count());
        }
    }

    #[test]
    fn installing_a_name_that_is_taken_says_so_and_changes_nothing() {
        let home = home();
        let other = tempfile::tempdir().unwrap();
        let src = source(other.path(), "acme", &["new"], false);
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &src.display().to_string());
        screen.on_key(press(KeyCode::Enter));
        assert!(text(&screen).contains("already installed"), "{}", text(&screen));
        assert!(!home.path().join(forge::plugins::DIR).join("acme/skills/new").exists());
    }

    #[test]
    fn a_disabled_plugin_still_shows_its_skills_in_the_detail() {
        let home = home();
        forge::plugins::set_enabled(home.path(), "acme", false).unwrap();
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Enter));
        let shown = text(&screen);
        assert!(shown.contains("acme:go") && shown.contains("off"), "{shown}");
    }

    #[test]
    fn with_no_plugins_it_says_where_to_put_one_and_keys_do_nothing_but_close() {
        let home = tempfile::tempdir().unwrap();
        let mut screen = Plugins::open(home.path());
        let shown = text(&screen);
        assert!(shown.contains(".forge-agent/plugins"), "{shown}");
        for code in [KeyCode::Enter, KeyCode::Char('d'), KeyCode::Down, KeyCode::Up] {
            assert_eq!(screen.on_key(press(code)), Next::Stay);
        }
        assert!(!home.path().join(".forge-agent/plugins.json").exists());
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Close);
    }
}
