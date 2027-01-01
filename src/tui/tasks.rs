//! `/tasks`: the background tasks of every session of this folder, newest first;
//! a window on one, with how it goes and its newest output; its whole log; and
//! stopping it.
//!
//! It reads the folders of the tasks once a second and keeps nothing else, so a
//! task that another screen started or stopped is right here too.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use forge::tasks::{State, Task, Tasks, words};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::runtime::Handle;

use super::watch::{AMBER, DIM, FAINT, GREEN, RED};
use crate::render::one_line;

/// Of an opened log. The whole one is a file, and its path is on the page.
const LOG_LINES: usize = 500;

/// Of the newest output, in the window on one task.
const MOST_SHOWN: usize = 10;
/// What stands right of a command in the list: state, time, name, session.
const STATE_ROOM: usize = 46;

type Key = (String, String);

/// A row of the list.
#[derive(Clone, Copy, PartialEq)]
enum Row {
    /// By its place in `items`.
    Task(usize),
    Earlier,
}

pub struct TaskList {
    sessions: PathBuf,
    /// Only tasks that were started here.
    cwd: PathBuf,
    runtime: Handle,
    /// The session on the screen, if one is.
    here: Option<String>,
    /// The session each belongs to, and the task. The running ones first.
    items: Vec<(String, Task)>,
    /// By name, not by place: a new task moves every row. `None` is the row
    /// that opens and closes the ended ones.
    picked: Option<Key>,
    earlier: bool,
    show: Show,
    stopping: HashSet<Key>,
    /// Why stopping one failed.
    failed: Arc<Mutex<Option<String>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    List,
    One,
    Log,
}

pub enum Next {
    Stay,
    /// A log was opened: show its end.
    Opened,
    Close,
}

impl TaskList {
    pub fn open(sessions: &Path, cwd: &Path, here: Option<&str>, runtime: &Handle) -> Self {
        let mut list = Self {
            sessions: sessions.into(),
            cwd: cwd.into(),
            runtime: runtime.clone(),
            here: here.map(str::to_owned),
            items: Vec::new(),
            picked: None,
            earlier: false,
            show: Show::List,
            stopping: HashSet::new(),
            failed: Arc::default(),
        };
        list.refresh();
        list.earlier = list.running() == 0;
        list.pick(0);
        // Nothing to pick from: straight to the one that runs.
        if let [(_, only)] = list.items.as_slice()
            && only.is_running()
        {
            list.show = Show::One;
        }
        list
    }

    pub fn refresh(&mut self) {
        self.items = forge::tasks::everywhere(&self.sessions);
        // What a call waited for is over with the call.
        self.items.retain(|(_, task)| task.cwd() == self.cwd && (task.is_running() || !task.is_attached()));
        self.items.sort_by_key(|(_, t)| (!t.is_running(), std::cmp::Reverse(t.spec.started)));
        let Self { items, stopping, .. } = self;
        stopping.retain(|key| items.iter().any(|(s, t)| t.is_running() && (s, &t.id) == (&key.0, &key.1)));
        if self.at().is_none() {
            self.show = Show::List;
            self.pick(0);
        }
    }

    fn running(&self) -> usize {
        self.items.iter().take_while(|(_, t)| t.is_running()).count()
    }

    fn rows(&self) -> Vec<Row> {
        let running = self.running();
        let mut rows: Vec<Row> = (0..running).map(Row::Task).collect();
        if running < self.items.len() {
            rows.push(Row::Earlier);
            if self.earlier {
                rows.extend((running..self.items.len()).map(Row::Task));
            }
        }
        rows
    }

    fn at(&self) -> Option<usize> {
        let rows = self.rows();
        rows.iter().position(|row| match (row, &self.picked) {
            (Row::Earlier, None) => true,
            (Row::Task(n), Some((session, id))) => {
                let (s, t) = &self.items[*n];
                s == session && &t.id == id
            }
            _ => false,
        })
    }

    fn pick(&mut self, at: usize) {
        self.picked = match self.rows().get(at) {
            Some(Row::Task(n)) => Some((self.items[*n].0.clone(), self.items[*n].1.id.clone())),
            _ => None,
        };
    }

    /// Whether a log is being read, where the arrows scroll.
    pub fn is_reading(&self) -> bool {
        self.show == Show::Log
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Next {
        let Some(at) = self.at() else {
            return Next::Close;
        };
        let rows = self.rows();
        let count = rows.len();
        match (self.show, key.code) {
            (Show::Log, KeyCode::Esc | KeyCode::Left) => self.show = Show::One,
            (Show::One, KeyCode::Left) => self.show = Show::List,
            (Show::One, KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ')) => return Next::Close,
            (Show::One, KeyCode::Char('l')) => {
                self.show = Show::Log;
                return Next::Opened;
            }
            (Show::List, KeyCode::Esc) => return Next::Close,
            (Show::List, KeyCode::Up) => self.pick((at + count - 1) % count),
            (Show::List, KeyCode::Down) => self.pick((at + 1) % count),
            (Show::List, KeyCode::Enter) => match rows[at] {
                Row::Task(_) => self.show = Show::One,
                Row::Earlier => self.earlier = !self.earlier,
            },
            (_, KeyCode::Char('x')) => {
                if let Row::Task(n) = rows[at] {
                    self.stop(n);
                }
            }
            _ => {}
        }
        Next::Stay
    }

    /// It may take seconds, as the command is asked before it is killed, so it
    /// goes on beside the screen.
    fn stop(&mut self, at: usize) {
        let (session, task) = &self.items[at];
        if !task.is_running() || !self.stopping.insert((session.clone(), task.id.clone())) {
            return;
        }
        let tasks = Tasks::new(&self.sessions, session, PathBuf::new());
        let (id, failed) = (task.id.clone(), self.failed.clone());
        self.runtime.spawn(async move {
            let why = tasks.stop(&id).await.err();
            *failed.lock().unwrap() = why;
        });
    }

    pub fn picking(&self) -> Option<(usize, usize)> {
        (self.show == Show::List).then(|| Some((self.at()?, self.rows().len())))?
    }

    /// `width` and `height`: of a line, and of the pane.
    pub fn view(&self, width: usize, height: u16) -> (String, Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(DIM);
        let Some(at) = self.at() else {
            let text = " Nothing was started in the background in this folder.";
            return (" background · Esc to close ".into(), vec![Line::styled(text, dim)], None);
        };
        let mut failed: Vec<Line> = Vec::new();
        if let Some(why) = &*self.failed.lock().unwrap() {
            failed = vec![Line::raw(""), Line::styled(one_line(why, 300), Style::new().fg(RED))];
        }
        let rows = self.rows();
        if let (Show::One | Show::Log, Row::Task(n)) = (self.show, rows[at]) {
            let (_, task) = &self.items[n];
            let (color, state) = self.state(n);
            let mut lines = vec![Line::styled(
                one_line(&task.spec.command, 1000),
                Style::new().add_modifier(Modifier::BOLD),
            )];
            if self.show == Show::Log {
                lines.push(Line::styled(task.log().display().to_string(), dim));
                lines.push(Line::raw(""));
                let log = task.tail(LOG_LINES);
                lines.extend(log.lines().map(|l| Line::raw(one_line(l, 1000))));
                lines.extend(failed);
                return (format!(" shell {} log · ↑↓ to scroll · x to stop · ← or Esc to go back ", task.id), lines, None);
            }
            let by = if task.spec.person { "you ran it" } else { "the agent ran it" };
            let fact = |name: &str, value: Span<'static>| {
                Line::from(vec![Span::styled(format!("{:<10}", format!("{name}:")), dim), value])
            };
            lines.push(Line::styled(by, dim));
            lines.push(Line::raw(""));
            lines.push(fact("Status", Span::styled(state, Style::new().fg(color))));
            lines.push(fact("Runtime", Span::raw(words(task.took()))));
            lines.push(fact("Command", Span::raw(one_line(&task.spec.command, 1000))));
            lines.push(fact("Log", Span::raw(task.log().display().to_string())));
            lines.push(Line::raw(""));
            lines.push(Line::raw("Output"));
            let room = usize::from(height).saturating_sub(18).clamp(3, MOST_SHOWN);
            lines.extend(window(&task.tail(room), width));
            lines.extend(failed);
            return (
                format!(" shell {} · ← to go back · x to stop · l for the whole log · Enter, Space or Esc to close ", task.id),
                lines,
                None,
            );
        }
        let running = self.running();
        let plural = if running == 1 { "" } else { "s" };
        let mut lines = vec![Line::styled(format!("{running} shell{plural} running"), dim), Line::raw("")];
        let first = lines.len();
        let commands: Vec<String> = self.items.iter().map(|(_, t)| one_line(&t.spec.command, 200)).collect();
        // The states in one column, if a long command leaves the room.
        let longest = commands.iter().map(|c| c.chars().count()).max().unwrap_or(0);
        let column = longest.min(width.saturating_sub(STATE_ROOM).max(12));
        for (row, what) in rows.iter().enumerate() {
            let style = if row == at { Style::new().add_modifier(Modifier::REVERSED) } else { Style::new() };
            let line = match what {
                Row::Earlier => {
                    let sign = if self.earlier { "▾" } else { "▸" };
                    Line::styled(format!("{sign} Earlier ({})", self.items.len() - running), dim)
                }
                Row::Task(n) => {
                    let (session, task) = &self.items[*n];
                    let (color, state) = self.state(*n);
                    let mut command: String = commands[*n].chars().take(column).collect();
                    if command != commands[*n] {
                        command.pop();
                        command.push('…');
                    }
                    let elsewhere = match &self.here {
                        Some(here) if here != session => " · other session",
                        _ => "",
                    };
                    Line::from(vec![
                        Span::styled("● ", Style::new().fg(color)),
                        Span::raw(format!("{command:<column$}   ")),
                        Span::styled(format!("{state} · {} · {}{elsewhere}", words(task.took()), task.id), dim),
                    ])
                }
            };
            lines.push(line.style(style));
        }
        lines.extend(failed);
        let keys = " background · ↑↓ to pick · x to stop · Enter to view · Esc to close ";
        (keys.into(), lines, Some(first + at))
    }

    fn state(&self, at: usize) -> (Color, String) {
        let (session, task) = &self.items[at];
        match &task.state {
            State::Running if self.stopping.contains(&(session.clone(), task.id.clone())) => {
                (AMBER, "stopping".into())
            }
            State::Running => (AMBER, "running".into()),
            State::Ended(end) if end.exit_code == Some(0) && !end.stopped => (GREEN, "done".into()),
            State::Ended(end) if end.stopped => (DIM, "stopped".into()),
            State::Ended(end) => (RED, one_line(&end.words(), 15)),
            State::Lost => (RED, "lost".into()),
        }
    }
}

/// The newest output in a frame.
fn window(output: &str, width: usize) -> Vec<Line<'static>> {
    let frame = Style::new().fg(FAINT);
    let inner = width.saturating_sub(4).max(1);
    let mut lines = vec![Line::styled(format!("╭{}╮", "─".repeat(inner + 2)), frame)];
    let text = if output.trim().is_empty() { "(no output yet)" } else { output };
    let count = text.lines().count();
    for line in text.lines() {
        let mut shown = String::new();
        let mut cells = 0;
        for c in one_line(line, 1000).chars() {
            let wide = Span::raw(c.to_string()).width();
            if cells + wide > inner {
                break;
            }
            shown.push(c);
            cells += wide;
        }
        shown.push_str(&" ".repeat(inner - cells));
        lines.push(Line::from(vec![Span::styled("│ ", frame), Span::raw(shown), Span::styled(" │", frame)]));
    }
    lines.push(Line::styled(format!("╰{}╯", "─".repeat(inner + 2)), frame));
    if !output.trim().is_empty() {
        lines.push(Line::styled(
            format!("Showing {count} line{}", if count == 1 { "" } else { "s" }),
            Style::new().fg(DIM).add_modifier(Modifier::ITALIC),
        ));
    }
    lines
}
