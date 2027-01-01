//! The sub-agents screen (the Stitch mock `forge_tui_subagents`): the workers
//! the main agent has started, listed on the left, and what the selected one
//! is doing on the right.
//!
//! Where the information comes from: the parent's log says a sub-agent began
//! (`subagent.start`, with its session id) and how it ended (the call's
//! `tool.result`); everything it did is in its own session log. So a worker's
//! pane is the same `Watch` the main screen uses, pointed at the child's log.
//!
//! NAIVE: read-only. A child runs inside the parent's process and has no
//! control socket, so it cannot be messaged or stopped from here (the mock
//! has F4 "stop worker" and an input box; those wait for background children,
//! which have their own process). Esc goes back to the main screen.

use std::path::{Path, PathBuf};

use forge::session::state::session_state;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::watch::{self, AMBER, DIM, FAINT, GREEN, ME_BG, RED, Sub, Watch};
use crate::render::one_line;


struct Kid {
    info: Sub,
    /// `None` until its log exists (it is created when the child starts).
    watch: Option<Watch>,
}

pub struct Subs {
    sessions: PathBuf,
    parent: String,
    kids: Vec<Kid>,
    sel: usize,
    /// Where the back button was drawn, for a click.
    back: std::cell::Cell<Option<Rect>>,
    /// The "esc back to main" button on the mode row, when it fits.
    leave: std::cell::Cell<Option<Rect>>,
    /// Where each tab was drawn this frame (worker index, place), for a click.
    tabs: std::cell::RefCell<Vec<(usize, Rect)>>,
    /// The ← and → at the sides of the number row, for a click.
    arrows: std::cell::Cell<[Option<Rect>; 2]>,
    /// What was last copied, said at the right of the header until a key.
    note: Option<String>,
}

pub enum Next {
    Stay,
    Close,
}

impl Subs {
    pub fn open(sessions: &Path, parent: &Watch) -> Self {
        let mut subs = Self {
            sessions: sessions.to_owned(),
            parent: parent.id.clone(),
            kids: Vec::new(),
            sel: 0,
            back: std::cell::Cell::new(None),
            leave: std::cell::Cell::new(None),
            tabs: std::cell::RefCell::new(Vec::new()),
            arrows: std::cell::Cell::new([None; 2]),
            note: None,
        };
        subs.refresh(parent);
        subs
    }

    /// Pick up workers the parent has started since, and read what each has
    /// logged. Called every tick.
    pub fn refresh(&mut self, parent: &Watch) {
        for info in &parent.subagents {
            match self
                .kids
                .iter_mut()
                .find(|k| k.info.call_id == info.call_id)
            {
                Some(kid) => kid.info = info.clone(),
                None => self.kids.push(Kid {
                    info: info.clone(),
                    watch: None,
                }),
            }
        }
        for kid in &mut self.kids {
            if kid.watch.is_none() {
                kid.watch = Watch::new(&self.sessions, &kid.info.session).ok();
            }
            if let Some(watch) = &mut kid.watch {
                watch.shape = parent.shape;
                watch.keys = parent.keys.clone();
                let _ = watch.poll();
                watch.state = session_state(&self.sessions, &kid.info.session).ok();
            }
        }
    }

    /// The selected worker's chat.
    pub fn chat(&self) -> Option<&Watch> {
        self.kids.get(self.sel)?.watch.as_ref()
    }

    pub fn chat_mut(&mut self) -> Option<&mut Watch> {
        self.kids.get_mut(self.sel)?.watch.as_mut()
    }

    /// Where the selected worker's transcript was drawn: the only place text
    /// can be selected with the mouse here.
    pub fn transcript(&self) -> Option<Rect> {
        self.chat()?.transcript.get()
    }

    /// Say something at the right of the header (a copy was made).
    pub fn say(&mut self, text: String) {
        self.note = Some(text);
    }

    /// A click: on a back button, leave; on a number or an arrow, switch.
    /// Everything `on_click` does something to.
    pub(super) fn clickable(&self) -> Vec<Rect> {
        let [left, right] = self.arrows.get();
        let buttons = [self.back.get(), self.leave.get(), left, right];
        let tabs = self.tabs.borrow();
        let fixed = buttons.into_iter().flatten().chain(tabs.iter().map(|t| t.1));
        fixed.chain(self.chat().into_iter().flat_map(Watch::in_chat)).collect()
    }

    pub fn on_click(&mut self, column: u16, row: u16) -> Next {
        let inside = |r: Rect| {
            column >= r.x && column < r.x + r.width && row >= r.y && row < r.y + r.height
        };
        if self.back.get().is_some_and(inside) || self.leave.get().is_some_and(inside) {
            return Next::Close;
        }
        let [left, right] = self.arrows.get();
        if left.is_some_and(inside) {
            return self.on_key(KeyEvent::from(KeyCode::Left));
        }
        if right.is_some_and(inside) {
            return self.on_key(KeyEvent::from(KeyCode::Right));
        }
        let tab = self.tabs.borrow().iter().find(|(_, r)| inside(*r)).map(|t| t.0);
        if let Some(i) = tab {
            self.sel = i;
        }
        Next::Stay
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        self.note = None;
        match key.code {
            KeyCode::Esc => return Next::Close,
            KeyCode::Up | KeyCode::Left if !self.kids.is_empty() => {
                self.sel = (self.sel + self.kids.len() - 1) % self.kids.len();
            }
            KeyCode::Down | KeyCode::Right if !self.kids.is_empty() => {
                self.sel = (self.sel + 1) % self.kids.len();
            }
            _ => {}
        }
        Next::Stay
    }

    fn number(kid: &Kid) -> String {
        kid.info.number()
    }

    /// The worker's state in words, its colour, and the mark before it.
    fn state(kid: &Kid, tick: u64) -> (String, ratatui::style::Color, String) {
        match (&kid.watch, kid.info.ok) {
            (_, Some(true)) => ("done".into(), GREEN, "●".into()),
            (_, Some(false)) => ("failed".into(), RED, "●".into()),
            (Some(w), None) if watch::is_working(w) => {
                ("working".into(), AMBER, if watch::is_lit(tick) { "●" } else { " " }.into())
            }
            (Some(_), None) => ("waiting".into(), DIM, "○".into()),
            (None, None) => ("starting".into(), DIM, "○".into()),
        }
    }

    /// The screen of the Stitch mock `subagents_2`: a header, a strip of tabs
    /// for the workers (← → switch), the selected worker's transcript with
    /// its own side panel, and a footer line that says what this screen is.
    pub fn draw(&self, frame: &mut Frame, area: Rect, tick: u64, side_w: u16) {
        let [head, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        self.draw_header(frame, head);
        let kid = self.kids.get(self.sel);
        // The side panel is the main screen's own, at the width it has there
        // (`side_w`): the worker's figures, files, and the workers.
        let [main, side] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(side_w)]).areas(body);
        let [chat, input, mode] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .areas(main);
        let chat = Rect {
            x: chat.x + 1,
            width: chat.width.saturating_sub(2),
            ..chat
        };
        match kid {
            None => frame.render_widget(
                Paragraph::new(vec![
                    Line::raw(""),
                    Line::styled(
                        "No sub-agents yet. The main agent starts one with subagent.",
                        Style::new().fg(DIM),
                    ),
                ]),
                chat,
            ),
            Some(Kid { watch: Some(w), .. }) => watch::draw_transcript(frame, chat, w, tick),
            // Its log is made when the child starts; until then, all that is
            // known is what the parent told it to do.
            Some(kid) => frame.render_widget(
                Paragraph::new(vec![
                    Line::styled("waiting for its log…", Style::new().fg(DIM)),
                    Line::styled(
                        format!("› {}", one_line(&kid.info.brief, chat.width as usize)),
                        Style::new().fg(FAINT),
                    ),
                ]),
                chat,
            ),
        }
        self.draw_input(frame, input, tick);
        self.draw_mode(frame, mode);
        if side_w > 0 {
            self.draw_side(frame, side, tick);
        }
    }

    /// Row one: the way back, and where this is. Where the main screen has
    /// its header; the mock has `pwd` on the right.
    fn draw_header(&self, frame: &mut Frame, head: Rect) {
        // NOT in the mock: a button for the mouse. Esc is the key.
        let back = " ◂ main ";
        self.back.set(Some(Rect {
            width: back.chars().count() as u16,
            height: 1,
            ..head
        }));
        frame.render_widget(
            Paragraph::new(Span::styled(
                back,
                Style::new()
                    .fg(AMBER)
                    .bg(watch::RAISED)
                    .add_modifier(Modifier::BOLD),
            )),
            head,
        );
        let at = back.chars().count() as u16 + 1;
        let head = Rect {
            x: head.x + at,
            width: head.width.saturating_sub(at),
            ..head
        };
        let mut left = vec![
            Span::styled("✦ ", Style::new().fg(watch::GLOW)),
            Span::styled("forge", Style::new().fg(AMBER).add_modifier(Modifier::BOLD)),
            Span::styled("  session ", Style::new().fg(DIM)),
            Span::raw(one_line(&self.parent, 40)),
            Span::styled("  ·  ", Style::new().fg(FAINT)),
            Span::styled("watching sub-agent ", Style::new().fg(DIM)),
        ];
        if let Some(kid) = self.kids.get(self.sel) {
            left.push(Span::styled(
                Self::number(kid),
                Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
            ));
            left.push(Span::styled(
                format!(" · {}", kid.info.profile),
                Style::new().fg(DIM),
            ));
        } else {
            left.push(Span::styled("none yet", Style::new().fg(DIM)));
        }
        frame.render_widget(Paragraph::new(Line::from(left)), head);
        if let Some(note) = &self.note {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!("{} ", one_line(note, 80)),
                    Style::new().fg(GREEN),
                ))
                .alignment(Alignment::Right),
                head,
            );
        }
    }

    /// At the left end of the mode row: `←  ▸ sub-1   sub-2   sub-3  →`, the
    /// worker numbers between an arrow on each side. Returns the column where
    /// it ends.
    ///
    /// Every number takes the same width (padded to the digits of the
    /// highest, picked or not), so picking another, or going from `sub-9` to
    /// `sub-10`'s neighbours, never moves the arrows: they only move when a
    /// worker is added. Too many to fit scroll, with the same width. Each
    /// number's place, and each arrow's, is kept for a click.
    fn draw_nav(&self, frame: &mut Frame, row: Rect) -> u16 {
        self.tabs.borrow_mut().clear();
        self.arrows.set([None; 2]);
        if self.kids.is_empty() {
            return row.x;
        }
        let digits = self.kids.len().to_string().len();
        let label = |i: usize| {
            let n = Self::number(&self.kids[i]);
            let n = n.trim_start_matches("sub-");
            let mark = if i == self.sel { "▸ " } else { "  " };
            format!(" {mark}sub-{n:>digits$} ")
        };
        let slot = label(0).chars().count() + 1;
        // Room for the group between the arrows (3 cells each, 1 apart).
        let room = (row.width as usize).saturating_sub(8);
        let visible = (room / slot).clamp(1, self.kids.len());
        let first = self
            .sel
            .saturating_sub(visible / 2)
            .min(self.kids.len() - visible);
        let used = (visible * slot - 1) as u16;
        // The left arrow is always the first thing on the row.
        let x0 = row.x + 4;
        let arrow = Style::new().fg(AMBER).add_modifier(Modifier::BOLD);
        let left = Rect {
            x: row.x,
            width: 3,
            ..row
        };
        let right = Rect {
            x: x0 + used + 1,
            width: 3,
            ..row
        };
        self.arrows.set([Some(left), Some(right)]);
        frame.render_widget(Paragraph::new(Span::styled(" ← ", arrow)), left);
        frame.render_widget(Paragraph::new(Span::styled(" → ", arrow)), right);
        for (n, i) in (first..first + visible).enumerate() {
            let text = label(i);
            let rect = Rect {
                x: x0 + (n * slot) as u16,
                width: text.chars().count() as u16,
                ..row
            };
            self.tabs.borrow_mut().push((i, rect));
            frame.render_widget(
                Paragraph::new(Span::styled(
                    text,
                    if i == self.sel {
                        Style::new()
                            .fg(AMBER)
                            .bg(ME_BG)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().fg(DIM)
                    },
                )),
                rect,
            );
        }
        right.x + 3
    }

    /// The input box of the mock, on the worker's colour.
    ///
    /// NAIVE, and NOT as the mock: the mock's box takes messages for the
    /// worker. A worker here runs inside the main agent's process with no
    /// control socket, so there is nobody to send to; the box says so rather
    /// than swallowing what is typed. Background workers, which have their own
    /// process, are what make it live.
    fn draw_input(&self, frame: &mut Frame, area: Rect, tick: u64) {
        let surface = Style::new().bg(watch::RAISED);
        let (title, color) = match self.kids.get(self.sel) {
            Some(kid) => {
                let (state, color, mark) = Self::state(kid, tick);
                (format!(" {mark} {state} "), color)
            }
            None => (String::new(), DIM),
        };
        let block = Block::bordered()
            .style(surface)
            .border_style(Style::new().fg(AMBER))
            .title(Line::styled(title, Style::new().fg(color)).right_aligned());
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("› ", surface.fg(AMBER)),
                Span::styled(
                    "read-only: ask the main agent, it owns this worker",
                    surface.fg(FAINT),
                ),
            ]))
            .block(block),
            area,
        );
    }

    /// The line under the box, laid out as on the main screen: the mode at
    /// the right (the worker's own, drawn by the same function, so it is the
    /// same place and width), and at the left where the main screen has its
    /// button, the worker numbers between their arrows.
    fn draw_mode(&self, frame: &mut Frame, row: Rect) {
        let label = self
            .kids
            .get(self.sel)
            .and_then(|k| k.watch.as_ref())
            .and_then(|w| w.mode())
            .unwrap_or("plan");
        // The sentence about the mode gives way first, as it does there.
        let full = watch::mode_line(label);
        let line = if full.width() as u16 + 30 <= row.width {
            full
        } else {
            watch::mode_line_short(label)
        };
        let room = row.width.saturating_sub(line.width() as u16 + 2);
        // At the very left, the way out: a button, as the one in the header
        // is, saying the key too. The numbers must still all fit after it, so
        // it is the short form, or none, when the row is tight. (Its width
        // depends on the room and the count of workers, never on which one is
        // picked, so the arrows still do not move when switching.)
        let digits = self.kids.len().to_string().len();
        let nav_need = if self.kids.is_empty() {
            0
        } else {
            8 + self.kids.len() * (9 + digits) - 1
        };
        self.leave.set(None);
        let label = [" ◂ esc back to main ", " ◂ esc "]
            .into_iter()
            .find(|l| l.chars().count() + 1 + nav_need <= room as usize);
        let mut at = row.x;
        if let Some(label) = label {
            let rect = Rect {
                width: label.chars().count() as u16,
                ..row
            };
            self.leave.set(Some(rect));
            frame.render_widget(
                Paragraph::new(Span::styled(
                    label,
                    Style::new()
                        .fg(AMBER)
                        .bg(watch::RAISED)
                        .add_modifier(Modifier::BOLD),
                )),
                rect,
            );
            at += rect.width + 1;
        }
        self.draw_nav(
            frame,
            Rect {
                x: at,
                width: (row.x + room).saturating_sub(at),
                ..row
            },
        );
        frame.render_widget(Paragraph::new(line).alignment(Alignment::Right), row);
    }

    /// The right panel, the same as on the main screen, but for the selected
    /// worker: its figures and files.
    fn draw_side(&self, frame: &mut Frame, side: Rect, tick: u64) {
        match self.kids.get(self.sel).and_then(|k| k.watch.as_ref()) {
            Some(w) => watch::draw_sidebar(frame, side, w, tick),
            None => frame.render_widget(
                Block::new()
                    .borders(Borders::LEFT)
                    .border_style(Style::new().fg(FAINT)),
                side,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge::agent::events::{EventPayload, StopReason};
    use forge::session::EventLog;
    use forge::session::store::JsonlSession;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyModifiers;
    use serde_json::json;

    fn log(dir: &Path, id: &str, events: Vec<EventPayload>) {
        let mut session = JsonlSession::create(dir, id).unwrap();
        for payload in events {
            session.append(1, payload).unwrap();
        }
    }

    fn start(input: &str) -> EventPayload {
        EventPayload::RunStart {
            input: input.into(),
            cwd: "/w".into(),
            provider: "fake".into(),
            model: "m".into(),
            context_window: None,
            mode: Some("work".into()),
            effort: None,
        }
    }

    /// A parent that started two sub-agents: one finished, one still going.
    fn two_workers(dir: &Path) -> Watch {
        let call = |id: &str| EventPayload::ToolCall {
            id: id.into(),
            tool: "subagent".into(),
            args: json!({}),
        };
        let began = |id: &str, n: u32, profile: &str, brief: &str| EventPayload::SubagentStart {
            call_id: id.into(),
            session: format!("p1-sub-{n}"),
            profile: profile.into(),
            brief: brief.into(),
            files: Vec::new(),
            locked: Vec::new(),
        };
        log(
            dir,
            "p1",
            vec![
                start("task"),
                call("c1"),
                began("c1", 1, "explorer", "find Draft::paste"),
                EventPayload::ToolResult {
                    id: "c1".into(),
                    ok: true,
                    output: Some("src/tui/draft.rs:85".into()),
                    error: None,
                    duration_ms: 5,
                    truncated: false,
                    site: None,
                    pictures: vec![],
                },
                call("c2"),
                began("c2", 2, "reviewer", "review the diff"),
            ],
        );
        log(
            dir,
            "p1-sub-1",
            vec![
                start("You are the explorer"),
                EventPayload::UserMessage {
                    text: "find Draft::paste".into(),
                },
                EventPayload::AssistantMessage {
                    text: "src/tui/draft.rs:85".into(),
                    is_final: true,
                },
                EventPayload::RunEnd {
                    reason: StopReason::FinalResponse,
                },
            ],
        );
        log(
            dir,
            "p1-sub-2",
            vec![
                start("You are the reviewer"),
                EventPayload::UserMessage {
                    text: "review the diff".into(),
                },
                EventPayload::AssistantMessage {
                    text: "looking at the diff".into(),
                    is_final: false,
                },
            ],
        );
        let mut parent = Watch::new(dir, "p1").unwrap();
        parent.poll().unwrap();
        parent
    }

    fn shown(subs: &Subs, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| subs.draw(f, f.area(), 0, 38)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_list_has_each_worker_with_its_state_and_the_pane_shows_the_selected_ones_log() {
        let dir = tempfile::tempdir().unwrap();
        let parent = two_workers(dir.path());
        assert_eq!(parent.subagents.len(), 2);
        let mut subs = Subs::open(dir.path(), &parent);
        let screen = shown(&subs, 120, 24);
        // Under the box: an arrow each side, the numbers between, one picked.
        let nav = screen
            .lines()
            .find(|l| l.contains("▸ sub-1"))
            .unwrap_or_else(|| panic!("{screen}"));
        assert!(nav.contains('←') && nav.contains('→'), "{nav}");
        assert!(nav.contains("sub-2") && !nav.contains("explorer"), "{nav}");
        // On the mode row: the worker's own mode at the right, as on the
        // main screen. (The fixture's workers log `work`; real ones, `plan`.)
        assert!(nav.contains("▌ work"), "{nav}");
        assert!(nav.find('←') < nav.find("▌ work"), "{nav}");
        assert!(!screen.contains("switch"), "{screen}");
        // The way out is a button before the numbers, as at 160 columns.
        let wide = shown(&subs, 160, 24);
        let row = wide.lines().find(|l| l.contains("◂ esc back to main")).unwrap();
        assert!(row.find("◂ esc").unwrap() < row.find('←').unwrap(), "{row}");
        // It is a button: a click on it leaves; the gap after it does not (the arrow comes next).
        let button = subs.leave.get().unwrap();
        assert!(matches!(subs.on_click(button.x + 3, button.y), Next::Close));
        assert!(matches!(
            subs.on_click(button.x + button.width, button.y),
            Next::Stay
        ));
        // The side panel has no list of workers: that is the row's job.
        assert!(!screen.contains("SUB-AGENTS"), "{screen}");
        assert!(screen.contains("watching sub-agent sub-1 · explorer"), "{screen}");
        // The first is selected: its log is on the right.
        assert!(screen.contains("src/tui/draft.rs:85"), "{screen}");
        assert!(!screen.contains("looking at the diff"), "{screen}");
        // Down: the second worker's log.
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(subs.on_key(key(KeyCode::Down)), Next::Stay));
        let screen = shown(&subs, 120, 24);
        assert!(screen.contains("looking at the diff"), "{screen}");
        assert!(shown(&subs, 120, 24).contains("▸ sub-2"));
        // Left and Right switch the same way, wrapping round.
        subs.on_key(key(KeyCode::Right));
        assert!(shown(&subs, 120, 24).contains("src/tui/draft.rs:85"));
        subs.on_key(key(KeyCode::Left));
        assert!(shown(&subs, 120, 24).contains("looking at the diff"));
        // A click on a tab switches to it.
        let tab = subs.tabs.borrow().first().map(|t| t.1).unwrap();
        subs.on_click(tab.x + 2, tab.y);
        assert!(shown(&subs, 120, 24).contains("▸ sub-1"));
        // Switching moves the picked number, never the arrows.
        let before = subs.arrows.get();
        subs.on_key(key(KeyCode::Left));
        shown(&subs, 120, 24);
        assert_eq!(subs.arrows.get(), before);
        subs.on_key(key(KeyCode::Right));
        shown(&subs, 120, 24);
        // The arrows are buttons too.
        let right = subs.arrows.get()[1].unwrap();
        subs.on_click(right.x + 1, right.y);
        assert!(shown(&subs, 120, 24).contains("▸ sub-2"));
        // Esc leaves.
        assert!(matches!(subs.on_key(key(KeyCode::Esc)), Next::Close));
    }

    #[test]
    fn the_arrows_stay_put_from_sub_1_to_sub_12() {
        let dir = tempfile::tempdir().unwrap();
        let parent = two_workers(dir.path());
        let mut subs = Subs::open(dir.path(), &parent);
        subs.kids = (1..=12)
            .map(|n| Kid {
                info: Sub {
                    call_id: format!("c{n}"),
                    session: format!("p1-sub-{n}"),
                    profile: "explorer".into(),
                    brief: String::new(),
                    ok: None,
                },
                watch: None,
            })
            .collect();
        let mut at = Vec::new();
        for sel in [0, 8, 9, 11] {
            subs.sel = sel;
            let screen = shown(&subs, 120, 24);
            assert!(screen.contains(&format!("▸ sub-{:>2}", sel + 1)), "{screen}");
            at.push(subs.arrows.get());
        }
        assert!(at.windows(2).all(|w| w[0] == w[1]), "{at:?}");
    }

    #[test]
    fn a_worker_whose_log_is_not_there_yet_says_so_and_no_workers_says_how_to_get_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut parent = two_workers(dir.path());
        std::fs::remove_file(forge::session::store::log_path(dir.path(), "p1-sub-2")).unwrap();
        let subs = Subs::open(dir.path(), &parent);
        let mut subs = subs;
        subs.sel = 1;
        assert!(shown(&subs, 120, 24).contains("waiting for its log"));
        parent.subagents.clear();
        let empty = Subs::open(dir.path(), &parent);
        assert!(shown(&empty, 120, 24).contains("starts one with subagent"));
    }
}
