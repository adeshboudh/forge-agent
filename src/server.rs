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
//! NAIVE: the tree is one level (spaces hold panes; tabs and splits are
//! ticket #5), IDs are counters (a restart reuses them, but nothing persists
//! yet), and input is UTF-8 text (raw keys and mouse wait for the TUI in
//! ticket #6). The server never touches the agent loop (ticket #4).

use std::collections::HashMap;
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
use crate::pane::{Pane, PaneSpec, Snapshot};
use crate::server_sessions::{SessionHost, SessionInfo};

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
    },
    ReadSnapshot {
        space: String,
        pane: String,
        tail_lines: usize,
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
    PaneClosed,
    SpaceClosed,
    ShuttingDown,
    Status {
        pid: u32,
        spaces: usize,
        panes: usize,
    },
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

/// The socket lives directly under the state directory (`~/.forge-agent`),
/// beside `sessions/`. Tests pass a temp directory instead and never touch
/// the real home.
pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join("server.sock")
}

/// A space: a folder and the shells opened on it. Several spaces may share
/// one folder (parent spec); the server does not lock, it only shows the
/// overlap to clients via `ListSpaces`.
struct Space {
    folder: PathBuf,
    panes: HashMap<String, Arc<Pane>>,
}

/// Everything the accept loop and the handlers share. Panes live here, in
/// no connection task, which is why a pane outlives every client. Sessions
/// live here too: each loop runs as a task behind a catch boundary (ticket
/// #4), so one panicking loop cannot take the shells or the other loops down.
struct State {
    spaces: Mutex<HashMap<String, Space>>,
    next_space: AtomicU64,
    next_pane: AtomicU64,
    sessions: Arc<SessionHost>,
}

impl State {
    fn list(&self) -> Vec<SpaceInfo> {
        let mut spaces: Vec<SpaceInfo> = lock(&self.spaces)
            .iter()
            .map(|(id, space)| SpaceInfo {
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
            })
            .collect();
        spaces.sort_by(|a, b| a.id.cmp(&b.id));
        spaces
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
}

/// A poisoned lock means a handler panicked mid-write. The map is still
/// valid, so serve from it rather than fail every later request too.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(message: impl Into<String>) -> (Reply, bool) {
    (
        Reply::Error {
            message: message.into(),
        },
        false,
    )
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
            let id = format!("space-{}", state.next_space.fetch_add(1, Ordering::Relaxed));
            lock(&state.spaces).insert(
                id.clone(),
                Space {
                    folder: folder.into(),
                    panes: HashMap::new(),
                },
            );
            (Reply::SpaceCreated { space: id }, false)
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
            let spec = PaneSpec {
                program,
                args,
                cwd: Some(open.folder.clone()),
                rows,
                cols,
            };
            match Pane::spawn(&spec) {
                Ok(pane) => {
                    let id = format!("pane-{}", state.next_pane.fetch_add(1, Ordering::Relaxed));
                    open.panes.insert(id.clone(), Arc::new(pane));
                    (Reply::PaneCreated { space, pane: id }, false)
                }
                Err(error) => failed(format!("cannot start the program: {error}")),
            }
        }
        Request::SendInput { space, pane, data } => {
            let found = lock(&state.spaces)
                .get(&space)
                .and_then(|open| open.panes.get(&pane).cloned());
            let Some(target) = found else {
                return failed(match lock(&state.spaces).contains_key(&space) {
                    true => format!("no such pane {pane:?} in {space:?}"),
                    false => format!("no such space {space:?}"),
                });
            };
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
            let found = lock(&state.spaces)
                .get(&space)
                .and_then(|open| open.panes.get(&pane).cloned());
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
        Request::ClosePane { space, pane } => {
            let mut spaces = lock(&state.spaces);
            let Some(open) = spaces.get_mut(&space) else {
                return failed(format!("no such space {space:?}"));
            };
            match open.panes.remove(&pane) {
                // Dropping the last `Arc` kills the program (see `Pane`).
                Some(_) => (Reply::PaneClosed, false),
                None => failed(format!("no such pane {pane:?} in {space:?}")),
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
                    panes: spaces.values().map(|s| s.panes.len()).sum(),
                },
                false,
            )
        }
        Request::StartSession {
            prompt,
            resume,
            model,
            mode,
            context_window,
            cwd,
            base_url,
        } => {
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
        spaces: Mutex::new(HashMap::new()),
        next_space: AtomicU64::new(1),
        next_pane: AtomicU64::new(1),
        sessions: Arc::new(SessionHost::real(dir)),
    });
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
        spaces: Mutex::new(HashMap::new()),
        next_space: AtomicU64::new(1),
        next_pane: AtomicU64::new(1),
        sessions: Arc::new(SessionHost::fake(dir, provider)),
    });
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

    pub async fn send_input(&self, space: &str, pane: &str, data: &str) -> Result<(), ServerError> {
        match self
            .roundtrip(&Request::SendInput {
                space: space.into(),
                pane: pane.into(),
                data: data.into(),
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
}
