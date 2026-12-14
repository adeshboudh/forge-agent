//! A session's state is computed from its log and lock, never stored. A stored
//! "running" flag would stay true after a crash.

use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::path::Path;

use super::SessionError;
use super::store::{check_id, lock_path, log_path, read_events};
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
fn is_held(dir: &Path, id: &str) -> Result<bool, SessionError> {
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
        Some(StopReason::FinalResponse) => SessionState::Completed,
        Some(StopReason::Cancelled) => SessionState::Cancelled,
        Some(
            StopReason::MaxTurns
            | StopReason::MaxToolCalls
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

/// What `forge ps` shows about one session: its state and, from the latest
/// run, where it started and what it was asked.
#[derive(Debug)]
pub struct Summary {
    pub state: SessionState,
    pub cwd: Option<String>,
    pub prompt: Option<String>,
}

pub fn summarize(dir: &Path, id: &str) -> Result<Summary, SessionError> {
    check_id(id)?;
    // Lock first: a run that finishes in between still shows its `run.end`.
    let held = is_held(dir, id)?;
    let events = read_events(&log_path(dir, id))?;
    let latest = events.iter().rev().find_map(|e| match &e.payload {
        EventPayload::RunStart { cwd, input, .. } => Some((cwd.clone(), input.clone())),
        _ => None,
    });
    Ok(Summary {
        state: derive(&events, held),
        cwd: latest.as_ref().map(|(cwd, _)| cwd.clone()),
        prompt: latest.map(|(_, input)| input),
    })
}

pub fn session_state(dir: &Path, id: &str) -> Result<SessionState, SessionError> {
    Ok(summarize(dir, id)?.state)
}
