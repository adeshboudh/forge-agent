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

use std::path::Path;

use forge::agent::events::{EventPayload, StopReason};
use forge::session::SessionError;
use forge::session::follow::Follower;
use forge::session::state::SessionState;
use forge::session::store::{check_id, log_path};
use forge::session::terminals::{TerminalInfo, TerminalRead};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::attach::keep_latest_run;
use crate::render::{describe, one_line, preview};

/// The approval dialog has a fixed size, so whether a request fits is a plain
/// question with a plain answer.
const DIALOG_WIDTH: u16 = 72;
const DIALOG_ROWS: usize = 14;
/// Columns left for the text after the dialog's border and padding.
const DIALOG_TEXT: usize = DIALOG_WIDTH as usize - 4;
/// Columns taken by the left label of a transcript row.
const LABEL: usize = 6;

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
}

#[derive(Debug)]
struct Question {
    id: String,
    tool: String,
    reason: String,
    /// Everything the call would do, wrapped to the dialog.
    body: Vec<String>,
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
/// What the pane keeps of one terminal's output. The session keeps more.
const TERM_KEEP: usize = 16 * 1024;

/// One of the session's terminals, as last seen. The text arrives in pieces,
/// each asked for from `next`.
struct TermView {
    id: u32,
    command: String,
    running: bool,
    exit: Option<u32>,
    next: u64,
    text: String,
}

/// A message longer than this cannot be typed. The socket takes 64 KiB a request.
const MAX_DRAFT: usize = 8000;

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
    /// What is being typed, and whether keys go into it. While composing, no
    /// letter is a command, so typing "yes" cannot approve anything.
    draft: String,
    composing: bool,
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
            composing: false,
            typing_to: None,
            term_line: String::new(),
            queued: Vec::new(),
            terms: Vec::new(),
            term_sel: 0,
            zoom: false,
            asking: Vec::new(),
            ended: None,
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
            EventPayload::ApprovalRequired {
                id,
                tool,
                args,
                reason,
            } => {
                self.push(Tone::Note, &format!("? {tool} wants to run: {reason}"));
                self.asking.push(Question {
                    id: id.clone(),
                    tool: one_line(tool, 60),
                    reason: one_line(reason, 200),
                    body: wrap_all(&preview(args), DIALOG_TEXT),
                });
            }
            EventPayload::ApprovalDecision { id, decision, .. } => {
                self.asking.retain(|q| &q.id != id);
                self.push(Tone::Note, &format!("  {decision:?}"));
            }
            EventPayload::RunEnd { reason } => {
                self.ended = Some(*reason);
                self.asking.clear();
                // Nothing will read them: the run is over.
                self.queued.clear();
                self.push(Tone::Note, &format!("run ended: {reason:?}"));
            }
            other => {
                let tone = match other {
                    EventPayload::ToolCall { .. } => Tone::Tool,
                    EventPayload::ToolResult { .. } | EventPayload::Error { .. } => Tone::Error,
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
                    next: 0,
                    text: String::new(),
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

    /// Where to read each terminal from.
    pub fn terminal_cursors(&self) -> Vec<(u32, u64)> {
        self.terms.iter().map(|t| (t.id, t.next)).collect()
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
        if read.lost {
            term.text.push_str("[... output missed ...]\n");
        }
        term.text.push_str(&read.text);
        if term.text.len() > TERM_KEEP {
            let mut cut = term.text.len() - TERM_KEEP;
            while !term.text.is_char_boundary(cut) {
                cut += 1;
            }
            term.text.drain(..cut);
        }
        term.next = read.next;
        term.running = read.running;
        term.exit = read.exit;
    }

    /// Keys while typing into a terminal. `None` means "not mine": scrolling,
    /// zoom and cancelling the session still work the same way.
    ///
    /// NAIVE, on purpose: a line at a time. Enter sends the line and its
    /// newline as one request. Sending each key would use a separate socket
    /// connection per key, which can arrive out of order (`ls` as `sl`); a
    /// persistent ordered stream would fix that, and is not built. Full-screen
    /// programs do not work in these terminals anyway (`TERM=dumb`).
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

    pub fn composing(&self) -> bool {
        self.composing
    }

    #[cfg(test)]
    pub fn draft_text(&self) -> &str {
        &self.draft
    }

    /// The loop calls this once the answer is on its way, so the dialog closes
    /// now rather than when the log catches up.
    pub fn answered(&mut self, id: &str) {
        self.asking.retain(|q| q.id != id);
    }

    /// Whether the first question can be read in full on this screen. A person
    /// must not approve what they cannot see (the CLI prints args in full for
    /// the same reason), so a request that does not fit can only be denied.
    fn fits(&self, screen: Size) -> bool {
        self.asking.first().is_some_and(|q| {
            q.body.len() <= DIALOG_ROWS
                && screen.width >= DIALOG_WIDTH + 2
                && screen.height as usize >= DIALOG_ROWS + 8
        })
    }

    pub fn on_key(&mut self, key: KeyEvent, screen: Size) -> Action {
        if self.typing_to.is_some()
            && let Some(action) = self.on_terminal_key(key)
        {
            return action;
        }
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc if self.composing => {
                self.composing = false;
                Action::None
            }
            _ if ctrl_c => Action::Back,
            // With a question open, what is typed is the reason for refusing it.
            KeyCode::Enter if self.composing && !self.draft.trim().is_empty() => {
                match self.asking.first() {
                    Some(question) => Action::Deny {
                        id: question.id.clone(),
                        reason: self.draft.clone(),
                    },
                    None => Action::Say {
                        text: self.draft.clone(),
                    },
                }
            }
            KeyCode::Backspace if self.composing => {
                self.draft.pop();
                Action::None
            }
            KeyCode::Char(c)
                if self.composing
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !c.is_control()
                    && self.draft.chars().count() < MAX_DRAFT =>
            {
                self.draft.push(c);
                Action::None
            }
            // Every other plain key is text while composing, not a command.
            KeyCode::Char(_) | KeyCode::Enter | KeyCode::Backspace if self.composing => {
                Action::None
            }
            KeyCode::Char('i') => {
                self.composing = true;
                Action::None
            }
            // Leaving never stops the session, even with a question open: it
            // waits, and anyone can answer it later.
            KeyCode::Char('q') | KeyCode::Esc => Action::Back,
            _ if ctrl_c => Action::Back,
            KeyCode::F(4) => Action::Cancel,
            KeyCode::Tab if !self.terms.is_empty() => {
                self.term_sel = (self.term_sel + 1) % self.terms.len();
                Action::None
            }
            KeyCode::F(3) if !self.terms.is_empty() && !self.composing => {
                self.typing_to = self.terms.get(self.term_sel).map(|t| t.id);
                Action::None
            }
            KeyCode::F(2) if !self.terms.is_empty() => {
                self.zoom = !self.zoom;
                Action::None
            }
            // Navigation keys only: the planned PTY pane will pass letters to
            // the program, so scrolling cannot take any of them.
            KeyCode::Up => self.scroll(true, 1),
            KeyCode::Down => self.scroll(false, 1),
            KeyCode::PageUp => self.scroll(true, page(screen)),
            KeyCode::PageDown => self.scroll(false, page(screen)),
            KeyCode::Home => self.scroll(true, usize::MAX / 2),
            KeyCode::End => self.scroll(false, usize::MAX / 2),
            KeyCode::Char('y') if self.fits(screen) => Action::Answer {
                id: self.asking[0].id.clone(),
                allow: true,
            },
            // Deny is always available, and is the default the dialog shows.
            KeyCode::Char('n') if !self.asking.is_empty() => Action::Answer {
                id: self.asking[0].id.clone(),
                allow: false,
            },
            _ => Action::None,
        }
    }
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
        Tone::You => Color::Cyan,
        Tone::Tool => Color::LightBlue,
        Tone::Note => Color::Magenta,
        Tone::Error => Color::Red,
    };
    Style::new().fg(color)
}

fn label(tone: Tone) -> &'static str {
    match tone {
        Tone::You => "you",
        Tone::Agent => "forge",
        _ => "",
    }
}

/// The last `height` screen rows of the transcript, built from the end so a
/// long log costs the same as a short one.
fn tail(rows: &[Row], width: usize, height: usize) -> Vec<Line<'static>> {
    let text_width = width.saturating_sub(LABEL).max(1);
    let mut out: Vec<Line<'static>> = Vec::new();
    for row in rows.iter().rev() {
        let pieces = wrap(&row.text, text_width);
        for (i, piece) in pieces.into_iter().enumerate().rev() {
            let tag = if i == 0 { label(row.tone) } else { "" };
            out.push(Line::from(vec![
                Span::styled(
                    format!("{tag:<LABEL$}"),
                    tone_style(row.tone).add_modifier(Modifier::BOLD),
                ),
                Span::styled(piece, tone_style(row.tone)),
            ]));
        }
        if out.len() >= height {
            break;
        }
    }
    out.reverse();
    let skip = out.len().saturating_sub(height);
    out.split_off(skip)
}

pub fn draw(frame: &mut Frame, area: Rect, watch: &Watch) {
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    draw_header(frame, header, watch);

    let title = match watch.back {
        0 => "Events".to_owned(),
        n => format!("Events · {n} newer rows below · End follows"),
    };
    let [body, input] = Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(body);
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
    let block = Block::bordered().title(title);
    let inner = block.inner(body);
    frame.render_widget(block, body);
    let shown = &watch.rows[..watch.rows.len() - watch.back];
    let lines = tail(shown, inner.width as usize, inner.height as usize);
    frame.render_widget(Paragraph::new(lines), inner);

    if let Some(question) = watch.asking.first() {
        draw_dialog(frame, area, watch, question);
    }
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
    let mut lines: Vec<&str> = term.text.split('\n').collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let shown: Vec<Line> = lines
        .iter()
        .rev()
        .take(inner.height as usize)
        .rev()
        .map(|l| Line::from(one_line(l, 400)))
        .collect();
    frame.render_widget(Paragraph::new(shown).block(block), area);
}

fn draw_input(frame: &mut Frame, area: Rect, watch: &Watch) {
    // Typing into a terminal says so first, and which one: a line typed for
    // the wrong place is the mistake worth preventing. The model's own writes
    // are not blocked while this is open, so it says that too.
    let (title, text, typing) = if let Some(id) = watch.typing_to {
        (
            format!(
                "Type to pty {id} · Enter sends the line · Ctrl-C interrupts · Esc stops · the model may type too"
            ),
            &watch.term_line,
            true,
        )
    } else if watch.composing && watch.has_question() {
        (
            "Why? · Enter denies the request and sends this · Esc stops typing".to_owned(),
            &watch.draft,
            true,
        )
    } else if watch.composing {
        (
            "Message · Enter sends · Esc stops typing".to_owned(),
            &watch.draft,
            true,
        )
    } else {
        ("Message · i to type".to_owned(), &watch.draft, false)
    };
    let block = Block::bordered().title(title);
    let room = block.inner(area).width.saturating_sub(1) as usize;
    // The end of the draft, which is where the cursor is.
    let clean = one_line(text, MAX_DRAFT);
    let skip = clean.chars().count().saturating_sub(room);
    let mut shown: String = clean.chars().skip(skip).collect();
    if typing {
        shown.push('▏');
    }
    frame.render_widget(Paragraph::new(shown).block(block), area);
}

fn draw_header(frame: &mut Frame, area: Rect, watch: &Watch) {
    let dim = Style::new().fg(Color::DarkGray);
    let left = Line::from(vec![
        Span::styled(
            "forge",
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" · watching ", dim),
        Span::raw(one_line(&watch.id, 40)),
    ]);
    let (text, color) = match (watch.ended, watch.state) {
        (Some(reason), _) => (format!("ended: {reason:?}"), Color::DarkGray),
        (None, Some(SessionState::Interrupted)) => (
            "interrupted: nothing is running it".to_owned(),
            Color::Yellow,
        ),
        (None, Some(SessionState::WaitingApproval)) => {
            ("waiting approval".to_owned(), Color::Yellow)
        }
        (None, Some(state)) => (state.label().to_owned(), Color::Green),
        (None, None) => (String::new(), Color::Reset),
    };
    let mut right = vec![Span::styled(text, Style::new().fg(color))];
    if !watch.queued.is_empty() {
        right.push(Span::styled(" · ", dim));
        right.push(Span::styled(
            format!("{} queued", watch.queued.len()),
            Style::new().fg(Color::Cyan),
        ));
    }
    if let Some(notice) = &watch.notice {
        right.push(Span::styled(" · ", dim));
        right.push(Span::styled(
            one_line(notice, 60),
            Style::new().fg(Color::Yellow),
        ));
    }
    frame.render_widget(Paragraph::new(left), area);
    frame.render_widget(
        Paragraph::new(Line::from(right)).alignment(Alignment::Right),
        area,
    );
}

fn draw_dialog(frame: &mut Frame, area: Rect, watch: &Watch, question: &Question) {
    let fits = watch.fits(frame.area().as_size());
    let body_rows = if fits { question.body.len() } else { 2 };
    let height = (body_rows + 6) as u16;
    let width = DIALOG_WIDTH.min(area.width);
    let dialog = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height: height.min(area.height),
    };
    let key = Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                question.tool.clone(),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" wants to run: "),
            Span::styled(question.reason.clone(), Style::new().fg(Color::Yellow)),
        ]),
        Line::raw(""),
    ];
    if fits {
        lines.extend(question.body.iter().cloned().map(Line::raw));
    } else {
        lines.push(Line::raw(
            "It does not fit on this screen, so it can only be denied.",
        ));
        lines.push(Line::raw(format!(
            "Read it with: forge attach {}",
            one_line(&watch.id, 40)
        )));
    }
    lines.push(Line::raw(""));
    let mut choices = Vec::new();
    if fits {
        choices.push(Span::styled(" y ", key));
        choices.push(Span::raw(" allow   "));
    }
    choices.push(Span::styled(" n ", key));
    choices.push(Span::raw(" deny (default)   "));
    choices.push(Span::styled(" i ", key));
    choices.push(Span::raw(" deny and say why"));
    lines.push(Line::from(choices));

    frame.render_widget(Clear, dialog);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title("Approval")
                .border_style(Style::new().fg(Color::Yellow)),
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
            composing: false,
            typing_to: None,
            term_line: String::new(),
            queued: Vec::new(),
            terms: Vec::new(),
            term_sel: 0,
            zoom: false,
            asking: Vec::new(),
            ended: None,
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
        terminal.draw(|f| draw(f, f.area(), w)).unwrap();
        text(terminal.backend().buffer())
    }

    #[test]
    fn y_allows_and_n_denies_the_open_question() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "make"}));
        assert_eq!(
            w.on_key(press(KeyCode::Char('y')), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: true
            }
        );
        assert_eq!(
            w.on_key(press(KeyCode::Char('n')), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: false
            }
        );
    }

    #[test]
    fn with_no_question_open_y_and_n_do_nothing() {
        let mut w = watch();
        assert_eq!(w.on_key(press(KeyCode::Char('y')), BIG), Action::None);
        assert_eq!(w.on_key(press(KeyCode::Char('n')), BIG), Action::None);
    }

    #[test]
    fn a_request_too_long_to_read_can_only_be_denied() {
        let mut w = watch();
        require(&mut w, "c1", json!({"content": "line\n".repeat(40)}));
        assert_eq!(w.on_key(press(KeyCode::Char('y')), BIG), Action::None);
        assert_eq!(
            w.on_key(press(KeyCode::Char('n')), BIG),
            Action::Answer {
                id: "c1".into(),
                allow: false
            }
        );
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("can only be denied"));
        assert!(
            !shown.contains(" y "),
            "no allow button when it cannot be allowed"
        );
    }

    #[test]
    fn a_screen_too_small_for_the_dialog_cannot_allow() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "make"}));
        let small = Size {
            width: 60,
            height: 12,
        };
        assert_eq!(w.on_key(press(KeyCode::Char('y')), small), Action::None);
    }

    #[test]
    fn leaving_and_cancelling_are_different_keys() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "make"}));
        assert_eq!(w.on_key(press(KeyCode::Char('q')), BIG), Action::Back);
        assert_eq!(w.on_key(press(KeyCode::Esc), BIG), Action::Back);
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
        assert_eq!(w.on_key(press(KeyCode::Char('i')), SCREEN), Action::None);
        assert!(w.composing());
        // y, n and q are all letters here, not commands.
        type_text(&mut w, "yes no quit");
        assert_eq!(w.draft, "yes no quit");
        assert_eq!(w.asking.len(), 1, "the question is still open");
    }

    #[test]
    fn with_a_question_open_enter_denies_it_with_the_typed_reason() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "rm -r build"}));
        assert!(screen(&w, 100, 30).contains("deny and say why"));
        w.on_key(press(KeyCode::Char('i')), SCREEN);
        type_text(&mut w, "use make clean");
        assert_eq!(
            w.on_key(press(KeyCode::Enter), SCREEN),
            Action::Deny {
                id: "c1".into(),
                reason: "use make clean".into()
            }
        );
        assert!(screen(&w, 100, 30).contains("Why?"));
    }

    #[test]
    fn enter_sends_the_draft_and_it_stays_until_the_session_accepts_it() {
        let mut w = watch();
        w.on_key(press(KeyCode::Char('i')), SCREEN);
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
    fn esc_stops_typing_and_keeps_the_draft_and_the_commands_come_back() {
        let mut w = watch();
        require(&mut w, "c1", json!({"command": "ls"}));
        w.on_key(press(KeyCode::Char('i')), SCREEN);
        type_text(&mut w, "half");
        w.on_key(press(KeyCode::Esc), SCREEN);
        assert!(!w.composing());
        assert_eq!(w.draft, "half");
        assert!(matches!(
            w.on_key(press(KeyCode::Char('n')), SCREEN),
            Action::Answer { allow: false, .. }
        ));
    }

    #[test]
    fn control_keys_are_not_typed_and_ctrl_c_still_leaves() {
        let mut w = watch();
        w.on_key(press(KeyCode::Char('i')), SCREEN);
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

    fn read(text: &str, next: u64) -> Option<TerminalRead> {
        Some(TerminalRead {
            text: text.into(),
            next,
            lost: false,
            running: true,
            exit: None,
        })
    }

    #[test]
    fn a_terminal_appears_as_a_strip_with_what_it_printed() {
        let mut w = watch();
        assert!(!screen(&w, 100, 30).contains("pty"));
        w.terminals_listed(vec![info(1, "npm test")]);
        w.terminal_read(1, read("PASS a.test\nFAIL b.test\n", 24));
        let shown = screen(&w, 100, 30);
        assert!(shown.contains("pty 1 · running · npm test"), "{shown}");
        assert!(shown.contains("FAIL b.test"), "{shown}");
        assert_eq!(w.terminal_cursors(), [(1, 24)], "the next read starts here");
        // New output is appended to what is there.
        w.terminal_read(1, read("PASS c.test\n", 36));
        assert!(screen(&w, 100, 30).contains("PASS c.test"));
        assert!(screen(&w, 100, 30).contains("FAIL b.test"));
    }

    #[test]
    fn tab_cycles_terminals_and_f2_gives_one_the_whole_pane() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "one"), info(2, "two")]);
        w.terminal_read(2, read("from-two\n", 9));
        assert!(screen(&w, 100, 30).contains("pty 1"));
        w.on_key(press(KeyCode::Tab), SCREEN);
        let shown = screen(&w, 100, 30);
        assert!(
            shown.contains("pty 2") && shown.contains("from-two"),
            "{shown}"
        );
        w.on_key(press(KeyCode::Tab), SCREEN);
        assert!(screen(&w, 100, 30).contains("pty 1"), "wraps around");

        assert!(screen(&w, 100, 30).contains("Events"));
        w.on_key(press(KeyCode::F(2)), SCREEN);
        assert!(
            !screen(&w, 100, 30).contains("Events"),
            "the strip took the pane"
        );
        w.on_key(press(KeyCode::F(2)), SCREEN);
        assert!(screen(&w, 100, 30).contains("Events"));
    }

    #[test]
    fn a_terminal_that_is_gone_leaves_and_so_does_the_zoom() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "one"), info(2, "two")]);
        w.on_key(press(KeyCode::F(2)), SCREEN);
        w.terminal_read(2, None);
        assert_eq!(w.terminal_cursors().len(), 1);
        w.terminals_listed(vec![]);
        assert!(!w.has_terminals());
        assert!(
            screen(&w, 100, 30).contains("Events"),
            "zoom does not outlive the terminals"
        );
    }

    #[test]
    fn missed_output_is_marked_and_old_output_is_dropped_from_the_front() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "chatty")]);
        w.terminal_read(
            1,
            Some(TerminalRead {
                text: "after-the-gap\n".into(),
                next: 99,
                lost: true,
                running: true,
                exit: None,
            }),
        );
        let shown = screen(&w, 100, 30);
        assert!(
            shown.contains("output missed") && shown.contains("after-the-gap"),
            "{shown}"
        );

        let long = "x".repeat(TERM_KEEP);
        w.terminal_read(1, read(&format!("{long}\nthe-end\n"), 200));
        assert!(w.terms[0].text.len() <= TERM_KEEP);
        assert!(w.terms[0].text.ends_with("the-end\n"), "the newest is kept");
    }

    #[test]
    fn a_program_cannot_inject_terminal_control_sequences_through_its_output() {
        let mut w = watch();
        w.terminals_listed(vec![info(1, "evil")]);
        w.terminal_read(1, read("\u{1b}[2Jhi\u{202e}\n", 5));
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
        w.on_key(press(KeyCode::Char('i')), SCREEN);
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
        assert!(shown.contains("deny (default)"));
    }
}
