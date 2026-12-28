//! Confinement: the operating system limits what a `bash` command can do
//! (ARCHITECTURE.md section 11.1; docs/notes/confinement.md).
//!
//! The permission layer decides *whether* a command runs, by reading its text.
//! Text can hide what it does. This decides what the command can *reach*, and
//! the kernel enforces it, whatever the text said. Not to be confused with
//! `PermissionMode::Sandbox`, which confines nothing: it means "do not ask".
//!
//! How: `bwrap` (bubblewrap) starts the command in its own mount, process and
//! network namespaces, a private view of the machine. In that view
//!
//! - everything is read-only, except the workspace and a throwaway `/tmp`;
//! - `.git`, `.forge-agent` and `.agents/skills` stay read-only, because what
//!   is written there runs or instructs later, *outside* this view;
//! - known credential folders in the home directory are empty;
//! - `/run` is empty: a socket in it (Docker, the session bus) would start
//!   programs outside. Read-only does not stop connecting to a socket;
//! - there is no network, unless the person allows it.
//!
//! Codex does the same with bubblewrap plus a seccomp filter (read from
//! `codex-rs/linux-sandbox`). Rejected: Landlock alone, which can restrict but
//! not hide, and which Codex rejects for file rules because it cannot isolate
//! Unix sockets.
//!
//! NAIVE:
//! - Linux only. macOS needs Seatbelt; asking for this elsewhere is an error.
//! - The way out is all or nothing. `git commit` needs it, as `.git` is
//!   read-only, and then has the network and `~/.ssh` too. Codex can also grant
//!   one more folder or the network for a single command.
//! - The person approves the command, not the files it runs. An unconfined
//!   `./deploy.sh` runs whatever a confined command wrote there before.
//! - `unasked` lets a command change workspace files that `edit_file` would
//!   have asked about. `forge undo` takes that back, except for what
//!   `.gitignore` names; `CAREFUL` catches the usual ways to delete a lot at
//!   once.
//! - Secrets *in the workspace* (`.env`) are visible, and so is a credential
//!   in a place `HIDDEN` does not name.
//! - A protected folder that does not exist yet can be created.
//! - No seccomp filter, so the whole kernel interface is reachable.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::commands::CommandRules;
use super::permissions::PermissionDecision;

/// `"confine": {}` in `permissions.json` turns it on with these defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfineSettings {
    #[serde(default)]
    pub network: bool,
    /// Run confined commands without asking, in `work` and `full` mode.
    #[serde(default)]
    pub unasked: bool,
    /// More folders a command may change, such as `~/.cargo`.
    #[serde(default)]
    pub write: Vec<String>,
}

/// In the home directory, hidden from commands.
const HIDDEN: [&str; 17] = [
    ".forge-agent",
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".azure",
    ".docker",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".cargo/credentials.toml",
    ".claude",
    ".codex",
    ".config/gh",
    ".config/gcloud",
    ".local/share/keyrings",
];

/// In the workspace, never written by a command. The same list as
/// `paths::resolve_for_write`, which guards the file tools.
const PROTECTED: [&str; 3] = [".git", ".forge-agent", ".agents/skills"];

/// Asked about even when confined: the workspace is writable, and work that was
/// never committed is gone for good. Codex also prompts for commands it calls
/// dangerous inside its sandbox. This reads text, so it catches a habit, not an
/// intent: `python -c` can delete as much.
const CAREFUL: [&str; 7] = [
    "rm -r",
    "rm -R",
    "rm --recursive",
    "git clean",
    "find -delete",
    "find -exec rm",
    "xargs rm",
];

fn careful() -> &'static CommandRules {
    static RULES: std::sync::OnceLock<CommandRules> = std::sync::OnceLock::new();
    RULES.get_or_init(|| {
        CommandRules::new(&[], &CAREFUL.map(str::to_owned)).expect("the list above is valid")
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confine {
    bwrap: PathBuf,
    home: PathBuf,
    network: bool,
    unasked: bool,
    write: Vec<PathBuf>,
}

impl Confine {
    /// Fails when confinement cannot be given, so that nobody who asked for it
    /// runs without it.
    pub fn new(settings: &ConfineSettings, home: &Path, workspace: &Path) -> Result<Self, String> {
        // Reading everything, sending anywhere and asking nobody: together they
        // are a leak. Any two of them are a choice.
        if settings.unasked && settings.network {
            return Err(
                "bash.confine: \"unasked\" needs \"network\" off. A command nobody sees could \
                 send your files away"
                    .into(),
            );
        }
        if !cfg!(target_os = "linux") {
            return Err("bash.confine works on Linux only so far".into());
        }
        let real = |path: &Path| {
            path.canonicalize()
                .map_err(|e| format!("bash.confine: {}: {e}", path.display()))
        };
        let home = real(home)?;
        let workspace = real(workspace)?;
        let write = settings
            .write
            .iter()
            .map(|text| {
                let path = match text.strip_prefix("~/") {
                    Some(rest) => home.join(rest),
                    None => PathBuf::from(text),
                };
                if !path.is_absolute() {
                    return Err(format!(
                        "bash.confine.write: \"{text}\" must start with / or ~/"
                    ));
                }
                real(&path)
            })
            .collect::<Result<_, _>>()?;
        let confine = Self {
            bwrap: find_bwrap(&workspace)
                .ok_or("bash.confine needs `bwrap`: install the bubblewrap package")?,
            home: home.clone(),
            network: settings.network,
            // Started in the home folder (or above it), "the workspace" is every
            // startup file you have. Then each command asks again.
            unasked: settings.unasked && !home.starts_with(&workspace),
            write,
        };
        // Some systems have the program and forbid what it needs (Ubuntu's
        // AppArmor rule on user namespaces). Find out now, not mid-task.
        let tried = std::process::Command::new(&confine.bwrap)
            .args(confine.args(&workspace))
            .arg("true")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("bash.confine: cannot run bwrap: {e}"))?;
        if !tried.status.success() {
            return Err(format!(
                "bash.confine: bwrap does not work here: {}",
                String::from_utf8_lossy(&tried.stderr).trim()
            ));
        }
        Ok(confine)
    }

    /// Whether `command` may run confined without a question.
    pub fn runs_unasked(&self, command: &str) -> bool {
        self.unasked
            && careful().tighten(PermissionDecision::Allow, command) == PermissionDecision::Allow
    }

    pub fn program(&self) -> &Path {
        &self.bwrap
    }

    /// Arguments for `program`; the command to run goes after them. Built for
    /// each command, because what exists changes. Later mounts cover earlier
    /// ones, so the order is the policy: open first, then close.
    pub fn args(&self, workspace: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        let mut add = |flag: &str, paths: &[&Path]| {
            args.push(flag.into());
            args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
        };
        let root = Path::new("/");
        let run = Path::new("/run");
        let workspace = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_owned());

        add("--ro-bind", &[root, root]);
        add("--dev", &[Path::new("/dev")]);
        add("--proc", &[Path::new("/proc")]);
        add("--tmpfs", &[Path::new("/tmp")]);
        add("--tmpfs", &[run]);
        // Often a link into /run, and names do not resolve without it.
        if self.network
            && let Ok(resolv) = Path::new("/etc/resolv.conf").canonicalize()
            && resolv.starts_with(run)
        {
            add("--ro-bind", &[&resolv, &resolv]);
        }
        for open in std::iter::once(&workspace).chain(&self.write) {
            add("--bind", &[open, open]);
        }
        // A mount cannot be renamed, but its parent folder can, and then made
        // again without the mount. So the parent becomes a mount as well.
        let agents = workspace.join(".agents");
        if agents.join("skills").exists()
            && let Ok(agents) = agents.canonicalize()
        {
            add("--bind", &[&agents, &agents]);
        }
        for name in PROTECTED {
            if let Ok(path) = workspace.join(name).canonicalize() {
                add("--ro-bind", &[&path, &path]);
            }
        }
        for name in HIDDEN {
            let Ok(path) = self.home.join(name).canonicalize() else {
                continue;
            };
            if path.is_dir() {
                add("--tmpfs", &[&path]);
                add("--remount-ro", &[&path]);
            } else {
                add("--ro-bind", &[Path::new("/dev/null"), &path]);
            }
        }
        add("--chdir", &[&workspace]);
        for flag in ["--unshare-user", "--unshare-pid", "--unshare-ipc"] {
            add(flag, &[]);
        }
        if !self.network {
            add("--unshare-net", &[]);
        }
        // No terminal to type into, and nothing outlives forge.
        add("--new-session", &[]);
        add("--die-with-parent", &[]);
        add("--", &[]);
        args
    }

    /// Said after a failed command. Without it "Read-only file system" looks
    /// like a broken disk, and a model starts to repair the machine.
    pub fn note(&self) -> String {
        format!(
            "[This command was confined by the user's settings: it can change only the workspace \
             (not .git) and /tmp, which is emptied after each command, and has {}. If that is \
             why it failed, do not work around it: if the task needs this command, run it again \
             with `unconfined_because`, and the user decides.]",
            if self.network {
                "the network"
            } else {
                "no network"
            }
        )
    }
}

/// `bwrap` on `PATH`, but never one inside the workspace: a repository must
/// not supply the program that confines it. Codex has the same rule.
fn find_bwrap(workspace: &Path) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join("bwrap").canonicalize().ok())
        .find(|path| path.is_file() && !path.starts_with(workspace))
}
