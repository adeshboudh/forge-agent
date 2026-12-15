//! One per-user forge server (ticket #3, ADR 0001): it owns spaces and shells and
//! answers clients over a Unix socket.
//!
//! The problem this solves: shells must outlive the terminal, and the person
//! and the agent must read the same screen. The earlier design
//! (`session::control`) put one listener in each session worker; here one
//! long-lived process holds every space, so closing the last client changes
//! nothing and closing the last space stops the server.
//!
//! Protocol: one JSON request per line, one JSON reply per line, the same
//! shape as `session::control` (`op`/`reply` tags, snake case). Every request
//! gets a reply, including malformed ones, so a client that waits for an
//! answer can never hang on a skipped line.
//!
//! Layout (ticket #5): each space holds tabs, each tab a binary split tree of
//! panes (see `crate::tree`, which owns the rules with no I/O). Splitting,
//! resizing and closing recompute rectangles and resize the real PTYs to
//! match, so `stty size` inside a pane agrees with the layout the client
//! draws. One client at a time is the controlling client: it sets sizes, a
//! second one taking over detaches the first, and session ids ride along as
//! plain data until ticket #4 hosts the loops.
//!
//! NAIVE: IDs are counters (a restart reuses them, but nothing persists yet),
//! and input is UTF-8 text (raw keys and mouse wait for the TUI in ticket #6).
//! The server never touches the agent loop (ticket #4). Overlap detection is
//! exact path equality: `/tmp` and `/tmp/` count as different folders until a
//! later ticket canonicalises. The legacy `CreatePane`/`ClosePane` ops bypass
//! the controlling-client check so the ticket #3 tests keep passing without
//! taking control; the TUI (ticket #6) uses the tab ops, which are gated.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::agent::events::Event;
use crate::pane::{FormattedCell, InputSource, Pane, PaneSpec, Snapshot};
use crate::pane_kinds::{self, AgentConfig, PaneKindInfo};
use crate::pane_tools::{AgentPanes, TabSummary, check_agent_write};
use crate::server_sessions::{SessionHost, SessionInfo};
use crate::sub_agents::mark_if_agent;
use crate::tree::{Direction, Node, SpaceLayout};

/// A request fits on one line; this bounds what a confused client can make
/// the server buffer. Same value as `session::control`.
const MAX_REQUEST_BYTES: u64 = 64 * 1024;

/// A reply is a snapshot or a space list; this bounds what a confused server
/// can make a client buffer. Same value as `session::control`.
const MAX_REPLY_BYTES: u64 = 1024 * 1024;

/// How long `ensure_running` waits for a freshly started daemon to listen.
const START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const START_POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// The server could not do what was asked. Fatal to the request, never to
/// the server: every variant below becomes a `Reply::Error`, never a panic.
#[derive(Debug)]
pub struct ServerError(pub String);

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "server: {}", self.0)
    }
}

impl std::error::Error for ServerError {}

/// One client request. `force` on the closing ops is the client's answer to
/// "are you sure": the TUI asks the person when shells are live (parent spec,
/// lifecycle), the server only reports them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    CreateSpace {
        folder: String,
    },
    ListSpaces,
    CreatePane {
        space: String,
        program: String,
        args: Vec<String>,
        rows: u16,
        cols: u16,
    },
    SendInput {
        space: String,
        pane: String,
        data: String,
        /// Who typed it: the person (TUI client) or the agent (pane tools).
        /// Defaults to the person so older clients keep today's behavior.
        #[serde(default)]
        source: InputSource,
    },
    ReadSnapshot {
        space: String,
        pane: String,
        tail_lines: usize,
    },
    /// The visible screen as drawable cells for the TUI (ticket #6): colours
    /// and attributes, not only text. `ReadSnapshot` stays the model's plain
    /// text; this is the picture the person sees. Same emulator, so they agree.
    ReadFormatted {
        space: String,
        pane: String,
    },
    /// The scrolled view for the mouse wheel (ticket #9): the screen
    /// `offset` rows up in the scrollback. Additive: `ReadFormatted` is
    /// untouched. The emulator's scroll position is shared state, so this
    /// is served the way `Pane::snapshot` does it (move, copy, move back,
    /// under one lock).
    ReadPaneView {
        space: String,
        pane: String,
        offset: usize,
    },
    /// The mouse tracking a pane's program asked for (ticket #9): the mode
    /// and encoding the TUI must re-encode forwarded events in.
    PaneMouse {
        space: String,
        pane: String,
    },
    ClosePane {
        space: String,
        pane: String,
    },
    CloseSpace {
        space: String,
        force: bool,
    },
    Shutdown {
        force: bool,
    },
    Status,
    /// Re-read the config file without restarting. The server owns no
    /// config-driven state yet (ticket #12): this re-validates the file so
    /// a typo fails here instead of at the next TUI start, and later
    /// tickets (#9 mouse, #10 agents) hook their state onto it.
    ReloadConfig,
    CreateTab {
        space: String,
    },
    CloseTab {
        space: String,
        tab: String,
    },
    /// A chat pane (ticket #8): a layout leaf with no PTY. It sits in the
    /// tree like a shell, so moving, splitting or closing it is the same ops,
    /// but there is no program to start or kill, and the live-shell guards
    /// ignore it. Closing one never touches the space's session.
    CreateChatPane {
        space: String,
        tab: String,
    },
    /// Split `pane`, running `program` in the new half. `client` names the
    /// caller for the controlling-client check.
    SplitPane {
        space: String,
        tab: String,
        pane: String,
        direction: Direction,
        ratio: f64,
        program: String,
        args: Vec<String>,
        client: String,
    },
    /// Move a split border. Only the controlling client may set sizes.
    ResizeSplit {
        space: String,
        tab: String,
        split: String,
        ratio: f64,
        client: String,
    },
    FocusPane {
        space: String,
        tab: String,
        pane: String,
    },
    FocusTab {
        space: String,
        tab: String,
    },
    /// Read the layout the client draws: rectangles plus the tree behind them.
    GetLayout {
        space: String,
        tab: String,
    },
    /// The controlling client's terminal size. Resizes every pane to match.
    SetSize {
        space: String,
        rows: u16,
        cols: u16,
        client: String,
    },
    /// Become the controlling client, detaching whoever held it.
    TakeControl {
        client: String,
    },
    /// Wait until `client` is no longer the controlling client, then answer
    /// `Detached`. The server holds this reply open, which is the push: the
    /// old client learns about the takeover without polling.
    WatchControl {
        client: String,
    },
    /// Record session ids on a space as plain data. Hosting the loops is
    /// ticket #4; `/new` is ticket #8.
    SetSession {
        space: String,
        session: String,
    },
    /// Run the agent loop inside the server (ticket #4). The CLI renders the
    /// events it gets back; the loop itself never touches the terminal.
    StartSession {
        prompt: String,
        resume: Option<String>,
        model: Option<String>,
        mode: Option<String>,
        context_window: Option<u64>,
        cwd: String,
        /// `FORGE_BASE_URL` from the client's environment, so a test proxy or
        /// mock server set per invocation reaches the loop. The key still
        /// comes from the server's own files and environment and never
        /// crosses the socket.
        base_url: Option<String>,
        /// The space the session's pane tools are bound to (ticket #7).
        /// `None` (older clients, headless runs) means the loop gets no pane
        /// tools: they would have nowhere they may touch.
        #[serde(default)]
        space: Option<String>,
    },
    ListSessions,
    /// Poll new events since `from` (a count of already-seen events).
    Subscribe {
        session: String,
        from: u64,
    },
    ApproveSession {
        session: String,
        id: String,
        allow: bool,
    },
    SaySession {
        session: String,
        text: String,
    },
    CancelSession {
        session: String,
    },
    /// What every pane in a space is running right now (ticket #10): its
    /// kind, its server port if it has one, its state and its label. Polled
    /// on request -- the server re-observes on every call, no background
    /// thread, so the answer can never go stale.
    PaneKinds {
        space: String,
    },
    /// Record the starting agent's label on a pane. A label overrides kind
    /// detection; an empty string clears it back to observation.
    SetPaneLabel {
        space: String,
        pane: String,
        label: String,
    },
}

/// One server answer. `Error` carries request-level failures (no such space,
/// a program that would not start); a missing or dead server never reaches
/// this type, it is a client-side `ServerError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    SpaceCreated {
        space: String,
    },
    Spaces {
        spaces: Vec<SpaceInfo>,
    },
    PaneCreated {
        space: String,
        pane: String,
    },
    /// The input reached the program.
    Sent,
    Snapshot {
        scrollback: Vec<String>,
        screen: String,
        cursor: (u16, u16),
    },
    Formatted {
        rows: Vec<Vec<FormattedCell>>,
        cursor: (u16, u16),
    },
    /// The scrolled view: cells `offset` rows up, plus the total history
    /// and the clamped offset so the client snaps back to live on output.
    PaneView {
        rows: Vec<Vec<FormattedCell>>,
        cursor: (u16, u16),
        total: usize,
        offset: usize,
    },
    /// The mouse tracking a pane's program asked for.
    PaneMouse {
        mode: crate::mouse::MouseMode,
        encoding: crate::mouse::MouseEncoding,
    },
    PaneClosed,
    SpaceClosed,
    ShuttingDown,
    Status {
        pid: u32,
        spaces: usize,
        panes: usize,
    },
    /// The config file re-read cleanly.
    ConfigReloaded,
    TabCreated {
        space: String,
        tab: String,
    },
    TabClosed,
    SplitCreated {
        space: String,
        tab: String,
        pane: String,
        split: String,
    },
    Resized,
    Focused,
    Layout {
        space: String,
        tab: String,
        rows: u16,
        cols: u16,
        root: Option<Node>,
        panes: Vec<LayoutPane>,
        focused: Option<String>,
    },
    SizeSet,
    ControlTaken {
        previous: Option<String>,
    },
    /// Answers a `WatchControl` once another client takes over.
    Detached,
    SessionSet,
    SessionStarted {
        session: String,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    SessionEvents {
        events: Vec<Event>,
        done: bool,
    },
    SessionApproved,
    SessionSaid,
    SessionCancelled,
    /// The observed kinds for one space's panes, in pane-id order.
    PaneKinds {
        panes: Vec<PaneKindInfo>,
    },
    /// The label was recorded.
    LabelSet,
    Error {
        message: String,
    },
}

/// What `ListSpaces` shows about one space: its folder and its panes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceInfo {
    pub id: String,
    pub folder: String,
    pub panes: Vec<PaneInfo>,
    /// Tabs in creation order. Empty when every tab was closed.
    pub tabs: Vec<TabInfo>,
    /// Which tab the client shows, if any.
    pub focused_tab: Option<String>,
    /// Ids of the other spaces open on the same folder. Non-empty is the
    /// overlap warning: two agents may edit the same files.
    pub overlaps: Vec<String>,
    /// The space's current session, if one was recorded.
    pub current_session: Option<String>,
    /// Earlier session ids, oldest first.
    pub previous_sessions: Vec<String>,
}

/// One tab: its panes in tree order plus which one has the keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabInfo {
    pub id: String,
    pub focused: Option<String>,
    pub panes: Vec<String>,
}

/// Where one pane sits in its tab, for the client to draw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutPane {
    pub id: String,
    pub row: u16,
    pub col: u16,
    pub rows: u16,
    pub cols: u16,
    pub focused: bool,
    pub running: bool,
    /// Shell or chat (ticket #8). Defaults so an older server's reply still
    /// decodes; unknown kinds from the future would fail, which is intended.
    #[serde(default)]
    pub kind: PaneKind,
}

/// The decoded answer to `GetLayout` and `SetSize`, shared by tests and CLI.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutInfo {
    pub space: String,
    pub tab: String,
    pub rows: u16,
    pub cols: u16,
    pub root: Option<Node>,
    pub panes: Vec<LayoutPane>,
    pub focused: Option<String>,
}

/// One pane and whether its program is still alive. A client that sees a
/// live pane asks before closing; an exited one closes quietly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneInfo {
    pub id: String,
    pub running: bool,
}

/// What `Status` reports. Counts, not the tree: a script checks aliveness
/// here and reads the tree with `ListSpaces`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusInfo {
    pub pid: u32,
    pub spaces: usize,
    pub panes: usize,
}

/// What a layout leaf is: a shell on a PTY, or the chat (ticket #8).
/// The tree itself holds only ids (`crate::tree` is untouched); the kind lives
/// in the server's per-space `chat_panes` set, so this stays additive for the
/// parallel pane-tools (#7) and pane-kinds (#10) work.
/// NAIVE: only two kinds. Observed kinds (command/server/agent) are ticket #10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaneKind {
    #[default]
    Shell,
    Chat,
}

/// The socket lives directly under the state directory (`~/.forge-agent`),
/// beside `sessions/`. Tests pass a temp directory instead and never touch
/// the real home.
pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join("server.sock")
}

/// A space: a folder, its tabs and the shells opened on it. Several spaces may
/// share one folder (parent spec); the server does not lock, it only shows
/// the overlap to clients via `ListSpaces`.
struct Space {
    folder: PathBuf,
    panes: HashMap<String, Arc<Pane>>,
    /// Layout leaves with no PTY: chat panes (ticket #8). They sit in the
    /// tree like shells, but have no entry in `panes`, so closing or moving
    /// one never touches a program, and the live-shell guards ignore them.
    chat_panes: HashSet<String>,
    layout: SpaceLayout,
    /// The controlling client's terminal size. Every tab fills it, so every
    /// pane's PTY is a rectangle cut from this.
    terminal: (u16, u16),
    current_session: Option<String>,
    previous_sessions: Vec<String>,
}

/// The terminal size a fresh space assumes: the default every terminal
/// starts with. `SetSize` replaces it per space.
const DEFAULT_TERMINAL: (u16, u16) = (24, 80);

/// Everything the accept loop and the handlers share. Panes live here, in
/// no connection task, which is why a pane outlives every client. Sessions
/// live here too: each loop runs as a task behind a catch boundary (ticket
/// #4), so one panicking loop cannot take the shells or the other loops down.
struct State {
    /// The state directory (`~/.forge-agent`): where the socket, the sessions and
    /// the config file live. Read per call for the `[agents]` table (`PaneKinds`,
    /// ticket #10) and re-validated by `ReloadConfig` (ticket #12).
    dir: PathBuf,
    spaces: Mutex<HashMap<String, Space>>,
    next_space: AtomicU64,
    next_pane: AtomicU64,
    next_tab: AtomicU64,
    /// Who sets pane sizes right now. `None` before anyone attaches.
    controller: Mutex<Option<String>>,
    /// Woken on every takeover so `WatchControl` handlers can answer.
    control_changed: tokio::sync::Notify,
    sessions: Arc<SessionHost>,
}

impl State {
    fn list(&self) -> Vec<SpaceInfo> {
        let spaces = lock(&self.spaces);
        // Overlap is exact path equality (see the module NAIVE note).
        let mut out: Vec<SpaceInfo> = spaces
            .iter()
            .map(|(id, space)| {
                let mut overlaps: Vec<String> = spaces
                    .iter()
                    .filter(|(other, seen)| *other != id && seen.folder == space.folder)
                    .map(|(other, _)| other.clone())
                    .collect();
                overlaps.sort();
                SpaceInfo {
                    id: id.clone(),
                    folder: space.folder.display().to_string(),
                    panes: {
                        let mut panes: Vec<PaneInfo> = space
                            .panes
                            .iter()
                            .map(|(id, pane)| PaneInfo {
                                id: id.clone(),
                                running: pane.is_running(),
                            })
                            .collect();
                        panes.sort_by(|a, b| a.id.cmp(&b.id));
                        panes
                    },
                    tabs: {
                        let mut tabs: Vec<TabInfo> = space
                            .layout
                            .tabs()
                            .map(|tab| TabInfo {
                                id: tab.id.clone(),
                                focused: tab.focused.clone(),
                                panes: tab.leaves(),
                            })
                            .collect();
                        tabs.sort_by(|a, b| a.id.cmp(&b.id));
                        tabs
                    },
                    focused_tab: space.layout.focused_tab.clone(),
                    overlaps,
                    current_session: space.current_session.clone(),
                    previous_sessions: space.previous_sessions.clone(),
                }
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Live panes anywhere, as `(space, pane)` pairs for error messages.
    fn live_panes(&self) -> Vec<(String, String)> {
        let mut live = Vec::new();
        for (space_id, space) in lock(&self.spaces).iter() {
            for (pane_id, pane) in space.panes.iter() {
                if pane.is_running() {
                    live.push((space_id.clone(), pane_id.clone()));
                }
            }
        }
        live.sort();
        live
    }

    /// The current controlling client, if any.
    fn controller(&self) -> Option<String> {
        lock(&self.controller).clone()
    }

    /// Reject callers that are not the controlling client. Open before anyone
    /// attaches: the first client takes control explicitly.
    fn check_control(&self, client: &str) -> Result<(), String> {
        match self.controller() {
            Some(current) if current != client => Err(format!(
                "client {client:?} is not the controlling client (held by {current:?})"
            )),
            _ => Ok(()),
        }
    }
}

/// Rectangles plus focus for one tab, cut from its space's terminal size.
fn layout_info(space_id: &str, tab_id: &str, space: &Space) -> Result<LayoutInfo, String> {
    let Some(tab) = space.layout.get(tab_id) else {
        return Err(format!("no such tab {tab_id:?}"));
    };
    let (rows, cols) = space.terminal;
    let mut panes: Vec<LayoutPane> = tab
        .layout(rows, cols)
        .into_iter()
        .map(|rect| {
            let is_chat = space.chat_panes.contains(&rect.pane);
            let running = if is_chat {
                // A chat pane is always drawable; it has no program to die.
                // The live-shell guards look only at `panes`, so this never
                // blocks CloseSpace/Shutdown.
                true
            } else {
                space.panes.get(&rect.pane).is_some_and(|p| p.is_running())
            };
            LayoutPane {
                id: rect.pane.clone(),
                row: rect.row,
                col: rect.col,
                rows: rect.rows,
                cols: rect.cols,
                focused: tab.focused.as_deref() == Some(rect.pane.as_str()),
                running,
                kind: if is_chat {
                    PaneKind::Chat
                } else {
                    PaneKind::Shell
                },
            }
        })
        .collect();
    panes.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(LayoutInfo {
        space: space_id.to_owned(),
        tab: tab_id.to_owned(),
        rows,
        cols,
        root: tab.root().cloned(),
        panes,
        focused: tab.focused.clone(),
    })
}

/// Resize every shell pane of one tab to its layout rectangle. The tree is
/// already updated when this runs; a PTY that refuses to resize fails the
/// request. Chat panes have no PTY, so they are skipped.
fn resize_tab_panes(space: &Space, tab_id: &str) -> Result<(), String> {
    let Some(tab) = space.layout.get(tab_id) else {
        return Err(format!("no such tab {tab_id:?}"));
    };
    let (rows, cols) = space.terminal;
    for rect in tab.layout(rows, cols) {
        if space.chat_panes.contains(&rect.pane) {
            continue;
        }
        let Some(pane) = space.panes.get(&rect.pane) else {
            return Err(format!(
                "pane {:?} is in the tree but has no shell",
                rect.pane
            ));
        };
        pane.resize(rect.rows, rect.cols)
            .map_err(|e| format!("cannot resize pane {:?}: {e}", rect.pane))?;
    }
    Ok(())
}

fn layout_reply(info: &LayoutInfo) -> Reply {
    Reply::Layout {
        space: info.space.clone(),
        tab: info.tab.clone(),
        rows: info.rows,
        cols: info.cols,
        root: info.root.clone(),
        panes: info.panes.clone(),
        focused: info.focused.clone(),
    }
}

/// A poisoned lock means a handler panicked mid-write. The map is still
/// valid, so serve from it rather than fail every later request too.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The agent pane tools' view of the server (ticket #7): the same panes the
/// socket serves, but without a space from the model and without the
/// controlling-client check (the agent is not a client fighting over sizes).
/// Held weakly so the tools' `Arc` cannot keep a dead server alive.
#[derive(Clone)]
struct ServerPanes {
    state: std::sync::Weak<State>,
}

impl ServerPanes {
    fn pane_in(&self, space: &str, pane: &str) -> Result<Arc<Pane>, String> {
        let Some(state) = self.state.upgrade() else {
            return Err("the server is gone".into());
        };
        let spaces = lock(&state.spaces);
        let Some(open) = spaces.get(space) else {
            return Err(format!("no such space {space:?}"));
        };
        open.panes
            .get(pane)
            .cloned()
            .ok_or_else(|| crate::pane_tools::scoped_no_such_pane(space, pane))
    }

    /// The `[agents]` table for creation-time marking. Falls back to the
    /// defaults when the server is gone: kinds are lenient the same way.
    fn agent_config(&self) -> AgentConfig {
        self.state
            .upgrade()
            .map(|state| pane_kinds::load_agent_config(&state.dir))
            .unwrap_or_default()
    }
}

impl AgentPanes for ServerPanes {
    fn space_exists(&self, space: &str) -> bool {
        self.state
            .upgrade()
            .is_some_and(|state| lock(&state.spaces).contains_key(space))
    }

    fn agent_names(&self) -> Vec<String> {
        self.agent_config().names
    }

    fn summarize(&self, space: &str) -> Result<(Vec<TabSummary>, Option<String>), String> {
        let Some(state) = self.state.upgrade() else {
            return Err("the server is gone".into());
        };
        let spaces = lock(&state.spaces);
        let Some(open) = spaces.get(space) else {
            return Err(format!("no such space {space:?}"));
        };
        let mut tabs: Vec<TabSummary> = open
            .layout
            .tabs()
            .map(|tab| TabSummary {
                id: tab.id.clone(),
                panes: tab.leaves(),
                focused_pane: tab.focused.clone(),
            })
            .collect();
        tabs.sort_by(|a, b| a.id.cmp(&b.id));
        Ok((tabs, open.layout.focused_tab.clone()))
    }

    fn snapshot(&self, space: &str, pane: &str, tail: usize) -> Result<(Snapshot, bool), String> {
        let target = self.pane_in(space, pane)?;
        Ok((target.snapshot(tail), target.is_running()))
    }

    fn send_agent(&self, space: &str, pane: &str, data: Vec<u8>) -> Result<usize, String> {
        let target = self.pane_in(space, pane)?;
        check_agent_write(&target, pane)?;
        target
            .send(&data)
            .map_err(|e| format!("cannot type into the pane: {e}"))?;
        Ok(data.len())
    }

    fn create_tab(
        &self,
        space: &str,
        program: String,
        args: Vec<String>,
    ) -> Result<(String, String), String> {
        let Some(state) = self.state.upgrade() else {
            return Err("the server is gone".into());
        };
        let agent_config = self.agent_config();
        let mut spaces = lock(&state.spaces);
        let Some(open) = spaces.get_mut(space) else {
            return Err(format!("no such space {space:?}"));
        };
        if program.is_empty() {
            return Err("a pane needs a program to run".into());
        }
        let tab = format!("tab-{}", state.next_tab.fetch_add(1, Ordering::Relaxed));
        open.layout.create_tab(&tab).map_err(|e| e.to_string())?;
        let spec = PaneSpec {
            program,
            args,
            cwd: Some(open.folder.clone()),
            rows: open.terminal.0,
            cols: open.terminal.1,
        };
        let shell =
            Arc::new(Pane::spawn(&spec).map_err(|e| format!("cannot start the program: {e}"))?);
        let id = format!("pane-{}", state.next_pane.fetch_add(1, Ordering::Relaxed));
        open.layout
            .get_mut(&tab)
            .expect("tab just created")
            .place(&id)
            .map_err(|e| e.to_string())?;
        // Starting an agent program marks the pane before the first write, so
        // the main agent's next keystroke is already exempt.
        mark_if_agent(&shell, &spec.program, &agent_config);
        open.panes.insert(id.clone(), shell);
        if let Err(error) = resize_tab_panes(open, &tab) {
            open.panes.remove(&id);
            let _ = open.layout.remove_pane(&id);
            return Err(error);
        }
        Ok((tab, id))
    }

    fn run_in_focused_tab(
        &self,
        space: &str,
        program: String,
        args: Vec<String>,
    ) -> Result<String, String> {
        let Some(state) = self.state.upgrade() else {
            return Err("the server is gone".into());
        };
        let mut spaces = lock(&state.spaces);
        let Some(open) = spaces.get_mut(space) else {
            return Err(format!("no such space {space:?}"));
        };
        if program.is_empty() {
            return Err("a pane needs a program to run".into());
        }
        // A fresh space has an empty focused tab; an occupied one splits its
        // focused pane straight down the middle. Same placement as the legacy
        // `CreatePane` op, whose tests pin the behavior.
        if open.layout.focused_tab.is_none() {
            let tab = format!("tab-{}", state.next_tab.fetch_add(1, Ordering::Relaxed));
            open.layout.create_tab(&tab).map_err(|e| e.to_string())?;
            open.layout.focus_tab(&tab).map_err(|e| e.to_string())?;
        }
        let tab_id = open.layout.focused_tab.clone().unwrap_or_default();
        let spec = PaneSpec {
            program,
            args,
            cwd: Some(open.folder.clone()),
            rows: open.terminal.0,
            cols: open.terminal.1,
        };
        let shell =
            Arc::new(Pane::spawn(&spec).map_err(|e| format!("cannot start the program: {e}"))?);
        let id = format!("pane-{}", state.next_pane.fetch_add(1, Ordering::Relaxed));
        let (empty, focused, first) = open
            .layout
            .tabs()
            .find(|t| t.id == tab_id)
            .map(|t| {
                (
                    t.is_empty(),
                    t.focused.clone(),
                    t.leaves().into_iter().next(),
                )
            })
            .ok_or_else(|| format!("no such tab {tab_id:?}"))?;
        let placed = if empty {
            open.layout
                .get_mut(&tab_id)
                .expect("tab just found")
                .place(&id)
                .map_err(|e| e.to_string())
        } else {
            open.layout
                .get_mut(&tab_id)
                .expect("tab just found")
                .split(
                    &focused.or(first).unwrap_or_default(),
                    &id,
                    Direction::Vertical,
                    0.5,
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        placed?;
        mark_if_agent(&shell, &spec.program, &self.agent_config());
        open.panes.insert(id.clone(), shell);
        if let Err(error) = resize_tab_panes(open, &tab_id) {
            open.panes.remove(&id);
            let _ = open.layout.remove_pane(&id);
            return Err(error);
        }
        Ok(id)
    }

    fn split_pane(
        &self,
        space: &str,
        pane: &str,
        program: String,
        args: Vec<String>,
        direction: Direction,
        ratio: f64,
    ) -> Result<(String, String), String> {
        let Some(state) = self.state.upgrade() else {
            return Err("the server is gone".into());
        };
        let mut spaces = lock(&state.spaces);
        let Some(open) = spaces.get_mut(space) else {
            return Err(format!("no such space {space:?}"));
        };
        if program.is_empty() {
            return Err("a pane needs a program to run".into());
        }
        // Which tab holds the pane; the tree rejects a split of nothing.
        let Some(tab_id) = open.layout.tab_with_pane(pane).map(str::to_owned) else {
            return Err(crate::pane_tools::scoped_no_such_pane(space, pane));
        };
        let folder = open.folder.clone();
        let terminal = open.terminal;
        let spec = PaneSpec {
            program,
            args,
            cwd: Some(folder),
            rows: terminal.0,
            cols: terminal.1,
        };
        let shell =
            Arc::new(Pane::spawn(&spec).map_err(|e| format!("cannot start the program: {e}"))?);
        let id = format!("pane-{}", state.next_pane.fetch_add(1, Ordering::Relaxed));
        let split = {
            let Some(tab) = open.layout.get_mut(&tab_id) else {
                return Err(format!("no such tab {tab_id:?}"));
            };
            match tab.split(pane, &id, direction, ratio) {
                Ok(split) => split,
                Err(error) => return Err(error.to_string()),
            }
        };
        mark_if_agent(&shell, &spec.program, &self.agent_config());
        open.panes.insert(id.clone(), shell);
        if let Err(error) = resize_tab_panes(open, &tab_id) {
            open.panes.remove(&id);
            let _ = open.layout.remove_pane(&id);
            return Err(error);
        }
        Ok((id, split))
    }

    fn close_pane(&self, space: &str, pane: &str) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Err("the server is gone".into());
        };
        let mut spaces = lock(&state.spaces);
        let Some(open) = spaces.get_mut(space) else {
            return Err(format!("no such space {space:?}"));
        };
        if !open.panes.contains_key(pane) {
            return Err(crate::pane_tools::scoped_no_such_pane(space, pane));
        }
        open.panes.remove(pane);
        match open.layout.remove_pane(pane) {
            Ok((tab_id, tab_closed)) => {
                if !tab_closed && let Err(error) = resize_tab_panes(open, &tab_id) {
                    return Err(error);
                }
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

fn failed(message: impl Into<String>) -> (Reply, bool) {
    (
        Reply::Error {
            message: message.into(),
        },
        false,
    )
}

/// Observe every pane in a space: kind, port, state, label and the permanent
/// sub-agent marker (ticket #11). Runs on request, inline: each pane
/// contributes one `/proc` scan on Linux (unknown elsewhere), which is cheap
/// beside the screen grids the TUI polls at the same rate. Best-effort
/// throughout -- a process that exits mid-scan reads as exited, never as an
/// error.
///
/// Marking is sticky: a pane observed as an agent, or carrying a starter's
/// label, is marked ungoverned here (late discovery: the pane may have
/// started as a shell and `exec`'d into an agent since). The marker never
/// clears, so the report is monotonic within a pane's life.
fn pane_kinds(space: &Space, config: &AgentConfig) -> Vec<PaneKindInfo> {
    let mut ids: Vec<&String> = space.panes.keys().collect();
    ids.sort();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(pane) = space.panes.get(id) else {
            continue;
        };
        let exited = !pane.is_running();
        let label = pane.label();
        let labelled = label.as_deref().is_some_and(|l| !l.is_empty());
        #[cfg(target_os = "linux")]
        let classified = {
            let facts = pane_kinds::read_facts(
                pane.root_pid(),
                pane.foreground_pgid(),
                pane.quiet_for(),
                exited,
                label.clone(),
            );
            pane_kinds::classify(&facts, &config.names, config.idle_after)
        };
        #[cfg(not(target_os = "linux"))]
        let classified = pane_kinds::Classified {
            kind: pane_kinds::PaneKind::Unknown,
            port: None,
            state: pane_kinds::unknown_state(pane.quiet_for(), exited, config.idle_after),
        };
        // Either signal -- observed agent program or starter's label -- marks
        // the pane for life. Clearing the label later cannot unmark it.
        if classified.kind == pane_kinds::PaneKind::Agent || labelled {
            pane.mark_ungoverned();
        }
        out.push(PaneKindInfo {
            pane: (*id).clone(),
            kind: classified.kind,
            port: classified.port,
            state: classified.state,
            label,
            ungoverned: pane.is_ungoverned(),
        });
    }
    out
}

/// Run one request against the state. The boolean says whether the server
/// should stop after the reply is written: last-space-closed and shutdown
/// both answer first, so the client that asked sees the answer.
async fn dispatch(state: &Arc<State>, request: Request) -> (Reply, bool) {
    match request {
        Request::CreateSpace { folder } => {
            if folder.is_empty() {
                return failed("a space needs a folder");
            }
            let space_id = format!("space-{}", state.next_space.fetch_add(1, Ordering::Relaxed));
            let tab_id = format!("tab-{}", state.next_tab.fetch_add(1, Ordering::Relaxed));
            let mut layout = SpaceLayout::new();
            // A space opens with one empty tab focused, so the client can
            // type into it straight away. Creating the tab cannot fail: the
            // layout just made it.
            let _ = layout.create_tab(&tab_id);
            let _ = layout.focus_tab(&tab_id);
            lock(&state.spaces).insert(
                space_id.clone(),
                Space {
                    folder: folder.into(),
                    panes: HashMap::new(),
                    chat_panes: HashSet::new(),
                    layout,
                    terminal: DEFAULT_TERMINAL,
                    current_session: None,
                    previous_sessions: Vec::new(),
                },
            );
            (Reply::SpaceCreated { space: space_id }, false)
        }
        Request::ListSpaces => (
            Reply::Spaces {
                spaces: state.list(),
            },
            false,
        ),
        Request::CreatePane {
            space,
            program,
            args,
            rows,
            cols,
        } => {
            if rows == 0 || cols == 0 {
                return failed("a pane needs at least one row and one column");
            }
            if program.is_empty() {
                return failed("a pane needs a program to run");
            }
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            // Legacy path, kept for the ticket #3 tests: the pane joins the
            // focused tab (a fresh tab when the space has none), splitting
            // the focused pane when the tab is already occupied.
            if open.layout.focused_tab.is_none() {
                let tab = format!("tab-{}", state.next_tab.fetch_add(1, Ordering::Relaxed));
                if let Err(error) = open.layout.create_tab(&tab) {
                    return failed(error.to_string());
                }
                if let Err(error) = open.layout.focus_tab(&tab) {
                    return failed(error.to_string());
                }
            }
            let tab_id = open.layout.focused_tab.clone().unwrap_or_default();
            let spec = PaneSpec {
                program,
                args,
                cwd: Some(open.folder.clone()),
                rows,
                cols,
            };
            let pane = match Pane::spawn(&spec) {
                Ok(pane) => Arc::new(pane),
                Err(error) => return failed(format!("cannot start the program: {error}")),
            };
            let id = format!("pane-{}", state.next_pane.fetch_add(1, Ordering::Relaxed));
            let tab = open.layout.tabs().find(|t| t.id == tab_id).map(|t| {
                (
                    t.is_empty(),
                    t.focused.clone(),
                    t.leaves().into_iter().next(),
                )
            });
            let Some((empty, focused, first)) = tab else {
                return failed(format!("no such tab {tab_id:?}"));
            };
            let placed = if empty {
                open.layout
                    .get_mut(&tab_id)
                    .expect("tab just found")
                    .place(&id)
                    .map_err(|e| e.to_string())
            } else {
                // Split the focused pane, or the first leaf when focus was
                // lost, straight down the middle.
                let target = focused.or(first).unwrap_or_default();
                open.layout
                    .get_mut(&tab_id)
                    .expect("tab just found")
                    .split(&target, &id, Direction::Vertical, 0.5)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            };
            if let Err(error) = placed {
                return failed(error);
            }
            // Same creation-time mark as the agent pane tools: a pane born
            // running an agent-table program is ungoverned from its first
            // keystroke, even before the first kinds poll observes it.
            mark_if_agent(
                &pane,
                &spec.program,
                &pane_kinds::load_agent_config(&state.dir),
            );
            open.panes.insert(id.clone(), pane);
            if let Err(error) = resize_tab_panes(open, &tab_id) {
                open.panes.remove(&id);
                let _ = open.layout.remove_pane(&id);
                return failed(error);
            }
            (Reply::PaneCreated { space, pane: id }, false)
        }
        Request::SendInput {
            space,
            pane,
            data,
            source,
        } => {
            let (found, is_chat) = {
                let spaces = lock(&state.spaces);
                let open = spaces.get(&space);
                let found = open.and_then(|o| o.panes.get(&pane).cloned());
                let is_chat = open.is_some_and(|o| o.chat_panes.contains(&pane));
                (found, is_chat)
            };
            if is_chat {
                return failed(format!("pane {pane:?} is a chat pane, not a shell"));
            }
            let Some(target) = found else {
                return failed(match lock(&state.spaces).contains_key(&space) {
                    true => format!("no such pane {pane:?} in {space:?}"),
                    false => format!("no such space {space:?}"),
                });
            };
            // Typing priority (ticket #7): person bytes stamp the pane, agent
            // bytes go through the grace-window check. The rule itself lives
            // in `pane_tools` so the tools share it.
            if matches!(source, InputSource::Person) {
                target.note_person_input();
            } else if let Err(error) = check_agent_write(&target, &pane) {
                return failed(error);
            }
            // Blocking: a program that is not reading can hold a write, and
            // this runtime has few threads. The state lock is not held here,
            // only the pane's own writer lock inside `send`.
            let bytes = data.into_bytes();
            match tokio::task::spawn_blocking(move || target.send(&bytes)).await {
                Ok(Ok(())) => (Reply::Sent, false),
                Ok(Err(error)) => failed(format!("cannot type into the pane: {error}")),
                Err(error) => failed(format!("cannot type into the pane: {error}")),
            }
        }
        Request::ReadSnapshot {
            space,
            pane,
            tail_lines,
        } => {
            let (found, is_chat) = {
                let spaces = lock(&state.spaces);
                let open = spaces.get(&space);
                let found = open.and_then(|o| o.panes.get(&pane).cloned());
                let is_chat = open.is_some_and(|o| o.chat_panes.contains(&pane));
                (found, is_chat)
            };
            if is_chat {
                return failed(format!("pane {pane:?} is a chat pane, not a shell"));
            }
            let Some(target) = found else {
                return failed(match lock(&state.spaces).contains_key(&space) {
                    true => format!("no such pane {pane:?} in {space:?}"),
                    false => format!("no such space {space:?}"),
                });
            };
            let snap = target.snapshot(tail_lines);
            (
                Reply::Snapshot {
                    scrollback: snap.scrollback,
                    screen: snap.screen,
                    cursor: snap.cursor,
                },
                false,
            )
        }
        Request::ReadFormatted { space, pane } => {
            let (found, is_chat) = {
                let spaces = lock(&state.spaces);
                let open = spaces.get(&space);
                let found = open.and_then(|o| o.panes.get(&pane).cloned());
                let is_chat = open.is_some_and(|o| o.chat_panes.contains(&pane));
                (found, is_chat)
            };
            if is_chat {
                return failed(format!("pane {pane:?} is a chat pane, not a shell"));
            }
            let Some(target) = found else {
                return failed(match lock(&state.spaces).contains_key(&space) {
                    true => format!("no such pane {pane:?} in {space:?}"),
                    false => format!("no such space {space:?}"),
                });
            };
            let drawn = target.formatted();
            (
                Reply::Formatted {
                    rows: drawn.rows,
                    cursor: drawn.cursor,
                },
                false,
            )
        }
        Request::ReadPaneView {
            space,
            pane,
            offset,
        } => {
            let found = lock(&state.spaces)
                .get(&space)
                .and_then(|open| open.panes.get(&pane).cloned());
            let Some(target) = found else {
                return failed(match lock(&state.spaces).contains_key(&space) {
                    true => format!("no such pane {pane:?} in {space:?}"),
                    false => format!("no such space {space:?}"),
                });
            };
            let (drawn, total, at) = target.formatted_at(offset);
            (
                Reply::PaneView {
                    rows: drawn.rows,
                    cursor: drawn.cursor,
                    total,
                    offset: at,
                },
                false,
            )
        }
        Request::PaneMouse { space, pane } => {
            let found = lock(&state.spaces)
                .get(&space)
                .and_then(|open| open.panes.get(&pane).cloned());
            let Some(target) = found else {
                return failed(match lock(&state.spaces).contains_key(&space) {
                    true => format!("no such pane {pane:?} in {space:?}"),
                    false => format!("no such space {space:?}"),
                });
            };
            let (mode, encoding) = target.mouse_mode();
            (Reply::PaneMouse { mode, encoding }, false)
        }
        Request::ClosePane { space, pane } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            // Chat panes have no program: forgetting the id and collapsing
            // the tree is the whole close. The session stays; it belongs to
            // the space, not the pane.
            if open.chat_panes.contains(&pane) {
                open.chat_panes.remove(&pane);
                match open.layout.remove_pane(&pane) {
                    Ok((tab_id, tab_closed)) => {
                        if !tab_closed && let Err(error) = resize_tab_panes(open, &tab_id) {
                            return failed(error);
                        }
                        (Reply::PaneClosed, false)
                    }
                    Err(error) => failed(error.to_string()),
                }
            } else {
                if !open.panes.contains_key(&pane) {
                    return failed(format!("no such pane {pane:?} in {space:?}"));
                }
                // Drop the shell first so a failing tree update cannot strand it.
                open.panes.remove(&pane);
                // Dropping the last `Arc` kills the program (see `Pane`).
                match open.layout.remove_pane(&pane) {
                    Ok((tab_id, tab_closed)) => {
                        if !tab_closed && let Err(error) = resize_tab_panes(open, &tab_id) {
                            return failed(error);
                        }
                        (Reply::PaneClosed, false)
                    }
                    Err(error) => failed(error.to_string()),
                }
            }
        }
        Request::CloseSpace { space, force } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            if !force {
                let mut live: Vec<&String> = open
                    .panes
                    .iter()
                    .filter(|(_, p)| p.is_running())
                    .map(|(id, _)| id)
                    .collect();
                live.sort();
                if !live.is_empty() {
                    return failed(format!(
                        "space {space:?} has {} live pane{} ({}); retry with force",
                        live.len(),
                        if live.len() == 1 { "" } else { "s" },
                        live.iter()
                            .map(|id| id.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    ));
                }
            }
            spaces.remove(&space);
            // The last space closing stops the server: there is nothing left
            // to own. A fresh `serve` starts with no spaces and stays up.
            let last = spaces.is_empty();
            (Reply::SpaceClosed, last)
        }
        Request::Shutdown { force } => {
            if !force {
                let live = state.live_panes();
                if !live.is_empty() {
                    let names: Vec<String> = live
                        .iter()
                        .map(|(space, pane)| format!("{space}/{pane}"))
                        .collect();
                    return failed(format!(
                        "the server owns {} live pane{} ({}); retry with force",
                        live.len(),
                        if live.len() == 1 { "" } else { "s" },
                        names.join(", "),
                    ));
                }
            }
            (Reply::ShuttingDown, true)
        }
        Request::Status => {
            let spaces = lock(&state.spaces);
            (
                Reply::Status {
                    pid: std::process::id(),
                    spaces: spaces.len(),
                    panes: spaces
                        .values()
                        .map(|s| s.panes.len() + s.chat_panes.len())
                        .sum(),
                },
                false,
            )
        }
        Request::ReloadConfig => {
            // Warnings (unknown keys from parallel tickets) do not fail a
            // reload; only an invalid entry does, naming file, line and key.
            match crate::config_cmd::check(&state.dir) {
                Ok(_) => (Reply::ConfigReloaded, false),
                Err(message) => failed(message),
            }
        }
        Request::CreateTab { space } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            let tab = format!("tab-{}", state.next_tab.fetch_add(1, Ordering::Relaxed));
            if let Err(error) = open.layout.create_tab(&tab) {
                return failed(error.to_string());
            }
            (Reply::TabCreated { space, tab }, false)
        }
        Request::CloseTab { space, tab } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            match open.layout.close_tab(&tab) {
                Ok(removed) => {
                    // Dropping the last `Arc` kills each program. Chat ids
                    // have no program; forgetting them is the whole close.
                    for pane in removed {
                        open.panes.remove(&pane);
                        open.chat_panes.remove(&pane);
                    }
                    (Reply::TabClosed, false)
                }
                Err(error) => failed(error.to_string()),
            }
        }
        Request::CreateChatPane { space, tab } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            if open.layout.get(&tab).is_none() {
                return failed(format!("no such tab {tab:?}"));
            }
            let id = format!("pane-{}", state.next_pane.fetch_add(1, Ordering::Relaxed));
            // Like the legacy shell path: an empty tab takes the pane,
            // otherwise the focused pane (or the first leaf) splits.
            let (empty, focused, first) = open
                .layout
                .get(&tab)
                .map(|t| {
                    (
                        t.is_empty(),
                        t.focused.clone(),
                        t.leaves().into_iter().next(),
                    )
                })
                .unwrap_or((true, None, None));
            let placed = if empty {
                open.layout
                    .get_mut(&tab)
                    .expect("tab just found")
                    .place(&id)
                    .map_err(|e| e.to_string())
            } else {
                let target = focused.or(first).unwrap_or_default();
                open.layout
                    .get_mut(&tab)
                    .expect("tab just found")
                    .split(&target, &id, Direction::Vertical, 0.5)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            };
            if let Err(error) = placed {
                return failed(error);
            }
            open.chat_panes.insert(id.clone());
            if let Err(error) = resize_tab_panes(open, &tab) {
                open.chat_panes.remove(&id);
                let _ = open.layout.remove_pane(&id);
                return failed(error);
            }
            (Reply::PaneCreated { space, pane: id }, false)
        }
        Request::SplitPane {
            space,
            tab,
            pane,
            direction,
            ratio,
            program,
            args,
            client,
        } => {
            if let Err(error) = state.check_control(&client) {
                return failed(error);
            }
            if program.is_empty() {
                return failed("a pane needs a program to run");
            }
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            let folder = open.folder.clone();
            let terminal = open.terminal;
            let Some(target) = open
                .layout
                .get(&tab)
                .filter(|t| t.contains(&pane))
                .map(|t| t.id.clone())
            else {
                return failed(match open.layout.get(&tab) {
                    Some(_) => format!("no such pane {pane:?} here"),
                    None => format!("no such tab {tab:?}"),
                });
            };
            let _ = target;
            let spec = PaneSpec {
                program,
                args,
                cwd: Some(folder),
                rows: terminal.0,
                cols: terminal.1,
            };
            let shell = match Pane::spawn(&spec) {
                Ok(shell) => Arc::new(shell),
                Err(error) => return failed(format!("cannot start the program: {error}")),
            };
            let id = format!("pane-{}", state.next_pane.fetch_add(1, Ordering::Relaxed));
            let split = {
                let Some(layout_tab) = open.layout.get_mut(&tab) else {
                    return failed(format!("no such tab {tab:?}"));
                };
                match layout_tab.split(&pane, &id, direction, ratio) {
                    Ok(split) => split,
                    Err(error) => return failed(error.to_string()),
                }
            };
            mark_if_agent(
                &shell,
                &spec.program,
                &pane_kinds::load_agent_config(&state.dir),
            );
            open.panes.insert(id.clone(), shell);
            if let Err(error) = resize_tab_panes(open, &tab) {
                open.panes.remove(&id);
                let _ = open.layout.remove_pane(&id);
                return failed(error);
            }
            (
                Reply::SplitCreated {
                    space,
                    tab,
                    pane: id,
                    split,
                },
                false,
            )
        }
        Request::ResizeSplit {
            space,
            tab,
            split,
            ratio,
            client,
        } => {
            if let Err(error) = state.check_control(&client) {
                return failed(error);
            }
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            let Some(layout_tab) = open.layout.get_mut(&tab) else {
                return failed(format!("no such tab {tab:?}"));
            };
            if let Err(error) = layout_tab.resize_split(&split, ratio) {
                return failed(error.to_string());
            }
            if let Err(error) = resize_tab_panes(open, &tab) {
                return failed(error);
            }
            (Reply::Resized, false)
        }
        Request::FocusPane { space, tab, pane } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            let Some(layout_tab) = open.layout.get_mut(&tab) else {
                return failed(format!("no such tab {tab:?}"));
            };
            if let Err(error) = layout_tab.focus(&pane) {
                return failed(error.to_string());
            }
            // Focusing a pane shows its tab too.
            let _ = open.layout.focus_tab(&tab);
            (Reply::Focused, false)
        }
        Request::FocusTab { space, tab } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            if let Err(error) = open.layout.focus_tab(&tab) {
                return failed(error.to_string());
            }
            (Reply::Focused, false)
        }
        Request::GetLayout { space, tab } => {
            let spaces = lock(&state.spaces);
            let Some(open) = spaces.get(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            match layout_info(&space, &tab, open) {
                Ok(info) => (layout_reply(&info), false),
                Err(error) => failed(error),
            }
        }
        Request::SetSize {
            space,
            rows,
            cols,
            client,
        } => {
            if let Err(error) = state.check_control(&client) {
                return failed(error);
            }
            if rows == 0 || cols == 0 {
                return failed("a pane needs at least one row and one column");
            }
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            open.terminal = (rows, cols);
            // Every tab fills the terminal, so every tab's panes resize.
            let tabs: Vec<String> = open.layout.tabs().map(|t| t.id.clone()).collect();
            for tab in tabs {
                if let Err(error) = resize_tab_panes(open, &tab) {
                    return failed(error);
                }
            }
            (Reply::SizeSet, false)
        }
        Request::TakeControl { client } => {
            if client.is_empty() {
                return failed("a client needs a name to take control");
            }
            let previous = lock(&state.controller).replace(client);
            // Wake every `WatchControl` handler: each rechecks and answers
            // `Detached` to whoever lost control.
            state.control_changed.notify_waiters();
            (Reply::ControlTaken { previous }, false)
        }
        Request::WatchControl { client } => loop {
            let current = state.controller();
            if current.as_deref() != Some(client.as_str()) {
                return (Reply::Detached, false);
            }
            state.control_changed.notified().await;
        },
        Request::SetSession { space, session } => {
            if session.is_empty() {
                return failed("a session needs an id");
            }
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            match &open.current_session {
                Some(current) if current == &session => {}
                Some(current) => {
                    let old = current.clone();
                    if open.previous_sessions.last() != Some(&old) {
                        open.previous_sessions.push(old);
                    }
                    open.current_session = Some(session);
                }
                None => {
                    open.current_session = Some(session);
                }
            }
            (Reply::SessionSet, false)
        }
        Request::StartSession {
            prompt,
            resume,
            model,
            mode,
            context_window,
            cwd,
            base_url,
            space,
        } => {
            // A session bound to no such space is a client bug: fail here, so
            // the loop never starts with tools that point nowhere.
            if let Some(space) = &space
                && !lock(&state.spaces).contains_key(space)
            {
                return failed(format!("no such space {space:?}"));
            }
            // The host owns an `Arc` to itself through `state.sessions`; pass
            // that, not `state`, so the task can remove itself when it ends.
            let params = crate::server_sessions::StartParams {
                prompt,
                resume,
                model,
                mode,
                context_window,
                cwd,
                base_url,
                space,
            };
            match state.sessions.start(&state.sessions, params).await {
                Ok(session) => (Reply::SessionStarted { session }, false),
                Err(message) => failed(message),
            }
        }
        Request::ListSessions => match state.sessions.list().await {
            Ok(sessions) => (Reply::Sessions { sessions }, false),
            Err(message) => failed(message),
        },
        Request::Subscribe { session, from } => {
            match state.sessions.subscribe(&session, from).await {
                Ok((events, done)) => (Reply::SessionEvents { events, done }, false),
                Err(message) => failed(message),
            }
        }
        Request::ApproveSession { session, id, allow } => {
            match state.sessions.approve(&session, &id, allow).await {
                Ok(()) => (Reply::SessionApproved, false),
                Err(message) => failed(message),
            }
        }
        Request::SaySession { session, text } => match state.sessions.say(&session, text).await {
            Ok(()) => (Reply::SessionSaid, false),
            Err(message) => failed(message),
        },
        Request::CancelSession { session } => match state.sessions.cancel(&session).await {
            Ok(()) => (Reply::SessionCancelled, false),
            Err(message) => failed(message),
        },
        Request::PaneKinds { space } => {
            let spaces = lock(&state.spaces);
            let Some(open) = spaces.get(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            let config = pane_kinds::load_agent_config(&state.dir);
            (
                Reply::PaneKinds {
                    panes: pane_kinds(open, &config),
                },
                false,
            )
        }
        Request::SetPaneLabel { space, pane, label } => {
            let found = lock(&state.spaces)
                .get(&space)
                .and_then(|open| open.panes.get(&pane).cloned());
            let Some(target) = found else {
                return failed(match lock(&state.spaces).contains_key(&space) {
                    true => format!("no such pane {pane:?} in {space:?}"),
                    false => format!("no such space {space:?}"),
                });
            };
            // Any starter's label marks the pane as a sub-agent for life;
            // clearing it back to observation cannot unmark it. The model has
            // no tool that reaches this op with a label, and none that clears
            // the marker.
            let marked = !label.is_empty();
            target.set_label(if marked { Some(label) } else { None });
            if marked {
                target.mark_ungoverned();
            }
            (Reply::LabelSet, false)
        }
    }
}

async fn handle(stream: UnixStream, state: Arc<State>, cancel: CancellationToken) {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader.take(MAX_REQUEST_BYTES)).lines();
    // Bad UTF-8 ends the connection; a line that is not a request gets an
    // error reply, so a client waiting on it never hangs.
    while let Ok(Some(line)) = lines.next_line().await {
        let (reply, stop) = match serde_json::from_str::<Request>(&line) {
            Ok(request) => dispatch(&state, request).await,
            Err(error) => failed(format!("bad request: {error}")),
        };
        if let Ok(mut out) = serde_json::to_vec(&reply) {
            out.push(b'\n');
            // A client that hung up before the answer is not an error.
            let _ = writer.write_all(&out).await;
        }
        if stop {
            cancel.cancel();
        }
    }
}

/// A running server. Dropping it stops accepting and removes the socket; the
/// panes go once the last in-flight request is done.
pub struct RunningServer {
    path: PathBuf,
    task: JoinHandle<()>,
    shutdown: CancellationToken,
}

impl RunningServer {
    /// Stop accepting, wait for the loop to end, and remove the socket.
    pub async fn shutdown(mut self) {
        self.shutdown.cancel();
        let _ = (&mut self.task).await;
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
        let _ = fs::remove_file(&self.path);
    }
}

/// Start the server on `dir`. The caller owns nothing else: binding here is
/// what makes a second server refuse with "already running" instead of
/// stealing the path.
pub fn serve(dir: &Path) -> Result<RunningServer, ServerError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| ServerError(format!("cannot create {}: {e}", dir.display())))?;
    let path = socket_path(dir);
    // A live server answers a connect; a crash leaves a file nobody answers.
    // Checking first is what stops a second server from silently taking over
    // the path the first one is still listening on.
    if fs::symlink_metadata(&path).is_ok() {
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            return Err(ServerError(format!(
                "a server is already running on {}",
                path.display()
            )));
        }
        let _ = fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)
        .map_err(|e| ServerError(format!("cannot listen on {}: {e}", path.display())))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .map_err(|e| ServerError(format!("cannot protect {}: {e}", path.display())))?;

    let state = Arc::new(State {
        dir: dir.to_owned(),
        spaces: Mutex::new(HashMap::new()),
        next_space: AtomicU64::new(1),
        next_pane: AtomicU64::new(1),
        next_tab: AtomicU64::new(1),
        controller: Mutex::new(None),
        control_changed: tokio::sync::Notify::new(),
        sessions: Arc::new(SessionHost::real(dir)),
    });
    // The loops' pane tools operate on these same spaces (ticket #7).
    state.sessions.set_panes(Arc::new(ServerPanes {
        state: Arc::downgrade(&state),
    }));
    serve_on(state, path, listener)
}

/// Tests: a server whose loops use this provider instead of a real model.
/// Same socket, same logs, same protocol; only the provider differs.
pub fn serve_with_fake(
    dir: &Path,
    provider: Arc<dyn crate::providers::provider::LlmProvider>,
) -> Result<RunningServer, ServerError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| ServerError(format!("cannot create {}: {e}", dir.display())))?;
    let path = socket_path(dir);
    if fs::symlink_metadata(&path).is_ok() {
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            return Err(ServerError(format!(
                "a server is already running on {}",
                path.display()
            )));
        }
        let _ = fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)
        .map_err(|e| ServerError(format!("cannot listen on {}: {e}", path.display())))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .map_err(|e| ServerError(format!("cannot protect {}: {e}", path.display())))?;
    let state = Arc::new(State {
        dir: dir.to_owned(),
        spaces: Mutex::new(HashMap::new()),
        next_space: AtomicU64::new(1),
        next_pane: AtomicU64::new(1),
        next_tab: AtomicU64::new(1),
        controller: Mutex::new(None),
        control_changed: tokio::sync::Notify::new(),
        sessions: Arc::new(SessionHost::fake(dir, provider)),
    });
    state.sessions.set_panes(Arc::new(ServerPanes {
        state: Arc::downgrade(&state),
    }));
    serve_on(state, path, listener)
}

fn serve_on(
    state: Arc<State>,
    path: PathBuf,
    listener: UnixListener,
) -> Result<RunningServer, ServerError> {
    let cancel = CancellationToken::new();
    let task = {
        let state = state.clone();
        let stopping = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stopping.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            tokio::spawn(handle(stream, state.clone(), stopping.clone()));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "server socket stopped accepting");
                            break;
                        }
                    },
                }
            }
        })
    };
    Ok(RunningServer {
        path,
        task,
        shutdown: cancel,
    })
}

async fn connect(dir: &Path) -> Result<(UnixStream, PathBuf), ServerError> {
    let path = socket_path(dir);
    match UnixStream::connect(&path).await {
        Ok(stream) => Ok((stream, path)),
        // No file, or a file nobody is listening on: no server. A connect
        // to a non-socket file fails refused too, so junk reads the same.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Err(
            ServerError(format!("the server is not running on {}", path.display())),
        ),
        Err(e) => Err(ServerError(format!("{}: {e}", path.display()))),
    }
}

/// Whether a server answers on `dir`.
pub async fn is_running(dir: &Path) -> bool {
    UnixStream::connect(socket_path(dir)).await.is_ok()
}

/// Start the server if it is not running, detached from this process, and
/// wait until it answers. Returns whether this call started it. This is what
/// the first `forge` that needs the server calls; `server start` is the same
/// path, so starting twice is fine.
pub async fn ensure_running(dir: &Path) -> Result<bool, ServerError> {
    if is_running(dir).await {
        return Ok(false);
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| ServerError(format!("cannot create {}: {e}", dir.display())))?;
    let log_path = dir.join("server.log");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|e| ServerError(format!("cannot open {}: {e}", log_path.display())))?;

    let mut child = tokio::process::Command::new(
        std::env::current_exe().map_err(|e| ServerError(format!("cannot find forge: {e}")))?,
    )
    .arg("--server-daemon")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(log)
    .spawn()
    .map_err(|e| ServerError(format!("cannot start the server: {e}")))?;

    let start = std::time::Instant::now();
    loop {
        if is_running(dir).await {
            return Ok(true);
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|e| ServerError(format!("cannot start the server: {e}")))?
        {
            // A daemon that is already gone failed to listen: its last
            // stderr line says why, the same way a detached session reports.
            let said = fs::read_to_string(&log_path).unwrap_or_default();
            return Err(ServerError(match said.trim().lines().last() {
                Some(line) => line.strip_prefix("forge: ").unwrap_or(line).to_owned(),
                None => format!("the server exited while starting ({status})"),
            }));
        }
        if start.elapsed() > START_TIMEOUT {
            return Err(ServerError(format!(
                "the server did not start within {} seconds; see {}",
                START_TIMEOUT.as_secs(),
                log_path.display()
            )));
        }
        tokio::time::sleep(START_POLL).await;
    }
}

/// The `--server-daemon` process: leave the terminal's session so closing it
/// stops nothing, serve until shutdown, then remove the socket.
pub async fn run_until_shutdown(dir: &Path) -> Result<(), ServerError> {
    #[cfg(target_os = "linux")]
    if let Err(error) = rustix::process::setsid() {
        tracing::warn!(%error, "cannot leave the terminal's session");
    }
    let server = serve(dir)?;
    let stopping = server.shutdown.clone();
    #[cfg(target_os = "linux")]
    let mut terminate = {
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::terminate())
            .map_err(|e| ServerError(format!("cannot watch for signals: {e}")))?
    };
    #[cfg(target_os = "linux")]
    async fn terminated(terminate: &mut tokio::signal::unix::Signal) {
        let _ = terminate.recv().await;
    }
    #[cfg(not(target_os = "linux"))]
    async fn terminated(_: &mut ()) {}
    #[cfg(not(target_os = "linux"))]
    let mut terminate = ();

    tokio::select! {
        _ = stopping.cancelled() => {},
        _ = tokio::signal::ctrl_c() => {},
        _ = terminated(&mut terminate) => {},
    }
    server.shutdown().await;
    Ok(())
}

/// One client. Cheap to make per call: every request is its own connection,
/// so holding a client holds nothing on the server.
#[derive(Debug, Clone)]
pub struct Client {
    dir: PathBuf,
}

impl Client {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
        }
    }

    async fn roundtrip(&self, request: &Request) -> Result<Reply, ServerError> {
        let (mut stream, path) = connect(&self.dir).await?;
        let fail = |e: &dyn std::fmt::Display| ServerError(format!("{}: {e}", path.display()));
        let mut line =
            serde_json::to_vec(request).map_err(|e| ServerError(format!("cannot encode: {e}")))?;
        line.push(b'\n');
        stream.write_all(&line).await.map_err(|e| fail(&e))?;
        // Half-close: the server reads to the end of the line and answers.
        stream.shutdown().await.map_err(|e| fail(&e))?;
        let mut lines = BufReader::new(stream.take(MAX_REPLY_BYTES)).lines();
        let line = lines
            .next_line()
            .await
            .map_err(|e| fail(&e))?
            .ok_or_else(|| fail(&"the server closed without answering"))?;
        let reply: Reply = serde_json::from_str(&line).map_err(|e| fail(&e))?;
        match reply {
            Reply::Error { message } => Err(ServerError(message)),
            ok => Ok(ok),
        }
    }

    fn unexpected(reply: Reply, want: &str) -> ServerError {
        ServerError(format!("the server answered {reply:?}, expected {want}"))
    }

    pub async fn create_space(&self, folder: &str) -> Result<String, ServerError> {
        match self
            .roundtrip(&Request::CreateSpace {
                folder: folder.into(),
            })
            .await?
        {
            Reply::SpaceCreated { space } => Ok(space),
            reply => Err(Self::unexpected(reply, "a space")),
        }
    }

    pub async fn list_spaces(&self) -> Result<Vec<SpaceInfo>, ServerError> {
        match self.roundtrip(&Request::ListSpaces).await? {
            Reply::Spaces { spaces } => Ok(spaces),
            reply => Err(Self::unexpected(reply, "a space list")),
        }
    }

    pub async fn create_pane(
        &self,
        space: &str,
        program: &str,
        args: Vec<String>,
        rows: u16,
        cols: u16,
    ) -> Result<String, ServerError> {
        match self
            .roundtrip(&Request::CreatePane {
                space: space.into(),
                program: program.into(),
                args,
                rows,
                cols,
            })
            .await?
        {
            Reply::PaneCreated { pane, .. } => Ok(pane),
            reply => Err(Self::unexpected(reply, "a pane")),
        }
    }

    /// A chat pane in `tab`: a layout leaf with no PTY (ticket #8).
    pub async fn create_chat_pane(&self, space: &str, tab: &str) -> Result<String, ServerError> {
        match self
            .roundtrip(&Request::CreateChatPane {
                space: space.into(),
                tab: tab.into(),
            })
            .await?
        {
            Reply::PaneCreated { pane, .. } => Ok(pane),
            reply => Err(Self::unexpected(reply, "a chat pane")),
        }
    }

    pub async fn send_input(&self, space: &str, pane: &str, data: &str) -> Result<(), ServerError> {
        self.send_input_as(space, pane, data, InputSource::Person)
            .await
    }

    /// Same, naming who typed it. The TUI client (ticket #6) sends `Person`;
    /// the agent's pane tools send `Agent` when they go through the socket.
    pub async fn send_input_as(
        &self,
        space: &str,
        pane: &str,
        data: &str,
        source: InputSource,
    ) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::SendInput {
                space: space.into(),
                pane: pane.into(),
                data: data.into(),
                source,
            })
            .await?
        {
            Reply::Sent => Ok(()),
            reply => Err(Self::unexpected(reply, "sent")),
        }
    }

    pub async fn snapshot(
        &self,
        space: &str,
        pane: &str,
        tail_lines: usize,
    ) -> Result<Snapshot, ServerError> {
        match self
            .roundtrip(&Request::ReadSnapshot {
                space: space.into(),
                pane: pane.into(),
                tail_lines,
            })
            .await?
        {
            Reply::Snapshot {
                scrollback,
                screen,
                cursor,
            } => Ok(Snapshot {
                scrollback,
                screen,
                cursor,
            }),
            reply => Err(Self::unexpected(reply, "a snapshot")),
        }
    }

    /// The visible screen as drawable cells for the TUI. Same screen the
    /// model reads as text, with colours and attributes added.
    pub async fn formatted(
        &self,
        space: &str,
        pane: &str,
    ) -> Result<crate::pane::FormattedSnapshot, ServerError> {
        match self
            .roundtrip(&Request::ReadFormatted {
                space: space.into(),
                pane: pane.into(),
            })
            .await?
        {
            Reply::Formatted { rows, cursor } => {
                Ok(crate::pane::FormattedSnapshot { rows, cursor })
            }
            reply => Err(Self::unexpected(reply, "a formatted screen")),
        }
    }

    /// The scrolled view `offset` rows up, for the mouse wheel. Returns the
    /// cells plus the total history and the clamped offset.
    pub async fn pane_view(
        &self,
        space: &str,
        pane: &str,
        offset: usize,
    ) -> Result<(crate::pane::FormattedSnapshot, usize, usize), ServerError> {
        match self
            .roundtrip(&Request::ReadPaneView {
                space: space.into(),
                pane: pane.into(),
                offset,
            })
            .await?
        {
            Reply::PaneView {
                rows,
                cursor,
                total,
                offset,
            } => Ok((
                crate::pane::FormattedSnapshot { rows, cursor },
                total,
                offset,
            )),
            reply => Err(Self::unexpected(reply, "a scrolled view")),
        }
    }

    /// The mouse tracking a pane's program asked for.
    pub async fn pane_mouse(
        &self,
        space: &str,
        pane: &str,
    ) -> Result<(crate::mouse::MouseMode, crate::mouse::MouseEncoding), ServerError> {
        match self
            .roundtrip(&Request::PaneMouse {
                space: space.into(),
                pane: pane.into(),
            })
            .await?
        {
            Reply::PaneMouse { mode, encoding } => Ok((mode, encoding)),
            reply => Err(Self::unexpected(reply, "a mouse mode")),
        }
    }

    pub async fn close_pane(&self, space: &str, pane: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::ClosePane {
                space: space.into(),
                pane: pane.into(),
            })
            .await?
        {
            Reply::PaneClosed => Ok(()),
            reply => Err(Self::unexpected(reply, "a closed pane")),
        }
    }

    pub async fn close_space(&self, space: &str, force: bool) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::CloseSpace {
                space: space.into(),
                force,
            })
            .await?
        {
            Reply::SpaceClosed => Ok(()),
            reply => Err(Self::unexpected(reply, "a closed space")),
        }
    }

    pub async fn shutdown(&self, force: bool) -> Result<(), ServerError> {
        match self.roundtrip(&Request::Shutdown { force }).await? {
            Reply::ShuttingDown => Ok(()),
            reply => Err(Self::unexpected(reply, "a shutdown")),
        }
    }

    pub async fn status(&self) -> Result<StatusInfo, ServerError> {
        match self.roundtrip(&Request::Status).await? {
            Reply::Status { pid, spaces, panes } => Ok(StatusInfo { pid, spaces, panes }),
            reply => Err(Self::unexpected(reply, "a status")),
        }
    }

    /// Ask the running server to re-read the config file without
    /// restarting. Fails naming file, line and key when it is invalid.
    pub async fn reload_config(&self) -> Result<(), ServerError> {
        match self.roundtrip(&Request::ReloadConfig).await? {
            Reply::ConfigReloaded => Ok(()),
            reply => Err(Self::unexpected(reply, "a reloaded config")),
        }
    }

    pub async fn create_tab(&self, space: &str) -> Result<String, ServerError> {
        match self
            .roundtrip(&Request::CreateTab {
                space: space.into(),
            })
            .await?
        {
            Reply::TabCreated { tab, .. } => Ok(tab),
            reply => Err(Self::unexpected(reply, "a tab")),
        }
    }

    pub async fn close_tab(&self, space: &str, tab: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::CloseTab {
                space: space.into(),
                tab: tab.into(),
            })
            .await?
        {
            Reply::TabClosed => Ok(()),
            reply => Err(Self::unexpected(reply, "a closed tab")),
        }
    }

    /// Split `pane`, running `program` in the new half. Returns the new pane
    /// id and the split id that `resize_split` moves.
    #[allow(clippy::too_many_arguments)]
    pub async fn split_pane(
        &self,
        space: &str,
        tab: &str,
        pane: &str,
        direction: Direction,
        ratio: f64,
        program: &str,
        args: Vec<String>,
        client: &str,
    ) -> Result<(String, String), ServerError> {
        match self
            .roundtrip(&Request::SplitPane {
                space: space.into(),
                tab: tab.into(),
                pane: pane.into(),
                direction,
                ratio,
                program: program.into(),
                args,
                client: client.into(),
            })
            .await?
        {
            Reply::SplitCreated { pane, split, .. } => Ok((pane, split)),
            reply => Err(Self::unexpected(reply, "a split pane")),
        }
    }

    pub async fn resize_split(
        &self,
        space: &str,
        tab: &str,
        split: &str,
        ratio: f64,
        client: &str,
    ) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::ResizeSplit {
                space: space.into(),
                tab: tab.into(),
                split: split.into(),
                ratio,
                client: client.into(),
            })
            .await?
        {
            Reply::Resized => Ok(()),
            reply => Err(Self::unexpected(reply, "a resized split")),
        }
    }

    pub async fn focus_pane(&self, space: &str, tab: &str, pane: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::FocusPane {
                space: space.into(),
                tab: tab.into(),
                pane: pane.into(),
            })
            .await?
        {
            Reply::Focused => Ok(()),
            reply => Err(Self::unexpected(reply, "a focused pane")),
        }
    }

    pub async fn focus_tab(&self, space: &str, tab: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::FocusTab {
                space: space.into(),
                tab: tab.into(),
            })
            .await?
        {
            Reply::Focused => Ok(()),
            reply => Err(Self::unexpected(reply, "a focused tab")),
        }
    }

    pub async fn get_layout(&self, space: &str, tab: &str) -> Result<LayoutInfo, ServerError> {
        match self
            .roundtrip(&Request::GetLayout {
                space: space.into(),
                tab: tab.into(),
            })
            .await?
        {
            Reply::Layout {
                space,
                tab,
                rows,
                cols,
                root,
                panes,
                focused,
            } => Ok(LayoutInfo {
                space,
                tab,
                rows,
                cols,
                root,
                panes,
                focused,
            }),
            reply => Err(Self::unexpected(reply, "a layout")),
        }
    }

    pub async fn set_size(
        &self,
        space: &str,
        rows: u16,
        cols: u16,
        client: &str,
    ) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::SetSize {
                space: space.into(),
                rows,
                cols,
                client: client.into(),
            })
            .await?
        {
            Reply::SizeSet => Ok(()),
            reply => Err(Self::unexpected(reply, "a size")),
        }
    }

    /// Become the controlling client. Returns the previous holder, if any.
    pub async fn take_control(&self, client: &str) -> Result<Option<String>, ServerError> {
        match self
            .roundtrip(&Request::TakeControl {
                client: client.into(),
            })
            .await?
        {
            Reply::ControlTaken { previous } => Ok(previous),
            reply => Err(Self::unexpected(reply, "control")),
        }
    }

    /// Wait until `client` loses control, then return. The server holds this
    /// reply open until another client takes over.
    pub async fn watch_control(&self, client: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::WatchControl {
                client: client.into(),
            })
            .await?
        {
            Reply::Detached => Ok(()),
            reply => Err(Self::unexpected(reply, "a detach notice")),
        }
    }

    pub async fn set_session(&self, space: &str, session: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::SetSession {
                space: space.into(),
                session: session.into(),
            })
            .await?
        {
            Reply::SessionSet => Ok(()),
            reply => Err(Self::unexpected(reply, "a session")),
        }
    }

    pub async fn start_session(
        &self,
        params: crate::server_sessions::StartParams,
    ) -> Result<String, ServerError> {
        match self
            .roundtrip(&Request::StartSession {
                prompt: params.prompt,
                resume: params.resume,
                model: params.model,
                mode: params.mode,
                context_window: params.context_window,
                cwd: params.cwd,
                base_url: params.base_url,
                space: params.space,
            })
            .await?
        {
            Reply::SessionStarted { session } => Ok(session),
            reply => Err(Self::unexpected(reply, "a session")),
        }
    }

    pub async fn list_sessions(&self) -> Result<Vec<SessionInfo>, ServerError> {
        match self.roundtrip(&Request::ListSessions).await? {
            Reply::Sessions { sessions } => Ok(sessions),
            reply => Err(Self::unexpected(reply, "a session list")),
        }
    }

    pub async fn subscribe(
        &self,
        session: &str,
        from: u64,
    ) -> Result<(Vec<Event>, bool), ServerError> {
        match self
            .roundtrip(&Request::Subscribe {
                session: session.into(),
                from,
            })
            .await?
        {
            Reply::SessionEvents { events, done } => Ok((events, done)),
            reply => Err(Self::unexpected(reply, "session events")),
        }
    }

    pub async fn approve_session(
        &self,
        session: &str,
        id: &str,
        allow: bool,
    ) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::ApproveSession {
                session: session.into(),
                id: id.into(),
                allow,
            })
            .await?
        {
            Reply::SessionApproved => Ok(()),
            reply => Err(Self::unexpected(reply, "an approval")),
        }
    }

    pub async fn say_session(&self, session: &str, text: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::SaySession {
                session: session.into(),
                text: text.into(),
            })
            .await?
        {
            Reply::SessionSaid => Ok(()),
            reply => Err(Self::unexpected(reply, "a message")),
        }
    }

    pub async fn cancel_session(&self, session: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::CancelSession {
                session: session.into(),
            })
            .await?
        {
            Reply::SessionCancelled => Ok(()),
            reply => Err(Self::unexpected(reply, "a cancellation")),
        }
    }

    /// What every pane in a space is running right now: kind, port, state and
    /// label, in pane-id order. Re-observed on every call.
    pub async fn pane_kinds(&self, space: &str) -> Result<Vec<PaneKindInfo>, ServerError> {
        match self
            .roundtrip(&Request::PaneKinds {
                space: space.into(),
            })
            .await?
        {
            Reply::PaneKinds { panes } => Ok(panes),
            reply => Err(Self::unexpected(reply, "pane kinds")),
        }
    }

    /// Record the starting agent's label on a pane; empty clears it.
    pub async fn set_pane_label(
        &self,
        space: &str,
        pane: &str,
        label: &str,
    ) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::SetPaneLabel {
                space: space.into(),
                pane: pane.into(),
                label: label.into(),
            })
            .await?
        {
            Reply::LabelSet => Ok(()),
            reply => Err(Self::unexpected(reply, "a label")),
        }
    }
}
