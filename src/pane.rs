//! A pane: a program on a PTY plus a terminal emulator (ticket #2,
//! `docs/notes/emulator.md`; spec decision "one grid, two readers").
//!
//! The problem this solves: a shell writes escape sequences ("move the cursor
//! back two columns", "switch to the alternate screen"), so the bytes are not
//! the screen. Something has to interpret them, and the person and the model
//! must read the *same* interpretation. That something is `vt100::Parser`; this
//! type is the glue that feeds it from a real PTY.
//!
//! NAIVE: this is the library piece only. There is no server, no scrollback
//! reading and no rendering for a client yet. Resize is here so the server
//! (ticket #5) can match PTY sizes to its layout; tickets #3 (server),
//! #6 (TUI) and #7 (agent tools) add those, each on top of `screen_text`.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};

use crate::tools::bash::is_credential;

/// What the program is told its terminal is. Our earlier terminals said `dumb`
/// so programs would not draw; a pane exists to host programs that do.
const TERM: &str = "xterm-256color";

/// Lines kept above the visible screen. NAIVE: a fixed number; ticket #9 (mouse
/// wheel) and the model's scrollback tail decide what is actually needed.
const SCROLLBACK_LINES: usize = 1000;

/// What to run, and how big its screen is.
#[derive(Debug, Clone)]
pub struct PaneSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub rows: u16,
    pub cols: u16,
}

impl PaneSpec {
    /// A command on an 80x24 screen, the size every terminal defaults to.
    pub fn command<I, S>(program: &str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            rows: 24,
            cols: 80,
        }
    }
}

#[derive(Debug)]
pub struct PaneError(String);

impl std::fmt::Display for PaneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PaneError {}

/// `portable-pty` reports `anyhow::Error`; only its message matters here.
fn failed(what: &str, error: impl std::fmt::Display) -> PaneError {
    PaneError(format!("{what}: {error}"))
}

/// One cell of the visible screen with its colours and attributes, for a
/// client to draw (ticket #6). Plain `Snapshot` stays text-only for the
/// model; this is the picture for the person. Same emulator object, so the
/// two cannot disagree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TermColor {
    Default,
    Idx(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedCell {
    /// The text in this cell, usually one character. Empty for a blank cell.
    pub text: String,
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

/// The visible screen as drawable cells plus the cursor, one instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedSnapshot {
    /// One entry per visible row, each with one entry per column.
    pub rows: Vec<Vec<FormattedCell>>,
    pub cursor: (u16, u16),
}

fn term_color(color: &vt100::Color) -> TermColor {
    match color {
        vt100::Color::Default => TermColor::Default,
        vt100::Color::Idx(n) => TermColor::Idx(*n),
        vt100::Color::Rgb(r, g, b) => TermColor::Rgb(*r, *g, *b),
    }
}

/// What a pane looked like at one instant. All three parts come from a single
/// lock hold, so they agree with each other.
///
/// Why one call and not three: if the model asked for the history, then the
/// screen, a line could scroll off between the two reads and show up in both or
/// neither. Same reason a database reads inside one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Rows that have scrolled off the top, oldest first, ending just above the
    /// first row of `screen`. Rows as drawn, not logical lines: a long line that
    /// wrapped is several entries.
    pub scrollback: Vec<String>,
    /// The visible screen, as `Pane::screen_text`.
    pub screen: String,
    /// `(row, column)` of the cursor on the visible screen, both from zero.
    pub cursor: (u16, u16),
}

/// Who typed bytes into a pane: the person at the keyboard or the agent.
/// The server's input request carries this so a shell pane can tell a human
/// keystroke (which buys typing priority) from the agent's own writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputSource {
    /// The person, via the TUI client. This is the default so older clients
    /// that do not name a source keep today's behavior.
    #[default]
    Person,
    /// The main agent, via its pane tools.
    Agent,
}

/// A running program and the screen it has drawn so far.
pub struct Pane {
    /// Shared with the reader thread, which is the only writer. A `Mutex`, not
    /// a channel: readers want the *current* screen, never a queue of changes.
    screen: Arc<Mutex<vt100::Parser>>,
    /// When the reader thread last saw output. Kind detection (ticket #10)
    /// reads the quiet time off this; the emulator holds no timestamps.
    last_output: Arc<Mutex<Instant>>,
    /// The starting agent's label, if it set one. Overrides kind detection.
    label: Mutex<Option<String>>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    /// When the person last typed into this pane. Agent writes check it for
    /// typing priority (ticket #7); the check itself lives in `pane_tools`
    /// so the rule has one home for both the socket path and the tools.
    last_person: Mutex<Option<Instant>>,
    /// Ticket #11's hook: a pane running a sub-agent program is outside
    /// forge's control, so the main agent's writes there are never refused
    /// for typing priority. Off unless something marks it.
    agent_exempt: AtomicBool,
    /// Ticket #11's permanent marker: once a sub-agent pane, always one. Set
    /// together with `agent_exempt` by `mark_ungoverned` and never cleared,
    /// so clearing a label cannot unmark the pane.
    ungoverned: AtomicBool,
    /// Held so the PTY stays open for the pane's life; `resize` goes through
    /// it. Dropping it hangs up the terminal.
    ///
    /// Behind a lock so a pane can be shared across threads: the server
    /// (ticket #3) holds every pane in one map while each connection task
    /// reads a clone. The master is never called through this lock, only
    /// kept alive; the trait itself is `Send` but not `Sync`.
    _master: Mutex<Box<dyn MasterPty + Send>>,
}

impl Pane {
    pub fn spawn(spec: &PaneSpec) -> Result<Self, PaneError> {
        // A screen with no rows or columns has nowhere to put a cursor, and the
        // emulator refuses to build one.
        let (Some(rows), Some(cols)) = (NonZeroU16::new(spec.rows), NonZeroU16::new(spec.cols))
        else {
            return Err(PaneError(
                "a pane needs at least one row and one column".into(),
            ));
        };
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: spec.rows,
                cols: spec.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| failed("cannot open a terminal", e))?;

        let mut builder = CommandBuilder::new(&spec.program);
        builder.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            builder.cwd(cwd);
        }
        builder.env_clear();
        for (name, value) in pane_env(std::env::vars_os()) {
            builder.env(name, value);
        }

        let child = pair
            .slave
            .spawn_command(builder)
            .map_err(|e| failed("cannot start the program", e))?;
        // Only the program holds the slave now, so its exit ends our reads.
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| failed("cannot read the terminal", e))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| failed("cannot write to the terminal", e))?;

        let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, SCROLLBACK_LINES)));
        let last_output = Arc::new(Mutex::new(Instant::now()));
        let feeding = screen.clone();
        let fed_at = last_output.clone();
        // A plain thread: the master is a blocking file descriptor, the same
        // reason `tools::pty` uses one.
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                lock(&feeding).process(&chunk[..n]);
                // Output time, not creation time: a pane that never prints
                // goes idle from spawn, which is what "quiet for N seconds"
                // means.
                *lock(&fed_at) = Instant::now();
            }
        });

        Ok(Self {
            screen,
            last_output,
            label: Mutex::new(None),
            writer: Mutex::new(writer),
            child: Mutex::new(child),
            last_person: Mutex::new(None),
            agent_exempt: AtomicBool::new(false),
            ungoverned: AtomicBool::new(false),
            _master: Mutex::new(pair.master),
        })
    }

    /// The visible screen as plain text, one line per row, no colours, no
    /// escape bytes, trailing blank space trimmed. This is what the model reads.
    pub fn screen_text(&self) -> String {
        lock(&self.screen).screen().contents()
    }

    /// `(row, column)` of the cursor, both from zero.
    pub fn cursor(&self) -> (u16, u16) {
        lock(&self.screen).screen().cursor_position()
    }

    /// The visible screen, the cursor, and up to `tail_lines` rows of history,
    /// all as of one instant. This is what the model reads (spec: "visible grid,
    /// bounded scrollback tail, cursor position, no ANSI, taken at call time").
    ///
    /// The history is empty while a program is on the alternate screen (vim,
    /// htop): that screen has no scrollback, and the model should see what the
    /// person sees.
    pub fn snapshot(&self, tail_lines: usize) -> Snapshot {
        let mut parser = lock(&self.screen);
        let screen = parser.screen_mut();
        let text = screen.contents();
        let cursor = screen.cursor_position();
        let scrollback = history_tail(screen, tail_lines);
        Snapshot {
            scrollback,
            screen: text,
            cursor,
        }
    }

    /// The visible screen as drawable cells plus the cursor, one instant.
    /// This is what the TUI draws (ticket #6); the model keeps reading
    /// `snapshot`. Both come from the same emulator object, so "one grid,
    /// two readers" holds.
    ///
    /// NAIVE: a full screen per call, no diff. A busy pane with two viewers
    /// polling is two full grids per tick; `contents_diff`/`rows_diff` would
    /// send only what changed (ticket #9 or later).
    pub fn formatted(&self) -> FormattedSnapshot {
        formatted_of(&lock(&self.screen))
    }

    /// The screen `offset` rows up in the scrollback, for the TUI's wheel
    /// scroll (ticket #9). Served the way `snapshot` is: move the scroll
    /// position, copy the cells, move it back, under one lock hold, so no
    /// other reader sees the screen mid-scroll. The offset clamps to what
    /// history exists; the return also carries the total and the clamped
    /// offset so the client can snap back to live when new output lands.
    pub fn formatted_at(&self, offset: usize) -> (FormattedSnapshot, usize, usize) {
        let mut parser = lock(&self.screen);
        let total = parser.screen().scrollback_len();
        let at = offset.min(total);
        parser.screen_mut().set_scrollback(at);
        let snap = formatted_of(&parser);
        parser.screen_mut().set_scrollback(0);
        (snap, total, at)
    }

    /// How many history rows exist above the visible screen.
    pub fn scrollback_len(&self) -> usize {
        lock(&self.screen).screen().scrollback_len()
    }

    /// The mouse tracking the program asked for (ticket #9): the mode and
    /// encoding the TUI must re-encode forwarded events in.
    pub fn mouse_mode(&self) -> (crate::mouse::MouseMode, crate::mouse::MouseEncoding) {
        let parser = lock(&self.screen);
        let screen = parser.screen();
        (
            crate::mouse::mode_from_vt100(screen.mouse_protocol_mode()),
            crate::mouse::encoding_from_vt100(screen.mouse_protocol_encoding()),
        )
    }

    /// The current screen size as `(rows, columns)`.
    ///
    /// Why expose it: the server (ticket #5) computes a rectangle per pane
    /// from its layout tree and then resizes each PTY to match; tests check
    /// the rectangles line up by reading this back.
    pub fn size(&self) -> (u16, u16) {
        let parser = lock(&self.screen);
        let (rows, cols) = parser.screen().size();
        (rows.get(), cols.get())
    }

    /// Resize the PTY and the emulator together.
    ///
    /// Both change, or neither does: a PTY the kernel sized but the emulator
    /// did not would show the program's new lines in the wrong places, and
    /// the reverse would wrap them wrongly. A program that cares gets
    /// `SIGWINCH` from the PTY resize and redraws itself.
    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), PaneError> {
        let (Some(want_rows), Some(want_cols)) = (NonZeroU16::new(rows), NonZeroU16::new(cols))
        else {
            return Err(PaneError(
                "a pane needs at least one row and one column".into(),
            ));
        };
        // The kernel side first: if it fails the emulator keeps describing
        // the old size, so the two never disagree.
        lock(&self._master)
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| failed("cannot resize the terminal", e))?;
        lock(&self.screen).set_size(want_rows, want_cols);
        Ok(())
    }

    /// Whether the program is still alive.
    ///
    /// Why `try_wait`: the server (ticket #3) reports which panes are live so
    /// a client can ask before closing a space with shells in it. A wait that
    /// finds an exit reaps the child; calling it again reports the same exit.
    /// NAIVE: aliveness only. The kind above it (shell, command, server,
    /// agent) is observed from the pid, the foreground group and the output
    /// clock in `crate::pane_kinds`, polled on request by the server.
    pub fn is_running(&self) -> bool {
        match lock(&self.child).try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => false,
            // An error answers nothing; assume live so a client asks first
            // rather than killing a shell it cannot see.
            Err(_) => true,
        }
    }

    /// The root program's process id, for kind detection (ticket #10): the
    /// reader walks the tree under it for listeners and matches its name
    /// against the agent table. `None` when the child is already reaped.
    pub fn root_pid(&self) -> Option<u32> {
        lock(&self.child).process_id()
    }

    /// The terminal's foreground process group (`tcgetpgrp` on the PTY), for
    /// kind detection: a shell at a prompt foregrounds itself, a running
    /// command foregrounds the child. `None` off Unix or when the kernel has
    /// no answer (the program just exited).
    pub fn foreground_pgid(&self) -> Option<i32> {
        #[cfg(unix)]
        {
            lock(&self._master).process_group_leader()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// How long since the pane last produced output. Detection polls this on
    /// request; there is no background watcher.
    pub fn quiet_for(&self) -> Duration {
        lock(&self.last_output).elapsed()
    }

    /// The starting agent's label, if it set one through the server.
    pub fn label(&self) -> Option<String> {
        lock(&self.label).clone()
    }

    /// Record the starting agent's label. An empty string clears it back to
    /// observation.
    pub fn set_label(&self, label: Option<String>) {
        let label = label.filter(|l| !l.is_empty());
        *lock(&self.label) = label;
    }

    /// Type bytes into the program, as a keyboard would.
    ///
    /// NAIVE: a blocking write. A program that is not reading can stall the
    /// caller once the kernel buffer fills; `tools::pty` wraps this in
    /// `spawn_blocking`, and the server (ticket #3) will do the same.
    pub fn send(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut writer = lock(&self.writer);
        writer.write_all(bytes)?;
        writer.flush()
    }

    /// Remember that the person typed into this pane just now. The TUI client
    /// (ticket #6) calls this through the server's input request; agent tools
    /// never do, which is exactly how the server tells the two apart.
    pub fn note_person_input(&self) {
        *lock(&self.last_person) = Some(Instant::now());
    }

    /// When the person last typed here, if ever. Agent writes compare this
    /// against the 2-second window; the comparison lives in `pane_tools`.
    pub fn last_person_input(&self) -> Option<Instant> {
        *lock(&self.last_person)
    }

    /// Mark this pane as running a sub-agent program (ticket #11's hook).
    /// Writes there are never refused for typing priority. Off by default;
    /// nothing sets it yet except tests, by hand.
    pub fn set_agent_exempt(&self, exempt: bool) {
        self.agent_exempt.store(exempt, Ordering::Relaxed);
    }

    /// Whether typing priority skips this pane. A permanently marked pane
    /// stays exempt even if someone hands `set_agent_exempt(false)` a stale
    /// reason to clear it: ungoverned is sticky, exemption follows it.
    pub fn is_agent_exempt(&self) -> bool {
        self.agent_exempt.load(Ordering::Relaxed) || self.ungoverned.load(Ordering::Relaxed)
    }

    /// Permanently mark this pane as running a sub-agent program forge does
    /// not govern. One way: nothing here, and no model tool, ever clears it.
    pub fn mark_ungoverned(&self) {
        self.ungoverned.store(true, Ordering::Relaxed);
        self.agent_exempt.store(true, Ordering::Relaxed);
    }

    /// Whether this pane was marked as a sub-agent pane. Reported by the
    /// server so the TUI can show it; the model has no tool that changes it.
    pub fn is_ungoverned(&self) -> bool {
        self.ungoverned.load(Ordering::Relaxed)
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        // Killing the program that leads the PTY's session makes the kernel hang
        // up the terminal on the rest of its process group, so a shell's
        // children go too. NAIVE: a program that starts its own session escapes.
        let _ = lock(&self.child).kill();
    }
}

/// The last `max` rows that have scrolled off the top, oldest first.
///
/// The emulator has no "give me row N of history". It has a scroll position
/// *inside the screen object*: set it to N and the visible rows become the view
/// N lines further up. So we move that position, copy the rows that appear, and
/// move it back to 0. The caller holds the lock the whole time, so no other
/// reader can see the screen while it is scrolled; and the emulator itself puts
/// the position back to 0 whenever new output arrives.
fn history_tail(screen: &mut vt100::Screen, max: usize) -> Vec<String> {
    let total = screen.scrollback_len();
    let want = max.min(total);
    let (rows, cols) = screen.size();
    let mut out = Vec::with_capacity(want);
    // Index 0 is the oldest row ever kept. Walk forward from the first wanted
    // row, one screenful at a time: at position `total - first` the top row of
    // the view is exactly row `first` of history.
    let mut first = total - want;
    while first < total {
        let n = (total - first).min(usize::from(rows.get()));
        screen.set_scrollback(total - first);
        out.extend(
            screen
                .rows(0, cols.get())
                .take(n)
                .map(|row| row.trim_end().to_string()),
        );
        first += n;
    }
    screen.set_scrollback(0);
    out
}

/// The visible screen as drawable cells, read from an already-locked
/// parser. Shared by `formatted` and `formatted_at` so the scrolled view
/// and the live view cannot disagree on what a cell is.
fn formatted_of(parser: &vt100::Parser) -> FormattedSnapshot {
    let screen = parser.screen();
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let mut out = Vec::with_capacity(rows as usize);
    for r in 0..rows {
        let mut line = Vec::with_capacity(cols as usize);
        for c in 0..cols {
            match screen.cell(r, c) {
                Some(cell) => line.push(FormattedCell {
                    text: cell.contents().to_owned(),
                    fg: term_color(&cell.fgcolor()),
                    bg: term_color(&cell.bgcolor()),
                    bold: cell.bold(),
                    italic: cell.italic(),
                    underline: cell.underline(),
                    inverse: cell.inverse(),
                }),
                None => line.push(FormattedCell {
                    text: String::new(),
                    fg: TermColor::Default,
                    bg: TermColor::Default,
                    bold: false,
                    italic: false,
                    underline: false,
                    inverse: false,
                }),
            }
        }
        out.push(line);
    }
    FormattedSnapshot {
        rows: out,
        cursor: screen.cursor_position(),
    }
}

/// A poisoned lock means the reader thread panicked mid-write. The screen text
/// is still valid text, so show it rather than panic the caller too.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The environment a pane's program starts with: ours without credentials, plus
/// a real terminal type.
///
/// Why strip credentials: the model can type into a pane, so a pane must not
/// hand it keys the person exported. This is the same rule `bash` applies.
/// Pure on purpose, so a test can check it without touching the process's own
/// environment (which other tests read at the same time).
fn pane_env(inherited: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let mut env: Vec<_> = inherited.filter(|(name, _)| !is_credential(name)).collect();
    env.retain(|(name, _)| name != "TERM");
    env.push(("TERM".into(), TERM.into()));
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(list: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        list.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    #[test]
    fn credentials_are_dropped_and_the_rest_kept() {
        let env = pane_env(pairs(&[("PATH", "/bin"), ("OPENAI_API_KEY", "sk-secret")]).into_iter());
        assert!(env.iter().any(|(k, _)| k == "PATH"));
        assert!(!env.iter().any(|(k, _)| k == "OPENAI_API_KEY"));
    }

    #[test]
    fn term_is_ours_even_when_the_parent_says_dumb() {
        let env = pane_env(pairs(&[("TERM", "dumb")]).into_iter());
        let terms: Vec<_> = env.iter().filter(|(k, _)| k == "TERM").collect();
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].1, "xterm-256color");
    }
}
