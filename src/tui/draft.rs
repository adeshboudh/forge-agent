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
//! segments (`Text` or `Paste`) with a cursor inside it; this box has no
//! cursor movement yet (typing and Backspace work at the end only), so the
//! marker is enough. The two characters are stripped from anything typed or
//! pasted, so text cannot forge a label.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::watch::inline_spans;

const OPEN: char = '\u{E000}';
const CLOSE: char = '\u{E001}';

/// A paste of more lines than this, or longer than `CHIP_CHARS`, is shown as a
/// label. Shorter ones go into the text as they are.
const CHIP_LINES: usize = 5;
const CHIP_CHARS: usize = 200;

#[derive(Clone, Debug, Default)]
pub struct Draft {
    text: String,
    pastes: Vec<String>,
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

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replace everything (a command completing itself, or clearing).
    pub fn set(&mut self, text: String) {
        self.text = text.chars().filter(|c| clean(*c)).collect();
        self.pastes.clear();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.pastes.clear();
    }

    pub fn push(&mut self, c: char) {
        if clean(c) {
            self.text.push(c);
        }
    }

    pub fn newline(&mut self) {
        self.text.push('\n');
    }

    /// Remove the last character, or the whole label if that is what ends it.
    pub fn pop(&mut self) {
        if self.text.ends_with(CLOSE) {
            if let Some(at) = self.text.rfind(OPEN) {
                self.text.truncate(at);
            }
            return;
        }
        self.text.pop();
    }

    /// Add pasted text (already cleaned by `render::paste_text`).
    ///
    /// Pasting the same text again, straight after it became a block, opens
    /// that block: the label is replaced by the text itself, so it can be
    /// read and edited. (Ctrl+V twice.)
    pub fn paste(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| clean(*c)).collect();
        if self.open_last(&text) {
            return;
        }
        let lines = text.split('\n').count();
        if lines > CHIP_LINES || text.chars().count() > CHIP_CHARS {
            self.pastes.push(text);
            self.text
                .push_str(&format!("{OPEN}{}{CLOSE}", self.pastes.len()));
        } else {
            self.text.push_str(&text);
        }
    }

    /// If the draft ends with a block holding exactly `text`, turn it into
    /// plain text. Its slot in the list is emptied, not removed, so the other
    /// labels keep their numbers.
    fn open_last(&mut self, text: &str) -> bool {
        if !self.text.ends_with(CLOSE) {
            return false;
        }
        let Some(at) = self.text.rfind(OPEN) else {
            return false;
        };
        let number = &self.text[at + OPEN.len_utf8()..self.text.len() - CLOSE.len_utf8()];
        let Ok(n) = number.parse::<usize>() else {
            return false;
        };
        if self.pastes.get(n - 1).map(String::as_str) != Some(text) {
            return false;
        }
        self.pastes[n - 1].clear();
        self.text.truncate(at);
        self.text.push_str(text);
        true
    }

    /// The message to send: every label replaced by what was pasted.
    pub fn expanded(&self) -> String {
        let mut out = String::with_capacity(self.text.len());
        for piece in self.pieces() {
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

    fn pieces(&self) -> Vec<Piece<'_>> {
        let mut out = Vec::new();
        let mut rest = self.text.as_str();
        while let Some(open) = rest.find(OPEN) {
            if open > 0 {
                out.push(Piece::Text(&rest[..open]));
            }
            let after = &rest[open + OPEN.len_utf8()..];
            let Some(close) = after.find(CLOSE) else {
                rest = "";
                break;
            };
            if let Ok(n) = after[..close].parse::<usize>() {
                out.push(Piece::Paste(n));
            }
            rest = &after[close + CLOSE.len_utf8()..];
        }
        if !rest.is_empty() {
            out.push(Piece::Text(rest));
        }
        out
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

    /// The cells to draw: each character, and whether it belongs to a label.
    /// A line break ends a row.
    fn cells(&self) -> Vec<(char, bool)> {
        let mut out = Vec::new();
        for piece in self.pieces() {
            match piece {
                Piece::Text(t) => out.extend(t.chars().map(|c| (c, false))),
                Piece::Paste(n) => out.extend(self.label(n).chars().map(|c| (c, true))),
            }
        }
        out
    }

    /// The rows the draft takes at `width`, with a cell for the cursor at the
    /// end. NAIVE: wrapped at the column, not at a word.
    fn rows(&self, width: usize) -> Vec<Vec<(char, bool)>> {
        let width = width.max(1);
        let mut rows: Vec<Vec<(char, bool)>> = vec![Vec::new()];
        for (c, chip) in self.cells() {
            if c == '\n' {
                rows.push(Vec::new());
            } else {
                if rows.last().is_some_and(|r| r.len() >= width) {
                    rows.push(Vec::new());
                }
                if let Some(last) = rows.last_mut() {
                    last.push((c, chip));
                }
            }
        }
        // The cursor needs a cell of its own.
        if rows.last().is_some_and(|r| r.len() >= width) {
            rows.push(Vec::new());
        }
        rows
    }

    /// How many rows to give the box: what is typed, between 1 and `max`.
    pub fn height(&self, width: usize, max: usize) -> usize {
        self.rows(width).len().clamp(1, max.max(1))
    }

    /// The last `max` rows, styled: plain text through the same flag and code
    /// colouring as everywhere, labels as a chip, and the block cursor on the
    /// end. `first` goes before the first row (the prompt), as long as it is.
    pub fn lines(
        &self,
        width: usize,
        max: usize,
        base: Style,
        first: Span<'static>,
    ) -> Vec<Line<'static>> {
        let rows = self.rows(width);
        let skip = rows.len().saturating_sub(max.max(1));
        let last = rows.len() - 1;
        let chip = Style::new()
            .fg(Color::Rgb(0x14, 0x11, 0x0f))
            .bg(Color::Rgb(0x7f, 0xb0, 0xd6))
            .add_modifier(Modifier::BOLD);
        let mut in_code = false;
        let mut out = Vec::new();
        for (i, row) in rows.iter().enumerate().skip(skip) {
            let mut spans = Vec::new();
            // The prompt marks the first row shown, which is the last rows'
            // first one when the start has scrolled out of the box.
            if i == skip {
                spans.push(first.clone());
            } else {
                spans.push(Span::styled(" ".repeat(first.width()), base));
            }
            let mut start = 0;
            while start < row.len() {
                let chipped = row[start].1;
                let end = row[start..]
                    .iter()
                    .position(|(_, k)| *k != chipped)
                    .map_or(row.len(), |n| start + n);
                let piece: String = row[start..end].iter().map(|(c, _)| *c).collect();
                if chipped {
                    spans.push(Span::styled(piece, chip));
                } else {
                    spans.extend(inline_spans(&piece, &mut in_code, base).0);
                }
                start = end;
            }
            if i == last {
                spans.push(Span::styled(
                    " ",
                    Style::new().bg(Color::Rgb(0xe8, 0xe0, 0xd4)),
                ));
            }
            out.push(Line::from(spans));
        }
        out
    }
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
}
