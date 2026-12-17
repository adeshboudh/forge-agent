//! Other agent programs installed on this machine (docs/notes/subagents.md).
//!
//! Forge can hand a job to another harness (Claude Code, Codex, OpenCode) the
//! way it starts any program. This module only answers "which of the ones we
//! know about are here, and where".
//!
//! Two rules, both about trust:
//!
//! - **Finding is not running.** Nothing here executes anything, not even
//!   `--version`. A file called `claude` that a project or a stray install put
//!   on PATH would run whatever it likes, and a listing must be safe to print.
//! - **Finding is not enabling.** What is found is a suggestion for the person.
//!   The model sees only profiles the person wrote from it, so it cannot launch
//!   whatever happens to be on PATH.
//!
//! NAIVE: a fixed table of three. Adding a harness is one line here, once its
//! headless flags have been read from its own `--help`. Only this machine's own
//! PATH is searched, so a harness inside WSL, a container or another machine is
//! not found (on this machine the WSL `claude` is a shim of the Windows one).

pub mod integrations;
pub mod profile;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A harness we know how to talk to.
#[derive(Debug, PartialEq, Eq)]
pub struct Harness {
    /// The program's name, which is also what a profile calls it.
    pub command: &'static str,
    /// For people.
    pub name: &'static str,
    /// How a launch is held back from writing, in words for the settings
    /// screen. From each tool's own `--help`, not from running it.
    pub posture: &'static str,
}

pub const KNOWN: [Harness; 3] = [
    Harness {
        command: "claude",
        name: "Claude Code",
        posture: "runs in plan mode, which does not edit",
    },
    Harness {
        command: "codex",
        name: "Codex",
        posture: "runs in the read-only sandbox",
    },
    Harness {
        command: "opencode",
        name: "OpenCode",
        posture: "has no read-only switch, so it can edit when run",
    },
];

/// One known harness and where it is, if it is here.
#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub harness: &'static Harness,
    pub path: Option<PathBuf>,
}

/// Where to look: every folder on PATH, in order, then the places an installer
/// puts a program without always adding it to PATH.
///
/// OpenCode's own installer uses `~/.opencode/bin` and edits the shell profile,
/// so a terminal opened before the install, or a shell that does not read the
/// profile, will not have it. (Seen on the machine this was written on, where it
/// was on PATH. The folder is from the installer's layout, not from its docs.)
pub fn search_path(path_var: Option<OsString>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = path_var
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = home {
        dirs.push(home.join(".opencode").join("bin"));
    }
    dirs
}

/// Every known harness, in table order, with where it was found. The first
/// folder that has it wins, as when a shell runs it.
pub fn discover(dirs: &[PathBuf]) -> Vec<Found> {
    KNOWN
        .iter()
        .map(|harness| Found {
            harness,
            path: dirs.iter().find_map(|dir| in_dir(dir, harness.command)),
        })
        .collect()
}

/// The program called `name` in `dir`, if there is one that could be run.
fn in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    candidates(name)
        .into_iter()
        .map(|file| dir.join(file))
        .find(|path| runnable(path))
}

/// The file names a shell would try for `name`.
#[cfg(windows)]
fn candidates(name: &str) -> Vec<String> {
    // Fixed, not read from PATHEXT: the answer should not depend on an
    // environment variable. A bare `claude` beside `claude.cmd` is a script for
    // other shells that Windows cannot start, so it is not a candidate.
    [".exe", ".cmd", ".bat", ".com"]
        .iter()
        .map(|ext| format!("{name}{ext}"))
        .collect()
}

#[cfg(not(windows))]
fn candidates(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

#[cfg(unix)]
fn runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    // `metadata` follows links, so a link to a program counts and a dangling
    // one, or a folder, does not.
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runnable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// The listing `forge agents` prints.
pub fn table(found: &[Found]) -> String {
    let mut out = String::new();
    for f in found {
        let place = f
            .path
            .as_ref()
            .map_or("not found".to_owned(), |p| p.display().to_string());
        out.push_str(&format!(
            "{:<10} {:<12} {place}\n",
            f.harness.command, f.harness.name
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Put a runnable program called `name` in `dir`.
    fn install(dir: &Path, name: &str, body: &str) -> PathBuf {
        let file = if cfg!(windows) {
            format!("{name}.cmd")
        } else {
            name.to_owned()
        };
        let path = dir.join(file);
        std::fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    fn found_in(dirs: &[PathBuf], command: &str) -> Option<PathBuf> {
        discover(dirs)
            .into_iter()
            .find(|f| f.harness.command == command)
            .unwrap()
            .path
    }

    #[test]
    fn a_harness_on_the_path_is_found_and_one_that_is_not_there_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let claude = install(dir.path(), "claude", "");
        let dirs = [dir.path().to_owned()];
        assert_eq!(found_in(&dirs, "claude"), Some(claude));
        assert_eq!(found_in(&dirs, "codex"), None);
        // Every known harness is reported, found or not, in the table's order.
        let all = discover(&dirs);
        let order: Vec<&str> = all.iter().map(|f| f.harness.command).collect();
        assert_eq!(order, ["claude", "codex", "opencode"]);
    }

    #[test]
    fn the_first_folder_on_the_path_wins_as_it_does_for_a_shell() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let wanted = install(first.path(), "codex", "");
        install(second.path(), "codex", "");
        let dirs = [first.path().to_owned(), second.path().to_owned()];
        assert_eq!(found_in(&dirs, "codex"), Some(wanted));
    }

    #[test]
    fn finding_a_program_never_runs_it() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("it-ran");
        // If anything started this, the marker would exist.
        let body = if cfg!(windows) {
            format!("@echo off\r\necho x> \"{}\"\r\n", marker.display())
        } else {
            format!("#!/bin/sh\ntouch '{}'\n", marker.display())
        };
        install(dir.path(), "claude", &body);
        let dirs = [dir.path().to_owned()];
        assert!(found_in(&dirs, "claude").is_some());
        assert!(!table(&discover(&dirs)).is_empty());
        assert!(!marker.exists(), "discovery must not execute what it finds");
    }

    #[test]
    fn a_folder_or_an_empty_path_is_not_a_harness() {
        let dir = tempfile::tempdir().unwrap();
        // A folder with the program's name.
        let name = if cfg!(windows) {
            "claude.cmd"
        } else {
            "claude"
        };
        std::fs::create_dir(dir.path().join(name)).unwrap();
        let dirs = [dir.path().to_owned()];
        assert_eq!(found_in(&dirs, "claude"), None);
        assert!(discover(&[]).iter().all(|f| f.path.is_none()));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_is_not_executable_is_not_a_harness() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("opencode"), "#!/bin/sh\n").unwrap();
        let dirs = [dir.path().to_owned()];
        assert_eq!(found_in(&dirs, "opencode"), None);
    }

    #[cfg(windows)]
    #[test]
    fn on_windows_a_bare_name_is_not_runnable_but_a_cmd_shim_is() {
        let dir = tempfile::tempdir().unwrap();
        // What npm leaves for other shells; CreateProcess cannot start it.
        std::fs::write(dir.path().join("claude"), "#!/bin/sh\n").unwrap();
        let dirs = [dir.path().to_owned()];
        assert_eq!(found_in(&dirs, "claude"), None);
        let shim = install(dir.path(), "claude", "");
        assert_eq!(found_in(&dirs, "claude"), Some(shim));
    }

    #[test]
    fn the_search_adds_opencodes_own_folder_after_the_path() {
        let home = tempfile::tempdir().unwrap();
        let on_path = tempfile::tempdir().unwrap();
        let joined = std::env::join_paths([on_path.path()]).unwrap();
        let dirs = search_path(Some(joined), Some(home.path()));
        assert_eq!(dirs[0], on_path.path());
        assert_eq!(
            dirs.last().unwrap(),
            &home.path().join(".opencode").join("bin")
        );
        // And with nothing to go on there is nothing to search.
        assert!(search_path(None, None).is_empty());

        let bin = home.path().join(".opencode").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let opencode = install(&bin, "opencode", "");
        assert_eq!(found_in(&dirs, "opencode"), Some(opencode));
    }

    #[test]
    fn the_listing_has_a_line_per_harness() {
        let dir = tempfile::tempdir().unwrap();
        let claude = install(dir.path(), "claude", "");
        let text = table(&discover(&[dir.path().to_owned()]));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("claude") && lines[0].contains(&claude.display().to_string()));
        assert!(lines[1].starts_with("codex") && lines[1].ends_with("not found"));
    }
}
