//! The agent's to-do list on the screen: in the side panel, as one line above the
//! input box where there is no room for the panel, and as a page (`/todos`).

use std::collections::HashMap;
use std::time::Duration;

use forge::tasks::words;
use forge::tools::todo_write::{TodoItem, TodoStatus};
use jiff::Timestamp;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;

use super::ask::wrap;
use crate::render::one_line;
use super::watch::{AMBER, DIM, FAINT, GREEN, RED, bar};

/// The latest list, and how long each item was the one being worked on.
///
/// The time is that between the events of the log, so it costs no tokens and is
/// the same when the session is opened again. Between two runs it stands still.
/// NAIVE: an item is known by its text, so one that is reworded starts at zero.
#[derive(Default)]
pub struct Todos {
    pub items: Vec<TodoItem>,
    /// A list that was sent, until its result says that it was accepted.
    call: Option<(String, Vec<TodoItem>)>,
    spent: HashMap<String, Duration>,
    /// Since when the current item has been worked on, if it is now.
    since: Option<Timestamp>,
}

impl Todos {
    pub fn called(&mut self, id: &str, args: &Value) {
        let items = serde_json::from_value(args["items"].clone()).ok();
        self.call = items.map(|items| (id.to_owned(), items));
    }

    /// The result of any call; `at` is when it came.
    pub fn result(&mut self, id: &str, ok: bool, at: Option<Timestamp>) {
        let Some((_, items)) = self.call.take_if(|(call, _)| call == id) else {
            return;
        };
        if ok {
            self.pause(at);
            self.items = items;
            self.spent.retain(|text, _| self.items.iter().any(|i| &i.content == text));
            self.resume(at);
        }
    }

    pub fn resume(&mut self, at: Option<Timestamp>) {
        self.since = at.filter(|_| self.current().is_some());
    }

    pub fn pause(&mut self, at: Option<Timestamp>) {
        if let (Some(since), Some(at)) = (self.since.take(), at)
            && let Some(text) = self.current().map(|i| i.content.clone())
        {
            *self.spent.entry(text).or_default() += between(since, at);
        }
    }

    fn current(&self) -> Option<&TodoItem> {
        self.items.iter().find(|i| i.status == TodoStatus::InProgress)
    }

    /// `None` if nobody knows, or for less than a second.
    pub fn took(&self, item: &TodoItem, now: Option<Timestamp>) -> Option<Duration> {
        let mut took = self.spent.get(&item.content).copied().unwrap_or_default();
        if item.status == TodoStatus::InProgress
            && let (Some(since), Some(now)) = (self.since, now)
        {
            took += between(since, now);
        }
        (took >= Duration::from_secs(1)).then_some(took)
    }
}

fn between(from: Timestamp, to: Timestamp) -> Duration {
    Duration::try_from(to.duration_since(from)).unwrap_or_default()
}

/// What the check of an item last showed, since the last edit of a file.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Check {
    NotRun,
    Running,
    Passed,
    Failed,
}

/// An item with what the log says about it.
pub struct Shown<'a> {
    pub item: &'a TodoItem,
    pub check: Option<Check>,
    pub took: Option<Duration>,
}

impl Shown<'_> {
    fn is_done(&self) -> bool {
        self.item.status == TodoStatus::Completed
    }

    /// `lit` is false while the dot of the current item is off: it blinks.
    fn dot(&self, lit: bool) -> Span<'static> {
        match self.item.status {
            TodoStatus::Completed => Span::styled("● ", Style::new().fg(GREEN)),
            TodoStatus::InProgress if lit => Span::styled("● ", Style::new().fg(AMBER)),
            TodoStatus::InProgress => Span::raw("  "),
            TodoStatus::Pending => Span::styled("○ ", Style::new().fg(DIM)),
        }
    }

    fn style(&self) -> Style {
        match self.item.status {
            TodoStatus::Completed => Style::new().fg(FAINT).add_modifier(Modifier::CROSSED_OUT),
            TodoStatus::InProgress => Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
            TodoStatus::Pending => Style::new(),
        }
    }

    /// At most `most` lines of text, the time after the last one.
    fn lines(&self, width: usize, most: usize, lit: bool) -> Vec<Line<'static>> {
        let room = width.saturating_sub(2).max(1);
        let time = self.took.map(|t| format!(" · {}", words(t))).unwrap_or_default();
        let mut text = wrap(&one_line(&self.item.content, 200), room);
        let cut = text.len() > most;
        text.truncate(most);
        let free = room.saturating_sub(time.chars().count());
        let fits = |line: &String| line.chars().count() <= free;
        if !cut && text.len() < most && !text.last().is_some_and(fits) {
            text.push(String::new());
        } else if let Some(last) = text.last_mut()
            && (cut || !fits(last))
        {
            *last = last.chars().take(free.saturating_sub(1)).collect();
            last.truncate(last.trim_end().len());
            last.push('…');
        }
        let count = text.len();
        let lines = text.into_iter().enumerate().map(|(n, line)| {
            let empty = line.is_empty();
            let mut spans = vec![if n == 0 { self.dot(lit) } else { Span::raw("  ") }, Span::styled(line, self.style())];
            if n + 1 == count {
                let time = if empty { time.trim_start_matches(" · ").to_owned() } else { time.clone() };
                spans.push(Span::styled(time, Style::new().fg(DIM)));
            }
            Line::from(spans)
        });
        lines.collect()
    }

    fn rows(&self, width: usize, lit: bool) -> Vec<Line<'static>> {
        let mut rows = self.lines(width, 2, lit);
        // The other results can wait for the page; this one needs work.
        if self.check == Some(Check::Failed) && !self.is_done() {
            let command = self.item.check.as_deref().unwrap_or_default();
            let text = format!("check failed: {}", one_line(command, 200));
            rows.push(Line::styled(format!("  {}", cut(&text, width.saturating_sub(2))), Style::new().fg(RED)));
        }
        rows
    }
}

fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(width.saturating_sub(1)).collect();
    short.push('…');
    short
}

fn count(list: &[Shown]) -> (usize, usize) {
    (list.iter().filter(|s| s.is_done()).count(), list.len())
}

/// The list in the side panel. Returns its first line, which opens the page.
///
/// NAIVE: no scrolling. What does not fit is counted, and the page has it all.
pub fn draw(frame: &mut Frame, area: Rect, list: &[Shown], lit: bool) -> Rect {
    let width = (area.width as usize).saturating_sub(2).max(1);
    let (done, all) = count(list);
    let faint = Style::new().fg(FAINT);
    let title = format!("TODO {done}/{all}  ");
    let cells = width.saturating_sub(title.chars().count()).min(BAR);
    let mut head = vec![Span::styled(title, faint)];
    if cells >= 4 {
        head.extend(bar(done as f64 / all.max(1) as f64, cells, GREEN));
    }

    let items: Vec<Vec<Line>> = list.iter().map(|s| s.rows(width, lit)).collect();
    let room = area.height as usize - 1;
    let total: usize = items.iter().map(Vec::len).sum();
    let mut lines = vec![Line::from(head)];
    if total <= room {
        lines.extend(items.into_iter().flatten());
    } else {
        // A line says how many are missing. Finished items go first, from the
        // top, then those before the one being worked on.
        let room = room.saturating_sub(1);
        let fits = |from: usize, to: usize| items[from..to].iter().map(Vec::len).sum::<usize>() <= room;
        let now = list.iter().position(|s| s.item.status == TodoStatus::InProgress);
        let now = now.or_else(|| list.iter().position(|s| !s.is_done())).unwrap_or(0);
        let mut first = 0;
        while first < now && (list[first].is_done() && !fits(first, items.len()) || !fits(first, now + 1)) {
            first += 1;
        }
        let end = (first + 1..=items.len()).rev().find(|&end| fits(first, end)).unwrap_or(first + 1);
        let open = |part: &[Shown]| part.iter().filter(|s| !s.is_done()).count();
        let missing = open(&list[..first]) + open(&list[end..]);
        lines.extend(items.into_iter().take(end).skip(first).flatten().take(room));
        if missing > 0 {
            lines.push(Line::styled(format!("  +{missing} more"), faint));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
    Rect { height: 1, ..area }
}

/// The widest the progress bar gets.
const BAR: usize = 24;

/// Whether the one line above the box has something to say.
pub fn is_open(items: &[TodoItem]) -> bool {
    items.iter().any(|i| i.status != TodoStatus::Completed)
}

/// The item being worked on, or the next one, and how far along the list is.
pub fn draw_line(frame: &mut Frame, area: Rect, list: &[Shown], lit: bool) {
    let now = list.iter().find(|s| s.item.status == TodoStatus::InProgress);
    let Some(shown) = now.or_else(|| list.iter().find(|s| !s.is_done())) else {
        return;
    };
    let (done, all) = count(list);
    let mut rest = format!(" · {done}/{all}");
    if let Some(took) = shown.took {
        rest += &format!(" · {}", words(took));
    }
    let room = (area.width as usize).saturating_sub(2 + rest.chars().count());
    let text = cut(&one_line(&shown.item.content, 200), room);
    let spans = vec![shown.dot(lit), Span::styled(text, shown.style()), Span::styled(rest, Style::new().fg(DIM))];
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The page: whole texts, and every check with how it stands.
pub fn page(list: &[Shown], width: usize, lit: bool) -> (String, Vec<Line<'static>>) {
    let dim = Style::new().fg(DIM);
    let title = " to-do · Esc to close ".to_owned();
    if list.is_empty() {
        return (title, vec![Line::styled("The agent has made no to-do list.", dim)]);
    }
    let (done, all) = count(list);
    let mut head = vec![Span::styled(format!("{done} of {all} done  "), dim)];
    head.extend(bar(done as f64 / all as f64, BAR, GREEN));
    let mut lines = vec![Line::from(head), Line::raw("")];
    for shown in list {
        lines.extend(shown.lines(width, usize::MAX, lit));
        if let (Some(check), Some(command)) = (shown.check, &shown.item.check) {
            let (color, says): (Color, _) = match check {
                Check::NotRun => (DIM, "not run since the last edit"),
                Check::Running => (AMBER, "running"),
                Check::Passed => (GREEN, "passed"),
                Check::Failed => (RED, "failed"),
            };
            // The result first: the command may be cut.
            let room = width.saturating_sub("  check  · ".len() + says.len());
            lines.push(Line::from(vec![
                Span::styled("  check ", dim),
                Span::styled(says, Style::new().fg(color)),
                Span::styled(format!(" · {}", cut(&one_line(command, 1000), room)), dim),
            ]));
        }
    }
    (title, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(second: i64) -> Option<Timestamp> {
        Timestamp::from_second(second).ok()
    }

    fn set(todos: &mut Todos, second: i64, items: &[(&str, &str)]) {
        let items = items.iter().enumerate();
        let items = items.map(|(n, (status, text))| json!({"id": n.to_string(), "content": text, "status": status}));
        todos.called("c", &json!({"items": items.collect::<Vec<_>>()}));
        todos.result("another", true, at(second));
        todos.result("c", true, at(second));
    }

    #[test]
    fn an_item_has_the_time_it_was_worked_on_and_not_that_between_two_runs() {
        let mut todos = Todos::default();
        set(&mut todos, 100, &[("in_progress", "a"), ("pending", "b")]);
        let took = |t: &Todos, n: usize, now| t.took(&t.items[n], at(now)).map(|d| d.as_secs());
        assert_eq!((took(&todos, 0, 130), took(&todos, 1, 130)), (Some(30), None));
        set(&mut todos, 140, &[("completed", "a"), ("in_progress", "b")]);
        assert_eq!((took(&todos, 0, 150), took(&todos, 1, 150)), (Some(40), Some(10)));
        todos.pause(at(160));
        assert_eq!(took(&todos, 1, 9000), Some(20), "the run is over");
        todos.resume(at(9000));
        assert_eq!(took(&todos, 1, 9005), Some(25));
        // The same id with another text is another item.
        set(&mut todos, 9010, &[("in_progress", "new plan")]);
        assert_eq!(took(&todos, 0, 9013), Some(3));
    }
}
