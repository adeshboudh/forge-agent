//! `/skills`: see the skills forge loads from `.agents/skills` (project and home)
//! and install more with `i`. It is the screen form of `forge skill install`:
//! the same finding, planning and copying (`forge::skill_cli`), so the CLI and
//! the screen cannot disagree about what is safe.
//!
//! Flow: `i`, type a folder or a git address, (a clone runs on a thread), pick
//! skills with Space, `g` flips project/global, Enter looks at what would be
//! copied, Enter again copies. Nothing is copied before that last Enter, and
//! nothing in a skill folder is run.
//!
//! `u` removes the highlighted skill, as two presses in a row on the same row
//! (any other key cancels): a guard against a slip, not against a person who
//! means it, since there is no trash. What may be deleted is decided by
//! `skill_cli::removal`, the same check `forge skill remove` uses.
//!
//! NAIVE: a skill is picked from one source at a time, and there is no marketplace (skills.sh's
//! catalogue is a website, not a file we can read). The path is typed; a
//! terminal's own paste arrives as keys, which works.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use forge::plugin_cli::{Resolved, resolve};
use forge::plugins;
use forge::skill_cli::{self, Found, Installed, Plan};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::status::Level;

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);
const RED: Color = Color::Rgb(0xe0, 0x6c, 0x5a);
const GREEN: Color = Color::Rgb(0x8f, 0xbf, 0x7f);

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    Close,
}

pub struct Skills {
    home: PathBuf,
    cwd: PathBuf,
    /// URL schemes a clone may use: https in the program, `file` in tests.
    protocols: &'static [&'static str],
    rows: Vec<Installed>,
    sel: usize,
    /// The skill `u` was pressed on once (name, global). Any other key drops
    /// it, so deleting takes two presses in a row on the same row.
    pending: Option<(String, bool)>,
    mode: Mode,
    notice: Option<(String, Level)>,
}

enum Mode {
    List,
    /// Typing a folder or git address.
    Prompt(String),
    /// A clone is running on a thread.
    Cloning(Pending),
    /// The skills a source holds; Space marks, Enter goes on.
    Pick(Box<Pick>),
    /// What would be copied; Enter copies.
    Confirm(Box<Pick>, Vec<Plan>),
}

/// A source that was read, and what is chosen from it.
struct Pick {
    /// The text typed, so Esc returns to it.
    typed: String,
    from: Vec<String>,
    found: Vec<Found>,
    refused: Vec<String>,
    sel: usize,
    marked: BTreeSet<usize>,
    global: bool,
    /// Dropping it deletes the clone (a folder source has none).
    _held: Option<plugins::Fetched>,
}

struct Pending {
    typed: String,
    url: String,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<plugins::Fetched, String>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Skills {
    /// `home` and `cwd`: the person's home folder and the project. Parameters so
    /// tests need not touch the machine.
    pub fn open(home: &Path, cwd: &Path) -> Self {
        Self::open_with_protocols(home, cwd, &["https"])
    }

    pub fn open_with_protocols(home: &Path, cwd: &Path, protocols: &'static [&'static str]) -> Self {
        Self {
            home: home.to_owned(),
            cwd: cwd.to_owned(),
            protocols,
            rows: skill_cli::installed(home, cwd),
            sel: 0,
            pending: None,
            mode: Mode::List,
            notice: None,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        match &self.mode {
            Mode::Prompt(_) => self.on_prompt_key(key),
            Mode::Cloning(_) => {
                if key.code == KeyCode::Esc
                    && let Mode::Cloning(c) = std::mem::replace(&mut self.mode, Mode::List)
                {
                    // Back to what was being typed; dropping `c` stops the clone.
                    self.mode = Mode::Prompt(c.typed.clone());
                }
            }
            Mode::Pick(_) => self.on_pick_key(key),
            Mode::Confirm(..) => self.on_confirm_key(key),
            Mode::List => return self.on_list_key(key),
        }
        Next::Stay
    }

    fn on_list_key(&mut self, key: KeyEvent) -> Next {
        let pending = self.pending.take();
        // A notice is about the skill it was made on; moving on drops it.
        if key.code != KeyCode::Char('u') {
            self.notice = None;
        }
        match key.code {
            KeyCode::Esc => return Next::Close,
            KeyCode::Char('i') => self.mode = Mode::Prompt(String::new()),
            _ if self.rows.is_empty() => {}
            KeyCode::Char('u') => self.remove(pending),
            KeyCode::Up => self.sel = (self.sel + self.rows.len() - 1) % self.rows.len(),
            KeyCode::Down => self.sel = (self.sel + 1) % self.rows.len(),
            _ => {}
        }
        Next::Stay
    }

    /// First press asks, second (on the same skill, nothing in between) deletes.
    fn remove(&mut self, pending: Option<(String, bool)>) {
        let row = &self.rows[self.sel];
        let (name, global) = (row.name.clone(), row.scope == "global");
        let target = match skill_cli::removal(&self.home, &self.cwd, &name, global) {
            Ok(t) => t,
            Err(why) => {
                self.notice = Some((why, Level::Bad));
                return;
            }
        };
        if pending.as_ref() != Some(&(name.clone(), global)) {
            self.notice = Some((
                format!(
                    "Delete {name}? It cannot be undone.\n{} folder {}\nPress u again to delete it. Any other key cancels.",
                    row.scope,
                    tail(&target.path.display().to_string(), 70)
                ),
                Level::Bad,
            ));
            self.pending = Some((name, global));
            return;
        }
        self.notice = Some(match skill_cli::delete(&target) {
            Ok(()) => (
                format!("Removed {name}. A session already running may still list it."),
                Level::Good,
            ),
            Err(why) => (why, Level::Bad),
        });
        self.rows = skill_cli::installed(&self.home, &self.cwd);
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
    }

    fn on_prompt_key(&mut self, key: KeyEvent) {
        let Mode::Prompt(text) = &mut self.mode else { return };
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
                match resolve(typed.trim(), &self.cwd, &self.home) {
                    // Stay in the prompt with the text, so a typo is fixed, not retyped.
                    Err(why) => self.notice = Some((why, Level::Bad)),
                    Ok(Resolved::Folder(dir)) => {
                        let from = vec![format!("From {}", dir.display())];
                        self.open_pick(typed, dir.clone(), from, None);
                    }
                    Ok(Resolved::Url(url)) => self.start_clone(typed, url),
                }
            }
            _ => {}
        }
    }

    fn start_clone(&mut self, typed: String, url: String) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, result) = mpsc::channel();
        let (home, protocols, flag, address) =
            (self.home.clone(), self.protocols, cancel.clone(), url.clone());
        std::thread::spawn(move || {
            let done = plugins::fetch_from(&home, &address, &flag, protocols, &plugins::LIMITS);
            // Nobody is listening if it was cancelled: the clone is dropped, which deletes it.
            let _ = send.send(done);
        });
        self.notice = None;
        self.mode = Mode::Cloning(Pending { typed, url, cancel, result });
    }

    /// Called often by the app. Picks up a finished clone.
    pub fn tick(&mut self) {
        let Mode::Cloning(clone) = &self.mode else { return };
        let outcome = match clone.result.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the clone stopped unexpectedly".into()),
        };
        let Mode::Cloning(clone) = std::mem::replace(&mut self.mode, Mode::List) else { return };
        match outcome {
            Err(why) => {
                self.mode = Mode::Prompt(clone.typed.clone());
                self.notice = Some((why, Level::Bad));
            }
            Ok(fetched) => {
                let short: String = fetched.commit.chars().take(7).collect();
                let from = vec![format!("From {}", fetched.url), format!("commit {short}")];
                let dir = fetched.dir.clone();
                self.open_pick(clone.typed.clone(), dir, from, Some(fetched));
            }
        }
    }

    /// Look in `dir` for skills. None is back to the prompt, with why.
    fn open_pick(&mut self, typed: String, dir: PathBuf, from: Vec<String>, held: Option<plugins::Fetched>) {
        let root_name = match &held {
            Some(f) => f.name.clone(),
            None => dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        let (found, refused) = skill_cli::find(&dir, &root_name, false);
        if found.is_empty() {
            // `held` is dropped here: the clone is deleted.
            self.mode = Mode::Prompt(typed);
            self.notice = Some((
                "No skills there: a skill is a folder with a SKILL.md (looked in the folder itself, skills/, .agents/skills, .forge-agent/skills, .claude/skills).".into(),
                Level::Bad,
            ));
            return;
        }
        self.notice = None;
        // One skill is already the choice.
        let marked = if found.len() == 1 { BTreeSet::from([0]) } else { BTreeSet::new() };
        self.mode = Mode::Pick(Box::new(Pick {
            typed,
            from,
            found,
            refused,
            sel: 0,
            marked,
            global: false,
            _held: held,
        }));
    }

    fn on_pick_key(&mut self, key: KeyEvent) {
        let Mode::Pick(p) = &mut self.mode else { return };
        let n = p.found.len();
        self.notice = None;
        match key.code {
            // Dropping `p` deletes the clone.
            KeyCode::Esc => {
                let typed = p.typed.clone();
                self.mode = Mode::Prompt(typed);
            }
            KeyCode::Up => p.sel = (p.sel + n - 1) % n,
            KeyCode::Down => p.sel = (p.sel + 1) % n,
            KeyCode::Char(' ') => {
                // Mark it, or unmark it if it was marked.
                if !p.marked.remove(&p.sel) {
                    p.marked.insert(p.sel);
                }
            }
            KeyCode::Char('a') => {
                p.marked = if p.marked.len() == n { BTreeSet::new() } else { (0..n).collect() };
            }
            KeyCode::Char('g') => p.global = !p.global,
            KeyCode::Enter => self.look_at_choice(),
            _ => {}
        }
    }

    /// Plan every chosen skill (the highlighted one if none is marked). A skill
    /// that is already installed, or too big, stops here with why.
    fn look_at_choice(&mut self) {
        let Mode::Pick(p) = std::mem::replace(&mut self.mode, Mode::List) else { return };
        let chosen: Vec<usize> =
            if p.marked.is_empty() { vec![p.sel] } else { p.marked.iter().copied().collect() };
        let dest = skill_cli::dest_root(&self.home, &self.cwd, p.global);
        let mut plans = Vec::new();
        for i in chosen {
            let f = &p.found[i];
            if std::fs::symlink_metadata(dest.join(&f.name)).is_ok() {
                self.notice = Some((
                    format!("\"{}\" is already installed in {}; remove it first.", f.name, dest.display()),
                    Level::Bad,
                ));
                self.mode = Mode::Pick(p);
                return;
            }
            match skill_cli::plan(&f.name, &f.dir) {
                Ok(plan) => plans.push(plan),
                Err(why) => {
                    self.notice = Some((why, Level::Bad));
                    self.mode = Mode::Pick(p);
                    return;
                }
            }
        }
        self.mode = Mode::Confirm(p, plans);
    }

    fn on_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if let Mode::Confirm(p, _) = std::mem::replace(&mut self.mode, Mode::List) {
                    self.mode = Mode::Pick(p);
                }
                self.notice = None;
            }
            KeyCode::Enter => {
                let Mode::Confirm(p, plans) = std::mem::replace(&mut self.mode, Mode::List) else {
                    return;
                };
                let dest = skill_cli::dest_root(&self.home, &self.cwd, p.global);
                let mut done: Vec<String> = Vec::new();
                for plan in &plans {
                    if let Err(why) = skill_cli::copy(plan, &dest) {
                        let mut said = why;
                        if !done.is_empty() {
                            said.push_str(&format!("\nInstalled before the failure: {}.", done.join(", ")));
                        }
                        self.rows = skill_cli::installed(&self.home, &self.cwd);
                        self.notice = Some((said, Level::Bad));
                        self.mode = Mode::Pick(p);
                        return;
                    }
                    done.push(plan.name.clone());
                }
                // `p` is dropped at the end of this arm, which deletes the clone.
                self.rows = skill_cli::installed(&self.home, &self.cwd);
                self.sel = self.rows.iter().position(|r| done.contains(&r.name)).unwrap_or(0);
                self.notice = Some((
                    format!("Installed {}. A new session picks them up.", done.join(", ")),
                    Level::Good,
                ));
            }
            _ => {}
        }
    }

    /// Title, lines, and which line to keep on screen: what the page (page.rs) takes.
    /// In the list on the screen, if there is one: which row is picked, of how many.
    pub fn picking(&self) -> Option<(usize, usize)> {
        let (sel, count) = match &self.mode {
            Mode::List => (self.sel, self.rows.len()),
            Mode::Pick(p) => (p.sel, p.found.len()),
            _ => return None,
        };
        (count > 0).then_some((sel, count))
    }

    /// Whether the rows are for marking, which Space does.
    pub fn is_marking(&self) -> bool {
        matches!(self.mode, Mode::Pick(_))
    }

    pub fn view(&self) -> (String, Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(DIM);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut selected = None;
        let keys = match &self.mode {
            Mode::Prompt(text) => {
                lines.push(Line::raw(" Install skills from a folder or a public git address."));
                lines.push(Line::styled(
                    " Type a path (~ is your home), owner/repo (GitHub) or an https:// URL.",
                    dim,
                ));
                lines.push(Line::raw(""));
                // The end of the path is what is being typed, so keep that visible.
                let n = text.chars().count();
                let shown: String = text.chars().skip(n.saturating_sub(92)).collect();
                lines.push(Line::from(vec![
                    Span::styled(" › ", Style::new().fg(AMBER)),
                    Span::raw(shown),
                    Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
                ]));
                "Enter look at it · Esc back"
            }
            Mode::Cloning(c) => {
                lines.push(Line::raw(" Cloning, to read it before anything is installed..."));
                lines.push(Line::styled(format!(" {}", crate::render::one_line(&c.url, 92)), dim));
                lines.push(Line::raw(""));
                lines.push(Line::styled(
                    " This only downloads files. Nothing in them is run. Esc cancels.",
                    dim,
                ));
                "Esc cancel"
            }
            Mode::Pick(p) => {
                for line in &p.from {
                    lines.push(Line::styled(format!(" {}", crate::render::one_line(line, 92)), dim));
                }
                lines.push(Line::styled(
                    format!(
                        " {} found. Into {}.",
                        count(p.found.len()),
                        if p.global { "~/.agents/skills (every project)" } else { ".agents/skills (this project)" }
                    ),
                    dim,
                ));
                lines.push(Line::raw(""));
                for (i, f) in p.found.iter().enumerate() {
                    if i == p.sel {
                        selected = Some(lines.len());
                    }
                    let style = if i == p.sel {
                        Style::new().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::new()
                    };
                    lines.push(Line::styled(
                        format!(
                            " [{}] {:<24} {}",
                            if p.marked.contains(&i) { "x" } else { " " },
                            crate::render::one_line(&f.name, 24),
                            crate::render::one_line(&f.description, 60)
                        ),
                        style,
                    ));
                }
                for r in p.refused.iter().take(3) {
                    lines.push(Line::styled(format!(" Left out: {}", crate::render::one_line(r, 85)), dim));
                }
                "↑↓ · Space mark · a all · g project/global · Enter look · Esc back"
            }
            Mode::Confirm(p, plans) => {
                let dest = if p.global { "~/.agents/skills" } else { ".agents/skills" };
                lines.push(Line::styled(
                    format!(" Install {} into {dest}?", count(plans.len())),
                    Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
                ));
                for line in &p.from {
                    lines.push(Line::styled(format!(" {}", crate::render::one_line(line, 92)), dim));
                }
                lines.push(Line::raw(""));
                for plan in plans.iter().take(8) {
                    let extra = plan.files.saturating_sub(1);
                    lines.push(Line::raw(format!(
                        "   {:<24} {} file{}, {} KB{}",
                        crate::render::one_line(&plan.name, 24),
                        plan.files,
                        if plan.files == 1 { "" } else { "s" },
                        plan.bytes.div_ceil(1024),
                        if extra > 0 { format!(" ({extra} besides SKILL.md)") } else { String::new() }
                    )));
                    for s in plan.skipped.iter().take(2) {
                        lines.push(Line::styled(
                            format!("     left out: {}", crate::render::one_line(s, 80)),
                            dim,
                        ));
                    }
                }
                if plans.len() > 8 {
                    lines.push(Line::styled(format!("   and {} more", plans.len() - 8), dim));
                }
                lines.push(Line::raw(""));
                lines.push(Line::styled(
                    " A skill is instructions your model will follow, and a folder may hold scripts.",
                    Style::new().fg(RED),
                ));
                lines.push(Line::styled(" forge never runs them itself. Read them before you install.", Style::new().fg(RED)));
                "Enter install · Esc back"
            }
            Mode::List => {
                if self.rows.is_empty() {
                    lines.push(Line::styled(
                        " No skills in .agents/skills or ~/.agents/skills. Press i to install some.",
                        dim,
                    ));
                }
                for (i, r) in self.rows.iter().enumerate() {
                    if i == self.sel {
                        selected = Some(i);
                    }
                    let style = if i == self.sel {
                        Style::new().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::new()
                    };
                    let mut note = String::new();
                    if r.hidden {
                        note.push_str("hidden by an earlier one · ");
                    }
                    if r.link {
                        note.push_str("a link · ");
                    }
                    note.push_str(&r.description);
                    lines.push(Line::styled(
                        format!(
                            " {:<24} {:<8} {}",
                            crate::render::one_line(&r.name, 24),
                            r.scope,
                            crate::render::one_line(&note, 58)
                        ),
                        style,
                    ));
                }
                "↑↓ · u remove · i install · Esc"
            }
        };
        if let Some((text, level)) = &self.notice {
            lines.push(Line::raw(""));
            let colour = if *level == Level::Bad { RED } else { GREEN };
            for part in text.split('\n') {
                lines.push(Line::styled(
                    format!(" {}", crate::render::one_line(part, 200)),
                    Style::new().fg(colour),
                ));
            }
        }
        (format!(" skills · {keys} "), lines, selected)
    }
}

/// The end of a path, which is the part that tells folders apart.
fn tail(path: &str, max: usize) -> String {
    let n = path.chars().count();
    if n <= max {
        return path.to_owned();
    }
    let end: String = path.chars().skip(n - (max - 1)).collect();
    format!("…{end}")
}

fn count(n: usize) -> String {
    format!("{n} skill{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::fs;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn text(screen: &Skills) -> String {
        let (title, lines, _) = screen.view();
        let body: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        format!("{title}\n{}", body.join("\n"))
    }

    fn type_text(screen: &mut Skills, text: &str) {
        for c in text.chars() {
            screen.on_key(press(KeyCode::Char(c)));
        }
    }

    fn skill_at(dir: &Path, desc: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("SKILL.md"), format!("---\ndescription: {desc}\n---\nbody\n")).unwrap();
    }

    /// `<dir>/<name>/skills/<skill>/SKILL.md` for each.
    fn source(dir: &Path, name: &str, skills: &[&str]) -> PathBuf {
        let root = dir.join(name);
        fs::create_dir_all(&root).unwrap();
        for s in skills {
            skill_at(&root.join("skills").join(s), &format!("does {s}"));
        }
        root
    }

    fn git(dir: &Path, args: &[&str]) {
        assert!(std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success());
    }

    fn repo(dir: &Path, name: &str, skills: &[&str]) -> String {
        let root = source(dir, name, skills);
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "x"]);
        format!("file://{}", root.display())
    }

    fn wait_for_clone(screen: &mut Skills) {
        for _ in 0..250 {
            screen.tick();
            if !text(screen).contains("Cloning") {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        panic!("the clone never finished: {}", text(screen));
    }

    fn scratch(home: &Path) -> usize {
        fs::read_dir(home.join(".forge-agent/tmp")).map_or(0, |d| d.count())
    }

    fn installed(base: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(base.join(".agents/skills"))
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    fn dirs() -> (tempfile::TempDir, tempfile::TempDir) {
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
    }

    #[test]
    fn the_list_says_where_each_skill_is_and_the_empty_screen_says_how_to_add_one() {
        let (home, cwd) = dirs();
        assert!(text(&Skills::open(home.path(), cwd.path())).contains("Press i"));
        skill_at(&cwd.path().join(".agents/skills/alpha"), "does alpha");
        skill_at(&home.path().join(".agents/skills/gamma"), "does gamma");
        let shown = text(&Skills::open(home.path(), cwd.path()));
        assert!(shown.contains("alpha") && shown.contains("project") && shown.contains("does alpha"), "{shown}");
        assert!(shown.contains("gamma") && shown.contains("global"), "{shown}");
    }

    fn list_with(names: &[&str]) -> (tempfile::TempDir, tempfile::TempDir, Skills) {
        let (home, cwd) = dirs();
        for n in names {
            skill_at(&cwd.path().join(".agents/skills").join(n), "d");
        }
        let s = Skills::open(home.path(), cwd.path());
        (home, cwd, s)
    }

    #[test]
    fn u_asks_first_and_a_second_u_deletes_only_that_folder() {
        let (home, cwd, mut s) = list_with(&["a", "b"]);
        skill_at(&home.path().join(".agents/skills/a"), "global a");
        s.on_key(press(KeyCode::Char('u')));
        let shown = text(&s);
        assert!(shown.contains("cannot be undone") && shown.contains("Press u again"), "{shown}");
        assert_eq!(installed(cwd.path()), ["a", "b"], "the first press deletes nothing");
        s.on_key(press(KeyCode::Char('u')));
        assert_eq!(installed(cwd.path()), ["b"]);
        assert_eq!(installed(home.path()), ["a"], "the global one of the same name is another skill");
        let shown = text(&s);
        assert!(shown.contains("Removed a") && shown.contains("global"), "{shown}");
    }

    #[test]
    fn any_other_key_between_the_two_presses_cancels_it() {
        let (_home, cwd, mut s) = list_with(&["a", "b"]);
        for between in [KeyCode::Down, KeyCode::Up, KeyCode::Char('x'), KeyCode::Enter] {
            s.on_key(press(KeyCode::Char('u')));
            s.on_key(press(between));
            s.on_key(press(KeyCode::Char('u')));
            assert_eq!(installed(cwd.path()), ["a", "b"], "{between:?}");
            s.on_key(press(KeyCode::Esc));
            s = Skills::open(_home.path(), cwd.path());
        }
        // The same two presses on another row do not carry over.
        s.on_key(press(KeyCode::Char('u')));
        s.on_key(press(KeyCode::Down));
        s.on_key(press(KeyCode::Char('u')));
        assert_eq!(installed(cwd.path()), ["a", "b"]);
    }

    #[test]
    fn removing_the_last_skill_leaves_the_empty_screen_and_u_does_nothing_there() {
        let (_home, cwd, mut s) = list_with(&["solo"]);
        s.on_key(press(KeyCode::Char('u')));
        s.on_key(press(KeyCode::Char('u')));
        assert!(installed(cwd.path()).is_empty());
        assert!(text(&s).contains("Press i"), "{}", text(&s));
        s.on_key(press(KeyCode::Char('u')));
        s.on_key(press(KeyCode::Char('u')));
        assert_eq!(s.on_key(press(KeyCode::Esc)), Next::Close);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_standing_in_for_a_skill_is_refused_and_what_it_points_at_is_safe() {
        let (home, cwd) = dirs();
        let outside = cwd.path().join("outside");
        skill_at(&outside, "elsewhere");
        fs::create_dir_all(cwd.path().join(".agents/skills")).unwrap();
        std::os::unix::fs::symlink(&outside, cwd.path().join(".agents/skills/linked")).unwrap();
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('u')));
        s.on_key(press(KeyCode::Char('u')));
        assert!(text(&s).contains("a link"), "{}", text(&s));
        assert!(outside.join("SKILL.md").is_file() && cwd.path().join(".agents/skills/linked").exists());
    }

    #[test]
    fn the_delete_question_fits_the_box() {
        let (_home, _cwd, mut s) = list_with(&[&"a".repeat(64)]);
        s.on_key(press(KeyCode::Char('u')));
        for line in text(&s).lines() {
            assert!(line.chars().count() <= 98, "{} cols: {line}", line.chars().count());
        }
    }

    #[test]
    fn esc_closes_the_list_and_arrows_wrap() {
        let (home, cwd) = dirs();
        skill_at(&cwd.path().join(".agents/skills/a"), "d");
        skill_at(&cwd.path().join(".agents/skills/b"), "d");
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Up));
        assert_eq!(s.sel, 1);
        s.on_key(press(KeyCode::Down));
        assert_eq!(s.sel, 0);
        assert_eq!(s.on_key(press(KeyCode::Esc)), Next::Close);
    }

    #[test]
    fn a_folder_with_one_skill_is_installed_in_three_steps_and_then_loads() {
        let (home, cwd) = dirs();
        let src = source(cwd.path(), "pack", &["alpha"]);
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &src.display().to_string());
        s.on_key(press(KeyCode::Enter));
        // The one skill is already marked; nothing is copied yet.
        assert!(text(&s).contains("[x] alpha"), "{}", text(&s));
        assert!(installed(cwd.path()).is_empty());
        s.on_key(press(KeyCode::Enter));
        let shown = text(&s);
        assert!(shown.contains("Install 1 skill into .agents/skills?") && shown.contains("never runs them"), "{shown}");
        assert!(installed(cwd.path()).is_empty(), "the look copies nothing");
        s.on_key(press(KeyCode::Enter));
        assert_eq!(installed(cwd.path()), ["alpha"]);
        let shown = text(&s);
        assert!(shown.contains("Installed alpha") && shown.contains("project"), "{shown}");
        let found = forge::skills::discover(cwd.path(), Some(home.path()));
        assert!(found.iter().any(|f| f.name == "alpha"), "{found:?}");
    }

    #[test]
    fn several_skills_are_marked_with_space_or_a_and_g_picks_the_home_folder() {
        let (home, cwd) = dirs();
        let src = source(cwd.path(), "pack", &["a1", "a2", "a3"]);
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &src.display().to_string());
        s.on_key(press(KeyCode::Enter));
        assert!(!text(&s).contains("[x]"), "nothing is marked for you when there is a choice");
        s.on_key(press(KeyCode::Down));
        s.on_key(press(KeyCode::Char(' ')));
        assert!(text(&s).contains("[x] a2"));
        s.on_key(press(KeyCode::Char(' ')));
        assert!(!text(&s).contains("[x]"), "Space again unmarks");
        s.on_key(press(KeyCode::Char('a')));
        assert_eq!(text(&s).matches("[x]").count(), 3);
        s.on_key(press(KeyCode::Char('a')));
        assert_eq!(text(&s).matches("[x]").count(), 0, "a again clears");
        s.on_key(press(KeyCode::Char(' ')));
        s.on_key(press(KeyCode::Char('g')));
        assert!(text(&s).contains("every project"));
        s.on_key(press(KeyCode::Enter));
        assert!(text(&s).contains("~/.agents/skills?"), "{}", text(&s));
        s.on_key(press(KeyCode::Enter));
        assert_eq!(installed(home.path()), ["a2"]);
        assert!(installed(cwd.path()).is_empty());
    }

    #[test]
    fn with_nothing_marked_enter_takes_the_highlighted_skill() {
        let (home, cwd) = dirs();
        let src = source(cwd.path(), "pack", &["a1", "a2"]);
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &src.display().to_string());
        s.on_key(press(KeyCode::Enter));
        s.on_key(press(KeyCode::Down));
        s.on_key(press(KeyCode::Enter));
        s.on_key(press(KeyCode::Enter));
        assert_eq!(installed(cwd.path()), ["a2"]);
    }

    #[test]
    fn esc_walks_back_one_step_at_a_time() {
        let (home, cwd) = dirs();
        let src = source(cwd.path(), "pack", &["alpha"]);
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &src.display().to_string());
        s.on_key(press(KeyCode::Enter));
        s.on_key(press(KeyCode::Enter));
        assert!(text(&s).contains("Install 1 skill"));
        s.on_key(press(KeyCode::Esc));
        assert!(text(&s).contains("[x] alpha"), "back to the pick");
        s.on_key(press(KeyCode::Esc));
        assert!(text(&s).contains(&src.display().to_string()), "back to the prompt, text kept");
        s.on_key(press(KeyCode::Esc));
        assert!(matches!(s.mode, Mode::List));
        assert_eq!(s.on_key(press(KeyCode::Esc)), Next::Close);
        assert!(installed(cwd.path()).is_empty());
    }

    #[test]
    fn a_typo_or_a_folder_with_no_skill_stays_in_the_prompt_with_the_text() {
        let (home, cwd) = dirs();
        fs::create_dir_all(cwd.path().join("bare")).unwrap();
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, "../nope");
        s.on_key(press(KeyCode::Enter));
        let shown = text(&s);
        assert!(shown.contains("../nope") && shown.contains("there is no folder"), "{shown}");
        for _ in 0.."../nope".len() {
            s.on_key(press(KeyCode::Backspace));
        }
        type_text(&mut s, "bare");
        s.on_key(press(KeyCode::Enter));
        let shown = text(&s);
        assert!(shown.contains("› bare") && shown.contains("No skills there"), "{shown}");
    }

    #[test]
    fn an_installed_name_is_not_overwritten_and_the_screen_says_so() {
        let (home, cwd) = dirs();
        let src = source(cwd.path(), "pack", &["alpha"]);
        let mine = cwd.path().join(".agents/skills/alpha");
        skill_at(&mine, "mine");
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &src.display().to_string());
        s.on_key(press(KeyCode::Enter));
        s.on_key(press(KeyCode::Enter));
        let shown = text(&s);
        assert!(shown.contains("already installed") && shown.contains("[x] alpha"), "{shown}");
        assert!(fs::read_to_string(mine.join("SKILL.md")).unwrap().contains("mine"));
    }

    #[test]
    fn a_clone_is_read_confirmed_copied_and_deleted() {
        let (home, cwd) = dirs();
        let remote = tempfile::tempdir().unwrap();
        let url = repo(remote.path(), "r", &["alpha", "beta"]);
        let mut s = Skills::open_with_protocols(home.path(), cwd.path(), &["file"]);
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &url);
        s.on_key(press(KeyCode::Enter));
        assert!(text(&s).contains("Nothing in them is run"), "{}", text(&s));
        wait_for_clone(&mut s);
        let shown = text(&s);
        assert!(shown.contains("From file://") && shown.contains("commit ") && shown.contains("2 skills found"), "{shown}");
        s.on_key(press(KeyCode::Char('a')));
        s.on_key(press(KeyCode::Enter));
        s.on_key(press(KeyCode::Enter));
        assert_eq!(installed(cwd.path()), ["alpha", "beta"]);
        assert!(!cwd.path().join(".agents/skills/alpha/.git").exists());
        assert_eq!(scratch(home.path()), 0, "the clone is deleted");
    }

    #[test]
    fn esc_while_cloning_and_esc_at_the_pick_leave_no_clone_behind() {
        let (home, cwd) = dirs();
        let remote = tempfile::tempdir().unwrap();
        let url = repo(remote.path(), "r", &["alpha"]);
        let mut s = Skills::open_with_protocols(home.path(), cwd.path(), &["file"]);
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &url);
        s.on_key(press(KeyCode::Enter));
        let Mode::Cloning(clone) = &s.mode else {
            panic!("not cloning")
        };
        let cancel = clone.cancel.clone();
        s.on_key(press(KeyCode::Esc));
        assert!(text(&s).contains("› file://"), "back to the prompt");
        // Wait for the thread, not for an empty folder, which it also is
        // before the clone begins (see the same test in `tui::plugins`).
        for _ in 0..250 {
            if Arc::strong_count(&cancel) == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        assert_eq!(Arc::strong_count(&cancel), 1, "the clone never stopped");
        assert_eq!(scratch(home.path()), 0);
        s.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut s);
        assert_eq!(scratch(home.path()), 1, "held while the pick is open");
        s.on_key(press(KeyCode::Esc));
        assert_eq!(scratch(home.path()), 0);
        assert!(installed(cwd.path()).is_empty());
    }

    #[test]
    fn a_clone_with_no_skill_is_deleted_and_says_why() {
        let (home, cwd) = dirs();
        let remote = tempfile::tempdir().unwrap();
        let root = remote.path().join("bare");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("README.md"), "x").unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "x"]);
        let mut s = Skills::open_with_protocols(home.path(), cwd.path(), &["file"]);
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &format!("file://{}", root.display()));
        s.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut s);
        assert!(text(&s).contains("No skills there"), "{}", text(&s));
        assert_eq!(scratch(home.path()), 0);
    }

    #[test]
    fn text_from_the_repository_cannot_send_escape_codes() {
        let (home, cwd) = dirs();
        let src = source(cwd.path(), "pack", &["alpha"]);
        skill_at(&src.join("skills/beta"), "\u{1b}[2Jwipe");
        let mut s = Skills::open(home.path(), cwd.path());
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &src.display().to_string());
        s.on_key(press(KeyCode::Enter));
        assert!(!text(&s).contains('\u{1b}'), "{:?}", text(&s));
        s.on_key(press(KeyCode::Char('a')));
        s.on_key(press(KeyCode::Enter));
        assert!(!text(&s).contains('\u{1b}'));
    }

    #[test]
    fn every_line_fits_inside_the_box_in_every_mode() {
        let (home, cwd) = dirs();
        let long = "a".repeat(60);
        let src = source(cwd.path(), &long, &["alpha", "beta"]);
        skill_at(&src.join("skills/alpha"), &"d".repeat(300));
        let mut s = Skills::open(home.path(), cwd.path());
        let fits = |s: &Skills, what: &str| {
            for line in text(s).lines() {
                assert!(line.chars().count() <= 98, "{what} {} cols: {line}", line.chars().count());
            }
        };
        fits(&s, "list");
        s.on_key(press(KeyCode::Char('i')));
        type_text(&mut s, &src.display().to_string());
        fits(&s, "prompt");
        s.on_key(press(KeyCode::Enter));
        fits(&s, "pick");
        s.on_key(press(KeyCode::Char('a')));
        s.on_key(press(KeyCode::Enter));
        fits(&s, "confirm");
        s.on_key(press(KeyCode::Enter));
        fits(&s, "done");
    }
}
