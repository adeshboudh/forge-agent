//! A session's state is computed from its log and lock, never stored. A stored
//! "running" flag would stay true after a crash.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::Path;

use super::SessionError;
use super::store::{check_id, lock_path, log_path, read_events};
use crate::agent::compaction::measured_tokens;
use crate::agent::events::{Event, EventPayload, StopReason};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Running,
    WaitingApproval,
    Completed,
    Cancelled,
    Failed,
    Interrupted,
}

/// Is a writer alive? Probes with a shared lock so two observers never block
/// each other.
///
/// NAIVE: a writer that opens during the probe is wrongly told the session is
/// in use. The window is microseconds; a per-session socket replaces this.
pub(super) fn is_held(dir: &Path, id: &str) -> Result<bool, SessionError> {
    let path = lock_path(dir, id);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(SessionError(format!("{}: {e}", path.display()))),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(SessionError(format!("{}: {e}", path.display()))),
    }
}

/// The state of the latest run.
fn derive(events: &[Event], held: bool) -> SessionState {
    let mut waiting: Vec<&str> = Vec::new();
    let mut ended = None;
    for event in events {
        match &event.payload {
            EventPayload::RunStart { .. } => {
                waiting.clear();
                ended = None;
            }
            EventPayload::ApprovalRequired { id, .. } => waiting.push(id),
            EventPayload::ApprovalDecision { id, .. } => waiting.retain(|w| w != id),
            EventPayload::RunEnd { reason } => ended = Some(*reason),
            _ => {}
        }
    }
    match ended {
        // NAIVE: a worker waiting for its manager's answer is shown as done;
        // a state of its own (paused) comes when something needs to tell them apart.
        Some(StopReason::FinalResponse | StopReason::NeedsInput) => SessionState::Completed,
        Some(StopReason::Cancelled) => SessionState::Cancelled,
        Some(
            StopReason::MaxTurns
            | StopReason::MaxToolCalls
            | StopReason::TimeLimit
            | StopReason::BudgetExhausted
            | StopReason::PolicyBlocked
            | StopReason::Error,
        ) => SessionState::Failed,
        None if !held => SessionState::Interrupted,
        None if waiting.is_empty() => SessionState::Running,
        None => SessionState::WaitingApproval,
    }
}

impl SessionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// How many trailing events a summary keeps for a viewer to show.
const RECENT: usize = 5;

/// What `forge ps` and the terminal view show about one session: its state and,
/// from the latest run, where it started, what it was asked and which model
/// answers.
#[derive(Debug)]
pub struct Summary {
    pub state: SessionState,
    /// What the session is called: a rename if there is one, else the first
    /// message of the first run (`session::name`).
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    /// The loop iteration of the newest event.
    pub turn: u32,
    /// What compaction measures against; `None` when it is off.
    pub context_window: Option<u64>,
    /// The size of the last prompt, if a measurement still applies.
    pub context_tokens: Option<u64>,
    /// The newest events, oldest first.
    pub recent: Vec<Event>,
}

pub fn summarize(dir: &Path, id: &str) -> Result<Summary, SessionError> {
    check_id(id)?;
    // Lock first: a run that finishes in between still shows its `run.end`.
    let held = is_held(dir, id)?;
    let events = read_events(&log_path(dir, id))?;
    let latest = events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::RunStart {
            cwd,
            input,
            model,
            context_window,
            ..
        } => Some((cwd.clone(), input.clone(), model.clone(), *context_window)),
        _ => None,
    });
    let mut name = super::name::Name::default();
    for event in &events {
        name.see(&event.payload);
    }
    Ok(Summary {
        state: derive(&events, held),
        name: name.get().map(str::to_owned),
        cwd: latest.as_ref().map(|(cwd, ..)| cwd.clone()),
        prompt: latest.as_ref().map(|(_, input, ..)| input.clone()),
        model: latest.as_ref().map(|(_, _, model, _)| model.clone()),
        turn: events.last().map_or(0, |e| e.turn),
        context_window: latest.and_then(|(.., window)| window),
        context_tokens: measured_tokens(&events),
        recent: events[events.len().saturating_sub(RECENT)..].to_vec(),
    })
}

pub fn session_state(dir: &Path, id: &str) -> Result<SessionState, SessionError> {
    Ok(summarize(dir, id)?.state)
}
