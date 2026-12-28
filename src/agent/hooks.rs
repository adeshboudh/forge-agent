//! Hooks: programs of the person's that forge runs at a fixed moment, whatever
//! the model does (docs/notes/hooks.md).
//!
//! ```json
//! { "PostToolUse": [{ "tools": ["edit_file", "write_file"], "run": ["cargo", "clippy", "-q"] }],
//!   "Stop": [{ "run": ["cargo", "test", "-q"], "timeout_seconds": 300 }] }
//! ```
//!
//! An instruction to "always run the tests" is a request the model can forget.
//! A hook is not. The names and moments are Claude Code's and Codex's; three
//! things differ on purpose:
//!
//! - **Any exit code but 0 is a complaint** and goes to the model. Theirs is 2
//!   only, so `cargo test` (101) or `eslint` (1) needs a wrapper script.
//! - **Hooks are confined when commands are.** A test hook runs code the model
//!   has just written, and nobody is asked. Outside confinement that would be
//!   the way around it.
//! - **A program and its arguments, no shell**, so nothing in an event can
//!   become part of a command. The event arrives as JSON on stdin.
//!
//! NAIVE: no `PreToolUse`; one after the other, not in parallel; not run for
//! sub-agents; a formatter that rewrites a file does not tell the model so.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::security::confine::Confine;
use crate::security::settings;
use crate::tools::bash::{Capture, Stopped, clean_env, supervise};

/// Under the user's home, beside `permissions.json`. Never read from a project:
/// a repository must not choose programs to run on your machine.
pub const FILE: &str = ".forge-agent/hooks.json";
const DEFAULT_TIMEOUT: u64 = 60;
const MAX_TIMEOUT: u64 = 600;

#[derive(Debug, Clone, Default)]
pub struct Hooks {
    pub post_tool_use: Vec<Hook>,
    pub stop: Vec<Hook>,
}

#[derive(Debug, Clone)]
pub struct Hook {
    /// Empty: every tool.
    tools: Vec<String>,
    program: PathBuf,
    args: Vec<String>,
    timeout: Duration,
    unconfined: bool,
    /// What the person wrote, for the log and the screen.
    pub label: String,
}

/// How a hook ended.
pub struct HookOutcome {
    pub exit_code: Option<i32>,
    /// The hook itself failed: not started, too slow, killed. That says nothing
    /// about the work, so the person hears of it and the model does not.
    pub error: Option<String>,
    pub output: String,
}

impl HookOutcome {
    pub fn complains(&self) -> bool {
        self.error.is_none() && self.exit_code != Some(0)
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    #[serde(default, rename = "PostToolUse")]
    post_tool_use: Vec<HookShape>,
    #[serde(default, rename = "Stop")]
    stop: Vec<HookShape>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookShape {
    tools: Option<Vec<String>>,
    run: Vec<String>,
    timeout_seconds: Option<u64>,
    #[serde(default)]
    unconfined: bool,
}

/// No file is no hooks. A broken one stops the run, like `permissions.json`: a
/// check that silently does not happen is worse than none.
pub fn load(home: &Path, workspace: &Path) -> Result<Hooks, String> {
    let Some(text) = settings::read(home, FILE)? else {
        return Ok(Hooks::default());
    };
    let broken = |why: String| settings::broken(FILE, &why);
    let shape: Shape = serde_json::from_str(&text).map_err(|e| broken(e.to_string()))?;
    if shape.stop.iter().any(|h| h.tools.is_some()) {
        return Err(broken("a Stop hook has no \"tools\"".into()));
    }
    let all = |list: Vec<HookShape>| -> Result<Vec<Hook>, String> {
        list.into_iter()
            .map(|h| Hook::new(h, home, workspace).map_err(broken))
            .collect()
    };
    Ok(Hooks {
        post_tool_use: all(shape.post_tool_use)?,
        stop: all(shape.stop)?,
    })
}

impl Hooks {
    /// Names in `tools` that no tool has. Such a hook would never run.
    pub fn unknown_tools(&self, known: &[&str]) -> Vec<&str> {
        self.post_tool_use
            .iter()
            .flat_map(|hook| &hook.tools)
            .map(String::as_str)
            .filter(|name| !known.contains(name))
            .collect()
    }
}

impl Hook {
    fn new(shape: HookShape, home: &Path, workspace: &Path) -> Result<Self, String> {
        let label = shape.run.join(" ");
        let [program, args @ ..] = shape.run.as_slice() else {
            return Err("\"run\" needs a program".into());
        };
        let seconds = shape.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT);
        if !(1..=MAX_TIMEOUT).contains(&seconds) {
            return Err(format!(
                "\"{label}\": timeout_seconds must be 1 to {MAX_TIMEOUT}"
            ));
        }
        if shape.tools.as_ref().is_some_and(Vec::is_empty) {
            return Err(format!(
                "\"{label}\": an empty \"tools\" never matches; leave it out for every tool"
            ));
        }
        Ok(Self {
            tools: shape.tools.unwrap_or_default(),
            program: find_program(program, home, workspace)?,
            args: args.to_vec(),
            timeout: Duration::from_secs(seconds),
            unconfined: shape.unconfined,
            label,
        })
    }

    pub fn wants(&self, tool: &str) -> bool {
        self.tools.is_empty() || self.tools.iter().any(|name| name == tool)
    }

    /// Never fails: whatever goes wrong is part of the outcome, because a
    /// broken hook must not end the run.
    pub async fn run(
        &self,
        event: &Value,
        workspace: &Path,
        confine: Option<&Confine>,
        cancel: &CancellationToken,
    ) -> HookOutcome {
        let mut command = match confine.filter(|_| !self.unconfined) {
            Some(confine) => {
                let mut command = Command::new(confine.program());
                command.args(confine.args(workspace)).arg(&self.program);
                command
            }
            None => Command::new(&self.program),
        };
        command.args(&self.args).current_dir(workspace);
        clean_env(&mut command);
        let input = Some(event.to_string().into_bytes());
        match supervise(command, input, self.timeout, Capture::new(None), cancel).await {
            Err(e) => HookOutcome {
                exit_code: None,
                error: Some(format!("could not run: {e}")),
                output: String::new(),
            },
            Ok(done) => HookOutcome {
                exit_code: done.status.code(),
                error: match (&done.stopped, done.status.code()) {
                    (Some(Stopped::TimedOut), _) => {
                        Some(format!("no answer after {}s", self.timeout.as_secs()))
                    }
                    (Some(Stopped::Cancelled), _) => Some("cancelled".into()),
                    (None, None) => Some("killed by a signal".into()),
                    (None, Some(_)) => None,
                },
                output: done.capture.render(),
            },
        }
    }
}

/// A bare name is looked up on `PATH`, now, so a misspelt one is found at the
/// start. Never a file in the workspace, which the model can write.
pub(crate) fn find_program(name: &str, home: &Path, workspace: &Path) -> Result<PathBuf, String> {
    let path = if let Some(rest) = name.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(name).is_absolute() {
        PathBuf::from(name)
    } else if name.contains(['/', '\\']) {
        return Err(format!(
            "\"{name}\" must be a name on PATH, or start with / or ~/"
        ));
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
            .find(|path| path.is_file())
            .ok_or_else(|| format!("\"{name}\" is not on your PATH"))?
    };
    let real = path
        .canonicalize()
        .map_err(|e| format!("\"{name}\": {e}"))?;
    let workspace = workspace
        .canonicalize()
        .map_err(|e| format!("{}: {e}", workspace.display()))?;
    if real.starts_with(&workspace) {
        return Err(format!(
            "\"{name}\" is inside the workspace, where the agent could change it"
        ));
    }
    // Not `real`: programs such as rustup's `cargo` look at the name they were
    // started by.
    Ok(path)
}

/// Added to the result of the call the hook ran after.
pub fn after_call(label: &str, exit_code: Option<i32>, output: &str) -> String {
    format!(
        "\n\n[The user's hook `{label}` ran after this call and failed with exit code {}. Its \
         output:]\n{output}",
        exit_code.unwrap_or(-1)
    )
}

/// Sent as a message when a `Stop` hook sends the model back to work.
pub fn after_answer(label: &str, exit_code: Option<i32>, output: &str) -> String {
    format!(
        "[From forge, not typed by the user.] You gave a final answer, but the user's check \
         `{label}` failed with exit code {}. Fix the cause, or say plainly in your answer why it \
         cannot pass. Its output:\n{output}",
        exit_code.unwrap_or(-1)
    )
}
