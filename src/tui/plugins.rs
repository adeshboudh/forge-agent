//! `/plugins`: see what is installed under `~/.forge-agent/plugins/` and switch
//! a plugin on or off, from the keyboard. Claude Code's `/plugin` screen is the
//! model (list, then a detail page with actions); this is the first slice of it.
//!
//! NAIVE: list, detail, on/off, uninstall, and install from a folder on this
//! machine or a public https git URL (cloned, then read and confirmed like a
//! folder). No marketplace, no update, no private repositories. Marketplaces
//! exist online; each is a way to get a folder, which can sit in front of this.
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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use forge::marketplace::{self, Source};
use forge::plugins::{self, Plugin, Rev};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::status::Level;

mod market;
use market::Market;

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    Close,
}

pub struct Plugins {
    home: PathBuf,
    /// Which URL schemes a clone may use. The program: https only. A parameter
    /// so tests can clone a local repository.
    protocols: &'static [&'static str],
    rows: Vec<Row>,
    sel: usize,
    /// The detail page of the picked plugin.
    detail: bool,
    /// The plugin `u` was pressed on once. Any other key drops it, so deleting
    /// takes two presses in a row on the same row.
    pending: Option<String>,
    mode: Mode,
    notice: Option<(String, Level)>,
    /// Set when forge itself opened this screen to offer one plugin: the address
    /// it filled in. The prompt explains why, while the text is still that address.
    offer: Option<String>,
}

/// What the keys mean right now.
enum Mode {
    List,
    /// Typing a folder path or git address to install from.
    Prompt(String),
    /// Typing the address of a marketplace.
    MarketPrompt(String),
    /// A `git clone` is running on a thread.
    Cloning(Pending),
    /// A marketplace is open: its entries, a filter, a pick.
    Market(Box<Market>),
    /// The folder was read and nothing copied; Enter copies it.
    Confirm {
        typed: String,
        preview: Box<plugins::Preview>,
        path: PathBuf,
        name: Option<String>,
        /// Where it came from, said before anything is copied.
        from: Vec<String>,
        /// Set when it came from a clone; dropping it deletes the clone.
        _held: Option<plugins::Fetched>,
        /// The marketplace it was picked from, so Esc goes back to its list.
        market: Option<Box<Market>>,
    },
}

/// What a finished clone is for.
enum Then {
    /// A plugin by address: look at it, confirm.
    Plugin,
    /// A marketplace: read its file, show the list.
    Market,
    /// One entry of an open marketplace, under the name the marketplace gave it.
    Entry(Box<Market>, String),
}

/// A clone in progress. Dropping it (Esc, closing the screen) tells the thread
/// to stop and clean up after itself.
struct Pending {
    typed: String,
    url: String,
    name: Option<String>,
    then: Then,
    cancel: Arc<AtomicBool>,
    result: Receiver<Result<plugins::Fetched, String>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What to fetch: the address, which commit, and which folder of it.
struct Job {
    typed: String,
    url: String,
    name: Option<String>,
    rev: Rev,
    path: Option<PathBuf>,
    then: Then,
}

struct Row {
    plugin: Plugin,
    skills: Vec<String>,
}

impl Plugins {
    /// `home` is the person's home folder. A parameter so tests need not touch the machine.
    pub fn open(home: &Path) -> Self {
        Self::open_with_protocols(home, &["https"])
    }

    pub fn open_with_protocols(home: &Path, protocols: &'static [&'static str]) -> Self {
        Self {
            home: home.to_owned(),
            protocols,
            rows: load(home),
            sel: 0,
            detail: false,
            pending: None,
            mode: Mode::List,
            notice: None,
            offer: None,
        }
    }

    /// The screen as forge opens it for a first-run offer: the install prompt, with
    /// `source` typed in. Enter looks at it (a clone, nothing copied), Enter again
    /// copies, Esc skips. Nothing is installed by opening it.
    pub fn offer(home: &Path, source: &str) -> Self {
        let mut screen = Self::open(home);
        screen.mode = Mode::Prompt(source.to_owned());
        screen.offer = Some(source.to_owned());
        screen
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        match &self.mode {
            Mode::Prompt(_) | Mode::MarketPrompt(_) => return self.on_prompt_key(key),
            Mode::Market(_) => return self.on_market_key(key),
            Mode::Cloning(_) => {
                if key.code == KeyCode::Esc
                    && let Mode::Cloning(mut c) = std::mem::replace(&mut self.mode, Mode::List)
                {
                    // One step back: to what was being typed, or to the open list.
                    self.mode = match std::mem::replace(&mut c.then, Then::Plugin) {
                        Then::Plugin => Mode::Prompt(c.typed.clone()),
                        Then::Market => Mode::MarketPrompt(c.typed.clone()),
                        Then::Entry(market, _) => Mode::Market(market),
                    };
                }
                return Next::Stay;
            }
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
            KeyCode::Char('m') if !self.detail => self.mode = Mode::MarketPrompt(String::new()),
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
        let is_market = matches!(self.mode, Mode::MarketPrompt(_));
        let (Mode::Prompt(text) | Mode::MarketPrompt(text)) = &mut self.mode else {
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
                match (parse_target(&typed, &self.home), is_market) {
                    (Target::Url(url, name), _) => {
                        let then = if is_market { Then::Market } else { Then::Plugin };
                        self.start_job(Job { typed, url, name, rev: Rev::Head, path: None, then });
                    }
                    (Target::Folder(path, _), true) => self.open_market(typed, path, None, None),
                    (Target::Folder(path, name), false) => {
                        match plugins::preview(&self.home, &path, name.as_deref()) {
                            Ok(preview) => {
                                self.notice = None;
                                let from = vec![format!("From {}", path.display())];
                                self.mode = Mode::Confirm {
                                    typed,
                                    preview: Box::new(preview),
                                    path,
                                    name,
                                    from,
                                    _held: None,
                                    market: None,
                                };
                            }
                            // Stay in the prompt with the text, so a typo is fixed, not retyped.
                            Err(why) => self.notice = Some((why, Level::Bad)),
                        }
                    }
                }
            }
            _ => {}
        }
        Next::Stay
    }

    /// Read `base/.claude-plugin/marketplace.json` and show the list; on a
    /// problem, back to the address prompt with the text kept.
    fn open_market(
        &mut self,
        typed: String,
        base: PathBuf,
        held: Option<plugins::Fetched>,
        label: Option<String>,
    ) {
        let label = label.unwrap_or_else(|| base.display().to_string());
        let commit = held.as_ref().map(|f| f.commit.clone());
        match marketplace::read_with(&base, self.protocols) {
            Ok(Some(catalogue)) => {
                self.notice = None;
                self.mode = Mode::Market(Box::new(Market {
                    catalogue,
                    base,
                    _held: held,
                    label,
                    commit,
                    filter: String::new(),
                    sel: 0,
                }));
            }
            Ok(None) => {
                self.notice = Some((
                    "No .claude-plugin/marketplace.json there, so it is not a marketplace.".into(),
                    Level::Bad,
                ));
                self.mode = Mode::MarketPrompt(typed);
            }
            Err(why) => {
                self.notice = Some((why, Level::Bad));
                self.mode = Mode::MarketPrompt(typed);
            }
        }
    }

    fn on_market_key(&mut self, key: KeyEvent) -> Next {
        let Mode::Market(mut m) = std::mem::replace(&mut self.mode, Mode::List) else {
            return Next::Stay;
        };
        self.notice = None;
        let n = m.visible().len();
        match key.code {
            KeyCode::Esc if !m.filter.is_empty() => {
                m.filter.clear();
                m.sel = 0;
            }
            // Leaving drops `m`, which deletes the marketplace's clone.
            KeyCode::Esc => return Next::Stay,
            KeyCode::Up if n > 0 => m.sel = (m.sel + n - 1) % n,
            KeyCode::Down if n > 0 => m.sel = (m.sel + 1) % n,
            KeyCode::PageUp => m.sel = m.sel.saturating_sub(10),
            KeyCode::PageDown if n > 0 => m.sel = (m.sel + 10).min(n - 1),
            KeyCode::Backspace => {
                m.filter.pop();
                m.sel = 0;
            }
            KeyCode::Char(c) if !c.is_control() => {
                m.filter.push(c);
                m.sel = 0;
            }
            KeyCode::Enter => {
                if let Some(entry) = m.picked() {
                    self.pick_entry(m, entry);
                    return Next::Stay;
                }
            }
            _ => {}
        }
        self.mode = Mode::Market(m);
        Next::Stay
    }

    /// Enter on an entry. A refused one says why. One inside the marketplace's
    /// own folder is read in place. One in another repository is cloned at the
    /// commit the marketplace named, then read like any other folder.
    fn pick_entry(&mut self, m: Box<Market>, entry: marketplace::Entry) {
        match entry.source.clone() {
            Source::Refused(why) => {
                self.notice = Some((format!("Cannot install {}: {why}.", entry.name), Level::Bad));
                self.mode = Mode::Market(m);
            }
            Source::Here(rel) => {
                let from = market::provenance(&m, &entry, None);
                let looked = marketplace::inside(&m.base, &rel)
                    .and_then(|dir| {
                        plugins::preview(&self.home, &dir, Some(&entry.name)).map(|p| (dir, p))
                    });
                match looked {
                    Ok((dir, preview)) => {
                        self.mode = Mode::Confirm {
                            typed: String::new(),
                            preview: Box::new(preview),
                            path: dir,
                            name: Some(entry.name),
                            from,
                            _held: None,
                            market: Some(m),
                        };
                    }
                    Err(why) => {
                        self.notice = Some((why, Level::Bad));
                        self.mode = Mode::Market(m);
                    }
                }
            }
            Source::Git { url, rev, path } => {
                self.start_job(Job {
                    typed: String::new(),
                    url,
                    name: Some(entry.name.clone()),
                    rev: rev.clone(),
                    path,
                    then: Then::Entry(m, entry.name),
                });
            }
        }
    }

    fn on_confirm_key(&mut self, key: KeyEvent) -> Next {
        match key.code {
            KeyCode::Esc => {
                // Back one step: the marketplace list if it was picked there.
                self.mode = match std::mem::replace(&mut self.mode, Mode::List) {
                    Mode::Confirm { market: Some(m), .. } => Mode::Market(m),
                    _ => Mode::List,
                };
                self.notice = None;
            }
            KeyCode::Enter => {
                // `_clone` is held to the end of this arm: the files are read from it,
                // and dropping it afterwards deletes the clone.
                let Mode::Confirm { typed, path, name, _held, market, .. } =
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
                        // Back to where it was picked, with the same text.
                        self.mode = match market {
                            Some(m) => Mode::Market(m),
                            None => Mode::Prompt(typed),
                        };
                        self.notice = Some((why, Level::Bad));
                    }
                }
            }
            _ => {}
        }
        Next::Stay
    }

    fn start_job(&mut self, job: Job) {
        let Job { typed, url, name, rev, path, then } = job;
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, result) = mpsc::channel();
        let (home, protocols, flag, address) =
            (self.home.clone(), self.protocols, cancel.clone(), url.clone());
        std::thread::spawn(move || {
            let done = plugins::fetch_rev(
                &home,
                &address,
                &rev,
                path.as_deref(),
                &flag,
                protocols,
                &plugins::LIMITS,
            );
            // Nobody is listening if it was cancelled: the clone is dropped,
            // which deletes it.
            let _ = send.send(done);
        });
        self.notice = None;
        self.mode = Mode::Cloning(Pending { typed, url, name, then, cancel, result });
    }

    /// Called often by the app. Picks up a finished clone.
    pub fn tick(&mut self) {
        let Mode::Cloning(clone) = &self.mode else {
            return;
        };
        let outcome = match clone.result.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the clone stopped unexpectedly".into()),
        };
        let Mode::Cloning(mut clone) = std::mem::replace(&mut self.mode, Mode::List) else {
            return;
        };
        let then = std::mem::replace(&mut clone.then, Then::Plugin);
        match then {
            Then::Market => match outcome {
                Ok(fetched) => {
                    let base = fetched.dir.clone();
                    self.open_market(clone.typed.clone(), base, Some(fetched), Some(clone.url.clone()));
                }
                Err(why) => self.back_to(Mode::MarketPrompt(clone.typed.clone()), why),
            },
            Then::Entry(market, entry_name) => {
                let looked = outcome.and_then(|fetched| {
                    plugins::preview(&self.home, &fetched.dir, Some(&entry_name))
                        .map(|preview| (fetched, preview))
                });
                match looked {
                    Ok((fetched, preview)) => {
                        let entry = market.catalogue.entries.iter().find(|e| e.name == entry_name);
                        let from = entry
                            .map(|e| market::provenance(&market, e, Some(&fetched.commit)))
                            .unwrap_or_default();
                        self.notice = None;
                        self.mode = Mode::Confirm {
                            typed: String::new(),
                            preview: Box::new(preview),
                            path: fetched.dir.clone(),
                            name: Some(entry_name),
                            from,
                            _held: Some(fetched),
                            market: Some(market),
                        };
                    }
                    Err(why) => self.back_to(Mode::Market(market), why),
                }
            }
            Then::Plugin => match outcome {
                Err(why) => self.back_to(Mode::Prompt(clone.typed.clone()), why),
                Ok(fetched) => {
                    // The clone's folder is not the plugin's name; the fetch knows it.
                    let given = clone.name.clone().or_else(|| Some(fetched.name.clone()));
                    match plugins::preview(&self.home, &fetched.dir, given.as_deref()) {
                        Ok(preview) => {
                            let short: String = fetched.commit.chars().take(7).collect();
                            self.mode = Mode::Confirm {
                                typed: clone.typed.clone(),
                                preview: Box::new(preview),
                                path: fetched.dir.clone(),
                                name: given,
                                from: vec![format!("From {}", fetched.url), format!("commit {short}")],
                                _held: Some(fetched),
                                market: None,
                            };
                        }
                        // `fetched` is dropped here: the clone is deleted.
                        Err(why) => self.back_to(Mode::Prompt(clone.typed.clone()), why),
                    }
                }
            },
        }
    }

    fn back_to(&mut self, mode: Mode, why: String) {
        self.mode = mode;
        self.notice = Some((why, Level::Bad));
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

    /// Title, lines, and which line to keep on screen: what the page (page.rs) takes.
    /// In the list on the screen, if there is one: which row is picked, of how many.
    pub fn picking(&self) -> Option<(usize, usize)> {
        let (sel, count) = match &self.mode {
            Mode::List if !self.detail => (self.sel, self.rows.len()),
            Mode::Market(m) => (m.sel, m.visible().len()),
            _ => return None,
        };
        (count > 0).then_some((sel, count))
    }

    pub fn view(&self) -> (String, Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(DIM);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut selected = None;
        if let Mode::Prompt(text) | Mode::MarketPrompt(text) = &self.mode {
            if matches!(self.mode, Mode::MarketPrompt(_)) {
                lines.push(Line::raw(" Open a marketplace: a git address or a folder that holds"));
                lines.push(Line::styled(
                    " .claude-plugin/marketplace.json. Type an https:// URL or a path (~ is your home).",
                    dim,
                ));
            } else if self.offer.as_deref() == Some(text.as_str()) {
                lines.push(Line::raw(" forge is made to work with the quince plugin: skills to clarify, plan, build and review."));
                lines.push(Line::styled(
                    " Enter reads it first and shows what is in it; nothing is copied until you press Enter again. Esc skips. forge asks only once.",
                    dim,
                ));
            } else {
                lines.push(Line::raw(" Install a plugin from a folder or a public git address."));
                lines.push(Line::styled(
                    " Type a path (~ is your home) or an https:// URL. Add \" as some-name\" to name it.",
                    dim,
                ));
            }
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
        } else if let Mode::Market(m) = &self.mode {
            let (market_lines, at) = m.lines();
            lines = market_lines;
            selected = at;
        } else if let Mode::Cloning(clone) = &self.mode {
            lines.push(Line::raw(match &clone.then {
                Then::Market => " Cloning the marketplace, to read its list...".to_owned(),
                Then::Entry(_, name) => format!(" Cloning {name}, to read it before anything is installed..."),
                Then::Plugin => " Cloning, to read it before anything is installed...".to_owned(),
            }));
            lines.push(Line::styled(
                format!(" {}", crate::render::one_line(&clone.url, 92)),
                dim,
            ));
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                " This only downloads files. Nothing in them is run. Esc cancels.",
                dim,
            ));
        } else if let Mode::Confirm { preview, from, .. } = &self.mode {
            self.confirm_lines(&mut lines, preview, from);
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
        let keys = if matches!(self.mode, Mode::Prompt(_) | Mode::MarketPrompt(_)) {
            "Enter look at it · Esc back"
        } else if matches!(self.mode, Mode::Market(_)) {
            "type to filter · ↑↓ · Enter look at it · Esc back"
        } else if matches!(self.mode, Mode::Cloning(_)) {
            "Esc cancel"
        } else if matches!(self.mode, Mode::Confirm { .. }) {
            "Enter install · Esc cancel"
        } else if self.detail {
            "d on/off · u uninstall · Esc back"
        } else {
            "↑↓ · Enter details · d on/off · u uninstall · i install · m market · Esc"
        };
        (format!(" plugins · {keys} "), lines, selected)
    }

    fn confirm_lines(&self, lines: &mut Vec<Line<'static>>, p: &plugins::Preview, from: &[String]) {
        let dim = Style::new().fg(DIM);
        lines.push(Line::styled(
            format!(" Install {}?", p.name),
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
        ));
        for line in from {
            lines.push(Line::styled(format!(" {}", crate::render::one_line(line, 92)), dim));
        }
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

enum Target {
    Folder(PathBuf, Option<String>),
    /// Anything with `scheme://` in front: handed to `plugins::fetch`, which
    /// decides whether the scheme is allowed.
    Url(String, Option<String>),
}

/// `~/x` is the person's home; `... as name` gives the plugin a name. A relative
/// path means relative to where forge was started.
fn parse_target(typed: &str, home: &Path) -> Target {
    let typed = typed.trim();
    let (path, name) = match typed.rsplit_once(" as ") {
        Some((path, name)) => (path.trim(), Some(name.trim().to_owned())),
        None => (typed, None),
    };
    if path.contains("://") {
        return Target::Url(path.to_owned(), name);
    }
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
    Target::Folder(path, name)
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

    // The first-run offer: the install prompt with an address filled in.

    #[test]
    fn an_offer_opens_the_prompt_filled_in_says_why_and_installs_nothing() {
        let home = tempfile::tempdir().unwrap();
        let screen = Plugins::offer(home.path(), "https://example.org/o/quince");
        let shown = text(&screen);
        assert!(shown.contains("https://example.org/o/quince"), "{shown}");
        assert!(shown.contains("quince plugin") && shown.contains("nothing is copied"), "{shown}");
        assert!(shown.contains("asks only once"), "{shown}");
        assert!(!home.path().join(plugins::DIR).exists(), "opening it copied something");
    }

    #[test]
    fn an_offer_goes_back_to_the_list_on_esc_and_the_reason_goes_once_the_text_changes() {
        let home = tempfile::tempdir().unwrap();
        let mut screen = Plugins::offer(home.path(), "https://example.org/o/quince");
        screen.on_key(press(KeyCode::Backspace));
        assert!(!text(&screen).contains("asks only once"), "the explanation is for the address as offered");
        let mut screen = Plugins::offer(home.path(), "https://example.org/o/quince");
        assert_eq!(screen.on_key(press(KeyCode::Esc)), Next::Stay);
        let shown = text(&screen);
        assert!(!shown.contains("asks only once") && !shown.contains("Type a path"), "{shown}");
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

    // Install from a git URL: the clone runs on a thread; the screen polls it.

    fn git(dir: &std::path::Path, args: &[&str]) {
        assert!(std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success());
    }

    fn repo(dir: &std::path::Path, name: &str, skills: &[&str]) -> String {
        let root = source(dir, name, skills, false);
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "x"]);
        format!("file://{}", root.display())
    }

    /// Tick until the clone is done (it is a thread), up to 10 s.
    fn wait_for_clone(screen: &mut Plugins) {
        for _ in 0..250 {
            screen.tick();
            if !text(screen).contains("Cloning") {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        panic!("the clone never finished: {}", text(screen));
    }

    fn scratch(home: &std::path::Path) -> usize {
        std::fs::read_dir(home.join(".forge-agent/tmp")).map_or(0, |d| d.count())
    }

    #[test]
    fn a_git_url_is_cloned_looked_at_and_only_then_copied() {
        let home = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let url = repo(remote.path(), "acme", &["go", "stop"]);
        let mut screen = Plugins::open_with_protocols(home.path(), &["file"]);
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &url);
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        let shown = text(&screen);
        assert!(shown.contains("Install acme"), "{shown}");
        assert!(shown.contains(&url), "the address is shown: {shown}");
        assert!(shown.contains("commit "), "{shown}");
        assert!(shown.contains("acme:go"), "{shown}");
        assert!(!home.path().join(forge::plugins::DIR).join("acme").exists());
        screen.on_key(press(KeyCode::Enter));
        assert!(home.path().join(forge::plugins::DIR).join("acme/skills/go/SKILL.md").exists());
        assert!(text(&screen).contains("Installed acme"), "{}", text(&screen));
        assert_eq!(scratch(home.path()), 0, "the clone is deleted");
    }

    #[test]
    fn esc_at_the_confirmation_of_a_clone_deletes_the_clone_and_installs_nothing() {
        let home = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let url = repo(remote.path(), "acme", &["go"]);
        let mut screen = Plugins::open_with_protocols(home.path(), &["file"]);
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &url);
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        assert_eq!(scratch(home.path()), 1, "held while you decide");
        screen.on_key(press(KeyCode::Esc));
        assert_eq!(scratch(home.path()), 0);
        assert!(!home.path().join(forge::plugins::DIR).join("acme").exists());
    }

    #[test]
    fn closing_the_screen_at_the_confirmation_also_deletes_the_clone() {
        let home = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let url = repo(remote.path(), "acme", &["go"]);
        let mut screen = Plugins::open_with_protocols(home.path(), &["file"]);
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &url);
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        drop(screen);
        assert_eq!(scratch(home.path()), 0);
    }

    #[test]
    fn a_url_that_is_refused_or_fails_goes_back_to_the_prompt_with_the_text_and_the_reason() {
        let home = tempfile::tempdir().unwrap();
        // The program's real setting: https only.
        let mut screen = Plugins::open(home.path());
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, "ssh://git@github.com/o/r");
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        let shown = text(&screen);
        assert!(shown.contains("not allowed"), "{shown}");
        assert!(shown.contains("ssh://git@github.com/o/r"), "{shown}");
        assert_eq!(scratch(home.path()), 0);
    }

    #[test]
    fn esc_while_cloning_goes_back_to_the_prompt_and_nothing_is_left() {
        let home = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let url = repo(remote.path(), "acme", &["go"]);
        let mut screen = Plugins::open_with_protocols(home.path(), &["file"]);
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &url);
        screen.on_key(press(KeyCode::Enter));
        assert!(text(&screen).contains("Cloning"), "{}", text(&screen));
        let Mode::Cloning(clone) = &screen.mode else {
            panic!("not cloning")
        };
        let cancel = clone.cancel.clone();
        screen.on_key(press(KeyCode::Esc));
        assert!(text(&screen).contains(&url), "back at the prompt: {}", text(&screen));
        // Wait for the thread, not for an empty folder: the folder is empty
        // before the thread makes its clone too. The thread holds the other
        // `cancel` until it ends, after it deleted its work.
        for _ in 0..250 {
            if Arc::strong_count(&cancel) == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        assert_eq!(Arc::strong_count(&cancel), 1, "the clone never stopped");
        assert_eq!(scratch(home.path()), 0);
        assert!(!home.path().join(forge::plugins::DIR).join("acme").exists());
    }

    #[test]
    fn a_long_address_still_fits_the_box_while_cloning_and_at_the_confirmation() {
        let home = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let long = "a".repeat(60);
        let url = repo(remote.path(), &long, &["go"]);
        let mut screen = Plugins::open_with_protocols(home.path(), &["file"]);
        screen.on_key(press(KeyCode::Char('i')));
        type_text(&mut screen, &url);
        screen.on_key(press(KeyCode::Enter));
        for line in text(&screen).lines().skip(1) {
            assert!(line.chars().count() <= 98, "cloning {} cols: {line}", line.chars().count());
        }
        wait_for_clone(&mut screen);
        for line in text(&screen).lines().skip(1) {
            assert!(line.chars().count() <= 98, "confirm {} cols: {line}", line.chars().count());
        }
    }

    // The marketplace screen (`m`).

    fn head_of(dir: &std::path::Path) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    struct Market {
        /// The marketplace's own folder (also a git repository).
        dir: std::path::PathBuf,
        url: String,
        other_sha: String,
    }

    /// A marketplace with: `local` (a folder in itself), `far` (another repo,
    /// pinned to a commit), `moving` (the same repo on a branch), `escape` (a
    /// source that goes outside, refused).
    fn market(base: &std::path::Path, description: &str) -> Market {
        let other_url = repo(base, "other", &["stop"]);
        let other_sha = head_of(&base.join("other"));
        let dir = base.join("mkt");
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        source(&dir.join("plugins"), "local", &["go"], false);
        let json = format!(
            r#"{{"name":"demo-market","description":"Demo","owner":{{"name":"Acme"}},"plugins":[
              {{"name":"local","description":"{description}","source":"./plugins/local"}},
              {{"name":"far","description":"pinned","source":{{"source":"url","url":"{other_url}","sha":"{other_sha}"}}}},
              {{"name":"moving","description":"on a branch","source":{{"source":"url","url":"{other_url}","ref":"main"}}}},
              {{"name":"escape","description":"bad","source":"../outside"}}
            ]}}"#
        );
        std::fs::write(dir.join(".claude-plugin/marketplace.json"), json).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "x"]);
        Market { url: format!("file://{}", dir.display()), dir, other_sha }
    }

    /// Open the market screen on `address` and wait for the list.
    fn open_market(home: &std::path::Path, address: &str) -> Plugins {
        let mut screen = Plugins::open_with_protocols(home, &["file"]);
        screen.on_key(press(KeyCode::Char('m')));
        type_text(&mut screen, address);
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        screen
    }

    fn pick(screen: &mut Plugins, name: &str) {
        for _ in 0..8 {
            let (_, lines, sel) = screen.view();
            if let Some(i) = sel
                && lines[i].to_string().contains(name)
            {
                return;
            }
            screen.on_key(press(KeyCode::Down));
        }
        panic!("cannot pick {name}: {}", text(screen));
    }

    #[test]
    fn a_marketplace_folder_lists_its_plugins_and_says_why_one_cannot_be_installed() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "my own folder");
        let screen = open_market(home.path(), &m.dir.display().to_string());
        let shown = text(&screen);
        for want in ["demo-market", "Acme", "local", "far", "moving", "escape", "my own folder"] {
            assert!(shown.contains(want), "{want}: {shown}");
        }
        let escape = shown.lines().find(|l| l.contains("escape")).unwrap();
        assert!(escape.contains("not installable") && escape.contains("outside"), "{escape}");
        assert_eq!(scratch(home.path()), 0, "a folder is read in place; nothing cloned");
    }

    #[test]
    fn a_plugin_in_the_marketplace_folder_installs_under_its_listed_name() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        pick(&mut screen, "local");
        screen.on_key(press(KeyCode::Enter));
        let shown = text(&screen);
        assert!(shown.contains("Install local?"), "{shown}");
        assert!(shown.contains("demo-market"), "says where it came from: {shown}");
        assert!(!home.path().join(forge::plugins::DIR).join("local").exists(), "not yet");
        screen.on_key(press(KeyCode::Enter));
        assert!(home.path().join(forge::plugins::DIR).join("local/skills/go/SKILL.md").exists());
        assert!(text(&screen).contains("Installed local"), "{}", text(&screen));
    }

    #[test]
    fn a_pinned_entry_is_fetched_at_its_commit_and_the_confirmation_names_repo_and_commit() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        pick(&mut screen, "far");
        screen.on_key(press(KeyCode::Enter));
        assert!(text(&screen).contains("Cloning"), "{}", text(&screen));
        wait_for_clone(&mut screen);
        let shown = text(&screen);
        assert!(shown.contains("Install far?"), "named by the marketplace, not the repo: {shown}");
        assert!(shown.contains("file://") && shown.contains("other"), "the repository: {shown}");
        assert!(shown.contains(&m.other_sha[..7]), "the commit: {shown}");
        assert!(shown.contains("pinned"), "{shown}");
        assert!(shown.contains("far:stop"), "{shown}");
        screen.on_key(press(KeyCode::Enter));
        assert!(home.path().join(forge::plugins::DIR).join("far/skills/stop/SKILL.md").exists());
        assert_eq!(scratch(home.path()), 0);
    }

    #[test]
    fn an_entry_on_a_branch_is_marked_as_able_to_change() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        pick(&mut screen, "moving");
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        let shown = text(&screen);
        assert!(shown.contains("not pinned"), "{shown}");
        assert!(!shown.contains("(pinned)"), "{shown}");
    }

    #[test]
    fn a_refused_entry_stays_on_the_list_with_its_reason_and_nothing_is_fetched() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        pick(&mut screen, "escape");
        screen.on_key(press(KeyCode::Enter));
        let shown = text(&screen);
        assert!(shown.contains("demo-market"), "still on the list: {shown}");
        assert!(shown.contains("outside"), "{shown}");
        assert_eq!(scratch(home.path()), 0);
    }

    #[test]
    fn esc_walks_back_one_step_at_a_time_and_the_clones_go_with_it() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.url);
        assert_eq!(scratch(home.path()), 1, "the marketplace's own clone is held");
        pick(&mut screen, "far");
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        assert_eq!(scratch(home.path()), 2);
        screen.on_key(press(KeyCode::Esc)); // confirm -> market list
        assert!(text(&screen).contains("demo-market"), "{}", text(&screen));
        assert_eq!(scratch(home.path()), 1, "the entry's clone is gone, the market's stays");
        screen.on_key(press(KeyCode::Esc)); // list -> plugins
        assert!(!text(&screen).contains("demo-market"), "{}", text(&screen));
        assert_eq!(scratch(home.path()), 0);
        assert!(!home.path().join(forge::plugins::DIR).join("far").exists());
    }

    #[test]
    fn esc_while_an_entry_is_cloning_goes_back_to_the_list() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        pick(&mut screen, "far");
        screen.on_key(press(KeyCode::Enter));
        screen.on_key(press(KeyCode::Esc));
        assert!(text(&screen).contains("demo-market"), "{}", text(&screen));
        for _ in 0..100 {
            if scratch(home.path()) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        assert_eq!(scratch(home.path()), 0);
    }

    #[test]
    fn typing_filters_the_list_and_esc_clears_the_filter_before_it_leaves() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        type_text(&mut screen, "mov");
        let shown = text(&screen);
        assert!(shown.contains("moving"), "{shown}");
        assert!(!shown.contains("escape") && !shown.contains("far "), "{shown}");
        screen.on_key(press(KeyCode::Backspace));
        assert!(text(&screen).contains("mo"), "{}", text(&screen));
        screen.on_key(press(KeyCode::Esc));
        assert!(text(&screen).contains("escape"), "filter cleared, still on the list: {}", text(&screen));
        screen.on_key(press(KeyCode::Esc));
        assert!(!text(&screen).contains("demo-market"));
    }

    #[test]
    fn a_folder_with_no_marketplace_file_goes_back_to_the_prompt_with_the_reason() {
        let home = tempfile::tempdir().unwrap();
        let nothing = tempfile::tempdir().unwrap();
        let screen = open_market(home.path(), &nothing.path().display().to_string());
        let shown = text(&screen);
        assert!(shown.contains("marketplace.json"), "{shown}");
        assert!(shown.contains(&nothing.path().display().to_string()), "the text is kept: {shown}");
    }

    #[test]
    fn an_entry_that_is_already_installed_says_so_and_stays_on_the_list() {
        let home = tempfile::tempdir().unwrap();
        install(home.path(), "local", r#"{"description":"x"}"#, &["a"]);
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), "d");
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        pick(&mut screen, "local");
        screen.on_key(press(KeyCode::Enter));
        let shown = text(&screen);
        assert!(shown.contains("already installed"), "{shown}");
        assert!(shown.contains("demo-market"), "{shown}");
    }

    #[test]
    fn long_text_from_the_file_never_leaves_the_box() {
        let home = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let m = market(base.path(), &"w ".repeat(400));
        let mut screen = open_market(home.path(), &m.dir.display().to_string());
        for line in text(&screen).lines() {
            assert!(line.chars().count() <= 98, "{} cols: {line}", line.chars().count());
        }
        pick(&mut screen, "far");
        screen.on_key(press(KeyCode::Enter));
        wait_for_clone(&mut screen);
        for line in text(&screen).lines() {
            assert!(line.chars().count() <= 98, "{} cols: {line}", line.chars().count());
        }
        let mut list = Plugins::open(home.path());
        for line in text(&list).lines() {
            assert!(line.chars().count() <= 98, "title {} cols: {line}", line.chars().count());
        }
        list.on_key(press(KeyCode::Char('m')));
        for line in text(&list).lines() {
            assert!(line.chars().count() <= 98, "prompt {} cols: {line}", line.chars().count());
        }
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
