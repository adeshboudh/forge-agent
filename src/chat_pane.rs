//! The workspace chat pane (ticket #8).
//!
//! The chat is a layout leaf with no PTY (`PaneKind::Chat` in `server.rs`):
//! the tree holds only ids, the server tracks which ids are chat, and this
//! module is the client side -- transcript, input, approvals, slash commands
//! and the `/connect` flow. The runtime never sees terminal code (boundary 1):
//! this only renders `Event`s into ratatui text, mirroring `src/render.rs`
//! ideas (cleaning, previews) but never writing to stdout.
//!
//! How other systems do it (read for `docs/notes/chat-pane.md`): pi keeps a
//! single input queue drained at turn boundaries; Codex steers mid-turn by
//! cancelling the stream. We drain like pi (server `say` queues until the next
//! turn, `cancel` clears the queue) and deny-with-reason like the old watch
//! pane: `say` the reason first, wait for its ack, then `approve(false)`, so
//! the reason cannot arrive a turn late (`docs/notes/pty-pane.md` race).
//!
//! NAIVE: single-line input with end-only editing (no arrow keys, no history);
//! full transcript kept in memory (bounded) with no scrollback view yet
//! (mouse wheel is ticket #9); one chat per space; connect flow runs the same
//! `Connections` code as the line chat via channels.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::{Notify, mpsc};

use crate::agent::events::{Event, EventPayload};
use crate::chat_shared::{Accounts, Connections, Input, Live};

/// What the chat pane understands. Mirrors the line chat's `/help`, plus
/// `/new` (spaces own sessions, old ones stay resumable).
pub const HELP: &str = "\
commands:
  /help      show this
  /connect   add a provider: pick one, paste its key (hidden), choose a model
             (/login is the same). Takes effect at once.
  /logout    forget a provider's stored key
  /new [msg] start another session (old ones stay resumable); with a message,
             it becomes the first message of the new session
anything else is sent to the agent. Ctrl-C stops the current run, not the app.";

/// Model and file text can contain escape sequences; drop controls (except
/// newline/tab) before showing, like `src/render.rs`.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// Everything acted on, in full: a person cannot approve what they cannot see.
/// Control chars shown escaped, not dropped, so nothing hides. Mirrors
/// `src/render.rs::preview`.
fn preview(args: &serde_json::Value) -> String {
    let visible = |text: &str| -> String {
        text.chars()
            .map(|c| match c {
                '\n' | '\t' => c.to_string(),
                c if c.is_control() => c.escape_default().to_string(),
                c => c.to_string(),
            })
            .collect()
    };
    let Some(fields) = args.as_object() else {
        return visible(&args.to_string());
    };
    let mut out = Vec::new();
    for (name, value) in fields {
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        out.push(format!("  {}:", visible(name)));
        out.extend(visible(&text).split('\n').map(|l| format!("  | {l}")));
    }
    out.join("\n")
}

/// One event as pane lines. Mirrors `src/render.rs::describe` (same ordering
/// guarantees: deltas stream, approvals show full args, failures show).
fn describe(payload: &EventPayload) -> Vec<String> {
    match payload {
        EventPayload::UserMessage { text } => vec![format!("> {}", clean(text))],
        EventPayload::AssistantDelta { text } => vec![format!("<delta>{}", clean(text))],
        EventPayload::AssistantMessage { text, .. } => vec![clean(text)],
        EventPayload::ApprovalRequired {
            tool, args, reason, ..
        } => vec![
            format!("\n{} wants to run: {}", clean(tool), clean(reason)),
            preview(args),
        ],
        EventPayload::ToolCall { tool, args, .. } => {
            let args: String = args.to_string().chars().take(200).collect();
            vec![format!("> {} {}", clean(tool), clean(&args))]
        }
        EventPayload::ToolResult {
            ok: false, error, ..
        } => {
            let start: Vec<&str> = error.as_deref().unwrap_or("").lines().take(5).collect();
            vec![format!("  failed: {}", clean(&start.join("\n  ")))]
        }
        EventPayload::ContextPruned { ids } => {
            vec![format!("context: removed {} old tool results", ids.len())]
        }
        EventPayload::ContextCheckpoint { .. } => {
            vec!["context: summarized the earlier conversation".into()]
        }
        EventPayload::Error { message, .. } => vec![format!("error: {}", clean(message))],
        EventPayload::RunEnd { reason } => vec![format!("stopped: {reason:?}")],
        EventPayload::RunStart { .. }
        | EventPayload::ToolResult { .. }
        | EventPayload::ProjectInstructions { .. }
        | EventPayload::SkillManifest { .. }
        | EventPayload::ContextReminder { .. }
        | EventPayload::ToolOutput { .. }
        | EventPayload::ApprovalDecision { .. }
        | EventPayload::Usage { .. } => Vec::new(),
    }
}

/// What `cargo test` prints for ordering: `run.start user.message ...`.
pub fn trace_types(events: &[Event]) -> String {
    events
        .iter()
        .map(|e| {
            serde_json::to_value(&e.payload)
                .ok()
                .and_then(|v| v.get("type")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| "?".into())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// An approval waiting for an answer.
#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub id: String,
    pub tool: String,
    pub args: serde_json::Value,
    pub reason: String,
}

/// What typing Enter did: the loop executes the server calls.
#[derive(Debug)]
pub enum Submitted {
    /// A normal message (or `/new <msg>`): the loop starts or says.
    Message(String),
    /// `y`/`n`/reason while an approval is open.
    ApprovalAnswer(String),
    /// A line for a running `/connect` flow (loop forwards to it).
    ConnectInput(String),
    /// A slash command the pane handled itself (help, unknown) or started
    /// (connect/logout/new). The loop acts on the `Effect`.
    Slash(Effect),
}

/// Server calls the loop must make after an Enter.
#[derive(Debug)]
pub enum Effect {
    None,
    StartConnect(String),
    Logout(String),
    New(Option<String>),
}

/// One space's chat. No I/O here: the loop polls `subscribe` and calls
/// `apply_events`; this only turns bytes into submissions and events into
/// lines, so it is testable without a socket.
pub struct ChatState {
    pub space: String,
    pub session: Option<String>,
    pub offset: u64,
    pub transcript: Vec<String>,
    pub input: String,
    /// Whether the current input must not echo (a key during `/connect`).
    pub secret: bool,
    pub connect: Option<ConnectFlow>,
    pub pending_approval: Option<PendingApproval>,
    pub decided: HashSet<String>,
    pub last_done: bool,
    streaming: String,
}

impl ChatState {
    pub fn new(space: String) -> Self {
        Self {
            space,
            session: None,
            offset: 0,
            transcript: Vec::new(),
            input: String::new(),
            secret: false,
            connect: None,
            pending_approval: None,
            decided: HashSet::new(),
            last_done: true,
            streaming: String::new(),
        }
    }

    pub fn reset_for_session(&mut self, session: Option<String>) {
        self.session = session;
        self.offset = 0;
        self.transcript.clear();
        self.input.clear();
        self.secret = false;
        self.pending_approval = None;
        self.decided.clear();
        self.last_done = true;
        self.streaming.clear();
    }

    pub fn push(&mut self, line: String) {
        for part in line.split('\n') {
            self.transcript.push(part.to_owned());
        }
        // NAIVE: bounded in memory; scrollback view is ticket #9.
        const MAX: usize = 500;
        if self.transcript.len() > MAX {
            let drop = self.transcript.len() - MAX;
            self.transcript.drain(..drop);
        }
    }

    /// Events from `subscribe`, in order. Updates the transcript, the pending
    /// approval and the decided set. `done` is whether the latest run ended.
    pub fn apply_events(&mut self, events: &[Event], done: bool) {
        self.last_done = done;
        for event in events {
            match &event.payload {
                EventPayload::ApprovalDecision { id, .. } => {
                    self.decided.insert(id.clone());
                    if self.pending_approval.as_ref().is_some_and(|p| &p.id == id) {
                        self.pending_approval = None;
                    }
                }
                EventPayload::ApprovalRequired {
                    id,
                    tool,
                    args,
                    reason,
                } => {
                    if !self.decided.contains(id) && self.pending_approval.is_none() {
                        self.pending_approval = Some(PendingApproval {
                            id: id.clone(),
                            tool: tool.clone(),
                            args: args.clone(),
                            reason: reason.clone(),
                        });
                    }
                    for line in describe(&event.payload) {
                        self.push(line);
                    }
                }
                EventPayload::AssistantDelta { text } => {
                    self.streaming.push_str(&clean(text));
                    // Show the stream in place: update the last line if it is
                    // the stream, else start one.
                    let shown = self.streaming.clone();
                    if self
                        .transcript
                        .last()
                        .is_some_and(|l| l.starts_with("[stream] "))
                    {
                        let last = self.transcript.last_mut().expect("just checked");
                        *last = format!("[stream] {shown}");
                    } else {
                        self.push(format!("[stream] {shown}"));
                    }
                }
                EventPayload::AssistantMessage { .. } => {
                    self.streaming.clear();
                    // Replace a live stream line with the final text so the
                    // pane does not show both.
                    if self
                        .transcript
                        .last()
                        .is_some_and(|l| l.starts_with("[stream] "))
                    {
                        self.transcript.pop();
                    }
                    for line in describe(&event.payload) {
                        self.push(line);
                    }
                }
                _ => {
                    for line in describe(&event.payload) {
                        self.push(line);
                    }
                }
            }
        }
        self.offset += events.len() as u64;
        // A finished stream with no final message (cancel) still clears.
        if done {
            self.streaming.clear();
        }
    }

    /// Whether a session run is in flight (so Enter says instead of starts).
    pub fn running(&self) -> bool {
        self.session.is_some() && !self.last_done && self.pending_approval.is_none()
    }

    /// Feed raw bytes from the focused chat pane. Returns `Some` on Enter.
    /// Ctrl-C (0x03) is not consumed here: the loop cancels the run.
    pub fn on_bytes(&mut self, bytes: &[u8]) -> Option<Submitted> {
        // Single-byte edits first; anything else is text (UTF-8, possibly
        // multi-byte from one key). NAIVE: no arrow-key editing, end only.
        if bytes == [0x7f] {
            if self.connect.is_some() {
                self.input.pop();
                if let Some(flow) = &self.connect {
                    self.secret = flow.is_secret.load(Ordering::SeqCst);
                }
            } else {
                self.input.pop();
            }
            return None;
        }
        if bytes == [0x1b] {
            self.input.clear();
            return None;
        }
        if bytes == *b"\r" || bytes == *b"\n" {
            let line = std::mem::take(&mut self.input);
            if self.connect.is_some() {
                if !self.secret {
                    self.push(format!("> {line}"));
                }
                return Some(Submitted::ConnectInput(line));
            }
            if line.is_empty() {
                return None;
            }
            // An open approval eats the next line: `y` approves,
            // anything else denies with that text as the reason
            // (`n` alone denies without one).
            if self.pending_approval.is_some() {
                self.push(format!("> {line}"));
                return Some(Submitted::ApprovalAnswer(line));
            }
            if let Some(command) = line.strip_prefix('/') {
                return Some(Submitted::Slash(self.slash(command)));
            }
            return Some(Submitted::Message(line));
        }
        // Text: ignore controls (arrows arrive as escape sequences).
        let text = String::from_utf8_lossy(bytes);
        if text.chars().all(|c| !c.is_control()) {
            self.input.push_str(&text);
        }
        if self.connect.is_some()
            && let Some(flow) = &self.connect
        {
            self.secret = flow.is_secret.load(Ordering::SeqCst);
        }
        None
    }

    fn slash(&mut self, command: &str) -> Effect {
        let (name, args) = command
            .split_once(char::is_whitespace)
            .map_or((command, ""), |(n, a)| (n, a.trim()));
        match name {
            "help" => {
                self.push(HELP.to_owned());
                Effect::None
            }
            "connect" | "login" => Effect::StartConnect(args.to_owned()),
            "logout" => Effect::Logout(args.to_owned()),
            "new" => {
                let msg = args.trim();
                Effect::New(if msg.is_empty() {
                    None
                } else {
                    Some(msg.to_owned())
                })
            }
            other => {
                self.push(format!("unknown command /{other}. Try /help."));
                Effect::None
            }
        }
    }

    /// Lines to draw in a chat pane rectangle: transcript tail, an approval
    /// dialog when open, and the input line. `width` truncates long lines.
    pub fn draw_lines(&self, height: usize, width: usize) -> Vec<Line<'static>> {
        let mut out: Vec<Line> = Vec::new();
        let take = height.saturating_sub(3).max(1);
        let start = self.transcript.len().saturating_sub(take);
        for line in &self.transcript[start..] {
            out.push(Line::from(Span::raw(truncate(line, width))));
        }
        if let Some(approval) = &self.pending_approval {
            out.push(Line::from(Span::styled(
                truncate(
                    &format!(
                        "approve {}? ({}): type y, or n / reason + Enter",
                        approval.tool, approval.reason
                    ),
                    width,
                ),
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            )));
        }
        if let Some(flow) = &self.connect {
            let _ = flow;
            out.push(Line::from(Span::styled(
                truncate("-- /connect (Ctrl-C cancels) --", width),
                Style::new().fg(Color::Cyan),
            )));
        }
        let shown = if self.secret {
            String::new()
        } else {
            self.input.clone()
        };
        out.push(Line::from(vec![
            Span::styled("> ", Style::new().fg(Color::Cyan)),
            Span::raw(truncate(&shown, width.saturating_sub(2))),
        ]));
        out
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// A background `/connect` run: the same `Connections` flow as the line chat,
/// fed by channels so the TUI stays responsive. Key entry sets `is_secret`,
/// which the pane reads to stop echoing.
pub struct ConnectFlow {
    pub line_tx: mpsc::UnboundedSender<String>,
    pub secret_tx: mpsc::UnboundedSender<String>,
    pub output_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    pub is_secret: Arc<AtomicBool>,
    pub interrupt: Arc<Notify>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl ConnectFlow {
    pub fn start(state_dir: std::path::PathBuf, args: String) -> Self {
        let (line_tx, line_rx) = mpsc::unbounded_channel::<String>();
        let (secret_tx, secret_rx) = mpsc::unbounded_channel::<String>();
        let (output_tx, output_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let is_secret = Arc::new(AtomicBool::new(false));
        let interrupt = Arc::new(Notify::new());
        let flag = is_secret.clone();
        let stop = interrupt.clone();
        let prompt_tx = output_tx.clone();
        let handle = tokio::spawn(async move {
            let mut input = ChannelInput {
                line_rx,
                secret_rx,
                is_secret: flag,
                interrupt: stop.clone(),
                prompt_tx,
            };
            let mut out = ChannelWriter { tx: output_tx };
            let mut flow = Connections::new(state_dir, |name| std::env::var(name).ok(), Live);
            let _ = flow.connect(&args, &mut input, &mut out, &stop).await;
        });
        Self {
            line_tx,
            secret_tx,
            output_rx,
            is_secret,
            interrupt,
            handle: Some(handle),
        }
    }

    /// A line the person typed while connecting: to the secret box when a key
    /// is asked for, else to the normal one.
    pub fn send_line(&self, line: String) {
        if self.is_secret.load(Ordering::SeqCst) {
            let _ = self.secret_tx.send(line);
        } else {
            let _ = self.line_tx.send(line);
        }
    }

    pub fn cancel(&self) {
        self.interrupt.notify_waiters();
    }
}

impl Drop for ConnectFlow {
    fn drop(&mut self) {
        self.interrupt.notify_waiters();
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

struct ChannelInput {
    line_rx: mpsc::UnboundedReceiver<String>,
    secret_rx: mpsc::UnboundedReceiver<String>,
    is_secret: Arc<AtomicBool>,
    interrupt: Arc<Notify>,
    prompt_tx: mpsc::UnboundedSender<Vec<u8>>,
}

impl Input for ChannelInput {
    async fn next_line(&mut self) -> Option<String> {
        self.is_secret.store(false, Ordering::SeqCst);
        tokio::select! {
            biased;
            () = self.interrupt.notified() => None,
            line = self.line_rx.recv() => line,
        }
    }

    async fn next_secret(&mut self, prompt: &str) -> Result<Option<String>, String> {
        self.is_secret.store(true, Ordering::SeqCst);
        // Show the prompt (it says input is hidden) through the same output
        // the flow's writes use; the pane drains it into the transcript.
        // The key itself travels only the secret channel and is never pushed.
        let _ = self.prompt_tx.send(prompt.as_bytes().to_vec());
        tokio::select! {
            biased;
            () = self.interrupt.notified() => {
                self.is_secret.store(false, Ordering::SeqCst);
                Ok(None)
            }
            secret = self.secret_rx.recv() => {
                self.is_secret.store(false, Ordering::SeqCst);
                Ok(secret)
            }
        }
    }
}

struct ChannelWriter {
    tx: mpsc::UnboundedSender<Vec<u8>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let _ = self.tx.send(bytes.to_vec());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Drain a connect flow's output into the transcript. Non-blocking: takes
/// everything queued now.
pub fn drain_connect(state: &mut ChatState) {
    let Some(flow) = state.connect.as_mut() else {
        return;
    };
    while let Ok(bytes) = flow.output_rx.try_recv() {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        // The key prompt mentions hidden input; show it, but never the key
        // itself (keys only travel the secret channel and are never pushed).
        for line in text.split('\n') {
            if !line.is_empty() {
                state.transcript.push(truncate(line, 200));
            }
        }
    }
    state.secret = flow.is_secret.load(Ordering::SeqCst);
    if flow.handle.as_ref().is_some_and(|h| h.is_finished()) {
        state.connect = None;
        state.secret = false;
        state.push("connect flow ended. Type a message to start.".into());
    }
}

/// Decide an approval answer line: `y`/`yes` approves; anything else denies,
/// with the line as the reason unless it is a bare `n`/`no`.
pub fn approval_answer(line: &str) -> (bool, Option<String>) {
    match line.trim().to_lowercase().as_str() {
        "y" | "yes" | "approve" => (true, None),
        "n" | "no" | "deny" => (false, None),
        other => (false, Some(other.to_owned())),
    }
}

/// Whether the first run has no key and must open `/connect` (ticket #8).
/// Same precedence as the line chat's startup: the selected provider (or
/// meta), its env var if set, else the stored key. `state_dir` is
/// `~/.forge-agent`, like the server's.
pub fn needs_key(state_dir: &std::path::Path) -> bool {
    use crate::providers::catalog::find;
    use crate::providers::credentials::{Credentials, Resolved, resolve_key};
    use crate::providers::selection::Selection;
    let selected = Selection::in_dir(state_dir).selected().ok().flatten();
    let id = selected.as_ref().map_or("meta", |s| s.provider.as_str());
    let Some(provider) = find(id) else {
        return true;
    };
    match resolve_key(
        provider,
        |name| std::env::var(name).ok(),
        &Credentials::in_dir(state_dir),
    ) {
        Ok(Resolved::Missing) => true,
        Ok(_) => false,
        Err(_) => true,
    }
}

/// Manages one chat per space.
#[derive(Default)]
pub struct ChatManager {
    chats: HashMap<String, ChatState>,
}

impl ChatManager {
    pub fn for_space(&mut self, space: &str) -> &mut ChatState {
        self.chats
            .entry(space.to_owned())
            .or_insert_with(|| ChatState::new(space.to_owned()))
    }

    pub fn get(&self, space: &str) -> Option<&ChatState> {
        self.chats.get(space)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::events::ApprovalChoice;
    use crate::agent::events::EventPayload;

    fn event(payload: EventPayload) -> Event {
        Event {
            seq: 0,
            ts: String::new(),
            turn: 1,
            payload,
        }
    }

    #[test]
    fn streaming_replaces_itself_with_the_final_message() {
        let mut chat = ChatState::new("s".into());
        chat.apply_events(
            &[
                event(EventPayload::AssistantDelta { text: "hel".into() }),
                event(EventPayload::AssistantDelta { text: "lo".into() }),
            ],
            false,
        );
        assert!(chat.transcript.last().unwrap().contains("hello"));
        chat.apply_events(
            &[event(EventPayload::AssistantMessage {
                text: "hello".into(),
                is_final: true,
            })],
            true,
        );
        // One final line, not a stream plus a final.
        assert_eq!(
            chat.transcript
                .iter()
                .filter(|l| l.contains("hello"))
                .count(),
            1
        );
    }

    #[test]
    fn approval_waits_and_clears_on_decision() {
        let mut chat = ChatState::new("s".into());
        chat.apply_events(
            &[event(EventPayload::ApprovalRequired {
                id: "c1".into(),
                tool: "bash".into(),
                args: serde_json::json!({"command": "rm -rf /"}),
                reason: "run it".into(),
            })],
            false,
        );
        assert_eq!(chat.pending_approval.as_ref().unwrap().id, "c1");
        // The dangerous args are shown in full.
        assert!(chat.transcript.join("\n").contains("rm -rf /"));
        chat.apply_events(
            &[event(EventPayload::ApprovalDecision {
                id: "c1".into(),
                decision: ApprovalChoice::Allow,
                remembered: false,
            })],
            false,
        );
        assert!(chat.pending_approval.is_none());
        assert!(chat.decided.contains("c1"));
    }

    #[test]
    fn y_approves_and_anything_else_denies_with_it_as_reason() {
        assert_eq!(approval_answer("y"), (true, None));
        assert_eq!(approval_answer("n"), (false, None));
        assert_eq!(
            approval_answer("use /tmp instead"),
            (false, Some("use /tmp instead".into()))
        );
    }

    #[test]
    fn slash_parses_and_help_lists_connect_login_logout_new() {
        let mut chat = ChatState::new("s".into());
        let Effect::None = chat.slash("help") else {
            panic!("help");
        };
        assert!(chat.transcript.join("\n").contains("/connect"));
        assert!(chat.transcript.join("\n").contains("/new"));
        assert!(matches!(
            chat.slash("connect openai"),
            Effect::StartConnect(_)
        ));
        assert!(matches!(chat.slash("login"), Effect::StartConnect(_)));
        assert!(matches!(chat.slash("logout groq"), Effect::Logout(_)));
        assert!(matches!(chat.slash("new hello"), Effect::New(Some(_))));
        assert!(matches!(chat.slash("new"), Effect::New(None)));
    }
}
