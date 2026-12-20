//! The project's own `.forge-agent/` folder: what forge keeps beside the code.
//!
//! Two jobs, both about git and neither about the model:
//!
//! 1. `ensure` gives the folder its own `.gitignore`, so forge never has to
//!    edit the user's root one. Git reads nested ignore files, so the folder
//!    says for itself what is private and everything else is committed.
//! 2. `warning` tells the user when a *parent* ignore rule hides a folder
//!    that is meant to be committed. A nested file cannot override a parent
//!    that ignores the whole directory, so the only honest move is to say so.
//!
//! The folders (`skills/`, `work/`) are meant to be committed; the user's own
//! `~/.forge-agent` (sessions, credentials) is a different directory and is
//! not handled here.
//!
//! NAIVE: `warning` asks the `git` binary. Without git, or outside a
//! repository, it says nothing, because nothing is being committed then.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// The folder, relative to the workspace.
pub const DIR: &str = ".forge-agent";
/// The subfolders that belong in version control.
const TRACKED: [&str; 2] = ["skills", "work"];

const NESTED_IGNORE: &str = "\
# Written by forge. Everything in this folder is committed except what is listed.
# A skill, a milestone and a plan are part of the project, like code.
sessions/
";

/// Create `.forge-agent/` with its own `.gitignore`. An existing file is never
/// touched: if the user edited it, their version stands.
///
/// Nothing calls this at startup. A folder appearing in every directory forge
/// is run in would be rude; the first thing that writes into the project's
/// folder calls it.
pub fn ensure(workspace: &Path) -> io::Result<()> {
    let dir = workspace.join(DIR);
    fs::create_dir_all(&dir)?;
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(".gitignore"))
    {
        Ok(mut file) => file.write_all(NESTED_IGNORE.as_bytes()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// The tracked folders that exist and that git is ignoring.
pub fn ignored(workspace: &Path) -> Vec<&'static str> {
    TRACKED
        .into_iter()
        .filter(|name| {
            let path = Path::new(DIR).join(name);
            workspace.join(&path).is_dir() && git_ignores(workspace, &path)
        })
        .collect()
}

/// `git check-ignore -q` exits 0 when the path is ignored, 1 when it is not,
/// 128 on a fatal error (not a repository). Only 0 counts.
fn git_ignores(workspace: &Path, path: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["check-ignore", "-q", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.code() == Some(0))
        .unwrap_or(false)
}

/// One line for the user, or nothing.
pub fn warning(workspace: &Path) -> Option<String> {
    let hidden = ignored(workspace);
    if hidden.is_empty() {
        return None;
    }
    let names = hidden
        .iter()
        .map(|name| format!("{DIR}/{name}"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "git is ignoring {names}, so it will not be committed. A line in a .gitignore \
         above it hides the whole folder. Remove that line if the folder should be \
         shared with the project; {DIR}/.gitignore already keeps the private parts out."
    ))
}
