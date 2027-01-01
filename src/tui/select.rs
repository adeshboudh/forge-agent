//! Selecting text on the chat screen, and copying it.
//!
//! Why the program does this itself: the mouse is captured (so the sub-agents
//! button can be clicked), and a terminal gives a captured mouse to the
//! program instead of selecting text. So drag, highlight and copy are ours.
//!
//! NAIVE, on purpose:
//! - The selection is a pair of *screen cells*, not positions in the
//!   transcript. When the rows move (the wheel, new output while following)
//!   the selection is dropped instead of following the text. A real
//!   implementation anchors to transcript rows; Claude Code and tmux copy mode
//!   do. Deferred: it needs row ids the renderer does not keep yet.
//! - The text is read back from what was *drawn*, so it is what the eye sees
//!   (wrapped lines come out as separate lines), not the original message.
//! - No double-click for a word, no triple-click for a line.
//! - The clipboard is reached by running `wl-copy` / `xclip` / `pbcopy` and by
//!   the OSC 52 escape. A crate such as `arboard` replaces all that.

use std::io::Write;
use std::process::{Command, Stdio};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::Span;

/// A drag in progress, or a finished one still highlighted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Select {
    /// Where the button went down, and where the pointer is now (column, row).
    span: Option<((u16, u16), (u16, u16))>,
    /// The button is still down.
    pub(super) dragging: bool,
}

impl Select {
    /// Button down inside `area`: a new selection of nothing yet.
    pub(super) fn start(&mut self, at: (u16, u16)) {
        self.span = Some((at, at));
        self.dragging = true;
    }

    /// Pointer moved with the button down. Kept inside `area`, so dragging
    /// past the edge selects up to the edge and not beyond it.
    pub(super) fn drag(&mut self, at: (u16, u16), area: Rect) {
        if let (true, Some((from, _))) = (self.dragging, self.span) {
            self.span = Some((from, clamp(at, area)));
        }
    }

    /// Button up. Whether anything is selected: a click is not a selection.
    pub(super) fn finish(&mut self) -> bool {
        self.dragging = false;
        match self.span {
            Some((a, b)) if a != b => true,
            _ => {
                self.span = None;
                false
            }
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn is_active(&self) -> bool {
        self.span.is_some()
    }

    /// The two ends in reading order: first (column, row), last (column, row).
    fn ordered(&self) -> Option<((u16, u16), (u16, u16))> {
        let (a, b) = self.span?;
        Some(if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) })
    }

    /// The cells of row `y` that are selected, as a column range (`end`
    /// excluded), within `area`.
    fn cols(&self, y: u16, area: Rect) -> Option<(u16, u16)> {
        let ((x0, y0), (x1, y1)) = self.ordered()?;
        if y < y0 || y > y1 {
            return None;
        }
        let right = area.x + area.width;
        let from = if y == y0 { x0 } else { area.x };
        // The cell under the pointer is included, so a drag over one letter
        // selects that letter.
        let to = if y == y1 { (x1 + 1).min(right) } else { right };
        (from < to).then_some((from, to))
    }

    /// Show the selection (reversed video) and return what it covers, read
    /// from the cells just drawn. Called once per frame, after the screen.
    pub(super) fn paint(&self, buf: &mut Buffer, area: Rect) -> String {
        let mut out = Vec::new();
        for y in area.y..area.y + area.height {
            let Some((from, to)) = self.cols(y, area) else {
                continue;
            };
            let mut line = String::new();
            let mut x = from;
            while x < to {
                let cell = &mut buf[(x, y)];
                cell.modifier.insert(Modifier::REVERSED);
                line.push_str(cell.symbol());
                // A wide character fills two cells; its symbol is in the first.
                x += Span::raw(cell.symbol().to_owned()).width().max(1) as u16;
            }
            out.push(line.trim_end().to_owned());
        }
        out.join("\n")
    }
}

fn clamp((x, y): (u16, u16), area: Rect) -> (u16, u16) {
    (
        x.clamp(area.x, (area.x + area.width).saturating_sub(1)),
        y.clamp(area.y, (area.y + area.height).saturating_sub(1)),
    )
}

pub(super) fn contains(area: Rect, (x, y): (u16, u16)) -> bool {
    x >= area.x && x < area.x + area.width && y >= area.y && y < area.y + area.height
}

/// Make what is under the mouse a little brighter: a mix with the brand's warm
/// white. One rule for every button, whatever its own colours are.
pub(super) fn hover(buffer: &mut Buffer, area: Rect) {
    let mix = |color: Color, base: (u8, u8, u8)| {
        let (r, g, b) = match color {
            Color::Rgb(r, g, b) => (r, g, b),
            _ => base,
        };
        let step = |from: u8, to: u8| from + (f32::from(to.saturating_sub(from)) * 0.22) as u8;
        Color::Rgb(step(r, 0xff), step(g, 0xe9), step(b, 0xc7))
    };
    for at in area.intersection(buffer.area).positions() {
        let cell = &mut buffer[at];
        // Reversed, the text's colour is the one behind it.
        if cell.modifier.contains(Modifier::REVERSED) {
            cell.fg = mix(cell.fg, (0x9a, 0x8e, 0x80));
        } else {
            cell.bg = mix(cell.bg, (0x1c, 0x18, 0x15));
        }
    }
}

/// Put `text` on the system clipboard. Returns how, for the notice.
///
/// Two routes, because neither always works: a helper program reaches the
/// clipboard of the desktop, which a terminal over SSH cannot; OSC 52 asks
/// the *terminal* to set it, which works over SSH but not in every terminal
/// (and tmux wants `set-clipboard on`).
pub(super) fn to_clipboard(text: &str, out: &mut impl Write) -> &'static str {
    let helpers: [(&str, &[&str]); 3] = [
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("pbcopy", &[]),
    ];
    let mut how = "";
    for (program, args) in helpers {
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let wrote = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        // These helpers hand the text to the desktop and exit.
        if wrote && child.wait().is_ok_and(|s| s.success()) {
            how = program;
            break;
        }
    }
    let osc = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
    if out.write_all(osc.as_bytes()).and_then(|()| out.flush()).is_ok() && how.is_empty() {
        how = "the terminal";
    }
    how
}

/// The clipboard's text, read by running a helper: `wl-paste`, `xclip` or
/// `pbpaste`. `None` when there is none, or it holds no text. NAIVE: a
/// terminal's own paste (Ctrl+Shift+V) needs none of this and arrives as a
/// paste event; this is for the plain Ctrl+V, which a terminal gives the
/// program as a key and nothing else.
pub(super) fn from_clipboard() -> Option<String> {
    let helpers: [(&str, &[&str]); 3] = [
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-selection", "clipboard", "-o"]),
        ("pbpaste", &[]),
    ];
    helpers.iter().find_map(|(program, args)| {
        let out = Command::new(program)
            .args(*args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !text.is_empty()).then_some(text)
    })
}

/// Standard base64, by hand: one small function, not worth a crate.
fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_examples() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn a_drag_reads_back_what_was_drawn_in_reading_order() {
        let area = Rect::new(0, 0, 10, 3);
        let mut buf = Buffer::empty(area);
        buf.set_string(0, 0, "hello", ratatui::style::Style::new());
        buf.set_string(0, 1, "wide 世界", ratatui::style::Style::new());
        buf.set_string(0, 2, "last", ratatui::style::Style::new());
        let mut s = Select::default();
        // Dragged backwards, from the end to the start: same text.
        s.start((1, 2));
        s.drag((2, 0), area);
        assert!(s.finish());
        assert_eq!(s.paint(&mut buf, area), "llo\nwide 世界\nla");
        assert!(buf[(2, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(1, 0)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_click_selects_nothing_and_a_drag_past_the_edge_stops_at_it() {
        let area = Rect::new(2, 1, 5, 2);
        let mut s = Select::default();
        s.start((3, 1));
        assert!(!s.finish(), "no movement: not a selection");
        assert!(!s.is_active());
        s.start((3, 1));
        s.drag((40, 40), area);
        assert_eq!(s.ordered(), Some(((3, 1), (6, 2))));
    }
}
