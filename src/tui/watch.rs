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

use forge::tasks::Task;
use forge::agent::events::{Event, ApprovalChoice, EventPayload, StopReason};
use forge::brand::{Mood, orbit, spark};
use forge::session::SessionError;
use forge::session::follow::Follower;
use forge::session::state::SessionState;
use forge::session::store::{check_id, log_path};
use super::todos::{self, Check, Shown, Todos};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use forge::agent::compaction::threshold;
use forge::security::permissions::PermissionMode;

use super::markdown::{self, Md};
use super::keymap::{Bind, Keymap};
use ratatui::layout::{Alignment, Constraint, Layout, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use serde_json::Value;

use super::changes::{Changes, FileChange, Hunk, Kind};
use super::commands::{self, Command};
use super::draft::Draft;
use super::question::Asked;
use super::scroll::{Bar, Glide, Heights};
use super::select::contains;
use super::status::Level;
use super::steps::Step;
use super::workspace::Place;
use crate::attach::keep_latest_run;
use crate::render::{describe, one_line};

/// The approval dialog's text is at most this wide, so that it can be read.
const DIALOG_WIDTH: u16 = 72;
/// Narrower than this, a question can only be denied.
const DIALOG_MIN: usize = 40;
/// The sidebar is a share of the screen, as in the Stitch mocks: about 30%
/// normally, and 5 of 12 columns while a diff is open (the diff mock's
/// `col-span-5`). Never narrower than the floor, so its rows still read.
/// Alt+Left / Alt+Right (or Alt+Shift+[ / ]) move it from there by `SIDEBAR_STEP` columns a press,
/// within `SIDEBAR_MIN`..60% of the screen. Below `SIDEBAR_MIN_SCREEN`
/// columns there is no sidebar at all.
const SIDEBAR_MIN: u16 = 30;
const SIDEBAR_FLOOR: u16 = 40;
pub(super) const SIDEBAR_STEP: i16 = 4;
const SIDEBAR_MIN_SCREEN: u16 = 100;
/// Enter allows a question, so a question that appears while Enter is being
/// pressed for something else must not be allowed by that press. Ignored for
/// this long after it opens. NAIVE: a fixed delay; a real fix is to ask for a
/// distinct key press, which the design traded away for one-key answers.
const ALLOW_GUARD: Duration = Duration::from_millis(500);

/// Two Esc presses this close together are one double-Esc: the second clears
/// what is typed. NAIVE: a fixed window, as with `ALLOW_GUARD`.
pub(super) const DOUBLE_ESC: Duration = Duration::from_millis(500);

pub(super) const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
/// The logo's spark colour (docs/brand/BRAND.md).
pub(super) const GLOW: Color = Color::Rgb(0xff, 0xb3, 0x47);
pub(super) const BLUE: Color = Color::Rgb(0x7f, 0xb0, 0xd6);
pub(super) const GREEN: Color = Color::Rgb(0x8f, 0xbf, 0x7f);
pub(super) const RED: Color = Color::Rgb(0xe0, 0x6c, 0x5a);
/// Shell mode: a color nothing else has.
pub(super) const SHELL: Color = Color::Rgb(0xff, 0x6b, 0x9d);
pub(super) const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);
pub(super) const FAINT: Color = Color::Rgb(0x6f, 0x65, 0x5a);
/// The mock's raised surface, for the input box.
/// Under a button's words in the dialog, so it reads as one.
const BUTTON: Color = Color::Rgb(0x2a, 0x24, 0x20);
pub(super) const RAISED: Color = Color::Rgb(0x1c, 0x18, 0x15);
pub(super) const ME_BG: Color = Color::Rgb(0x2a, 0x24, 0x1f);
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
    /// The first line of its message. A message with line breaks is several
    /// rows; only its first starts something the spacing can go before.
    begins: bool,
    /// What kind of line it is, for an agent message (markdown); `Text` for
    /// everything else.
    block: Md,
    /// For a tool call: all of it, drawn as a block under its row.
    step: Option<Step>,
    /// In which mode the row is there at all.
    when: When,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum When {
    Always,
    /// A step too small to mention otherwise.
    Verbose,
}

/// How the transcript is laid out: the settings that decide which rows there
/// are and how tall they are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Shape {
    /// A blank line between messages.
    pub spaced: bool,
    /// Every step, with all of what it ran and what came back.
    pub verbose: bool,
}

impl Shape {
    fn shows(self, row: &Row) -> bool {
        match row.when {
            When::Always => true,
            When::Verbose => self.verbose,
        }
    }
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
    /// Sent, not answered: its result has not come.
    Running,
    Done(bool),
}

/// What a button of an open question does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Allow,
    Always,
    Deny,
}

#[derive(Debug, Clone)]
struct Button {
    choice: Choice,
    /// The question it was drawn for.
    id: String,
    at: Rect,
}

#[derive(Debug)]
struct Question {
    id: String,
    /// Everything the call would do, and why it is a question.
    asked: Asked,
    /// When it opened, for the allow guard.
    shown: Instant,
    /// "Always" may be answered.
    can_remember: bool,
    /// What "always" covers, when it is a website or an app.
    covers: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Back,
    Cancel,
    Answer {
        id: String,
        allow: bool,
        always: bool,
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
    /// Switch the permission mode to this one (a label).
    SetMode {
        mode: String,
    },
    /// Run this in the person's own shell.
    Shell {
        command: String,
    },
    /// Open `/tasks`.
    OpenTasks,
    /// Open `/todos`.
    OpenTodos,
    /// Open the sub-agents screen (Enter on the selected button).
    OpenSubagents,
}

/// The last `n` characters of `text`, found from the end: the box shows where
/// the cursor is, and a paste of a million characters must not be walked on
/// every frame to show forty of them.
pub(super) fn tail_chars(text: &str, n: usize) -> String {
    let mut tail: Vec<char> = text.chars().rev().take(n).collect();
    tail.reverse();
    tail.into_iter().collect()
}

/// A button under the box.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Manage {
    Shells,
    Agents,
}

/// A sub-agent this session started, from `subagent.start` and the result of
/// the same call.
#[derive(Debug, Clone)]
pub(super) struct Sub {
    pub call_id: String,
    pub session: String,
    pub profile: String,
    pub brief: String,
    /// `None` while it runs; then whether the call succeeded.
    pub ok: Option<bool>,
}

impl Sub {
    /// `sub-2`: the number is the end of the child's session id.
    pub fn number(&self) -> String {
        format!("sub-{}", self.session.rsplit("-sub-").next().unwrap_or("?"))
    }
}

/// The lowest line on screen while scrolled back: the `line`th screen line
/// (from 1) of `rows[row]`. A place in the text and not a distance from the
/// end, so what arrives below it moves nothing. The order of the fields is the
/// order of the text, which is what the derived `Ord` compares.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Bottom {
    row: usize,
    line: usize,
}

pub struct Watch {
    pub id: String,
    /// What the session is called, followed from the log as it replays.
    name: forge::session::name::Name,
    follower: Follower,
    first_poll: bool,
    rows: Vec<Row>,
    /// Where the transcript is scrolled to; `None` follows the newest line. In
    /// a `Cell` because drawing corrects it when the pane changed size.
    view: std::cell::Cell<Option<Bottom>>,
    /// What is being typed. The input is always live, so no plain letter is a
    /// command: typing "yes" cannot approve anything (answers are Enter and
    /// Esc, and the diff keys carry Alt).
    draft: Draft,
    /// Messages the session accepted that the log has not shown yet, oldest
    /// first. They are queued, not seen by the model: it reads them when its
    /// next turn starts.
    queued: Vec<String>,
    /// Open questions. A question is state here, not an action: a decision
    /// later in the log removes it, so replaying an old, answered one leaves
    /// nothing open. (`forge attach` needs a memory of answered ids because it
    /// asks the instant it sees a question; this view only shows what is open.)
    asking: Vec<Question>,
    /// The questions of the last `ask_user` call, until the person's next
    /// message (their answer, or anything else they type) closes them.
    ask: Option<(String, Vec<forge::tools::ask_user::AskQuestion>)>,
    ended: Option<StopReason>,
    /// What the agent changed, from the log, for the side panel.
    changes: Changes,
    /// The diff panel: which file, which of its hunks, how far scrolled.
    diff_open: bool,
    sel_file: usize,
    /// From the settings, read each second.
    pub(super) shape: Shape,
    /// Where each step was last drawn and its row, for the click that opens
    /// it.
    steps: std::cell::RefCell<Vec<(Rect, usize)>>,
    /// The links in the agent's words on the screen, and what each opens.
    links: std::cell::RefCell<Vec<(Rect, String)>>,
    /// Everything left of the side panel, as last drawn: a page such as the
    /// settings takes its place.
    pub(super) pane: std::cell::Cell<Rect>,
    /// How many lines the message kept at the top covered when last drawn.
    stuck: std::cell::Cell<usize>,
    /// What the wheel has still to scroll, the height of each row, the bar as
    /// last drawn, and where on its thumb it is being held.
    glide: Glide,
    heights: std::cell::RefCell<Heights>,
    bar: std::cell::Cell<Option<Bar>>,
    held: Option<usize>,
    /// How far the person has moved the sidebar from its automatic width, in
    /// columns (Alt+Left widens, Alt+Right narrows). Kept for this screen only.
    pub(super) side_delta: i16,
    sel_hunk: usize,
    diff_scroll: usize,
    /// The model's task list: the latest `todo_write` that succeeded, as the
    /// reminders read it. The call is held until its result says it worked.
    todos: Todos,
    /// Where to click for the whole list.
    todo_line: std::cell::Cell<Option<Rect>>,
    /// What a step's check shows: the latest result of each shell command,
    /// forgotten when a file is edited, because the result is then stale. A
    /// command's text is the key, as in the freshness rule (reminders.rs).
    runs: HashMap<String, bool>,
    /// Commands that went to the background since the last edit.
    started: std::collections::HashSet<String>,
    /// How many tasks of this session are running. Read by the app.
    pub(super) background: usize,
    run_calls: HashMap<String, (bool, String)>,
    /// The row a call's one-line summary is on, so its result can finish it.
    call_rows: HashMap<String, usize>,
    calls: usize,
    asked: usize,
    denied: usize,
    model: Option<String>,
    /// How hard it was told to think; `None` leaves that to the model.
    effort: Option<String>,
    /// The permission mode the latest run started in, for the header.
    mode: Option<String>,
    /// When Esc was last pressed, for telling a double-Esc from two single ones.
    last_esc: Option<Instant>,
    /// Which key does what (`keybindings.json`).
    pub(super) keys: Keymap,
    /// The sub-agents this session has started, oldest first.
    pub(super) subagents: Vec<Sub>,
    /// Where the sub-agents button was drawn this frame, for a click to find.
    pub(super) button: std::cell::Cell<Option<Rect>>,
    /// Where the button that counts the running tasks is; it opens `/tasks`.
    tasks_line: std::cell::Cell<Option<Rect>>,
    /// The person's commands that were moved to the background from here, by row.
    moved: std::collections::HashSet<String>,
    /// Where the "jump to latest" button was drawn, while scrolled back.
    pub(super) jump: std::cell::Cell<Option<Rect>>,
    /// The buttons of the open question as drawn this frame.
    choices: std::cell::RefCell<Vec<Button>>,
    /// Where the transcript was drawn this frame: the only place text can be
    /// selected with the mouse, and the size that scrolling counts lines in.
    pub(super) transcript: std::cell::Cell<Option<Rect>>,
    /// The messages sent in this session, oldest first, for Up to bring back
    /// (as a shell's history does).
    history: Vec<String>,
    /// Which of them the box is showing, while the person is browsing.
    hist_at: Option<usize>,
    /// What was typed before browsing began, for Down to give back.
    hist_stash: String,
    /// The button under the box that is selected (Down from the box): Enter
    /// opens it. Ask `managing`, as what it stands for may be gone.
    manage: Option<Manage>,
    /// Where the latest run works, from the log. The app reads the branch
    /// for it on its refresh timer and hands the result back as `place`.
    cwd: Option<String>,
    /// Branch and directory for the header: `None` when the person turned it
    /// off in /config, or before the first read.
    pub place: Option<Place>,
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
            name: Default::default(),
            follower: Follower::new(path),
            first_poll: true,
            rows: Vec::new(),
            view: std::cell::Cell::new(None),
            draft: Draft::default(),
            queued: Vec::new(),
            asking: Vec::new(),
            ask: None,
            ended: None,
            changes: Changes::default(),
            diff_open: false,
            sel_file: 0,
            shape: Shape::default(),
            steps: Default::default(),
            links: Default::default(),
            pane: Default::default(),
            stuck: Default::default(),
            glide: Default::default(),
            heights: Default::default(),
            bar: Default::default(),
            held: None,
            side_delta: 0,
            sel_hunk: 0,
            diff_scroll: 0,
            todos: Default::default(),
            todo_line: Default::default(),
            runs: HashMap::new(),
            started: Default::default(),
            background: 0,
            run_calls: HashMap::new(),
            call_rows: HashMap::new(),
            calls: 0,
            asked: 0,
            denied: 0,
            model: None,
            effort: None,
            mode: None,
            last_esc: None,
            keys: Keymap::default(),
            subagents: Vec::new(),
            history: Vec::new(),
            hist_at: None,
            hist_stash: String::new(),
            manage: None,
            button: std::cell::Cell::new(None),
            tasks_line: Default::default(),
            moved: Default::default(),
            transcript: std::cell::Cell::new(None),
            jump: std::cell::Cell::new(None),
            choices: Default::default(),
            cwd: None,
            place: None,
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
            keep_latest_message(&mut batch);
        }
        for event in &batch {
            // A run is one message and the work on it, so the clock starts
            // again with each.
            if matches!(event.payload, EventPayload::RunStart { .. }) {
                self.first_ts = None;
                // If the run before was cut off, it did not say so.
                self.todos.pause(self.last_time());
            }
            self.first_ts.get_or_insert_with(|| event.ts.clone());
            self.last_ts = Some(event.ts.clone());
            self.apply(&event.payload);
        }
        Ok(())
    }

    /// When the newest event was written.
    fn last_time(&self) -> Option<jiff::Timestamp> {
        self.last_ts.as_deref()?.parse().ok()
    }

    /// The to-do list with what the log says about each item.
    fn todo_list(&self) -> Vec<Shown<'_>> {
        let now = match self.state {
            Some(SessionState::Interrupted) => self.last_time(),
            _ => Some(jiff::Timestamp::now()),
        };
        let runs_now = |command: &str| {
            self.started.contains(command)
                || self.ended.is_none() && self.run_calls.values().any(|(edit, c)| !edit && c == command)
        };
        let check = |command: &String| match self.runs.get(command.trim()) {
            _ if runs_now(command.trim()) => Check::Running,
            Some(true) => Check::Passed,
            Some(false) => Check::Failed,
            None => Check::NotRun,
        };
        let items = self.todos.items.iter();
        items.map(|item| Shown { item, check: item.check.as_ref().map(check), took: self.todos.took(item, now) }).collect()
    }

    /// Whether the dot of what is being done is on.
    fn lit(&self, tick: u64) -> bool {
        !self.working() || is_lit(tick)
    }

    pub(super) fn todo_page(&self, width: usize, tick: u64) -> (String, Vec<Line<'static>>) {
        todos::page(&self.todo_list(), width, self.lit(tick))
    }

    /// The session's name: a rename, else its first message.
    pub fn name(&self) -> Option<&str> {
        self.name.get()
    }

    fn apply(&mut self, payload: &EventPayload) {
        self.name.see(payload);
        // Read from the call, not the result: the log is the session, so the
        // same questions are found by a screen opened after the run ended.
        if let EventPayload::ToolCall { id, tool, args } = payload
            && tool == "ask_user"
            && let Some(questions) = forge::tools::ask_user::parse(args)
        {
            self.ask = Some((id.clone(), questions));
        }
        match payload {
            EventPayload::UserMessage { text } => {
                self.ask = None;
                // The model has it now, so it is no longer waiting.
                if let Some(i) = self.queued.iter().position(|q| q == text) {
                    self.queued.remove(i);
                }
                if self.history.last() != Some(text) {
                    self.history.push(text.clone());
                }
                self.push(Tone::You, text);
            }
            EventPayload::AssistantMessage { text, .. } => self.push(Tone::Agent, text),
            EventPayload::RunStart {
                model,
                context_window,
                mode,
                cwd,
                effort,
                ..
            } => {
                self.todos.resume(self.last_time());
                // A resumed session starts a new run in the same log.
                self.ended = None;
                self.cwd = Some(cwd.clone());
                self.model = Some(one_line(model, 60));
                self.effort = effort.as_deref().map(|e| one_line(e, 16));
                self.mode = mode.as_deref().map(|m| one_line(m, 12));
                self.window = *context_window;
            }
            EventPayload::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cost_usd,
                summary,
            } => {
                if !summary {
                    self.tokens = Some(*input_tokens);
                }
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
                self.todos.called(id, args);
                // But it is a step, so verbose mode has it.
                self.push_call(id, tool, args, When::Verbose);
            }
            EventPayload::ToolCall { id, tool, args } => {
                match tool.as_str() {
                    "bash" if args["background"] == true => {
                        self.started.insert(args["command"].as_str().unwrap_or("").trim().to_owned());
                    }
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
                self.push_call(id, tool, args, When::Always);
            }
            EventPayload::SubagentStart {
                call_id,
                session,
                profile,
                brief,
                ..
            } => {
                // A paused worker resumed with an answer starts again under
                // the same session, with the new call: it is the same worker,
                // going again, not a second one.
                if let Some(again) = self.subagents.iter_mut().find(|s| &s.session == session) {
                    again.call_id = call_id.clone();
                    again.ok = None;
                } else {
                    self.subagents.push(Sub {
                        call_id: call_id.clone(),
                        session: session.clone(),
                        profile: one_line(profile, 40),
                        brief: one_line(brief, 400),
                        ok: None,
                    });
                }
            }
            EventPayload::ToolResult {
                id,
                ok,
                output,
                error,
                site,
                ..
            } => {
                if let Some(sub) = self.subagents.iter_mut().find(|s| &s.call_id == id) {
                    sub.ok = Some(*ok);
                }
                self.todos.result(id, *ok, self.last_time());
                if let Some((is_edit, command)) = self.run_calls.remove(id) {
                    if is_edit {
                        if *ok {
                            self.runs.clear();
                            self.started.clear();
                        }
                    } else if output.as_ref().is_some_and(|o| o.starts_with(forge::tasks::MOVED)) {
                        self.started.insert(command);
                    } else if *ok {
                        // The same rule as for completing the step.
                        for shown in forge::agent::reminders::shown_by(&command) {
                            self.runs.insert(shown.to_owned(), true);
                        }
                    } else {
                        self.runs.insert(command, false);
                    }
                }
                let counts = self.changes.finished(id, *ok, site.as_ref());
                if let Some(&i) = self.call_rows.get(id) {
                    self.heights.borrow_mut().forget(i);
                    let row = &mut self.rows[i];
                    row.mark = Mark::Done(*ok);
                    row.since = Instant::now();
                    if let Some(step) = &mut row.step {
                        step.finished(output.as_ref().or(error.as_ref()).map_or("", |t| t), *ok);
                    }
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
                // A failure says why in its step's block; one without a step,
                // on a line of its own.
                if !ok && !self.call_rows.contains_key(id) {
                    for text in describe(payload) {
                        self.push(Tone::Error, &text);
                    }
                }
            }
            // Its row says that it was moved, so its end is a line of its own.
            EventPayload::TaskEnd { task, exit_code, person: true, .. } if self.moved.remove(&shell_row(task)) => {
                let from = self.rows.len();
                for text in describe(payload) {
                    self.push(Tone::Tool, &text);
                }
                if let Some(row) = self.rows.get_mut(from) {
                    row.mark = Mark::Done(*exit_code == Some(0));
                }
            }
            EventPayload::TaskEnd { task, command, person: true, .. } => {
                if !self.call_rows.contains_key(&shell_row(task)) {
                    self.shell_started(task, command);
                }
                self.shell_ended(payload);
            }
            EventPayload::TaskEnd { command, exit_code, .. } => {
                let passed = *exit_code == Some(0);
                // Only if no file changed while it ran (`reminders::stale_check`).
                if exit_code.is_some() && self.started.contains(command.trim()) {
                    for shown in forge::agent::reminders::shown_by(command).filter(|_| passed) {
                        self.runs.insert(shown.to_owned(), true);
                    }
                    if !passed {
                        self.runs.insert(command.trim().to_owned(), false);
                    }
                }
                let from = self.rows.len();
                for text in describe(payload) {
                    self.push(Tone::Tool, &text);
                }
                if let Some(row) = self.rows.get_mut(from) {
                    row.mark = Mark::Done(passed);
                }
            }
            // Silence is success, except to someone who asked for every step.
            EventPayload::HookRun {
                hook,
                exit_code: Some(0),
                error: None,
                ..
            } => {
                let from = self.rows.len();
                self.push(Tone::Note, &format!("hook {hook}: passed"));
                self.rows[from..].iter_mut().for_each(|row| row.when = When::Verbose);
            }
            EventPayload::ApprovalRequired {
                id,
                tool,
                args,
                reason,
                can_remember,
                covers,
            } => {
                self.asked += 1;
                self.step_waits(id, true);
                let change = self.changes.pending(id).map(|(path, hunk)| {
                    let (a, d) = hunk.counts();
                    (one_line(path, 120), a, d)
                });
                self.asking.push(Question {
                    id: id.clone(),
                    asked: Asked::new(tool, args, reason, change)
                        .covering(covers.as_deref(), *can_remember),
                    shown: Instant::now(),
                    can_remember: *can_remember,
                    covers: covers.as_deref().map(|c| one_line(c, 160)),
                });
            }
            EventPayload::ApprovalDecision {
                id,
                decision,
                remembered,
            } => {
                if *remembered {
                    let covers = self
                        .asking
                        .iter()
                        .find(|q| &q.id == id)
                        .and_then(|q| q.covers.clone());
                    let note = match covers {
                        Some(place) => format!("allowed for this session: {place}"),
                        None => "always allowed in this folder from now on".to_owned(),
                    };
                    self.push(Tone::Note, &note);
                }
                self.asking.retain(|q| &q.id != id);
                self.step_waits(id, false);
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
            // The mode the log now names. The note row comes from `describe`.
            EventPayload::ModeChange { to, .. } => {
                self.mode = Some(one_line(to, 12));
                self.push(Tone::Note, &format!("mode: {}", one_line(to, 12)));
            }
            EventPayload::RunEnd { reason } => {
                self.ended = Some(*reason);
                self.todos.pause(self.last_time());
                // Not the person's own commands: those go on without a run.
                for (_, &row) in self.call_rows.iter().filter(|(key, _)| !key.starts_with("shell:")) {
                    if let Some(step) = self.rows[row].step.as_mut() {
                        step.run_ended();
                    }
                }
                self.asking.clear();
                // Nothing will read them: the run is over.
                self.queued.clear();
                // The questions themselves say what it waits for.
                if !matches!(reason, StopReason::FinalResponse | StopReason::NeedsInput) {
                    self.push(Tone::Note, ended_words(*reason));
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

    /// A tool call's row. Its result finds it again through `call_rows`.
    fn push_call(&mut self, id: &str, tool: &str, args: &Value, when: When) {
        self.push(
            Tone::Tool,
            &format!("▸ {} {}", one_line(tool, 40), target(args)),
        );
        let last = self.rows.len() - 1;
        let (shown, is_path) = match super::steps::about(tool, args) {
            Some(about) => (about, false),
            None => target_kind(args),
        };
        let row = &mut self.rows[last];
        row.call = Some(Call {
            tool: one_line(tool, 40),
            target: shown,
            is_path,
        });
        row.mark = Mark::Running;
        row.step = Some(Step::new(tool, args));
        row.when = when;
        self.call_rows.insert(id.to_owned(), last);
    }

    /// Whether the step of the call `id` waits for a person's yes.
    fn step_waits(&mut self, id: &str, waits: bool) {
        if let Some(&i) = self.call_rows.get(id)
            && let Some(step) = self.rows[i].step.as_mut()
        {
            step.waiting = waits;
            self.heights.borrow_mut().forget(i);
        }
    }

    /// The person's command `task` was started: a row like a step of the agent's.
    pub(super) fn shell_started(&mut self, task: &str, command: &str) {
        let entry = format!("!{command}");
        if self.history.last() != Some(&entry) {
            self.history.push(entry);
        }
        let args = serde_json::json!({ "command": command });
        self.push_call(&shell_row(task), "bash", &args, When::Always);
        if let Some(call) = self.rows.last_mut().and_then(|row| row.call.as_mut()) {
            call.tool = "!".into();
        }
    }

    /// The row of a task that the chat waits for.
    fn waited_for(&self, task: &Task) -> Option<(String, usize)> {
        let key = match &task.spec.call {
            Some(call) if task.is_attached() => call.clone(),
            None if task.spec.person => shell_row(&task.id),
            _ => return None,
        };
        let &row = self.call_rows.get(&key)?;
        (self.rows[row].mark == Mark::Running).then_some((key, row))
    }

    pub(super) fn is_waited_for(&self, task: &Task) -> bool {
        self.waited_for(task).is_some()
    }

    /// Something may be running whose output belongs in the chat.
    pub(super) fn may_have_output(&self) -> bool {
        self.ended.is_none() && !self.run_calls.is_empty()
    }

    /// Show what `task` has printed by now.
    pub(super) fn goes_on(&mut self, task: &Task) {
        let Some((_, i)) = self.waited_for(task) else {
            return;
        };
        let mut lines: Vec<String> = task.tail(OUT_LINES).lines().map(|l| one_line(l, 400)).collect();
        // Most commands are over before this is of use.
        if task.took() >= Duration::from_secs(1) {
            let key = self.keys.label(Bind::Background);
            lines.push(format!("({} · {key} to run in background)", forge::tasks::words(task.took())));
        }
        if self.rows[i].step.as_mut().is_some_and(|step| step.goes_on(lines)) {
            self.heights.borrow_mut().forget(i);
        }
    }

    /// The person's command goes on without the chat. An agent's gets its words
    /// from the result of the call.
    pub(super) fn shell_moved(&mut self, task: &Task) {
        let Some((key, i)) = self.waited_for(task).filter(|_| task.spec.person) else {
            return;
        };
        self.heights.borrow_mut().forget(i);
        let row = &mut self.rows[i];
        row.mark = Mark::Done(true);
        row.since = Instant::now();
        if let Some(step) = &mut row.step {
            step.finished(&forge::tasks::moved(task), true);
        }
        self.moved.insert(key);
    }

    /// Shown as soon as it is over, and once more when the log has it.
    pub(super) fn shell_ended(&mut self, end: &EventPayload) {
        let EventPayload::TaskEnd { task, exit_code, outcome, tail, .. } = end else {
            return;
        };
        let Some(&i) = self.call_rows.get(&shell_row(task)) else {
            return;
        };
        if self.rows[i].mark != Mark::Running {
            return;
        }
        self.heights.borrow_mut().forget(i);
        let row = &mut self.rows[i];
        row.mark = Mark::Done(*exit_code == Some(0));
        row.since = Instant::now();
        if let Some(step) = &mut row.step {
            // The form `bash` answers in, which the block knows how to shorten.
            let code = exit_code.map_or("none".to_owned(), |c| c.to_string());
            step.finished(&format!("exit code {code}\n{tail}"), *exit_code == Some(0));
        }
        if exit_code.is_none() {
            row.tail = one_line(outcome, 80);
        }
    }

    /// Text from a model or a tool is untrusted on a screen that interprets
    /// escape sequences, so it goes through the same filter as `forge ps`.
    fn push(&mut self, tone: Tone, text: &str) {
        // An agent's message is markdown, so each line is told what it is
        // (a bullet, a line of code, ...) while the whole message is in hand:
        // a code fence runs across lines, and a row alone could not know.
        let lines: Vec<(Md, String)> = if tone == Tone::Agent {
            markdown::classify(text)
        } else {
            text.split('\n').map(|l| (Md::Text, l.to_owned())).collect()
        };
        for (n, (block, line)) in lines.into_iter().enumerate() {
            self.rows.push(Row {
                begins: n == 0,
                block,
                tone,
                text: one_line(&line, 4000),
                mark: Mark::None,
                tail: String::new(),
                since: Instant::now(),
                call: None,
                allowed: false,
                step: None,
                when: When::Always,
            });
        }
    }

    /// The wheel turned a notch: three screen lines, over the next frames.
    pub(super) fn wheel(&mut self, up: bool) {
        self.glide.notch(up);
    }

    /// How long until the glide wants its next frame.
    pub(super) fn gliding(&self) -> Option<Duration> {
        self.glide.due(Instant::now())
    }

    /// How long until the chat stands still after a scroll; `None` if it does.
    pub(super) fn resting(&self) -> Option<Duration> {
        self.glide.resting(Instant::now())
    }

    /// The mouse moved: a scroll that has come to its end is over.
    pub(super) fn moved(&mut self) {
        if self.gliding().is_none() {
            self.glide.stop();
        }
    }

    pub(super) fn stop_gliding(&mut self) {
        self.glide.stop();
    }

    /// Take the glide's next step, if it is time.
    pub(super) fn glide(&mut self) {
        if let Some((up, lines)) = self.glide.step(Instant::now()) {
            let before = self.view.get();
            self.scroll(up, lines);
            if self.view.get() == before {
                // An end: nothing to push against.
                self.glide.stop();
            }
        }
    }

    /// The button went down: take hold of the scroll bar if it was there.
    pub(super) fn hold_bar(&mut self, (x, y): (u16, u16)) -> bool {
        let Some(bar) = self.bar.get().filter(|bar| contains(bar.track, (x, y))) else {
            return false;
        };
        self.held = Some(bar.grab(y));
        self.drag_bar(y);
        true
    }

    /// The mouse moved with the bar held: show that part of the chat. Whether
    /// it is held.
    pub(super) fn drag_bar(&mut self, y: u16) -> bool {
        let (Some(grab), Some(bar), Some(area)) = (self.held, self.bar.get(), self.transcript.get()) else {
            return false;
        };
        self.glide.stop();
        // From the lines above the pane to the lowest line in it.
        let mut left = bar.above(y, grab) + self.room(area.height).1;
        for row in 0..self.rows.len() {
            let height = self.height(row, area.width);
            if height >= left {
                self.view.set(Some(Bottom { row, line: left }));
                self.settle(area);
                return true;
            }
            left -= height;
        }
        self.view.set(None);
        true
    }

    pub(super) fn drop_bar(&mut self) -> bool {
        self.held.take().is_some()
    }

    /// Back to the newest line, and following it again.
    pub(super) fn jump_to_latest(&mut self) {
        self.glide.stop();
        self.view.set(None);
    }

    /// Move the transcript by `lines` screen lines. They are counted at the
    /// size it was last drawn at: a row of the log can be one line or fifty
    /// depending on the width, and a key event does not say the width.
    fn scroll(&mut self, up: bool, mut lines: usize) {
        let (Some(area), Some(end)) = (self.transcript.get(), self.end()) else {
            return;
        };
        if self.view.get().is_none() {
            // Leaving the end takes the last line for the button. Counted in,
            // so the text moves as far on the first notch as on the others.
            let (following, scrolled) = self.room(area.height);
            lines += following - scrolled;
        }
        let mut at = self.view.get().unwrap_or(end);
        if up {
            while lines >= at.line && at.row > 0 {
                lines -= at.line;
                at.row -= 1;
                at.line = self.height(at.row, area.width);
            }
            at.line = at.line.saturating_sub(lines);
        } else {
            while at.row < end.row {
                let left = self.height(at.row, area.width).saturating_sub(at.line);
                if lines <= left {
                    break;
                }
                lines -= left;
                at = Bottom { row: at.row + 1, line: 0 };
            }
            at.line += lines;
        }
        self.view.set(Some(at));
        self.settle(area);
    }

    /// How many screen lines a row takes, its blank line above included.
    fn height(&self, row: usize, width: u16) -> usize {
        let measure = || row_lines(&self.rows, row, width as usize, self.shape).len();
        self.heights.borrow_mut().get(row, width, self.shape, measure)
    }

    /// The very last line, or `None` with nothing to show.
    fn end(&self) -> Option<Bottom> {
        // The last one that is there in this mode.
        let row = self.rows.iter().rposition(|row| self.shape.shows(row))?;
        let width = self.transcript.get()?.width;
        Some(Bottom {
            row,
            line: self.height(row, width),
        })
    }

    /// The lines of text a pane `height` tall has: while following (one goes
    /// to the "working" cue) and while scrolled back (one goes to the button).
    fn room(&self, height: u16) -> (usize, usize) {
        let height = height as usize;
        let one = usize::from(height > 1);
        (height - if self.working() { one } else { 0 }, height - one)
    }

    /// Keep the view inside the text: no higher than one full pane from the
    /// top, so there is never a gap above the first message, and back to
    /// following once it reaches the end or everything fits.
    fn settle(&self, area: Rect) {
        let (Some(at), Some(end)) = (self.view.get(), self.end()) else {
            return;
        };
        let (following, scrolled) = self.room(area.height);
        // Where the lowest line is when the pane shows the first `room` lines.
        let first_page = |room: usize| {
            let mut left = room;
            for row in 0..self.rows.len() {
                let height = self.height(row, area.width);
                if height >= left {
                    return Bottom { row, line: left };
                }
                left -= height;
            }
            end
        };
        // Narrower or wider than before, the row may have fewer lines now.
        let at = Bottom {
            line: at.line.min(self.height(at.row, area.width)),
            ..at
        }
        .max(first_page(scrolled));
        let fits = first_page(following) >= end;
        self.view.set((!fits && at < end).then_some(at));
    }

    /// Text pasted as one piece (bracketed paste), not typed. It goes into
    /// whatever is being typed, line breaks and all, and never acts: a break
    /// in a paste is text, where a typed Enter would send.
    pub fn paste(&mut self, text: &str) {
        let text = crate::render::paste_text(text);
        self.edited();
        self.draft.paste(&text);
    }

    /// The box was changed by hand: it is no longer a message from history,
    /// and the button is no longer what the keys are on.
    fn edited(&mut self) {
        self.hist_at = None;
        self.manage = None;
    }

    /// Up: an older message from history, but only into an empty box or one
    /// already showing history, so Up never throws away what is half-typed.
    fn history_back(&mut self) {
        if self.manage.take().is_some() {
            return;
        }
        if self.history.is_empty() || !(self.draft.is_empty() || self.hist_at.is_some()) {
            return;
        }
        let at = match self.hist_at {
            None => {
                self.hist_stash = self.draft.raw().to_owned();
                self.history.len() - 1
            }
            Some(i) => i.saturating_sub(1),
        };
        self.hist_at = Some(at);
        self.draft.recall(&self.history[at]);
    }

    /// Down: a newer message; past the newest, what was being typed; and from
    /// an empty box, onto the buttons under it.
    fn history_forward(&mut self) {
        match self.hist_at {
            Some(i) if i + 1 < self.history.len() => {
                self.hist_at = Some(i + 1);
                self.draft.recall(&self.history[i + 1]);
            }
            Some(_) => {
                self.hist_at = None;
                self.draft.set(std::mem::take(&mut self.hist_stash));
            }
            None if self.draft.is_empty() => self.manage = self.buttons().first().copied(),
            None => {}
        }
    }

    /// The buttons under the box, from the left.
    fn buttons(&self) -> Vec<Manage> {
        let shells = (self.background > 0).then_some(Manage::Shells);
        shells.into_iter().chain((!self.subagents.is_empty()).then_some(Manage::Agents)).collect()
    }

    fn managing(&self) -> Option<Manage> {
        self.manage.filter(|m| self.buttons().contains(m))
    }

    /// The directory the latest run works in, for the app to look up.
    /// Done, with nothing asked and nothing failed. Only then may forge itself
    /// start the next run: after an interruption it is the person's turn.
    pub fn is_content(&self) -> bool {
        self.ended == Some(StopReason::FinalResponse)
    }

    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// True when the run is over, so nothing is listening on the session's
    /// socket and a message has to start a new run (see `App::say`).
    pub fn over(&self) -> bool {
        self.ended.is_some()
    }

    /// The loop calls this once the session has accepted the message.
    pub fn said(&mut self, text: String) {
        self.draft.clear();
        self.queued.push(text);
    }

    pub(super) fn mode(&self) -> Option<&str> {
        self.mode.as_deref()
    }

    /// Show a mode before the log confirms it, so the key answers at once.
    pub(super) fn show_mode(&mut self, label: &str) {
        self.mode = Some(one_line(label, 12));
    }

    /// Questions the agent asked and stopped on, not yet answered. Only once
    /// the run has ended: until then a message would only be queued, and the
    /// worker is about to exit without reading it.
    pub fn pending_ask(&self) -> Option<(&str, &[forge::tools::ask_user::AskQuestion])> {
        match (&self.ask, self.ended) {
            (Some((id, questions)), Some(StopReason::NeedsInput)) => Some((id, questions)),
            _ => None,
        }
    }

    pub fn has_question(&self) -> bool {
        !self.asking.is_empty()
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
        self.draft.raw()
    }

    pub(super) fn draft(&self) -> &Draft {
        &self.draft
    }

    pub(super) fn draft_mut(&mut self) -> &mut Draft {
        &mut self.draft
    }

    /// The command popup completes into the input, and clears it after a run.
    pub fn set_draft(&mut self, text: String) {
        self.draft.set(text);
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
    /// Everything a click does something to, on this screen.
    pub(super) fn clickable(&self) -> Vec<Rect> {
        let buttons = [self.button.get(), self.tasks_line.get(), self.todo_line.get()];
        let choices = self.choices.borrow();
        let fixed = buttons.into_iter().flatten().chain(choices.iter().map(|b| b.at));
        fixed.chain(self.in_chat()).collect()
    }

    /// Of those, the ones in the chat itself, which a sub-agent's has too.
    pub(super) fn in_chat(&self) -> Vec<Rect> {
        let steps = self.steps.borrow();
        let links = self.links.borrow();
        let links = links.iter().map(|l| l.0);
        self.jump.get().into_iter().chain(links).chain(steps.iter().map(|s| s.0)).collect()
    }

    /// What the link drawn at this cell opens.
    pub(super) fn link_at(&self, at: (u16, u16)) -> Option<String> {
        self.links.borrow().iter().find(|(r, _)| contains(*r, at)).map(|l| l.1.clone())
    }

    /// The step drawn at this cell.
    pub(super) fn step_at(&self, at: (u16, u16)) -> Option<usize> {
        self.steps.borrow().iter().find(|(r, _)| contains(*r, at)).map(|s| s.1)
    }

    /// Show all of a step, or its few lines again. Its own line stays where it
    /// is on the screen, or comes back to the top when it had scrolled away:
    /// what was clicked must not jump, and closing a long output must not leave
    /// you somewhere else in the chat.
    pub(super) fn toggle_step(&mut self, row: usize) {
        let (Some(area), Some(step)) = (self.transcript.get(), self.rows[row].step.as_mut()) else {
            return;
        };
        step.toggle(self.shape.verbose);
        self.heights.borrow_mut().forget(row);
        self.glide.stop();
        let room = self.room(area.height).1;
        let drawn = self.steps.borrow().iter().find(|s| s.1 == row).map_or(0, |s| s.0.y - area.y);
        // Not under the message that stays at the top.
        let y = (drawn as usize).max(STUCK_LINES).min(room.saturating_sub(1));
        let title = 1 + usize::from(blank_above(&self.rows, row, self.shape));
        self.view.set(Some(Bottom { row, line: title }));
        self.scroll(false, room.saturating_sub(1 + y));
    }

    /// A click on one of the open question's buttons.
    pub(super) fn on_click(&mut self, at: (u16, u16)) -> Action {
        let hit = self.choices.borrow().iter().find(|b| contains(b.at, at)).cloned();
        let Some(Button { choice, id, .. }) = hit else {
            if self.tasks_line.get().is_some_and(|line| contains(line, at)) {
                return Action::OpenTasks;
            }
            if self.todo_line.get().is_some_and(|line| contains(line, at)) {
                return Action::OpenTodos;
            }
            return Action::None;
        };
        // A question can close and the next one open between the drawing and
        // the click: the yes is for the one that was on the screen.
        if self.asking.first().is_none_or(|q| q.id != id) {
            return Action::None;
        }
        match choice {
            // With a reason typed, as Enter does. The double-Esc clock is left
            // alone: this was no Esc.
            Choice::Deny if !self.draft.is_shell() && !self.draft.expanded().trim().is_empty() => Action::Deny {
                id,
                reason: self.draft.expanded(),
            },
            Choice::Deny => Action::Answer { id, allow: false, always: false },
            // The pause protects from a click that was meant for what was
            // there before, as it does from an Enter. Unlike Enter, a click on
            // "allow" says yes also with something typed, which stays there.
            _ if !self.can_allow_now() => Action::None,
            Choice::Allow => Action::Answer { id, allow: true, always: false },
            Choice::Always => Action::Answer { id, allow: true, always: true },
        }
    }

    /// A question is open, for the person to answer.
    pub(super) fn is_asking(&self) -> bool {
        !self.asking.is_empty()
    }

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
            if q.asked.is_change() {
                return screen.width >= SIDEBAR_MIN_SCREEN && screen.height >= 14;
            }
            let width = self.dialog_width(screen);
            let left = (width + 6) as u16;
            // Its buttons and border; above it the header and the figures, and
            // below it the input, which grows with what is typed, and the mode.
            let rows = q.asked.lines(width).len() + 3;
            width >= DIALOG_MIN && rows + 4 + input_height(self, left) as usize <= screen.height as usize
        })
    }

    /// Columns for the dialog's text: what the sidebar leaves, without the
    /// border and a column of space on each side.
    fn dialog_width(&self, screen: Size) -> usize {
        let left = screen.width.saturating_sub(self.sidebar_width(screen.width));
        (DIALOG_WIDTH + 4).min(left.saturating_sub(2)).saturating_sub(4) as usize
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
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            _ if self.keys.is(Bind::Quit, &key) => Action::Back,
            // The next mode in the ring. From the mode the log last named; a
            // session whose log names none (an old one) is read as `work`,
            // the default it ran in.
            _ if self.keys.is(Bind::Mode, &key) => {
                let now = self
                    .mode
                    .as_deref()
                    .and_then(PermissionMode::from_label)
                    .unwrap_or_default();
                Action::SetMode {
                    mode: now.next().label().to_owned(),
                }
            }
            // The side panel's keys all carry Alt, so no plain key is a command
            // and the input never has to guess whether a letter is text.
            // Before the box, which has End for itself while it holds text.
            _ if self.keys.is(Bind::Latest, &key) => {
                self.jump_to_latest();
                Action::None
            }
            _ if self.keys.is(Bind::FilePrev, &key) => {
                self.pick_file(-1);
                Action::None
            }
            _ if self.keys.is(Bind::FileNext, &key) => {
                self.pick_file(1);
                Action::None
            }
            _ if self.keys.is(Bind::Wider, &key) => {
                self.resize_sidebar(SIDEBAR_STEP, screen);
                Action::None
            }
            _ if self.keys.is(Bind::Narrower, &key) => {
                self.resize_sidebar(-SIDEBAR_STEP, screen);
                Action::None
            }
            _ if self.keys.is(Bind::HunkPrev, &key) => {
                self.step_hunk(-1);
                Action::None
            }
            _ if self.keys.is(Bind::HunkNext, &key) => {
                self.step_hunk(1);
                Action::None
            }
            // Esc stops things; Ctrl-C leaves (above). Text in the box comes
            // first: while there is any, one Esc does nothing and two quick
            // ones clear it, so a message half typed is never the reason an
            // agent was stopped. With the box empty, from the innermost thing
            // out: an open question is denied (the safe answer, and never
            // delayed), an open diff closes, and otherwise a live run is
            // interrupted. Leaving never stops the session: it keeps running
            // without this screen.
            //
            // The trade-off, said plainly: stopping the agent with text in the
            // box takes three presses, or the cancel key, which always stops.
            _ if self.keys.is(Bind::Interrupt, &key) => {
                let before = self.last_esc.take();
                // Back to the box; the agent is not what was meant.
                if self.managing().is_some() {
                    self.manage = None;
                    return Action::None;
                }
                if !self.draft.is_empty() {
                    if before.is_some_and(|at| at.elapsed() < DOUBLE_ESC) {
                        self.edited();
                        self.draft.clear();
                    } else {
                        self.last_esc = Some(Instant::now());
                    }
                    Action::None
                } else if self.draft.is_shell() {
                    self.draft.clear();
                    Action::None
                } else if let Some(question) = self.asking.first() {
                    Action::Answer {
                        id: question.id.clone(),
                        allow: false,
                        always: false,
                    }
                } else if self.diff_open {
                    self.diff_open = false;
                    Action::None
                } else if self.live() {
                    Action::Cancel
                } else {
                    Action::None
                }
            }
            // Not a plain letter: letters are the reason for a denial, so typing
            // can never allow anything. Held to what Enter is held to: read in
            // full, and not in the instant after it opened. With something typed
            // it does nothing, since that text means to refuse.
            _ if self.keys.is(Bind::Always, &key) => {
                if self.draft.is_empty()
                    && self.asking.first().is_some_and(|q| q.can_remember)
                    && self.fits(screen)
                    && self.can_allow_now()
                {
                    Action::Answer {
                        id: self.asking[0].id.clone(),
                        allow: true,
                        always: true,
                    }
                } else {
                    Action::None
                }
            }
            // A line break in the message, not a send. Alt+Enter works in every
            // terminal; Ctrl+J is the same key as a line feed; Shift+Enter
            // arrives as itself only where the terminal reports it.
            _ if self.keys.is(Bind::Clear, &key) => {
                self.edited();
                self.draft.clear();
                Action::None
            }
            _ if self.keys.is(Bind::Newline, &key) => {
                self.edited();
                self.draft.newline();
                Action::None
            }
            KeyCode::Left | KeyCode::Right if self.managing().is_some() => {
                let buttons = self.buttons();
                let other = if key.code == KeyCode::Left { buttons.first() } else { buttons.last() };
                self.manage = other.copied();
                Action::None
            }
            KeyCode::Enter if self.managing().is_some() => match self.manage.take() {
                Some(Manage::Shells) => Action::OpenTasks,
                _ => Action::OpenSubagents,
            },
            KeyCode::Enter => {
                self.hist_at = None;
                if self.draft.is_shell() {
                    let command = self.draft.expanded().trim().to_owned();
                    return if command.is_empty() { Action::None } else { Action::Shell { command } };
                }
                if !self.draft.expanded().trim().is_empty() {
                    // With a question open, what is typed is the reason for
                    // refusing it.
                    // Labels for pasted blocks are the box's business: what
                    // goes out is the text itself.
                    return match self.asking.first() {
                        Some(question) => Action::Deny {
                            id: question.id.clone(),
                            reason: self.draft.expanded(),
                        },
                        None => Action::Say {
                            text: self.draft.expanded(),
                        },
                    };
                }
                // An empty Enter allows, but only what could be read in full,
                // and not in the instant after it opened.
                if self.fits(screen) && self.can_allow_now() {
                    Action::Answer {
                        id: self.asking[0].id.clone(),
                        allow: true,
                        always: false,
                    }
                } else {
                    Action::None
                }
            }
            KeyCode::Backspace => {
                self.edited();
                self.draft.pop();
                Action::None
            }
            KeyCode::Delete => {
                self.edited();
                self.draft.delete();
                Action::None
            }
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                self.edited();
                // With a question open, it is the start of a reason.
                if c == '!' && self.draft.is_empty() && !self.draft.is_shell() && self.asking.is_empty() {
                    self.draft.enter_shell();
                } else {
                    self.draft.push(c);
                }
                Action::None
            }
            _ if self.keys.is(Bind::Cancel, &key) => Action::Cancel,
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
            // The box has the cursor keys first. What it does not use (an empty
            // box, or Up on its first row) falls through to the arms below.
            // `on_move` changes the draft from inside a guard: Rust allows it
            // because the `match` looks at `key`, not at `self`.
            _ if self.draft.on_move(&key) => Action::None,
            // Up and Down are then history, as in a shell, and then the button
            // under the box. The transcript scrolls with the page keys, the
            // wheel, and Home and End while the box is empty.
            KeyCode::Up if self.asking.is_empty() => {
                self.history_back();
                Action::None
            }
            KeyCode::Down if self.asking.is_empty() => {
                self.history_forward();
                Action::None
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                self.glide.stop();
                // A pane less one line, so the line read last stays in sight.
                // The lines under the message kept at the top were not read.
                let room = self.transcript.get().map_or(0, |a| self.room(a.height).1);
                let read = room.saturating_sub(1 + self.stuck.get()).max(1);
                self.scroll(key.code == KeyCode::PageUp, read);
                Action::None
            }
            KeyCode::Home => {
                self.glide.stop();
                self.view.set(Some(Bottom { row: 0, line: 0 }));
                if let Some(area) = self.transcript.get() {
                    self.settle(area);
                }
                Action::None
            }
            KeyCode::End => {
                self.jump_to_latest();
                Action::None
            }
            _ => Action::None,
        }
    }
}

/// How long a fresh result takes to settle from bright into its colour.
const SETTLE: Duration = Duration::from_millis(1500);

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
pub(super) const OUT_LINES: usize = 6;

/// The raised ground of a command's output block (the design's surface-container).
pub(super) const OUT_BG: Color = Color::Rgb(0x1c, 0x18, 0x15);

/// A command's output without the `exit code N` line the tool puts first, cut
/// to its last `OUT_LINES` lines, and how many came before them. Blank edges
/// are dropped: a command that prints nothing has no block.
/// NAIVE: only a finished command, whole. A running one shows no output until
/// it ends; streaming it needs the deltas the log does not carry yet.
pub(super) fn command_tail(output: &str) -> (Vec<String>, usize) {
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
pub(super) fn output_line(prefix: &str, text: &str, width: usize) -> Line<'static> {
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

/// The ordinary text colour, for the dot of a step that is neither news.
const WHITE: Color = Color::Rgb(0xe8, 0xe0, 0xd4);

/// Tools that read or ask and change nothing. Matched at the end, as a tool
/// from a server has the server's name in front. NAIVE: a list kept by hand, so
/// a new reading tool is green until it is added; the log does not say which
/// calls were read-only.
fn only_looks(tool: &str) -> bool {
    const LOOKING: [&str; 13] = [
        "read_file",
        "grep",
        "find_files",
        "list_directory",
        "load_skill",
        "todo_write",
        "ask_user",
        "ask_manager",
        "browser_snapshot",
        "browser_take_screenshot",
        "browser_wait_for",
        "browser_console_messages",
        "browser_network_requests",
    ];
    LOOKING.iter().any(|name| tool.ends_with(name))
}

/// The tool-name column. `list_directory` is 14, so it runs past; the rest line up.
const NAME_WIDTH: usize = 12;

/// A tool call as one line of columns, after the design (watching session):
///
/// ```text
/// ├─ ● grep        session_table                        4 matches
/// ╰─ ● read_file   src/render.rs                       212 lines
/// ```
///
/// The tree glyph shows which calls came from one message. The dot says how the
/// call went: green for one that did something, white for one that only looked,
/// red for any that failed. It starts bright and settles into its colour. While
/// the call runs it is white, and `blink` makes it go on and off. What came back
/// is right-aligned, so results line up in a column.
fn tool_line(row: &Row, last: bool, width: usize) -> Line<'static> {
    let looked = row.call.as_ref().is_some_and(|c| only_looks(&c.tool));
    let color = match row.mark {
        Mark::Done(false) => RED,
        Mark::Done(true) if !looked => GREEN,
        _ => WHITE,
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
    let glyph = if last { "╰─ " } else { "├─ " };
    let name = format!("{tool:<NAME_WIDTH$} ");
    let right = row.tail.as_str();
    let left_used = glyph.chars().count() + 2 + name.chars().count();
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
    let mut spans = vec![
        Span::styled(glyph, Style::new().fg(FAINT)),
        Span::styled("● ", Style::new().fg(color)),
        Span::styled(name, Style::new().fg(name_color)),
        Span::styled(shown, Style::new().fg(target_color)),
    ];
    if !row.tail.is_empty() {
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(
            row.tail.clone(),
            Style::new().fg(if failed { RED } else { DIM }),
        ));
    }
    Line::from(spans)
}

/// Character chunks, not words, and by `char` count, not display width.
/// NAIVE: a double-width character (CJK, emoji) overruns its row by a cell.
/// A width-aware wrap (the `unicode-width` crate) replaces this.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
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

pub(super) fn wrap_all(text: &str, width: usize) -> Vec<String> {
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
    (one_line(&steps(args), 120), false)
}

/// A browser batch in a few words: `type "Galio", press_key Enter, snapshot`.
fn steps(args: &Value) -> String {
    let steps = args.get("steps").and_then(Value::as_array);
    let words = steps.into_iter().flatten().filter_map(|step| {
        let tool = step.get("tool")?.as_str()?;
        let tool = tool.rsplit("browser_").next().unwrap_or(tool);
        let with = |key: &str| step.get("args")?.get(key)?.as_str();
        Some(match (with("text"), with("key").or(with("url"))) {
            (Some(text), _) => format!("{tool} \"{text}\""),
            (None, Some(value)) => format!("{tool} {value}"),
            (None, None) => tool.to_owned(),
        })
    });
    words.collect::<Vec<_>>().join(", ")
}

/// The name of a shell command's row among those of the calls.
fn shell_row(task: &str) -> String {
    format!("shell:{task}")
}

/// What to show of a session that is opened: from the run that holds the last
/// message. Runs that forge started after it, because a task ended, belong to it.
fn keep_latest_message(batch: &mut Vec<Event>) {
    let said = batch.iter().rposition(|e| matches!(e.payload, EventPayload::UserMessage { .. }));
    let is_start = |e: &Event| matches!(e.payload, EventPayload::RunStart { .. });
    match said.and_then(|at| batch[..at].iter().rposition(is_start)) {
        Some(start) => drop(batch.drain(..start)),
        None => keep_latest_run(batch),
    }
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

/// The `height` screen lines that end at `bottom`, built from there upwards so
/// a long log costs the same as a short one. Each comes with its row and which
/// of the row's lines it is.
fn tail(
    rows: &[Row],
    bottom: Bottom,
    width: usize,
    height: usize,
    shape: Shape,
) -> Vec<(usize, usize, Line<'static>)> {
    let mut out = Vec::new();
    for i in (0..=bottom.row).rev() {
        let mut lines = row_lines(rows, i, width, shape);
        if i == bottom.row {
            lines.truncate(bottom.line);
        }
        out.extend(lines.into_iter().enumerate().rev().map(|(n, line)| (i, n, line)));
        if out.len() >= height {
            break;
        }
    }
    out.truncate(height);
    out.reverse();
    out
}

/// One row as screen lines, top to bottom, with the blank line above it where
/// messages are spaced. Nobody's name is printed: what you said is a filled
/// block, what the agent did is plain text, tool calls are dim one-liners.
/// The only place that decides how tall a row is: scrolling counts these same
/// lines, so it cannot disagree with what is drawn.
fn row_lines(rows: &[Row], i: usize, width: usize, shape: Shape) -> Vec<Line<'static>> {
    let row = &rows[i];
    if !shape.shows(row) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if blank_above(rows, i, shape) {
        out.push(Line::raw(""));
    }
    if row.mark != Mark::None {
        // The last call of a run of calls closes the tree.
        let next = rows[i + 1..].iter().find(|r| shape.shows(r));
        let last = next.is_none_or(|next| next.mark == Mark::None);
        let title = tool_line(row, last, width);
        let prefix = if last { "   " } else { "│  " };
        let block = row.step.as_ref().map(|s| s.block(&title, prefix, width, shape.verbose));
        out.push(title);
        out.extend(block.unwrap_or_default());
        return out;
    }
    // The agent's words: markdown, drawn by its own module.
    if row.tone == Tone::Agent {
        out.extend(markdown::lines(&row.block, &row.text, width));
        return out;
    }
    let you = row.tone == Tone::You;
    let room = if you { width.saturating_sub(2) } else { width }.max(1);
    // Whether a piece starts inside a `code` span depends on the ones before.
    let mut in_code = false;
    for (n, piece) in wrap(&row.text, room).into_iter().enumerate() {
        out.push(if you {
            let fill = Style::new().bg(ME_BG);
            let (mut spans, shown) = inline_spans(&piece, &mut in_code, fill);
            // Padded to the full width so the block reads as a block.
            let pad = room.saturating_sub(shown);
            spans.insert(
                0,
                Span::styled(if n == 0 { "› " } else { "  " }, fill.fg(BLUE)),
            );
            spans.push(Span::styled(" ".repeat(pad), fill));
            Line::from(spans)
        } else {
            Line::from(Span::styled(piece, tone_style(row.tone)))
        });
    }
    out
}

/// Whether the row has a blank line above it. A run of calls is one block: the
/// blank goes above its first. Otherwise above the first line of a message,
/// never inside one. Notes and errors are asides and stay close to what they
/// are about.
fn blank_above(rows: &[Row], i: usize, shape: Shape) -> bool {
    let row = &rows[i];
    let above = rows[..i].iter().rev().find(|r| shape.shows(r));
    shape.spaced
        && above.is_some_and(|above| {
            if row.mark == Mark::None {
                row.begins && matches!(row.tone, Tone::You | Tone::Agent)
            } else {
                above.mark == Mark::None
            }
        })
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
        let marker = if on { "▸ " } else { "  " };
        // With a recorded site the header is git's: `@@ -41,6 +41,7 @@`, and
        // each row gets the line number it has before and after the edit.
        // Without one (an older log, a pending edit, write_file) it is the
        // plain title and no numbers.
        let title = match &hunk.site {
            Some(site) => {
                let before = site.before.len() as u64;
                let count = |kinds: &[Kind]| {
                    hunk.lines
                        .iter()
                        .filter(|l| kinds.contains(&l.kind))
                        .count() as u64
                        + before
                        + site.after.len() as u64
                };
                let start = site.line.saturating_sub(before).max(1);
                format!(
                    "{marker}@@ -{start},{} +{start},{} @@ edit {} of {}",
                    count(&[Kind::Same, Kind::Del]),
                    count(&[Kind::Same, Kind::Add]),
                    i + 1,
                    hunks.len()
                )
            }
            None => format!(
                "{marker}@@ {} {} of {} @@",
                one_line(&hunk.title, 60),
                i + 1,
                hunks.len()
            ),
        };
        rows.push(Line::from(Span::styled(title, head_style)));
        // Two number columns when the position is known, none when not.
        let numbered = hunk.site.is_some();
        let gutter = if numbered { 10 } else { 0 };
        let mut push = |old: Option<u64>, new: Option<u64>, sign: char, kind: Kind, text: &str| {
            let (fg, bg) = match kind {
                Kind::Add => (GREEN, Some(ADD_BG)),
                Kind::Del => (RED, Some(DEL_BG)),
                Kind::Same => (DIM, None),
            };
            let style = |st: Style| match bg {
                Some(bg) => st.bg(bg),
                None => st,
            };
            // Text from a model is untrusted on a screen that interprets
            // escapes: the same filter as everywhere else.
            let text: String = one_line(&text.replace('\t', "    "), 4000)
                .chars()
                .take(width.saturating_sub(3 + gutter))
                .collect();
            let pad = width
                .saturating_sub(3 + gutter)
                .saturating_sub(text.chars().count());
            let num = |n: Option<u64>| n.map_or("    ".to_owned(), |n| format!("{n:>4}"));
            let mut spans = Vec::new();
            if numbered {
                spans.push(Span::styled(
                    format!("{} {} ", num(old), num(new)),
                    style(Style::new().fg(FAINT).add_modifier(dim)),
                ));
            }
            spans.push(Span::styled(
                format!(" {sign} {text}{}", " ".repeat(pad)),
                style(Style::new().fg(fg)).add_modifier(dim),
            ));
            rows.push(Line::from(spans));
        };
        let site = hunk.site.as_ref();
        let first = site.map_or(0, |s| s.line.saturating_sub(s.before.len() as u64));
        // The counters hold the last number used, so they start one short.
        let (mut old_n, mut new_n) = (first.saturating_sub(1), first.saturating_sub(1));
        let number = |old: &mut u64, new: &mut u64, kind: Kind| match kind {
            Kind::Same => {
                *old += 1;
                *new += 1;
                (Some(*old), Some(*new))
            }
            Kind::Del => {
                *old += 1;
                (Some(*old), None)
            }
            Kind::Add => {
                *new += 1;
                (None, Some(*new))
            }
        };
        for text in site.map_or(&[][..], |s| &s.before[..]) {
            let (o, n) = number(&mut old_n, &mut new_n, Kind::Same);
            push(o, n, ' ', Kind::Same, text);
        }
        for line in &hunk.lines {
            let sign = match line.kind {
                Kind::Add => '+',
                Kind::Del => '-',
                Kind::Same => ' ',
            };
            let (o, n) = number(&mut old_n, &mut new_n, line.kind);
            push(o, n, sign, line.kind, &line.text);
        }
        for text in site.map_or(&[][..], |s| &s.after[..]) {
            let (o, n) = number(&mut old_n, &mut new_n, Kind::Same);
            push(o, n, ' ', Kind::Same, text);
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

/// Whether the session is still doing something (drives the animation).
pub(super) fn is_working(watch: &Watch) -> bool {
    watch.working()
}

pub(super) fn kmg(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

/// How long the newest message has been worked on, `8s` or `2m 5s`, from the
/// log's own timestamps: once the run is over it stops at its last event instead
/// of growing while you look at it. Waiting for an answer counts as well.
fn elapsed(watch: &Watch) -> Option<String> {
    let first: jiff::Timestamp = watch.first_ts.as_deref()?.parse().ok()?;
    let end = match watch.ended {
        Some(_) => watch.last_ts.as_deref()?.parse().ok()?,
        None => jiff::Timestamp::now(),
    };
    let secs = (end.as_second() - first.as_second()).max(0);
    Some(match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, s) => format!("{h}h {m}m {s}s"),
    })
}

/// How the last run ended, in words.
fn ended_words(reason: StopReason) -> &'static str {
    match reason {
        StopReason::FinalResponse => "done",
        StopReason::Cancelled => "stopped",
        StopReason::MaxTurns => "stopped: turn limit reached",
        StopReason::MaxToolCalls => "stopped: tool call limit reached",
        StopReason::TimeLimit => "stopped: time limit reached",
        StopReason::BudgetExhausted => "stopped: budget used up",
        StopReason::PolicyBlocked => "stopped: blocked by a rule",
        StopReason::NeedsInput => "waiting for an answer",
        StopReason::Error => "ended with an error",
    }
}

/// The state words and their colour, for the header and the sidebar.
fn status(watch: &Watch) -> (String, Color) {
    match (watch.ended, watch.state) {
        (Some(StopReason::NeedsInput), _) if watch.pending_ask().is_some() => ("waiting for your answer".to_owned(), RED),
        (Some(reason), _) => {
            let color = match reason {
                StopReason::FinalResponse => GREEN,
                StopReason::Error => RED,
                _ => DIM,
            };
            (ended_words(reason).to_owned(), color)
        }
        (None, Some(SessionState::Interrupted)) => {
            ("interrupted: nothing is running it".to_owned(), AMBER)
        }
        (None, Some(SessionState::WaitingApproval)) => ("waiting for you".to_owned(), RED),
        (None, Some(state)) => (state.label().to_owned(), AMBER),
        (None, None) => (String::new(), Color::Reset),
    }
}

/// The sidebar's width with nothing open and no resize: what the start
/// screen uses, so the panel does not jump when a run begins.
pub(super) fn resting_sidebar(total: u16, delta: i16) -> u16 {
    if total < SIDEBAR_MIN_SCREEN {
        return 0;
    }
    let auto = (i32::from(total) * 3 / 10).max(i32::from(SIDEBAR_FLOOR));
    (auto + i32::from(delta)).clamp(i32::from(SIDEBAR_MIN), i32::from(total) * 6 / 10) as u16
}

/// The offset after pressing a resize key on the start screen: the same rule
/// as `Watch::resize_sidebar`, which stores the width actually reached.
pub(super) fn resized_sidebar(total: u16, delta: i16, columns: i16) -> i16 {
    let now = i32::from(resting_sidebar(total, delta));
    if now == 0 {
        return delta;
    }
    let to = (now + i32::from(columns)).clamp(i32::from(SIDEBAR_MIN), i32::from(total) * 6 / 10);
    let auto = (i32::from(total) * 3 / 10).max(i32::from(SIDEBAR_FLOOR));
    (to - auto) as i16
}

impl Watch {
    /// The width with no offset: a share of the screen, with a floor.
    fn auto_sidebar(&self, total: u16) -> i32 {
        let share = if self.view_open() {
            i32::from(total) * 5 / 12
        } else {
            i32::from(total) * 3 / 10
        };
        share.max(i32::from(SIDEBAR_FLOOR))
    }

    pub(super) fn sidebar_width(&self, total: u16) -> u16 {
        if total < SIDEBAR_MIN_SCREEN {
            return 0;
        }
        let moved = self.auto_sidebar(total) + i32::from(self.side_delta);
        moved.clamp(i32::from(SIDEBAR_MIN), i32::from(total) * 6 / 10) as u16
    }

    /// Move the sidebar by `columns` (positive widens). The offset is stored
    /// as what was actually reached, so pressing at a limit banks nothing and
    /// the next press the other way moves it at once.
    fn resize_sidebar(&mut self, columns: i16, screen: Size) {
        if self.sidebar_width(screen.width) == 0 {
            return;
        }
        let now = i32::from(self.sidebar_width(screen.width)) + i32::from(columns);
        let to = now.clamp(i32::from(SIDEBAR_MIN), i32::from(screen.width) * 6 / 10);
        self.side_delta = (to - self.auto_sidebar(screen.width)) as i16;
    }
}

/// What a frame needs besides the session: the load, how the notice should
/// look, and the animation clock.
pub struct Look {
    pub level: Level,
    pub tick: u64,
}

impl Watch {
    /// A run is in progress: something there is to interrupt.
    fn live(&self) -> bool {
        self.ended.is_none() && matches!(self.state, Some(SessionState::Running))
    }

    /// The agent is working and nothing is waiting on a person: the cue to
    /// animate. Not while a question is open (it is waiting, not working) or
    /// once the run has ended.
    fn working(&self) -> bool {
        self.ended.is_none()
            && self.asking.is_empty()
            && matches!(self.state, Some(SessionState::Running))
    }
}

/// The transcript: the newest rows anchored to the bottom of `inner`, with the
/// "working" cue on the last line while the agent is. Also what the sub-agents
/// screen draws for the sub-agent it is showing.
pub(super) fn draw_transcript(frame: &mut Frame, inner: Rect, watch: &Watch, tick: u64) {
    watch.transcript.set(Some(inner));
    // The pane may have changed size, or a question opened, since the scroll.
    watch.settle(inner);
    let view = watch.view.get();
    // The last line is kept for the "working" cue, or for the button while
    // scrolled back, so neither ever covers a row.
    let working = watch.working() && view.is_none() && inner.height > 1;
    let (following, scrolled) = watch.room(inner.height);
    let room = if view.is_some() { scrolled } else { following };
    let lines = view.or_else(|| watch.end()).map_or_else(Vec::new, |at| {
        tail(&watch.rows, at, inner.width as usize, room, watch.shape)
    });
    let places: Vec<(usize, usize)> = lines.iter().map(|l| (l.0, l.1)).collect();
    let mut lines: Vec<Line> = lines.into_iter().map(|l| l.2).collect();
    if working {
        let mut cue = vec![Span::styled(
            format!("{} ", orbit(tick)),
            Style::new().fg(GREEN),
        )];
        cue.extend(shimmer("working", tick));
        if let Some(time) = elapsed(watch) {
            cue.push(Span::styled(format!(" {time}"), Style::new().fg(DIM)));
        }
        lines.push(Line::from(cue));
    }
    // Anchored to the bottom, next to the input box, like a chat: a short
    // transcript fills from the bottom up instead of hugging the header.
    if view.is_some() && inner.height > 1 {
        lines.push(Line::raw(""));
    }
    let blank = (inner.height as usize).saturating_sub(lines.len());
    lines.splice(0..0, std::iter::repeat_n(Line::raw(""), blank));
    frame.render_widget(Paragraph::new(lines), inner);
    if watch.working() {
        blink(frame, inner, watch, tick, blank, &places);
    }
    let stuck = if watch.shape.verbose && view.is_some() {
        draw_stuck(frame, inner, watch, &places)
    } else {
        0
    };
    watch.stuck.set(stuck);
    *watch.steps.borrow_mut() = step_places(watch, inner, blank, stuck, &places);
    *watch.links.borrow_mut() = link_places(watch, inner, blank, stuck, &places);
    watch.jump.set(None);
    if view.is_some() && inner.height > 1 {
        draw_jump(frame, inner, watch);
    }
    draw_bar(frame, inner, watch);
}

/// The scroll bar: a thin line in the column of space right of the chat, as long
/// as the part that shows and only there when there is more than that.
fn draw_bar(frame: &mut Frame, inner: Rect, watch: &Watch) {
    let lines = |rows: usize| (0..rows).map(|row| watch.height(row, inner.width)).sum::<usize>();
    let total = lines(watch.rows.len());
    let (following, scrolled) = watch.room(inner.height);
    let (room, above) = match watch.view.get() {
        None => (following, total.saturating_sub(following)),
        Some(at) => (scrolled, (lines(at.row) + at.line).saturating_sub(scrolled)),
    };
    let track = Rect { x: inner.x + inner.width, width: 1, ..inner }.intersection(frame.area());
    let bar = Bar::new(track, total, room, above);
    watch.bar.set(bar);
    if let Some(bar) = bar {
        let color = if watch.held.is_some() { AMBER } else { FAINT };
        for y in bar.at..bar.at + bar.len {
            frame.buffer_mut()[(track.x, track.y + y as u16)].set_symbol("┃").set_fg(color);
        }
    }
}

/// A blinking dot is on.
pub(super) fn is_lit(tick: u64) -> bool {
    (tick / 6).is_multiple_of(2)
}

/// The dots of the calls that are running go on and off, about once a second.
/// Painted over the drawn rows, so that a row's lines do not depend on the time.
/// Only while the agent works: waiting for an answer, or cut off, is not running.
fn blink(
    frame: &mut Frame,
    inner: Rect,
    watch: &Watch,
    tick: u64,
    blank: usize,
    places: &[(usize, usize)],
) {
    if is_lit(tick) {
        return;
    }
    for (n, &(row, line)) in places.iter().enumerate() {
        let title = line == usize::from(blank_above(&watch.rows, row, watch.shape));
        if title && watch.rows[row].mark == Mark::Running {
            // After the tree, which is three cells.
            let dot = Rect { x: inner.x + 3, y: inner.y + (blank + n) as u16, width: 1, height: 1 };
            frame.render_widget(Clear, dot.intersection(inner));
        }
    }
}

/// The most lines of a message kept at the top.
const STUCK_LINES: usize = 2;

/// While scrolled back in verbose mode, the message that the steps on screen
/// belong to stays at the top, over the first lines. Returns how many it took.
/// It is the last message that starts above the screen, so it is the newest one
/// until you scroll past that. When the next message comes up to it, it makes
/// room, and with its own first line on screen it is not needed.
fn draw_stuck(frame: &mut Frame, inner: Rect, watch: &Watch, places: &[(usize, usize)]) -> usize {
    let rows = &watch.rows;
    let starts = |row: usize| rows[row].tone == Tone::You && rows[row].begins;
    let first = |row: usize| usize::from(blank_above(rows, row, watch.shape));
    let Some(&(top, line)) = places.first() else {
        return 0;
    };
    // The first message that starts on screen, and how far down.
    let next = places.iter().position(|&(row, n)| starts(row) && n == first(row));
    let above = (0..=top).rev().find(|&row| starts(row) && (row < top || line > first(row)));
    let Some(from) = above else {
        return 0;
    };
    let message = (from..rows.len()).take_while(|&r| r == from || (rows[r].tone == Tone::You && !rows[r].begins));
    let mut lines: Vec<Line> = message
        // No more than can be shown, and one to know whether there is more.
        .take(STUCK_LINES + 1)
        .flat_map(|row| row_lines(rows, row, inner.width as usize, watch.shape).into_iter().skip(first(row)))
        .collect();
    let whole = lines.len();
    lines.truncate(STUCK_LINES.min(next.unwrap_or(STUCK_LINES)).min(inner.height as usize / 4));
    let taken = lines.len();
    if taken == 0 {
        return 0;
    }
    let area = Rect { height: taken as u16, ..inner };
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines), area);
    if whole > taken && inner.width > 1 {
        let corner = (inner.x + inner.width - 1, inner.y + taken as u16 - 1);
        frame.buffer_mut()[corner].set_symbol("…");
    }
    taken
}

/// Where each step is on the screen, its line and its block as one.
fn step_places(
    watch: &Watch,
    inner: Rect,
    blank: usize,
    stuck: usize,
    places: &[(usize, usize)],
) -> Vec<(Rect, usize)> {
    let mut out: Vec<(Rect, usize)> = Vec::new();
    for (n, &(row, line)) in places.iter().enumerate().skip(stuck) {
        // The blank line above the step is not part of it.
        if watch.rows[row].step.is_none() || (line == 0 && blank_above(&watch.rows, row, watch.shape)) {
            continue;
        }
        match out.last_mut() {
            Some((area, last)) if *last == row => area.height += 1,
            _ => out.push((Rect { y: inner.y + (blank + n) as u16, height: 1, ..inner }, row)),
        }
    }
    out
}

/// Where the links in the agent's words are.
fn link_places(
    watch: &Watch,
    inner: Rect,
    blank: usize,
    stuck: usize,
    places: &[(usize, usize)],
) -> Vec<(Rect, String)> {
    let mut out = Vec::new();
    let lines = places.iter().enumerate().skip(stuck);
    let lines: Vec<(usize, (usize, usize))> = lines.map(|(n, &at)| (n, at)).collect();
    for part in lines.chunk_by(|a, b| a.1.0 == b.1.0) {
        let index = part[0].1.0;
        let row = &watch.rows[index];
        if row.tone != Tone::Agent || row.mark != Mark::None {
            continue;
        }
        let links = markdown::links(&row.block, &row.text, inner.width as usize);
        let above = usize::from(blank_above(&watch.rows, index, watch.shape));
        for &(n, (_, line)) in part {
            for link in line.checked_sub(above).and_then(|line| links.get(line)).into_iter().flatten() {
                let at = Rect { x: inner.x + link.from, y: inner.y + (blank + n) as u16, width: link.to - link.from, height: 1 };
                out.push((at, link.target.clone()));
            }
        }
    }
    out
}

/// The "jump to latest" button, on the pane's last line while scrolled back.
/// Its place is kept for the click, as the sub-agents button's is.
fn draw_jump(frame: &mut Frame, inner: Rect, watch: &Watch) {
    let full = format!(" ↓ Jump to latest · {} ", watch.keys.label(Bind::Latest));
    let Some(label) = [full, " ↓ Latest ".to_owned()]
        .into_iter()
        .find(|l| l.chars().count() <= inner.width as usize)
    else {
        return;
    };
    let width = label.chars().count() as u16;
    let rect = Rect {
        x: inner.x + (inner.width - width) / 2,
        y: inner.y + inner.height - 1,
        width,
        height: 1,
    };
    let style = Style::new().fg(AMBER).bg(RAISED).add_modifier(Modifier::BOLD);
    frame.render_widget(Paragraph::new(Span::styled(label, style)), rect);
    watch.jump.set(Some(rect));
}

/// The sub-agents button's words, once the agent has started helpers.
fn subagent_label(watch: &Watch) -> Option<String> {
    if watch.subagents.is_empty() {
        return None;
    }
    let running = watch.subagents.iter().filter(|s| s.ok.is_none()).count();
    Some(format!(
        " ◇ {} sub-agent{}{} ▸ ",
        watch.subagents.len(),
        if watch.subagents.len() == 1 { "" } else { "s" },
        if running > 0 {
            format!(" · {running} working")
        } else {
            String::new()
        }
    ))
}

/// The button that counts the commands in the background.
fn shells_label(watch: &Watch) -> String {
    format!(" ● {} shell{} ▸ ", watch.background, if watch.background == 1 { "" } else { "s" })
}

/// What is going on beside the chat, at the left end of the mode row: a button
/// for each, and which key gets there. Their places are kept for a click (a
/// mouse event has only a position).
fn draw_buttons(frame: &mut Frame, row: Rect, buttons: &[(Manage, String)], hint: &'static str, watch: &Watch) {
    let mut x = row.x;
    for (what, label) in buttons {
        let rect = Rect { x, width: Span::raw(label).width() as u16, height: 1, ..row };
        x = rect.right() + 1;
        // Selected: reversed, so it is plain that Enter will open it.
        let style = if watch.managing() == Some(*what) {
            Style::new().fg(Color::Rgb(0x14, 0x11, 0x0f)).bg(AMBER)
        } else {
            Style::new().fg(if *what == Manage::Shells { BLUE } else { AMBER }).bg(RAISED)
        };
        let button = Span::styled(label.clone(), style.add_modifier(Modifier::BOLD));
        frame.render_widget(Paragraph::new(button), rect);
        match what {
            Manage::Shells => watch.tasks_line.set(Some(rect)),
            Manage::Agents => watch.button.set(Some(rect)),
        }
    }
    let rest = Rect { x, width: row.right().saturating_sub(x), height: 1, ..row };
    frame.render_widget(Paragraph::new(Span::styled(hint, Style::new().fg(DIM))), rest);
}

pub fn draw(
    frame: &mut Frame,
    area: Rect,
    watch: &Watch,
    look: &Look,
    popup: Option<(&[&Command], usize)>,
    ask: Option<&super::ask::Form>,
) {
    let [header, main] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    draw_header(frame, header, watch, look.level, look.tick);
    // A screen too narrow for the sidebar would lose every figure in it, so
    // they go on one line under the header instead.
    let compact = watch.sidebar_width(main.width) == 0 && main.height >= 8;
    let main = if compact {
        let [strip, rest] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(main);
        frame.render_widget(
            Paragraph::new(metrics_line(watch, strip.width)),
            strip,
        );
        rest
    } else {
        main
    };
    let side_w = watch.sidebar_width(main.width);
    let [left, side] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(side_w)]).areas(main);
    watch.pane.set(left);

    // The agent's questions sit under the input box, in the rows between it
    // and the mode line: no frame, and the same height on every tab. They
    // never take more than three fifths of the column.
    let ask_rows = ask.map_or(0, |form| {
        form.height(left.width.saturating_sub(2) as usize)
            .min(left.height * 3 / 5)
    });
    // Without the panel, or with a diff in the list's place, one line of it.
    // A question covers this place.
    let beside = side_w > 0 && !watch.view_open();
    let todo_rows = !beside && left.height >= 12 && watch.asking.is_empty() && todos::is_open(&watch.todos.items);
    let [body, todo_area, input, ask_area, mode_row] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(u16::from(todo_rows)),
        Constraint::Length(input_height(watch, left.width)),
        Constraint::Length(ask_rows),
        Constraint::Length(1),
    ])
    .areas(left);
    draw_input(frame, input, watch);
    watch.todo_line.set(None);
    if todo_rows {
        let line = Rect { x: left.x + 1, width: left.width.saturating_sub(2), ..todo_area };
        todos::draw_line(frame, line, &watch.todo_list(), watch.lit(look.tick));
        // The list of commands is drawn over it.
        watch.todo_line.set(popup.is_none().then_some(line));
    }
    if let Some(form) = ask {
        let inner = Rect {
            x: ask_area.x + 1,
            width: ask_area.width.saturating_sub(2),
            ..ask_area
        };
        let (lines, focus) = form.lines(inner.width as usize);
        // Short of room, keep the focused row on screen.
        let skip = (focus + 1).saturating_sub(inner.height as usize);
        frame.render_widget(
            Paragraph::new(lines.into_iter().skip(skip).collect::<Vec<_>>()),
            inner,
        );
    }
    let label = watch.mode().unwrap_or(crate::DEFAULT_MODE);
    let mut buttons: Vec<(Manage, String)> = watch
        .buttons()
        .into_iter()
        .filter_map(|what| match what {
            Manage::Shells => Some((what, shells_label(watch))),
            Manage::Agents => Some((what, subagent_label(watch)?)),
        })
        .collect();
    let (full, short) = if watch.draft.is_shell() {
        (shell_line(), shell_line_short())
    } else {
        (mode_line(label), mode_line_with(label, false))
    };
    let mut hint = match watch.managing() {
        _ if buttons.is_empty() => "",
        None => "↓ to manage",
        Some(_) if buttons.len() > 1 => "← → · Enter to open",
        Some(_) => "Enter to open",
    };
    // The mode is at the right end, the buttons take the left. Short of room,
    // the mode's sentence gives way first, then the hint, then a button.
    let fits = |buttons: &[(Manage, String)], hint: &str, mode: &Line| {
        let taken: usize = buttons.iter().map(|(_, text)| Span::raw(text).width() + 1).sum();
        taken + Span::raw(hint).width() + 1 + mode.width() <= usize::from(mode_row.width)
    };
    let line = if buttons.is_empty() || fits(&buttons, hint, &full) { full } else { short };
    if !fits(&buttons, hint, &line) {
        hint = "";
    }
    while !buttons.is_empty() && !fits(&buttons, hint, &line) {
        buttons.pop();
    }
    watch.button.set(None);
    watch.tasks_line.set(None);
    draw_buttons(frame, mode_row, &buttons, hint, watch);
    frame.render_widget(Paragraph::new(line).alignment(Alignment::Right), mode_row);
    // A column of space each side, as the design has it.
    let inner = Rect {
        x: body.x + 1,
        y: body.y,
        width: body.width.saturating_sub(2),
        height: body.height,
    };
    watch.choices.borrow_mut().clear();
    // With a question open the transcript ends above its dialog, not under it:
    // the newest rows are at the bottom now, exactly where the dialog goes.
    let dialog = watch.asking.first().map(|question| {
        let (lines, places) = dialog_lines(frame.area().as_size(), watch, question);
        let rect = dialog_rect(left, input, &lines);
        // The list of commands is drawn over the dialog, so there is nothing
        // to click under it.
        if popup.is_none() {
            *watch.choices.borrow_mut() = place_buttons(rect, lines.len(), &places, &question.id);
        }
        (rect, lines)
    });
    let inner = match &dialog {
        Some((rect, _)) => Rect {
            height: inner.height.min(rect.y.saturating_sub(inner.y)),
            ..inner
        },
        None => inner,
    };
    draw_transcript(frame, inner, watch, look.tick);
    if side_w > 0 {
        draw_sidebar(frame, side, watch, look.tick);
    }
    if let Some((rect, lines)) = dialog {
        draw_dialog(frame, rect, lines, watch.asking.len());
    }
    if let Some((found, selected)) = popup {
        commands::draw_popup(frame, left, input, found, selected);
    }
}

/// The sidebar's figures on one line, for a screen without a sidebar: the model,
/// the context in use and what it has cost (the load is in the footer). Cut at the
/// right edge rather than wrapped, so it is always exactly one row.
fn metrics_line(watch: &Watch, width: u16) -> Line<'static> {
    let model = watch.model.as_ref().map(|model| match &watch.effort {
        Some(effort) => format!("{model} {effort}"),
        None => model.clone(),
    });
    figures_line(
        model.as_deref(),
        &context(watch),
        &money(watch.cost, watch.unpriced),
        width,
    )
}

/// The same line from plain values, so the start screen (no session yet) draws
/// exactly what a running one does.
pub(super) fn figures_line(
    model: Option<&str>,
    context: &str,
    cost: &str,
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
    let line = Line::from(spans);
    // Keep to the width: the cost goes, never half of a figure.
    if line.width() <= width as usize { line } else { Line::from(line.spans[..line.spans.len().min(5)].to_vec()) }
}

/// "12.0k/128.0k" when the window is known, "12.0k" when only the tokens are.
fn context(watch: &Watch) -> String {
    let used = watch.tokens.map_or("--".to_owned(), kmg);
    match watch.window {
        Some(window) => format!("{used}/{}", kmg(window)),
        None => used,
    }
}

pub(super) fn draw_sidebar(frame: &mut Frame, area: Rect, watch: &Watch, tick: u64) {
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
    let width = inner.width as usize;
    // Rows of figures, as in the Stitch mock. The model is first here (not in the header)
    // and the machine's load is in the footer, so it is not repeated.
    //
    // Row 1: what it has done. What it is doing (working, done, waiting for
    // you, and for how long) is on the input box, where you act on it.
    let done = vec![
        Span::styled(watch.calls.to_string(), hi),
        Span::styled(" calls · ", dim),
        Span::styled(watch.asked.to_string(), hi),
        Span::styled(" asked · ", dim),
        Span::styled(watch.denied.to_string(), hi),
        Span::styled(" denied", dim),
    ];
    let mut stats = Vec::new();
    // The model first: what everything below was spent on. It can change
    // mid-session with /model, which is why it is read from the log.
    if let Some(model) = watch.model.as_ref().filter(|m| !m.is_empty()) {
        stats.push(Line::from(vec![
            Span::styled("◆ ", Style::new().fg(AMBER)),
            Span::styled(one_line(model, width.saturating_sub(10)), hi),
            Span::styled(watch.effort.as_ref().map_or(String::new(), |e| format!(" {e}")), dim),
        ]));
    }
    stats.push(Line::from(done));
    // Row 2: how full the context is, with a thin bar that takes the rest of
    // the row and the share it stands for on its right.
    let used = watch.tokens.map_or("--".to_owned(), kmg);
    let mut ctx = vec![Span::styled("ctx ", dim), Span::styled(used, hi)];
    if let Some(window) = watch.window {
        ctx.push(Span::styled(format!("/{}  ", kmg(window)), dim));
        // Before the first reply nothing is measured: an empty track, not 0%.
        let tokens = watch.tokens.unwrap_or(0);
        let pct = watch.tokens.map_or(String::new(), |t| {
            format!(" {}%", (t as f64 * 100.0 / window as f64).round() as u64)
        });
        let cells = width
            .saturating_sub(spans_width(&ctx) + pct.chars().count())
            .max(4);
        ctx.extend(ctx_bar(tokens, window, cells));
        ctx.push(Span::styled(pct, dim));
    }
    stats.push(Line::from(ctx));
    // Row 3: what the session has used and what it cost (the mock has no cost;
    // it is kept). Cost counts only the responses that had a published price,
    // and says so when some did not.
    let used = vec![
        Span::styled("in ", dim),
        Span::styled(kmg(watch.total_in), hi),
        Span::styled(" · cache ", dim),
        Span::styled(kmg(watch.total_cached), hi),
        Span::styled(" · out ", dim),
        Span::styled(kmg(watch.total_out), hi),
    ];
    let cost = vec![
        Span::styled("cost ", dim),
        Span::styled(money(watch.cost, watch.unpriced), hi),
    ];
    // The whole spend and its price share a row; the split is under it. The
    // total adds every response's input and output, so the prompt counts again
    // each turn: it only grows, unlike `ctx` above.
    let total = vec![
        Span::styled("◈ ", Style::new().fg(BLUE)),
        Span::styled(kmg(watch.total_in + watch.total_out), hi),
        Span::styled(" tokens", dim),
    ];
    if spans_width(&total) + spans_width(&cost) + 2 <= width {
        stats.push(spread(total, cost, width, Style::new()));
    } else {
        stats.push(Line::from(total));
        stats.push(Line::from(cost));
    }
    stats.push(Line::from(used));

    let files = watch.changes.files();
    let pending = watch.view().and_then(|v| match v {
        View::Preview(path, hunk) => Some((path.to_owned(), hunk.counts())),
        View::File(_) => None,
    });
    let listed = files.len().min(6) + usize::from(pending.is_some());
    // The header, the rows, and a rule under the section, as in the mock.
    let files_h = 2 + listed.max(1) as u16;
    let [stats_area, files_area, diff_area] = Layout::vertical([
        Constraint::Length(stats.len() as u16 + 1),
        Constraint::Length(files_h),
        Constraint::Min(0),
    ])
    .areas(inner);
    let rule = |area: Rect| Rect {
        y: area.bottom().saturating_sub(1),
        height: 1,
        ..area
    };
    let rule_line = Line::styled("─".repeat(width), Style::new().fg(FAINT));
    frame.render_widget(Paragraph::new(stats), stats_area);
    frame.render_widget(Paragraph::new(rule_line.clone()), rule(stats_area));

    let faint = |text: &'static str| vec![Span::styled(text, Style::new().fg(FAINT))];
    let keys = if files.is_empty() || watch.view_open() { "" } else { "Alt+↑↓ diff" };
    let mut rows = vec![spread(faint("FILES CHANGED"), faint(keys), width, Style::new())];
    if files.is_empty() && pending.is_none() {
        rows.push(Line::from(Span::styled("none yet", Style::new().fg(FAINT))));
    }
    let first = (watch.sel_file + 1)
        .saturating_sub(6)
        .min(files.len().saturating_sub(6));
    for (i, file) in files.iter().enumerate().skip(first).take(6) {
        let (a, d) = file.counts();
        let on = watch.diff_open && i == watch.sel_file && pending.is_none();
        // The picked row is a raised band across the whole width.
        let band = if on {
            Style::new().bg(ME_BG)
        } else {
            Style::new()
        };
        let counts = format!("+{a} −{d}");
        let name: String = one_line(&file.path, 200)
            .chars()
            .take(width.saturating_sub(counts.chars().count() + 4))
            .collect();
        rows.push(spread(
            vec![Span::styled(
                format!("{}{name}", if on { "▸ " } else { "  " }),
                if on { band.fg(AMBER) } else { band },
            )],
            vec![Span::styled(counts, band.fg(GREEN))],
            width,
            band,
        ));
    }
    if let Some((path, (a, d))) = &pending {
        let band = Style::new().bg(ME_BG).fg(AMBER);
        let counts = format!("+{a} −{d} pending");
        let name: String = one_line(path, 100)
            .chars()
            .take(width.saturating_sub(counts.chars().count() + 4))
            .collect();
        rows.push(spread(
            vec![Span::styled(format!("▸ {name}"), band)],
            vec![Span::styled(counts, band)],
            width,
            band,
        ));
    }
    frame.render_widget(Paragraph::new(rows), files_area);
    // The diff pane draws its own top edge; do not stack two rules.
    if !(watch.view().is_some() && diff_area.height >= 4) {
        frame.render_widget(Paragraph::new(rule_line), rule(files_area));
    }

    // One pane, two views. A diff being read, or an edit waiting for a yes,
    // takes it; otherwise it shows the task list, if the model has made one.
    if let Some(view) = watch.view()
        && diff_area.height >= 4
    {
        draw_diff(frame, diff_area, watch, &view);
    } else if !watch.todos.items.is_empty() && !watch.view_open() && diff_area.height >= 3 {
        let head = todos::draw(frame, diff_area, &watch.todo_list(), watch.lit(tick));
        watch.todo_line.set(Some(head));
    }
}

/// A thin bar `cells` wide for `used` of `window` tokens, in half-cell steps
/// (`━` whole, `╸` half), the track dimmer behind it. Amber, and red from
/// where compaction starts (`compaction::threshold`, not the full window), so red
/// means "the next reply may be summarised". A window is only known when
/// compaction is on, which is why the bar only exists then. Anything used
/// shows at least half a cell, so a small start is not invisible.
fn ctx_bar(used: u64, window: u64, cells: usize) -> Vec<Span<'static>> {
    let share = if window == 0 {
        0.0
    } else {
        (used as f64 / window as f64).clamp(0.0, 1.0)
    };
    let color = if window > 0 && used >= threshold(window) {
        RED
    } else {
        AMBER
    };
    bar(share, cells, color)
}

/// `share`, from 0 to 1, of a thin bar in `color`.
pub(super) fn bar(share: f64, cells: usize, color: Color) -> Vec<Span<'static>> {
    let mut halves = (share * cells as f64 * 2.0).round() as usize;
    if share > 0.0 {
        halves = halves.max(1);
    }
    let halves = halves.min(cells * 2);
    let (whole, half) = (halves / 2, halves % 2);
    let track = cells - whole - half;
    vec![
        Span::styled("━".repeat(whole), Style::new().fg(color)),
        Span::styled(if half == 1 { "╸" } else { "" }, Style::new().fg(color)),
        Span::styled("━".repeat(track), Style::new().fg(FAINT)),
    ]
}

/// How many cells these spans take.
fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

/// `left` at the left edge and `right` at the right, the gap between filled
/// with `fill` so a background runs the whole row.
fn spread(
    left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
    fill: Style,
) -> Line<'static> {
    let gap = width.saturating_sub(spans_width(&left) + spans_width(&right));
    let mut spans = left;
    spans.push(Span::styled(" ".repeat(gap), fill));
    spans.extend(right);
    Line::from(spans)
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

/// Where the session stands, as one short line on the top edge of the input box,
/// next to where you answer it: `● done · 2m 5s`. Nothing while the agent works:
/// the "working" line has the time then.
fn status_line(watch: &Watch) -> Line<'static> {
    if watch.working() {
        return Line::default();
    }
    let (state, color) = status(watch);
    let mut spans = vec![Span::raw(" "), Span::styled("● ", Style::new().fg(color)), Span::styled(state, Style::new().fg(if watch.ended.is_some() { DIM } else { WHITE }))];
    if watch.ended.is_some()
        && let Some(time) = elapsed(watch)
    {
        spans.push(Span::styled(format!(" · {time}"), Style::new().fg(DIM)));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// The most rows of message the box grows to; past it the box shows the end.
const INPUT_MAX_ROWS: usize = 8;

/// The box's height: its two border rows and the rows of what is typed.
fn input_height(watch: &Watch, width: u16) -> u16 {
    // Inside the border, after the two-cell prompt.
    let text_width = (width as usize).saturating_sub(4);
    watch.draft.height(text_width, INPUT_MAX_ROWS) as u16 + 2
}

/// Each mode has its own colour, so the state of the permission layer can be
/// read from across the room: plan (looks only) is blue, work (asks first) is
/// the brand amber, auto (asks only before destroying something) is violet, and
/// bypass (asks nothing) is red, because it is the one to notice. An unknown
/// label, `full` in an old log say, gets the dim ink.
pub(super) fn mode_color(label: &str) -> Color {
    match label {
        "plan" => BLUE,
        "work" => AMBER,
        "auto" => Color::Rgb(0xb4, 0x8e, 0xd9),
        "bypass" => RED,
        _ => DIM,
    }
}

fn mode_about(label: &str) -> &'static str {
    match label {
        "plan" => "reads only, changes nothing",
        "work" => "asks, unless you allowed it",
        "auto" => "asks before what cannot be undone",
        "bypass" => "asks nothing",
        _ => "",
    }
}

/// The widest of the sentences, in cells. Each is padded to it, so the mode
/// row does not change width (and the bar does not move) when the mode does.
const ABOUT_WIDTH: usize = 38;

/// The row under the input box: `▌ plan  reads only, changes nothing`, drawn at
/// the right end. The key that changes it is in `/keybindings`, not here.
pub(super) fn mode_line(label: &str) -> Line<'static> {
    mode_line_with(label, true)
}

/// The mode row, with or without the sentence saying what the mode allows.
/// The button on the same row is worth more than the sentence when the row is
/// short, so the sentence is what gives way.
pub(super) fn mode_line_short(label: &str) -> Line<'static> {
    mode_line_with(label, false)
}

fn mode_line_with(label: &str, about: bool) -> Line<'static> {
    let color = mode_color(label);
    let mut spans = vec![
        Span::styled("▌", Style::new().fg(color)),
        Span::styled(
            format!(" {label}"),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        ),
    ];
    if about {
        spans.push(Span::styled(
            format!("  {:<ABOUT_WIDTH$}", mode_about(label)),
            Style::new().fg(DIM),
        ));
    }
    Line::from(spans)
}

/// What stands before the text in the box: `!` while it is a shell command.
pub(super) fn prompt_sign(draft: &Draft, surface: Style) -> Span<'static> {
    if draft.is_shell() {
        Span::styled("! ", surface.fg(SHELL).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("› ", surface.fg(AMBER))
    }
}

/// The row under the box in shell mode, in the place of the permission mode,
/// which has no say over what the person runs.
pub(super) fn shell_line() -> Line<'static> {
    let mut line = shell_line_short();
    line.push_span(Span::styled("  Enter runs it · Esc leaves", Style::new().fg(DIM)));
    line
}

pub(super) fn shell_line_short() -> Line<'static> {
    Line::from(Span::styled("! shell mode", Style::new().fg(SHELL).add_modifier(Modifier::BOLD)))
}

/// The input box's text, right of its two-cell prompt.
pub(super) fn text_area(inner: Rect) -> Rect {
    Rect {
        x: inner.x + 2,
        width: inner.width.saturating_sub(2),
        ..inner
    }
}

fn draw_input(frame: &mut Frame, area: Rect, watch: &Watch) {
    // The raised surface of the mock (#1c1815): the box is a filled block, not
    // only an outline.
    let surface = Style::new().bg(RAISED);
    let block = |title: Line<'static>| {
        Block::bordered()
            .title(title)
            .style(surface)
            .border_style(Style::new().fg(if watch.draft.is_shell() {
                SHELL
            } else {
                mode_color(watch.mode().unwrap_or(crate::DEFAULT_MODE))
            }))
    };
    let hint = if watch.draft.is_shell() {
        "run a command yourself"
    } else if watch.has_question() {
        "type a reason to deny with it"
    } else {
        match (watch.ended, watch.state) {
            (Some(StopReason::NeedsInput), _) if watch.pending_ask().is_some() => "pick an answer below, or write one here",
            (Some(_), _) | (None, Some(SessionState::Interrupted)) => "what next?",
            _ => "message the agent while it works",
        }
    };
    // Status sits on the top edge at the right, clear of the typing.
    let block = block(status_line(watch).right_aligned());
    let inner = block.inner(area);
    let mut lines = watch.draft.lines(
        (inner.width as usize).saturating_sub(2),
        INPUT_MAX_ROWS,
        surface,
        prompt_sign(&watch.draft, surface),
    );
    if watch.draft.is_empty()
        && let Some(first) = lines.first_mut()
    {
        first
            .spans
            .push(Span::styled(format!(" {hint}"), Style::new().fg(FAINT)));
    }
    watch.draft.drawn_in(text_area(inner));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_header(frame: &mut Frame, area: Rect, watch: &Watch, level: Level, tick: u64) {
    let dim = Style::new().fg(DIM);
    // Spark shows the state at a glance, before any words.
    let mood = if !watch.asking.is_empty() || watch.ended == Some(StopReason::NeedsInput) {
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
    // One row. Who on the left; on the right, a stack that ends at the edge:
    // queued, then a notice, then where the agent works. Where it works is
    // last, so it is always the item at the corner. The spend and the mode
    // are in the sidebar now.
    let fence = || Span::styled("  │ ", Style::new().fg(FAINT));
    let left = |name: bool, id: bool| {
        let mut spans = vec![
            Span::styled(spark(mood), Style::new().fg(GLOW)),
            Span::styled("forge", Style::new().fg(AMBER).add_modifier(Modifier::BOLD)),
        ];
        if name {
            // A notice is the more urgent thing in this row ("is running", an error),
            // so the name gives way to it.
            let most = if watch.notice.is_some() { 12 } else { 28 };
            spans.push(Span::raw(format!("  {}", one_line(watch.name().unwrap_or("untitled"), most))));
        }
        if id {
            spans.push(Span::styled(format!("  {}", one_line(&watch.id, 40)), dim));
        }
        Line::from(spans)
    };
    // And the id, then the name, goes before any of a notice is cut.
    let wanted = watch.notice.as_ref().map_or(0, |notice| one_line(notice, 120).chars().count() + 4);
    let place = watch.place.as_ref().map_or(0, |place| {
        let branch = place.branch.as_ref().map_or(0, |b| one_line(b, 30).chars().count() + 6);
        branch + 4 + one_line(&place.dir, 200).chars().count().min(60)
    });
    let fits = |line: &Line| wanted == 0 || line.width() + 3 + place + wanted <= area.width as usize;
    let ways = [left(true, true), left(true, false)];
    let left = ways.into_iter().find(fits).unwrap_or_else(|| left(false, false));
    let mut room = (area.width as usize).saturating_sub(left.width() + 3);
    let mut stack: Vec<Vec<Span>> = Vec::new();
    // Where the agent works. Kept even when tight: the directory is cut
    // before the segment is dropped. Absent only when /config turned it off.
    if let Some(place) = &watch.place {
        let mut ws = Vec::new();
        if let Some(branch) = &place.branch {
            ws.push(Span::styled("git ", Style::new().fg(BLUE)));
            ws.push(Span::raw(one_line(branch, 30)));
            ws.push(Span::raw("  "));
        }
        ws.push(Span::styled("pwd ", dim));
        let used = Line::from(ws.clone()).width();
        ws.push(Span::raw(tail_chars(
            &one_line(&place.dir, 200),
            room.saturating_sub(used).clamp(8, 60),
        )));
        room = room.saturating_sub(Line::from(ws.clone()).width());
        stack.push(ws);
    }
    // A notice is how an error reaches you: cut to fit, never lost.
    if let Some(notice) = &watch.notice {
        let space = room.saturating_sub(4);
        if space >= 8 {
            let text: String = one_line(notice, 120).chars().take(space).collect();
            room = room.saturating_sub(text.chars().count() + 4);
            stack.push(vec![Span::styled(text, Style::new().fg(level.color()))]);
        }
    }
    if !watch.queued.is_empty() {
        let text = format!("{} queued", watch.queued.len());
        if room >= text.len() + 4 {
            stack.push(vec![Span::styled(text, Style::new().fg(BLUE))]);
        }
    }
    // Pushed nearest-the-corner first, shown farthest first.
    let mut right = Vec::new();
    for (n, segment) in stack.into_iter().rev().enumerate() {
        if n > 0 {
            right.push(fence());
        }
        right.extend(segment);
    }
    // The same margin as on the start screen.
    right.push(Span::raw(" "));
    frame.render_widget(Paragraph::new(left), area);
    frame.render_widget(
        Paragraph::new(Line::from(right)).alignment(Alignment::Right),
        area,
    );
}

/// The approval, as a pop-up sitting just above the input it is answered in.
/// The question's text, as the dialog shows it. Its own function because `draw`
/// needs the dialog's height before drawing it, to end the transcript above it.
///
/// The last line holds the buttons; the second value says which, and where on
/// that line.
fn dialog_lines(
    screen: Size,
    watch: &Watch,
    question: &Question,
) -> (Vec<Line<'static>>, Vec<(Choice, u16, u16)>) {
    let fits = watch.fits(screen);
    let mut lines = if fits {
        question.asked.lines(watch.dialog_width(screen))
    } else {
        vec![
            // Short on purpose: a sentence that is cut by the box would hide
            // the one fact that matters.
            Line::raw("Too big for this screen: it can only be denied."),
            Line::raw(format!("Read it with: forge attach {}", one_line(&watch.id, 40))),
            Line::default(),
        ]
    };
    let key = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    let mut choices = Line::default();
    let mut places = Vec::new();
    // The key and the word are one button.
    let mut button = |choice, chord: &str, color, word: &str| {
        let from = choices.width();
        choices.push_span(Span::styled(format!(" {chord} "), key.fg(color)));
        choices.push_span(Span::styled(format!(" {word} "), Style::new().bg(BUTTON)));
        places.push((choice, from as u16, (choices.width() - from) as u16));
        choices.push_span(Span::raw("  "));
    };
    // With text typed, Enter denies with it and Esc is about the text.
    let typed = !watch.draft.expanded().trim().is_empty();
    if fits {
        button(Choice::Allow, if typed { "Click" } else { "Enter" }, GREEN, "allow");
        if question.can_remember {
            button(Choice::Always, &watch.keys.label(Bind::Always), GREEN, "always");
        }
    }
    button(Choice::Deny, if typed { "Enter" } else { "Esc" }, RED, "deny");
    lines.push(choices);
    (lines, places)
}

/// Where the buttons of `dialog_lines` are on the screen: on the last row in
/// the box, if the box has room for it.
fn place_buttons(
    dialog: Rect,
    lines: usize,
    places: &[(Choice, u16, u16)],
    id: &str,
) -> Vec<Button> {
    if (dialog.height as usize) < lines + 2 {
        return Vec::new();
    }
    // Inside the border and the column of space beside it.
    let row = Rect {
        x: dialog.x + 2,
        y: dialog.y + dialog.height - 2,
        width: dialog.width.saturating_sub(4),
        height: 1,
    };
    let button = |&(choice, from, width): &(Choice, u16, u16)| Button {
        choice,
        id: id.to_owned(),
        at: Rect { x: row.x + from, width, ..row }.intersection(row),
    };
    places.iter().map(button).filter(|b| b.at.width > 0).collect()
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

fn draw_dialog(frame: &mut Frame, dialog: Rect, lines: Vec<Line<'static>>, waiting: usize) {
    let title = if waiting > 1 {
        format!(" Permission · 1 of {waiting} ")
    } else {
        " Permission ".to_owned()
    };
    frame.render_widget(Clear, dialog);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_style(Style::new().fg(AMBER))
                .title(title)
                .title_bottom(Line::styled(" or type why not, then Enter ", Style::new().fg(DIM)).right_aligned())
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
            name: Default::default(),
            follower: Follower::new("/nonexistent".into()),
            first_poll: false,
            rows: Vec::new(),
            view: std::cell::Cell::new(None),
            draft: Draft::default(),
            queued: Vec::new(),
            asking: Vec::new(),
            ask: None,
            ended: None,
            changes: Changes::default(),
            diff_open: false,
            sel_file: 0,
            shape: Shape::default(),
            steps: Default::default(),
            links: Default::default(),
            pane: Default::default(),
            stuck: Default::default(),
            glide: Default::default(),
            heights: Default::default(),
            bar: Default::default(),
            held: None,
            side_delta: 0,
            sel_hunk: 0,
            diff_scroll: 0,
            todos: Default::default(),
            todo_line: Default::default(),
            runs: HashMap::new(),
            started: Default::default(),
            background: 0,
            run_calls: HashMap::new(),
            call_rows: HashMap::new(),
            calls: 0,
            asked: 0,
            denied: 0,
            model: None,
            effort: None,
            mode: None,
            last_esc: None,
            keys: Keymap::default(),
            subagents: Vec::new(),
            history: Vec::new(),
            hist_at: None,
            hist_stash: String::new(),
            manage: None,
            button: std::cell::Cell::new(None),
            tasks_line: Default::default(),
            moved: Default::default(),
            transcript: std::cell::Cell::new(None),
            jump: std::cell::Cell::new(None),
            choices: Default::default(),
            cwd: None,
            place: None,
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

    impl Watch {
        /// A notch of the wheel with its glide at an end.
        fn scroll_wheel(&mut self, up: bool) {
            self.scroll(up, 3);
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
            can_remember: false,
            covers: None,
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
                        level: Level::Info,
                        tick: 0,
                    },
                    None,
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
                allow: true,
                always: false
            }
        );
        assert_eq!(
            w.on_key(press(KeyCode::Esc), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: false,
                always: false
            }
        );
    }

    #[test]
    fn always_has_its_own_key_and_only_where_it_is_offered() {
        let always = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
        let ask = |can_remember| {
            let mut w = watch();
            w.apply(&EventPayload::ApprovalRequired {
                id: "c1".into(),
                tool: "bash".into(),
                args: json!({"command": "make"}),
                reason: "r".into(),
                can_remember,
                covers: None,
            });
            w
        };
        let mut w = ask(true);
        assert_eq!(w.on_key(always, BIG), Action::None, "not in the first instant");
        aged(&mut w);
        assert!(screen(&w, 100, 30).contains("Ctrl+Y  always "));
        assert_eq!(
            w.on_key(always, BIG),
            Action::Answer {
                id: "c1".into(),
                allow: true,
                always: true
            }
        );
        // What is typed is a reason to refuse, so it cannot also be a yes.
        w.on_key(press(KeyCode::Char('n')), BIG);
        assert_eq!(w.on_key(always, BIG), Action::None);

        let mut w = ask(false);
        aged(&mut w);
        assert!(!screen(&w, 100, 30).contains("always"));
        assert_eq!(w.on_key(always, BIG), Action::None);
    }

    #[test]
    fn a_batch_names_its_steps() {
        let args = json!({"steps": [
            {"tool": "browser_type", "args": {"target": "e1", "text": "Galio", "risk": "low"}},
            {"tool": "browser_press_key", "args": {"key": "Enter", "risk": "low"}},
            {"tool": "browser_snapshot", "args": {}},
        ]});
        assert_eq!(target(&args), "type \"Galio\", press_key Enter, snapshot");
        assert_eq!(target(&json!({"steps": "x"})), "");
    }

    #[test]
    fn a_yes_that_covers_a_website_says_so_and_offers_no_always() {
        let mut w = watch();
        w.apply(&EventPayload::ApprovalRequired {
            id: "c1".into(),
            tool: "t".into(),
            args: json!({}),
            reason: "open https://a.example".into(),
            can_remember: false,
            covers: Some("open, click and type on https://a.example".into()),
        });
        aged(&mut w);
        let shown = screen(&w, 100, 30);
        assert!(
            shown.contains("Covers this session: open, click and type on")
                && shown.contains(" https://a.example "),
            "{shown}"
        );
        assert!(!shown.to_lowercase().contains("always"), "{shown}");
    }

    /// Beside the sidebar the box is narrower than its text used to be, and the
    /// input grows upwards over it: both hid words that Enter still allowed.
    #[test]
    fn what_can_be_allowed_can_be_read_to_its_last_word() {
        for (width, height) in [(80, 24), (100, 30), (160, 40)] {
            for rows in 1..40 {
                let mut w = watch();
                let command = format!("{} last{}", "x".repeat(90), "\ny".repeat(rows));
                require(&mut w, "c1", json!({"command": format!("{command} end")}));
                type_text(&mut w, &"why ".repeat(60));
                let shown = screen(&w, width, height);
                let readable = shown.contains("last") && shown.contains("y end") && shown.contains("  deny");
                let can_allow = shown.contains("Click  allow");
                assert_eq!(can_allow, w.fits(Size { width, height }), "{rows}\n{shown}");
                assert!(readable || !can_allow, "{width}x{height}, {rows} rows\n{shown}");
                assert!(rows > 3 || can_allow, "{width}x{height}, {rows} rows\n{shown}");
            }
        }
    }

    #[test]
    fn a_risk_is_shown_whole_however_long_the_step_is() {
        let mut w = watch();
        let button = "Pay now and start your plan";
        w.apply(&EventPayload::ApprovalRequired {
            id: "c1".into(),
            tool: "mcp__browser__browser_click".into(),
            args: json!({"target": "e2", "risk": "high"}),
            reason: format!(
                "click button \"{button}\" on https://shop.example. Risk: may spend money; \
                 the agent says: starts a paid yearly plan for the user"
            ),
            can_remember: false,
            covers: None,
        });
        aged(&mut w);
        let shown = screen(&w, 100, 30);
        println!("{shown}");
        assert!(shown.contains("Risk     May spend money"), "{shown}");
        assert!(shown.contains("for the user”"), "{shown}");
        assert!(shown.contains("Pay now and start") && shown.contains("│ https://shop.example "), "{shown}");
    }

    /// The middle of the button that holds `word`, as drawn on `BIG`.
    fn middle(w: &Watch, word: &str) -> (u16, u16) {
        let shown = screen(w, BIG.width, BIG.height);
        let (y, line) = shown
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains("Esc  deny"))
            .unwrap_or_else(|| panic!("{shown}"));
        let at = line.find(word).unwrap_or_else(|| panic!("no {word}: {shown}"));
        (line[..at].chars().count() as u16 + 1, y as u16)
    }

    #[test]
    fn the_buttons_of_a_question_do_what_their_keys_do() {
        let answer = |allow, always| Action::Answer { id: "c1".into(), allow, always };
        let mut w = watch();
        w.apply(&EventPayload::ApprovalRequired {
            id: "c1".into(),
            tool: "bash".into(),
            args: json!({"command": "make"}),
            reason: "r".into(),
            can_remember: true,
            covers: None,
        });
        let (allow, always) = (middle(&w, "allow"), middle(&w, "always"));
        let deny = middle(&w, "deny");
        // The first instant protects from a click meant for what was there.
        assert_eq!(w.on_click(allow), Action::None);
        assert_eq!(w.on_click(always), Action::None);
        assert_eq!(w.on_click(deny), answer(false, false));
        aged(&mut w);
        assert_eq!(w.on_click(allow), answer(true, false));
        assert_eq!(w.on_click(middle(&w, "Enter")), answer(true, false), "the key's name too");
        assert_eq!(w.on_click(always), answer(true, true));
        assert_eq!(w.on_click((allow.0, allow.1 - 1)), Action::None, "the row above");
        assert_eq!(w.on_click((allow.0 + 5, allow.1)), Action::None, "between two");

        // What is typed is the reason, as with Enter.
        w.paste("use make test");
        assert_eq!(
            w.on_click(deny),
            Action::Deny { id: "c1".into(), reason: "use make test".into() }
        );

        // The next question is not answered by a click on this one's buttons.
        require(&mut w, "c2", json!({"command": "rm x"}));
        w.answered("c1");
        aged(&mut w);
        assert_eq!(w.on_click(allow), Action::None);
        w.answered("c2");
        screen(&w, BIG.width, BIG.height);
        assert!(w.clickable().is_empty());
    }

    #[test]
    fn a_question_that_cannot_be_read_has_no_button_to_allow_it() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "x\n".repeat(200)}));
        aged(&mut w);
        screen(&w, BIG.width, BIG.height);
        let choices: Vec<_> = w.choices.borrow().iter().map(|b| b.choice).collect();
        assert_eq!(choices, [Choice::Deny]);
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
                allow: false,
                always: false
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
                allow: false,
                always: false
            }
        );
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("can only be denied"), "{shown}");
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
    fn esc_interrupts_a_live_run_and_ctrl_c_leaves() {
        let mut w = watch();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        // `q` is a letter, not a way out.
        assert_eq!(w.on_key(press(KeyCode::Char('q')), BIG), Action::None);
        w.draft.clear();
        // Nothing running (no state yet, finished, or ended): Esc has nothing to stop.
        assert_eq!(w.on_key(press(KeyCode::Esc), BIG), Action::None);
        w.state = Some(SessionState::Completed);
        assert_eq!(w.on_key(press(KeyCode::Esc), BIG), Action::None);
        // Running: Esc interrupts. It does not leave.
        w.state = Some(SessionState::Running);
        assert_eq!(w.on_key(press(KeyCode::Esc), BIG), Action::Cancel);
        w.ended = Some(StopReason::Cancelled);
        assert_eq!(w.on_key(press(KeyCode::Esc), BIG), Action::None);
        w.ended = None;
        // Ctrl-C leaves, whatever is going on; F4 is still an interrupt.
        assert_eq!(w.on_key(ctrl_c, BIG), Action::Back);
        assert_eq!(w.on_key(press(KeyCode::F(4)), BIG), Action::Cancel);
    }

    #[test]
    fn esc_goes_inward_first_deny_a_question_then_close_the_diff_then_interrupt() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        require(&mut w, "c1", json!({"command": "ls"}));
        // The question wins over interrupting: denying is the safe answer, and
        // the run carries on, told no.
        assert!(matches!(
            w.on_key(press(KeyCode::Esc), SCREEN),
            Action::Answer { allow: false, .. }
        ));
        w.answered("c1");
        w.diff_open = true;
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::None);
        assert!(!w.diff_open, "closed, and the run was not stopped by it");
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::Cancel);
    }

    #[test]
    fn with_text_typed_esc_never_stops_the_agent_and_two_clear_the_box() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        type_text(&mut w, "steer left");
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::None);
        assert_eq!(w.draft, "steer left", "one does nothing");
        // Two far apart are two single ones.
        w.last_esc = Instant::now().checked_sub(Duration::from_secs(2));
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::None);
        assert_eq!(w.draft, "steer left");
        // Two quick ones clear it, and stop nothing either.
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::None);
        assert!(w.draft.is_empty());
        // Now the box is empty, so Esc is for the agent.
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::Cancel);
        // That one is not the first half of a pair.
        type_text(&mut w, "again");
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::None);
        assert_eq!(w.draft, "again");
        // An open question is not denied by it either, and the buttons say so.
        require(&mut w, "c1", json!({"command": "ls"}));
        w.last_esc = None;
        assert_eq!(w.on_key(press(KeyCode::Esc), SCREEN), Action::None);
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("Click  allow") && shown.contains("Enter  deny"), "{shown}");
    }

    /// A session with long and short output, a failure and a to-do list.
    fn steps() -> Watch {
        let mut w = watch();
        w.push(Tone::You, "the older question");
        w.push(Tone::Agent, "the older answer");
        w.push(Tone::You, "fix the build\nand then\nrun every test");
        let mut step = |id: &str, tool: &str, args: Value, out: Result<String, String>| {
            w.apply(&EventPayload::ToolCall { id: id.into(), tool: tool.into(), args });
            w.apply(&EventPayload::ToolResult {
                id: id.into(),
                ok: out.is_ok(),
                output: out.clone().ok(),
                error: out.err(),
                duration_ms: 1,
                truncated: false,
                site: None,
                pictures: vec![],
            });
        };
        let many = |word: &str| (1..=40).map(|i| format!("{word} {i}")).collect::<Vec<_>>().join("\n");
        step("a", "todo_write", json!({"items": []}), Ok("the list".into()));
        step("b", "read_file", json!({"path": "src/main.rs", "offset": 3}), Ok(many("source")));
        step("c", "bash", json!({"command": "cd web\nnpm ci\nnpm run build\nnpm test"}), Ok(format!("exit code 0\n{}", many("log"))));
        step("d", "bash", json!({"command": "false"}), Err("exit code 1\nbroken pipe".into()));
        w
    }

    #[test]
    fn a_step_shows_a_few_lines_of_its_output_and_verbose_mode_all_of_it() {
        let mut w = steps();
        let shown = screen(&w, 100, 60);
        assert_eq!(w.clickable().len(), 3);
        for part in [
            "offset: 3", "source 6", "… 34 more lines · click",
            "$ cd web", "npm run build", "… 34 earlier lines · click", "log 40", "exit code 1", "broken pipe",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(!shown.contains("source 7") && !shown.contains("log 34 "), "{shown}");
        assert!(!shown.contains("todo_write"), "{shown}");
        // Said by the block, so not a second time, nor a command that is whole
        // on its own line.
        assert!(!shown.contains("failed:") && shown.matches("false").count() == 1, "{shown}");

        w.shape.verbose = true;
        let all = screen(&w, 100, 140);
        for part in ["todo_write", "cleared", "source 40", "npm test", "log 1 ", "log 40", "broken pipe"] {
            assert!(all.contains(part), "{part}: {all}");
        }
        assert!(!all.contains("click to"), "{all}");
        // A click makes one short, and it stays so in either mode.
        let y = all.lines().position(|l| l.contains("● read_file")).unwrap() as u16;
        w.toggle_step(w.step_at((10, y)).unwrap());
        let one = screen(&w, 100, 140);
        assert!(one.contains("34 more lines") && one.contains("log 1 "), "{one}");
        w.shape.verbose = false;
        assert!(screen(&w, 100, 140).contains("34 more lines"));
    }

    #[test]
    fn an_edit_a_list_and_questions_are_shown_for_reading_and_not_as_json() {
        let mut w = watch();
        w.shape.verbose = true;
        let call = |w: &mut Watch, id: &str, tool: &str, args: Value| {
            w.apply(&EventPayload::ToolCall { id: id.into(), tool: tool.into(), args });
        };
        call(&mut w, "a", "edit_file", json!({"path": "a.py", "old_text": "def f():\n  return 1", "new_text": "def f():\n  return 2"}));
        call(&mut w, "b", "todo_write", json!({"items": [
            {"id": "1", "content": "read it", "status": "completed"},
            {"id": "2", "content": "change it", "status": "in_progress", "check": "make test"},
        ]}));
        let option = |label: &str| json!({"label": label, "description": "why"});
        call(&mut w, "c", "ask_user", json!({"questions": [
            {"header": "Scope", "question": "Both pages?", "options": [option("Yes"), option("No")]},
        ]}));
        call(&mut w, "d", "bash", json!({"command": "make test"}));
        // Not what the tool takes: as it came, so that nothing is hidden.
        call(&mut w, "e", "edit_file", json!({"path": "a.py", "old_text": "x", "new_text": "y", "more": 7}));
        let shown = screen(&w, 100, 60);
        println!("{shown}");
        for part in [
            "  def f():", "-   return 1", "+   return 2", "1 of 2 done", "● read it", "check: make test",
            "1 question", "? Both pages?", "· Yes: why", "more: 7", "old_text: x",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(!shown.contains('{') && !shown.contains("$ make test"), "{shown}");

        // A result that only repeats the form is left out; an error is not.
        let result = |w: &mut Watch, id: &str, ok: bool, text: &str| {
            w.apply(&EventPayload::ToolResult {
                id: id.into(), ok, output: ok.then(|| text.into()), error: (!ok).then(|| text.into()),
                duration_ms: 1, truncated: false, site: None, pictures: vec![],
            });
        };
        result(&mut w, "b", true, "[x] 1: read it");
        result(&mut w, "a", false, "old_text was not found");
        let shown = screen(&w, 100, 60);
        assert!(!shown.contains("[x]") && shown.contains("old_text was not found"), "{shown}");
    }

    #[test]
    fn the_words_say_who_waits_for_whom() {
        let mut w = watch();
        w.shape.verbose = true;
        w.apply(&EventPayload::ToolCall { id: "c1".into(), tool: "bash".into(), args: json!({"command": "make"}) });
        assert!(screen(&w, 100, 30).contains("still running"));
        require(&mut w, "c1", json!({"command": "make"}));
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("waiting for you") && !shown.contains("still running"), "{shown}");
        w.apply(&EventPayload::ApprovalDecision { id: "c1".into(), decision: ApprovalChoice::Allow, remembered: false });
        assert!(screen(&w, 100, 30).contains("still running"));
        w.apply(&EventPayload::RunEnd { reason: StopReason::FinalResponse });
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("● done") && shown.contains("what next?"), "{shown}");
        w.apply(&EventPayload::RunEnd { reason: StopReason::MaxTurns });
        assert!(screen(&w, 100, 30).contains("stopped: turn limit reached"));
        w.apply(&EventPayload::RunEnd { reason: StopReason::NeedsInput });
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("waiting for an answer") && !shown.contains("NeedsInput"), "{shown}");
        assert!(shown.starts_with(spark(Mood::Asking)), "{shown}");
    }

    #[test]
    fn a_message_in_the_top_line_takes_the_place_of_the_session_id() {
        let mut w = watch();
        w.id = "1798824766601-2293104".into();
        let top = |w: &Watch, width| screen(w, width, 30).lines().next().unwrap().to_owned();
        assert!(top(&w, 84).contains("2293104"));
        w.notice = Some("t1 in the background · /tasks shows it".into());
        assert!(top(&w, 84).contains("/tasks shows it") && !top(&w, 84).contains("2293104"), "{}", top(&w, 84));
        assert!(top(&w, 84).contains("untitled") && !top(&w, 56).contains("untitled"), "{}", top(&w, 56));
        assert!(top(&w, 56).contains("/tasks shows it"), "{}", top(&w, 56));
        assert!(top(&w, 140).contains("/tasks shows it") && top(&w, 140).contains("2293104"), "{}", top(&w, 140));
    }

    #[test]
    fn an_opened_step_has_all_of_it_and_closes_to_what_it_was() {
        let mut w = steps();
        let before = screen(&w, 100, 60);
        let row = |w: &Watch, what: &str| {
            let shown = screen(w, 100, 60);
            let y = shown.lines().position(|l| l.contains(what)).unwrap() as u16;
            w.step_at((10, y)).unwrap()
        };
        let (read, build) = (row(&w, "● read_file"), row(&w, "$ cd web"));
        w.toggle_step(build);
        w.toggle_step(read);
        // Tall enough for both at once.
        let all = screen(&w, 100, 140);
        for part in ["offset: 3", "source 1 ", "source 40", "npm test", "exit code 0", "log 1 ", "log 40", "▴ click to close"] {
            assert!(all.contains(part), "{part}: {all}");
        }
        assert!(!all.contains("earlier lines") && !all.contains("more lines"), "{all}");
        w.toggle_step(read);
        w.toggle_step(build);
        w.jump_to_latest();
        assert_eq!(screen(&w, 100, 60), before);
    }

    #[test]
    fn scrolled_back_in_verbose_mode_the_message_stays_at_the_top() {
        let mut w = steps();
        let size = Size::new(100, 20);
        let top = |w: &Watch| {
            let shown = screen(w, 100, 20);
            let area = w.transcript.get().unwrap();
            let pane: Vec<String> = shown.lines().skip(area.y as usize).take(2).map(str::to_owned).collect();
            pane.join("\n")
        };
        w.shape.verbose = true;
        assert!(!top(&w).contains("fix the build"), "following: {}", top(&w));
        w.scroll(true, 1);
        let stuck = top(&w);
        println!("{}", screen(&w, 100, 20));
        assert!(stuck.contains("› fix the build") && stuck.contains("and then") && stuck.contains('…'), "{stuck}");
        // No step is under it to be clicked.
        let area = w.transcript.get().unwrap();
        assert_eq!(w.step_at((area.x, area.y)), None);
        // At the top the message itself is there, once.
        w.on_key(press(KeyCode::Home), size);
        let shown = screen(&w, 100, 20);
        assert_eq!(shown.matches("fix the build").count(), 1, "{shown}");
        assert!(top(&w).contains("the older question"), "{}", top(&w));
        // One line past the older message, that one is the one.
        w.scroll(false, 1);
        assert!(top(&w).contains("the older question"), "{}", top(&w));
        // Not without verbose mode.
        w.shape.verbose = false;
        w.scroll(true, 1);
        screen(&w, 100, 20);
        assert_eq!(w.stuck.get(), 0);
    }

    #[test]
    fn page_up_in_verbose_mode_leaves_no_line_unread() {
        let mut w = steps();
        w.shape.verbose = true;
        let size = Size::new(100, 20);
        let mut seen = screen(&w, 100, 20);
        for _ in 0..10 {
            w.on_key(press(KeyCode::PageUp), size);
            seen += &screen(&w, 100, 20);
        }
        for part in ["source 1 ", "source 6", "source 40", "$ cd web", "log 35", "log 40", "cleared"] {
            assert!(seen.contains(part), "{part}: {seen}");
        }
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
                    effort: None,
                },
                0,
            ),
            log(
                EventPayload::ApprovalRequired {
                    id: "c1".into(),
                    tool: "bash".into(),
                    args: json!({}),
                    reason: "r".into(),
                    can_remember: false,
                    covers: None,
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
    fn an_agent_reply_is_drawn_as_markdown_end_to_end() {
        let mut w = watch();
        w.push(
            Tone::Agent,
            "## Done\nI fixed the paste in `src/tui/draft.rs:85`.\n\n- the limit is now **5 lines**\n- run it with:\n\n```bash\ncargo test --bin forge\n```\nSee Cargo.toml.",
        );
        let shown = screen(&w, 70, 16);
        println!("{shown}");
        assert!(shown.contains("Done") && !shown.contains("##"), "{shown}");
        assert!(shown.contains("• the limit is now 5 lines"), "{shown}");
        assert!(!shown.contains("**") && !shown.contains("```"), "{shown}");
        assert!(shown.contains("$ cargo test --bin forge"), "{shown}");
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
        assert!(shown.contains("or type why not, then Enter"), "{shown}");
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
        w.draft.set("\u{1b}[2Jhi\u{202e}".into());
        let shown = screen(&w, 60, 10);
        assert!(!shown.contains('\u{1b}') && !shown.contains('\u{202e}'));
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
        // Drawn first, as in the program: scrolling counts lines of the pane.
        screen(&w, 60, 10);
        w.on_key(press(KeyCode::Home), screen_size);
        let top = screen(&w, 60, 10);
        assert!(top.contains("> call 0"), "{top}");
        assert!(top.contains("Jump to latest"), "{top}");
        assert!(!top.contains("> call 29"), "{top}");
        w.on_key(press(KeyCode::End), screen_size);
        let end = screen(&w, 60, 10);
        assert!(
            end.contains("> call 29") && !end.contains("Jump to latest"),
            "{end}"
        );
    }

    #[test]
    fn up_brings_back_sent_messages_down_returns_and_then_selects_the_subagents_button() {
        let mut w = watch();
        let size = Size::new(100, 30);
        for text in ["first", "second"] {
            w.apply(&EventPayload::UserMessage { text: text.into() });
        }
        // Up from an empty box: the newest, then the one before, then it stays.
        w.on_key(press(KeyCode::Up), size);
        assert_eq!(w.draft, "second");
        w.on_key(press(KeyCode::Up), size);
        assert_eq!(w.draft, "first");
        w.on_key(press(KeyCode::Up), size);
        assert_eq!(w.draft, "first");
        // Down walks forward, and past the newest gives back the empty box.
        w.on_key(press(KeyCode::Down), size);
        assert_eq!(w.draft, "second");
        w.on_key(press(KeyCode::Down), size);
        assert!(w.draft.is_empty() && w.manage.is_none());
        // No sub-agents: Down does nothing more.
        w.on_key(press(KeyCode::Down), size);
        assert!(w.manage.is_none());
        // Half-typed text is never replaced by history.
        w.on_key(press(KeyCode::Char('x')), size);
        w.on_key(press(KeyCode::Up), size);
        assert_eq!(w.draft, "x");
        w.draft.clear();
        // With a helper started, Down from the empty box selects the button.
        w.apply(&EventPayload::SubagentStart {
            call_id: "c".into(),
            session: "s-sub-1".into(),
            profile: "explorer".into(),
            brief: "look".into(),
            files: Vec::new(),
            locked: Vec::new(),
        });
        w.on_key(press(KeyCode::Down), size);
        assert!(w.manage.is_some());
        // Typing leaves the button; Up does too; Enter on it opens the screen.
        w.on_key(press(KeyCode::Up), size);
        assert!(w.manage.is_none() && w.draft.is_empty());
        w.on_key(press(KeyCode::Down), size);
        assert!(matches!(
            w.on_key(press(KeyCode::Enter), size),
            Action::OpenSubagents
        ));
        w.on_key(press(KeyCode::Down), size);
        w.on_key(press(KeyCode::Char('h')), size);
        assert!(w.manage.is_none() && w.draft == "h");
        // A recalled message that is then edited is an ordinary draft.
        w.draft.clear();
        w.on_key(press(KeyCode::Up), size);
        w.on_key(press(KeyCode::Char('!')), size);
        assert_eq!(w.draft, "second!");
        w.on_key(press(KeyCode::Up), size);
        assert_eq!(w.draft, "second!");
    }

    #[test]
    fn ctrl_l_clears_the_box_and_ctrl_arrows_pick_files_as_claude_codes_do() {
        let mut w = watch();
        let size = Size::new(100, 30);
        w.on_key(press(KeyCode::Char('h')), size);
        w.on_key(press(KeyCode::Char('i')), size);
        assert_eq!(w.draft, "hi");
        w.on_key(
            KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
            size,
        );
        assert!(w.draft.is_empty());
        assert!(w.keys.is(
            Bind::FileNext,
            &KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL)
        ));
        assert!(w.keys.is(
            Bind::FilePrev,
            &KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL)
        ));
        // Alt still works, and a plain arrow is not a file key.
        assert!(w.keys.is(
            Bind::FileNext,
            &KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)
        ));
        assert!(!w.keys.is(Bind::FileNext, &press(KeyCode::Down)));
    }

    /// One wheel notch is three screen lines whatever is under it: a long
    /// paragraph is one row of the log but many lines of the screen.
    #[test]
    fn the_wheel_moves_three_lines_a_notch_even_inside_one_long_message() {
        let mut w = watch();
        w.push(Tone::You, "the question");
        let words: Vec<String> = (0..600).map(|i| format!("w{i:03}")).collect();
        w.push(Tone::Agent, &words.join(" "));
        // The first word on screen: where the top of the view is.
        let top = |w: &Watch| -> usize {
            let shown = screen(w, 60, 20);
            shown
                .split_whitespace()
                .filter_map(|t| t.strip_prefix('w'))
                .find_map(|t| (t.len() == 3).then(|| t.parse().ok())?)
                .unwrap_or_else(|| panic!("the message is not on screen: {shown}"))
        };
        let line = 58 / 5; // about this many words on a line
        let mut before = top(&w);
        for notch in 0..5 {
            w.scroll_wheel(true);
            let now = top(&w);
            let moved = before - now;
            assert!(
                (3 * line - 3..=3 * line + 6).contains(&moved),
                "notch {notch} moved {moved} words"
            );
            before = now;
        }
        for _ in 0..200 {
            w.scroll_wheel(true);
        }
        // At the very top the pane is still full: the first message is its
        // first line, not its last with nothing above it.
        let shown = screen(&w, 60, 20);
        let at = |what: &str| shown.lines().position(|l| l.contains(what));
        assert!(at("the question").is_some_and(|y| y <= 2), "{shown}");
        assert!(shown.contains("w050"), "{shown}");
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let mut w = numbered(30);
        let size = Size::new(60, 10);
        let end = screen(&w, 60, 10);
        for _ in 0..20 {
            w.on_key(press(KeyCode::PageUp), size);
        }
        let top = screen(&w, 60, 10);
        // A full pane (three lines and the button) from the first row, with
        // no gap above it.
        assert!(top.contains("> call 0") && top.contains("> call 2"), "{top}");
        w.on_key(press(KeyCode::Home), size);
        assert_eq!(screen(&w, 60, 10), top, "Home and paging up agree");
        for _ in 0..20 {
            w.on_key(press(KeyCode::PageDown), size);
        }
        assert_eq!(w.view.get(), None, "following again");
        assert_eq!(screen(&w, 60, 10), end);
    }

    #[test]
    fn a_transcript_that_fits_does_not_scroll() {
        let mut w = numbered(3);
        let before = screen(&w, 60, 20);
        for up in [KeyCode::PageUp, KeyCode::Home] {
            w.on_key(press(up), Size::new(60, 20));
            w.scroll_wheel(true);
            assert_eq!(w.view.get(), None);
        }
        assert_eq!(screen(&w, 60, 20), before);
    }

    /// Every size, every notch: up then down again is the same picture, and no
    /// line of the log is ever skipped on the way.
    #[test]
    fn every_line_is_reachable_and_the_way_back_is_the_way_there() {
        for spaced in [false, true] {
            for (width, height) in [(40, 9), (60, 12), (110, 24)] {
                let mut w = watch();
                w.shape.spaced = spaced;
                for i in 0..12 {
                    w.push(Tone::You, &format!("ask {i}"));
                    w.push(Tone::Agent, &format!("# head {i}\n\n- {}", "long ".repeat(40)));
                    w.push(Tone::Tool, &format!("call {i}"));
                    let last = w.rows.len() - 1;
                    w.rows[last].mark = Mark::Done(true);
                    let mut step = Step::new("bash", &json!({}));
                    step.finished("a\nb", true);
                    w.rows[last].step = Some(step);
                }
                screen(&w, width, height);
                let area = w.transcript.get().unwrap();
                let all: usize = (0..w.rows.len()).map(|r| w.height(r, area.width)).sum();
                // How many lines are above the view's lowest one, itself included.
                let depth = |w: &Watch| match w.view.get() {
                    None => all,
                    Some(at) => (0..at.row).map(|r| w.height(r, area.width)).sum::<usize>() + at.line,
                };
                let mut seen = vec![depth(&w)];
                while depth(&w) > w.room(area.height).1 {
                    w.scroll_wheel(true);
                    seen.push(depth(&w));
                    assert!(seen.len() < 1000);
                }
                // The first notch also gives one line to the button.
                assert_eq!(seen[0] - seen[1], 4);
                for pair in seen[1..seen.len() - 1].windows(2) {
                    assert_eq!(pair[0] - pair[1], 3, "{width}x{height} {seen:?}");
                }
                // At the top; down again in the same steps, to the end.
                let mut from = depth(&w);
                while w.view.get().is_some() {
                    w.scroll_wheel(false);
                    let now = depth(&w);
                    assert!(now == from + 3 || now == all, "{from} -> {now}");
                    from = now;
                }
            }
        }
    }

    #[test]
    fn a_resize_while_scrolled_back_keeps_the_pane_full() {
        let mut w = numbered(30);
        screen(&w, 60, 10);
        w.on_key(press(KeyCode::Home), Size::new(60, 10));
        // Taller: more rows from the top, not a gap above them.
        let shown = screen(&w, 60, 20);
        assert!(shown.contains("> call 0") && shown.contains("> call 12"), "{shown}");
        // Tall enough for everything: nothing is hidden, so no button.
        let shown = screen(&w, 60, 60);
        assert!(shown.contains("> call 29") && !shown.contains("Jump"), "{shown}");
    }

    #[test]
    fn ctrl_end_jumps_to_the_latest_even_with_text_in_the_box() {
        let mut w = numbered(30);
        let size = Size::new(60, 10);
        screen(&w, 60, 10);
        w.on_key(press(KeyCode::Char('h')), size);
        w.scroll_wheel(true);
        assert!(screen(&w, 60, 10).contains("Jump to latest · Ctrl+End"));
        // Plain End is the box's: the cursor, not the transcript.
        w.on_key(press(KeyCode::End), size);
        assert!(w.view.get().is_some());
        w.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL), size);
        assert_eq!(w.view.get(), None);
        assert_eq!(w.draft, "h");
        assert!(!screen(&w, 60, 10).contains("Jump to latest"));
        assert_eq!(w.jump.get(), None, "nothing left to click");
    }

    #[test]
    fn rows_that_arrive_while_scrolled_back_do_not_move_the_view() {
        let mut w = numbered(30);
        let size = Size::new(60, 10);
        screen(&w, 60, 10);
        w.on_key(press(KeyCode::PageUp), size);
        let before = screen(&w, 60, 10);
        w.push(Tone::Tool, "> call 30");
        w.push(Tone::Tool, "> call 31");
        assert_eq!(screen(&w, 60, 10), before);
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
        assert!(shown.contains("Run this command?") && shown.contains("Why ask  Can run anything"));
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

    #[test]
    fn a_message_has_no_length_limit_and_the_box_shows_its_end() {
        let mut w = watch();
        // Far past the old 8,000: typed, then pasted, all of it kept.
        for _ in 0..9_000 {
            w.on_key(press(KeyCode::Char('a')), SCREEN);
        }
        w.paste(&"b".repeat(2_000_000));
        w.paste("the end");
        // All of it is in the message that goes out...
        assert_eq!(w.draft.size().0, 9_000 + 2_000_000 + 7);
        assert!(w.draft.expanded().ends_with("bbbthe end"));
        // ...and the box shows the big paste as a label, not 2 MB of b's.
        let shown = screen(&w, 80, 20);
        assert!(shown.contains("[Pasted text #1]the end"), "{shown}");
    }

    #[test]
    fn the_tail_of_a_string_is_taken_from_its_end_by_characters() {
        assert_eq!(tail_chars("héllo wörld", 5), "wörld");
        assert_eq!(tail_chars("short", 50), "short");
        assert_eq!(tail_chars("", 3), "");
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
                        level: Level::Info,
                        tick,
                    },
                    None,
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
            site: None,
            pictures: vec![],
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
            .filter(|l| l.contains("├─ ●") || l.contains("╰─ ●"))
            .map(str::trim_end)
            .collect();
        assert_eq!(rows.len(), 2, "{shown}");
        assert!(
            rows[0].contains("├─ ● grep") && rows[0].contains("session_table"),
            "{shown}"
        );
        assert!(
            rows[1].contains("╰─ ● read_file") && rows[1].contains("src/render.rs"),
            "{shown}"
        );
        assert!(
            rows[0].contains(" 2 matches") && rows[1].contains(" 3 lines"),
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
        assert!(screen_tick(&w, 0).contains(" allowed by you"));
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
            site: None,
            pictures: vec![],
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
            site: None,
            pictures: vec![],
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
        assert!(shown.contains("● fix the bug") && !shown.contains("make test"), "not run yet:\n{shown}");
        let page = |w: &Watch| w.todo_page(60, 0).1.iter().map(|l| format!("{l}\n")).collect::<String>();
        assert!(page(&w).contains("check not run since the last edit · make test"), "{}", page(&w));
        assert!(
            shown.contains("○ no check here"),
            "no glyph without a check:\n{shown}"
        );

        run_bash(&mut w, "b1", "make test", false);
        assert!(side(&w).contains("  check failed: make test"), "{}", side(&w));
        assert!(page(&w).contains("check failed · make test"), "{}", page(&w));
        run_bash(&mut w, "b2", " make test ", true);
        assert!(!side(&w).contains("make test") && page(&w).contains("check passed · make test"), "{}", side(&w));

        // An edit makes the pass stale again.
        w.apply(&EventPayload::ToolCall {
            id: "e1".into(),
            tool: "write_file".into(),
            args: json!({"path": "a.txt", "content": "x"}),
        });
        result(&mut w, "e1", true);
        assert!(page(&w).contains("check not run since the last edit"), "{}", page(&w));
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
            "TODO 1/3  ━━━",
            "● read the issue",
            "● write the fix",
            "○ run the tests",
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

    /// A watch with two edited files, the diff open on the first.
    fn two_files_with_the_diff_open() -> Watch {
        let mut w = watch();
        for (i, (path, old, new)) in [
            ("src/render.rs", "a", "a\nb"),
            ("src/main.rs", "Ps,", "Ps { no_color: bool },"),
        ]
        .iter()
        .enumerate()
        {
            let id = format!("e{i}");
            w.apply(&EventPayload::ToolCall {
                id: id.clone(),
                tool: "edit_file".into(),
                args: json!({"path": path, "old_text": old, "new_text": new}),
            });
            result(&mut w, &id, true);
        }
        w.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT), SCREEN);
        w
    }

    #[test]
    fn the_files_list_puts_counts_at_the_right_edge_and_raises_the_picked_row() {
        let w = two_files_with_the_diff_open();
        let (width, height) = (150u16, 30u16);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                let look = Look {
                    level: Level::Info,
                    tick: 0,
                };
                draw(f, f.area(), &w, &look, None, None)
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let row = |needle: &str| {
            (0..height)
                .find(|&y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap_or_else(|| panic!("no row with {needle:?}"))
        };
        let text_of = |y: u16| -> String { (0..width).map(|x| buffer[(x, y)].symbol()).collect() };
        let picked = row("▸ src/render.rs");
        let other = row("  src/main.rs");
        // The counts end at the same column on both rows: the panel's right edge.
        let end = |y: u16| text_of(y).trim_end().chars().count();
        assert_eq!(
            end(picked),
            end(other),
            "{}\n{}",
            text_of(picked),
            text_of(other)
        );
        assert!(
            text_of(picked).trim_end().ends_with("+1 −0"),
            "{}",
            text_of(picked)
        );
        // The picked row is a band: the gap between name and counts is filled.
        let gap_x = text_of(picked).find("render.rs").unwrap() as u16 + 40;
        let band = |y: u16| buffer[(gap_x, y)].bg;
        assert_eq!(band(picked), ME_BG);
        assert_ne!(band(other), ME_BG, "only the picked row is raised");
    }

    #[test]
    fn a_recorded_site_gives_git_headers_and_two_number_columns() {
        use forge::agent::events::EditSite;
        let mut w = watch();
        w.apply(&EventPayload::ToolCall {
            id: "e1".into(),
            tool: "edit_file".into(),
            args: json!({"path": "src/render.rs", "old_text": "let b = 1;", "new_text": "let b = 2;\nlet c = 3;"}),
        });
        w.apply(&EventPayload::ToolResult {
            id: "e1".into(),
            ok: true,
            output: Some("Edited".into()),
            error: None,
            duration_ms: 1,
            truncated: false,
            pictures: vec![],
            site: Some(EditSite {
                line: 42,
                before: vec!["fn f() {".into(), "let a = 0;".into()],
                after: vec!["}".into()],
            }),
        });
        w.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT), SCREEN);
        let shown = screen(&w, 150, 30);
        // 2 lines above, 1 replaced, 1 below: 4 old lines; 5 new.
        assert!(shown.contains("@@ -40,4 +40,5 @@"), "{shown}");
        for want in [
            "  40   40    fn f() {",
            "  42        - let b = 1;",
            "       42 + let b = 2;",
            "       43 + let c = 3;",
            "  43   44    }",
        ] {
            let squeezed = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                shown.lines().any(|l| squeezed(l).contains(&squeezed(want))),
                "{want:?} missing:\n{shown}"
            );
        }
    }

    #[test]
    fn a_run_that_ended_is_over_until_a_resumed_run_starts() {
        let mut w = with_figures();
        assert!(!w.over());
        w.apply(&EventPayload::RunEnd {
            reason: StopReason::FinalResponse,
        });
        assert!(w.over(), "the worker is gone: a message must resume");
        w.apply(&EventPayload::RunStart {
            provider: "p".into(),
            model: "m".into(),
            context_window: None,
            mode: None,
            cwd: "/repo".into(),
            input: "two".into(),
            effort: None,
        });
        assert!(!w.over(), "a new run in the same log is live again");
    }

    #[test]
    fn alt_shift_brackets_resize_the_sidebar_like_alt_arrows_and_plain_alt_brackets_still_step_hunks()
     {
        let screen = Size {
            width: 160,
            height: 40,
        };
        let key = |code, mods| KeyEvent::new(code, mods);
        let alt = KeyModifiers::ALT;
        let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
        for (wide, narrow) in [
            (key(KeyCode::Char('{'), alt), key(KeyCode::Char('}'), alt)),
            (key(KeyCode::Char('{'), both), key(KeyCode::Char('}'), both)),
            (key(KeyCode::Char('['), both), key(KeyCode::Char(']'), both)),
        ] {
            let mut w = watch();
            let start = w.sidebar_width(160);
            w.on_key(wide, screen);
            assert_eq!(w.sidebar_width(160), start + SIDEBAR_STEP as u16);
            w.on_key(narrow, screen);
            assert_eq!(w.sidebar_width(160), start);
        }
        // Without Shift the same keys still step through hunks: no resize.
        let mut w = watch();
        let start = w.sidebar_width(160);
        w.on_key(key(KeyCode::Char('['), alt), screen);
        w.on_key(key(KeyCode::Char(']'), alt), screen);
        assert_eq!(w.sidebar_width(160), start);
    }

    #[test]
    fn the_mode_sits_under_the_input_box_and_each_mode_has_its_own_colour() {
        let mut w = watch();
        let colour_of = |w: &Watch, needle: &str| {
            let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
            terminal
                .draw(|f| {
                    draw(
                        f,
                        f.area(),
                        w,
                        &Look {
                            level: Level::Info,
                            tick: 0,
                        },
                        None,
                            None,
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..24u16)
                .map(|y| (0..120u16).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let row = rows.iter().position(|r| r.contains(needle)).unwrap();
            let x = rows[row].chars().position(|c| c == '▌').unwrap() as u16;
            // The row under the box, and the box's own top-left corner.
            let top = rows.iter().position(|r| r.contains('┌')).unwrap();
            (
                row,
                rows.len() - 1,
                buffer[(x, row as u16)].fg,
                buffer[(0, top as u16)].fg,
            )
        };
        let mut seen = Vec::new();
        for (label, want) in [
            ("plan", BLUE),
            ("work", AMBER),
            ("auto", Color::Rgb(0xb4, 0x8e, 0xd9)),
            ("bypass", RED),
            ("full", DIM),
        ] {
            w.mode = Some(label.into());
            let (row, _, colour, _) = colour_of(&w, &format!("▌ {label}"));
            assert_eq!(colour, want, "{label}");
            seen.push((label, row));
        }
        // Below the box, not above or beside it.
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        w.mode = Some("auto".into());
        terminal
            .draw(|f| {
                draw(
                    f,
                    f.area(),
                    &w,
                    &Look {
                        level: Level::Info,
                        tick: 0,
                    },
                    None,
                        None,
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let line = |y: u16| -> String { (0..120u16).map(|x| buffer[(x, y)].symbol()).collect() };
        let mode = (0..24u16).find(|&y| line(y).contains("▌ auto")).unwrap();
        assert!(
            line(mode - 1).contains('└'),
            "the box's bottom edge is right above: {}",
            line(mode - 1)
        );
    }

    #[test]
    fn shift_tab_asks_for_the_next_mode_and_the_log_confirms_it() {
        let size = Size {
            width: 160,
            height: 40,
        };
        let mut w = watch();
        w.mode = Some("work".into());
        let shift_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        assert!(matches!(
            w.on_key(shift_tab, size),
            Action::SetMode { mode } if mode == "auto"
        ));
        // A session whose log names no mode is read as work.
        w.mode = None;
        assert!(matches!(
            w.on_key(shift_tab, size),
            Action::SetMode { mode } if mode == "auto"
        ));
        // Bypass goes nowhere.
        w.mode = Some("bypass".into());
        assert!(matches!(
            w.on_key(shift_tab, size),
            Action::SetMode { mode } if mode == "bypass"
        ));
        // The log's word is final: the sidebar shows it, and a note says so.
        w.apply(&EventPayload::ModeChange {
            from: "work".into(),
            to: "plan".into(),
        });
        assert_eq!(w.mode(), Some("plan"));
        assert!(w.rows.iter().any(|r| r.text == "mode: plan"));
        assert!(screen(&w, 160, 30).contains("plan"));
    }

    #[test]
    fn the_sidebar_is_a_share_of_the_screen_and_alt_arrows_move_it_within_limits() {
        let mut w = watch();
        let side = |w: &Watch, total| w.sidebar_width(total);
        // A share of the screen (30%), with a floor: wider screens, wider panel.
        assert_eq!(side(&w, 100), 40);
        assert_eq!(side(&w, 160), 48);
        assert_eq!(side(&w, 220), 66);
        assert_eq!(side(&w, 99), 0, "too narrow for one");
        // Alt+Left widens, Alt+Right narrows.
        let alt = |code| KeyEvent::new(code, KeyModifiers::ALT);
        let screen = Size {
            width: 160,
            height: 40,
        };
        w.on_key(alt(KeyCode::Left), screen);
        assert_eq!(side(&w, 160), 52);
        w.on_key(alt(KeyCode::Right), screen);
        w.on_key(alt(KeyCode::Right), screen);
        assert_eq!(side(&w, 160), 44);
        // Limits: never past 60% of the screen, never under the minimum, and
        // a held key does not bank presses it could not use.
        for _ in 0..60 {
            w.on_key(alt(KeyCode::Left), screen);
        }
        assert_eq!(side(&w, 160), 96);
        w.on_key(alt(KeyCode::Right), screen);
        assert_eq!(side(&w, 160), 92, "one press back moves it at once");
        for _ in 0..60 {
            w.on_key(alt(KeyCode::Right), screen);
        }
        assert_eq!(side(&w, 160), SIDEBAR_MIN);
        w.on_key(alt(KeyCode::Left), screen);
        assert_eq!(side(&w, 160), SIDEBAR_MIN + 4);
        // The diff gets its mock's 5 of 12.
        let w = two_files_with_the_diff_open();
        assert_eq!(side(&w, 120), 50);
        assert_eq!(side(&w, 200), 83);
    }

    #[test]
    fn the_context_bar_is_thin_has_half_steps_and_turns_red_where_compaction_starts() {
        let text = |spans: &[Span]| {
            spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        let color = |spans: &[Span]| spans[0].style.fg;
        // Always `cells` wide, whatever the fill.
        for used in [0, 1, 500, 6_400, 63_999, 128_000, 999_999] {
            assert_eq!(
                text(&ctx_bar(used, 128_000, 20)).chars().count(),
                20,
                "{used}"
            );
        }
        // Nothing used: all track. A little used: still visible, as half a cell.
        assert_eq!(text(&ctx_bar(0, 128_000, 10)), "━━━━━━━━━━");
        assert!(text(&ctx_bar(1, 128_000, 10)).starts_with('╸'));
        // 12.4k of 128k on 20 cells is about 2 cells; half is 10 cells.
        let tenth = ctx_bar(12_400, 128_000, 20);
        assert_eq!(tenth[0].content.chars().count(), 2, "{}", text(&tenth));
        assert_eq!(ctx_bar(64_000, 128_000, 20)[0].content.chars().count(), 10);
        // Amber below the compaction threshold, red from it: 75% of a short
        // window, 400k of a 1M one.
        assert_eq!(color(&ctx_bar(95_999, 128_000, 20)), Some(AMBER));
        assert_eq!(color(&ctx_bar(96_000, 128_000, 20)), Some(RED));
        assert_eq!(color(&ctx_bar(399_999, 1_000_000, 20)), Some(AMBER));
        assert_eq!(color(&ctx_bar(400_000, 1_000_000, 20)), Some(RED));
        assert_eq!(
            color(&ctx_bar(300_000, 128_000, 20)),
            Some(RED),
            "over is full, not wider"
        );
    }

    #[test]
    fn the_sidebar_shows_the_context_share_beside_the_bar() {
        let shown = screen(&with_figures(), 160, 30);
        let ctx = shown
            .lines()
            .filter_map(|l| l.split('│').nth(1))
            .find(|l| l.contains("ctx "))
            .unwrap();
        // 12.0k of 128.0k is 9%.
        assert!(
            ctx.contains("ctx 12.0k/128.0k") && ctx.trim_end().ends_with("9%"),
            "{ctx}"
        );
    }

    #[test]
    fn a_known_window_shows_an_empty_bar_before_the_first_reply_and_none_without_a_window() {
        let ctx_row = |w: &Watch| {
            screen(w, 160, 30)
                .lines()
                .filter_map(|l| l.split('│').nth(1))
                .find(|l| l.contains("ctx "))
                .unwrap()
                .to_owned()
        };
        let mut w = watch();
        w.window = Some(128_000);
        let row = ctx_row(&w);
        assert!(
            row.contains("ctx --/128.0k") && row.contains("━━━━"),
            "{row}"
        );
        assert!(!row.contains('%'), "nothing measured yet: {row}");
        // No window known (a session started with compaction off): no bar.
        w.window = None;
        let row = ctx_row(&w);
        assert!(!row.contains('━'), "{row}");
    }

    #[test]
    fn in_the_watch_box_alt_enter_adds_a_line_a_big_paste_is_a_label_and_enter_sends_the_text() {
        let mut w = watch();
        type_text(&mut w, "look at");
        w.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), SCREEN);
        let big = (1..=50)
            .map(|n| format!("log line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        w.paste(&big);
        let shown = screen(&w, 100, 24);
        assert!(shown.contains("[Pasted text #1 +49 lines]"), "{shown}");
        assert!(!shown.contains("log line 20"), "{shown}");
        // Enter sends everything, the label expanded.
        let sent = w.on_key(press(KeyCode::Enter), SCREEN);
        assert_eq!(
            sent,
            Action::Say {
                text: format!("look at\n{big}")
            }
        );
        // A deny reason expands the same way.
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "ls"}));
        w.paste(&big);
        let Action::Deny { reason, .. } = w.on_key(press(KeyCode::Enter), SCREEN) else {
            panic!("expected a denial")
        };
        assert_eq!(reason, big);
    }

    #[test]
    fn the_watch_box_grows_with_the_message_up_to_a_limit_and_shows_its_end() {
        let mut w = watch();
        let prompt_row = |w: &Watch| {
            screen(w, 100, 30)
                .lines()
                .position(|l| l.contains("› "))
                .unwrap()
        };
        let before = prompt_row(&w);
        for i in 0..20 {
            type_text(&mut w, &format!("line{i}"));
            w.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), SCREEN);
        }
        let shown = screen(&w, 100, 30);
        // Capped at 8 rows of text: the first row of the box moved up 7.
        assert_eq!(prompt_row(&w), before - 7, "{shown}");
        assert!(
            shown.contains("line19") && !shown.contains("line0 "),
            "{shown}"
        );
    }

    #[test]
    fn spacing_puts_a_blank_line_between_messages_and_before_a_run_of_calls_but_not_inside_them() {
        let say = |w: &mut Watch, text: &str| {
            w.apply(&EventPayload::AssistantMessage {
                text: text.into(),
                is_final: false,
            })
        };
        let build = |spaced: bool| {
            let mut w = watch();
            w.shape.spaced = spaced;
            w.apply(&EventPayload::UserMessage {
                text: "do it".into(),
            });
            say(&mut w, "first\nsecond line of the same message");
            call(&mut w, "c1");
            result(&mut w, "c1", true);
            call(&mut w, "c2");
            result(&mut w, "c2", true);
            say(&mut w, "done");
            w
        };
        let rows = |w: &Watch| -> Vec<String> {
            screen(w, 100, 30)
                .lines()
                .map(|l| l.split('│').next().unwrap().trim_end().to_owned())
                .collect()
        };
        let at = |rows: &[String], t: &str| rows.iter().position(|l| l.contains(t)).unwrap();
        let tight = rows(&build(false));
        let airy = rows(&build(true));
        // Off: as before, nothing between the message and the answer.
        assert_eq!(at(&tight, "first"), at(&tight, "do it") + 1, "{tight:?}");
        // On: a blank above the answer, none inside it, one above the calls,
        // one above the last answer.
        assert!(airy[at(&airy, "first") - 1].is_empty(), "{airy:?}");
        assert_eq!(
            at(&airy, "second line of the same message"),
            at(&airy, "first") + 1,
            "no gap inside one message: {airy:?}"
        );
        assert!(airy[at(&airy, "done") - 1].is_empty(), "{airy:?}");
        // The two calls stay a block: no blank between them.
        let calls: Vec<usize> = airy
            .iter()
            .enumerate()
            .filter(|(_, l)| l.contains("bash") || l.contains("run"))
            .map(|(i, _)| i)
            .collect();
        assert!(calls.len() >= 2, "{airy:?}");
        assert!(calls.windows(2).all(|p| p[1] == p[0] + 1), "{airy:?}");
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
        let shown = screen(&w, 120, 13)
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
    fn a_long_list_keeps_the_current_item_and_says_how_many_are_missing() {
        let mut w = watch();
        let mut items = vec![("completed", "old step".to_owned())];
        items.extend((1..=9).map(|i| ("pending", format!("early step {i}"))));
        items.push(("in_progress", "write the fix for the login redirect on the old page".to_owned()));
        items.extend((1..=5).map(|i| ("pending", format!("late step {i}"))));
        let borrowed: Vec<(&str, &str)> = items.iter().map(|(s, c)| (*s, c.as_str())).collect();
        todos(&mut w, "t1", &borrowed, true);
        for height in 13..40 {
            let shown = screen(&w, 120, height);
            let side: Vec<&str> = shown.lines().filter_map(|l| l.split('│').next_back()).collect();
            let side = side.join("\n");
            if height == 16 {
                println!("zz long\n{side}");
            }
            assert!(side.contains("● write the fix"), "{height}\n{side}");
            let steps = side.matches("early step").count() + side.matches("late step").count();
            let more = side.lines().find_map(|l| l.trim().strip_prefix('+')?.strip_suffix(" more")?.parse().ok());
            assert_eq!(steps + more.unwrap_or(0), 14, "{height}\n{side}");
        }
    }

    #[test]
    fn without_the_panel_the_current_item_is_a_line_above_the_box() {
        let mut w = watch();
        assert!(!screen(&w, 80, 24).contains("0/2"));
        todos(&mut w, "t1", &[("in_progress", "write the fix"), ("pending", "run the tests")], true);
        let shown = screen(&w, 80, 24);
        println!("zz line\n{shown}");
        let line = shown.lines().position(|l| l.contains("● write the fix · 0/2")).expect("the line");
        assert!(shown.lines().nth(line + 1).unwrap().contains('┌'), "right above the box:\n{shown}");
        assert!(matches!(w.on_click((5, line as u16)), Action::OpenTodos));
        // Beside the panel it would be there twice.
        assert!(!screen(&w, 120, 30).contains("write the fix · 0/2"));
        todos(&mut w, "t2", &[("completed", "write the fix")], true);
        assert!(!screen(&w, 80, 24).contains("write the fix · "), "nothing left to do");
        assert!(w.todo_line.get().is_none());
    }

    #[test]
    fn the_bar_shows_the_place_and_can_be_dragged_to_any_other() {
        let mut w = numbered(300);
        let size = Size::new(60, 20);
        let thumb = |w: &Watch| {
            let shown = screen(w, 60, 20);
            let rows = shown.lines().enumerate().filter(|(_, l)| l.contains('┃'));
            rows.map(|(y, _)| y as u16).collect::<Vec<_>>()
        };
        let end = thumb(&w);
        let track = w.bar.get().unwrap().track;
        assert_eq!(end.last(), Some(&(track.y + track.height - 1)), "following: at the end");
        w.on_key(press(KeyCode::Home), size);
        assert_eq!(thumb(&w)[0], track.y);
        // Take hold of it and pull it down, past the end.
        assert!(!w.hold_bar((track.x - 1, track.y)));
        assert!(w.hold_bar((track.x, track.y)));
        assert!(w.drag_bar(track.y + track.height / 2));
        let middle = screen(&w, 60, 20);
        assert!(middle.contains("> call 1"), "{middle}");
        assert_eq!(thumb(&w)[0], track.y + track.height / 2);
        assert!(w.drag_bar(90));
        assert_eq!(w.view.get(), None, "following again");
        assert!(w.drop_bar() && !w.drag_bar(track.y), "let go");
        // Nothing hidden, no bar.
        let few = numbered(3);
        assert!(thumb(&few).is_empty() && few.bar.get().is_none());
    }

    #[test]
    fn the_kept_heights_are_the_real_ones_whatever_changes() {
        let mut w = steps();
        let check = |w: &Watch| {
            screen(w, 100, 30);
            let width = w.transcript.get().unwrap().width;
            for row in 0..w.rows.len() {
                let real = row_lines(&w.rows, row, width as usize, w.shape).len();
                assert_eq!(w.height(row, width), real, "row {row}");
            }
        };
        check(&w);
        w.shape.verbose = true;
        check(&w);
        let row = w.rows.iter().position(|r| r.step.is_some()).unwrap();
        w.toggle_step(row);
        check(&w);
        call(&mut w, "late");
        check(&w);
        w.apply(&EventPayload::ToolResult {
            id: "late".into(),
            ok: true,
            output: Some("exit code 0\none\ntwo".into()),
            error: None,
            duration_ms: 1,
            truncated: false,
            site: None,
            pictures: vec![],
        });
        check(&w);
    }

    #[test]
    fn the_dot_of_a_running_call_blinks_and_stands_still_once_it_ends() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        call(&mut w, "c1");
        let row = |w: &Watch, tick| {
            let shown = screen_tick(w, tick);
            shown.lines().find(|l| l.contains("╰─ ")).unwrap().to_owned()
        };
        assert!(row(&w, 0).contains("╰─ ● bash") && row(&w, 6).contains("╰─   bash"), "{}", row(&w, 6));
        assert_eq!(styled_at(&w, 0, 100, 20, "●"), Some(WHITE));
        // Waiting for a person is not running.
        require(&mut w, "c1", json!({"command": "make"}));
        assert!(row(&w, 6).contains("╰─ ● bash"));
        w.answered("c1");
        result(&mut w, "c1", true);
        assert_eq!(row(&w, 0), row(&w, 6));
        assert!(row(&w, 0).contains("╰─ ● bash") && !row(&w, 0).contains('✓'));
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
            effort: None,
        });
        w.apply(&EventPayload::Usage {
            input_tokens: 12_000,
            output_tokens: 800,
            cache_read_tokens: Some(3_000),
            cost_usd: Some(0.0123),
            summary: false,
        });
        w
    }

    #[test]
    fn a_wide_screen_shows_the_model_context_and_cost_in_the_sidebar_not_the_header() {
        let shown = screen(&with_figures(), 160, 30);
        let side: Vec<&str> = shown.lines().filter_map(|l| l.split('│').nth(1)).collect();
        let side = side.join("\n");
        for want in [
            "ctx 12.0k/128.0k",
            "in 12.0k · cache 3.0k · out 800",
            "cost $0.0123",
        ] {
            assert!(
                side.contains(want),
                "{want:?} missing from the sidebar:\n{shown}"
            );
        }
        // Said once each: the model in the sidebar (not the header), the
        // machine's load in the footer.
        assert!(side.contains("◆ muse-spark-1.3"), "{side}");
        assert!(!side.contains("cpu "), "{side}");
        assert!(
            !shown.lines().next().unwrap().contains("muse-spark"),
            "{shown}"
        );
        // Wide enough, the state and the counts share a row, and the bar runs on.
        assert!(side.contains("calls · 0 asked · 0 denied"), "{side}");
        let ctx = side.lines().find(|l| l.contains("ctx ")).unwrap();
        assert!(
            ctx.matches('━').count() > 10,
            "the bar takes the row: {ctx}"
        );
    }

    #[test]
    fn a_narrow_screen_keeps_the_figures_on_one_line_instead_of_losing_them() {
        let shown = screen(&with_figures(), 90, 30);
        let strip = shown.lines().nth(1).unwrap();
        for want in [
            "muse-spark-1.3",
            "ctx 12.0k/128.0k",
            "cost $0.0123",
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
        assert!(!strip.contains("cost"), "{tight}");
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
    fn the_header_stack_ends_at_the_right_edge_and_the_spend_and_mode_are_in_the_sidebar() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        w.model = Some("glm-5".into());
        w.mode = Some("work".into());
        w.total_in = 11_000;
        w.total_out = 1_400;
        w.place = Some(Place {
            branch: Some("main".into()),
            dir: "~/p/forge".into(),
        });
        w.notice = Some("saved".into());
        let shown = screen_sized(&w, 0, 160, 20);
        let head = shown.lines().next().unwrap();
        // Who on the left; the stack ends in the corner, place last.
        assert!(
            head.trim_end().ends_with("git main  pwd ~/p/forge"),
            "{head}"
        );
        assert!(head.contains("saved  │ git main"), "{head}");
        assert!(head.find("1111-1").unwrap() < 40, "{head}");
        // Spend and mode are not in the header any more.
        assert!(!head.contains("tokens") && !head.contains("work"), "{head}");
        let side: String = shown
            .lines()
            .filter_map(|l| l.split('│').nth(1))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(side.contains("◈ 12.4k tokens"), "{side}");
        assert!(
            side.contains("◆ glm-5") && !side.contains("glm-5 · work"),
            "{side}"
        );
        // The mode is under the input box now, in its own colour.
        assert!(
            shown.contains("▌ work  asks, unless you allowed it"),
            "{shown}"
        );
        // Tight: git and pwd stay, the notice gives way first.
        let tight = screen_sized(&w, 0, 60, 20);
        let head = tight.lines().next().unwrap();
        assert!(head.contains("git main") && head.contains("pwd "), "{head}");
    }

    #[test]
    fn a_run_that_finished_normally_says_nothing_but_a_bad_end_is_said() {
        let mut w = watch();
        w.ended = Some(StopReason::FinalResponse);
        let shown = screen_sized(&w, 0, 120, 20);
        assert!(!shown.lines().next().unwrap().contains("ended"), "{shown}");
        assert!(!shown.contains("FinalResponse"), "{shown}");
        w.ended = Some(StopReason::Error);
        let shown = screen_sized(&w, 0, 120, 20);
        assert!(shown.contains("ended with an error"), "{shown}");
        assert!(!shown.lines().next().unwrap().contains("ended"), "{shown}");
    }

    #[test]
    fn the_header_names_the_branch_and_directory_when_there_is_room() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        w.model = Some("glm-5".into());
        w.place = Some(Place {
            branch: Some("main".into()),
            dir: "~/p/forge".into(),
        });
        let wide = screen_sized(&w, 0, 160, 20);
        let head = wide.lines().next().unwrap();
        assert!(head.contains("git main  pwd ~/p/forge"), "{head}");
        assert!(
            !head.contains("·  ·") && !head.contains("│  │"),
            "no empty item between separators: {head}"
        );
        // Tight: the directory is cut, but git and pwd stay.
        let narrow = screen_sized(&w, 0, 60, 20);
        let head = narrow.lines().next().unwrap();
        assert!(head.contains("git main") && head.contains("pwd "), "{head}");
        // Turned off, or not read yet: nothing.
        w.place = None;
        assert!(!screen_sized(&w, 0, 160, 20).contains("pwd"));
        // Not a branch (a plain folder): the directory alone.
        w.place = Some(Place {
            branch: None,
            dir: "/srv/x".into(),
        });
        let plain = screen_sized(&w, 0, 160, 20);
        assert!(
            plain.lines().next().unwrap().contains("pwd /srv/x") && !plain.contains("git "),
            "{plain}"
        );
    }

    #[test]
    fn the_input_box_carries_the_status_and_keeps_still_while_working() {
        let mut w = watch();
        w.state = Some(SessionState::Running);
        let wide = |w: &Watch, tick| screen_sized(w, tick, 120, 20);
        let (a, b) = (wide(&w, 0), wide(&w, 2));
        // The box's top edge, the row above the line you type on.
        let edge = |shown: &str| {
            let at = shown.lines().position(|l| l.contains("› ")).unwrap();
            shown.lines().nth(at - 1).unwrap().to_owned()
        };
        assert!(!edge(&a).contains('●'), "{}", edge(&a));
        assert_eq!(edge(&a), edge(&b), "nothing on the edge moves");
        // Said once, by the line above the box.
        assert!(!a.contains("forging"), "{a}");
        assert_eq!(a.matches("working").count(), 1, "{a}");
        // Waiting on a person, and finished.
        w.state = Some(SessionState::WaitingApproval);
        assert!(edge(&wide(&w, 0)).contains("waiting for you"));
        w.state = Some(SessionState::Completed);
        w.ended = Some(StopReason::FinalResponse);
        let done = wide(&w, 0);
        assert!(edge(&done).contains("● done ─") || edge(&done).contains("● done ┐"), "{}", edge(&done));
    }

    #[test]
    fn the_time_is_beside_working_and_is_this_messages_own() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let mut w = watch();
        w.follower = Follower::new(path.clone());
        let now = jiff::Timestamp::now();
        let mut seq = 0;
        let mut log = |ago: i64, payload: EventPayload| {
            use std::io::Write;
            let ts = (now - jiff::SignedDuration::from_secs(ago)).to_string();
            let event = Event { seq, ts, turn: 0, payload };
            seq += 1;
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
            writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        };
        let start = || EventPayload::RunStart {
            provider: "p".into(),
            model: "m".into(),
            context_window: None,
            cwd: "/".into(),
            input: "go".into(),
            mode: None,
            effort: None,
        };
        let end = || EventPayload::RunEnd { reason: StopReason::FinalResponse };
        log(4000, start());
        w.poll().unwrap();
        log(275, end());
        w.poll().unwrap();
        w.state = Some(SessionState::Completed);
        assert!(screen_tick(&w, 0).contains("● done · 1h 2m 5s "), "{}", screen_tick(&w, 0));
        // The next message, in the same session.
        log(125, start());
        w.poll().unwrap();
        w.state = Some(SessionState::Running);
        let shown = screen_tick(&w, 0);
        println!("{shown}");
        assert!(shown.contains("working 2m 5s") || shown.contains("working 2m 6s"), "{shown}");
        assert!(!shown.contains("turn"), "{shown}");
        log(117, end());
        w.poll().unwrap();
        w.state = Some(SessionState::Completed);
        assert!(screen_tick(&w, 0).contains("● done · 8s "));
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
                        level: Level::Info,
                        tick,
                    },
                    None,
                        None,
                )
            })
            .unwrap();
        crate::tui::text(terminal.backend().buffer())
    }

    #[test]
    fn a_dot_is_green_for_doing_white_for_looking_and_red_for_failing() {
        let dot = |tool: &str, ok, age| {
            let mut w = watch();
            w.apply(&EventPayload::ToolCall { id: "a".into(), tool: tool.into(), args: json!({}) });
            result(&mut w, "a", ok);
            // Long enough ago, or not, for the bright flash to have faded.
            w.rows[0].since = Instant::now() - Duration::from_secs(age);
            styled_at(&w, 0, 100, 20, "●").unwrap()
        };
        assert_eq!(dot("bash", true, 5), GREEN);
        assert_eq!(dot("browser_click", true, 5), GREEN);
        assert_eq!(dot("read_file", true, 5), WHITE);
        assert_eq!(dot("browser_snapshot", true, 5), WHITE);
        assert_eq!(dot("bash", false, 5), RED);
        assert_eq!(dot("read_file", false, 5), RED);
        assert_ne!(dot("bash", true, 0), GREEN, "just arrived: still flashing");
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
            summary: false,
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
        // A summary's request costs money, but is not the size of the chat.
        w.apply(&EventPayload::Usage {
            input_tokens: 50_000,
            output_tokens: 90,
            cache_read_tokens: None,
            cost_usd: Some(0.07),
            summary: true,
        });
        assert_eq!((w.tokens, w.total_in), (Some(1_000), 73_000));
    }

    #[test]
    fn money_is_never_zero_when_the_model_has_no_price() {
        assert_eq!(money(0.0, true), "no price listed");
        assert_eq!(money(0.0, false), "$0.0000");
        assert_eq!(money(1.234, false), "$1.23");
    }
}
