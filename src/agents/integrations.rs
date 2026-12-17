//! Turning a found harness on and off (`/config` → Integrations).
//!
//! "On" has no state of its own. It means a profile file exists in the user's
//! folder, so what the settings screen does is exactly what a person could do
//! with a text editor, and `forge agents` shows the same truth.
//!
//! Rules, all about not surprising the person:
//! - **Never overwrite.** A file is created only if nothing is there. A file
//!   the person edited, or wrote before this screen existed, is "customised":
//!   it is shown, never rewritten, never deleted by a toggle.
//! - **Only our own file is removed.** Turning off deletes a file only if it is
//!   byte-for-byte what we would have written.
//! - **Not found cannot be turned on.** The profile would point at nothing.
//! - **On is not approved.** It lets the model *ask* to launch the program;
//!   each launch still needs the person's approval.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use super::{Found, Harness};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    /// The file is the one this screen writes.
    On,
    /// A file is there and it is not ours (edited, or written by hand).
    Customised,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub found: Found,
    pub state: State,
}

impl Row {
    pub fn file(&self, folder: &Path) -> PathBuf {
        folder.join(format!("{}.md", self.found.harness.command))
    }
}

/// What this screen writes for a harness. The header is the profile format
/// (`profile.rs`); the posture is not in it, because the launcher decides the
/// flags per harness.
pub fn template(harness: &Harness) -> String {
    format!(
        "---\ndescription: {name}, run as a separate program for one job.\nharness: {command}\n---\n\
         Do only what the brief asks, and say what you did.\n",
        name = harness.name,
        command = harness.command,
    )
}

fn state_of(file: &Path, harness: &Harness) -> State {
    match fs::symlink_metadata(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => State::Off,
        // Anything else there (a link, a folder, an unreadable file) is not ours.
        Ok(m) if m.is_file() && fs::read_to_string(file).is_ok_and(|t| t == template(harness)) => {
            State::On
        }
        _ => State::Customised,
    }
}

/// One row per known harness, as it stands on disk now.
pub fn rows(found: Vec<Found>, folder: &Path) -> Vec<Row> {
    found
        .into_iter()
        .map(|found| {
            let state = state_of(
                &folder.join(format!("{}.md", found.harness.command)),
                found.harness,
            );
            Row { found, state }
        })
        .collect()
}

/// Flip a row. Returns what to tell the person, or why not. The row is
/// re-read from disk first, so a file changed since the screen opened is
/// judged as it is now.
pub fn toggle(row: &mut Row, folder: &Path) -> Result<String, String> {
    let harness = row.found.harness;
    let file = row.file(folder);
    row.state = state_of(&file, harness);
    match row.state {
        State::Customised => Err(format!(
            "{} is there and was changed by hand, so it is left alone: {}",
            harness.command,
            file.display()
        )),
        State::On => {
            fs::remove_file(&file)
                .map_err(|e| format!("could not remove {}: {e}", file.display()))?;
            row.state = State::Off;
            Ok(format!("{} is off", harness.name))
        }
        State::Off => {
            if row.found.path.is_none() {
                return Err(format!(
                    "{} is not found on this machine, so it cannot be turned on",
                    harness.name
                ));
            }
            fs::create_dir_all(folder)
                .map_err(|e| format!("could not make {}: {e}", folder.display()))?;
            // create_new: if a file appeared a moment ago, it is not ours to replace.
            let mut out = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file)
                .map_err(|e| format!("could not write {}: {e}", file.display()))?;
            out.write_all(template(harness).as_bytes())
                .map_err(|e| format!("could not write {}: {e}", file.display()))?;
            row.state = State::On;
            Ok(format!(
                "{} is on: the model may ask to run it, and you approve each time",
                harness.name
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{KNOWN, profile};

    fn here(i: usize) -> Found {
        Found {
            harness: &KNOWN[i],
            path: Some(PathBuf::from("/bin/x")),
        }
    }

    fn missing(i: usize) -> Found {
        Found {
            harness: &KNOWN[i],
            path: None,
        }
    }

    #[test]
    fn what_is_written_is_a_profile_the_loader_accepts() {
        for h in &KNOWN {
            let dir = tempfile::tempdir().unwrap();
            let mut row = Row {
                found: Found {
                    harness: h,
                    path: Some(PathBuf::from("/bin/x")),
                },
                state: State::Off,
            };
            toggle(&mut row, dir.path()).unwrap();
            let loaded = profile::load(dir.path());
            assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
            assert_eq!(loaded.profiles.len(), 1);
            assert!(
                matches!(&loaded.profiles[0].kind, profile::Kind::External { harness, .. } if harness.command == h.command)
            );
        }
    }

    #[test]
    fn on_then_off_leaves_nothing_and_the_row_follows_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut row = rows(vec![here(0)], dir.path()).remove(0);
        assert_eq!(row.state, State::Off);
        toggle(&mut row, dir.path()).unwrap();
        assert_eq!(row.state, State::On);
        assert_eq!(rows(vec![here(0)], dir.path())[0].state, State::On);
        toggle(&mut row, dir.path()).unwrap();
        assert_eq!(row.state, State::Off);
        assert!(!row.file(dir.path()).exists());
    }

    #[test]
    fn a_file_the_person_edited_is_never_overwritten_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut row = rows(vec![here(1)], dir.path()).remove(0);
        let file = row.file(dir.path());
        let mine = "---\ndescription: mine\nharness: codex\n---\nmy words\n";
        fs::write(&file, mine).unwrap();
        // The row was Off when the screen opened; the file came later.
        let error = toggle(&mut row, dir.path()).unwrap_err();
        assert!(error.contains("by hand"), "{error}");
        assert_eq!(row.state, State::Customised);
        assert_eq!(fs::read_to_string(&file).unwrap(), mine);
        toggle(&mut row, dir.path()).unwrap_err();
        assert_eq!(fs::read_to_string(&file).unwrap(), mine);
    }

    #[test]
    fn something_that_is_not_a_file_counts_as_the_person_s() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("codex.md")).unwrap();
        assert_eq!(rows(vec![here(1)], dir.path())[0].state, State::Customised);
    }

    #[test]
    fn a_harness_that_is_not_here_cannot_be_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut row = rows(vec![missing(2)], dir.path()).remove(0);
        let error = toggle(&mut row, dir.path()).unwrap_err();
        assert!(error.contains("not found"), "{error}");
        assert_eq!(row.state, State::Off);
        assert!(!row.file(dir.path()).exists());
    }

    #[test]
    fn one_that_was_turned_on_and_then_uninstalled_can_still_be_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut row = rows(vec![here(0)], dir.path()).remove(0);
        toggle(&mut row, dir.path()).unwrap();
        let mut row = rows(vec![missing(0)], dir.path()).remove(0);
        assert_eq!(row.state, State::On);
        toggle(&mut row, dir.path()).unwrap();
        assert!(!row.file(dir.path()).exists());
    }
}
