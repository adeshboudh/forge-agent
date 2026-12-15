//! Agent loops hosted inside the per-user server (ticket #4, ADR 0001).
//!
//! The problem this solves: headless `forge "prompt"` ran the loop in the CLI
//! process (or in a per-session worker for `--detach`), so closing the
//! terminal killed a foreground run and every detached session owned its own
//! socket. Here one long-lived server owns every loop as a task, and the CLI
//! only renders events (boundaries 1 and 2: hosting lives here, never in
//! `src/agent/`).
//!
//! Protocol (in `src/server.rs`): `start_session`, `list_sessions`,
//! `subscribe` (poll new events since an offset), `approve_session`,
//! `say_session`, `cancel_session`. Polling, not push: the CLI polls
//! `subscribe` until `done`.
//!
//! Session logs stay JSONL, one event per line, under `sessions/` in the state
//! dir, and resume reopens the same file, so on-disk format and
//! `answer_dangling_calls` behavior are unchanged. While a loop runs the host
//! holds its file lock, which is exactly what `session::state` already uses
//! to report running vs waiting vs done.
//!
//! NAIVE, and labeled: the host resolves providers from its own selection and
//! credential files plus its own environment at `start_session` time, so a key
//! exported after the server started is invisible until restart; keys never
//! cross the socket. Session ids are timestamp-pid (same as the CLI used).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::compaction::CompactionConfig;
use crate::agent::events::{ApprovalChoice, ErrorCategory, Event, EventPayload, StopReason};
use crate::agent::inbox::Inbox;
use crate::agent::instructions;
use crate::agent::runtime::{RunConfig, Runtime};
use crate::providers::catalog::find;
use crate::providers::credentials::{Credentials, Resolved, resolve_key};
use crate::providers::openai_compatible::OpenAiCompatible;
use crate::providers::provider::LlmProvider;
use crate::security::permissions::{ApprovalFuture, ApprovalRequest, Approver, PermissionMode};
use crate::session::list::list;
use crate::session::store::{JsonlSession, check_id, log_path, read_events};
use crate::session::{EventLog, last_cwd};
use crate::tools::bash::Bash;
use crate::tools::edit_file::EditFile;
use crate::tools::find_files::FindFiles;
use crate::tools::grep::Grep;
use crate::tools::list_directory::ListDirectory;
use crate::tools::load_skill::LoadSkill;
use crate::tools::read_file::ReadFile;
use crate::tools::registry::ToolRegistry;
use crate::tools::todo_write::TodoWrite;
use crate::tools::write_file::WriteFile;
use crate::{session::SessionError, skills};

/// Everything `start_session` carries. One struct instead of seven arguments;
/// the fields mirror the wire `Request::StartSession` one to one.
#[derive(Debug, Clone)]
pub struct StartParams {
    pub prompt: String,
    pub resume: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub context_window: Option<u64>,
    pub cwd: String,
    pub base_url: Option<String>,
    /// The space the session's pane tools are bound to (ticket #7). `None`
    /// means no pane tools: the loop keeps the file tools only.
    pub space: Option<String>,
}

/// What `list_sessions` shows about one session: enough for the `ps` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    /// The `session_state` label (`running`, `waiting_approval`, ...).
    pub state: String,
    pub prompt: Option<String>,
    pub cwd: Option<String>,
    /// Seconds since the Unix epoch, so the client can show an age.
    pub modified: u64,
    /// Whether the server itself hosts the loop right now. A finished server
    /// session and an old worker session both replay from the same files, but
    /// only a live one takes approvals over the server.
    pub live: bool,
}

/// How the host gets a provider for a run. Production reads the server's own
/// files and environment (same precedence as the CLI); tests inject a fake.
pub trait ProviderSource: Send + Sync {
    fn resolve(
        &self,
        model_override: Option<String>,
        base_url_override: Option<String>,
    ) -> Result<(Arc<dyn LlmProvider>, String, String), String>;
}

/// Production: the server's selection, credentials and environment.
pub struct RealSource {
    dir: PathBuf,
}

impl RealSource {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
        }
    }
}

impl ProviderSource for RealSource {
    fn resolve(
        &self,
        model_override: Option<String>,
        base_url_override: Option<String>,
    ) -> Result<(Arc<dyn LlmProvider>, String, String), String> {
        use crate::providers::selection::Selection;
        let selected = Selection::in_dir(&self.dir)
            .selected()
            .map_err(|e| e.to_string())?;
        let id = selected
            .as_ref()
            .map_or("meta", |s| s.provider.as_str())
            .to_owned();
        let provider = find(&id)
            .ok_or_else(|| format!("the selected provider {id:?} is not one this forge knows"))?;
        let resolved = resolve_key(
            provider,
            |name| std::env::var(name).ok(),
            &Credentials::in_dir(&self.dir),
        )
        .map_err(|e| e.to_string())?;
        let key = match resolved {
            Resolved::Key(key, _) => Some(key.expose().to_owned()),
            Resolved::NoKeyNeeded => None,
            Resolved::Missing => {
                let var = provider.key_env.unwrap_or("the provider's key variable");
                return Err(format!(
                    "set {var} to your {} key, or run forge with no prompt and use /connect.",
                    provider.name
                ));
            }
        };
        let model = model_override
            .or_else(|| std::env::var("FORGE_MODEL").ok())
            .or_else(|| selected.map(|s| s.model))
            .or_else(|| provider.default_model.map(str::to_owned))
            .ok_or_else(|| {
                "no model chosen: pass --model, or run forge with no prompt and use /connect"
                    .to_owned()
            })?;
        let endpoint = base_url_override
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| provider.endpoint(|name| std::env::var(name).ok()));
        let adapter =
            OpenAiCompatible::new(provider.id, &endpoint, key).map_err(|e| e.to_string())?;
        Ok((Arc::new(adapter), model, provider.id.to_owned()))
    }
}

/// Tests: one fixed provider for every run.
pub struct FakeSource {
    provider: Arc<dyn LlmProvider>,
}

impl FakeSource {
    pub fn new(provider: Arc<dyn LlmProvider>) -> Self {
        Self { provider }
    }
}

impl ProviderSource for FakeSource {
    fn resolve(
        &self,
        model_override: Option<String>,
        _base_url_override: Option<String>,
    ) -> Result<(Arc<dyn LlmProvider>, String, String), String> {
        Ok((
            self.provider.clone(),
            model_override.unwrap_or_else(|| "fake-1".into()),
            "fake".into(),
        ))
    }
}

/// An answer, or somebody waiting for one. Same shape as `session::control`:
// the runtime logs the question before waiting, so an early answer is stored.
enum Slot {
    Waiting(tokio::sync::oneshot::Sender<ApprovalChoice>),
    Answered(ApprovalChoice),
}

/// Answers approvals from whoever writes to the server socket.
struct Pending(Mutex<HashMap<String, Slot>>);

impl Pending {
    fn answer(&self, id: &str, choice: ApprovalChoice) {
        let mut slots = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match slots.remove(id) {
            Some(Slot::Waiting(waiter)) => {
                let _ = waiter.send(choice);
            }
            _ => {
                slots.insert(id.to_owned(), Slot::Answered(choice));
            }
        }
    }

    fn wait(
        &self,
        id: &str,
    ) -> Result<ApprovalChoice, tokio::sync::oneshot::Receiver<ApprovalChoice>> {
        let mut slots = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(Slot::Answered(choice)) = slots.remove(id) {
            return Ok(choice);
        }
        let (waiter, receiver) = tokio::sync::oneshot::channel();
        slots.insert(id.to_owned(), Slot::Waiting(waiter));
        Err(receiver)
    }
}

struct ServerApprover {
    pending: Pending,
}

impl Approver for ServerApprover {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_> {
        Box::pin(async move {
            match self.pending.wait(&request.id) {
                Ok(choice) => choice,
                Err(receiver) => receiver.await.unwrap_or(ApprovalChoice::Deny),
            }
        })
    }
}

/// One live loop. The history holds every event the loop emitted (durable and
/// transient) so `subscribe` polling sees the same order the loop produced.
struct LiveSession {
    cancel: CancellationToken,
    inbox: Inbox,
    approver: Arc<ServerApprover>,
    history: Mutex<Vec<Event>>,
}

/// Everything the server holds about hosted loops. The file lock is held by
/// the loop task's `JsonlSession`, not here, so `ps` sees it as running.
pub struct SessionHost {
    dir: PathBuf,
    live: Mutex<HashMap<String, Arc<LiveSession>>>,
    source: Arc<dyn ProviderSource>,
    /// What the sessions' pane tools operate on (ticket #7). Set once by the
    /// server that owns both the spaces and this host; `None` where there are
    /// no spaces, in which case sessions simply get no pane tools.
    panes: Mutex<Option<Arc<dyn crate::pane_tools::AgentPanes>>>,
    /// Which space each session is bound to, from `StartSession { space }`.
    /// A resumed run keeps its original space: the binding outlives the run.
    session_spaces: Mutex<HashMap<String, String>>,
}

impl SessionHost {
    pub fn new(dir: &Path, source: Arc<dyn ProviderSource>) -> Self {
        Self {
            dir: dir.to_owned(),
            live: Mutex::new(HashMap::new()),
            source,
            panes: Mutex::new(None),
            session_spaces: Mutex::new(HashMap::new()),
        }
    }

    /// Plug in the server's panes. Called once by the server that owns both;
    /// sessions started before it (none, in practice) run without pane tools.
    pub fn set_panes(&self, panes: Arc<dyn crate::pane_tools::AgentPanes>) {
        *Self::lock(&self.panes) = Some(panes);
    }

    pub fn real(dir: &Path) -> Self {
        Self::new(dir, Arc::new(RealSource::new(dir)))
    }

    pub fn fake(dir: &Path, provider: Arc<dyn LlmProvider>) -> Self {
        Self::new(dir, Arc::new(FakeSource::new(provider)))
    }

    fn sessions_dir(&self) -> PathBuf {
        self.dir.join("sessions")
    }

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start a run. `resume` is an existing session id whose log is continued;
    /// otherwise a fresh id is made. Returns the session id.
    pub async fn start(&self, this: &Arc<Self>, params: StartParams) -> Result<String, String> {
        let StartParams {
            prompt,
            resume,
            model,
            mode,
            context_window,
            cwd,
            base_url,
            space,
        } = params;
        if prompt.trim().is_empty() {
            return Err("a session needs a prompt".into());
        }
        if cwd.trim().is_empty() {
            return Err("a session needs a working directory".into());
        }
        let permission = match mode.as_deref() {
            None | Some("work") => PermissionMode::Work,
            Some("plan") => PermissionMode::Plan,
            Some("full") => PermissionMode::Full,
            Some(other) => return Err(format!("unknown mode {other:?}")),
        };
        let id = match &resume {
            Some(old) => {
                check_id(old).map_err(|e| e.to_string())?;
                old.clone()
            }
            None => new_session_id(),
        };
        {
            let live = Self::lock(&self.live);
            if live.contains_key(&id) {
                return Err(format!("session {id} is running"));
            }
        }
        // Which space this session's pane tools may touch (ticket #7). New
        // sessions bind (or run spaceless); a resumed run keeps its original
        // space unless the caller names the same one again.
        let bound_space: Option<String> = match (&resume, space) {
            (None, space) => {
                if let Some(space) = &space {
                    Self::lock(&self.session_spaces).insert(id.clone(), space.clone());
                }
                space
            }
            (Some(_), Some(space)) => {
                let bound = Self::lock(&self.session_spaces).get(&id).cloned();
                match bound {
                    Some(bound) if bound != space => {
                        return Err(format!(
                            "session {id} belongs to space {bound}, not {space}"
                        ));
                    }
                    _ => {
                        Self::lock(&self.session_spaces).insert(id.clone(), space.clone());
                    }
                }
                Some(space)
            }
            (Some(_), None) => Self::lock(&self.session_spaces).get(&id).cloned(),
        };
        let sessions = self.sessions_dir();
        // A resumed log must exist, and a run stays in the directory it
        // started in, same rule as the CLI.
        let mut history = Vec::new();
        if let Some(old) = &resume {
            let path = log_path(&sessions, old);
            if !path.is_file() {
                return Err(format!("no session {old:?}"));
            }
            let events = read_events(&path).map_err(|e| e.to_string())?;
            if let Some(started) = last_cwd(&events)
                && started != cwd
            {
                return Err(format!(
                    "session {old} was started in {started}; run forge from there to resume it"
                ));
            }
            history = events;
        } else {
            check_id(&id).map_err(|e| e.to_string())?;
        }
        // Resolve before creating anything, so a missing key is an error, not
        // a session that immediately fails.
        let (provider, resolved_model, _provider_id) = self.source.resolve(model, base_url)?;

        // Building the registry and reading skills touch the filesystem the
        // same way the CLI does; blocking calls run here because `start` is
        // already async and short.
        let workspace = PathBuf::from(&cwd);
        let home = self
            .dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.dir.clone());
        let skills = skills::discover(&workspace, Some(&home));
        let skill_manifest = skills::manifest(&skills);
        let instructions = instructions::load(&workspace);

        let mut registry = ToolRegistry::default();
        registry
            .register(Arc::new(ReadFile))
            .map_err(|e| e.to_string())?;
        registry
            .register(Arc::new(ListDirectory))
            .map_err(|e| e.to_string())?;
        registry
            .register(Arc::new(FindFiles))
            .map_err(|e| e.to_string())?;
        registry
            .register(Arc::new(Grep))
            .map_err(|e| e.to_string())?;
        registry
            .register(Arc::new(EditFile))
            .map_err(|e| e.to_string())?;
        registry
            .register(Arc::new(WriteFile))
            .map_err(|e| e.to_string())?;
        registry
            .register(Arc::new(Bash))
            .map_err(|e| e.to_string())?;
        registry
            .register(Arc::new(TodoWrite))
            .map_err(|e| e.to_string())?;
        if !skills.is_empty() {
            registry
                .register(Arc::new(LoadSkill::new(skills)))
                .map_err(|e| e.to_string())?;
        }
        // The session's own space, if it has one: the pane tools take the
        // space at registration, never from model arguments, so a tool
        // cannot name another space. Without a space (older headless runs)
        // the loop keeps the file tools only.
        if let Some(space) = &bound_space
            && let Some(panes) = Self::lock(&self.panes).clone()
        {
            if !panes.space_exists(space) {
                return Err(format!("no such space {space:?}"));
            }
            crate::pane_tools::register_pane_tools(&mut registry, space, &panes)
                .map_err(|e| e.to_string())?;
        }

        let mut config = RunConfig::new(resolved_model, workspace);
        config.instructions = instructions;
        config.skill_manifest = skill_manifest;
        config.artifacts_dir = Some(sessions.join(&id).join("artifacts"));
        config.compaction = context_window.map(CompactionConfig::new);
        config.mode = permission;

        // Open (and lock) the log before announcing the session, so `ps`
        // already sees it as running.
        let log = match &resume {
            Some(_) => JsonlSession::open(&sessions, &id).map_err(|e| e.to_string())?,
            None => JsonlSession::create(&sessions, &id).map_err(|e| e.to_string())?,
        };

        let live = Arc::new(LiveSession {
            cancel: CancellationToken::new(),
            inbox: Inbox::default(),
            approver: Arc::new(ServerApprover {
                pending: Pending(Mutex::new(HashMap::new())),
            }),
            history: Mutex::new(history),
        });
        Self::lock(&self.live).insert(id.clone(), live.clone());

        // The loop owns the log and holds its lock until it ends. A panic
        // becomes an error event plus `run.end`; the task boundary keeps the
        // server and the other loops alive.
        let host = this.clone();
        let session_id = id.clone();
        tokio::spawn(async move {
            run_loop(LoopRun {
                host,
                session: session_id,
                live,
                log,
                provider,
                registry: Arc::new(registry),
                config,
                prompt,
            })
            .await;
        });
        Ok(id)
    }

    /// Events since `from` (a count of already-seen events), plus whether the
    /// latest run has ended. A finished session replays from its file. `done`
    /// looks past earlier runs: a resumed log already holds an old `run.end`.
    pub async fn subscribe(&self, session: &str, from: u64) -> Result<(Vec<Event>, bool), String> {
        check_id(session).map_err(|e| e.to_string())?;
        if let Some(live) = Self::lock(&self.live).get(session).cloned() {
            let history = Self::lock(&live.history);
            let start = (from as usize).min(history.len());
            let events = history[start..].to_vec();
            return Ok((events, latest_run_ended(&history)));
        }
        let path = log_path(&self.sessions_dir(), session);
        if !path.is_file() {
            return Err(format!("no session {session:?}"));
        }
        let events = read_events(&path).map_err(|e| e.to_string())?;
        let done = latest_run_ended(&events);
        let start = (from as usize).min(events.len());
        Ok((events[start..].to_vec(), done))
    }

    pub async fn approve(&self, session: &str, id: &str, allow: bool) -> Result<(), String> {
        check_id(session).map_err(|e| e.to_string())?;
        let live = Self::lock(&self.live).get(session).cloned();
        let Some(live) = live else {
            return Err(format!("session {session} is not running"));
        };
        live.pending_answer(id, allow);
        Ok(())
    }

    pub async fn say(&self, session: &str, text: String) -> Result<(), String> {
        check_id(session).map_err(|e| e.to_string())?;
        let live = Self::lock(&self.live).get(session).cloned();
        let Some(live) = live else {
            return Err(format!("session {session} is not running"));
        };
        live.inbox.push(text);
        Ok(())
    }

    pub async fn cancel(&self, session: &str) -> Result<(), String> {
        check_id(session).map_err(|e| e.to_string())?;
        let live = Self::lock(&self.live).get(session).cloned();
        let Some(live) = live else {
            return Err(format!("session {session} is not running"));
        };
        live.inbox.clear();
        live.cancel.cancel();
        Ok(())
    }

    /// What `forge ps` shows. Read from the same files as the file-based
    /// listing, so the server and a file viewer agree.
    pub async fn list(&self) -> Result<Vec<SessionInfo>, String> {
        let sessions = self.sessions_dir();
        let listed = list(&sessions).map_err(|e| e.to_string())?;
        let live = Self::lock(&self.live);
        let mut out = Vec::with_capacity(listed.len());
        for entry in listed {
            let modified = entry
                .modified
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let is_live = live.contains_key(&entry.id);
            match entry.summary {
                Ok(summary) => out.push(SessionInfo {
                    id: entry.id,
                    state: summary.state.label().to_owned(),
                    prompt: summary.prompt,
                    cwd: summary.cwd,
                    modified,
                    live: is_live,
                }),
                Err(_) => out.push(SessionInfo {
                    id: entry.id,
                    state: "unreadable".into(),
                    prompt: None,
                    cwd: None,
                    modified,
                    live: is_live,
                }),
            }
        }
        Ok(out)
    }

    fn remove(&self, session: &str) {
        Self::lock(&self.live).remove(session);
    }
}

/// Whether the latest run in these events has ended. Earlier runs do not
/// count: a resumed log already holds an old `run.end` while the new run is
/// still going.
fn latest_run_ended(events: &[Event]) -> bool {
    let last_start = events
        .iter()
        .rposition(|e| matches!(&e.payload, EventPayload::RunStart { .. }));
    match last_start {
        Some(first) => events[first..]
            .iter()
            .any(|e| matches!(&e.payload, EventPayload::RunEnd { .. })),
        None => false,
    }
}

impl LiveSession {
    fn pending_answer(&self, id: &str, allow: bool) {
        self.approver.pending.answer(
            id,
            if allow {
                ApprovalChoice::Allow
            } else {
                ApprovalChoice::Deny
            },
        );
    }
}

/// The loop task. Records everything the loop emits into the live history;
/// the log itself keeps the durable subset.
struct LoopRun {
    host: Arc<SessionHost>,
    session: String,
    live: Arc<LiveSession>,
    log: JsonlSession,
    provider: Arc<dyn LlmProvider>,
    registry: Arc<ToolRegistry>,
    config: RunConfig,
    prompt: String,
}

async fn run_loop(run: LoopRun) {
    let LoopRun {
        host,
        session,
        live,
        mut log,
        provider,
        registry,
        config,
        prompt,
    } = run;
    let (render_tx, mut render_rx) = mpsc::channel::<Event>(1024);
    // Drain the render channel into the shared history while the loop runs.
    // Without this a full channel would stall the loop, and nobody watching
    // must mean no backpressure on the run.
    let history_writer = live.clone();
    let drain = tokio::spawn(async move {
        while let Some(event) = render_rx.recv().await {
            SessionHost::lock(&history_writer.history).push(event);
        }
    });

    let cancel = live.cancel.clone();
    let inbox = live.inbox.clone();
    let approver = live.approver.clone();
    // The catch boundary: the loop runs in its own task, so a panic ends as
    // a `JoinError` here instead of taking the server or the other loops down.
    // The log moves in with it; on a panic it is dropped and unwound, the
    // file lock is released, and the outer task reopens the log to record
    // what happened.
    let joined = tokio::spawn(async move {
        let runtime = Runtime::new(provider, registry, config)
            .with_approver(approver)
            .with_inbox(inbox);
        runtime.run(&prompt, &mut log, render_tx, cancel).await
    })
    .await;
    match joined {
        Ok(Ok(_)) => {}
        Ok(Err(SessionError(message))) => {
            // The log failed: keep what the viewers already have and stop.
            // The file already says as much as it can.
            let _ = message;
        }
        Err(join_error) => {
            // One loop panicking must not take the server or the other loops
            // down. Record it as a session error, the same shape a provider
            // failure takes, then end the run as failed.
            let message = join_message(join_error);
            // Reopen: the panicked task's log was dropped with it, so the
            // lock is free again.
            match JsonlSession::open(&host.sessions_dir(), &session) {
                Ok(mut log) => {
                    let turn = log.events().last().map_or(0, |e| e.turn);
                    for payload in [
                        EventPayload::Error {
                            message,
                            category: ErrorCategory::Internal,
                            recoverable: false,
                        },
                        EventPayload::RunEnd {
                            reason: StopReason::Error,
                        },
                    ] {
                        match log.append(turn, payload.clone()) {
                            Ok(event) => SessionHost::lock(&live.history).push(event),
                            Err(_) => push_history(&live, turn, payload),
                        }
                    }
                }
                Err(_) => {
                    for payload in [
                        EventPayload::Error {
                            message,
                            category: ErrorCategory::Internal,
                            recoverable: false,
                        },
                        EventPayload::RunEnd {
                            reason: StopReason::Error,
                        },
                    ] {
                        push_history(&live, 0, payload);
                    }
                }
            }
        }
    }
    // The render sender is dropped with the run, so the drain ends; wait for
    // it so `subscribe` already sees `run.end` before the session leaves the
    // live map.
    let _ = drain.await;
    host.remove(&session);
}

fn push_history(live: &Arc<LiveSession>, turn: u32, payload: EventPayload) {
    let event = Event {
        seq: live.history.lock().map_or(0, |h| h.len() as u64),
        ts: jiff::Timestamp::now().to_string(),
        turn,
        payload,
    };
    SessionHost::lock(&live.history).push(event);
}

fn join_message(error: tokio::task::JoinError) -> String {
    match error.try_into_panic() {
        Ok(panicked) => {
            if let Some(text) = panicked.downcast_ref::<String>() {
                format!("the agent loop panicked: {text}")
            } else if let Some(text) = panicked.downcast_ref::<&str>() {
                format!("the agent loop panicked: {text}")
            } else {
                "the agent loop panicked".into()
            }
        }
        Err(_) => "the agent loop stopped".into(),
    }
}

/// NAIVE: unique enough for one user, but a long number to copy. Same shape
/// as the CLI's ids, so old and new sessions sort together.
fn new_session_id() -> String {
    format!(
        "{}-{}",
        jiff::Timestamp::now().as_millisecond(),
        std::process::id()
    )
}
