//! What is being typed in the chat box: text, line breaks, and pasted blocks
//! shown as a label.
//!
//! A big paste would bury the box, so it is kept apart and shown as
//! `[Pasted text #1 +42 lines]`, and expanded back into the message when it is
//! sent (Claude Code and opencode both do this). Backspace removes the label
//! as one piece.
//!
//! NAIVE: the label is a marker written into the text itself, a private-use
//! character, the paste's number, another private-use character, with the
//! pasted text in a side list. That keeps `draft` a string everywhere else in
//! the TUI (the `/` commands, Esc Esc, tests). The proper shape is a list of
//! segments (`Text` or `Paste`). The marker survives a cursor because every
//! step goes through `before` and `after`, which treat a whole label as one
//! character, so the cursor is never inside one. The two characters are
//! stripped from anything typed or pasted, so text cannot forge a label.
//!
//! The cursor is a byte offset into the text, always on a character boundary
//! (a Rust `str` is UTF-8 and panics if cut inside one; a Python `str` index
//! cannot go wrong that way). A selection is that plus where it began.
//!
//! NAIVE: one step is one `char`, so an emoji built from several (a flag, a
//! family) takes several presses. Editors step by grapheme cluster, which
//! needs the `unicode-segmentation` tables.

use std::cell::Cell;
use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::watch::{BLUE, inline_spans};

const OPEN: char = '\u{E000}';
const CLOSE: char = '\u{E001}';

/// A paste of more lines than this, or longer than `CHIP_CHARS`, is shown as a
/// label. Shorter ones go into the text as they are.
const CHIP_LINES: usize = 5;
const CHIP_CHARS: usize = 200;

#[derive(Clone, Debug, Default)]
pub struct Draft {
    text: String,
    /// Shell mode: this is a command for the person's own shell, not a message.
    shell: bool,
    pastes: Vec<String>,
    /// Where typing goes: a byte offset into `text`, never inside a label.
    cursor: usize,
    /// The other end of the selection, when something is selected.
    anchor: Option<usize>,
    /// The column Up and Down aim for, so passing a short line keeps it.
    goal: Option<usize>,
    /// Where the text was last drawn, and the first row shown. Written while
    /// drawing (which only has `&self`, hence `Cell`), read by the mouse and
    /// by Up and Down, which need to know how the text was wrapped.
    area: Cell<Rect>,
    scroll: Cell<usize>,
}

/// One drawn character: whether it belongs to a label, the offset it stands
/// for (a label's characters all stand for its start), and its cells.
struct Glyph {
    c: char,
    chip: bool,
    at: usize,
    width: usize,
}

/// One drawn row, and the offset the cursor has at its end.
#[derive(Default)]
struct Row {
    glyphs: Vec<Glyph>,
    end: usize,
    /// It ends because the box is full, not at a line break. Its end is then
    /// the start of the next row.
    wrapped: bool,
}

impl Row {
    fn width(&self) -> usize {
        self.glyphs.iter().map(|g| g.width).sum()
    }
}

fn clean(c: char) -> bool {
    c != OPEN && c != CLOSE
}

impl Draft {
    /// The text with labels as markers. For deciding things (empty, a `/`
    /// command), never for showing or sending.
    pub fn raw(&self) -> &str {
        &self.text
    }

    pub fn is_shell(&self) -> bool {
        self.shell
    }

    /// A `!` typed into an empty box is the switch and not text.
    pub fn enter_shell(&mut self) {
        self.shell = true;
    }

    /// Put an earlier entry back; a command was kept with its `!`.
    pub fn recall(&mut self, entry: &str) {
        let command = entry.strip_prefix('!');
        self.set(command.unwrap_or(entry).to_owned());
        self.shell = command.is_some();
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replace everything (a command completing itself, or clearing). The
    /// cursor goes to the end.
    pub fn set(&mut self, text: String) {
        self.text = text.chars().filter(|c| clean(*c)).collect();
        self.pastes.clear();
        self.shell = false;
        self.place(self.text.len(), false);
    }

    pub fn clear(&mut self) {
        self.set(String::new());
    }

    /// Type one character: at the cursor, or over the selection.
    pub fn push(&mut self, c: char) {
        if clean(c) {
            self.insert(c.encode_utf8(&mut [0; 4]));
        }
    }

    pub fn newline(&mut self) {
        self.insert("\n");
    }

    /// Backspace: remove the selection, or the character before the cursor
    /// (the whole label, if that is what is there).
    pub fn pop(&mut self) {
        // Nothing left to remove but the `!`.
        if self.text.is_empty() {
            self.shell = false;
        }
        let range = self
            .selection()
            .unwrap_or_else(|| self.before(self.cursor)..self.cursor);
        self.remove(range);
    }

    /// Delete: the selection, or what is after the cursor.
    pub fn delete(&mut self) {
        let range = self
            .selection()
            .unwrap_or_else(|| self.cursor..self.after(self.cursor));
        self.remove(range);
    }

    fn remove(&mut self, range: Range<usize>) {
        let start = range.start;
        self.text.replace_range(range, "");
        self.place(start, false);
    }

    /// Put `text` at the cursor, over the selection if there is one.
    fn insert(&mut self, text: &str) {
        if let Some(range) = self.selection() {
            self.remove(range);
        }
        self.text.insert_str(self.cursor, text);
        self.place(self.cursor + text.len(), false);
    }

    /// Move the cursor. `select` keeps the other end where it was.
    fn place(&mut self, at: usize, select: bool) {
        self.anchor = if select {
            Some(self.anchor.unwrap_or(self.cursor))
        } else {
            None
        };
        self.cursor = at;
        self.goal = None;
    }

    /// What is selected, in order. A selection of nothing is none.
    fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|a| *a != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    /// The selected text as it would be sent, for copying.
    pub fn selected(&self) -> Option<String> {
        self.selection().map(|range| self.expand(&self.text[range]))
    }

    pub fn deselect(&mut self) {
        self.anchor = None;
    }

    /// The offset one step left of `at`. A label is one step.
    fn before(&self, at: usize) -> usize {
        let left = &self.text[..at];
        if left.ends_with(CLOSE) {
            return left.rfind(OPEN).unwrap_or(0);
        }
        at - left.chars().next_back().map_or(0, char::len_utf8)
    }

    /// The offset one step right of `at`.
    fn after(&self, at: usize) -> usize {
        let right = &self.text[at..];
        if right.starts_with(OPEN) {
            return right
                .find(CLOSE)
                .map_or(self.text.len(), |n| at + n + CLOSE.len_utf8());
        }
        at + right.chars().next().map_or(0, char::len_utf8)
    }

    /// Whether the step starting at `at` is part of a word. A label is a word
    /// of its own, which `word_left` and `word_right` see to.
    fn in_word(&self, at: usize) -> bool {
        self.text[at..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    }

    fn is_label(&self, at: usize) -> bool {
        self.text[at..].starts_with(OPEN)
    }

    /// The start of the word at or before the cursor.
    fn word_left(&self) -> usize {
        let mut at = self.cursor;
        while at > 0 {
            let step = self.before(at);
            if self.is_label(step) {
                return step;
            }
            at = step;
            if self.in_word(step) {
                break;
            }
        }
        while at > 0 && self.in_word(self.before(at)) {
            at = self.before(at);
        }
        at
    }

    /// The end of the word at or after the cursor.
    fn word_right(&self) -> usize {
        let mut at = self.cursor;
        while at < self.text.len() && !self.in_word(at) {
            let label = self.is_label(at);
            at = self.after(at);
            if label {
                return at;
            }
        }
        while self.in_word(at) {
            at = self.after(at);
        }
        at
    }

    /// Up or Down by one row as drawn, or `None` past the first or last.
    fn vertical(&self, up: bool) -> Option<(usize, usize)> {
        let rows = self.rows(self.width());
        let (row, column) = self.find(&rows);
        let goal = self.goal.unwrap_or(column);
        let mut row = row;
        loop {
            row = if up { row.checked_sub(1)? } else { row + 1 };
            let at = offset_in(rows.get(row)?, goal);
            // A label wider than the box covers several rows with one offset:
            // keep going until the cursor would really move.
            if (up && at < self.cursor) || (!up && at > self.cursor) {
                return Some((at, goal));
            }
        }
    }

    /// The cursor keys: arrows, Home and End, with Ctrl for words and Shift to
    /// select. False when the key is not one of them or has nothing to do
    /// here, so the screen may use it (Up for history, Home to scroll).
    pub fn on_move(&mut self, key: &KeyEvent) -> bool {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.text.is_empty() || key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        // Without Shift, Left and Right on a selection go to its edge.
        let edge = self.selection().filter(|_| !shift);
        let to = match (key.code, ctrl) {
            (KeyCode::Left, false) => {
                edge.map_or_else(|| self.before(self.cursor), |range| range.start)
            }
            (KeyCode::Right, false) => {
                edge.map_or_else(|| self.after(self.cursor), |range| range.end)
            }
            (KeyCode::Left, true) => self.word_left(),
            (KeyCode::Right, true) => self.word_right(),
            (KeyCode::Home, false) => self.text[..self.cursor].rfind('\n').map_or(0, |n| n + 1),
            (KeyCode::End, false) => self.text[self.cursor..]
                .find('\n')
                .map_or(self.text.len(), |n| self.cursor + n),
            (KeyCode::Up | KeyCode::Down, false) => {
                let up = key.code == KeyCode::Up;
                match self.vertical(up) {
                    Some((at, goal)) => {
                        self.place(at, shift);
                        self.goal = Some(goal);
                        return true;
                    }
                    // Nowhere further to select but the rest of the row.
                    None if shift && up => 0,
                    None if shift => self.text.len(),
                    None => return false,
                }
            }
            _ => return false,
        };
        self.place(to, shift);
        true
    }

    /// The mouse, at a screen cell: put the cursor there, or with `select`
    /// drag the selection to it. False when a press is not on the text.
    pub fn on_mouse(&mut self, column: u16, row: u16, select: bool) -> bool {
        let area = self.area.get();
        if area.is_empty() || (!select && !area.contains((column, row).into())) {
            return false;
        }
        let rows = self.rows(self.width());
        // A drag may leave the box: past an edge is the edge.
        let line = row.clamp(area.y, area.bottom() - 1) - area.y;
        let line = (self.scroll.get() + line as usize).min(rows.len() - 1);
        let at = offset_in(&rows[line], column.saturating_sub(area.x) as usize);
        self.place(at, select);
        true
    }

    /// Add pasted text (already cleaned by `render::paste_text`).
    ///
    /// Pasting the same text again, straight after it became a block, opens
    /// that block: the label is replaced by the text itself, so it can be
    /// read and edited. (Ctrl+V twice.)
    pub fn paste(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| clean(*c)).collect();
        if self.selection().is_none() && self.open_last(&text) {
            return;
        }
        let lines = text.split('\n').count();
        if lines > CHIP_LINES || text.chars().count() > CHIP_CHARS {
            self.pastes.push(text);
            self.insert(&format!("{OPEN}{}{CLOSE}", self.pastes.len()));
        } else {
            self.insert(&text);
        }
    }

    /// If a block holding exactly `text` ends at the cursor, turn it into
    /// plain text. Its slot in the list is emptied, not removed, so the other
    /// labels keep their numbers.
    fn open_last(&mut self, text: &str) -> bool {
        let at = self.before(self.cursor);
        if !self.is_label(at) {
            return false;
        }
        let number = &self.text[at + OPEN.len_utf8()..self.cursor - CLOSE.len_utf8()];
        let Ok(n) = number.parse::<usize>() else {
            return false;
        };
        if self.pastes.get(n - 1).map(String::as_str) != Some(text) {
            return false;
        }
        self.pastes[n - 1].clear();
        self.remove(at..self.cursor);
        self.insert(text);
        true
    }

    /// The message to send: every label replaced by what was pasted.
    pub fn expanded(&self) -> String {
        self.expand(&self.text)
    }

    fn expand(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for (_, piece) in pieces(text) {
            match piece {
                Piece::Text(t) => out.push_str(t),
                Piece::Paste(n) => out.push_str(self.pastes.get(n - 1).map_or("", |p| p.as_str())),
            }
        }
        out
    }

    /// Characters in what would be sent, and how many lines it has.
    pub fn size(&self) -> (usize, usize) {
        let all = self.expanded();
        (all.chars().count(), all.split('\n').count())
    }

    /// `[Pasted text #1 +42 lines]`. The count is the lines added after the
    /// first, as Claude Code writes it.
    fn label(&self, n: usize) -> String {
        let lines = self
            .pastes
            .get(n - 1)
            .map_or(0, |p| p.split('\n').count().saturating_sub(1));
        if lines == 0 {
            format!("[Pasted text #{n}]")
        } else {
            format!("[Pasted text #{n} +{lines} lines]")
        }
    }

    /// The characters to draw.
    fn glyphs(&self) -> Vec<Glyph> {
        let mut out = Vec::new();
        for (start, piece) in pieces(&self.text) {
            match piece {
                Piece::Text(t) => out.extend(t.char_indices().map(|(i, c)| Glyph {
                    c,
                    chip: false,
                    at: start + i,
                    width: cells(c),
                })),
                Piece::Paste(n) => out.extend(self.label(n).chars().map(|c| Glyph {
                    c,
                    chip: true,
                    at: start,
                    width: cells(c),
                })),
            }
        }
        out
    }

    /// The rows the draft takes at `width`, with room for the cursor where it
    /// stands. A word that does not fit moves down whole; only one longer than
    /// the box is broken. A label's own spaces are no place to break, as it is
    /// one thing.
    fn rows(&self, width: usize) -> Vec<Row> {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut row = Row::default();
        // A cursor at the end of a full row has no cell left there, so it gets
        // a row of its own.
        let close = |mut row: Row, end: usize, rows: &mut Vec<Row>| {
            let full = row.width() >= width;
            row.end = end;
            rows.push(row);
            if full && self.cursor == end {
                rows.push(Row {
                    end,
                    ..Row::default()
                });
            }
        };
        for glyph in self.glyphs() {
            if glyph.c == '\n' {
                close(std::mem::take(&mut row), glyph.at, &mut rows);
                continue;
            }
            if !row.glyphs.is_empty() && row.width() + glyph.width > width {
                let space = row.glyphs.iter().rposition(|g| g.c == ' ' && !g.chip);
                let word = row.glyphs.split_off(space.map_or(row.glyphs.len(), |at| at + 1));
                row.end = word.first().map_or(glyph.at, |g| g.at);
                row.wrapped = true;
                rows.push(std::mem::take(&mut row));
                row.glyphs = word;
                // Only with a two-cell character: the word alone is too long.
                if !row.glyphs.is_empty() && row.width() + glyph.width > width {
                    row.end = glyph.at;
                    row.wrapped = true;
                    rows.push(std::mem::take(&mut row));
                }
            }
            row.glyphs.push(glyph);
        }
        close(row, self.text.len(), &mut rows);
        rows
    }

    /// The row and column of the cursor.
    fn find(&self, rows: &[Row]) -> (usize, usize) {
        for (i, row) in rows.iter().enumerate() {
            let mut column = 0;
            for glyph in &row.glyphs {
                if glyph.at == self.cursor {
                    return (i, column);
                }
                column += glyph.width;
            }
        }
        // On no character: at the end of a row. The last such, because a full
        // row is followed by the one made for the cursor.
        let i = rows
            .iter()
            .rposition(|row| !row.wrapped && row.end == self.cursor)
            .unwrap_or(rows.len() - 1);
        (i, rows[i].width())
    }

    /// The width the text was last wrapped at; not drawn yet, no wrapping.
    fn width(&self) -> usize {
        match self.area.get().width {
            0 => usize::MAX,
            width => width as usize,
        }
    }

    /// Where `lines` was drawn, without the prompt.
    pub fn drawn_in(&self, area: Rect) {
        self.area.set(area);
    }

    /// How many rows to give the box: what is typed, between 1 and `max`.
    pub fn height(&self, width: usize, max: usize) -> usize {
        self.rows(width).len().clamp(1, max.max(1))
    }

    /// At most `max` rows, styled: plain text through the same flag and code
    /// colouring as everywhere, labels as a chip, the selection reversed, and
    /// the block cursor. The rows shown move only as far as they must to keep
    /// the cursor in view. `first` goes before the first row (the prompt), as
    /// long as it is.
    pub fn lines(
        &self,
        width: usize,
        max: usize,
        base: Style,
        first: Span<'static>,
    ) -> Vec<Line<'static>> {
        let rows = self.rows(width);
        let max = max.max(1);
        let (cursor_row, cursor_column) = self.find(&rows);
        let skip = self
            .scroll
            .get()
            .clamp((cursor_row + 1).saturating_sub(max), cursor_row)
            .min(rows.len().saturating_sub(max));
        self.scroll.set(skip);
        let chip = Style::new()
            .fg(Color::Rgb(0x14, 0x11, 0x0f))
            .bg(Color::Rgb(0x7f, 0xb0, 0xd6))
            .add_modifier(Modifier::BOLD);
        let cursor = Style::new()
            .fg(Color::Rgb(0x14, 0x11, 0x0f))
            .bg(Color::Rgb(0xe8, 0xe0, 0xd4));
        let selected = self.selection().unwrap_or(0..0);
        let mut in_code = false;
        let mut out = Vec::new();
        for (i, row) in rows.iter().enumerate().take(skip + max) {
            // Before the window too: a backtick up there opens code here.
            let mut styles = row_styles(row, &mut in_code, base, chip);
            if i < skip {
                continue;
            }
            // The prompt marks the first row shown, which is not the first
            // row when the start has scrolled out of the box.
            let mut spans = vec![if i == skip {
                first.clone()
            } else {
                Span::styled(" ".repeat(first.width()), base)
            }];
            let mut column = 0;
            for (glyph, style) in row.glyphs.iter().zip(&mut styles) {
                if selected.contains(&glyph.at) {
                    *style = style.add_modifier(Modifier::REVERSED);
                }
                if i == cursor_row && column == cursor_column {
                    *style = cursor;
                }
                column += glyph.width;
            }
            // Neighbours that look the same become one span.
            let mut start = 0;
            for run in styles.chunk_by(|a, b| a == b) {
                let end = start + run.len();
                let piece: String = row.glyphs[start..end].iter().map(|g| g.c).collect();
                spans.push(Span::styled(piece, run[0]));
                start = end;
            }
            if i == cursor_row && cursor_column >= column {
                spans.push(Span::styled(" ", cursor));
            }
            out.push(Line::from(spans));
        }
        out
    }
}

/// The style of each character of a row, before the cursor and the selection.
/// Backticks are kept, unlike in the transcript: what is being edited must
/// show every character the cursor can stand on.
fn row_styles(row: &Row, in_code: &mut bool, base: Style, chip: Style) -> Vec<Style> {
    let mut styles = Vec::with_capacity(row.glyphs.len());
    for run in row
        .glyphs
        .chunk_by(|a, b| (a.chip, a.c == '`') == (b.chip, b.c == '`'))
    {
        if run[0].chip {
            styles.extend(run.iter().map(|_| chip));
        } else if run[0].c == '`' {
            styles.extend(run.iter().map(|_| base.fg(BLUE)));
            *in_code ^= run.len() % 2 == 1;
        } else {
            let piece: String = run.iter().map(|g| g.c).collect();
            for span in inline_spans(&piece, in_code, base).0 {
                styles.extend(span.content.chars().map(|_| span.style));
            }
        }
    }
    styles
}

/// The offset nearest to `column` in a row: the character there, or the end.
fn offset_in(row: &Row, column: usize) -> usize {
    let mut right = 0;
    for glyph in &row.glyphs {
        right += glyph.width;
        if column < right {
            return glyph.at;
        }
    }
    match row.glyphs.last() {
        // The end of a wrapped row is the start of the next, which would put
        // the cursor on the wrong row.
        Some(last) if row.wrapped => last.at,
        _ => row.end,
    }
}

/// How many cells a character takes (a CJK one takes two).
pub(super) fn cells(c: char) -> usize {
    Span::raw(c.encode_utf8(&mut [0; 4]).to_owned()).width()
}

/// The text split at its labels, each piece with the offset it starts at.
fn pieces(text: &str) -> Vec<(usize, Piece<'_>)> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(open) = text[at..].find(OPEN).map(|n| at + n) {
        if open > at {
            out.push((at, Piece::Text(&text[at..open])));
        }
        let number = open + OPEN.len_utf8();
        let Some(close) = text[number..].find(CLOSE).map(|n| number + n) else {
            return out;
        };
        if let Ok(n) = text[number..close].parse::<usize>() {
            out.push((open, Piece::Paste(n)));
        }
        at = close + CLOSE.len_utf8();
    }
    if at < text.len() {
        out.push((at, Piece::Text(&text[at..])));
    }
    out
}

enum Piece<'a> {
    Text(&'a str),
    Paste(usize),
}

impl PartialEq<str> for Draft {
    fn eq(&self, other: &str) -> bool {
        self.expanded() == other
    }
}

impl PartialEq<&str> for Draft {
    fn eq(&self, other: &&str) -> bool {
        self.expanded() == *other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn a_short_paste_stays_text_and_a_big_one_becomes_a_label_that_expands_when_sent() {
        let mut d = Draft::default();
        d.paste("two\nlines");
        assert_eq!(d.raw(), "two\nlines", "a small paste is just text");
        d.clear();
        let big = (1..=40)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        d.push('a');
        d.paste(&big);
        d.push('b');
        let shown = text_of(&d.lines(80, 8, Style::new(), Span::raw("› ")));
        assert_eq!(shown.len(), 1, "one row, not forty: {shown:?}");
        assert!(
            shown[0].contains("a[Pasted text #1 +39 lines]b"),
            "{shown:?}"
        );
        // Sent whole, with the label gone.
        assert_eq!(d.expanded(), format!("a{big}b"));
        assert!(!d.expanded().contains("Pasted"));
        assert_eq!(d.size(), (big.chars().count() + 2, 40));
    }

    #[test]
    fn five_lines_stay_text_and_six_become_a_block_that_the_same_paste_again_opens() {
        let mut d = Draft::default();
        d.paste("1\n2\n3\n4\n5");
        assert_eq!(d.raw(), "1\n2\n3\n4\n5", "five lines are text");
        d.clear();
        let six = "1\n2\n3\n4\n5\n6";
        d.paste(six);
        assert!(d.raw().contains('\u{E000}'), "six lines are a block");
        assert_eq!(d.expanded(), six);
        // The same paste again opens it: plain text, no label, one copy.
        d.paste(six);
        assert_eq!(d.raw(), six);
        assert_eq!(d.expanded(), six);
        // Another paste of it is a block again; different text is its own.
        d.clear();
        d.paste(six);
        d.paste("other\n2\n3\n4\n5\n6");
        assert_eq!(d.raw().matches('\u{E000}').count(), 2);
        // Typing after the block means the next paste is not a repeat of it.
        d.clear();
        d.paste(six);
        d.push('x');
        d.paste(six);
        assert_eq!(d.raw().matches('\u{E000}').count(), 2);
    }

    #[test]
    fn a_long_single_line_is_also_a_label_and_each_paste_is_numbered() {
        let mut d = Draft::default();
        d.paste(&"x".repeat(500));
        d.paste("y\n\n\n\n\nz");
        let row = text_of(&d.lines(100, 8, Style::new(), Span::raw("")))[0].clone();
        assert!(row.contains("[Pasted text #1]"), "{row}");
        assert!(row.contains("[Pasted text #2 +5 lines]"), "{row}");
        assert_eq!(d.expanded(), format!("{}y\n\n\n\n\nz", "x".repeat(500)));
    }

    #[test]
    fn backspace_takes_a_label_off_whole_and_a_letter_otherwise() {
        let mut d = Draft::default();
        d.push('h');
        d.push('i');
        d.paste(&"p\n".repeat(10));
        d.pop();
        assert_eq!(d, "hi", "the label went in one press");
        d.pop();
        assert_eq!(d, "h");
        d.pop();
        d.pop();
        assert!(d.is_empty());
    }

    #[test]
    fn typed_or_pasted_text_cannot_forge_a_label() {
        let mut d = Draft::default();
        d.push('\u{E000}');
        d.paste("a\u{E000}1\u{E001}b");
        d.set("x\u{E001}y".into());
        assert_eq!(d.raw(), "xy");
        let mut d = Draft::default();
        d.paste("a\u{E000}9\u{E001}b");
        assert_eq!(d.expanded(), "a9b", "stripped, so it is plain text");
    }

    #[test]
    fn line_breaks_and_width_make_rows_and_the_box_shows_the_last_ones() {
        let mut d = Draft::default();
        for c in "one".chars() {
            d.push(c);
        }
        d.newline();
        d.push('t');
        d.newline();
        for c in "0123456789".chars() {
            d.push(c);
        }
        // Width 4: "one" | "t" | "0123" | "4567" | "89" = 5 rows.
        assert_eq!(d.height(4, 8), 5);
        assert_eq!(d.height(4, 3), 3, "capped");
        let rows = text_of(&d.lines(4, 3, Style::new(), Span::raw("")));
        assert_eq!(
            rows,
            ["0123", "4567", "89 "],
            "the end, with the cursor cell"
        );
        // A row that fills the width pushes the cursor to its own row.
        let mut e = Draft::default();
        for c in "abcd".chars() {
            e.push(c);
        }
        assert_eq!(e.height(4, 8), 2);
    }

    #[test]
    fn the_first_row_carries_the_prompt_and_the_rest_are_indented_under_it() {
        let mut d = Draft::default();
        d.push('a');
        d.newline();
        d.push('b');
        let rows = text_of(&d.lines(20, 8, Style::new(), Span::raw("› ")));
        assert_eq!(rows, ["› a", "  b "]);
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn with(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    fn draft(text: &str) -> Draft {
        let mut d = Draft::default();
        d.set(text.into());
        d
    }

    #[test]
    fn arrows_move_the_cursor_and_typing_goes_where_it_stands() {
        let mut d = draft("hllo wörld");
        assert!(d.on_move(&key(KeyCode::Home)));
        d.on_move(&key(KeyCode::Right));
        d.push('e');
        assert_eq!(d, "hello wörld");
        // A letter of two bytes is one step, in both directions.
        d.on_move(&key(KeyCode::End));
        for _ in 0..3 {
            d.on_move(&key(KeyCode::Left));
        }
        d.pop();
        assert_eq!(d, "hello wrld");
        d.delete();
        assert_eq!(d, "hello wld");
        // The ends are walls, not a reason to do something else.
        d.on_move(&key(KeyCode::Home));
        assert!(d.on_move(&key(KeyCode::Left)));
        d.pop();
        assert_eq!(d, "hello wld");
        // An empty box leaves every key to the screen.
        assert!(!draft("").on_move(&key(KeyCode::Home)));
    }

    #[test]
    fn ctrl_arrows_go_by_word() {
        let mut d = draft("cargo test --all");
        let left = with(KeyCode::Left, KeyModifiers::CONTROL);
        d.on_move(&left);
        d.push('X');
        assert_eq!(d, "cargo test --Xall");
        d.on_move(&left);
        d.on_move(&left);
        d.push('Y');
        assert_eq!(d, "cargo Ytest --Xall");
        d.on_move(&with(KeyCode::Right, KeyModifiers::CONTROL));
        d.push('Z');
        assert_eq!(d, "cargo YtestZ --Xall");
    }

    #[test]
    fn shift_selects_and_typing_pasting_or_deleting_replaces_what_is_selected() {
        let word = with(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        let mut d = draft("run the tests");
        d.on_move(&word);
        assert_eq!(d.selected().as_deref(), Some("tests"));
        d.push('x');
        assert_eq!(d, "run the x");
        d.on_move(&with(KeyCode::Left, KeyModifiers::SHIFT));
        d.paste("build");
        assert_eq!(d, "run the build");
        d.on_move(&word);
        d.on_move(&word);
        d.pop();
        assert_eq!(d, "run ");
        d.on_move(&with(KeyCode::Home, KeyModifiers::SHIFT));
        d.delete();
        assert!(d.is_empty());
        // Without Shift an arrow drops the selection and goes to its edge.
        let mut d = draft("one two");
        d.on_move(&word);
        d.on_move(&key(KeyCode::Left));
        assert_eq!(d.selected(), None);
        d.push('+');
        assert_eq!(d, "one +two");
    }

    #[test]
    fn a_label_is_one_step_and_one_selection_and_copies_as_what_was_pasted() {
        let six = "1\n2\n3\n4\n5\n6";
        let mut d = draft("a");
        d.paste(six);
        d.push('b');
        d.on_move(&key(KeyCode::Left));
        d.on_move(&with(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(d.selected().as_deref(), Some(six));
        d.on_move(&key(KeyCode::Left));
        d.push('-');
        assert_eq!(d.expanded(), format!("a-{six}b"));
        d.delete();
        assert_eq!(d, "a-b", "Delete takes it whole");
    }

    #[test]
    fn up_and_down_keep_the_column_and_give_up_at_the_first_and_last_row() {
        let mut d = draft("long line\nab\nanother one");
        for _ in 0..4 {
            d.on_move(&key(KeyCode::Left));
        }
        // Column 7, through a two-letter line, and back to column 7.
        assert!(d.on_move(&key(KeyCode::Up)));
        assert!(d.on_move(&key(KeyCode::Up)));
        d.push('|');
        assert_eq!(d, "long li|ne\nab\nanother one");
        assert!(!d.on_move(&key(KeyCode::Up)), "history's turn");
        // With Shift there is always something to select.
        assert!(d.on_move(&with(KeyCode::Up, KeyModifiers::SHIFT)));
        assert_eq!(d.selected().as_deref(), Some("long li|"));
    }

    #[test]
    fn wrapped_rows_and_a_label_wider_than_the_box_do_not_trap_the_cursor() {
        let mut d = draft("x");
        d.paste("1\n2\n3\n4\n5\n6");
        d.push('y');
        d.drawn_in(Rect::new(0, 0, 6, 8));
        d.on_move(&key(KeyCode::Home));
        let mut presses = 0;
        while d.on_move(&key(KeyCode::Down)) {
            presses += 1;
            assert!(presses < 10, "stuck");
        }
        d.on_move(&key(KeyCode::Up));
        d.push('!');
        assert!(d.expanded().starts_with('x') && d.expanded().contains('!'));
        assert!(d.raw().contains("\u{E000}1\u{E001}"), "the label is whole");
    }

    #[test]
    fn the_box_scrolls_to_the_cursor_and_the_cursor_is_drawn_where_it_stands() {
        let mut d = draft("a\nb\nc\nd");
        let show = |d: &Draft| text_of(&d.lines(10, 2, Style::new(), Span::raw("")));
        assert_eq!(show(&d), ["c", "d "]);
        d.on_move(&key(KeyCode::Up));
        assert_eq!(show(&d), ["c ", "d"], "in view already, so nothing moves");
        d.on_move(&key(KeyCode::Up));
        assert_eq!(show(&d), ["b ", "c"]);
        // On a letter, the letter is shown in the cursor's colours.
        d.on_move(&key(KeyCode::Left));
        let line = &d.lines(10, 2, Style::new(), Span::raw(""))[0];
        let on = line.spans.iter().find(|s| s.style.bg.is_some()).unwrap();
        assert_eq!(on.content, "b");
    }

    #[test]
    fn a_cursor_at_the_end_of_a_full_row_is_still_visible() {
        let mut d = draft("abcd\nx");
        d.on_move(&key(KeyCode::Up));
        d.on_move(&key(KeyCode::End));
        let rows = text_of(&d.lines(4, 8, Style::new(), Span::raw("")));
        assert_eq!(rows, ["abcd", " ", "x"]);
    }

    #[test]
    fn a_word_that_does_not_fit_moves_down_whole() {
        let rows = |text: &str| text_of(&draft(text).lines(10, 8, Style::new(), Span::raw("")));
        assert_eq!(rows("fix the input box"), ["fix the ", "input box "]);
        // The space does not fit either: it stays with its word.
        assert_eq!(rows("one second x"), ["one ", "second x "]);
        assert_eq!(rows("a /home/someone/project b"), ["a ", "/home/some", "one/projec", "t b "]);
        assert_eq!(rows("aaaaaaa 世界b"), ["aaaaaaa ", "世界b "]);

        // Every place the cursor can stand in is drawn, where a click finds it.
        let text = "fix the input box now please";
        let mut d = draft(text);
        d.drawn_in(Rect::new(0, 0, 10, 8));
        for at in 0..text.len() {
            d.place(at, false);
            let all = d.rows(10);
            let (row, column) = d.find(&all);
            assert!(column < 10, "{at}");
            d.place(0, false);
            d.on_mouse(column as u16, row as u16, false);
            assert_eq!(d.cursor, at);
        }
    }

    #[test]
    fn a_backtick_being_edited_is_shown() {
        let d = draft("run `ls` now");
        let rows = text_of(&d.lines(40, 8, Style::new(), Span::raw("")));
        assert_eq!(rows, ["run `ls` now "]);
    }

    #[test]
    fn the_mouse_places_the_cursor_and_drags_a_selection() {
        let mut d = draft("hello\n世界 ok");
        d.drawn_in(Rect::new(2, 5, 20, 2));
        assert!(!d.on_mouse(2, 4, false), "above the text");
        assert!(d.on_mouse(3, 5, false));
        assert!(d.on_mouse(6, 5, true));
        assert_eq!(d.selected().as_deref(), Some("ell"));
        // A wide character covers two cells, and a drag past the edge stops.
        assert!(d.on_mouse(5, 6, false));
        assert!(d.on_mouse(90, 90, true));
        assert_eq!(d.selected().as_deref(), Some("界 ok"));
    }
}
