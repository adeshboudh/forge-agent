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

use forge::brand::orbit;
use forge::session::state::session_state;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Padding, Paragraph};

use super::watch::{self, AMBER, DIM, FAINT, GREEN, ME_BG, RED, Sub, Watch};
use crate::render::one_line;

const LIST_WIDTH: u16 = 38;
/// Rows a worker takes in the list: name, brief, figures, and a gap.
const ROW: u16 = 4;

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
                let _ = watch.poll();
                watch.state = session_state(&self.sessions, &kid.info.session).ok();
            }
        }
    }

    /// A click: on the back button, leave.
    pub fn on_click(&self, column: u16, row: u16) -> Next {
        let hit = self.back.get().is_some_and(|r| {
            column >= r.x && column < r.x + r.width && row >= r.y && row < r.y + r.height
        });
        if hit { Next::Close } else { Next::Stay }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        match key.code {
            KeyCode::Esc => return Next::Close,
            KeyCode::Up if !self.kids.is_empty() => {
                self.sel = (self.sel + self.kids.len() - 1) % self.kids.len();
            }
            KeyCode::Down if !self.kids.is_empty() => {
                self.sel = (self.sel + 1) % self.kids.len();
            }
            _ => {}
        }
        Next::Stay
    }

    fn number(kid: &Kid) -> String {
        let n = kid.info.session.rsplit("-sub-").next().unwrap_or("?");
        format!("sub-{n}")
    }

    /// The worker's state in words, its colour, and the mark before it.
    fn state(kid: &Kid, tick: u64) -> (String, ratatui::style::Color, String) {
        match (&kid.watch, kid.info.ok) {
            (_, Some(true)) => ("done".into(), GREEN, "✓".into()),
            (_, Some(false)) => ("failed".into(), RED, "✗".into()),
            (Some(w), None) if watch::is_working(w) => {
                ("working".into(), AMBER, orbit(tick).to_owned())
            }
            (Some(_), None) => ("waiting".into(), DIM, "·".into()),
            (None, None) => ("starting".into(), DIM, "·".into()),
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, tick: u64) {
        let [head, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        let active = self.kids.iter().filter(|k| k.info.ok.is_none()).count();
        // A button back to the main screen, where the header's name was.
        let back = " ◂ main ";
        self.back.set(Some(Rect {
            x: head.x,
            y: head.y,
            width: back.chars().count() as u16,
            height: 1,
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
        let head = Rect {
            x: head.x + back.chars().count() as u16 + 1,
            width: head.width.saturating_sub(back.chars().count() as u16 + 1),
            ..head
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("✦ ", Style::new().fg(watch::GLOW)),
                Span::styled("forge", Style::new().fg(AMBER).add_modifier(Modifier::BOLD)),
                Span::styled("  session ", Style::new().fg(DIM)),
                Span::raw(one_line(&self.parent, 40)),
                Span::styled("  │ ", Style::new().fg(FAINT)),
                Span::styled(
                    format!("{} sub-agents · {active} active", self.kids.len()),
                    Style::new().fg(DIM),
                ),
            ])),
            head,
        );
        let [list, pane] = Layout::horizontal([
            Constraint::Length(LIST_WIDTH.min(body.width / 2)),
            Constraint::Min(0),
        ])
        .areas(body);
        self.draw_list(frame, list, tick);
        self.draw_pane(frame, pane, tick);
    }

    fn draw_list(&self, frame: &mut Frame, area: Rect, tick: u64) {
        let block = Block::new()
            .borders(Borders::RIGHT)
            .border_style(Style::new().fg(FAINT))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let done = self.kids.iter().filter(|k| k.info.ok.is_some()).count();
        let mut lines = vec![
            Line::styled(
                format!("SUBAGENTS ({})", self.kids.len()),
                Style::new().fg(DIM).add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                format!("{} active · {done} done", self.kids.len() - done),
                Style::new().fg(FAINT),
            ),
            Line::raw(""),
        ];
        // Scroll so the selected worker stays on screen.
        let fits = (inner.height.saturating_sub(3) / ROW).max(1) as usize;
        let first = self.sel.saturating_sub(fits - 1);
        for (i, kid) in self.kids.iter().enumerate().skip(first).take(fits) {
            let picked = i == self.sel;
            let (state, color, mark) = Self::state(kid, tick);
            let band = if picked {
                Style::new().bg(ME_BG)
            } else {
                Style::new()
            };
            let width = inner.width as usize;
            let name = format!(
                "{} {} · {}",
                if picked { "▸" } else { " " },
                Self::number(kid),
                kid.info.profile
            );
            let right = format!("{mark} {state}");
            let gap = width
                .saturating_sub(name.chars().count() + right.chars().count())
                .max(1);
            let (tokens, time) = kid
                .watch
                .as_ref()
                .map(|w| {
                    let (_, _, t, time) = watch::gist(w);
                    (t, time)
                })
                .unwrap_or((0, "--:--".into()));
            lines.push(Line::from(vec![
                Span::styled(
                    name,
                    if picked {
                        band.fg(AMBER).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    },
                ),
                Span::styled(" ".repeat(gap), band),
                Span::styled(right, band.fg(color)),
            ]));
            lines.push(Line::styled(
                format!("  {}", one_line(&kid.info.brief, width.saturating_sub(2))),
                Style::new().fg(DIM),
            ));
            lines.push(Line::styled(
                format!("  {} tok · {time}", watch::kmg(tokens)),
                Style::new().fg(FAINT),
            ));
            lines.push(Line::raw(""));
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_pane(&self, frame: &mut Frame, area: Rect, tick: u64) {
        let inner = Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            ..area
        };
        let Some(kid) = self.kids.get(self.sel) else {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::raw(""),
                    Line::styled(
                        "No sub-agents yet. The main agent starts one with spawn_subagent.",
                        Style::new().fg(DIM),
                    ),
                ]),
                inner,
            );
            return;
        };
        let (state, color, mark) = Self::state(kid, tick);
        let (tokens, time) = kid.watch.as_ref().map_or((0, "--:--".to_owned()), |w| {
            let (_, _, t, time) = watch::gist(w);
            (t, time)
        });
        let [title, rest] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(inner);
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(format!("{mark} "), Style::new().fg(color)),
                    Span::styled(
                        format!("{} · {}", Self::number(kid), kid.info.profile),
                        Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("  {state}"), Style::new().fg(color)),
                    Span::styled(
                        format!("  {} tok · {time}", watch::kmg(tokens)),
                        Style::new().fg(FAINT),
                    ),
                ]),
                Line::styled("─".repeat(inner.width as usize), Style::new().fg(FAINT)),
            ]),
            title,
        );
        match &kid.watch {
            Some(w) => watch::draw_transcript(frame, rest, w, tick),
            None => frame.render_widget(
                Paragraph::new(Line::styled("waiting for its log…", Style::new().fg(DIM))),
                rest,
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
        }
    }

    /// A parent that started two sub-agents: one finished, one still going.
    fn two_workers(dir: &Path) -> Watch {
        let call = |id: &str| EventPayload::ToolCall {
            id: id.into(),
            tool: "spawn_subagent".into(),
            args: json!({}),
        };
        let began = |id: &str, n: u32, profile: &str, brief: &str| EventPayload::SubagentStart {
            call_id: id.into(),
            session: format!("p1-sub-{n}"),
            profile: profile.into(),
            brief: brief.into(),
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
        terminal.draw(|f| subs.draw(f, f.area(), 0)).unwrap();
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
        assert!(screen.contains("SUBAGENTS (2)"), "{screen}");
        assert!(screen.contains("1 active · 1 done"), "{screen}");
        assert!(
            screen.contains("sub-1 · explorer") && screen.contains("✓ done"),
            "{screen}"
        );
        assert!(screen.contains("sub-2 · reviewer"), "{screen}");
        // The first is selected: its log is on the right.
        assert!(screen.contains("src/tui/draft.rs:85"), "{screen}");
        assert!(!screen.contains("looking at the diff"), "{screen}");
        // Down: the second worker's log.
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(subs.on_key(key(KeyCode::Down)), Next::Stay));
        let screen = shown(&subs, 120, 24);
        assert!(screen.contains("looking at the diff"), "{screen}");
        // Esc leaves.
        assert!(matches!(subs.on_key(key(KeyCode::Esc)), Next::Close));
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
        assert!(shown(&empty, 120, 24).contains("starts one with spawn_subagent"));
    }
}
