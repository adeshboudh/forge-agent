//! Undo for what a run did to the workspace, `bash` included
//! (docs/notes/undo.md).
//!
//! Before the first call of a run that may change something, the workspace is
//! stored as a git tree in a repository of forge's own, under
//! `~/.forge-agent/snapshots`; and once more when the run ends. The person's
//! `.git` is never touched. Two trees say what the run changed, and a third,
//! taken when undo is asked for, says what somebody has changed since: those
//! files are left alone.
//!
//! Gemini CLI also keeps a hidden repository. It restores the old tree and then
//! cleans away every file that was not in it, a file you made since included.
//! Claude Code saves the files its edit tools touch, and its docs say a file
//! only Bash changed is not tracked. That is the case that matters here, now
//! that confined commands can run unasked.
//!
//! NAIVE:
//! - What `.gitignore` names is not stored: `rm .env` or `rm -r target` stays
//!   done. So do changes to `.git` itself, such as a commit.
//! - A change you make *while* the run goes on counts as the run's.
//! - Whole runs only, newest first, and no redo, though the tree from before
//!   each undo is recorded in the log.
//! - Snapshots are never deleted. Removing the folder is safe; it costs undo.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::agent::events::{Event, EventPayload};
use crate::agent::hooks::find_program;
use crate::platform::{create_private_dir, plain};
use crate::session::state::is_held;
use crate::session::store::{JsonlSession, check_id};
use crate::session::{EventLog, last_cwd};

const DIR: &str = ".forge-agent/snapshots";
/// For one git command. A run must not hang on a slow disk.
const TIMEOUT: Duration = Duration::from_secs(30);
/// New files one snapshot may add. Above it something is there that nobody
/// meant to store (a data set, a build folder missing from `.gitignore`).
const MAX_FILES: usize = 50_000;
const MAX_BYTES: u64 = 500 * 1024 * 1024;
/// How git's trees mark a repository inside the workspace: a pointer, no files.
const NESTED: &str = "160000";

#[derive(Debug, Clone)]
pub struct Snapshots {
    git: PathBuf,
    dir: PathBuf,
    index: PathBuf,
    workspace: PathBuf,
}

impl Snapshots {
    /// `session`: each has its own index, so two sessions in one workspace do
    /// not wait for each other. They share the stored files.
    pub fn new(home: &Path, workspace: &Path, session: &str) -> Result<Self, String> {
        let real = |p: &Path| {
            p.canonicalize()
                // Git is given these paths, and names from git (`src/a.txt`)
                // are joined to them. On Windows neither works with `\\?\`.
                .map(|p| plain(&p))
                .map_err(|e| format!("{}: {e}", p.display()))
        };
        let (home, workspace) = (real(home)?, real(workspace)?);
        if home.starts_with(&workspace) {
            return Err("the workspace is your home folder, or above it".into());
        }
        let dir = home.join(DIR).join(folder_name(&workspace));
        Ok(Self {
            git: find_program("git", &home, &workspace)?,
            index: dir.join(format!("index-{session}")),
            dir,
            workspace,
        })
    }

    /// Store the workspace as it is now. Returns the tree's id.
    pub async fn take(&self) -> Result<String, String> {
        self.prepare().await?;
        let new = self
            .git(&["ls-files", "--others", "--exclude-standard", "-z"], None)
            .await?;
        let (mut files, mut bytes) = (0, 0);
        for name in new.split(|b| *b == 0).filter(|n| !n.is_empty()) {
            files += 1;
            if let Ok(name) = std::str::from_utf8(name)
                && let Ok(meta) = self.workspace.join(name).symlink_metadata()
            {
                bytes += meta.len();
            }
            if files > MAX_FILES || bytes > MAX_BYTES {
                return Err(format!(
                    "more than {MAX_FILES} files or {} MB to store; name what does not matter in \
                     .gitignore",
                    MAX_BYTES / 1024 / 1024
                ));
            }
        }
        self.git(&["add", "--all", "."], None).await?;
        let tree = self.git(&["write-tree"], None).await?;
        Ok(String::from_utf8_lossy(&tree).trim().to_owned())
    }

    /// What undoing the newest run would do. Changes nothing.
    pub async fn plan(&self, events: &[Event]) -> Result<Plan, String> {
        let run = last_run(events).ok_or("nothing to undo in this session")?;
        let now = self.take().await?;
        // A run that was killed has no second tree. Then everything up to now
        // counts as its work; the person sees the list before saying yes.
        let after = run.after.unwrap_or_else(|| now.clone());
        let since = self.changes(&after, &now).await?;
        let still = self.changes(&run.before, &now).await?;
        let mut plan = Plan {
            before: run.before.clone(),
            now,
            restore: Vec::new(),
            remove: Vec::new(),
            skipped: Vec::new(),
        };
        let mut changes: Vec<_> = self
            .changes(&run.before, &after)
            .await?
            .into_iter()
            .collect();
        changes.sort_by(|a, b| a.0.cmp(&b.0));
        for (path, change) in changes {
            if !still.contains_key(&path) {
                continue; // already as it was
            }
            let Ok(name) = String::from_utf8(path.clone()) else {
                let shown = String::from_utf8_lossy(&path).into_owned();
                plan.skipped.push((shown, "its name is not UTF-8"));
                continue;
            };
            if since.contains_key(&path) {
                plan.skipped.push((name, "changed after the run"));
            } else if change.nested {
                plan.skipped.push((name, "a git repository of its own"));
            } else if change.added {
                plan.remove.push(name);
            } else {
                plan.restore.push(name);
            }
        }
        Ok(plan)
    }

    /// Do what `plan` says, and return what was really done.
    pub async fn apply(&self, mut plan: Plan) -> Result<Plan, String> {
        // First, so that a link or a file standing where a folder was is gone
        // before the folder's files come back.
        let mut removed = Vec::new();
        for name in std::mem::take(&mut plan.remove) {
            let path = self.workspace.join(&name);
            let gone = match in_the_way(&self.workspace, &name) {
                Some(why) => Err(why),
                None => fs::remove_file(&path).map_err(|_| "it could not be removed"),
            };
            match gone {
                Ok(()) => {
                    // Folders the run made for it. Fails on one that is not
                    // empty, which is where to stop.
                    for parent in path.ancestors().skip(1) {
                        if parent == self.workspace || fs::remove_dir(parent).is_err() {
                            break;
                        }
                    }
                    removed.push(name);
                }
                Err(why) => plan.skipped.push((name, why)),
            }
        }
        plan.remove = removed;
        let mut names = Vec::new();
        plan.restore
            .retain(|name| match in_the_way(&self.workspace, name) {
                Some(why) => {
                    plan.skipped.push((name.clone(), why));
                    false
                }
                None => {
                    names.extend_from_slice(name.as_bytes());
                    names.push(0);
                    true
                }
            });
        if !names.is_empty() {
            let source = format!("--source={}", plan.before);
            let args = [
                "restore",
                &source,
                "--worktree",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ];
            self.git(&args, Some(names)).await.map_err(|why| {
                format!(
                    "{why}. Undo stopped half way. The files as they were before it are tree {} \
                     in {}",
                    plan.now,
                    self.dir.display()
                )
            })?;
        }
        Ok(plan)
    }

    async fn prepare(&self) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("{}: {e}", self.dir.display());
        create_private_dir(&self.dir).map_err(failed)?;
        if !self.dir.join("HEAD").exists() {
            self.git(&["init", "--quiet", "--bare", "."], None).await?;
        }
        let info = self.dir.join("info");
        fs::create_dir_all(&info).map_err(failed)?;
        // The one attributes file that beats the workspace's own: bytes go in
        // and come out as they are, and no filter program runs.
        fs::write(
            info.join("attributes"),
            "* -text -filter -ident -working-tree-encoding\n",
        )
        .map_err(failed)?;
        let exclude = fs::read(self.workspace.join(".git/info/exclude")).unwrap_or_default();
        fs::write(info.join("exclude"), exclude).map_err(failed)?;
        fs::write(self.dir.join("no-config"), "").map_err(failed)?;
        // Left by a forge that was killed. This session's log is locked, so
        // nobody else is using this index.
        let mut lock = self.index.clone().into_os_string();
        lock.push(".lock");
        match fs::remove_file(lock) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(failed(e)),
            _ => Ok(()),
        }
    }

    async fn git(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
        let mut command = Command::new(&self.git);
        // Only the variables git needs: a `GIT_DIR` from outside, or the
        // person's hooks and filters, must have no say here.
        command.env_clear();
        for name in [
            "PATH",
            "HOME",
            "XDG_CONFIG_HOME",
            "TMPDIR",
            "SystemRoot",
            "USERPROFILE",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let none = self.dir.join("no-config");
        command
            .env("GIT_CONFIG_GLOBAL", &none)
            .env("GIT_CONFIG_SYSTEM", &none)
            // A file may be called `*.txt`. Names are names here.
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("LC_ALL", "C")
            .args(["-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0"])
            .args(["-c", "core.autocrlf=false", "-c", "core.fsmonitor=false"]);
        if args[0] == "init" {
            command.current_dir(&self.dir);
        } else {
            command
                .env("GIT_INDEX_FILE", &self.index)
                .args(["-c", "core.bare=false"])
                .arg("--git-dir")
                .arg(&self.dir)
                .arg("--work-tree")
                .arg(&self.workspace)
                .current_dir(&self.workspace);
        }
        let mut child = command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let mut stdin = child.stdin.take();
        let work = async {
            let write = async {
                if let (Some(stdin), Some(input)) = (stdin.as_mut(), &input) {
                    let _ = stdin.write_all(input).await;
                }
                drop(stdin.take());
            };
            tokio::join!(write, child.wait_with_output()).1
        };
        let output = tokio::time::timeout(TIMEOUT, work)
            .await
            .map_err(|_| format!("git {} took over {}s", args[0], TIMEOUT.as_secs()))?
            .map_err(|e| format!("git {}: {e}", args[0]))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        let said = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "git {}: {}",
            args[0],
            said.lines().last().unwrap_or("failed")
        ))
    }

    async fn changes(&self, from: &str, to: &str) -> Result<HashMap<Vec<u8>, Change>, String> {
        let raw = self
            .git(
                &["diff-tree", "-r", "--raw", "--no-renames", "-z", from, to],
                None,
            )
            .await?;
        // ":<old mode> <new mode> <old id> <new id> <letter>", then the path.
        let mut parts = raw.split(|b| *b == 0);
        let mut found = HashMap::new();
        while let (Some(head), Some(path)) = (parts.next(), parts.next()) {
            let head = String::from_utf8_lossy(head);
            found.insert(
                path.to_vec(),
                Change {
                    added: head.ends_with('A'),
                    nested: head.split([' ', ':']).any(|field| field == NESTED),
                },
            );
        }
        Ok(found)
    }
}

struct Change {
    added: bool,
    nested: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    before: String,
    /// The workspace just before the undo, recorded so nothing is lost by it.
    pub now: String,
    /// Changed or deleted by the run: put back.
    pub restore: Vec<String>,
    /// Made by the run: deleted.
    pub remove: Vec<String>,
    pub skipped: Vec<(String, &'static str)>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.restore.is_empty() && self.remove.is_empty()
    }
}

/// An undo somebody has been shown and has not answered yet. Holds the session's
/// lock, so no run can start in it meanwhile. Used by `forge undo` and `/undo`,
/// which only draw it and pass on the answer.
pub struct Pending {
    log: JsonlSession,
    snapshots: Snapshots,
    pub id: String,
    pub workspace: PathBuf,
    pub plan: Plan,
}

impl Pending {
    pub async fn open(home: &Path, sessions: &Path, id: &str) -> Result<Self, String> {
        check_id(id).map_err(|e| e.to_string())?;
        if is_held(sessions, id).map_err(|e| e.to_string())? {
            return Err(format!("{id} is running. Undo it when it has finished."));
        }
        let log = JsonlSession::open(sessions, id).map_err(|e| e.to_string())?;
        let workspace = PathBuf::from(last_cwd(log.events()).ok_or("this session never ran")?);
        let snapshots = Snapshots::new(home, &workspace, id)?;
        let plan = snapshots.plan(log.events()).await?;
        Ok(Self {
            log,
            snapshots,
            id: id.to_owned(),
            workspace,
            plan,
        })
    }

    /// The answer was yes. Returns what was really done.
    pub async fn confirm(mut self) -> Result<Plan, String> {
        // The question may have stood there for an hour.
        if self.snapshots.plan(self.log.events()).await? != self.plan {
            return Err("files changed in the meantime; ask for the undo again".into());
        }
        let done = self.snapshots.apply(self.plan).await?;
        // Recorded even when nothing was left to do, so the next undo takes the
        // run before this one.
        let turn = self.log.events().last().map_or(0, |e| e.turn);
        let event = EventPayload::WorkspaceUndo {
            restored: done.restore.clone(),
            removed: done.remove.clone(),
            was: done.now.clone(),
        };
        self.log.append(turn, event).map_err(|e| e.to_string())?;
        Ok(done)
    }
}

struct Run {
    before: String,
    after: Option<String>,
}

/// The newest run with a snapshot that has not been undone yet.
fn last_run(events: &[Event]) -> Option<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for event in events {
        match &event.payload {
            EventPayload::WorkspaceSnapshot { tree, end: false } => runs.push(Run {
                before: tree.clone(),
                after: None,
            }),
            EventPayload::WorkspaceSnapshot { tree, end: true } => {
                if let Some(run) = runs.last_mut() {
                    run.after = Some(tree.clone());
                }
            }
            EventPayload::WorkspaceUndo { .. } => {
                runs.pop();
            }
            _ => {}
        }
    }
    runs.pop()
}

pub fn can_undo(events: &[Event]) -> bool {
    last_run(events).is_some()
}

/// Why `name` must not be written or removed: something between the workspace
/// and it is a link (which could lead outside) or a file, or a folder stands in
/// its place, with files in it that no snapshot has.
fn in_the_way(workspace: &Path, name: &str) -> Option<&'static str> {
    let mut path = workspace.to_owned();
    let mut parts = Path::new(name).components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let Ok(meta) = path.symlink_metadata() else {
            return None; // nothing there, so nothing below it either
        };
        if parts.peek().is_some() && !meta.is_dir() {
            return Some("its folder is now something else");
        }
        if parts.peek().is_none() && meta.is_dir() {
            return Some("a folder is in its place");
        }
    }
    None
}

/// The folder's name, to be recognised by a person, and FNV-1a of the whole
/// path, to tell two folders of that name apart. Not `DefaultHasher`: its result
/// may change with the Rust version, and old snapshots would be lost.
fn folder_name(workspace: &Path) -> String {
    let hash = workspace
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let name: String = workspace
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    format!("{name}-{hash:016x}")
}

/// Told to the model, whose picture of the files is now wrong.
pub fn message(restored: &[String], removed: &[String]) -> String {
    let list = |what: &str, names: &[String]| {
        if names.is_empty() {
            return String::new();
        }
        let more = names.len().saturating_sub(50);
        let shown = names[..names.len() - more].join(", ");
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        format!(" {what}: {shown}{more}.")
    };
    format!(
        "[From forge, not typed by the user.] The user undid the file changes of your last run.{}{} \
         Read a file again before you rely on it, and do not repeat the change unless asked.",
        list("Put back", restored),
        list("Deleted", removed)
    )
}
