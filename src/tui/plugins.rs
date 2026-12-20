//! `/plugins`: see what is installed under `~/.forge-agent/plugins/` and switch
//! a plugin on or off, from the keyboard. Claude Code's `/plugin` screen is the
//! model (list, then a detail page with actions); this is the first slice of it.
//!
//! NAIVE: list, detail and on/off only. No install, uninstall or update: forge
//! has no marketplace, and an install step is where code from strangers arrives,
//! so it gets its own design. Plugins are still copied into the folder by hand.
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
    notice: Option<(String, Level)>,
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
            notice: None,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        // A notice is about the plugin it was made on; moving on drops it.
        if !matches!(key.code, KeyCode::Char('d')) {
            self.notice = None;
        }
        match key.code {
            KeyCode::Esc if self.detail => self.detail = false,
            KeyCode::Esc => return Next::Close,
            _ if self.rows.is_empty() => {}
            KeyCode::Up if !self.detail => self.sel = (self.sel + self.rows.len() - 1) % self.rows.len(),
            KeyCode::Down if !self.detail => self.sel = (self.sel + 1) % self.rows.len(),
            KeyCode::Enter if !self.detail => self.detail = true,
            KeyCode::Char('d') => self.toggle(),
            _ => {}
        }
        Next::Stay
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
        if self.rows.is_empty() {
            lines.push(Line::styled(
                format!(
                    " No plugins. Put a folder in ~/{} to add one.",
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
            lines.push(Line::styled(
                format!(" {}", crate::render::one_line(text, 200)),
                Style::new().fg(colour),
            ));
        }
        let keys = if self.detail {
            "d turn on or off · Esc back"
        } else {
            "↑↓ pick · Enter details · d turn on or off · Esc close"
        };
        (format!(" plugins · {keys} "), lines, selected)
    }

    fn row_line(&self, i: usize, row: &Row) -> Line<'static> {
        let p = &row.plugin;
        let style = if i == self.sel {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        let skills = row.skills.len();
        let count = format!("{skills} skill{}", if skills == 1 { "" } else { "s" });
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
