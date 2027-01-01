//! Where events are recorded (ARCHITECTURE.md section 12).

pub mod control;
pub mod follow;
pub mod ipc;
pub mod list;
pub mod name;
pub mod pictures;
pub mod repair;
pub mod state;
pub mod store;
pub mod usage;

use std::fmt;

use crate::agent::events::{Event, EventPayload};

/// The log could not be written or read. Fatal: a run that cannot record what
/// it did must not keep doing things.
#[derive(Debug)]
pub struct SessionError(pub String);

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session log: {}", self.0)
    }
}

impl std::error::Error for SessionError {}

pub trait EventLog {
    /// Stamp a payload with `seq` and time and return the event. Durable events
    /// are stored. Transient ones are not, and leave `seq` where it was, so a
    /// gap in the log always means loss.
    fn append(&mut self, turn: u32, payload: EventPayload) -> Result<Event, SessionError>;
    fn events(&self) -> &[Event];
}

fn stamp(seq: usize, turn: u32, payload: EventPayload) -> Event {
    Event {
        seq: seq as u64,
        ts: jiff::Timestamp::now().to_string(),
        turn,
        payload,
    }
}

/// Keeps events in memory, for tests.
#[derive(Default)]
pub struct MemoryLog {
    events: Vec<Event>,
}

impl EventLog for MemoryLog {
    fn append(&mut self, turn: u32, payload: EventPayload) -> Result<Event, SessionError> {
        let event = stamp(self.events.len(), turn, payload);
        if event.payload.is_durable() {
            self.events.push(event.clone());
        }
        Ok(event)
    }

    fn events(&self) -> &[Event] {
        &self.events
    }
}

/// Where the latest run was started. `None` for a log with no run yet.
///
/// A resumed session applies relative paths to whatever directory it is run
/// from, so the caller should refuse a directory other than this one.
pub fn last_cwd(history: &[Event]) -> Option<&str> {
    history.iter().rev().find_map(|e| match &e.payload {
        EventPayload::RunStart { cwd, .. } => Some(cwd.as_str()),
        _ => None,
    })
}
