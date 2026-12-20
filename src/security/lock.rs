//! The path lock: which files a worker may change.
//!
//! The problem. A manager that hands a worker "make this test pass" has said, in
//! words, "do not edit the test" and "change only these files". Words are not a
//! boundary (a prompt is not a security boundary): a worker that finds the test
//! in its way can rewrite the test, and the work *looks* done. So the rule has
//! to live where every write passes, and be fixed before the worker starts.
//!
//! Who else does this. Codex's sandbox lists writable roots and keeps `.git`
//! read-only; Claude Code has allow and deny rules per tool and path (the deny
//! wins); opencode has per-path edit permissions. Recalled from their
//! documentation, not read from their source in this repo, so treat the details
//! as unverified. They agree on the two-list shape, and on the deny list winning.
//!
//! Ours: two lists, both from the manager's call, both fixed at spawn:
//!
//! - `files`: the only paths the worker may change (a file, or a folder and
//!   everything under it). Required for any worker that can edit.
//! - `locked`: paths it may not change, even inside `files`. A Rust unit test
//!   lives in `src/` next to the code, so "allow `src`" alone could not keep the
//!   test out of reach.
//!
//! A lock can only *narrow* what the worker can do: it never grants a path the
//! rest of the permission layer refuses (`.git`, `.forge-agent`, outside the
//! workspace), and the manager, a model, cannot widen it from inside a run.
//!
//! NAIVE: whole paths only, no patterns (`tests/*.rs`); case-sensitive; and it
//! binds the file-writing tools, not a shell. Today a worker has no shell, so
//! these are the only ways it can write. The day a worker gets `bash`, this is
//! no longer enough: Codex uses an operating-system sandbox for that, and so
//! must we. The manager's own `git diff --name-only` check stays as the second
//! lock either way.

use std::path::{Path, PathBuf};

use super::paths::{resolve_for_write, resolve_in_workspace};

/// A list this long is not a scope, it is "anything".
const MAX_ENTRIES: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteLock {
    /// Workspace-relative, links already followed. Empty: no restriction.
    allow: Vec<PathBuf>,
    deny: Vec<PathBuf>,
}

impl WriteLock {
    /// Check and resolve both lists against the workspace. Refuses a path that
    /// leaves it or is protected, so a bad list fails when the worker is
    /// started, not halfway through its work.
    pub fn new(workspace: &Path, files: &[String], locked: &[String]) -> Result<Self, String> {
        if files.len() > MAX_ENTRIES || locked.len() > MAX_ENTRIES {
            return Err(format!(
                "files and locked take at most {MAX_ENTRIES} paths each: a list that long is not a scope"
            ));
        }
        let resolve =
            |list: &[String], what: &str, protect: bool| -> Result<Vec<PathBuf>, String> {
                list.iter()
                    .map(|path| {
                        if path.trim().is_empty() {
                            return Err(format!("{what}: a path is empty"));
                        }
                        let found = if protect {
                            resolve_for_write(path, workspace)
                        } else {
                            resolve_in_workspace(path, workspace)
                        }
                        .map_err(|e| format!("{what}: {path}: {e}"))?;
                        if found.relative.as_os_str().is_empty() {
                            return Err(format!(
                                "{what}: {path} is the whole workspace, not a scope"
                            ));
                        }
                        Ok(found.relative)
                    })
                    .collect()
            };
        Ok(Self {
            allow: resolve(files, "files", true)?,
            deny: resolve(locked, "locked", false)?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }

    /// May the worker change `relative` (as `resolve_for_write` gave it, so dots
    /// and links are already folded)? `Err` is written for the worker to read.
    pub fn check(&self, relative: &Path) -> Result<(), String> {
        let shown = crate::platform::slashed(relative);
        // `Path::starts_with` compares whole components: `src/lib.rs.bak` is
        // not inside `src/lib.rs`.
        if self.deny.iter().any(|d| relative.starts_with(d)) {
            return Err(format!(
                "{shown} is locked for this task, so it is not changed. If the task needs it \
                 changed, use ask_manager and say why"
            ));
        }
        if !self.allow.is_empty() && !self.allow.iter().any(|a| relative.starts_with(a)) {
            let list: Vec<String> = self
                .allow
                .iter()
                .map(|p| crate::platform::slashed(p))
                .collect();
            return Err(format!(
                "{shown} is outside the files this task allows ({}). If the task needs it, \
                 use ask_manager and say why",
                list.join(", ")
            ));
        }
        Ok(())
    }

    /// The two lists as given back to people and to the log, in the order made.
    pub fn lists(&self) -> (Vec<String>, Vec<String>) {
        let show = |v: &[PathBuf]| v.iter().map(|p| crate::platform::slashed(p)).collect();
        (show(&self.allow), show(&self.deny))
    }
}
