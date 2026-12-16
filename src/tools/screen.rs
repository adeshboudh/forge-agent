//! What a terminal looks like, as text for the model (docs/notes/pty.md).
//!
//! A program writes to a terminal in *commands*, not text: "go back to column
//! 0", "erase this line", "switch to the other screen". Read as a stream they
//! make a progress bar print a hundred lines, and a full-screen program
//! (`vim`, `less`, `top`) print nothing a person could read. A terminal
//! emulator applies the commands and keeps the result, which is what a person
//! looking at the window sees. `vt100` is that emulator; this wraps it.
//!
//! The model asks "what happened since I last looked", not "what is on the
//! screen", so the emulator alone is not enough. Two kinds of program:
//!
//! - **Line programs** (`cargo build`, `pytest`, a REPL): output scrolls. A
//!   row is *final* once it scrolls off the top, so with no scrollback the
//!   emulator's `on_scroll` callback hands over every final row, in order,
//!   losslessly. What has not scrolled yet is still on the 24-row screen and
//!   may yet change (a progress bar). The answer is the final rows plus the
//!   screen, minus the lines the model has already been shown.
//! - **Full-screen programs** switch to the alternate screen. There is no
//!   "since last time", only how it looks now: the answer is a snapshot, with
//!   the cursor, because that is where the program is waiting.
//!
//! A real terminal also *answers* programs. A full-screen program asks "where
//! is the cursor?" and "what are you?" by printing a code, then waits for the
//! terminal to type the answer back. `feed` returns those answers; the caller
//! writes them to the program. Only those two are answered; others (colours,
//! version) go unanswered, which costs the program a short wait, not a hang.
//!
//! NAIVE, on purpose: the screen is a fixed 24 x 80 (the program is not told
//! otherwise and cannot be resized); colours and styles are dropped, so the
//! model cannot see which menu entry is highlighted; and a line that wraps
//! exactly as it scrolls past a `take` may be split in two. Each is a
//! milestone of its own, not a reason to keep the old byte-stripper.

use std::num::NonZeroU16;

use vt100::capture::{BasicFormattedCaptureState, RowContents, basic_formatted_to_plain};
use vt100::{Callbacks, Parser};

pub const ROWS: u16 = 24;
pub const COLS: u16 = 80;

/// Final lines kept between two looks. Past twice this the oldest are dropped
/// (cutting once per doubling, not per line: shifting a quarter megabyte for
/// every line of `seq 1 200000` would cost more than the program).
const KEEP: usize = 256 * 1024;

#[derive(Default)]
struct Scrolled {
    /// Wrap-aware, so a long line that took three rows comes out as one.
    state: BasicFormattedCaptureState,
    /// Plain text of the rows that scrolled off, newest last. No trailing
    /// newline: the next row (or the screen) supplies it.
    text: String,
    dropped: usize,
    /// What the terminal says back to the program, collected during `feed`.
    replies: Vec<u8>,
    /// The same finished rows again, for the terminal log. A second copy
    /// because the model's is consumed by every look and the log must not
    /// depend on when the model looks.
    log_state: BasicFormattedCaptureState,
    log_text: String,
}

impl Callbacks for Scrolled {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        // Only the plain forms; `ESC[?6n` and the like are different questions.
        if i1.is_some() || i2.is_some() {
            return;
        }
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (c, first) {
            // Cursor position report: where the next character would go.
            ('n', 6) => {
                let (row, col) = screen.cursor_position();
                self.replies
                    .extend(format!("\x1b[{};{}R", row + 1, col + 1).bytes());
            }
            // Device attributes: "a VT100 with the advanced video option", the
            // plainest answer that still counts as an answer.
            ('c', 0) => self.replies.extend_from_slice(b"\x1b[?1;2c"),
            _ => {}
        }
    }

    fn on_scroll(&mut self, row: RowContents<'_>, alternate_screen: bool) {
        // A full-screen program redraws; its rows scrolling away are not output.
        if alternate_screen {
            return;
        }
        let mut formatted = String::new();
        // Writing to a `String` cannot fail.
        let _ = row.write_formatted_basic(&mut formatted, &mut self.state);
        self.text.extend(basic_formatted_to_plain(&formatted));
        let mut for_log = String::new();
        let _ = row.write_formatted_basic(&mut for_log, &mut self.log_state);
        self.log_text.extend(basic_formatted_to_plain(&for_log));
        if self.text.len() > 2 * KEEP {
            let mut cut = self.text.len() - KEEP;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.dropped += cut;
        }
    }
}

/// What the model is told after a look.
#[derive(Debug, PartialEq, Eq)]
pub struct Taken {
    pub text: String,
    /// Bytes of final output discarded because nobody looked for too long.
    pub dropped: usize,
}

pub struct Emulator {
    parser: Parser<Scrolled>,
    /// The screen's lines as of the last look, which the model has been shown.
    shown: Vec<String>,
}

impl Default for Emulator {
    fn default() -> Self {
        Self::new()
    }
}

impl Emulator {
    pub fn new() -> Self {
        let (rows, cols) = (
            NonZeroU16::new(ROWS).expect("nonzero"),
            NonZeroU16::new(COLS).expect("nonzero"),
        );
        // Scrollback 0: rows go to `on_scroll` instead of piling up inside.
        Self {
            parser: Parser::new_with_callbacks(rows, cols, 0, Scrolled::default()),
            shown: Vec::new(),
        }
    }

    /// Process what the program printed. Returns what the terminal answers, to
    /// be written back to the program (empty almost always).
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.process(bytes);
        std::mem::take(&mut self.parser.callbacks_mut().replies)
    }

    /// The rows that have scrolled off since the last call, as plain text for
    /// the terminal log. Rows after the first begin with the line break that
    /// ends the row before, so successive calls join into the right text.
    pub fn drain_log(&mut self) -> String {
        std::mem::take(&mut self.parser.callbacks_mut().log_text)
    }

    /// The screen as it is now, trailing blank rows dropped, for a person
    /// watching. Unlike `take` it consumes nothing. A full-screen program shows
    /// as the picture it has drawn, which is the point of watching it.
    pub fn view(&self) -> String {
        lines_of(&self.parser.screen().contents()).join("\n")
    }

    /// What is on the screen now, as lines: what a terminal that has ended
    /// leaves behind. Empty for a full-screen program, whose screen is a
    /// picture and not output.
    pub fn final_lines(&self) -> String {
        let screen = self.parser.screen();
        if screen.alternate_screen() {
            return String::new();
        }
        lines_of(&screen.contents()).join("\n")
    }

    /// Whether arrow keys are to be sent in the program's own mode (`ESC O A`)
    /// rather than the default (`ESC [ A`). `less` and `vim` switch it on.
    pub fn application_cursor(&self) -> bool {
        self.parser.screen().application_cursor()
    }

    /// Everything the model has not yet seen, and marks it seen.
    pub fn take(&mut self) -> Taken {
        let screen = self.parser.screen();
        if screen.alternate_screen() {
            let (row, col) = screen.cursor_position();
            let body = lines_of(&screen.contents()).join("\n");
            return Taken {
                text: format!(
                    "[a full-screen program is running; this is the screen as it is now, \
                     cursor at row {} column {}]\n{body}",
                    row + 1,
                    col + 1
                ),
                dropped: 0,
            };
        }
        let visible = lines_of(&screen.contents());
        let scrolled = self.parser.callbacks_mut();
        let text = std::mem::take(&mut scrolled.text);
        let dropped = std::mem::take(&mut scrolled.dropped);
        // The next stretch of rows starts at the top of the screen, not
        // mid-way through a wrapped line.
        scrolled.state = BasicFormattedCaptureState::default();

        // Rows that scrolled off, then rows still on screen: the order they
        // were written. What the model was shown last time is the top of this
        // (those rows are either still on screen or scrolled off since), unless
        // the program rewrote them, so only the lines from the first difference
        // on are new.
        let mut all: Vec<String> = Vec::new();
        if !text.is_empty() {
            all.extend(text.split('\n').map(|line| line.trim_end().to_owned()));
        }
        all.extend(visible.iter().cloned());
        trim_blank_tail(&mut all);
        let same = all
            .iter()
            .zip(&self.shown)
            .take_while(|(now, before)| now == before)
            .count();
        let fresh = all[same..].join("\n");
        self.shown = visible;
        Taken {
            text: fresh,
            dropped,
        }
    }
}

/// The screen's text as lines, without the blank rows under the last one.
fn lines_of(contents: &str) -> Vec<String> {
    let mut lines: Vec<String> = contents
        .split('\n')
        .map(|line| line.trim_end().to_owned())
        .collect();
    trim_blank_tail(&mut lines);
    lines
}

fn trim_blank_tail(lines: &mut Vec<String>) {
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\r\n")).collect()
    }

    #[test]
    fn a_progress_bar_is_its_last_state_not_a_line_per_redraw() {
        let mut term = Emulator::new();
        term.feed(b"building\r\n\rprogress 10%\rprogress 50%\rprogress 100%\r\ndone\r\n");
        assert_eq!(term.take().text, "building\nprogress 100%\ndone");
    }

    #[test]
    fn output_longer_than_the_screen_loses_nothing_and_stays_in_order() {
        let mut term = Emulator::new();
        term.feed(lines(100).as_bytes());
        let text = term.take().text;
        let want: Vec<String> = (1..=100).map(|i| format!("line {i}")).collect();
        assert_eq!(text.split('\n').collect::<Vec<_>>(), want);
    }

    #[test]
    fn a_second_look_shows_only_what_is_new() {
        let mut term = Emulator::new();
        term.feed(lines(60).as_bytes());
        term.take();
        assert_eq!(term.take().text, "", "nothing happened in between");
        term.feed(b"line 61\r\nline 62\r\n");
        assert_eq!(term.take().text, "line 61\nline 62");
        // Enough to scroll everything shown last time off the screen.
        let more: String = (1..=100).map(|i| format!("more {i}\r\n")).collect();
        term.feed(more.as_bytes());
        let text = term.take().text;
        assert_eq!(text.split('\n').count(), 100, "{text}");
        assert!(!text.contains("line "), "nothing from before is repeated");
    }

    #[test]
    fn a_prompt_that_gets_an_answer_shows_the_answer() {
        let mut term = Emulator::new();
        term.feed(b"Python 3.12\r\n>>> ");
        assert_eq!(term.take().text, "Python 3.12\n>>>");
        // The program echoes the typed line, prints the result and prompts again.
        term.feed(b"1+1\r\n2\r\n>>> ");
        assert_eq!(term.take().text, ">>> 1+1\n2\n>>>");
    }

    #[test]
    fn colours_and_window_titles_never_reach_the_model() {
        let mut term = Emulator::new();
        let mut bytes = Vec::new();
        for _ in 0..40 {
            bytes.extend_from_slice(b"\x1b[31mred\x1b[0m plain\x1b]0;title\x07 done\r\n");
        }
        term.feed(&bytes);
        let text = term.take().text;
        assert!(
            !text.contains('\u{1b}') && !text.contains("title"),
            "{text}"
        );
        assert_eq!(text.matches("red plain done").count(), 40);
    }

    #[test]
    fn a_long_line_that_wraps_is_still_one_line() {
        let long = "x".repeat(200);
        let mut term = Emulator::new();
        term.feed(format!("{long}\r\n").as_bytes());
        assert_eq!(term.take().text, long, "on the screen");
        // Pushed off the top, where only the scroll callback sees it.
        let mut term = Emulator::new();
        term.feed(format!("{long}\r\n{}", lines(60)).as_bytes());
        let text = term.take().text;
        assert_eq!(text.lines().next(), Some(long.as_str()), "scrolled off");
    }

    #[test]
    fn a_full_screen_program_is_shown_as_the_screen_with_its_cursor() {
        let mut term = Emulator::new();
        term.feed(b"$ vim\r\n");
        term.take();
        term.feed(b"\x1b[?1049h\x1b[2J\x1b[HFILE: notes.txt\x1b[3;1H-- INSERT --");
        let text = term.take().text;
        assert!(text.starts_with("[a full-screen program"), "{text}");
        assert!(text.contains("FILE: notes.txt") && text.contains("-- INSERT --"));
        assert!(text.contains("cursor at row 3 column 13"), "{text}");
        // Asked again while it is still up, it is still the screen.
        assert!(term.take().text.contains("-- INSERT --"));
        // On exit the shell is back and what was there is not repeated.
        term.feed(b"\x1b[?1049l");
        assert_eq!(term.take().text, "");
        term.feed(b"$ ");
        assert_eq!(
            term.take().text,
            "$",
            "the earlier `$ vim` was already shown"
        );
    }

    #[test]
    fn a_flood_is_bounded_and_keeps_the_end() {
        let mut term = Emulator::new();
        for chunk in (1..=200_000).collect::<Vec<u32>>().chunks(1000) {
            let text: String = chunk.iter().map(|i| format!("{i}\r\n")).collect();
            term.feed(text.as_bytes());
        }
        let taken = term.take();
        assert!(taken.dropped > 0, "the start was discarded");
        assert!(taken.text.len() <= 2 * KEEP + 1000, "{}", taken.text.len());
        assert!(taken.text.ends_with("200000"));
    }

    #[test]
    fn the_terminal_answers_where_the_cursor_is() {
        let mut term = Emulator::new();
        // After "abc" the next character would go to row 1, column 4 (1-based).
        assert_eq!(term.feed(b"abc\x1b[6n"), b"\x1b[1;4R");
        assert_eq!(term.feed(b"\r\n\r\nxy\x1b[6n"), b"\x1b[3;3R");
        // Asked in two pieces, answered once the question is complete.
        assert_eq!(term.feed(b"\x1b["), b"");
        assert_eq!(term.feed(b"6n"), b"\x1b[3;3R");
    }

    #[test]
    fn the_terminal_says_what_it_is_and_ignores_questions_it_was_not_asked_to_answer() {
        let mut term = Emulator::new();
        assert_eq!(term.feed(b"\x1b[c"), b"\x1b[?1;2c");
        assert_eq!(term.feed(b"\x1b[0c"), b"\x1b[?1;2c");
        // Secondary attributes, the `?` forms and a status request: not answered.
        assert_eq!(term.feed(b"\x1b[>c\x1b[?6n\x1b[5n\x1b[>q"), b"");
        // Ordinary output answers nothing.
        assert_eq!(term.feed(b"hello\r\n"), b"");
    }

    #[test]
    fn arrow_keys_follow_the_mode_the_program_asked_for() {
        let mut term = Emulator::new();
        assert!(!term.application_cursor());
        term.feed(b"\x1b[?1h");
        assert!(term.application_cursor());
        term.feed(b"\x1b[?1l");
        assert!(!term.application_cursor());
    }

    #[test]
    fn the_log_gets_every_finished_line_whether_or_not_the_model_looks() {
        let mut term = Emulator::new();
        let mut log = String::new();
        // 100 lines in pieces, with the model looking at none of them.
        for chunk in (1..=100).collect::<Vec<u32>>().chunks(7) {
            let text: String = chunk.iter().map(|i| format!("line {i}\r\n")).collect();
            term.feed(text.as_bytes());
            log.push_str(&term.drain_log());
        }
        // 23 lines and the blank row the cursor is on stay on the screen.
        let want: Vec<String> = (1..=77).map(|i| format!("line {i}")).collect();
        assert_eq!(log, want.join("\n"), "no gaps, no repeats, no stray breaks");
        assert!(
            term.final_lines().starts_with("line 78\nline 79"),
            "{}",
            term.final_lines()
        );
        assert!(term.final_lines().ends_with("line 100"));
        // The model's own view is untouched by the log draining.
        assert!(term.take().text.starts_with("line 1\nline 2"));
    }

    #[test]
    fn a_full_screen_program_leaves_nothing_for_the_log() {
        let mut term = Emulator::new();
        term.feed(b"\x1b[?1049h\x1b[2JMENU");
        for _ in 0..40 {
            term.feed(b"\r\nredrawn");
        }
        assert_eq!(term.drain_log(), "");
        assert_eq!(term.final_lines(), "");
    }

    #[test]
    fn a_character_split_between_two_reads_is_not_broken() {
        let bytes = "héllo wörld\r\n".as_bytes();
        let mut term = Emulator::new();
        term.feed(&bytes[..2]);
        term.feed(&bytes[2..]);
        assert_eq!(term.take().text, "héllo wörld");
    }
}
