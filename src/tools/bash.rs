//! `bash`: run a command (ARCHITECTURE.md sections 8.4 and 10).
//!
//! What protects you here is the approval question and your own rules
//! (`security::commands`). Unless you turn on `security::confine`, an approved
//! command can read any file you can, including `.env`, and use the network.
//! Removing credential variables from its environment only stops accidents such
//! as a stray `env` in a build script.
//!
//! NAIVE: confinement is off by default, output is not streamed while the command
//! runs, and if forge itself is killed the command is left running.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use crate::platform::{self, ProcessTree, create_private_dir, private_file};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

use crate::tasks::{State, Tasks, moved};

use super::tool::{ToolContext, ToolOutcome, ToolRisk, TypedTool};

const DEFAULT_TIMEOUT: u64 = 120;
const MAX_TIMEOUT: u64 = 600;
/// Kept from each end of the output, so at most twice this reaches the model.
const HALF: usize = 3000;
/// A runaway command must not fill the disk.
const MAX_ARTIFACT: usize = 50 * 1024 * 1024;
/// How long to wait for the last output once the process group is dead.
const DRAIN: Duration = Duration::from_secs(1);

#[derive(Deserialize, JsonSchema)]
pub struct BashArgs {
    /// Command line, run by `bash -c` in the workspace root.
    command: String,
    /// Seconds before the command is killed. Defaults to 120, at most 600.
    #[schemars(range(min = 1, max = 600))]
    timeout_seconds: Option<u64>,
    /// Leave this out, unless a result said the command was confined and the
    /// task cannot be done inside those limits. Then: one sentence for the
    /// user on why this command needs to run outside them. They are asked.
    unconfined_because: Option<String>,
}

pub struct Bash;

/// `bash` where a command may also go to the background: only for the agent a
/// person is talking to, since somebody has to hear that it ended. A type of its
/// own, so that the others never see an option they may not use.
pub struct BashOrTask(pub Tasks);

#[derive(Deserialize, JsonSchema)]
pub struct BashOrTaskArgs {
    /// Command line, run by `bash -c` in the workspace root.
    command: String,
    /// Seconds before the command is killed. Defaults to 120, at most 600. Not
    /// together with `background`.
    #[schemars(range(min = 1, max = 600))]
    timeout_seconds: Option<u64>,
    /// True: start it, return at once and let it run, with no time limit. For a
    /// server, or for tests and builds that take minutes while you have other
    /// work. All output goes to a file you can read at any time. You are told
    /// when it ends, so never wait for it with `sleep`. If you have nothing else
    /// to do, say what you wait for and end your answer: you are called again.
    #[serde(default)]
    background: Option<bool>,
    /// Leave this out, unless a result said the command was confined and the
    /// task cannot be done inside those limits. Then: one sentence for the
    /// user on why this command needs to run outside them. They are asked.
    unconfined_because: Option<String>,
}

impl TypedTool for BashOrTask {
    type Args = BashOrTaskArgs;

    fn name(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> &'static str {
        TypedTool::description(&Bash)
    }

    fn risk(&self) -> ToolRisk {
        TypedTool::risk(&Bash)
    }

    fn validate(&self, args: &BashOrTaskArgs) -> Result<(), String> {
        if args.background == Some(true) && args.timeout_seconds.is_some() {
            return Err("timeout_seconds: a background command has no time limit, so leave it out".into());
        }
        check(&args.command, args.timeout_seconds, args.unconfined_because.as_deref())
    }

    fn command(args: &BashOrTaskArgs) -> Option<&str> {
        Some(&args.command)
    }

    fn unconfined(args: &BashOrTaskArgs) -> Option<&str> {
        args.unconfined_because.as_deref()
    }

    async fn run(&self, args: BashOrTaskArgs, ctx: ToolContext) -> ToolOutcome {
        let BashOrTaskArgs { command, timeout_seconds, background, unconfined_because } = args;
        if background != Some(true) {
            let args = BashArgs { command, timeout_seconds, unconfined_because };
            // Forge was updated while it ran: then without a runner, and so
            // without the way to the background.
            if !self.0.can_start() {
                return TypedTool::run(&Bash, args, ctx).await;
            }
            return wait_for(&self.0, args, ctx).await.unwrap_or_else(ToolOutcome::fail);
        }
        let (program, line) = invocation(&command, unconfined_because.is_some(), &ctx);
        let line = match as_text(line) {
            Ok(line) => line,
            Err(why) => return ToolOutcome::fail(why),
        };
        match self.0.start(&command, &program, line, &ctx.workspace_root).await {
            Ok(task) => ToolOutcome::success(format!(
                "Started in the background as {}. Its output goes to {}. You are told when it ends.",
                task.id,
                task.log().display()
            )),
            Err(why) => ToolOutcome::fail(why),
        }
    }
}

/// `task.json` is JSON, which cannot hold every path a system allows.
fn as_text(line: Vec<OsString>) -> Result<Vec<String>, String> {
    let line: Option<Vec<String>> = line.into_iter().map(|a| a.into_string().ok()).collect();
    line.ok_or_else(|| "Cannot run this: a path is not valid text".into())
}

/// Between looks at the files of a command that a call waits for.
const LOOK: Duration = Duration::from_millis(10);

/// What `Bash` does, with the command in a runner from the start: a process
/// cannot be given to another parent later, when the person presses Ctrl+B.
async fn wait_for(tasks: &Tasks, args: BashArgs, ctx: ToolContext) -> Result<ToolOutcome, String> {
    let leave = args.unconfined_because.is_some();
    let (program, line) = invocation(&args.command, leave, &ctx);
    let seconds = args.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT);
    let (mut task, _line) = tasks
        .start_attached(&args.command, &program, as_text(line)?, &ctx.workspace_root, &ctx.call_id)
        .await?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut stopped = None;
    while task.is_running() {
        // `_line` is dropped on return; the runner then sees that it was moved.
        if !task.is_attached() {
            return Ok(ToolOutcome::success(format!(
                "{}. It goes on without a time limit. You are told when it ends, so do not wait for it.",
                moved(&task)
            )));
        }
        stopped = if ctx.cancel.is_cancelled() {
            Some(Stopped::Cancelled)
        } else if Instant::now() >= deadline {
            Some(Stopped::TimedOut)
        } else {
            None
        };
        if stopped.is_some() {
            task = tasks.kill(&task.id).await?;
            break;
        }
        tokio::time::sleep(LOOK).await;
        task = tasks.find(&task.id).ok_or("the files of the command are gone")?;
    }
    let (code, by_person, error) = match &task.state {
        State::Ended(end) => (end.exit_code, end.stopped, end.error.clone()),
        _ => (None, false, None),
    };
    if let Some(why) = error {
        return Err(format!("Cannot run the command: {why}"));
    }
    let target = ctx.artifacts_dir.clone().map(|dir| (dir, ctx.call_id.clone()));
    let mut capture = Capture::new(target);
    for name in ["output.1.log", "output.log"] {
        let Ok(mut file) = File::open(task.dir.join(name)) else { continue };
        let mut buffer = [0; 8192];
        while let Ok(n @ 1..) = file.read(&mut buffer) {
            capture.push(&buffer[..n]);
        }
    }
    // The result has it all, and a long output has a file of its own.
    let _ = std::fs::remove_dir_all(&task.dir);
    let ending = match (&stopped, by_person, code) {
        (Some(why), ..) => why.words(seconds),
        (None, true, _) => "stopped by the user".into(),
        (None, false, Some(code)) => format!("exit code {code}"),
        (None, false, None) => "killed by a signal".into(),
    };
    let ok = stopped.is_none() && !by_person && code == Some(0);
    let confine = ctx.confine.as_ref().filter(|_| !leave);
    Ok(outcome(&ending, ok, code, capture, confine.map(|c| c.note())))
}

fn check(command: &str, timeout: Option<u64>, unconfined: Option<&str>) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("command: must not be empty".into());
    }
    if unconfined.is_some_and(|why| why.trim().is_empty()) {
        return Err("unconfined_because: say why, or leave it out".into());
    }
    match timeout {
        Some(0) => Err("timeout_seconds: must be at least 1".into()),
        Some(t) if t > MAX_TIMEOUT => Err(format!("timeout_seconds: must be at most {MAX_TIMEOUT}")),
        _ => Ok(()),
    }
}

/// The program and its arguments that run `command`, inside the person's limits
/// unless it may leave them.
fn invocation(command: &str, leave: bool, ctx: &ToolContext) -> (PathBuf, Vec<OsString>) {
    let shell = platform::shell();
    let mut args = Vec::new();
    // Leaving is safe to honour here: this runs only after the dispatcher has
    // turned the request into a question and a person has said yes.
    let program = match ctx.confine.as_ref().filter(|_| !leave) {
        Some(confine) => {
            args.extend(confine.args(&ctx.workspace_root).into_iter().map(OsString::from));
            args.push(shell.program().into());
            PathBuf::from(confine.program())
        }
        None => shell.program().into(),
    };
    args.extend(shell.args(command));
    (program, args)
}

impl TypedTool for Bash {
    type Args = BashArgs;

    fn name(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> &'static str {
        const BASE: &str = "Run a shell command in the workspace. No stdin, no state between calls, \
             and background processes are killed when the command ends. Long output \
             is cut in the middle and saved to a file you can read or grep. What needs \
             administrator rights (sudo) or a terminal (ssh, a login) is for the user \
             to run: ask them to type `!` and the command in forge.";
        // Say which shell this is when it is not bash, so the command written
        // is one it understands (PowerShell has no `&&`-style idioms of bash).
        static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TEXT.get_or_init(|| match platform::shell() {
            platform::Shell::Bash(_) => BASE.to_owned(),
            other => format!("{BASE} Commands run in {}, not bash.", other.name()),
        })
    }

    /// What a command is until the dispatcher has judged its text.
    fn risk(&self) -> ToolRisk {
        ToolRisk::ExternalEffect
    }

    fn validate(&self, args: &BashArgs) -> Result<(), String> {
        check(&args.command, args.timeout_seconds, args.unconfined_because.as_deref())
    }

    fn command(args: &BashArgs) -> Option<&str> {
        Some(&args.command)
    }

    fn unconfined(args: &BashArgs) -> Option<&str> {
        args.unconfined_because.as_deref()
    }

    async fn run(&self, args: BashArgs, ctx: ToolContext) -> ToolOutcome {
        run(args, ctx)
            .await
            .unwrap_or_else(|e| ToolOutcome::fail(format!("Cannot run the command: {e}")))
    }
}

/// Matched by name, so a secret under an innocent name gets through.
pub(crate) fn is_credential(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_uppercase();
    ["KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL"]
        .iter()
        .any(|word| name.contains(word))
}

/// Kills the command and everything it started. Killing only `bash` would leave
/// its children running and holding the output pipe open.
struct Group(ProcessTree);

impl Group {
    fn kill(&self) {
        self.0.kill();
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The first and last bytes in memory, and the whole output on disk once it no
/// longer fits.
pub(crate) struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
    newlines: usize,
    target: Option<(PathBuf, String)>,
    file: Option<(File, PathBuf)>,
}

impl Capture {
    /// `target`: the folder and name to save long output under, if it is kept.
    pub(crate) fn new(target: Option<(PathBuf, String)>) -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
            newlines: 0,
            target,
            file: None,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        // Until this point head and tail together hold every byte, so the file
        // can still be written from the start.
        if self.total + chunk.len() > 2 * HALF
            && let Some((dir, id)) = self.target.take()
        {
            match create_artifact(&dir, &id, "log") {
                Ok((mut file, path)) => {
                    let (a, b) = self.tail.as_slices();
                    if [&self.head, a, b].iter().all(|p| file.write_all(p).is_ok()) {
                        self.file = Some((file, path));
                    }
                }
                Err(error) => tracing::warn!(%error, "cannot save command output"),
            }
        }
        if let Some((file, _)) = &mut self.file {
            let room = MAX_ARTIFACT.saturating_sub(self.total);
            if file.write_all(&chunk[..chunk.len().min(room)]).is_err() {
                self.file = None;
            }
        }
        self.total += chunk.len();
        self.newlines += chunk.iter().filter(|&&b| b == b'\n').count();
        let to_head = chunk.len().min(HALF - self.head.len());
        self.head.extend_from_slice(&chunk[..to_head]);
        self.tail.extend(&chunk[to_head..]);
        let excess = self.tail.len().saturating_sub(HALF);
        self.tail.drain(..excess);
    }

    pub(crate) fn render(mut self) -> String {
        let omitted = self.total - self.head.len() - self.tail.len();
        let tail = self.tail.make_contiguous();
        if omitted == 0 {
            return String::from_utf8_lossy(&[&self.head[..], tail].concat()).into_owned();
        }
        let saved = match &self.file {
            Some((_, path)) => format!(
                "Full output{}: {} (use grep or read_file on it)",
                if self.total > MAX_ARTIFACT {
                    ", first 50 MB"
                } else {
                    ""
                },
                path.display()
            ),
            None => "The rest was not saved".into(),
        };
        format!(
            "{}\n\n[... {omitted} of {} bytes omitted, {} lines in total. {saved} ...]\n\n{}",
            String::from_utf8_lossy(&self.head),
            self.total,
            self.newlines,
            String::from_utf8_lossy(tail)
        )
    }
}

/// An owner-only file that did not exist before. The call id comes from the
/// provider, so only harmless characters of it become part of the name.
pub(crate) fn create_artifact(
    dir: &Path,
    call_id: &str,
    extension: &str,
) -> std::io::Result<(File, PathBuf)> {
    create_private_dir(dir)?;
    let mut name: String = call_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(60)
        .collect();
    if name.is_empty() {
        name.push_str("call");
    }
    // Some providers reuse ids between turns.
    for attempt in 1..1000 {
        let path = match attempt {
            1 => dir.join(format!("{name}.{extension}")),
            n => dir.join(format!("{name}-{n}.{extension}")),
        };
        let opened = private_file(OpenOptions::new().write(true).create_new(true)).open(&path);
        match opened {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            other => return other.map(|file| (file, path)),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

pub(crate) enum Stopped {
    TimedOut,
    Cancelled,
}

impl Stopped {
    fn words(&self, seconds: u64) -> String {
        match self {
            Self::TimedOut => format!("timed out after {seconds}s and was killed"),
            Self::Cancelled => "cancelled and killed".into(),
        }
    }
}

pub(crate) struct Finished {
    pub(crate) status: ExitStatus,
    pub(crate) stopped: Option<Stopped>,
    pub(crate) capture: Capture,
}

/// Forge's own environment, without what looks like a credential.
pub(crate) fn clean_env(command: &mut Command) {
    command
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| !is_credential(name)));
}

async fn run(args: BashArgs, ctx: ToolContext) -> std::io::Result<ToolOutcome> {
    let leave = args.unconfined_because.is_some();
    let confine = ctx.confine.as_ref().filter(|_| !leave);
    let (program, line) = invocation(&args.command, leave, &ctx);
    let mut command = Command::new(program);
    command.args(line).current_dir(&ctx.workspace_root);
    clean_env(&mut command);
    let seconds = args.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT);
    let target = ctx
        .artifacts_dir
        .clone()
        .map(|dir| (dir, ctx.call_id.clone()));
    let Finished {
        status,
        stopped,
        capture,
    } = supervise(
        command,
        None,
        Duration::from_secs(seconds),
        Capture::new(target),
        &ctx.cancel,
    )
    .await?;

    let ending = match (&stopped, status.code()) {
        (Some(why), _) => why.words(seconds),
        (None, Some(code)) => format!("exit code {code}"),
        (None, None) => "killed by a signal".into(),
    };
    let ok = stopped.is_none() && status.success();
    Ok(outcome(&ending, ok, status.code(), capture, confine.map(|c| c.note())))
}

/// `note`: what to say of the limits if the command failed inside them.
fn outcome(ending: &str, ok: bool, code: Option<i32>, capture: Capture, note: Option<String>) -> ToolOutcome {
    let path = capture.file.as_ref().map(|(_, p)| p.clone());
    let total = capture.total;
    let mut text = format!("{ending}\n{}", capture.render());
    if let Some(note) = note
        && !ok
    {
        text = format!("{text}\n\n{note}");
    }
    let outcome = if ok {
        ToolOutcome::success(text)
    } else {
        ToolOutcome::fail(text)
    };
    ToolOutcome {
        metadata: Some(json!({
            "exitCode": code,
            "totalBytes": total,
            "artifact": path,
        })),
        ..outcome
    }
}

/// Run `command` to its end, its timeout or a cancellation, and leave nothing
/// of it behind. Shared by the tool and by hooks, so both die the same way.
pub(crate) async fn supervise(
    mut command: Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    mut capture: Capture,
    cancel: &CancellationToken,
) -> std::io::Result<Finished> {
    // One pipe for both streams keeps errors next to the output around them.
    let (mut reader, writer) = std::io::pipe()?;
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(writer.try_clone()?)
        .stderr(writer);
    platform::lead_group(&mut command);
    let mut child = command.spawn()?;
    // The command object still holds the write end; the read would never end.
    drop(command);
    let group = Group(ProcessTree::of(child.id()));
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // Its own task: a program that never reads would block us here. A
        // failed write means it did not want the input, which is its business.
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
        });
    }

    let (sender, mut chunks) = mpsc::channel::<Vec<u8>>(16);
    // A plain thread: a process that escaped the group can hold the pipe open
    // for ever, and nothing should wait for this read.
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(n @ 1..) = reader.read(&mut buffer) {
            if sender.blocking_send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    let deadline = sleep_until(Instant::now() + timeout);
    tokio::pin!(deadline);
    let mut status = None;
    let mut stopped = None;
    loop {
        tokio::select! {
            chunk = chunks.recv() => match chunk {
                Some(chunk) => capture.push(&chunk),
                None => break,
            },
            exited = child.wait(), if status.is_none() => {
                status = Some(exited?);
                group.kill();
                deadline.as_mut().reset(Instant::now() + DRAIN);
            }
            () = &mut deadline => {
                if status.is_some() {
                    break;
                }
                stopped.get_or_insert(Stopped::TimedOut);
                group.kill();
                deadline.as_mut().reset(Instant::now() + DRAIN);
            }
            () = cancel.cancelled(), if stopped.is_none() && status.is_none() => {
                stopped = Some(Stopped::Cancelled);
                group.kill();
                deadline.as_mut().reset(Instant::now() + DRAIN);
            }
        }
    }
    let status = match status {
        Some(status) => status,
        None => child.wait().await?,
    };

    Ok(Finished {
        status,
        stopped,
        capture,
    })
}

#[cfg(test)]
mod tests {
    use super::is_credential;
    use std::ffi::OsStr;

    #[test]
    fn credential_variables_are_recognised_by_name() {
        for name in [
            "MODEL_API_KEY",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "PGPASSWORD",
            "google_application_credentials",
        ] {
            assert!(is_credential(OsStr::new(name)), "{name}");
        }
        for name in ["PATH", "HOME", "LANG", "TERM"] {
            assert!(!is_credential(OsStr::new(name)), "{name}");
        }
    }
}
