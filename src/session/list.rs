//! Every session in a directory, for `forge ps` (ARCHITECTURE.md section 12.1).
//!
//! There is no index and no daemon: the logs and their lock files are the
//! truth, so this reads them each time.
//! NAIVE: every log is read in full. A session index comes if that gets slow.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::SessionError;
use super::state::{Summary, summarize};

#[derive(Debug)]
pub struct Listed {
    pub id: String,
    /// When the log was last written, so the latest event.
    pub modified: SystemTime,
    /// An error here is one unreadable log, not a failed listing: a corrupt
    /// session must not hide the healthy ones.
    pub summary: Result<Summary, SessionError>,
}

/// Newest first. A directory that does not exist yet holds no sessions.
pub fn list(dir: &Path) -> Result<Vec<Listed>, SessionError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(SessionError(format!("{}: {e}", dir.display()))),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| SessionError(format!("{}: {e}", dir.display())))?;
        let path = entry.path();
        // Skips lock files, artifact folders and anything else that is not a log.
        if path.extension().is_none_or(|ext| ext != "jsonl") || !path.is_file() {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        found.push(Listed {
            id: id.to_owned(),
            modified: entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH),
            summary: summarize(dir, id),
        });
    }
    found.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.id.cmp(&b.id)));
    Ok(found)
}
