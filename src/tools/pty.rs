//! Interactive commands in a terminal (docs/notes/pty.md).
//!
//! `bash` runs a command once, on pipes. Programs that ask questions, check
//! `isatty` or keep running need a pseudo-terminal and a model that can come
//! back to them: `pty_start` runs a command and returns what it printed,
//! `pty_write` types into it, `pty_close` ends it. Codex CLI's `exec_command`
//! and `write_stdin` are the same shape.
//!
//! The terminals belong to the session process and die with it. They are not
//! recorded, so after a resume the old ids are gone and the model is told so.
//!
//! What the model reads is a terminal emulator's view (`screen`), so a progress
//! bar is its last state and a full-screen program is a snapshot. The viewer in
//! `forge tui` still gets stripped bytes; moving it to the same view is its own
//! change.
//!
//! Terminals run as `TERM=xterm-256color`, so full-screen programs work: the
//! emulator answers the questions such a program asks its terminal, and
//! `pty_write` can press named keys (`keys`), which text cannot express.
//!
//! NAIVE, each on purpose: at most 8 terminals, never pruned; a fixed 24 x 80
//! screen; and since typing into a program is as powerful as `bash`, every
//! `pty_write` asks, which only the OS sandbox (checkpoint 5) can relax.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use schemars::JsonSchema;
use serde::Deserialize;

use super::bash::is_credential;
use super::keys;
use super::screen::{COLS, Emulator, ROWS};
use super::termlog::{Limits, TerminalLog};
use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};
use crate::platform::{self, ProcessTree};
use crate::session::terminals::{TerminalInfo, TerminalRead, Terminals};

const MAX_TERMINALS: usize = 8;
/// What a viewer can still read back. Unlike what the model takes it is never
/// consumed, so watching cannot cost the model any output. NAIVE: a fixed ring
/// of the last 64 KiB, so a viewer that stops for long enough misses some.
const HISTORY_CAP: usize = 64 * 1024;
/// A call returns once output has arrived and then been quiet this long: the
/// program is waiting for us, and waiting out the deadline would be pointless.
const SETTLE: Duration = Duration::from_millis(150);
const POLL: Duration = Duration::from_millis(20);
/// Output can trail the exit by a moment; this is how long to wait for it.
const EXIT_GRACE: Duration = Duration::from_millis(200);
const DEFAULT_WAIT_MS: u64 = 2_000;
const MAX_WAIT_MS: u64 = 30_000;
/// Codex bounds stdin the same way.
const MAX_TYPED_BYTES: usize = 8_000;

/// A real terminal type, because the emulator reads what programs draw. Colour
/// and pagers stay off: the model cannot see colour, and a pager would wait for
/// a key nobody presses.
const TERMINAL_ENV: [(&str, &str); 8] = [
    ("TERM", "xterm-256color"),
    ("NO_COLOR", "1"),
    ("COLORTERM", ""),
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("GH_PAGER", "cat"),
    ("LANG", "C.UTF-8"),
    ("LC_ALL", "C.UTF-8"),
];

/// What a terminal has printed.
struct Output {
    /// The terminal as the model sees it: everything is fed in, and a look
    /// takes what the model has not been shown.
    screen: Emulator,
    /// Bytes have arrived since the model last looked.
    fresh: bool,
    /// The program closed its end: nothing more will come.
    eof: bool,
    last: Instant,
    /// A copy for viewers, and the number of bytes that came before it.
    history: Vec<u8>,
    history_start: u64,
}

impl Output {
    /// Returns what the terminal answers the program (if it asked something),
    /// and the lines that finished scrolling, for the log.
    fn push(&mut self, bytes: &[u8]) -> (Vec<u8>, String) {
        self.history.extend_from_slice(bytes);
        if self.history.len() > HISTORY_CAP {
            let excess = self.history.len() - HISTORY_CAP;
            self.history.drain(..excess);
            self.history_start += excess as u64;
        }
        let replies = self.screen.feed(bytes);
        self.fresh = true;
        self.last = Instant::now();
        (replies, self.screen.drain_log())
    }
}

struct Terminal {
    command: String,
    out: Arc<Mutex<Output>>,
    /// Typing goes through `spawn_blocking`: a program that is not reading
    /// can block a write, and this runtime has one thread.
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    tree: ProcessTree,
    /// Everything it has finished printing, kept for searching (`termlog`).
    /// `None` when there is nowhere to keep it or it could not be made.
    log: Option<Arc<Mutex<TerminalLog>>>,
    /// Why there is no log, said to the model once.
    log_problem: Mutex<Option<String>>,
    /// The model has been told where the log is.
    announced: AtomicBool,
    /// ...and that it stopped, if it did.
    told_failure: AtomicBool,
    /// Dropping the master would hang the program up.
    _master: Mutex<Box<dyn MasterPty + Send>>,
}

impl Terminal {
    fn exit_code(&self) -> Option<u32> {
        match self.child.lock().unwrap().try_wait() {
            Ok(Some(status)) => Some(status.exit_code()),
            _ => None,
        }
    }

    /// The program leads its own session, so its process group is its pid.
    /// Killing the group takes whatever it started too; killing only the shell
    /// would leave a build or a server running.
    fn kill(&self) {
        self.tree.kill();
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.kill();
        // Reap it, or it lingers as a zombie. The kill above makes this quick.
        let _ = self.child.lock().unwrap().wait();
    }
}

/// `portable-pty` reports `anyhow::Error`; only its message matters here.
fn failed(what: &str, error: impl std::fmt::Display) -> String {
    format!("{what}: {error}")
}

/// `log_dir` is where this terminal's log goes, if it keeps one.
fn spawn(command: &str, cwd: &Path, log_dir: Option<&Path>) -> Result<Terminal, String> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| failed("cannot open a terminal", e))?;

    let shell = platform::shell();
    let mut builder = CommandBuilder::new(shell.program());
    builder.args(shell.args(command));
    builder.cwd(cwd);
    // The same rule as `bash`: credentials stay out of what the model runs.
    builder.env_clear();
    for (name, value) in std::env::vars_os().filter(|(name, _)| !is_credential(name)) {
        builder.env(name, value);
    }
    for (name, value) in TERMINAL_ENV {
        builder.env(name, value);
    }
    let child = pair
        .slave
        .spawn_command(builder)
        .map_err(|e| failed("cannot start the command", e))?;
    // Only the program holds the slave now, so its exit closes the master and
    // the reader sees the end.
    drop(pair.slave);

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| failed("cannot read the terminal", e))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| failed("cannot write to the terminal", e))?;

    let out = Arc::new(Mutex::new(Output {
        screen: Emulator::new(),
        fresh: false,
        eof: false,
        last: Instant::now(),
        history: Vec::new(),
        history_start: 0,
    }));
    let writer = Arc::new(Mutex::new(writer));
    let reading = out.clone();
    let (log, log_problem) = match log_dir.map(|dir| TerminalLog::create(dir, Limits::default())) {
        Some(Ok(log)) => (Some(Arc::new(Mutex::new(log))), None),
        Some(Err(problem)) => (None, Some(problem)),
        None => (None, None),
    };
    let logging = log.clone();
    // The terminal's answers to the program ("the cursor is at row 3") are
    // typed into it, so they use the same writer and lock as a person or the
    // model typing: one lock means an answer never lands in the middle of a
    // typed line. They are protocol, not input, so nothing records them.
    let (answers, to_send) = std::sync::mpsc::channel::<Vec<u8>>();
    let replying = writer.clone();
    // Its own thread: a program that stops reading its input blocks this write,
    // and the thread below must keep draining the program's output regardless.
    std::thread::spawn(move || {
        for bytes in to_send {
            let mut writer = replying.lock().unwrap();
            let _ = writer.write_all(&bytes).and_then(|()| writer.flush());
        }
    });
    // A plain thread: the master is a blocking file descriptor.
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let (replies, finished) = reading.lock().unwrap().push(&chunk[..n]);
                    if !replies.is_empty() {
                        let _ = answers.send(replies);
                    }
                    // Outside the screen's lock: a slow disk must not hold up
                    // anyone who wants to look at the terminal.
                    if let Some(log) = &logging {
                        log.lock().unwrap().append(&finished, SystemTime::now());
                    }
                }
            }
        }
        let last_screen = {
            let mut out = reading.lock().unwrap();
            out.eof = true;
            out.screen.final_lines()
        };
        if let Some(log) = &logging {
            log.lock().unwrap().finish(&last_screen, SystemTime::now());
        }
    });

    let tree = ProcessTree::of(child.process_id());
    Ok(Terminal {
        command: command.to_owned(),
        out,
        writer,
        child: Mutex::new(child),
        tree,
        log,
        log_problem: Mutex::new(log_problem),
        announced: AtomicBool::new(false),
        told_failure: AtomicBool::new(false),
        _master: Mutex::new(pair.master),
    })
}

#[derive(Default)]
struct Registry {
    next: u32,
    live: HashMap<u32, Arc<Terminal>>,
    /// Folders holding terminal logs, kept until the session ends: the model
    /// may want to search a build that has already finished.
    log_dirs: Vec<PathBuf>,
    /// Leftovers from a run that crashed have been cleared.
    swept: bool,
}

/// The session's terminals. Shared by the three tools.
#[derive(Default)]
pub struct Ptys {
    registry: Mutex<Registry>,
}

impl Ptys {
    fn get(&self, id: u32) -> Result<Arc<Terminal>, String> {
        self.registry
            .lock()
            .unwrap()
            .live
            .get(&id)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "no terminal {id}. It may have exited, or the session was resumed, which \
                     does not keep terminals. Start a new one with pty_start."
                )
            })
    }

    /// A number for the next terminal, taken before it starts so its log can
    /// be named after it.
    fn next_id(&self) -> u32 {
        let mut registry = self.registry.lock().unwrap();
        registry.next += 1;
        registry.next
    }

    /// Where terminal `id` keeps its log, under the session's artifacts folder
    /// (the model may already read there). The first time, whatever an earlier
    /// run of this session left is cleared: ids start again at 1.
    fn log_dir(&self, artifacts: Option<&Path>, id: u32) -> Option<PathBuf> {
        let root = artifacts?.join("terminals");
        let mut registry = self.registry.lock().unwrap();
        if !registry.swept {
            registry.swept = true;
            let _ = std::fs::remove_dir_all(&root);
        }
        let dir = root.join(id.to_string());
        registry.log_dirs.push(dir.clone());
        Some(dir)
    }

    fn add(&self, id: u32, terminal: Terminal) -> Result<Arc<Terminal>, String> {
        let mut registry = self.registry.lock().unwrap();
        if registry.live.len() >= MAX_TERMINALS {
            return Err(format!(
                "{MAX_TERMINALS} terminals are already open. Close one with pty_close first."
            ));
        }
        let terminal = Arc::new(terminal);
        registry.live.insert(id, terminal.clone());
        Ok(terminal)
    }

    fn remove(&self, id: u32) -> Option<Arc<Terminal>> {
        self.registry.lock().unwrap().live.remove(&id)
    }
}

impl Terminals for Ptys {
    fn list(&self) -> Vec<TerminalInfo> {
        let registry = self.registry.lock().unwrap();
        let mut found: Vec<TerminalInfo> = registry
            .live
            .iter()
            .map(|(id, terminal)| TerminalInfo {
                id: *id,
                command: terminal.command.clone(),
                running: terminal.exit_code().is_none(),
            })
            .collect();
        found.sort_by_key(|t| t.id);
        found
    }

    fn read(&self, id: u32, from: u64) -> Option<TerminalRead> {
        let terminal = self.registry.lock().unwrap().live.get(&id).cloned()?;
        let exit = terminal.exit_code();
        let out = terminal.out.lock().unwrap();
        let end = out.history_start + out.history.len() as u64;
        let lost = from < out.history_start;
        let from = from.clamp(out.history_start, end);
        let bytes = &out.history[(from - out.history_start) as usize..];
        // A read that ends in the middle of a character waits for the rest.
        let whole = complete_prefix(bytes);
        Some(TerminalRead {
            text: clean(&bytes[..whole]),
            next: from + whole as u64,
            lost,
            running: exit.is_none(),
            exit,
        })
    }

    fn write(&self, id: u32, text: &str) -> Result<(), String> {
        self.type_into(id, text)
    }
}

impl Ptys {
    /// What a person typed. The same writer as `pty_write`, under its lock.
    fn type_into(&self, id: u32, text: &str) -> Result<(), String> {
        if text.len() > MAX_TYPED_BYTES {
            return Err(format!("at most {MAX_TYPED_BYTES} bytes at once"));
        }
        let terminal = self
            .registry
            .lock()
            .unwrap()
            .live
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("no terminal {id}"))?;
        if terminal.exit_code().is_some() {
            return Err(format!("terminal {id} has exited"));
        }
        let mut writer = terminal.writer.lock().unwrap();
        writer
            .write_all(text.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|e| failed(&format!("could not type into terminal {id}"), e))
    }
}

/// How many leading bytes end on a character boundary.
fn complete_prefix(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        // `None` means the text is cut short at the end, not corrupt: wait.
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        // Corrupt in the middle: let `clean` replace it and move on.
        Err(_) => bytes.len(),
    }
}

impl Drop for Ptys {
    fn drop(&mut self) {
        let registry = self.registry.lock().unwrap();
        for terminal in registry.live.values() {
            terminal.kill();
        }
        // The session is over, and so is what its terminals printed.
        for dir in &registry.log_dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Drop escape sequences and normalize line ends. Lossy by design: see the
/// module notes.
fn clean(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek().copied() {
                // CSI: parameters, then a final byte in @ to ~.
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC (a window title, say): ends at BEL or ESC \.
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            // A terminal ends a line with CR LF; a CR alone is a redraw.
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The end of `text`, which is what a terminal's reader wants, within `max`
/// bytes.
fn tail(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!(
        "[... {start} earlier bytes omitted ...]\n{}",
        &text[start..]
    )
}

struct Collected {
    text: String,
    /// `Some` once the program has ended.
    exit: Option<u32>,
    /// What the model reads is not all there was.
    cut: bool,
}

/// Wait for the program to say something, then take what it said.
///
/// Returns when it exits, when output has arrived and gone quiet, at the
/// deadline, or when cancelled. A program that is still running at the
/// deadline is left alone: the model decides what to do about it.
async fn collect(terminal: &Terminal, wait: Duration, ctx: &ToolContext) -> Collected {
    let deadline = Instant::now() + wait;
    let mut exit = None;
    let mut exited_at = Instant::now();
    loop {
        if exit.is_none()
            && let Ok(Some(status)) = terminal.child.lock().unwrap().try_wait()
        {
            exit = Some(status.exit_code());
            exited_at = Instant::now();
        }
        {
            let out = terminal.out.lock().unwrap();
            if exit.is_some() && (out.eof || exited_at.elapsed() >= EXIT_GRACE) {
                break;
            }
            if exit.is_none() && out.fresh && out.last.elapsed() >= SETTLE {
                break;
            }
        }
        if Instant::now() >= deadline || ctx.cancel.is_cancelled() {
            break;
        }
        tokio::select! {
            () = ctx.cancel.cancelled() => break,
            () = tokio::time::sleep(POLL) => {}
        }
    }

    let taken = {
        let mut out = terminal.out.lock().unwrap();
        out.fresh = false;
        out.screen.take()
    };
    // The only moment anyone could notice a stale segment is when the model
    // looks, so that is when old ones are cleared (there is no timer).
    if let Some(log) = &terminal.log {
        log.lock().unwrap().sweep(SystemTime::now());
    }
    let mut text = taken.text;
    let cut = taken.dropped > 0 || text.len() > ctx.max_output_bytes;
    if taken.dropped > 0 {
        text = format!(
            "[... {} earlier bytes lost: too much output at once ...]\n{text}",
            taken.dropped
        );
    }
    Collected {
        text: tail(text, ctx.max_output_bytes),
        exit,
        cut,
    }
}

/// A line about the log, when the model needs one: where it is the first time
/// it hears of the terminal, again whenever what it was shown was cut short
/// (the rest is in there), and once if no log is being kept. Silence otherwise:
/// it is not worth tokens on every call.
fn log_note(terminal: &Terminal, cut: bool) -> Option<String> {
    if let Some(problem) = terminal.log_problem.lock().unwrap().take() {
        return Some(format!("no log is being kept for this terminal: {problem}"));
    }
    let log = terminal.log.as_ref()?.lock().unwrap();
    if let Some(why) = log.failure() {
        return (!terminal.told_failure.swap(true, Ordering::Relaxed))
            .then(|| format!("the log of this terminal stopped being written: {why}"));
    }
    let first = !terminal.announced.swap(true, Ordering::Relaxed);
    (first || cut).then(|| {
        format!(
            "log: {} ({} lines so far; only the last 12 hours are kept. Search it with grep, or \
             read a file in it with read_file)",
            platform::slashed(log.dir()),
            log.lines()
        )
    })
}

/// What the model reads: which terminal, whether it is alive, what it printed.
fn report(id: u32, collected: &Collected, note: Option<String>) -> String {
    let state = match collected.exit {
        Some(code) => format!("exited with code {code}"),
        None => "running".into(),
    };
    let body = if collected.text.trim().is_empty() {
        "(no new output)"
    } else {
        collected.text.trim_end()
    };
    match note {
        Some(note) => format!("pty {id} · {state}\n{body}\n\n{note}"),
        None => format!("pty {id} · {state}\n{body}"),
    }
}

fn wait_for(wait_ms: Option<u64>) -> Duration {
    Duration::from_millis(wait_ms.unwrap_or(DEFAULT_WAIT_MS))
}

fn check_wait(wait_ms: Option<u64>) -> Result<(), String> {
    match wait_ms {
        Some(ms) if ms > MAX_WAIT_MS => Err(format!("wait_ms is at most {MAX_WAIT_MS}")),
        _ => Ok(()),
    }
}

// --- pty_start ----------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PtyStartArgs {
    /// Shell command line, run by `bash -c` in a terminal in the workspace root.
    command: String,
    /// How long to wait for output before returning, in milliseconds. It
    /// returns sooner when the command exits or its output goes quiet.
    /// Defaults to 2000, at most 30000.
    wait_ms: Option<u64>,
}

pub struct PtyStart {
    ptys: Arc<Ptys>,
}

impl PtyStart {
    pub fn new(ptys: Arc<Ptys>) -> Self {
        Self { ptys }
    }
}

impl TypedTool for PtyStart {
    type Args = PtyStartArgs;

    fn name(&self) -> &'static str {
        "pty_start"
    }

    fn description(&self) -> &'static str {
        "Run a command in a real terminal and return what it printed. Use it for programs \
         that ask questions, need a terminal, or keep running (a REPL, an installer, a dev \
         server). If it is still running the reply says so and gives its terminal number: use \
         pty_write with that number to type to it or to read more output, and pty_close when \
         done. A command that finishes at once needs no number. Everything a terminal \
         prints is also saved in a log whose folder the reply names: search it with grep when \
         a long output was cut short. For ordinary one-shot commands use bash."
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ExternalEffect
    }

    fn validate(&self, args: &PtyStartArgs) -> Result<(), String> {
        if args.command.trim().is_empty() {
            return Err("command is empty".into());
        }
        check_wait(args.wait_ms)
    }

    async fn run(&self, args: PtyStartArgs, ctx: ToolContext) -> ToolOutcome {
        // Checked before spawning, so a refusal does not start and kill a program.
        if self.ptys.registry.lock().unwrap().live.len() >= MAX_TERMINALS {
            return ToolOutcome::fail(format!(
                "{MAX_TERMINALS} terminals are already open. Close one with pty_close first."
            ));
        }
        let id = self.ptys.next_id();
        let log_dir = self.ptys.log_dir(ctx.artifacts_dir.as_deref(), id);
        let terminal = match spawn(&args.command, &ctx.workspace_root, log_dir.as_deref()) {
            Ok(terminal) => terminal,
            Err(error) => return ToolOutcome::fail(error),
        };
        let terminal = match self.ptys.add(id, terminal) {
            Ok(added) => added,
            Err(error) => return ToolOutcome::fail(error),
        };
        let collected = collect(&terminal, wait_for(args.wait_ms), &ctx).await;
        let note = log_note(&terminal, collected.cut);
        if collected.exit.is_some() {
            // Finished, and its output is in the reply: nothing to come back to
            // (its log stays, for the model to search, until the session ends).
            self.ptys.remove(id);
        }
        ToolOutcome::success(report(id, &collected, note))
    }
}

// --- pty_write ----------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PtyWriteArgs {
    /// The terminal number from pty_start.
    id: u32,
    /// What to type, as typed: end a line with a newline. Empty types nothing
    /// and just reads output that has arrived since. At most 8000 bytes.
    text: Option<String>,
    /// Keys to press after the text, in order, by name: Enter, Tab, Esc,
    /// Backspace, Delete, Up, Down, Left, Right, Home, End, PageUp, PageDown,
    /// F1 to F12, and Ctrl-<letter> such as Ctrl-C. Use these for anything that
    /// is not a character, such as leaving vim with ["Esc"].
    keys: Option<Vec<String>>,
    /// How long to wait for output, in milliseconds. Defaults to 2000, at most
    /// 30000.
    wait_ms: Option<u64>,
}

pub struct PtyWrite {
    ptys: Arc<Ptys>,
}

impl PtyWrite {
    pub fn new(ptys: Arc<Ptys>) -> Self {
        Self { ptys }
    }
}

impl TypedTool for PtyWrite {
    type Args = PtyWriteArgs;

    fn name(&self) -> &'static str {
        "pty_write"
    }

    fn description(&self) -> &'static str {
        "Type into a terminal started with pty_start and return what it printed in reply. \
         End a line with a newline. Press keys that are not characters (Esc, arrows, Ctrl-C) \
         with `keys`, by name. With nothing to send it only reads new output, which is how to \
         wait for a slow program. A full-screen program (vim, less, top) is returned as its \
         screen as it looks now, with the cursor position."
    }

    fn risk(&self) -> ToolRisk {
        // Typing into a shell can run anything, so this is as risky as bash.
        ToolRisk::ExternalEffect
    }

    fn validate(&self, args: &PtyWriteArgs) -> Result<(), String> {
        if args
            .text
            .as_deref()
            .is_some_and(|t| t.len() > MAX_TYPED_BYTES)
        {
            return Err(format!("text is at most {MAX_TYPED_BYTES} bytes"));
        }
        // An unknown key is refused before anything is typed or approved.
        if let Some(names) = &args.keys {
            keys::encode(names, false)?;
        }
        check_wait(args.wait_ms)
    }

    async fn run(&self, args: PtyWriteArgs, ctx: ToolContext) -> ToolOutcome {
        let terminal = match self.ptys.get(args.id) {
            Ok(terminal) => terminal,
            Err(error) => return ToolOutcome::fail(error),
        };
        let mut typed = args.text.unwrap_or_default().into_bytes();
        if let Some(names) = &args.keys {
            // Arrow keys depend on a mode the program may have just switched on.
            let application = terminal.out.lock().unwrap().screen.application_cursor();
            match keys::encode(names, application) {
                Ok(bytes) => typed.extend(bytes),
                Err(error) => return ToolOutcome::fail(error),
            }
        }
        if typed.len() > MAX_TYPED_BYTES {
            return ToolOutcome::fail(format!("at most {MAX_TYPED_BYTES} bytes at once"));
        }
        if !typed.is_empty() {
            let writer = terminal.writer.clone();
            let written = tokio::task::spawn_blocking(move || {
                let mut writer = writer.lock().unwrap();
                writer.write_all(&typed).and_then(|()| writer.flush())
            })
            .await;
            // A program that has already exited cannot be typed to; its last
            // output and exit code are still worth returning below.
            if let Ok(Err(error)) | Err(error) = written.map_err(std::io::Error::other) {
                tracing::debug!(%error, id = args.id, "could not type into the terminal");
            }
        }
        let collected = collect(&terminal, wait_for(args.wait_ms), &ctx).await;
        let note = log_note(&terminal, collected.cut);
        if collected.exit.is_some() {
            self.ptys.remove(args.id);
        }
        ToolOutcome::success(report(args.id, &collected, note))
    }
}

// --- pty_close ----------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
pub struct PtyCloseArgs {
    /// The terminal number from pty_start.
    id: u32,
}

pub struct PtyClose {
    ptys: Arc<Ptys>,
}

impl PtyClose {
    pub fn new(ptys: Arc<Ptys>) -> Self {
        Self { ptys }
    }
}

impl TypedTool for PtyClose {
    type Args = PtyCloseArgs;

    fn name(&self) -> &'static str {
        "pty_close"
    }

    fn description(&self) -> &'static str {
        "End a terminal started with pty_start, and anything it started. Do this when you \
         are done with it: terminals are limited."
    }

    fn risk(&self) -> ToolRisk {
        // It can only end a program this session started.
        ToolRisk::ReadOnly
    }

    async fn run(&self, args: PtyCloseArgs, _ctx: ToolContext) -> ToolOutcome {
        match self.ptys.remove(args.id) {
            Some(terminal) => {
                terminal.kill();
                ToolOutcome::success(format!("pty {} closed", args.id))
            }
            None => ToolOutcome::fail(format!("no terminal {}", args.id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::complete_prefix;

    #[test]
    fn a_read_never_ends_in_the_middle_of_a_character() {
        let e_acute = "é".as_bytes();
        assert_eq!(e_acute.len(), 2);
        assert_eq!(complete_prefix(b"ab"), 2);
        assert_eq!(complete_prefix(&[b'a', e_acute[0]]), 1, "wait for the rest");
        assert_eq!(complete_prefix(e_acute), 2);
        // Bytes that can never become a character are not worth waiting for.
        assert_eq!(complete_prefix(&[b'a', 0xff, b'b']), 3);
    }
}
