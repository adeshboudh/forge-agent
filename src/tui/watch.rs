//! Watching one session inside the terminal view: its events as they are
//! written, and a dialog when it asks for approval.
//!
//! `Watch` is a model, not a doer. It follows the log, and `on_key` returns an
//! `Action` for the loop to carry out (send an answer, cancel, go back). That
//! keeps this file free of sockets, so it can be tested with plain events.
//!
//! The log is the only input, so this view sees what `forge attach` sees: whole
//! messages, not the token stream, because deltas are not durable events
//! (ARCHITECTURE.md section 12).

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use forge::agent::events::{ApprovalChoice, EventPayload, StopReason};
use forge::brand::{Mood, forge_sparks, orbit, spark};
use forge::session::SessionError;
use forge::session::follow::Follower;
use forge::session::state::SessionState;
use forge::session::store::{check_id, log_path};
use forge::session::terminals::{TerminalInfo, TerminalRead};
use forge::tools::todo_write::{TodoItem, TodoStatus};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use serde_json::Value;

use super::changes::{Changes, FileChange, Hunk, Kind};
use super::commands::{self, Command};
use super::metrics::{Reading, format_ram};
use super::status::Level;
use crate::attach::keep_latest_run;
use crate::render::{describe, one_line, preview};

/// The approval dialog has a fixed size, so whether a request fits is a plain
/// question with a plain answer.
const DIALOG_WIDTH: u16 = 72;
const DIALOG_ROWS: usize = 14;
/// Columns left for the text after the dialog's border and padding.
const DIALOG_TEXT: usize = DIALOG_WIDTH as usize - 4;
/// The sidebar's width, and its width while a diff is open (a diff needs the
/// room). Below `SIDEBAR_MIN_SCREEN` columns there is no sidebar at all.
const SIDEBAR: u16 = 38;
const SIDEBAR_WIDE: u16 = 68;
const SIDEBAR_MIN_SCREEN: u16 = 100;
/// Enter allows a question, so a question that appears while Enter is being
/// pressed for something else must not be allowed by that press. Ignored for
/// this long after it opens. NAIVE: a fixed delay; a real fix is to ask for a
/// distinct key press, which the design traded away for one-key answers.
const ALLOW_GUARD: Duration = Duration::from_millis(500);

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
/// The logo's spark colour (docs/brand/BRAND.md).
const GLOW: Color = Color::Rgb(0xff, 0xb3, 0x47);
const BLUE: Color = Color::Rgb(0x7f, 0xb0, 0xd6);
const GREEN: Color = Color::Rgb(0x8f, 0xbf, 0x7f);
const RED: Color = Color::Rgb(0xe0, 0x6c, 0x5a);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);
const FAINT: Color = Color::Rgb(0x6f, 0x65, 0x5a);
/// The mock's raised surface, for the input box.
pub(super) const RAISED: Color = Color::Rgb(0x1c, 0x18, 0x15);
const ME_BG: Color = Color::Rgb(0x2a, 0x24, 0x1f);
const ADD_BG: Color = Color::Rgb(0x1f, 0x33, 0x20);
const DEL_BG: Color = Color::Rgb(0x3a, 0x20, 0x1d);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tone {
    Agent,
    You,
    Tool,
    Note,
    Error,
}

#[derive(Debug)]
struct Row {
    tone: Tone,
    text: String,
    /// For a tool call: how it is going. Drawn after the text, so a result
    /// that arrives later only changes this, never the row's place.
    mark: Mark,
    /// What came back, shown dim after the mark (`+3 −1`, `denied`).
    tail: String,
    /// When `mark` last changed, so a fresh result can fade into its colour.
    since: Instant,
    /// For a tool call: its parts, so the line can lay them out in columns.
    call: Option<Call>,
    /// The person allowed this call when asked. Shown beside the result.
    allowed: bool,
    /// The last lines a command printed, drawn as a block under its row.
    out: Vec<String>,
    /// How many earlier lines were left out of `out`.
    out_more: usize,
}

/// A tool call split into what the line draws separately.
#[derive(Debug)]
struct Call {
    tool: String,
    target: String,
    /// A file path is drawn in the link colour, a command or pattern is not.
    is_path: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    None,
    /// Sent, not answered: shows a spinner.
    Running,
    Done(bool),
}

#[derive(Debug)]
struct Question {
    id: String,
    tool: String,
    reason: String,
    /// Everything the call would do, wrapped to the dialog.
    body: Vec<String>,
    /// When it opened, for the allow guard.
    shown: Instant,
    /// For a file edit: the path and (added, removed). The diff itself is in
    /// `Changes`, drawn in the side panel, so the dialog only summarises it.
    change: Option<(String, usize, usize)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Back,
    Cancel,
    Answer {
        id: String,
        allow: bool,
    },
    /// Send this to the running session. The draft stays until `said`, so a
    /// refused send is not lost.
    Say {
        text: String,
    },
    /// Deny the open question and tell the session why. The reason is sent
    /// first, so it is queued before the denial lets the loop move on.
    Deny {
        id: String,
        reason: String,
    },
    /// Type into one of the session's terminals. The line stays until
    /// `typed`, so a refused write is not lost.
    Type {
        id: u32,
        text: String,
    },
}

/// Rows the terminal strip takes, border included.
const TERM_ROWS: u16 = 8;

/// One of the session's terminals, as last seen: the whole screen, replaced by
/// each reading, so there is nothing here to get out of step.
struct TermView {
    id: u32,
    command: String,
    running: bool,
    exit: Option<u32>,
    screen: String,
    /// Why its log is not being kept, shown for as long as that is so.
    log_trouble: Option<String>,
}

/// A message longer than this cannot be typed. The socket takes 64 KiB a request.
pub(super) const MAX_DRAFT: usize = 8000;

pub struct Watch {
    pub id: String,
    follower: Follower,
    first_poll: bool,
    rows: Vec<Row>,
    /// How many of the newest rows are scrolled out of view; 0 follows the end.
    /// Counted in rows, not screen lines, so that a row keeps its place when
    /// the log grows. NAIVE: a row taller than the pane cannot be scrolled
    /// inside, only its last lines show. Line-level scrolling needs the wrap
    /// width at key time.
    back: usize,
    /// What is being typed. The input is always live, so no plain letter is a
    /// command: typing "yes" cannot approve anything (answers are Enter and
    /// Esc, and the diff keys carry Alt).
    draft: String,
    /// The terminal keys are going to, fixed when typing started: by id, so
    /// a terminal that closes mid-line cannot send the rest to another
    /// program. NAIVE: a line at a time (see `on_terminal_key`).
    typing_to: Option<u32>,
    term_line: String,
    /// Messages the session accepted that the log has not shown yet, oldest
    /// first. They are queued, not seen by the model: it reads them when its
    /// next turn starts.
    queued: Vec<String>,
    /// The session's terminals, filled by the loop's polling (live only: the
    /// log does not hold them). Empty for a session that is not running.
    terms: Vec<TermView>,
    term_sel: usize,
    /// The strip takes the whole pane.
    zoom: bool,
    /// Open questions. A question is state here, not an action: a decision
    /// later in the log removes it, so replaying an old, answered one leaves
    /// nothing open. (`forge attach` needs a memory of answered ids because it
    /// asks the instant it sees a question; this view only shows what is open.)
    asking: Vec<Question>,
    ended: Option<StopReason>,
    /// What the agent changed, from the log, for the side panel.
    changes: Changes,
    /// The diff panel: which file, which of its hunks, how far scrolled.
    diff_open: bool,
    sel_file: usize,
    sel_hunk: usize,
    diff_scroll: usize,
    /// The model's task list: the latest `todo_write` that succeeded, as the
    /// reminders read it. The call is held until its result says it worked.
    todos: Vec<TodoItem>,
    todo_call: Option<(String, Vec<TodoItem>)>,
    /// What a step's check shows: the latest result of each shell command,
    /// forgotten when a file is edited, because the result is then stale. A
    /// command's text is the key, as in the freshness rule (reminders.rs).
    runs: HashMap<String, bool>,
    run_calls: HashMap<String, (bool, String)>,
    /// The row a call's one-line summary is on, so its result can finish it.
    call_rows: HashMap<String, usize>,
    /// Numbers for the sidebar, all counted from the log.
    turn: u64,
    calls: usize,
    asked: usize,
    denied: usize,
    model: Option<String>,
    /// The permission mode the latest run started in, for the header.
    mode: Option<String>,
    window: Option<u64>,
    /// The latest request's input tokens: about how full the context is.
    tokens: Option<u64>,
    /// Whole-session totals, summed from the log.
    total_in: u64,
    total_cached: u64,
    total_out: u64,
    /// Dollars, summed over the responses that had a price.
    cost: f64,
    /// Some response had no price, so `cost` is a floor, not the total.
    unpriced: bool,
    first_ts: Option<String>,
    last_ts: Option<String>,
    pub state: Option<SessionState>,
    /// The last thing that went wrong, or was done, for the header.
    pub notice: Option<String>,
}

impl Watch {
    pub fn new(sessions: &Path, id: &str) -> Result<Self, SessionError> {
        check_id(id)?;
        let path = log_path(sessions, id);
        if !path.is_file() {
            return Err(SessionError(format!("no session {id:?}")));
        }
        Ok(Self {
            id: id.to_owned(),
            follower: Follower::new(path),
            first_poll: true,
            rows: Vec::new(),
            back: 0,
            draft: String::new(),
            typing_to: None,
            term_line: String::new(),
            queued: Vec::new(),
            terms: Vec::new(),
            term_sel: 0,
            zoom: false,
            asking: Vec::new(),
            ended: None,
            changes: Changes::default(),
            diff_open: false,
            sel_file: 0,
            sel_hunk: 0,
            diff_scroll: 0,
            todos: Vec::new(),
            todo_call: None,
            runs: HashMap::new(),
            run_calls: HashMap::new(),
            call_rows: HashMap::new(),
            turn: 0,
            calls: 0,
            asked: 0,
            denied: 0,
            model: None,
            mode: None,
            window: None,
            tokens: None,
            total_in: 0,
            total_cached: 0,
            total_out: 0,
            cost: 0.0,
            unpriced: false,
            first_ts: None,
            last_ts: None,
            state: None,
            notice: None,
        })
    }

    pub fn poll(&mut self) -> Result<(), SessionError> {
        let mut batch = self.follower.poll()?;
        if std::mem::take(&mut self.first_poll) {
            keep_latest_run(&mut batch);
        }
        for event in &batch {
            self.turn = u64::from(event.turn);
            self.first_ts.get_or_insert_with(|| event.ts.clone());
            self.last_ts = Some(event.ts.clone());
            self.apply(&event.payload);
        }
        Ok(())
    }

    fn apply(&mut self, payload: &EventPayload) {
        match payload {
            EventPayload::UserMessage { text } => {
                // The model has it now, so it is no longer waiting.
                if let Some(i) = self.queued.iter().position(|q| q == text) {
                    self.queued.remove(i);
                }
                self.push(Tone::You, text);
            }
            EventPayload::AssistantMessage { text, .. } => self.push(Tone::Agent, text),
            EventPayload::RunStart {
                model,
                context_window,
                mode,
                ..
            } => {
                self.model = Some(one_line(model, 60));
                self.mode = mode.as_deref().map(|m| one_line(m, 12));
                self.window = *context_window;
            }
            EventPayload::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cost_usd,
            } => {
                self.tokens = Some(*input_tokens);
                self.total_in += input_tokens;
                self.total_out += output_tokens;
                self.total_cached += cache_read_tokens.unwrap_or(0);
                match cost_usd {
                    Some(c) => self.cost += c,
                    None => self.unpriced = true,
                }
            }
            EventPayload::ToolCall { id, tool, args } if tool == "todo_write" => {
                // Not a row in the transcript: the list has its own panel.
                self.todo_call = serde_json::from_value(args["items"].clone())
                    .ok()
                    .map(|items| (id.clone(), items));
            }
            EventPayload::ToolCall { id, tool, args } => {
                match tool.as_str() {
                    "bash" => {
                        let command = args["command"].as_str().unwrap_or("").trim().to_owned();
                        self.run_calls.insert(id.clone(), (false, command));
                    }
                    "edit_file" | "write_file" => {
                        self.run_calls.insert(id.clone(), (true, String::new()));
                    }
                    _ => {}
                }
                self.calls += 1;
                self.changes.called(id, tool, args);
                self.push(
                    Tone::Tool,
                    &format!("▸ {} {}", one_line(tool, 40), target(args)),
                );
                let last = self.rows.len() - 1;
                let (shown, is_path) = target_kind(args);
                self.rows[last].call = Some(Call {
                    tool: one_line(tool, 40),
                    target: shown,
                    is_path,
                });
                self.rows[last].mark = Mark::Running;
                self.call_rows.insert(id.clone(), last);
            }
            EventPayload::ToolResult { id, ok, output, .. } => {
                if let Some((call, items)) = self.todo_call.take() {
                    if &call == id {
                        if *ok {
                            self.todos = items;
                        }
                    } else {
                        self.todo_call = Some((call, items));
                    }
                }
                if let Some((is_edit, command)) = self.run_calls.remove(id) {
                    if is_edit {
                        if *ok {
                            self.runs.clear();
                        }
                    } else {
                        self.runs.insert(command, *ok);
                    }
                }
                let counts = self.changes.finished(id, *ok);
                if let Some(&i) = self.call_rows.get(id) {
                    let row = &mut self.rows[i];
                    row.mark = Mark::Done(*ok);
                    row.since = Instant::now();
                    // What came back, in a few words: an edit's own counts if
                    // it made a change, else a count read from the output.
                    let found = match (ok, counts) {
                        (true, Some((a, d))) => Some(format!("+{a} −{d}")),
                        (true, None) => row
                            .call
                            .as_ref()
                            .and_then(|c| summary(&c.tool, output.as_deref())),
                        (false, _) => None,
                    };
                    if let (true, Some(call), Some(text)) = (*ok, &row.call, output.as_deref())
                        && call.tool == "bash"
                    {
                        (row.out, row.out_more) = command_tail(text);
                    }
                    let said = ok
                        .then_some(row.allowed)
                        .filter(|a| *a)
                        .map(|_| "allowed by you");
                    row.tail = [said.map(str::to_owned), found]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · ");
                }
                // A failure still says why, below its line.
                if !ok {
                    for text in describe(payload) {
                        self.push(Tone::Error, &text);
                    }
                }
            }
            EventPayload::ApprovalRequired {
                id,
                tool,
                args,
                reason,
            } => {
                self.asked += 1;
                let change = self.changes.pending(id).map(|(path, hunk)| {
                    let (a, d) = hunk.counts();
                    (one_line(path, 120), a, d)
                });
                self.asking.push(Question {
                    id: id.clone(),
                    tool: one_line(tool, 60),
                    reason: one_line(reason, 200),
                    body: wrap_all(&preview(args), DIALOG_TEXT),
                    shown: Instant::now(),
                    change,
                });
            }
            EventPayload::ApprovalDecision { id, decision, .. } => {
                self.asking.retain(|q| &q.id != id);
                if *decision == ApprovalChoice::Allow
                    && let Some(&i) = self.call_rows.get(id)
                {
                    self.rows[i].allowed = true;
                }
                if *decision == ApprovalChoice::Deny {
                    self.denied += 1;
                    if let Some(&i) = self.call_rows.get(id) {
                        let row = &mut self.rows[i];
                        row.mark = Mark::Done(false);
                        row.since = Instant::now();
                        row.tail = "denied".into();
                    }
                }
            }
            EventPayload::RunEnd { reason } => {
                self.ended = Some(*reason);
                self.asking.clear();
                // Nothing will read them: the run is over.
                self.queued.clear();
                if *reason != StopReason::FinalResponse {
                    self.push(Tone::Note, &format!("run ended: {reason:?}"));
                }
            }
            other => {
                let tone = match other {
                    EventPayload::ToolCall { .. } => Tone::Tool,
                    EventPayload::Error { .. } | EventPayload::RunOpen { .. } => Tone::Error,
                    _ => Tone::Note,
                };
                for text in describe(other) {
                    self.push(tone, &text);
                }
            }
        }
    }

    /// Text from a model or a tool is untrusted on a screen that interprets
    /// escape sequences, so it goes through the same filter as `forge ps`.
    fn push(&mut self, tone: Tone, text: &str) {
        for line in text.split('\n') {
            self.rows.push(Row {
                tone,
                text: one_line(line, 4000),
                mark: Mark::None,
                tail: String::new(),
                since: Instant::now(),
                call: None,
                allowed: false,
                out: Vec::new(),
                out_more: 0,
            });
            // Someone reading old rows must not have them move as new ones arrive.
            if self.back > 0 {
                self.back += 1;
            }
        }
    }

    fn scroll(&mut self, up: bool, rows: usize) -> Action {
        self.back = if up {
            (self.back + rows).min(self.rows.len().saturating_sub(1))
        } else {
            self.back.saturating_sub(rows)
        };
        Action::None
    }

    /// Text pasted as one piece (bracketed paste), not typed. It goes into
    /// whatever is being typed, line breaks and all, and never acts: a break
    /// in a paste is text, where a typed Enter would send. Into a terminal's
    /// line the breaks become spaces, since that line is sent whole on Enter.
    pub fn paste(&mut self, text: &str) {
        let text = crate::render::paste_text(text);
        let (line, joined) = match self.typing_to {
            Some(_) => (&mut self.term_line, text.replace('\n', " ")),
            None => (&mut self.draft, text),
        };
        let room = MAX_DRAFT.saturating_sub(line.chars().count());
        line.extend(joined.chars().take(room));
    }

    /// The loop calls this once the session has accepted the message.
    pub fn said(&mut self, text: String) {
        self.draft.clear();
        self.queued.push(text);
    }

    /// The terminals the session has now. A terminal that is gone leaves; one
    /// that is new starts from the beginning of its output.
    pub fn terminals_listed(&mut self, list: Vec<TerminalInfo>) {
        let mut kept = Vec::with_capacity(list.len());
        for info in list {
            let mut view = match self.terms.iter().position(|t| t.id == info.id) {
                Some(i) => self.terms.swap_remove(i),
                None => TermView {
                    id: info.id,
                    command: String::new(),
                    running: true,
                    exit: None,
                    screen: String::new(),
                    log_trouble: None,
                },
            };
            view.command = info.command;
            view.running = info.running;
            kept.push(view);
        }
        self.terms = kept;
        self.term_sel = self.term_sel.min(self.terms.len().saturating_sub(1));
        self.drop_typing_if_gone();
        if self.terms.is_empty() {
            self.zoom = false;
        }
    }

    /// The terminals to read.
    pub fn terminal_ids(&self) -> Vec<u32> {
        self.terms.iter().map(|t| t.id).collect()
    }

    /// What a read of terminal `id` returned. `None`: it is gone.
    pub fn terminal_read(&mut self, id: u32, read: Option<TerminalRead>) {
        let Some(i) = self.terms.iter().position(|t| t.id == id) else {
            return;
        };
        let Some(read) = read else {
            self.terms.remove(i);
            self.term_sel = self.term_sel.min(self.terms.len().saturating_sub(1));
            self.drop_typing_if_gone();
            return;
        };
        let term = &mut self.terms[i];
        term.screen = read.screen;
        term.running = read.running;
        term.exit = read.exit;
        term.log_trouble = read.log_trouble;
    }

    /// Keys while typing into a terminal. `None` means "not mine": scrolling,
    /// zoom and cancelling the session still work the same way.
    ///
    /// NAIVE, on purpose: a line at a time. Enter sends the line and its
    /// newline as one request. Sending each key would use a separate socket
    /// connection per key, which can arrive out of order (`ls` as `sl`); a
    /// persistent ordered stream would fix that, and is not built. So a person
    /// cannot drive a full-screen program from here yet, though they can watch
    /// one; the model can (`pty_write` takes named keys).
    fn on_terminal_key(&mut self, key: KeyEvent) -> Option<Action> {
        let id = self.typing_to?;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let send = |text: &str| {
            Some(Action::Type {
                id,
                text: text.into(),
            })
        };
        match key.code {
            KeyCode::Esc | KeyCode::F(3) => {
                self.stop_typing();
                Some(Action::None)
            }
            // The two control keys a program expects from a terminal. Ctrl-C
            // interrupts the program here; Esc is how you leave.
            KeyCode::Char('c') if ctrl => send("\u{3}"),
            KeyCode::Char('d') if ctrl => send("\u{4}"),
            // An empty line is a real thing to send ("press Enter").
            KeyCode::Enter => send(&format!("{}\n", self.term_line)),
            KeyCode::Backspace => {
                self.term_line.pop();
                Some(Action::None)
            }
            // The line belongs to the terminal it was typed for.
            KeyCode::Tab if !self.terms.is_empty() => {
                self.term_sel = (self.term_sel + 1) % self.terms.len();
                self.typing_to = Some(self.terms[self.term_sel].id);
                self.term_line.clear();
                Some(Action::None)
            }
            KeyCode::Char(c)
                if !ctrl && !c.is_control() && self.term_line.chars().count() < MAX_DRAFT =>
            {
                self.term_line.push(c);
                Some(Action::None)
            }
            // Other plain keys are text or nothing here, never commands.
            KeyCode::Char(_) => Some(Action::None),
            _ => None,
        }
    }

    /// Typing for a terminal that has left ends, with its line: the rest would
    /// otherwise be sent to whatever came to be selected instead.
    fn drop_typing_if_gone(&mut self) {
        if let Some(id) = self.typing_to
            && !self.terms.iter().any(|t| t.id == id)
        {
            self.stop_typing();
        }
    }

    fn stop_typing(&mut self) {
        self.typing_to = None;
        self.term_line.clear();
    }

    /// The loop calls this once the session has written it.
    pub fn typed(&mut self) {
        self.term_line.clear();
    }

    /// Typing into a terminal, as opposed to a message to the session.
    pub fn typing_to_terminal(&self) -> bool {
        self.typing_to.is_some()
    }

    pub fn has_terminals(&self) -> bool {
        !self.terms.is_empty()
    }

    pub fn has_question(&self) -> bool {
        !self.asking.is_empty()
    }

    /// Whether a diff is on screen (opened by hand, or the preview of a
    /// question), for the key bar.
    pub fn diff_open(&self) -> bool {
        self.view_open()
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.files().is_empty()
    }

    #[cfg(test)]
    pub fn close_questions_for_test(&mut self) {
        self.asking.clear();
    }

    #[cfg(test)]
    pub fn age_questions_for_test(&mut self) {
        for q in &mut self.asking {
            q.shown = Instant::now()
                .checked_sub(Duration::from_secs(5))
                .unwrap_or_else(Instant::now);
        }
    }

    /// Whether Enter would allow the open question right now.
    pub fn can_allow_now(&self) -> bool {
        self.asking
            .first()
            .is_some_and(|q| q.shown.elapsed() >= ALLOW_GUARD)
    }

    pub fn draft_text(&self) -> &str {
        &self.draft
    }

    /// The command popup completes into the input, and clears it after a run.
    pub fn set_draft(&mut self, text: String) {
        self.draft = text;
    }

    /// `/diff`: open the side panel on the first changed file. False when
    /// the agent has changed nothing yet.
    pub fn show_diff(&mut self) -> bool {
        if self.changes.files().is_empty() {
            return false;
        }
        self.pick_file(0);
        true
    }

    /// The loop calls this once the answer is on its way, so the dialog closes
    /// now rather than when the log catches up.
    pub fn answered(&mut self, id: &str) {
        self.asking.retain(|q| q.id != id);
    }

    /// Whether the first question can be read in full on this screen. A person
    /// must not approve what they cannot see (the CLI prints args in full for
    /// the same reason), so a request that does not fit can only be denied.
    /// A file edit is read in the side panel, so it needs that panel; anything
    /// else is read in the dialog, so it needs the dialog's room.
    fn fits(&self, screen: Size) -> bool {
        self.asking.first().is_some_and(|q| {
            if q.change.is_some() {
                return screen.width >= SIDEBAR_MIN_SCREEN && screen.height >= 14;
            }
            q.body.len() <= DIALOG_ROWS
                && screen.width >= DIALOG_WIDTH + 2
                && screen.height as usize >= DIALOG_ROWS + 8
        })
    }

    /// What the side panel is showing, if anything: the proposed change of the
    /// open question, else the file picked by hand.
    fn view(&self) -> Option<View<'_>> {
        if let Some(q) = self.asking.first()
            && let Some((path, hunk)) = self.changes.pending(&q.id)
        {
            return Some(View::Preview(path, hunk));
        }
        if self.diff_open {
            return self.changes.files().get(self.sel_file).map(View::File);
        }
        None
    }

    fn view_open(&self) -> bool {
        self.view().is_some()
    }

    fn diff_total(&self) -> usize {
        self.view()
            .map_or(0, |v| diff_rows(&v, 80, self.sel_hunk).0.len())
    }

    /// Alt+Up / Alt+Down: pick a file's diff. Opens the panel.
    fn pick_file(&mut self, delta: isize) {
        let n = self.changes.files().len();
        if n == 0 {
            return;
        }
        // The first press opens the panel on the file already selected.
        if self.diff_open {
            self.sel_file = (self.sel_file as isize + delta).clamp(0, n as isize - 1) as usize;
        }
        self.sel_file = self.sel_file.min(n - 1);
        self.sel_hunk = 0;
        self.diff_scroll = 0;
        self.diff_open = true;
    }

    /// Alt+[ / Alt+]: step through the open file's hunks and scroll to the
    /// one chosen. A preview has one hunk, so there is nothing to step.
    fn step_hunk(&mut self, delta: isize) {
        let Some(View::File(file)) = self.view() else {
            if !self.diff_open {
                self.pick_file(0);
            }
            return;
        };
        let n = file.hunks.len();
        let next = (self.sel_hunk as isize + delta).clamp(0, n as isize - 1) as usize;
        let starts = diff_rows(&View::File(file), 80, next).1;
        self.sel_hunk = next;
        self.diff_scroll = starts.get(next).copied().unwrap_or(0);
    }

    pub fn on_key(&mut self, key: KeyEvent, screen: Size) -> Action {
        if self.typing_to.is_some()
            && let Some(action) = self.on_terminal_key(key)
        {
            return action;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('c') if ctrl => Action::Back,
            // The side panel's keys all carry Alt, so no plain key is a command
            // and the input never has to guess whether a letter is text.
            KeyCode::Up if alt => {
                self.pick_file(-1);
                Action::None
            }
            KeyCode::Down if alt => {
                self.pick_file(1);
                Action::None
            }
            KeyCode::Char('[') if alt => {
                self.step_hunk(-1);
                Action::None
            }
            KeyCode::Char(']') if alt => {
                self.step_hunk(1);
                Action::None
            }
            // Esc is the one "back out" key, and it backs out of the
            // innermost thing first: typed text, then an open question (deny),
            // then the diff panel, then the screen. Leaving never stops the
            // session, even with a question open: it waits, and anyone can
            // answer it later.
            KeyCode::Esc => {
                if !self.draft.is_empty() {
                    self.draft.clear();
                    Action::None
                } else if let Some(question) = self.asking.first() {
                    Action::Answer {
                        id: question.id.clone(),
                        allow: false,
                    }
                } else if self.diff_open {
                    self.diff_open = false;
                    Action::None
                } else {
                    Action::Back
                }
            }
            KeyCode::Enter => {
                if !self.draft.trim().is_empty() {
                    // With a question open, what is typed is the reason for
                    // refusing it.
                    return match self.asking.first() {
                        Some(question) => Action::Deny {
                            id: question.id.clone(),
                            reason: self.draft.clone(),
                        },
                        None => Action::Say {
                            text: self.draft.clone(),
                        },
                    };
                }
                // An empty Enter allows, but only what could be read in full,
                // and not in the instant after it opened.
                if self.fits(screen) && self.can_allow_now() {
                    Action::Answer {
                        id: self.asking[0].id.clone(),
                        allow: true,
                    }
                } else {
                    Action::None
                }
            }
            KeyCode::Backspace => {
                self.draft.pop();
                Action::None
            }
            KeyCode::Char(c)
                if !ctrl && !alt && !c.is_control() && self.draft.chars().count() < MAX_DRAFT =>
            {
                self.draft.push(c);
                Action::None
            }
            KeyCode::F(4) => Action::Cancel,
            KeyCode::Tab if !self.terms.is_empty() => {
                self.term_sel = (self.term_sel + 1) % self.terms.len();
                Action::None
            }
            // Not while a message is half-typed: the key would silently swap where
            // the next line goes.
            KeyCode::F(3) if !self.terms.is_empty() && self.draft.is_empty() => {
                self.typing_to = self.terms.get(self.term_sel).map(|t| t.id);
                Action::None
            }
            KeyCode::F(2) if !self.terms.is_empty() => {
                self.zoom = !self.zoom;
                Action::None
            }
            // With the side panel open, the page keys scroll it and the arrow
            // keys keep scrolling the transcript.
            KeyCode::PageUp | KeyCode::PageDown if self.view_open() => {
                let step = (screen.height as usize).saturating_sub(14).max(1);
                let last = self.diff_total().saturating_sub(1);
                self.diff_scroll = if key.code == KeyCode::PageUp {
                    self.diff_scroll.saturating_sub(step)
                } else {
                    (self.diff_scroll + step).min(last)
                };
                Action::None
            }
            KeyCode::Up => self.scroll(true, 1),
            KeyCode::Down => self.scroll(false, 1),
            KeyCode::PageUp => self.scroll(true, page(screen)),
            KeyCode::PageDown => self.scroll(false, page(screen)),
            KeyCode::Home => self.scroll(true, usize::MAX / 2),
            KeyCode::End => self.scroll(false, usize::MAX / 2),
            _ => Action::None,
        }
    }
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// How long a fresh result takes to settle from bright into its colour.
const SETTLE: Duration = Duration::from_millis(1500);

pub fn spinner(tick: u64) -> &'static str {
    SPINNER[(tick % SPINNER.len() as u64) as usize]
}

fn lerp(a: Color, b: Color, t: f32) -> Color {
    let (Color::Rgb(ar, ag, ab), Color::Rgb(br, bg, bb)) = (a, b) else {
        return b;
    };
    let mix =
        |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t.clamp(0.0, 1.0)) as u8;
    Color::Rgb(mix(ar, br), mix(ag, bg), mix(ab, bb))
}

/// A word whose colour sweeps from dim to amber and back as `tick` moves:
/// the "something is happening" cue for when nothing else on screen changes
/// (the model is thinking, a request is out).
fn shimmer(text: &str, tick: u64) -> Vec<Span<'static>> {
    let n = text.chars().count().max(1) as f32;
    text.chars()
        .enumerate()
        .map(|(i, c)| {
            // A moving bright spot with a soft falloff either side.
            let spot = (tick as f32 * 0.35) % (n + 6.0) - 3.0;
            let t = (1.0 - ((i as f32 - spot).abs() / 3.0)).max(0.0);
            Span::styled(c.to_string(), Style::new().fg(lerp(FAINT, AMBER, t)))
        })
        .collect()
}

/// How many of a command's last lines are kept for its block.
const OUT_LINES: usize = 6;

/// The raised ground of a command's output block (the design's surface-container).
const OUT_BG: Color = Color::Rgb(0x1c, 0x18, 0x15);

/// A command's output without the `exit code N` line the tool puts first, cut
/// to its last `OUT_LINES` lines, and how many came before them. Blank edges
/// are dropped: a command that prints nothing has no block.
/// NAIVE: only a finished command, whole. A running one shows no output until
/// it ends; streaming it needs the deltas the log does not carry yet.
fn command_tail(output: &str) -> (Vec<String>, usize) {
    let body = output.split_once('\n').map_or("", |(_, rest)| rest);
    let lines: Vec<&str> = body.lines().map(str::trim_end).collect();
    let first = lines.iter().position(|l| !l.is_empty());
    let last = lines.iter().rposition(|l| !l.is_empty());
    let (Some(first), Some(last)) = (first, last) else {
        return (Vec::new(), 0);
    };
    let lines = &lines[first..=last];
    let skip = lines.len().saturating_sub(OUT_LINES);
    (
        lines[skip..].iter().map(|l| one_line(l, 400)).collect(),
        skip,
    )
}

/// One line of the block. A trailing `ok` is green and a `FAILED` red, as in
/// `cargo test`'s output in the design; everything else is plain.
fn output_line(prefix: &str, text: &str, width: usize) -> Line<'static> {
    let room = width.saturating_sub(prefix.chars().count()).max(1);
    let shown: String = text.chars().take(room).collect();
    let pad = " ".repeat(room.saturating_sub(shown.chars().count()));
    let base = Style::new().bg(OUT_BG).fg(DIM);
    let mut spans = vec![Span::styled(prefix.to_owned(), Style::new().fg(FAINT))];
    let tint = |word: &str| match word {
        "ok" => Some(GREEN),
        "FAILED" | "failed" => Some(RED),
        _ => None,
    };
    match shown.rsplit_once(' ').or(Some(("", shown.as_str()))) {
        Some((head, word)) if tint(word).is_some() => {
            let head = if head.is_empty() {
                String::new()
            } else {
                format!("{head} ")
            };
            spans.push(Span::styled(head, base));
            spans.push(Span::styled(
                word.to_owned(),
                base.fg(tint(word).unwrap_or(DIM))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        _ => spans.push(Span::styled(shown, base)),
    }
    spans.push(Span::styled(pad, base));
    Line::from(spans)
}

/// The block under a command's row, top to bottom. Under a call that is not
/// last in its tree the tree's line carries on beside it.
fn output_block(row: &Row, last: bool, width: usize) -> Vec<Line<'static>> {
    if row.out.is_empty() {
        return Vec::new();
    }
    let prefix = if last { "   " } else { "│  " };
    let mut lines = Vec::new();
    if row.out_more > 0 {
        lines.push(output_line(
            prefix,
            &format!("… {} earlier lines", row.out_more),
            width,
        ));
    }
    lines.extend(row.out.iter().map(|l| output_line(prefix, l, width)));
    lines
}

/// The tool-name column. `list_directory` is 14, so it runs past; the rest line up.
const NAME_WIDTH: usize = 12;

/// A tool call as one line of columns, after the design (watching session):
///
/// ```text
/// ├─ ▸ grep        session_table                      ✓ 4 matches
/// ╰─ ▸ read_file   src/render.rs                     ✓ 212 lines
/// ```
///
/// The tree glyph shows which calls came from one message. A spinner stands in
/// for the mark while it runs; the mark then starts bright and settles into
/// green or red. What came back is right-aligned, so results line up in a column.
fn tool_line(row: &Row, last: bool, width: usize, tick: u64) -> Line<'static> {
    let (mark, color) = match row.mark {
        Mark::Running => (spinner(tick).to_owned(), AMBER),
        Mark::Done(true) => ("✓".to_owned(), GREEN),
        Mark::Done(false) => ("✗".to_owned(), RED),
        Mark::None => (String::new(), DIM),
    };
    let flash = Color::Rgb(0xff, 0xf2, 0xd0);
    let settled = (row.since.elapsed().as_secs_f32() / SETTLE.as_secs_f32()).min(1.0);
    let color = match row.mark {
        Mark::Done(_) => lerp(flash, color, settled),
        _ => color,
    };
    let failed = row.mark == Mark::Done(false);
    let (tool, target, is_path) = match &row.call {
        Some(c) => (c.tool.as_str(), c.target.as_str(), c.is_path),
        None => (row.text.as_str(), "", false),
    };
    let glyph = if last { "╰─ ▸ " } else { "├─ ▸ " };
    let name = format!("{tool:<NAME_WIDTH$} ");
    let right = if row.tail.is_empty() {
        mark.clone()
    } else {
        format!("{mark} {}", row.tail)
    };
    let left_used = glyph.chars().count() + name.chars().count();
    // Never let the target crowd out the result.
    let room = width
        .saturating_sub(left_used + right.chars().count() + 1)
        .max(1);
    let shown: String = target.chars().take(room).collect();
    let gap = width
        .saturating_sub(left_used + shown.chars().count() + right.chars().count())
        .max(1);
    let name_color = if failed { lerp(DIM, RED, 0.45) } else { DIM };
    let target_color = if failed {
        lerp(DIM, RED, 0.45)
    } else if is_path {
        BLUE
    } else {
        Color::Reset
    };
    let tail_color = if failed { RED } else { GREEN };
    let mut spans = vec![
        Span::styled(glyph, Style::new().fg(FAINT)),
        Span::styled(name, Style::new().fg(name_color)),
        Span::styled(shown, Style::new().fg(target_color)),
        Span::raw(" ".repeat(gap)),
        Span::styled(mark, Style::new().fg(color)),
    ];
    if !row.tail.is_empty() {
        spans.push(Span::styled(
            format!(" {}", row.tail),
            Style::new().fg(tail_color),
        ));
    }
    Line::from(spans)
}

/// A page is half the screen's rows: a row is often more than one line, so
/// this rarely skips past text that was never on screen.
fn page(screen: Size) -> usize {
    (screen.height as usize / 2).max(1)
}

/// Character chunks, not words, and by `char` count, not display width.
/// NAIVE: a double-width character (CJK, emoji) overruns its row by a cell.
/// A width-aware wrap (the `unicode-width` crate) replaces this.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let text = text.replace('\t', "    ");
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    chars
        .chunks(width.max(1))
        .map(|chunk| chunk.iter().collect())
        .collect()
}

fn wrap_all(text: &str, width: usize) -> Vec<String> {
    text.split('\n')
        // `preview` escapes what it can, but argument *names* are the model's.
        .flat_map(|line| wrap(&one_line(line, 4000), width))
        .collect()
}

fn tone_style(tone: Tone) -> Style {
    let color = match tone {
        Tone::Agent => Color::Reset,
        Tone::You => BLUE,
        Tone::Tool => DIM,
        Tone::Note => FAINT,
        Tone::Error => RED,
    };
    Style::new().fg(color)
}

/// One line of what a tool call is aimed at, from its arguments.
fn target(args: &Value) -> String {
    target_kind(args).0
}

/// The call's main argument, and whether it is a file path (drawn as a link).
fn target_kind(args: &Value) -> (String, bool) {
    for key in ["path", "command", "pattern", "query", "name"] {
        if let Some(text) = args.get(key).and_then(Value::as_str) {
            return (one_line(text, 80), key == "path");
        }
    }
    (String::new(), false)
}

/// What a finished call found, in a few words (`4 matches`, `212 lines`).
/// NAIVE: read from the text each tool writes for the model, so a change to a
/// tool's wording changes this; a result with no recognisable shape says
/// nothing rather than guess. The structured way is for the tool to return the
/// count itself, which waits until a second screen needs it.
fn summary(tool: &str, output: Option<&str>) -> Option<String> {
    let text = output?;
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    match tool {
        "grep" => {
            if text.starts_with("No matches") {
                return Some("no matches".into());
            }
            // "[showing 50 of 212 matches]" is the real total when cut.
            if let Some(total) = text
                .rsplit("[showing ")
                .next()
                .and_then(|t| t.split(" of ").nth(1))
                .and_then(|t| t.split(' ').next())
                .and_then(|t| t.parse::<usize>().ok())
                && text.contains("[showing ")
            {
                return Some(plural(total, "match", "matches"));
            }
            let n = text
                .lines()
                .filter(|l| l.contains(": ") && l.contains(':'))
                .count();
            Some(plural(n, "match", "matches"))
        }
        "read_file" => {
            // Rows are `<number>\t<text>`.
            let n = text
                .lines()
                .filter(|l| {
                    l.split('\t').next().is_some_and(|n| {
                        !n.trim().is_empty() && n.trim().chars().all(|c| c.is_ascii_digit())
                    }) && l.contains('\t')
                })
                .count();
            (n > 0).then(|| plural(n, "line", "lines"))
        }
        "find_files" => {
            if text.starts_with("No files") {
                return Some("no files".into());
            }
            let n = text
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.starts_with('['))
                .count();
            Some(plural(n, "file", "files"))
        }
        "list_directory" => {
            let n = text
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.starts_with('['))
                .count();
            Some(plural(n, "entry", "entries"))
        }
        _ => None,
    }
}

/// What you typed, with the two things worth a colour picked out: a `--flag`
/// in amber and a `code span` in blue (the backticks themselves are not shown).
/// Returns the spans and how many cells they take. `in_code` carries across
/// the lines a long message wraps into.
///
/// NAIVE: two textual rules, nothing parsed. The mock also colours `forge ps`
/// with no backticks round it; that would need a guess at what is a command,
/// and a wrong guess colours ordinary words. Markdown rendering for the
/// agent's own text is a separate, larger piece (not started).
pub(super) fn inline_spans(
    piece: &str,
    in_code: &mut bool,
    base: Style,
) -> (Vec<Span<'static>>, usize) {
    let mut spans = Vec::new();
    let mut shown = 0;
    let mut flush = |text: &mut String, color: Option<Color>, spans: &mut Vec<Span<'static>>| {
        if !text.is_empty() {
            shown += text.chars().count();
            let style = color.map_or(base, |c| base.fg(c));
            spans.push(Span::styled(std::mem::take(text), style));
        }
    };
    for (i, part) in piece.split('`').enumerate() {
        if i > 0 {
            *in_code = !*in_code;
        }
        if *in_code {
            flush(&mut part.to_owned(), Some(BLUE), &mut spans);
            continue;
        }
        // Outside code: words, keeping the spaces between them as they were.
        let (mut word, mut gap) = (String::new(), String::new());
        for c in part.chars() {
            if c.is_whitespace() {
                if !word.is_empty() {
                    let flag = word.starts_with('-')
                        && word
                            .chars()
                            .nth(1)
                            .is_some_and(|n| n == '-' || n.is_alphabetic());
                    flush(&mut word, flag.then_some(AMBER), &mut spans);
                }
                gap.push(c);
            } else {
                flush(&mut gap, None, &mut spans);
                word.push(c);
            }
        }
        let flag = word.starts_with('-')
            && word
                .chars()
                .nth(1)
                .is_some_and(|n| n == '-' || n.is_alphabetic());
        flush(&mut word, flag.then_some(AMBER), &mut spans);
        flush(&mut gap, None, &mut spans);
    }
    (spans, shown)
}

/// The last `height` screen rows of the transcript, built from the end so a
/// long log costs the same as a short one. Nobody's name is printed: what you
/// said is a filled block, what the agent did is plain text, tool calls are
/// dim one-liners.
fn tail(rows: &[Row], width: usize, height: usize, tick: u64) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    for (i, row) in rows.iter().enumerate().rev() {
        if row.mark != Mark::None {
            // The last call of a run of calls closes the tree.
            let last = rows.get(i + 1).is_none_or(|next| next.mark == Mark::None);
            // Built bottom-up like everything here, so the block goes first.
            out.extend(output_block(row, last, width).into_iter().rev());
            out.push(tool_line(row, last, width, tick));
            if out.len() >= height {
                break;
            }
            continue;
        }
        let you = row.tone == Tone::You;
        let room = if you { width.saturating_sub(2) } else { width }.max(1);
        let pieces = wrap(&row.text, room);
        // Styled front to back, because whether a piece starts inside a
        // `code` span depends on the pieces before it; pushed back to front.
        let mut in_code = false;
        let mut lines = Vec::with_capacity(pieces.len());
        for (i, piece) in pieces.into_iter().enumerate() {
            lines.push(if you {
                let fill = Style::new().bg(ME_BG);
                let (mut spans, shown) = inline_spans(&piece, &mut in_code, fill);
                // Padded to the full width so the block reads as a block.
                let pad = room.saturating_sub(shown);
                spans.insert(
                    0,
                    Span::styled(if i == 0 { "› " } else { "  " }, fill.fg(BLUE)),
                );
                spans.push(Span::styled(" ".repeat(pad), fill));
                Line::from(spans)
            } else {
                Line::from(Span::styled(piece, tone_style(row.tone)))
            });
        }
        out.extend(lines.into_iter().rev());
        if out.len() >= height {
            break;
        }
    }
    out.reverse();
    let skip = out.len().saturating_sub(height);
    out.split_off(skip)
}

enum View<'a> {
    /// What the open question would change, not yet written.
    Preview(&'a str, &'a Hunk),
    /// A file the agent changed, picked by hand.
    File(&'a FileChange),
}

/// The diff as screen rows, and the row each hunk starts on (for stepping).
/// NAIVE: a long line is cut, not wrapped, so a row count does not depend on
/// the width and scrolling is plain arithmetic.
fn diff_rows(view: &View, width: usize, active: usize) -> (Vec<Line<'static>>, Vec<usize>) {
    let (hunks, shown): (Vec<&Hunk>, usize) = match view {
        View::Preview(_, hunk) => (vec![*hunk], 0),
        View::File(file) => (file.hunks.iter().collect(), active),
    };
    let mut rows = Vec::new();
    let mut starts = Vec::new();
    for (i, hunk) in hunks.iter().enumerate() {
        let on = i == shown;
        if i > 0 {
            rows.push(Line::raw(""));
        }
        starts.push(rows.len());
        let dim = if on { Modifier::empty() } else { Modifier::DIM };
        let head_style = if on {
            Style::new().fg(AMBER).bg(ME_BG)
        } else {
            Style::new().fg(BLUE).add_modifier(dim)
        };
        let title = format!(
            "{}@@ {} {} of {} @@",
            if on { "▸ " } else { "  " },
            one_line(&hunk.title, 60),
            i + 1,
            hunks.len()
        );
        rows.push(Line::from(Span::styled(title, head_style)));
        for line in &hunk.lines {
            let (sign, style) = match line.kind {
                Kind::Add => ('+', Style::new().fg(GREEN).bg(ADD_BG)),
                Kind::Del => ('-', Style::new().fg(RED).bg(DEL_BG)),
                Kind::Same => (' ', Style::new().fg(DIM)),
            };
            // Text from a model is untrusted on a screen that interprets
            // escapes: the same filter as everywhere else.
            let text: String = one_line(&line.text.replace('\t', "    "), 4000)
                .chars()
                .take(width.saturating_sub(3))
                .collect();
            let pad = width.saturating_sub(3).saturating_sub(text.chars().count());
            rows.push(Line::from(Span::styled(
                format!(" {sign} {text}{}", " ".repeat(pad)),
                style.add_modifier(dim),
            )));
        }
    }
    (rows, starts)
}

/// `$0.0123`, with a `+` when some responses had no price (so it is a floor)
/// and `no price` when none did.
pub fn money(cost: f64, unpriced: bool) -> String {
    if cost == 0.0 && unpriced {
        return "no price listed".into();
    }
    let figure = if cost < 0.1 {
        format!("${cost:.4}")
    } else if cost < 1.0 {
        format!("${cost:.3}")
    } else {
        format!("${cost:.2}")
    };
    if unpriced {
        format!("{figure}+")
    } else {
        figure
    }
}

fn kmg(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

/// `mm:ss`, from the log's own timestamps: a finished session's elapsed time
/// stops at its last event instead of growing while you look at it.
fn elapsed(watch: &Watch) -> Option<String> {
    let first: jiff::Timestamp = watch.first_ts.as_deref()?.parse().ok()?;
    let end = match watch.ended {
        Some(_) => watch.last_ts.as_deref()?.parse().ok()?,
        None => jiff::Timestamp::now(),
    };
    let secs = (end.as_second() - first.as_second()).max(0);
    Some(if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    })
}

/// The state words and their colour, for the header and the sidebar.
fn status(watch: &Watch) -> (String, Color) {
    match (watch.ended, watch.state) {
        (Some(reason), _) => (format!("ended: {reason:?}"), DIM),
        (None, Some(SessionState::Interrupted)) => {
            ("interrupted: nothing is running it".to_owned(), AMBER)
        }
        (None, Some(SessionState::WaitingApproval)) => ("waiting for you".to_owned(), RED),
        (None, Some(state)) => (state.label().to_owned(), AMBER),
        (None, None) => (String::new(), Color::Reset),
    }
}

impl Watch {
    fn sidebar_width(&self, total: u16) -> u16 {
        if total < SIDEBAR_MIN_SCREEN {
            0
        } else if self.view_open() {
            SIDEBAR_WIDE.min(total / 2)
        } else {
            SIDEBAR
        }
    }
}

/// What a frame needs besides the session: the load, how the notice should
/// look, and the animation clock.
pub struct Look<'a> {
    pub reading: &'a Reading,
    pub level: Level,
    pub tick: u64,
}

impl Watch {
    /// The agent is working and nothing is waiting on a person: the cue to
    /// animate. Not while a question is open (it is waiting, not working) or
    /// once the run has ended.
    fn working(&self) -> bool {
        self.ended.is_none()
            && self.asking.is_empty()
            && matches!(self.state, Some(SessionState::Running))
    }
}

pub fn draw(
    frame: &mut Frame,
    area: Rect,
    watch: &Watch,
    look: &Look,
    popup: Option<(&[&Command], usize)>,
) {
    let reading = look.reading;
    let [header, main] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    draw_header(frame, header, watch, look.level, look.tick);
    // A screen too narrow for the sidebar would lose every figure in it, so
    // they go on one line under the header instead.
    let compact = watch.sidebar_width(main.width) == 0 && main.height >= 8;
    let main = if compact {
        let [strip, rest] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(main);
        frame.render_widget(
            Paragraph::new(metrics_line(watch, reading, strip.width)),
            strip,
        );
        rest
    } else {
        main
    };
    let side_w = watch.sidebar_width(main.width);
    let [left, side] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(side_w)]).areas(main);

    let [body, input] = Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(left);
    draw_input(frame, input, watch);
    let body = if watch.terms.is_empty() {
        body
    } else {
        let rows = if watch.zoom {
            body.height
        } else {
            TERM_ROWS.min(body.height / 2)
        };
        let [events, strip] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(rows)]).areas(body);
        draw_terminal(frame, strip, watch);
        events
    };
    // A column of space each side, as the design has it.
    let inner = Rect {
        x: body.x + 1,
        y: body.y,
        width: body.width.saturating_sub(2),
        height: body.height,
    };
    // With a question open the transcript ends above its dialog, not under it:
    // the newest rows are at the bottom now, exactly where the dialog goes.
    let dialog = watch.asking.first().map(|question| {
        let lines = dialog_lines(frame.area().as_size(), watch, question);
        (dialog_rect(left, input, &lines), lines)
    });
    let inner = match &dialog {
        Some((rect, _)) => Rect {
            height: inner.height.min(rect.y.saturating_sub(inner.y)),
            ..inner
        },
        None => inner,
    };
    let shown = &watch.rows[..watch.rows.len() - watch.back];
    // The last line is kept for the "working" cue, so it never covers a row.
    let working = watch.working() && watch.back == 0 && inner.height > 1;
    let room = inner.height as usize - usize::from(working);
    let mut lines = tail(shown, inner.width as usize, room, look.tick);
    if working {
        let mut cue = vec![Span::styled(
            format!("{} ", orbit(look.tick)),
            Style::new().fg(GREEN),
        )];
        cue.extend(shimmer("working", look.tick));
        lines.push(Line::from(cue));
    }
    // Anchored to the bottom, next to the input box, like a chat: a short
    // transcript fills from the bottom up instead of hugging the header.
    let blank = (inner.height as usize).saturating_sub(lines.len());
    lines.splice(0..0, std::iter::repeat_n(Line::raw(""), blank));
    frame.render_widget(Paragraph::new(lines), inner);
    if watch.back > 0 && inner.height > 0 {
        let note = format!(" {} newer rows below · End follows ", watch.back);
        frame.render_widget(
            Paragraph::new(Span::styled(note, Style::new().fg(AMBER))).alignment(Alignment::Right),
            Rect {
                y: inner.y + inner.height - 1,
                height: 1,
                ..inner
            },
        );
    }
    if side_w > 0 {
        draw_sidebar(frame, side, watch, reading, look.tick);
    }
    if let Some((rect, lines)) = dialog {
        draw_dialog(frame, rect, lines);
    }
    if let Some((found, selected)) = popup {
        commands::draw_popup(frame, left, input, found, selected);
    }
}

/// The sidebar's figures on one line, for a screen without a sidebar: the model,
/// the context in use, what it has cost and the machine's load. Cut at the
/// right edge rather than wrapped, so it is always exactly one row.
fn metrics_line(watch: &Watch, reading: &Reading, width: u16) -> Line<'static> {
    figures_line(
        watch.model.as_deref(),
        &context(watch),
        &money(watch.cost, watch.unpriced),
        reading,
        width,
    )
}

/// The same line from plain values, so the start screen (no session yet) draws
/// exactly what a running one does.
pub(super) fn figures_line(
    model: Option<&str>,
    context: &str,
    cost: &str,
    reading: &Reading,
    width: u16,
) -> Line<'static> {
    let dim = Style::new().fg(DIM);
    let hi = Style::new();
    let mut spans = vec![Span::styled(" ", dim)];
    let mut part = |label: &str, value: String| {
        if spans.len() > 1 {
            spans.push(Span::styled(" · ", dim));
        }
        if !label.is_empty() {
            spans.push(Span::styled(format!("{label} "), dim));
        }
        spans.push(Span::styled(value, hi));
    };
    part("", model.unwrap_or("--").to_owned());
    part("ctx", context.to_owned());
    part("cost", cost.to_owned());
    part(
        "cpu",
        reading
            .cpu_percent
            .map_or("--".to_owned(), |p| format!("{p}%")),
    );
    part("ram", reading.ram.map_or("--".to_owned(), format_ram));
    // Keep to the width: drop whole parts from the right, never half of one.
    let mut used = 0usize;
    let mut kept = Vec::new();
    for span in spans {
        used += span.content.chars().count();
        if used > width as usize {
            break;
        }
        kept.push(span);
    }
    Line::from(kept)
}

/// "12.0k/128.0k" when the window is known, "12.0k" when only the tokens are.
fn context(watch: &Watch) -> String {
    let used = watch.tokens.map_or("--".to_owned(), kmg);
    match watch.window {
        Some(window) => format!("{used}/{}", kmg(window)),
        None => used,
    }
}

fn draw_sidebar(frame: &mut Frame, area: Rect, watch: &Watch, reading: &Reading, tick: u64) {
    let block = Block::new()
        .borders(Borders::LEFT)
        .border_style(Style::new().fg(FAINT));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let inner = Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    };
    let dim = Style::new().fg(DIM);
    let hi = Style::new();
    let (state, color) = status(watch);

    // Few figures in a small space. The model first: it is what everything
    // below was spent on, and it can change mid-session with /model.
    let mut stats = vec![Line::from(vec![
        Span::styled("model ", dim),
        Span::styled(
            one_line(
                watch.model.as_deref().unwrap_or("--"),
                (inner.width as usize).saturating_sub(6),
            ),
            hi,
        ),
    ])];
    stats.push(Line::from(vec![
        // The dot spins while the agent works, so the sidebar shows life too.
        Span::styled(
            if watch.working() {
                format!("{} ", spinner(tick))
            } else {
                "● ".to_owned()
            },
            Style::new().fg(color),
        ),
        Span::styled(state, hi),
        Span::styled(" · ", dim),
        Span::styled(elapsed(watch).unwrap_or_else(|| "--:--".into()), hi),
        Span::styled(" · turn ", dim),
        Span::styled(watch.turn.to_string(), hi),
    ]));
    let used = watch.tokens.map_or("--".to_owned(), kmg);
    let mut ctx = vec![Span::styled("ctx ", dim), Span::styled(used, hi)];
    if let (Some(window), Some(tokens)) = (watch.window, watch.tokens) {
        ctx.push(Span::styled(format!("/{}  ", kmg(window)), dim));
        let cells = 10usize;
        let fill = ((tokens as f64 / window as f64) * cells as f64).round() as usize;
        let fill = fill.min(cells);
        ctx.push(Span::styled("━".repeat(fill), Style::new().fg(AMBER)));
        ctx.push(Span::styled(
            "━".repeat(cells - fill),
            Style::new().fg(FAINT),
        ));
    }
    stats.push(Line::from(ctx));
    stats.push(Line::from(vec![
        Span::styled(watch.calls.to_string(), hi),
        Span::styled(" calls · ", dim),
        Span::styled(watch.asked.to_string(), hi),
        Span::styled(" asked · ", dim),
        Span::styled(watch.denied.to_string(), hi),
        Span::styled(" denied", dim),
    ]));
    // What the session has used and what it cost. Cost counts only the
    // responses that had a published price, and says so when some did not.
    stats.push(Line::from(vec![
        Span::styled("in ", dim),
        Span::styled(kmg(watch.total_in), hi),
        Span::styled(" · cache ", dim),
        Span::styled(kmg(watch.total_cached), hi),
        Span::styled(" · out ", dim),
        Span::styled(kmg(watch.total_out), hi),
    ]));
    stats.push(Line::from(vec![
        Span::styled("cost ", dim),
        Span::styled(money(watch.cost, watch.unpriced), hi),
    ]));
    // Machine-wide, not forge's own: see metrics.rs.
    let cpu = reading
        .cpu_percent
        .map_or("--".to_owned(), |p| format!("{p}%"));
    let ram = reading.ram.map_or("--".to_owned(), format_ram);
    stats.push(Line::from(vec![
        Span::styled("cpu ", dim),
        Span::styled(cpu, hi),
        Span::styled(" · ram ", dim),
        Span::styled(ram, hi),
    ]));

    let files = watch.changes.files();
    let pending = watch.view().and_then(|v| match v {
        View::Preview(path, hunk) => Some((path.to_owned(), hunk.counts())),
        View::File(_) => None,
    });
    let listed = files.len().min(6) + usize::from(pending.is_some());
    let files_h = 2 + listed.max(1) as u16;
    let [stats_area, files_area, diff_area] = Layout::vertical([
        Constraint::Length(8),
        Constraint::Length(files_h),
        Constraint::Min(0),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(stats), stats_area);

    let mut rows = vec![Line::from(Span::styled(
        "FILES CHANGED",
        Style::new().fg(FAINT),
    ))];
    if files.is_empty() && pending.is_none() {
        rows.push(Line::from(Span::styled("none yet", Style::new().fg(FAINT))));
    }
    let first = (watch.sel_file + 1)
        .saturating_sub(6)
        .min(files.len().saturating_sub(6));
    for (i, file) in files.iter().enumerate().skip(first).take(6) {
        let (a, d) = file.counts();
        let on = watch.diff_open && i == watch.sel_file && pending.is_none();
        let name_style = if on {
            Style::new().fg(AMBER).bg(ME_BG)
        } else {
            hi
        };
        let room = files_area.width as usize;
        let tail_text = format!(" +{a} −{d}");
        let name: String = one_line(&file.path, 200)
            .chars()
            .take(room.saturating_sub(tail_text.chars().count() + 2))
            .collect();
        rows.push(Line::from(vec![
            Span::styled(
                format!("{}{name}", if on { "▸ " } else { "  " }),
                name_style,
            ),
            Span::styled(tail_text, Style::new().fg(GREEN)),
        ]));
    }
    if let Some((path, (a, d))) = &pending {
        rows.push(Line::from(vec![
            Span::styled(format!("▸ {}", one_line(path, 100)), Style::new().fg(AMBER)),
            Span::styled(format!(" +{a} −{d} pending"), Style::new().fg(AMBER)),
        ]));
    }
    frame.render_widget(Paragraph::new(rows), files_area);

    // One pane, two views. A diff being read, or an edit waiting for a yes,
    // takes it; otherwise it shows the task list, if the model has made one.
    if let Some(view) = watch.view()
        && diff_area.height >= 4
    {
        draw_diff(frame, diff_area, watch, &view);
    } else if !watch.todos.is_empty() && !watch.view_open() && diff_area.height >= 3 {
        draw_todos(frame, diff_area, watch);
    }
}

/// The model's task list: how far along it is, and what it is on now.
///
/// NAIVE: no scrolling. When the list is taller than the pane, finished items
/// from the top are dropped first (the header still counts them), and an item
/// that is too long is cut after two lines. A step's check result (see
/// docs/notes/swe-bench-failures.md) will go in the mark column when steps have
/// checks.
fn draw_todos(frame: &mut Frame, area: Rect, watch: &Watch) {
    let done = watch
        .todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    let mut head = vec![Span::styled(
        format!("TODO {done}/{}", watch.todos.len()),
        Style::new().fg(FAINT),
    )];
    if !watch.changes.files().is_empty() {
        head.push(Span::styled("  Alt+↑↓ diff", Style::new().fg(FAINT)));
    }
    let width = (area.width as usize).saturating_sub(2).max(1);
    let item_rows: Vec<Vec<Line>> = watch
        .todos
        .iter()
        .map(|item| {
            let check = item
                .check
                .as_ref()
                .map(|command| watch.runs.get(command.trim()).copied());
            todo_rows(item, width, check)
        })
        .collect();
    // Drop finished items from the top until the rest fit under the header.
    let room = area.height as usize - 1;
    let mut first = 0;
    let mut used: usize = item_rows.iter().map(Vec::len).sum();
    while used > room
        && first < item_rows.len()
        && watch.todos[first].status == TodoStatus::Completed
    {
        used -= item_rows[first].len();
        first += 1;
    }
    let mut lines = vec![Line::from(head)];
    for rows in item_rows.into_iter().skip(first) {
        lines.extend(rows);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// One item as one or two rows: a mark, then the text, cut after two lines.
///
/// `check` is `None` for a step without one, and for a step with one, what its
/// command last showed: passed, failed, or `None` when it has not run since the
/// last edit.
fn todo_rows(item: &TodoItem, width: usize, check: Option<Option<bool>>) -> Vec<Line<'static>> {
    let (mark, mark_style, text_style) = match item.status {
        TodoStatus::Completed => ("✓", Style::new().fg(GREEN), Style::new().fg(FAINT)),
        TodoStatus::InProgress => (
            "▸",
            Style::new().fg(AMBER),
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
        ),
        TodoStatus::Pending => ("·", Style::new().fg(DIM), Style::new()),
    };
    let text: Vec<char> = one_line(&item.content, 200).chars().collect();
    let room = width
        .saturating_sub(if check.is_some() { 4 } else { 2 })
        .max(1);
    let mut rows = Vec::new();
    for (i, chunk) in text.chunks(room).take(2).enumerate() {
        let mut line: String = chunk.iter().collect();
        if i == 1 && text.len() > room * 2 {
            line.pop();
            line.push('…');
        }
        let lead = if i == 0 {
            Span::styled(format!("{mark} "), mark_style)
        } else {
            Span::raw("  ")
        };
        let mut spans = vec![lead];
        match (i, check) {
            (0, Some(shown)) => {
                let (glyph, color) = match shown {
                    Some(true) => ("✓ ", GREEN),
                    Some(false) => ("✗ ", RED),
                    None => ("○ ", DIM),
                };
                spans.push(Span::styled(glyph, Style::new().fg(color)));
            }
            (_, Some(_)) => spans.push(Span::raw("  ")),
            _ => {}
        }
        spans.push(Span::styled(line, text_style));
        rows.push(Line::from(spans));
    }
    rows
}

fn draw_diff(frame: &mut Frame, area: Rect, watch: &Watch, view: &View) {
    let block = Block::new()
        .borders(Borders::TOP)
        .border_style(Style::new().fg(FAINT));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [title, body, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(inner);
    let (path, tag, tag_color, hunks) = match view {
        View::Preview(path, _) => (
            one_line(path, 100),
            "preview · not applied yet".to_owned(),
            AMBER,
            1,
        ),
        View::File(file) => (
            one_line(&file.path, 100),
            format!(
                "applied · hunk {} of {}",
                watch.sel_hunk.min(file.hunks.len().saturating_sub(1)) + 1,
                file.hunks.len()
            ),
            GREEN,
            file.hunks.len(),
        ),
    };
    let _ = hunks;
    frame.render_widget(
        Paragraph::new(Span::styled(
            path,
            Style::new().add_modifier(Modifier::BOLD),
        )),
        title,
    );
    frame.render_widget(
        Paragraph::new(Span::styled(tag, Style::new().fg(tag_color))).alignment(Alignment::Right),
        title,
    );
    let (rows, _) = diff_rows(view, body.width as usize, watch.sel_hunk);
    let total = rows.len();
    let top = watch.diff_scroll.min(total.saturating_sub(1));
    let page: Vec<Line> = rows
        .into_iter()
        .skip(top)
        .take(body.height as usize)
        .collect();
    let shown_to = (top + body.height as usize).min(total);
    frame.render_widget(Paragraph::new(page), body);
    let faint = Style::new().fg(FAINT);
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!("lines {}–{shown_to} of {total}", (top + 1).min(total)),
            faint,
        )),
        foot,
    );
    frame.render_widget(
        Paragraph::new(Span::styled("Alt+[ Alt+] hunks · PgUp/PgDn", faint))
            .alignment(Alignment::Right),
        foot,
    );
}

fn draw_terminal(frame: &mut Frame, area: Rect, watch: &Watch) {
    let Some(term) = watch.terms.get(watch.term_sel) else {
        return;
    };
    let state = match (term.exit, term.running) {
        (Some(code), _) => format!("exited {code}"),
        (None, true) => "running".to_owned(),
        (None, false) => "ended".to_owned(),
    };
    let title = format!(
        "pty {} · {state} · {} · {}/{} · Tab next · F2 zoom",
        term.id,
        one_line(&term.command, 40),
        watch.term_sel + 1,
        watch.terms.len(),
    );
    let block = Block::bordered().title(title);
    let inner = block.inner(area);
    // Program output is untrusted on a screen that interprets escapes, the
    // same as model text.
    let lines: Vec<&str> = term.screen.split('\n').collect();
    // The last row is for a notice, when there is one: the model is told in
    // its own reply, and the person should not find out only when a search
    // comes up empty. A row and not the title, which is too narrow for a reason.
    let room = (inner.height as usize).saturating_sub(usize::from(term.log_trouble.is_some()));
    let mut shown: Vec<Line> = lines
        .iter()
        .rev()
        .take(room)
        .rev()
        .map(|l| Line::from(one_line(l, 400)))
        .collect();
    if let Some(why) = &term.log_trouble {
        let notice = format!("no log is being kept: {}", one_line(why, 200));
        shown.push(Line::styled(notice, Style::new().fg(AMBER)));
    }
    frame.render_widget(Paragraph::new(shown).block(block), area);
}

/// The input is always live: there is nowhere else to type. Typing into a
/// terminal (F3) is the one exception, and says so first, and which one: a
/// line typed for the wrong place is the mistake worth preventing.
fn draw_input(frame: &mut Frame, area: Rect, watch: &Watch) {
    let (title, text, hint) = if let Some(id) = watch.typing_to {
        (
            format!("Type to pty {id} · Enter sends · Esc stops · the model may type too"),
            &watch.term_line,
            "",
        )
    } else if watch.has_question() {
        (String::new(), &watch.draft, "type a reason to deny with it")
    } else {
        (
            String::new(),
            &watch.draft,
            "message the agent while it works",
        )
    };
    // The raised surface of the mock (#1c1815): the box is a filled block, not
    // only an outline.
    let surface = Style::new().bg(RAISED);
    let block = Block::bordered()
        .title(title)
        .style(surface)
        .border_style(Style::new().fg(AMBER));
    let inner = block.inner(area);
    let room = (inner.width as usize).saturating_sub(3);
    // The end of the draft, which is where the cursor is.
    // A paste can hold line breaks; this box is one row, so they show as ↵.
    let clean = one_line(&text.replace('\n', "↵"), MAX_DRAFT);
    let skip = clean.chars().count().saturating_sub(room);
    let shown: String = clean.chars().skip(skip).collect();
    let mut spans = vec![Span::styled("› ", Style::new().fg(AMBER)), Span::raw(shown)];
    // A block, always drawn (the mock's cursor), in the box's own surface so
    // it reads as a cell and not a stray character.
    spans.push(Span::styled(
        " ",
        Style::new().bg(Color::Rgb(0xe8, 0xe0, 0xd4)),
    ));
    if text.is_empty() && !hint.is_empty() {
        spans.push(Span::styled(format!(" {hint}"), Style::new().fg(FAINT)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

fn draw_header(frame: &mut Frame, area: Rect, watch: &Watch, level: Level, tick: u64) {
    let dim = Style::new().fg(DIM);
    // Spark shows the state at a glance, before any words.
    let mood = if !watch.asking.is_empty() {
        Mood::Asking
    } else if matches!(watch.ended, Some(reason) if reason != StopReason::FinalResponse)
        || matches!(watch.state, Some(SessionState::Failed))
    {
        Mood::Failed
    } else if watch.working() {
        Mood::Working(tick)
    } else {
        Mood::Ready
    };
    let mut left = vec![
        Span::styled(spark(mood), Style::new().fg(GLOW)),
        Span::styled("forge", Style::new().fg(AMBER).add_modifier(Modifier::BOLD)),
        Span::styled("  session ", dim),
        Span::raw(one_line(&watch.id, 40)),
    ];
    // While it works, the hammer throws sparks and the pill says which turn.
    // Dropped on a narrow screen, where it would run into the right-hand side.
    if watch.working() && area.width >= 90 {
        let turn = match watch.turn {
            0 => "forging".to_owned(),
            n => format!("forging · turn {n}"),
        };
        left.push(Span::styled("  │ ", Style::new().fg(FAINT)));
        left.push(Span::styled(forge_sparks(tick), Style::new().fg(AMBER)));
        left.push(Span::raw(turn));
    }
    let left = Line::from(left);
    // The pill already says "forging", so the state word would say it twice.
    let pill = watch.working() && area.width >= 90;
    let (text, color) = status(watch);
    let mut right = Vec::new();
    if !pill {
        right.push(Span::styled(text, Style::new().fg(color)));
    }
    // What the session has spent, from the log's own usage events. Not the
    // sidebar's `ctx` (the latest request, how full the window is): this only
    // grows. Hidden below 100 columns, where it would run into the left side.
    let spent = watch.total_in + watch.total_out;
    if spent > 0 && area.width >= 100 {
        if !right.is_empty() {
            right.push(Span::styled(" · ", dim));
        }
        right.push(Span::styled("◈ ", Style::new().fg(BLUE)));
        right.push(Span::raw(format!("{} tokens", kmg(spent))));
    }
    if let Some(model) = &watch.model {
        if !right.is_empty() {
            right.push(Span::styled(" · ", dim));
        }
        right.push(Span::styled("◆ ", Style::new().fg(AMBER)));
        right.push(Span::styled(model.clone(), dim));
        // The mode rides with the model, as in the mock: "glm-5 · work".
        if let Some(mode) = &watch.mode {
            right.push(Span::styled(format!(" · {mode}"), dim));
        }
    }
    if !watch.queued.is_empty() {
        right.push(Span::styled(" · ", dim));
        right.push(Span::styled(
            format!("{} queued", watch.queued.len()),
            Style::new().fg(BLUE),
        ));
    }
    if let Some(notice) = &watch.notice {
        right.push(Span::styled(" · ", dim));
        right.push(Span::styled(
            one_line(notice, 60),
            Style::new().fg(level.color()),
        ));
    }
    frame.render_widget(Paragraph::new(left), area);
    frame.render_widget(
        Paragraph::new(Line::from(right)).alignment(Alignment::Right),
        area,
    );
}

/// The approval, as a pop-up sitting just above the input it is answered in.
/// The question's text, as the dialog shows it. Its own function because `draw`
/// needs the dialog's height before drawing it, to end the transcript above it.
fn dialog_lines(screen: Size, watch: &Watch, question: &Question) -> Vec<Line<'static>> {
    let fits = watch.fits(screen);
    let body: Vec<Line> = if !fits {
        vec![
            Line::raw("It does not fit on this screen, so it can only be denied."),
            Line::raw(format!(
                "Read it with: forge attach {}",
                one_line(&watch.id, 40)
            )),
        ]
    } else if let Some((path, a, d)) = &question.change {
        vec![Line::from(vec![
            Span::raw(format!("{path}  ")),
            Span::styled(format!("+{a}"), Style::new().fg(GREEN)),
            Span::raw(" "),
            Span::styled(format!("−{d}"), Style::new().fg(RED)),
            Span::styled(
                "  the change is in the panel on the right",
                Style::new().fg(DIM),
            ),
        ])]
    } else {
        question.body.iter().cloned().map(Line::raw).collect()
    };
    let key = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    let mut lines = vec![Line::from(vec![
        Span::styled(
            question.tool.clone(),
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" wants to run: "),
        Span::raw(question.reason.clone()),
    ])];
    lines.extend(body);
    let mut choices = Vec::new();
    if fits {
        choices.push(Span::styled(" Enter ", key.fg(GREEN)));
        choices.push(Span::raw(" allow   "));
    }
    choices.push(Span::styled(" Esc ", key.fg(RED)));
    choices.push(Span::raw(" deny   "));
    choices.push(Span::styled(
        "or type why below, then Enter",
        Style::new().fg(DIM),
    ));
    lines.push(Line::from(choices));
    lines
}

/// The dialog's box: right above the input, as tall as its text.
fn dialog_rect(left: Rect, input: Rect, lines: &[Line]) -> Rect {
    let width = (DIALOG_WIDTH + 4).min(left.width.saturating_sub(2));
    let height = ((lines.len() + 2) as u16).min(input.y.saturating_sub(left.y));
    Rect {
        x: left.x + 1,
        y: input.y.saturating_sub(height),
        width,
        height,
    }
}

fn draw_dialog(frame: &mut Frame, dialog: Rect, lines: Vec<Line<'static>>) {
    frame.render_widget(Clear, dialog);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_style(Style::new().fg(AMBER))
                .padding(ratatui::widgets::Padding::horizontal(1)),
        ),
        dialog,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::text;
    use forge::agent::events::{ApprovalChoice, Event};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    fn watch() -> Watch {
        Watch {
            id: "1111-1".into(),
            follower: Follower::new("/nonexistent".into()),
            first_poll: false,
            rows: Vec::new(),
            back: 0,
            draft: String::new(),
            typing_to: None,
            term_line: String::new(),
            queued: Vec::new(),
            terms: Vec::new(),
            term_sel: 0,
            zoom: false,
            asking: Vec::new(),
            ended: None,
            changes: Changes::default(),
            diff_open: false,
            sel_file: 0,
            sel_hunk: 0,
            diff_scroll: 0,
            todos: Vec::new(),
            todo_call: None,
            runs: HashMap::new(),
            run_calls: HashMap::new(),
            call_rows: HashMap::new(),
            turn: 0,
            calls: 0,
            asked: 0,
            denied: 0,
            model: None,
            mode: None,
            window: None,
            tokens: None,
            total_in: 0,
            total_cached: 0,
            total_out: 0,
            cost: 0.0,
            unpriced: false,
            first_ts: None,
            last_ts: None,
            state: None,
            notice: None,
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    const BIG: Size = Size {
        width: 100,
        height: 30,
    };

    fn require(w: &mut Watch, id: &str, args: serde_json::Value) {
        w.apply(&EventPayload::ApprovalRequired {
            id: id.into(),
            tool: "bash".into(),
            args,
            reason: "can run anything".into(),
        });
    }

    fn screen(w: &Watch, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    w,
                    &Look {
                        reading: &Reading::default(),
                        level: Level::Info,
                        tick: 0,
                    },
                    None,
                )
            })
            .unwrap();
        text(terminal.backend().buffer())
    }

    /// A question is read before it can be allowed: Enter ignores the first
    /// instant, so a press meant for something else cannot approve it.
    fn aged(w: &mut Watch) {
        for q in &mut w.asking {
            q.shown = Instant::now()
                .checked_sub(Duration::from_secs(5))
                .unwrap_or_else(Instant::now);
        }
    }

    #[test]
    fn enter_allows_and_esc_denies_the_open_question() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "make"}));
        aged(&mut w);
        assert_eq!(
            w.on_key(press(KeyCode::Enter), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: true
            }
        );
        assert_eq!(
            w.on_key(press(KeyCode::Esc), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: false
            }
        );
    }

    #[test]
    fn an_enter_in_the_first_instant_of_a_question_does_not_allow_it() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "make"}));
        assert_eq!(w.on_key(press(KeyCode::Enter), BIG), Action::None);
        // Denying is never delayed: the safe answer is always available.
        assert_eq!(
            w.on_key(press(KeyCode::Esc), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: false
            }
        );
    }

    #[test]
    fn with_no_question_open_enter_does_nothing_and_letters_are_just_text() {
        let mut w = watch();
        assert_eq!(w.on_key(press(KeyCode::Enter), BIG), Action::None);
        for c in "yn".chars() {
            assert_eq!(w.on_key(press(KeyCode::Char(c)), BIG), Action::None);
        }
        assert_eq!(w.draft, "yn");
    }

    #[test]
    fn a_request_too_long_to_read_can_only_be_denied() {
        let mut w = watch();
        require(&mut w, "c1", json!({"content": "line\n".repeat(40)}));
        aged(&mut w);
        assert_eq!(w.on_key(press(KeyCode::Enter), BIG), Action::None);
        assert_eq!(
            w.on_key(press(KeyCode::Esc), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: false
            }
        );
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("can only be denied"));
        assert!(
            !shown.contains(" allow "),
            "no allow button when it cannot be allowed"
        );
    }

    #[test]
    fn a_screen_too_small_for_the_dialog_cannot_allow() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "make"}));
        aged(&mut w);
        let small = Size {
            width: 60,
            height: 12,
        };
        assert_eq!(w.on_key(press(KeyCode::Enter), small), Action::None);
    }

    #[test]
    fn leaving_and_cancelling_are_different_keys() {
        let mut w = watch();
        // `q` is a letter now; Esc leaves, and with a question open it denies
        // instead (the question is the innermost thing to back out of).
        assert_eq!(w.on_key(press(KeyCode::Char('q')), BIG), Action::None);
        w.draft.clear();
        assert_eq!(w.on_key(press(KeyCode::Esc), BIG), Action::Back);
        require(&mut w, "c1", json!({"command": "make"}));
        assert!(matches!(
            w.on_key(press(KeyCode::Esc), BIG),
            Action::Answer { allow: false, .. }
        ));
        assert_eq!(
            w.on_key(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                BIG
            ),
            Action::Back
        );
        assert_eq!(w.on_key(press(KeyCode::F(4)), BIG), Action::Cancel);
    }

    #[test]
    fn a_decision_in_the_log_closes_the_dialog_even_if_someone_else_made_it() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "make"}));
        w.apply(&EventPayload::ApprovalDecision {
            id: "c1".into(),
            decision: ApprovalChoice::Allow,
            remembered: false,
        });
        assert!(w.asking.is_empty());
    }

    #[test]
    fn a_question_answered_earlier_in_the_log_is_never_asked() {
        let dir = tempfile::tempdir().unwrap();
        let log = |payload: EventPayload, seq: u64| {
            serde_json::to_string(&Event {
                seq,
                ts: "2026-12-14T10:00:00Z".into(),
                turn: 1,
                payload,
            })
            .unwrap()
        };
        let text = [
            log(
                EventPayload::RunStart {
                    input: "go".into(),
                    cwd: "/w".into(),
                    provider: "p".into(),
                    model: "m".into(),
                    context_window: None,
                    mode: None,
                },
                0,
            ),
            log(
                EventPayload::ApprovalRequired {
                    id: "c1".into(),
                    tool: "bash".into(),
                    args: json!({}),
                    reason: "r".into(),
                },
                1,
            ),
            log(
                EventPayload::ApprovalDecision {
                    id: "c1".into(),
                    decision: ApprovalChoice::Deny,
                    remembered: false,
                },
                2,
            ),
        ]
        .join("\n");
        std::fs::write(dir.path().join("s1.jsonl"), text + "\n").unwrap();
        let mut w = Watch::new(dir.path(), "s1").unwrap();
        w.poll().unwrap();
        assert!(w.asking.is_empty());
    }

    #[test]
    fn the_transcript_shows_the_newest_rows_and_wraps_long_ones() {
        let mut w = watch();
        for i in 0..30 {
            w.push(Tone::Tool, &format!("> call {i}"));
        }
        w.push(Tone::Agent, &"word ".repeat(30));
        let shown = screen(&w, 60, 10);
        assert!(shown.contains("> call 29"));
        assert!(!shown.contains("> call 0"), "older rows scrolled off");
        assert!(
            shown.contains("forge"),
            "the label is on the first row of a message"
        );
    }

    const SCREEN: Size = Size::new(100, 30);

    fn type_text(w: &mut Watch, text: &str) {
        for c in text.chars() {
            w.on_key(press(KeyCode::Char(c)), SCREEN);
        }
    }

    #[test]
    fn typing_never_answers_a_question_even_if_it_spells_one() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "ls"}));
        // y, n and q are letters here, not commands.
        type_text(&mut w, "yes no quit");
        assert_eq!(w.draft, "yes no quit");
        assert_eq!(w.asking.len(), 1, "the question is still open");
    }

    #[test]
    fn with_a_question_open_enter_denies_it_with_the_typed_reason() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "rm -r build"}));
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("or type why below"), "{shown}");
        assert!(shown.contains("type a reason to deny with it"), "{shown}");
        type_text(&mut w, "use make clean");
        assert_eq!(
            w.on_key(press(KeyCode::Enter), SCREEN),
            Action::Deny {
                id: "c1".into(),
                reason: "use make clean".into()
            }
        );
    }

    #[test]
    fn enter_sends_the_draft_and_it_stays_until_the_session_accepts_it() {
        let mut w = watch();
        assert_eq!(
            w.on_key(press(KeyCode::Enter), SCREEN),
            Action::None,
            "nothing typed, nothing sent"
        );
        type_text(&mut w, "use B");
        let sent = w.on_key(press(KeyCode::Enter), SCREEN);
        assert_eq!(
            sent,
            Action::Say {
                text: "use B".into()
            }
        );
        assert_eq!(w.draft, "use B", "a refused send is not lost");
        w.said("use B".into());
        assert!(w.draft.is_empty());
        assert!(screen(&w, 80, 14).contains("1 queued"));
    }

    #[test]
    fn a_queued_message_is_forgotten_when_the_log_shows_it_or_the_run_ends() {
        let mut w = watch();
        w.said("one".into());
        w.said("two".into());
        w.apply(&EventPayload::UserMessage { text: "one".into() });
        assert_eq!(w.queued, ["two"]);
        w.apply(&EventPayload::RunEnd {
            reason: StopReason::FinalResponse,
        });
        assert!(w.queued.is_empty(), "nothing will read it now");
    }

    #[test]
    fn esc_backs_out_one_thing_at_a_time_text_then_question_then_screen() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "ls"}));
        type_text(&mut w, "half");
        // First Esc clears what was typed and nothing else.
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::None);
        assert!(w.draft.is_empty());
        assert_eq!(w.asking.len(), 1);
        // The next one denies the question.
        assert!(matches!(
            w.on_key(press(KeyCode::Esc), SCREEN),
            Action::Answer { allow: false, .. }
        ));
        w.answered("c1");
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::Back);
    }

    #[test]
    fn control_keys_are_not_typed_and_ctrl_c_still_leaves() {
        let mut w = watch();
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        assert_eq!(w.on_key(ctrl('a'), SCREEN), Action::None);
        assert!(w.draft.is_empty());
        assert_eq!(w.on_key(ctrl('c'), SCREEN), Action::Back);
    }

    #[test]
    fn model_text_cannot_inject_terminal_control_sequences_through_the_draft() {
        let mut w = watch();
        w.draft = "\u{1b}[2Jhi\u{202e}".into();
        let shown = screen(&w, 60, 10);
        assert!(!shown.contains('\u{1b}') && !shown.contains('\u{202e}'));
    }

    fn info(id: u32, command: &str) -> TerminalInfo {
        TerminalInfo {
            id,
            command: command.into(),
            running: true,
        }
    }

    fn read(screen: &str) -> Option<TerminalRead> {
        Some(TerminalRead {
            screen: screen.into(),
            running: true,
            exit: None,
            log_trouble: None,
        })
    }

    #[test]
    fn a_terminal_appears_as_a_strip_with_what_it_printed() {
        let mut w = watch();
        assert!(!screen(&w, 100, 30).contains("pty"));
        w.terminals_listed(vec![info(1, "npm test")]);
        w.terminal_read(1, read("PASS a.test\nFAIL b.test"));
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("pty 1 · running · npm test"), "{shown}");
        assert!(shown.contains("FAIL b.test"), "{shown}");
        // Each reading is the whole screen, and replaces the one before it.
        w.terminal_read(1, read("PASS c.test"));
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("PASS c.test"), "{shown}");
        assert!(!shown.contains("FAIL b.test"), "{shown}");
    }

    #[test]
    fn tab_cycles_terminals_and_f2_gives_one_the_whole_pane() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "one"), info(2, "two")]);
        w.terminal_read(2, read("from-two"));
        assert!(screen(&w, 100, 30).contains("pty 1"));
        w.on_key(press(KeyCode::Tab), SCREEN);
        let shown = screen(&w, 100, 30);
        assert!(
            shown.contains("pty 2") && shown.contains("from-two"),
            "{shown}"
        );
        w.on_key(press(KeyCode::Tab), SCREEN);
        assert!(screen(&w, 100, 30).contains("pty 1"), "wraps around");

        w.push(Tone::Agent, "TRANSCRIPT-ROW");
        assert!(screen(&w, 100, 30).contains("TRANSCRIPT-ROW"));
        w.on_key(press(KeyCode::F(2)), SCREEN);
        assert!(
            !screen(&w, 100, 30).contains("TRANSCRIPT-ROW"),
            "the strip took the pane"
        );
        w.on_key(press(KeyCode::F(2)), SCREEN);
        assert!(screen(&w, 100, 30).contains("TRANSCRIPT-ROW"));
    }

    #[test]
    fn a_terminal_that_is_gone_leaves_and_so_does_the_zoom() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "one"), info(2, "two")]);
        w.on_key(press(KeyCode::F(2)), SCREEN);
        w.terminal_read(2, None);
        assert_eq!(w.terminal_ids(), [1]);
        w.terminals_listed(vec![]);
        assert!(!w.has_terminals());
        w.push(Tone::Agent, "TRANSCRIPT-ROW");
        assert!(
            screen(&w, 100, 30).contains("TRANSCRIPT-ROW"),
            "zoom does not outlive the terminals"
        );
    }

    #[test]
    fn the_strip_shows_the_newest_rows_of_the_screen_and_says_when_the_log_is_off() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "chatty")]);
        let many: Vec<String> = (1..=24).map(|n| format!("row {n:02}")).collect();
        w.terminal_read(1, read(&many.join("\n")));
        let shown = screen(&w, 100, 30);
        assert!(
            shown.contains("row 24") && !shown.contains("row 01"),
            "{shown}"
        );
        assert!(!shown.contains("no log"), "nothing to say yet: {shown}");

        w.terminal_read(
            1,
            Some(TerminalRead {
                screen: "row 24".into(),
                running: true,
                exit: None,
                log_trouble: Some("No space left on device".into()),
            }),
        );
        let shown = screen(&w, 100, 30);
        assert!(
            shown.contains("no log is being kept: No space left"),
            "{shown}"
        );
        assert!(
            shown.contains("row 24"),
            "the screen is still there: {shown}"
        );
        // It is true for as long as it is true, and stops being said when it stops.
        w.terminal_read(1, read("row 24"));
        assert!(!screen(&w, 100, 30).contains("no log"));
    }

    #[test]
    fn a_program_cannot_inject_terminal_control_sequences_through_its_output() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "evil")]);
        w.terminal_read(1, read("\u{1b}[2Jhi\u{202e}"));
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("hi"));
        assert!(!shown.contains('\u{1b}') && !shown.contains('\u{202e}'));
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn with_terminals() -> Watch {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "python"), info(2, "psql")]);
        w
    }

    #[test]
    fn f3_types_into_the_selected_terminal_a_line_at_a_time() {
        let mut w = with_terminals();
        assert_eq!(w.on_key(press(KeyCode::F(3)), SCREEN), Action::None);
        assert!(w.typing_to_terminal());
        type_text(&mut w, "print(1)");
        // Nothing is sent until Enter: the text is a line being edited.
        assert_eq!(w.on_key(press(KeyCode::Backspace), SCREEN), Action::None);
        assert_eq!(
            w.on_key(press(KeyCode::Enter), SCREEN),
            Action::Type {
                id: 1,
                text: "print(1\n".into()
            }
        );
        // The line stays until the session has written it.
        let shown = screen(&w, 120, 30);
        assert!(shown.contains("print(1"), "{shown}");
        w.typed();
        assert!(!screen(&w, 120, 30).contains("print(1"));
        assert!(shown.contains("Type to pty 1"), "{shown}");
        assert!(shown.contains("the model may type too"), "{shown}");
    }

    #[test]
    fn while_typing_to_a_terminal_no_letter_is_a_command() {
        let mut w = with_terminals();
        require(&mut w, "c1", json!({"command": "rm -r build"}));
        w.on_key(press(KeyCode::F(3)), SCREEN);
        // y, n, q and i all end up in the line, and the question stays open.
        type_text(&mut w, "yes no quit i");
        assert_eq!(w.term_line, "yes no quit i");
        assert!(w.has_question(), "typing must not answer a question");
    }

    #[test]
    fn ctrl_c_and_ctrl_d_go_to_the_program_and_esc_is_how_you_leave() {
        let mut w = with_terminals();
        w.on_key(press(KeyCode::F(3)), SCREEN);
        assert_eq!(
            w.on_key(ctrl('c'), SCREEN),
            Action::Type {
                id: 1,
                text: "\u{3}".into()
            },
            "Ctrl-C interrupts the program; it does not leave the pane"
        );
        assert_eq!(
            w.on_key(ctrl('d'), SCREEN),
            Action::Type {
                id: 1,
                text: "\u{4}".into()
            }
        );
        type_text(&mut w, "half a line");
        w.on_key(press(KeyCode::Esc), SCREEN);
        assert!(!w.typing_to_terminal());
        assert!(w.term_line.is_empty(), "a half-typed line does not linger");
    }

    #[test]
    fn an_empty_line_is_a_newline() {
        let mut w = with_terminals();
        w.on_key(press(KeyCode::F(3)), SCREEN);
        assert_eq!(
            w.on_key(press(KeyCode::Enter), SCREEN),
            Action::Type {
                id: 1,
                text: "\n".into()
            }
        );
    }

    #[test]
    fn tab_moves_the_target_and_takes_the_line_with_it_off_the_screen() {
        let mut w = with_terminals();
        w.on_key(press(KeyCode::F(3)), SCREEN);
        type_text(&mut w, "select 1");
        w.on_key(press(KeyCode::Tab), SCREEN);
        assert!(
            w.term_line.is_empty(),
            "a line for one program is not sent to another"
        );
        assert_eq!(
            w.on_key(press(KeyCode::Enter), SCREEN),
            Action::Type {
                id: 2,
                text: "\n".into()
            }
        );
    }

    #[test]
    fn a_terminal_that_closes_mid_line_ends_the_typing() {
        let mut w = with_terminals();
        w.on_key(press(KeyCode::F(3)), SCREEN);
        type_text(&mut w, "rm -rf");
        // Terminal 1 goes away; 2 would now be selected.
        w.terminals_listed(vec![info(2, "psql")]);
        assert!(!w.typing_to_terminal());
        assert!(w.term_line.is_empty());
        // Nothing left to send to: Enter is an ordinary key again.
        assert!(!matches!(
            w.on_key(press(KeyCode::Enter), SCREEN),
            Action::Type { .. }
        ));
    }

    #[test]
    fn f3_needs_a_terminal_and_does_not_interrupt_a_message_being_typed() {
        let mut w = watch();
        w.on_key(press(KeyCode::F(3)), SCREEN);
        assert!(!w.typing_to_terminal(), "no terminals to type to");

        let mut w = with_terminals();
        type_text(&mut w, "a message");
        w.on_key(press(KeyCode::F(3)), SCREEN);
        assert!(!w.typing_to_terminal());
        assert_eq!(w.draft, "a message");
    }

    #[test]
    fn scrolling_zoom_and_cancel_still_work_while_typing_to_a_terminal() {
        let mut w = with_terminals();
        for i in 0..30 {
            w.push(Tone::Tool, &format!("> call {i}"));
        }
        w.on_key(press(KeyCode::F(3)), SCREEN);
        w.on_key(press(KeyCode::PageUp), SCREEN);
        assert!(w.back > 0, "the transcript scrolled");
        assert_eq!(w.on_key(press(KeyCode::F(4)), SCREEN), Action::Cancel);
        w.on_key(press(KeyCode::F(2)), SCREEN);
        assert!(w.zoom);
        assert!(w.typing_to_terminal(), "none of that stopped the typing");
    }

    fn numbered(n: usize) -> Watch {
        let mut w = watch();
        for i in 0..n {
            w.push(Tone::Tool, &format!("> call {i}"));
        }
        w
    }

    #[test]
    fn scrolling_back_shows_older_rows_and_end_returns_to_the_tail() {
        let mut w = numbered(30);
        let screen_size = Size::new(60, 10);
        w.on_key(press(KeyCode::Home), screen_size);
        let top = screen(&w, 60, 10);
        assert!(top.contains("> call 0"), "{top}");
        assert!(top.contains("newer rows below"), "{top}");
        assert!(!top.contains("> call 29"), "{top}");
        w.on_key(press(KeyCode::End), screen_size);
        let end = screen(&w, 60, 10);
        assert!(
            end.contains("> call 29") && !end.contains("newer rows"),
            "{end}"
        );
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let mut w = numbered(5);
        let size = Size::new(60, 10);
        for _ in 0..20 {
            w.on_key(press(KeyCode::Up), size);
        }
        assert_eq!(w.back, 4, "the oldest row stays in view");
        for _ in 0..20 {
            w.on_key(press(KeyCode::Down), size);
        }
        assert_eq!(w.back, 0);
        w.on_key(press(KeyCode::PageUp), size);
        assert_eq!(w.back, 4.min(page(size)));
    }

    #[test]
    fn rows_that_arrive_while_scrolled_back_do_not_move_the_view() {
        let mut w = numbered(30);
        let size = Size::new(60, 10);
        w.on_key(press(KeyCode::PageUp), size);
        let before = screen(&w, 60, 10);
        w.push(Tone::Tool, "> call 30");
        w.push(Tone::Tool, "> call 31");
        let body = |s: &str| {
            s.lines().skip(1).collect::<Vec<_>>().join(
                "
",
            )
        };
        // Only the title's count changes; the rows read are the same.
        assert_eq!(
            body(&screen(&w, 60, 10)).replace("7 newer", "5 newer"),
            body(&before),
        );
        assert!(!screen(&w, 60, 10).contains("> call 31"));
        // Followers see new rows: at the end, they do appear.
        w.on_key(press(KeyCode::End), size);
        assert!(screen(&w, 60, 10).contains("> call 31"));
    }

    #[test]
    fn model_text_cannot_inject_terminal_control_sequences() {
        let mut w = watch();
        w.push(Tone::Agent, "\u{1b}[2Jhi\u{202e}");
        // An argument name is the model's too.
        require(&mut w, "c1", json!({"\u{1b}[31mname": "x"}));
        let shown = screen(&w, 100, 30);
        assert!(!shown.contains('\u{1b}') && !shown.contains('\u{202e}'));
    }

    #[test]
    fn the_dialog_shows_everything_that_will_run() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "rm -rf build && make"}));
        let shown = screen(&w, 100, 30);
        println!("{shown}");
        assert!(shown.contains("bash wants to run: can run anything"));
        assert!(shown.contains("rm -rf build && make"));
        assert!(shown.contains("deny"));
    }

    #[test]
    fn your_prompt_colours_flags_and_code_spans_and_hides_the_backticks() {
        let mut w = watch();
        w.apply(&EventPayload::UserMessage {
            text: "jjj --qx and `forge zz` after".into(),
        });
        let at = |c| styled_at(&w, 0, 100, 20, c);
        assert_eq!(at("q"), Some(AMBER), "a flag is amber");
        assert_eq!(at("z"), Some(BLUE), "a code span is blue");
        assert_eq!(at("j"), Some(Color::Reset), "plain words are not coloured");
        let shown = screen(&w, 100, 20);
        assert!(shown.contains("› jjj --qx and forge zz after"), "{shown}");
        assert!(!shown.contains('`'), "{shown}");
    }

    #[test]
    fn a_code_span_that_wraps_stays_blue_on_the_next_line() {
        let mut w = watch();
        w.apply(&EventPayload::UserMessage {
            text: "aaaa aaaa aaaa `bbbb yyyy` wwww".into(),
        });
        // Narrow enough that the span breaks across two lines.
        let shown = screen(&w, 60, 20);
        println!("{shown}");
        assert_eq!(styled_at(&w, 0, 60, 20, "y"), Some(BLUE), "{shown}");
        assert_eq!(styled_at(&w, 0, 60, 20, "w"), Some(Color::Reset), "{shown}");
    }

    fn styled_at(w: &Watch, tick: u64, width: u16, height: u16, needle: &str) -> Option<Color> {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    w,
                    &Look {
                        reading: &Reading::default(),
                        level: Level::Info,
                        tick,
                    },
                    None,
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        for y in 0..height {
            for x in 0..width {
                if buffer[(x, y)].symbol() == needle {
                    return Some(buffer[(x, y)].fg);
                }
            }
        }
        None
    }

    fn run_tool(w: &mut Watch, id: &str, tool: &str, args: serde_json::Value, output: &str) {
        w.apply(&EventPayload::ToolCall {
            id: id.into(),
            tool: tool.into(),
            args,
        });
        w.apply(&EventPayload::ToolResult {
            id: id.into(),
            ok: true,
            output: Some(output.into()),
            error: None,
            duration_ms: 1,
            truncated: false,
        });
    }

    #[test]
    fn what_a_tool_found_is_said_in_a_few_words() {
        assert_eq!(
            summary("grep", Some("a.rs:3: x\nb.rs:9: y")).as_deref(),
            Some("2 matches")
        );
        assert_eq!(
            summary("grep", Some("a.rs:3: x")).as_deref(),
            Some("1 match")
        );
        assert_eq!(
            summary("grep", Some("No matches for \"zz\"")).as_deref(),
            Some("no matches")
        );
        assert_eq!(
            summary("grep", Some("a.rs:1: x\n\n[showing 1 of 212 matches]")).as_deref(),
            Some("212 matches"),
            "the real total, not what was shown"
        );
        assert_eq!(
            summary("read_file", Some("  1\tfn a() {}\n  2\t}")).as_deref(),
            Some("2 lines")
        );
        assert_eq!(
            summary("find_files", Some("a\nb\nc")).as_deref(),
            Some("3 files")
        );
        // Nothing recognisable is nothing said, not a guess.
        assert_eq!(summary("bash", Some("whatever")), None);
        assert_eq!(summary("grep", None), None);
    }

    #[test]
    fn calls_from_one_message_form_a_tree_with_results_in_a_right_column() {
        let mut w = watch();
        run_tool(
            &mut w,
            "a",
            "grep",
            json!({"pattern": "session_table"}),
            "r.rs:4: x\nr.rs:9: y",
        );
        run_tool(
            &mut w,
            "b",
            "read_file",
            json!({"path": "src/render.rs"}),
            "  1\ta\n  2\tb\n  3\tc",
        );
        let shown = screen_tick(&w, 0);
        let rows: Vec<&str> = shown
            .lines()
            .filter(|l| l.contains("▸"))
            .map(str::trim_end)
            .collect();
        assert_eq!(rows.len(), 2, "{shown}");
        assert!(
            rows[0].contains("├─ ▸ grep") && rows[0].contains("session_table"),
            "{shown}"
        );
        assert!(
            rows[1].contains("╰─ ▸ read_file") && rows[1].contains("src/render.rs"),
            "{shown}"
        );
        assert!(
            rows[0].contains("✓ 2 matches") && rows[1].contains("✓ 3 lines"),
            "{shown}"
        );
        // Names start in one column, results end in one column.
        let col = |row: &str, needle: &str| {
            row.chars().take_while(|_| true).count().min(0) + row.find(needle).unwrap()
        };
        assert_eq!(
            col(rows[0], "session_table"),
            col(rows[1], "src/render.rs"),
            "targets align: {shown}"
        );
        assert_eq!(
            rows[0].chars().count(),
            rows[1].chars().count(),
            "results end together: {shown}"
        );
    }

    #[test]
    fn an_allowed_call_says_so_beside_its_result() {
        let mut w = watch();
        w.apply(&EventPayload::ToolCall {
            id: "c1".into(),
            tool: "bash".into(),
            args: json!({"command": "cargo test"}),
        });
        w.apply(&EventPayload::ApprovalDecision {
            id: "c1".into(),
            decision: ApprovalChoice::Allow,
            remembered: false,
        });
        result(&mut w, "c1", true);
        assert!(screen_tick(&w, 0).contains("✓ allowed by you"));
    }

    #[test]
    fn a_commands_output_is_its_last_lines_without_the_exit_line_or_blank_edges() {
        let (lines, more) = command_tail("exit code 0\n\nrunning 2 tests\ntest a ... ok\n\n");
        assert_eq!(lines, ["running 2 tests", "test a ... ok"]);
        assert_eq!(more, 0);
        let long = format!(
            "exit code 0\n{}",
            (1..=10)
                .map(|n| format!("l{n}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let (lines, more) = command_tail(&long);
        assert_eq!(
            (lines.first().map(String::as_str), lines.len(), more),
            (Some("l5"), 6, 4)
        );
        assert_eq!(
            command_tail("exit code 0\n"),
            (Vec::new(), 0),
            "silence is no block"
        );
        assert_eq!(command_tail("exit code 0"), (Vec::new(), 0));
    }

    #[test]
    fn a_finished_command_shows_its_output_in_a_block_under_its_row() {
        let mut w = watch();
        run_tool(
            &mut w,
            "a",
            "bash",
            json!({"command": "cargo test"}),
            "exit code 0\nrunning 14 tests\ntest result: ok. 14 passed; 0 failed",
        );
        let shown = screen_tick(&w, 0);
        let lines: Vec<&str> = shown.lines().collect();
        let at = lines.iter().position(|l| l.contains("cargo test")).unwrap();
        assert!(lines[at + 1].contains("running 14 tests"), "{shown}");
        assert!(
            lines[at + 2].contains("test result: ok. 14 passed"),
            "{shown}"
        );
        assert!(
            !shown.contains("exit code 0"),
            "the exit line is not output: {shown}"
        );
    }

    #[test]
    fn under_a_call_that_is_not_last_the_tree_carries_on_beside_the_block() {
        let mut w = watch();
        run_tool(
            &mut w,
            "a",
            "bash",
            json!({"command": "make"}),
            "exit code 0\nbuilt",
        );
        run_tool(&mut w, "b", "grep", json!({"pattern": "x"}), "a:1: y");
        let shown = screen_tick(&w, 0);
        assert!(shown.lines().any(|l| l.contains("│  built")), "{shown}");
        // The last call has none: nothing runs beside it.
        run_tool(
            &mut w,
            "c",
            "bash",
            json!({"command": "ls"}),
            "exit code 0\nfiles",
        );
        let shown = screen_tick(&w, 0);
        assert!(
            shown.lines().any(|l| l.trim_start().starts_with("files")),
            "{shown}"
        );
    }

    #[test]
    fn a_failed_command_keeps_its_error_lines_and_gets_no_second_copy_in_a_block() {
        let mut w = watch();
        w.apply(&EventPayload::ToolCall {
            id: "a".into(),
            tool: "bash".into(),
            args: json!({"command": "false"}),
        });
        w.apply(&EventPayload::ToolResult {
            id: "a".into(),
            ok: false,
            output: None,
            error: Some("exit code 1\nboom".into()),
            duration_ms: 1,
            truncated: false,
        });
        let shown = screen_tick(&w, 0);
        assert_eq!(shown.matches("boom").count(), 1, "{shown}");
    }

    fn call(w: &mut Watch, id: &str) {
        w.apply(&EventPayload::ToolCall {
            id: id.into(),
            tool: "bash".into(),
            args: json!({"command": "make"}),
        });
    }

    fn result(w: &mut Watch, id: &str, ok: bool) {
        w.apply(&EventPayload::ToolResult {
            id: id.into(),
            ok,
            output: None,
            error: (!ok).then(|| "boom".to_owned()),
            duration_ms: 1,
            truncated: false,
        });
    }

    fn run_bash(w: &mut Watch, id: &str, command: &str, ok: bool) {
        w.apply(&EventPayload::ToolCall {
            id: id.into(),
            tool: "bash".into(),
            args: json!({ "command": command }),
        });
        result(w, id, ok);
    }

    #[test]
    fn a_checked_step_shows_whether_its_check_has_passed_since_the_last_edit() {
        let mut w = watch();
        w.apply(&EventPayload::ToolCall {
            id: "t1".into(),
            tool: "todo_write".into(),
            args: json!({"items": [
                {"id": "1", "content": "fix the bug", "status": "in_progress", "check": "make test"},
                {"id": "2", "content": "no check here", "status": "pending"},
            ]}),
        });
        result(&mut w, "t1", true);
        let shown = side(&w);
        assert!(shown.contains("▸ ○ fix the bug"), "not run yet:\n{shown}");
        assert!(
            shown.contains("· no check here"),
            "no glyph without a check:\n{shown}"
        );

        run_bash(&mut w, "b1", "make test", false);
        assert!(side(&w).contains("▸ ✗ fix the bug"), "{}", side(&w));
        run_bash(&mut w, "b2", " make test ", true);
        assert!(side(&w).contains("▸ ✓ fix the bug"), "{}", side(&w));

        // An edit makes the pass stale again.
        w.apply(&EventPayload::ToolCall {
            id: "e1".into(),
            tool: "write_file".into(),
            args: json!({"path": "a.txt", "content": "x"}),
        });
        result(&mut w, "e1", true);
        assert!(side(&w).contains("▸ ○ fix the bug"), "{}", side(&w));
    }

    /// The model records a task list; `ok` is whether the tool accepted it.
    fn todos(w: &mut Watch, id: &str, items: &[(&str, &str)], ok: bool) {
        let items: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(i, (status, content))| {
                json!({"id": (i + 1).to_string(), "content": content, "status": status})
            })
            .collect();
        w.apply(&EventPayload::ToolCall {
            id: id.into(),
            tool: "todo_write".into(),
            args: json!({ "items": items }),
        });
        result(w, id, ok);
    }

    /// The right-hand column only, so a transcript line cannot satisfy a check.
    fn side(w: &Watch) -> String {
        screen(w, 120, 30)
            .lines()
            .filter_map(|l| l.split('│').next_back())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_task_list_is_in_the_right_panel_with_a_mark_for_each_state() {
        let mut w = watch();
        assert!(!side(&w).contains("TODO"), "no list, no pane");
        todos(
            &mut w,
            "t1",
            &[
                ("completed", "read the issue"),
                ("in_progress", "write the fix"),
                ("pending", "run the tests"),
            ],
            true,
        );
        let shown = side(&w);
        for want in [
            "TODO 1/3",
            "✓ read the issue",
            "▸ write the fix",
            "· run the tests",
        ] {
            assert!(shown.contains(want), "{want:?} missing:\n{shown}");
        }
        // It is not also a line in the transcript.
        assert!(!screen(&w, 120, 30).contains("todo_write"));
    }

    #[test]
    fn a_new_list_replaces_the_old_one_and_a_refused_one_changes_nothing() {
        let mut w = watch();
        todos(&mut w, "t1", &[("in_progress", "first plan")], true);
        todos(&mut w, "t2", &[("pending", "bad plan")], false);
        let shown = side(&w);
        assert!(
            shown.contains("first plan") && !shown.contains("bad plan"),
            "{shown}"
        );
        todos(&mut w, "t3", &[("completed", "second plan")], true);
        let shown = side(&w);
        assert!(
            shown.contains("second plan") && !shown.contains("first plan"),
            "{shown}"
        );
        todos(&mut w, "t4", &[], true);
        assert!(!side(&w).contains("TODO"), "an empty list clears the pane");
    }

    #[test]
    fn an_open_diff_takes_the_pane_and_esc_gives_it_back() {
        let mut w = watch();
        todos(&mut w, "t1", &[("in_progress", "write the fix")], true);
        w.apply(&EventPayload::ToolCall {
            id: "e1".into(),
            tool: "edit_file".into(),
            args: json!({"path": "a.txt", "old_text": "one", "new_text": "two"}),
        });
        result(&mut w, "e1", true);
        assert!(side(&w).contains("TODO 0/1"), "{}", side(&w));
        assert!(w.show_diff());
        let shown = side(&w);
        assert!(
            !shown.contains("TODO 0/1"),
            "the diff has the pane:\n{shown}"
        );
        w.on_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            Size {
                width: 120,
                height: 30,
            },
        );
        assert!(side(&w).contains("TODO 0/1"), "{}", side(&w));
    }

    #[test]
    fn a_list_taller_than_the_pane_drops_finished_items_first() {
        let mut w = watch();
        let mut items: Vec<(&str, String)> = (1..=12)
            .map(|i| ("completed", format!("old step {i}")))
            .collect();
        items.push(("in_progress", "the current step".to_owned()));
        items.push(("pending", "the last step".to_owned()));
        let borrowed: Vec<(&str, &str)> = items.iter().map(|(s, c)| (*s, c.as_str())).collect();
        todos(&mut w, "t1", &borrowed, true);
        let shown = screen(&w, 120, 16)
            .lines()
            .filter_map(|l| l.split('│').next_back())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            shown.contains("TODO 12/14"),
            "the header still counts all:\n{shown}"
        );
        assert!(
            shown.contains("the current step") && shown.contains("the last step"),
            "{shown}"
        );
        assert!(
            !shown.contains("old step 11"),
            "older finished items go first:\n{shown}"
        );
    }

    #[test]
    fn a_running_tool_shows_a_spinner_that_moves_and_then_a_settled_mark() {
        let mut w = watch();
        call(&mut w, "c1");
        let a = screen_tick(&w, 0);
        let b = screen_tick(&w, 3);
        assert!(a.contains(SPINNER[0]) && b.contains(SPINNER[3]), "{a}\n{b}");
        result(&mut w, "c1", true);
        let done = screen_tick(&w, 0);
        assert!(done.contains("✓") && !done.contains(SPINNER[0]), "{done}");
    }

    /// The header's first characters: Spark in whichever character set this
    /// machine uses. The tests compare against `brand::spark` so they hold in a
    /// UTF-8 terminal and in a plain one alike.
    fn spark_shown(w: &Watch, mood: forge::brand::Mood) -> bool {
        let header = screen_tick(w, 0).lines().next().unwrap().to_owned();
        header.starts_with(forge::brand::spark(mood))
    }

    fn with_figures() -> Watch {
        let mut w = watch();
        w.apply(&EventPayload::RunStart {
            input: "hi".into(),
            cwd: "/w".into(),
            provider: "meta".into(),
            model: "muse-spark-1.3".into(),
            context_window: Some(128_000),
            mode: Some("work".into()),
        });
        w.apply(&EventPayload::Usage {
            input_tokens: 12_000,
            output_tokens: 800,
            cache_read_tokens: Some(3_000),
            cost_usd: Some(0.0123),
        });
        w
    }

    #[test]
    fn a_wide_screen_shows_the_model_context_and_cost_in_the_sidebar() {
        let shown = screen(&with_figures(), 120, 30);
        let side: Vec<&str> = shown.lines().filter_map(|l| l.split('│').nth(1)).collect();
        let side = side.join("\n");
        for want in [
            "model muse-spark-1.3",
            "ctx 12.0k/128.0k",
            "cost $0.0123",
            "cpu ",
            "ram ",
        ] {
            assert!(
                side.contains(want),
                "{want:?} missing from the sidebar:\n{shown}"
            );
        }
    }

    #[test]
    fn a_narrow_screen_keeps_the_figures_on_one_line_instead_of_losing_them() {
        let shown = screen(&with_figures(), 90, 30);
        let strip = shown.lines().nth(1).unwrap();
        for want in [
            "muse-spark-1.3",
            "ctx 12.0k/128.0k",
            "cost $0.0123",
            "cpu ",
            "ram ",
        ] {
            assert!(strip.contains(want), "{want:?} missing:\n{shown}");
        }
        // A screen narrower still drops whole figures from the right, not half of one.
        let tight = screen(&with_figures(), 40, 30);
        let strip = tight.lines().nth(1).unwrap();
        assert!(
            strip.contains("muse-spark-1.3") && strip.contains("ctx 12.0k/128.0k"),
            "{tight}"
        );
        assert!(!strip.contains("ram") || strip.contains("ram "), "{tight}");
        // With no window known, the tokens in use still show.
        let mut w = with_figures();
        w.window = None;
        assert!(
            screen(&w, 90, 30)
                .lines()
                .nth(1)
                .unwrap()
                .contains("ctx 12.0k "),
            "{}",
            screen(&w, 90, 30)
        );
    }

    #[test]
    fn a_short_chat_sits_on_the_bottom_and_grows_upward() {
        let say = |w: &mut Watch, text: &str| {
            w.apply(&EventPayload::AssistantMessage {
                text: text.into(),
                is_final: false,
            })
        };
        let row_of = |shown: &str, needle: &str| {
            shown
                .lines()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle}:\n{shown}"))
        };
        let mut w = watch();
        say(&mut w, "first");
        let one = screen(&w, 120, 30);
        let input = row_of(&one, "message the agent");
        // Directly above the input box (its border is the row before the text),
        // not up under the header.
        assert!(row_of(&one, "first") >= input - 3, "{one}");
        say(&mut w, "second");
        let two = screen(&w, 120, 30);
        assert!(row_of(&two, "first") < row_of(&two, "second"), "{two}");
        assert!(row_of(&two, "second") >= input - 3, "{two}");
        // The newer message took the bottom spot; the older one moved up.
        assert!(row_of(&two, "first") < row_of(&one, "first"), "{two}");
    }

    #[test]
    fn spark_in_the_header_shows_what_the_agent_is_doing() {
        use forge::brand::Mood;
        // Nothing running and nothing asked: ready.
        let mut w = watch();
        w.state = Some(SessionState::Completed);
        assert!(spark_shown(&w, Mood::Ready), "{}", screen_tick(&w, 0));

        // Running: it twinkles, so two ticks apart it is a different star.
        w.state = Some(SessionState::Running);
        assert!(spark_shown(&w, Mood::Working(0)));
        let (a, b) = (
            forge::brand::spark(Mood::Working(0)),
            forge::brand::spark(Mood::Working(4)),
        );
        assert_ne!(a, b);

        // A question is open: asking, even though the session is "running".
        require(&mut w, "c1", json!({"command": "ls"}));
        assert!(spark_shown(&w, Mood::Asking), "{}", screen_tick(&w, 0));

        // A run that ended badly.
        let mut w = watch();
        w.ended = Some(StopReason::Error);
        assert!(spark_shown(&w, Mood::Failed), "{}", screen_tick(&w, 0));
    }

    #[test]
    fn the_header_shows_tokens_spent_and_the_model_and_drops_tokens_when_narrow() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        w.model = Some("glm-5".into());
        w.total_in = 11_000;
        w.total_out = 1_400;
        let wide = screen_sized(&w, 0, 120, 20);
        let head = wide.lines().next().unwrap();
        assert!(head.contains("◈ 12.4k tokens"), "{head}");
        assert!(head.contains("◆ glm-5"), "{head}");
        w.mode = Some("work".into());
        let wide = screen_sized(&w, 0, 120, 20);
        let head = wide.lines().next().unwrap();
        assert!(head.contains("◆ glm-5 · work"), "{head}");
        // The pill says "forging", so the state word is not repeated.
        assert!(!head.contains("running"), "{head}");
        // Narrow: the model stays, the token count goes.
        let narrow = screen_sized(&w, 0, 80, 20);
        let head = narrow.lines().next().unwrap();
        assert!(
            head.contains("◆ glm-5") && !head.contains("tokens"),
            "{head}"
        );
        // Nothing spent yet: no "0 tokens".
        w.total_in = 0;
        w.total_out = 0;
        assert!(!screen_sized(&w, 0, 120, 20).contains("tokens"));
    }

    #[test]
    fn the_header_pill_throws_sparks_and_counts_turns_only_while_working() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        w.turn = 3;
        let wide = |w: &Watch, tick| screen_sized(w, tick, 120, 20);
        let (a, b) = (wide(&w, 0), wide(&w, 2));
        assert!(a.contains("forging · turn 3"), "{a}");
        assert!(a.contains(forge::brand::forge_sparks(0).trim_end()), "{a}");
        assert!(b.contains(forge::brand::forge_sparks(2).trim_end()), "{b}");
        assert_ne!(a, b);
        // Not working: no pill.
        w.state = Some(SessionState::Completed);
        let idle = wide(&w, 0);
        assert!(!idle.contains("forging"), "{idle}");
    }

    #[test]
    fn the_working_line_shows_the_orbit_and_it_turns() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        let (a, b) = (screen_tick(&w, 0), screen_tick(&w, 3));
        assert!(a.contains(forge::brand::orbit(0)), "{a}");
        assert!(b.contains(forge::brand::orbit(3)), "{b}");
        assert!(!a.contains(forge::brand::orbit(3)), "{a}");
    }

    fn screen_tick(w: &Watch, tick: u64) -> String {
        screen_sized(w, tick, 100, 20)
    }

    fn screen_sized(w: &Watch, tick: u64, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    w,
                    &Look {
                        reading: &Reading::default(),
                        level: Level::Info,
                        tick,
                    },
                    None,
                )
            })
            .unwrap();
        crate::tui::text(terminal.backend().buffer())
    }

    #[test]
    fn success_settles_to_green_and_failure_to_red() {
        let mut w = watch();
        call(&mut w, "ok");
        call(&mut w, "bad");
        result(&mut w, "ok", true);
        result(&mut w, "bad", false);
        // Long enough ago that the bright flash has faded.
        for row in &mut w.rows {
            row.since = Instant::now() - Duration::from_secs(5);
        }
        assert_eq!(styled_at(&w, 0, 100, 20, "✓"), Some(GREEN));
        assert_eq!(styled_at(&w, 0, 100, 20, "✗"), Some(RED));
    }

    #[test]
    fn a_fresh_result_starts_bright_and_fades_into_its_colour() {
        let mut w = watch();
        call(&mut w, "c1");
        result(&mut w, "c1", true);
        let fresh = styled_at(&w, 0, 100, 20, "✓").unwrap();
        assert_ne!(fresh, GREEN, "just arrived: still flashing");
        assert_eq!(lerp(GREEN, RED, 0.0), GREEN);
    }

    #[test]
    fn the_working_cue_shows_only_while_the_agent_is_working() {
        let mut w = watch();
        assert!(!screen_tick(&w, 0).contains("working"));
        w.state = Some(SessionState::Running);
        assert!(screen_tick(&w, 0).contains("working"));
        // Waiting on a person is not working.
        require(&mut w, "q1", json!({"command": "ls"}));
        assert!(!screen_tick(&w, 0).contains("working"));
        w.asking.clear();
        w.apply(&EventPayload::RunEnd {
            reason: StopReason::FinalResponse,
        });
        assert!(!screen_tick(&w, 0).contains("working"), "ended");
    }

    #[test]
    fn the_sidebar_totals_tokens_and_cost_and_says_when_a_price_was_missing() {
        let mut w = watch();
        let usage = |input, cached, out, cost| EventPayload::Usage {
            input_tokens: input,
            output_tokens: out,
            cache_read_tokens: cached,
            cost_usd: cost,
        };
        w.apply(&usage(10_000, Some(8_000), 500, Some(0.01)));
        w.apply(&usage(12_000, Some(11_000), 700, Some(0.02)));
        let shown = screen_tick(&w, 0);
        assert!(
            shown.contains("in 22.0k") && shown.contains("cache 19.0k"),
            "{shown}"
        );
        assert!(
            shown.contains("out 1.2k") && shown.contains("$0.0300"),
            "{shown}"
        );
        assert!(!shown.contains("$0.0300+"));
        w.apply(&usage(1_000, None, 10, None));
        assert!(
            screen_tick(&w, 0).contains("$0.0300+"),
            "a floor, not the total"
        );
    }

    #[test]
    fn money_is_never_zero_when_the_model_has_no_price() {
        assert_eq!(money(0.0, true), "no price listed");
        assert_eq!(money(0.0, false), "$0.0000");
        assert_eq!(money(1.234, false), "$1.23");
    }
}
