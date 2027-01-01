//! A page in the place of the chat: what `/sessions`, `/model`, `/skills`,
//! `/plugins`, `/help` and the like draw their lines in. It looks like the
//! settings (config.rs): a rule, the name, the lines, the keys at the bottom.
//!
//! These were boxes over the chat, 100 columns wide, and a line too long for
//! that was cut. The pane is narrower, beside the side panel, so text wraps
//! here; only the rows of a list stay one line each, so that a row is a place
//! to click.
//!
//! A screen hands over a title whose parts are split by ` · `, its name and then
//! its keys, and knows nothing of sizes or scrolling.

use std::cell::{Cell, RefCell};
use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::select::contains;
use super::watch::{AMBER, DIM, FAINT, ME_BG};

/// Left of the text: a space and the mark of the picked row.
const GUTTER: u16 = 2;

/// What a screen wants shown.
pub(super) struct Content {
    pub title: String,
    pub lines: Vec<Line<'static>>,
    /// The line that is picked, and which lines are the list it is in.
    pub picked: Option<(usize, Range<usize>)>,
}

/// What stays from one frame to the next, and where things were drawn.
#[derive(Default)]
pub(super) struct Page {
    title: RefCell<String>,
    top: Cell<usize>,
    room: Cell<usize>,
    picked: Cell<Option<usize>>,
    /// The next page starts at its last line, as a log does.
    from_end: Cell<bool>,
    /// This one did, and whether it is at the end now: new lines then push it on.
    is_log: Cell<bool>,
    follows: Cell<bool>,
    rows: RefCell<Vec<(Rect, usize)>>,
}

/// The cells of a line in this pane.
pub(super) fn width(pane: Rect) -> usize {
    pane.width.saturating_sub(GUTTER + 1).max(1) as usize
}

impl Page {
    /// Whether there is a list to pick from, which the arrows then move in.
    pub fn is_list(&self) -> bool {
        self.picked.get().is_some()
    }

    pub fn scroll(&self, up: bool, lines: usize) {
        let top = self.top.get();
        self.follows.set(false);
        self.top.set(if up { top.saturating_sub(lines) } else { top.saturating_add(lines) });
    }

    /// Show the next page from its end.
    pub fn open_at_end(&self) {
        self.from_end.set(true);
    }

    /// One pane, less a line to keep the place.
    pub fn page(&self) -> usize {
        self.room.get().saturating_sub(1).max(1)
    }

    /// How far down from the picked row the row at this cell is.
    pub fn click(&self, at: (u16, u16)) -> Option<isize> {
        let rows = self.rows.borrow();
        let line = rows.iter().find(|(r, _)| contains(*r, at))?.1;
        Some(line as isize - self.picked.get()? as isize)
    }

    pub fn clickable(&self) -> Vec<Rect> {
        self.rows.borrow().iter().map(|r| r.0).collect()
    }

    /// `waiting`: the agent has a question open, which the page covers.
    pub fn draw(&self, frame: &mut Frame, area: Rect, content: Content, waiting: bool) {
        let Content { title, lines, picked } = content;
        frame.render_widget(Clear, area);
        if *self.title.borrow() != title {
            // Another page, or another step of this one.
            self.top.set(0);
            self.is_log.set(self.from_end.take());
            self.follows.set(self.is_log.get());
            self.title.replace(title.clone());
        }
        let (name, keys) = title.trim().split_once(" · ").unwrap_or((title.trim(), ""));
        let width = width(area);

        // First the size of everything, as the keys may take two lines.
        let list = picked.as_ref().map(|p| p.1.clone());
        let mut body: Vec<(usize, Line)> = Vec::new();
        for (n, line) in lines.iter().enumerate() {
            if list.as_ref().is_some_and(|list| list.contains(&n)) {
                body.push((n, cut(line, width)));
            } else {
                body.extend(wrap(line, width).into_iter().map(|line| (n, line)));
            }
        }
        // What is said under a list ("press u again to delete it") must be read,
        // however long the list is: it does not scroll away with it.
        let under = list.map_or(body.len(), |list| {
            body.iter().position(|(n, _)| *n >= list.end).unwrap_or(body.len())
        });
        let mut said: Vec<Line> = body.split_off(under).into_iter().map(|l| l.1).collect();

        let dim = Style::new().fg(DIM);
        let gap = u16::from(area.height >= 14);
        let heights = |hint: usize| {
            [
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(gap),
                Constraint::Min(0),
                Constraint::Length(hint as u16),
            ]
        };
        let hint = |text: String| {
            let style = if waiting { Style::new().fg(AMBER) } else { dim };
            wrap(&Line::styled(format!(" {text}"), style), (area.width.max(2) - 1) as usize)
        };
        let keys = if waiting {
            format!("The agent is waiting for your answer · {keys}")
        } else {
            keys.to_owned()
        };
        let most = (area.height / 3).max(1) as usize;
        let mut hints = hint(keys.clone());
        let [_, _, _, space, _] = Layout::vertical(heights(hints.len().min(most))).areas(area);
        if picked.is_none() && body.len() > space.height as usize && !keys.contains("scroll") {
            hints = hint(format!("PgUp PgDn scroll · {keys}"));
        }
        let [rule, head, _, space, foot] = Layout::vertical(heights(hints.len().min(most))).areas(area);

        let line = "─".repeat(rule.width as usize);
        frame.render_widget(Paragraph::new(Line::styled(line, Style::new().fg(FAINT))), rule);
        let mut letters = name.chars();
        let name: String = letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect();
        let chip = Style::new().bg(AMBER).fg(super::status::INK).add_modifier(Modifier::BOLD);
        let head = Rect { x: head.x + 1, width: head.width.saturating_sub(1), ..head }.intersection(area);
        frame.render_widget(Paragraph::new(Span::styled(format!(" {name} "), chip)), head);
        frame.render_widget(Paragraph::new(hints), foot);

        said.truncate(space.height as usize / 2);
        let room = (space.height as usize).saturating_sub(said.len());
        self.room.set(room);
        let at = picked.as_ref().map(|p| p.0);
        self.picked.set(at);
        let last = body.len().saturating_sub(room);
        let top = match at.and_then(|at| body.iter().position(|(n, _)| *n == at)) {
            Some(row) => (row + 1).saturating_sub(room),
            None if self.follows.get() => last,
            None => self.top.get().min(last),
        };
        self.follows.set(self.is_log.get() && top == last);
        self.top.set(top);

        let mut rows = self.rows.borrow_mut();
        rows.clear();
        let mut y = space.y;
        for (n, line) in body.into_iter().skip(top).take(room) {
            let row = Rect { y, height: 1, ..space };
            y += 1;
            let text = Rect { x: row.x + GUTTER, width: width as u16, ..row }.intersection(space);
            if at == Some(n) {
                let style = Style::new().bg(ME_BG).add_modifier(Modifier::BOLD);
                // The screens mark it by reversing it, for a plain box.
                let line = line.patch_style(Style::new().remove_modifier(Modifier::REVERSED));
                let spans = line.spans.into_iter().map(|mut s| {
                    s.style = s.style.remove_modifier(Modifier::REVERSED);
                    s
                });
                frame.render_widget(Paragraph::new(Line::from(spans.collect::<Vec<_>>())), text);
                let mark = Rect { x: row.x + 1, width: 1, ..row }.intersection(space);
                frame.render_widget(Paragraph::new(Span::styled("❯", Style::new().fg(AMBER))), mark);
                frame.buffer_mut().set_style(row, style);
            } else {
                frame.render_widget(Paragraph::new(line), text);
            }
            if picked.as_ref().is_some_and(|(_, list)| list.contains(&n)) {
                rows.push((row, n));
            }
        }
        let under = Rect { x: space.x + GUTTER, y, width: width as u16, height: said.len() as u16 };
        frame.render_widget(Paragraph::new(said), under.intersection(space));
    }
}

/// A styled line as single characters, each with its style and its cells.
fn letters(line: &Line) -> Vec<(char, Style, usize)> {
    let spans = line.spans.iter();
    spans
        .flat_map(|span| {
            let style = line.style.patch(span.style);
            span.content.chars().map(move |c| (c, style, super::draft::cells(c))).collect::<Vec<_>>()
        })
        .collect()
}

fn joined(before: usize, letters: &[(char, Style, usize)]) -> Line<'static> {
    let mut spans = vec![Span::raw(" ".repeat(before))];
    for run in letters.chunk_by(|a, b| a.1 == b.1) {
        spans.push(Span::styled(run.iter().map(|l| l.0).collect::<String>(), run[0].1));
    }
    Line::from(spans)
}

/// How many of the letters fit in `width` cells; at least one, to get on.
fn fitting(letters: &[(char, Style, usize)], width: usize) -> usize {
    let mut used = 0;
    let fit = letters.iter().take_while(|l| {
        used += l.2;
        used <= width
    });
    fit.count().max(1).min(letters.len())
}

/// The line in `width` cells, ending in `…` if that is not all of it.
fn cut(line: &Line, width: usize) -> Line<'static> {
    let mut all = letters(line);
    if fitting(&all, width) < all.len() {
        all.truncate(fitting(&all, width.saturating_sub(1)));
        let style = all.last().map_or(Style::new(), |l| l.1);
        all.push(('…', style, 1));
    }
    joined(0, &all)
}

/// The line wrapped at words. What follows the first row stands under its text:
/// after the first column where there is one (`key   what it does`), else as far
/// in as the line starts.
fn wrap(line: &Line, width: usize) -> Vec<Line<'static>> {
    let all = letters(line);
    let hang = match line.spans.as_slice() {
        [first, _, ..] if first.content.ends_with(' ') => first.width(),
        _ => all.iter().take_while(|l| l.0 == ' ').count(),
    };
    let hang = if hang > width / 2 { 1.min(width - 1) } else { hang };
    let mut out = Vec::new();
    let mut rest = &all[..];
    loop {
        let before = if out.is_empty() { 0 } else { hang };
        let fit = fitting(rest, width - before);
        if fit == rest.len() {
            out.push(joined(before, rest));
            return out;
        }
        // At the last space, unless that is in the indent.
        let start = rest.iter().take_while(|l| l.0 == ' ').count();
        let space = (start..=fit).rev().find(|&i| rest[i].0 == ' ');
        let end = space.unwrap_or(fit);
        out.push(joined(before, &rest[..end]));
        rest = &rest[end..];
        let blank = rest.iter().take_while(|l| l.0 == ' ').count();
        rest = &rest[blank..];
        if rest.is_empty() {
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    fn shown(page: &Page, size: (u16, u16), lines: Vec<Line<'static>>, picked: Option<(usize, Range<usize>)>) -> String {
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        let content = Content { title: " things · ↑↓ pick · Esc go back ".into(), lines, picked };
        terminal.draw(|f| page.draw(f, f.area(), content, false)).unwrap();
        crate::tui::text(terminal.backend().buffer())
    }

    #[test]
    fn a_long_line_wraps_under_its_own_text_and_keeps_its_colours() {
        let red = Style::new().fg(ratatui::style::Color::Red);
        let line = Line::from(vec![Span::raw("key  "), Span::styled("what it does here", red)]);
        let rows = wrap(&line, 15);
        assert_eq!(plain(&rows), ["key  what it", "     does here"]);
        assert_eq!(rows[1].spans.last().unwrap().style, red);
        assert_eq!(plain(&wrap(&Line::raw(" one two three"), 8)), [" one two", " three"]);
        assert_eq!(plain(&wrap(&Line::raw("abcdefgh"), 3)), ["abc", "def", "gh"]);
        assert_eq!(plain(&wrap(&Line::raw("世界世"), 4)), ["世界", "世"]);
        assert_eq!(plain(&wrap(&Line::raw(""), 4)), [""]);
        assert_eq!(cut(&Line::raw("abcdefgh"), 5).to_string(), "abcd…");
    }

    #[test]
    fn what_is_said_under_a_list_stays_in_sight_wherever_the_list_is() {
        let page = Page::default();
        for at in [0, 20, 49] {
            let mut lines: Vec<Line> = (0..50).map(|i| Line::raw(format!(" row {i:02}"))).collect();
            lines.push(Line::raw(" Press u again to delete it."));
            let shown = shown(&page, (40, 16), lines, Some((at, 0..50)));
            assert!(shown.contains(&format!("❯ row {at:02}")) && shown.contains("Press u again"), "{shown}");
            assert!(shown.contains("  Things") && shown.contains("Esc go back"), "{shown}");
        }
        // The last row drawn is the picked one; the one above it is one up.
        let rows = page.clickable();
        let above = rows[rows.len() - 2];
        assert_eq!(page.click((above.x, above.y)), Some(-1));
    }

    #[test]
    fn a_page_without_a_list_scrolls_to_its_last_line_and_no_further() {
        let page = Page::default();
        let lines = || (0..50).map(|i| Line::raw(format!(" row {i:02}"))).collect::<Vec<_>>();
        let first = shown(&page, (40, 16), lines(), None);
        assert!(first.contains("row 00") && first.contains("PgUp PgDn scroll"), "{first}");
        page.scroll(false, 999);
        assert!(shown(&page, (40, 16), lines(), None).contains("row 49"));
        page.scroll(true, 1);
        let up = shown(&page, (40, 16), lines(), None);
        assert!(up.contains("row 48") && !up.contains("row 49"), "{up}");
        for size in [(1, 1), (3, 2), (5, 30), (200, 3)] {
            shown(&page, size, lines(), None);
            shown(&page, size, lines(), Some((3, 0..50)));
        }
    }
}
