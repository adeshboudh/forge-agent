//! The fleet view: every session, what each is doing, and the machine's load.
//!
//! ratatui is immediate mode: nothing on screen is a live object. Each frame
//! `draw` rebuilds every widget from `View`, and ratatui diffs against the
//! previous frame to decide which cells to write. So there is no "update the
//! row" code anywhere, only "change `View`, draw again".
//!
//! The view holds no session state of its own. Sessions are their logs
//! (ARCHITECTURE.md section 12), so every refresh re-reads them.

use std::time::SystemTime;

use forge::session::list::Listed;
use forge::session::state::SessionState;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Row, Table, TableState, Wrap};

use super::metrics::{Reading, format_ram};
use crate::render::{age, one_line};

#[derive(Default)]
pub struct View {
    sessions: Vec<Listed>,
    /// An id, not a row number: the list is sorted by last write, so a busy
    /// session moves up between refreshes and a row number would follow the
    /// wrong session.
    selected_id: Option<String>,
    reading: Reading,
    /// The last refresh failed. The old list stays up, because a flaky read
    /// should not blank the screen.
    error: Option<String>,
}

impl View {
    pub fn refresh(&mut self, listed: Result<Vec<Listed>, String>, reading: Reading) {
        self.reading = reading;
        match listed {
            Ok(sessions) => {
                self.sessions = sessions;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        // A vanished selection falls back to the top row.
        if self.selected_index().is_none() {
            self.selected_id = self.sessions.first().map(|s| s.id.clone());
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let id = self.selected_id.as_ref()?;
        self.sessions.iter().position(|s| &s.id == id)
    }

    /// Stops at both ends rather than wrapping: a list you can fall off the
    /// bottom of and land at the top is disorienting.
    pub fn move_selection(&mut self, delta: isize) {
        let Some(last) = self.sessions.len().checked_sub(1) else {
            return;
        };
        let from = self.selected_index().unwrap_or(0);
        let to = from.saturating_add_signed(delta).min(last);
        self.selected_id = Some(self.sessions[to].id.clone());
    }
}

fn state_style(state: SessionState) -> Style {
    let color = match state {
        SessionState::Running => Color::Green,
        SessionState::WaitingApproval | SessionState::Interrupted => Color::Yellow,
        SessionState::Failed => Color::Red,
        SessionState::Completed | SessionState::Cancelled => Color::DarkGray,
    };
    Style::new().fg(color)
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn count(view: &View, wanted: SessionState) -> usize {
    view.sessions
        .iter()
        .filter(|s| s.summary.as_ref().is_ok_and(|sum| sum.state == wanted))
        .count()
}

pub fn draw(frame: &mut Frame, view: &View, now: SystemTime) {
    let [header, body, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    draw_header(frame, header, view);
    let [list, detail] =
        Layout::horizontal([Constraint::Percentage(62), Constraint::Min(0)]).areas(body);
    draw_sessions(frame, list, view, now);
    draw_detail(frame, detail, view);
    draw_status(frame, status, view);
}

fn draw_header(frame: &mut Frame, area: Rect, view: &View) {
    let mut right = vec![Span::styled(
        format!("{} sessions", view.sessions.len()),
        dim(),
    )];
    for (n, label, state) in [
        (
            count(view, SessionState::WaitingApproval),
            "waiting approval",
            SessionState::WaitingApproval,
        ),
        (
            count(view, SessionState::Running),
            "running",
            SessionState::Running,
        ),
    ] {
        if n > 0 {
            right.push(Span::styled(" · ", dim()));
            right.push(Span::styled(format!("{n} {label}"), state_style(state)));
        }
    }
    if let Some(error) = &view.error {
        right.push(Span::styled(" · ", dim()));
        right.push(Span::styled(
            one_line(error, 60),
            Style::new().fg(Color::Red),
        ));
    }
    let left = Line::from(vec![
        Span::styled(
            "forge",
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" · fleet", dim()),
    ]);
    frame.render_widget(Paragraph::new(left), area);
    frame.render_widget(
        Paragraph::new(Line::from(right)).alignment(Alignment::Right),
        area,
    );
}

fn draw_sessions(frame: &mut Frame, area: Rect, view: &View, now: SystemTime) {
    let rows = view.sessions.iter().map(|listed| {
        let age = age(now.duration_since(listed.modified).unwrap_or_default());
        let id = one_line(&listed.id, 24);
        match &listed.summary {
            Ok(s) => Row::new(vec![
                Line::from(id),
                Line::from(vec![
                    Span::styled("● ", state_style(s.state)),
                    Span::raw(s.state.label()),
                ]),
                Line::from(age),
                Line::from(one_line(s.prompt.as_deref().unwrap_or(""), 200)),
            ]),
            Err(_) => Row::new(vec![
                Line::from(id),
                Line::from(Span::styled("● unreadable", Style::new().fg(Color::Red))),
                Line::from(age),
                Line::from(""),
            ]),
        }
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(20),
            Constraint::Length(18),
            Constraint::Length(5),
            Constraint::Min(8),
        ],
    )
    .header(Row::new(["ID", "STATE", "AGE", "PROMPT"]).style(dim().add_modifier(Modifier::BOLD)))
    .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
    .block(Block::bordered().title("Sessions"));
    let mut state = TableState::default().with_selected(view.selected_index());
    frame.render_stateful_widget(table, area, &mut state);
}

fn draw_detail(frame: &mut Frame, area: Rect, view: &View) {
    let block = Block::bordered().title("Selected");
    let Some(listed) = view.selected_index().map(|i| &view.sessions[i]) else {
        frame.render_widget(
            Paragraph::new("no sessions").style(dim()).block(block),
            area,
        );
        return;
    };
    let field = |name: &str, value: String| {
        Line::from(vec![
            Span::styled(format!("{name:<7}"), dim()),
            Span::raw(value),
        ])
    };
    let lines = match &listed.summary {
        Ok(s) => vec![
            field("id", one_line(&listed.id, 80)),
            field("state", s.state.label().to_owned()),
            field("cwd", one_line(s.cwd.as_deref().unwrap_or("-"), 200)),
            field("prompt", one_line(s.prompt.as_deref().unwrap_or("-"), 400)),
        ],
        Err(e) => vec![
            field("id", one_line(&listed.id, 80)),
            field("error", one_line(&e.to_string(), 400)),
        ],
    };
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

fn metrics_text(reading: &Reading) -> String {
    let cpu = reading
        .cpu_percent
        .map_or("--".to_owned(), |p| format!("{p}%"));
    let ram = reading.ram.map_or("--".to_owned(), format_ram);
    format!("cpu {cpu}  ram {ram} ")
}

fn draw_status(frame: &mut Frame, area: Rect, view: &View) {
    let metrics = metrics_text(&view.reading);
    let [keys, load] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(metrics.chars().count() as u16),
    ])
    .areas(area);
    let cap = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    let mut spans = Vec::new();
    for (key, label) in [("j/k", "select"), ("q", "quit")] {
        spans.push(Span::styled(format!(" {key} "), cap));
        spans.push(Span::styled(format!(" {label}  "), dim()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), keys);
    frame.render_widget(Paragraph::new(metrics).style(dim()), load);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::metrics::Ram;
    use forge::session::state::Summary;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::Duration;

    fn listed(id: &str, state: SessionState, prompt: &str) -> Listed {
        Listed {
            id: id.into(),
            modified: SystemTime::UNIX_EPOCH,
            summary: Ok(Summary {
                state,
                cwd: Some("/work/api".into()),
                prompt: Some(prompt.into()),
            }),
        }
    }

    fn screen(view: &View, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(90);
        terminal.draw(|f| draw(f, view, now)).unwrap();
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

    fn two_sessions() -> View {
        let mut view = View::default();
        view.refresh(
            Ok(vec![
                listed(
                    "1111-1",
                    SessionState::WaitingApproval,
                    "fix the retry test",
                ),
                listed("2222-2", SessionState::Running, "bump the deps"),
            ]),
            Reading {
                cpu_percent: Some(12),
                ram: Some(Ram {
                    used_kb: 6_000_000,
                    total_kb: 16_000_000,
                }),
            },
        );
        view
    }

    #[test]
    fn the_screen_shows_the_sessions_the_counts_and_the_load() {
        let screen = screen(&two_sessions(), 100, 10);
        println!("{screen}");
        assert!(screen.contains("2 sessions · 1 waiting approval · 1 running"));
        assert!(screen.contains("fix the retry test"));
        assert!(screen.contains("● waiting_approval"));
        assert!(
            screen.contains("1m"),
            "age is relative to `now`: 90 s is 1m"
        );
        assert!(screen.contains("cpu 12%  ram 5.7/15.3G"));
    }

    #[test]
    fn an_unread_figure_shows_dashes_not_zero() {
        let mut view = two_sessions();
        view.refresh(Ok(vec![]), Reading::default());
        assert!(screen(&view, 100, 6).contains("cpu --  ram --"));
    }

    #[test]
    fn selection_follows_the_session_when_the_order_changes() {
        let mut view = two_sessions();
        view.move_selection(1);
        assert_eq!(view.selected_id.as_deref(), Some("2222-2"));
        // 2222-2 just wrote, so it sorts first now.
        view.refresh(
            Ok(vec![
                listed("2222-2", SessionState::Running, "bump the deps"),
                listed(
                    "1111-1",
                    SessionState::WaitingApproval,
                    "fix the retry test",
                ),
            ]),
            Reading::default(),
        );
        assert_eq!(view.selected_index(), Some(0));
    }

    #[test]
    fn selection_stops_at_both_ends() {
        let mut view = two_sessions();
        view.move_selection(-1);
        assert_eq!(view.selected_index(), Some(0));
        view.move_selection(5);
        assert_eq!(view.selected_index(), Some(1));
    }

    #[test]
    fn a_failed_refresh_keeps_the_old_list_and_says_why() {
        let mut view = two_sessions();
        view.refresh(Err("permission denied".into()), Reading::default());
        let screen = screen(&view, 110, 8);
        assert!(screen.contains("fix the retry test"));
        assert!(screen.contains("permission denied"));
    }

    #[test]
    fn model_text_cannot_inject_terminal_control_sequences() {
        let mut view = View::default();
        view.refresh(
            Ok(vec![listed(
                "3333-3",
                SessionState::Running,
                "\u{1b}[2Jhello\u{202e}",
            )]),
            Reading::default(),
        );
        let screen = screen(&view, 100, 8);
        assert!(!screen.contains('\u{1b}'));
        assert!(!screen.contains('\u{202e}'));
    }
}
