//! JSONL session files (ARCHITECTURE.md section 12): one event per line, one
//! writer, and a newline as the commit marker.
//!
//! NAIVE: a line survives the process dying but not the machine losing power,
//! because nothing calls `fsync`. Writes are also synchronous on the async
//! thread, which is fine for short lines on a local disk.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
#[cfg(windows)]
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::{EventLog, SessionError, stamp};
use crate::agent::events::{Event, EventPayload};
use crate::platform::{create_private_dir, private_file};

fn failed(what: &str, path: &Path, error: impl std::fmt::Display) -> SessionError {
    SessionError(format!("{what} {}: {error}", path.display()))
}

/// An id becomes a file name, so it may not contain a path.
pub fn check_id(id: &str) -> Result<(), SessionError> {
    let safe = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if safe {
        Ok(())
    } else {
        Err(SessionError(format!("invalid session id {id:?}")))
    }
}

pub fn log_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.jsonl"))
}

pub(super) fn lock_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.lock"))
}

/// The committed events and how many bytes they occupy. Anything after the last
/// newline is a line that was never finished.
pub(super) fn parse(path: &Path, bytes: &[u8]) -> Result<(Vec<Event>, usize), SessionError> {
    let committed = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let events = bytes[..committed]
        .split_inclusive(|&b| b == b'\n')
        .enumerate()
        .map(|(number, line)| {
            // A finished line that does not parse is corruption, not a crash.
            serde_json::from_slice(line)
                .map_err(|e| failed(&format!("bad line {} in", number + 1), path, e))
        })
        .collect::<Result<_, _>>()?;
    Ok((events, committed))
}

/// Read without locking or repairing, for observers of a live session.
pub fn read_events(path: &Path) -> Result<Vec<Event>, SessionError> {
    let bytes = fs::read(path).map_err(|e| failed("cannot read", path, e))?;
    Ok(parse(path, &bytes)?.0)
}

/// Exclusive advisory lock. The kernel releases it when the process dies,
/// however it dies, which is what a "pid file" cannot promise.
fn lock(dir: &Path, id: &str) -> Result<File, SessionError> {
    let path = lock_path(dir, id);
    let file = private_file(OpenOptions::new().write(true).create(true).truncate(false))
        .open(&path)
        .map_err(|e| failed("cannot open", &path, e))?;
    file.try_lock()
        .map_err(|e| failed("session is in use:", &path, e))?;
    Ok(file)
}

pub struct JsonlSession {
    path: PathBuf,
    file: File,
    events: Vec<Event>,
    /// Set after a failed write, which may have left half a line behind.
    broken: bool,
    /// Held for the life of the session. Dropping it releases the lock.
    _lock: File,
}

impl JsonlSession {
    pub fn create(dir: &Path, id: &str) -> Result<Self, SessionError> {
        check_id(id)?;
        // Logs hold file contents and prompts: owner only.
        create_private_dir(dir).map_err(|e| failed("cannot create", dir, e))?;
        let lock = lock(dir, id)?;
        let path = log_path(dir, id);
        let file = private_file(OpenOptions::new().append(true).create_new(true))
            .open(&path)
            .map_err(|e| failed("cannot create", &path, e))?;
        Ok(Self {
            path,
            file,
            events: Vec::new(),
            broken: false,
            _lock: lock,
        })
    }

    /// Reopen for writing, cutting off a torn last line first. Without that the
    /// next event would be glued onto the fragment and both would be lost.
    pub fn open(dir: &Path, id: &str) -> Result<Self, SessionError> {
        check_id(id)?;
        let path = log_path(dir, id);
        // Before locking, so a mistyped id leaves no stray lock file.
        if let Err(e) = path.metadata()
            && e.kind() == ErrorKind::NotFound
        {
            return Err(SessionError(format!("no session {id:?}")));
        }
        let lock = lock(dir, id)?;
        let mut options = OpenOptions::new();
        options.read(true);
        // Unix: append mode, so every write lands at the end. Windows: append
        // mode grants no right to shorten the file, and cutting a torn line
        // needs it, so open for writing and move to the end by hand. Nothing
        // else writes this log: the lock above is held.
        #[cfg(unix)]
        options.append(true);
        #[cfg(windows)]
        options.write(true);
        let mut file = options
            .open(&path)
            .map_err(|e| failed("cannot open", &path, e))?;

        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| failed("cannot read", &path, e))?;
        let (events, committed) = parse(&path, &bytes)?;
        if committed < bytes.len() {
            tracing::warn!(path = %path.display(), "dropping an unfinished last line");
            file.set_len(committed as u64)
                .map_err(|e| failed("cannot repair", &path, e))?;
        }
        #[cfg(windows)]
        file.seek(SeekFrom::End(0))
            .map_err(|e| failed("cannot reach the end of", &path, e))?;
        Ok(Self {
            path,
            file,
            events,
            broken: false,
            _lock: lock,
        })
    }
}

impl EventLog for JsonlSession {
    fn append(&mut self, turn: u32, payload: EventPayload) -> Result<Event, SessionError> {
        let event = stamp(self.events.len(), turn, payload);
        if !event.payload.is_durable() {
            return Ok(event);
        }
        if self.broken {
            return Err(failed(
                "refusing to append to",
                &self.path,
                "earlier failure",
            ));
        }
        let mut line =
            serde_json::to_vec(&event).map_err(|e| failed("cannot encode for", &self.path, e))?;
        line.push(b'\n');
        if let Err(e) = self.file.write_all(&line) {
            self.broken = true;
            return Err(failed("cannot write", &self.path, e));
        }
        self.events.push(event.clone());
        Ok(event)
    }

    fn events(&self) -> &[Event] {
        &self.events
    }
}
