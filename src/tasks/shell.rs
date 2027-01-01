//! Commands the person runs in shell mode, `!` (docs/notes/shell-mode.md).
//!
//! They are background tasks like the agent's own, in the same folders, so the
//! log, `/tasks` and stopping work for them too. Two things differ: nobody
//! judges or confines them, as the person is at the keyboard and not a model;
//! and some need a terminal to ask for a password or to draw on. Those get the
//! real one, while forge's screen steps aside (`lend`).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

use super::{End, Task, Tasks, end_event, load, now, runner, untold, write_json};
use crate::platform;
use crate::security::command::programs;
use crate::session::state::is_held;
use crate::session::store::{JsonlSession, log_path, read_events};
use crate::session::{EventLog, SessionError};

/// Programs that ask on the terminal or draw on it.
const TERMINAL: [&str; 34] = [
    "sudo", "doas", "su", "pkexec", "runas", "gsudo", "passwd", "ssh", "sftp", "ftp", "telnet", "mosh", "vi", "vim",
    "nvim", "nano", "emacs", "hx", "helix", "micro", "less", "more", "man", "top", "htop", "btop", "tmux", "screen",
    "fzf", "lazygit", "tig", "psql", "mysql", "ipython",
];
/// These read their program from the keyboard when they are given none.
const PROMPTS: [&str; 7] = ["python", "python3", "node", "bash", "zsh", "fish", "sqlite3"];

/// Whether `command` must have a terminal. NAIVE: known by name, so a script of
/// the person's that asks something fails here, with empty input. `!!` before
/// the command lends the terminal to anything.
pub fn needs_terminal(command: &str) -> bool {
    programs(command).iter().any(|(name, args)| {
        let has = |word: &str| args.iter().any(|a| a == word);
        TERMINAL.contains(&name.as_str())
            || (PROMPTS.contains(&name.as_str()) && args.is_empty())
            // `gh auth login`, `npm login`, `docker login`.
            || has("login")
            || (name == "git"
                && (has("-i") || has("-p") || has("--interactive") || has("--patch")
                    || (has("commit") && !args.iter().any(|a| a.starts_with("-m") || a == "-am" || a.starts_with("--message") || a == "--no-edit"))))
            || (matches!(name.as_str(), "docker" | "podman" | "kubectl") && (has("-it") || has("-ti")))
    })
}

impl Tasks {
    /// Start what the person typed, with empty input.
    pub async fn start_for_person(&self, command: &str, cwd: &Path) -> Result<Task, String> {
        let (program, args) = line(command, false)?;
        self.begin(command, &program, args, cwd, true).await
    }

    /// Run it on the terminal this process has, and come back when it has ended.
    /// The caller has given the terminal back to its normal state first.
    pub async fn lend(&self, command: &str, cwd: &Path) -> Result<Task, String> {
        let (program, args) = line(command, true)?;
        let (id, dir, spec) = self.reserve(command, &program, args, cwd, true)?;
        let fail = |e: std::io::Error| format!("cannot run the command: {e}");
        let log = dir.join("output.log");
        platform::private_file(fs::OpenOptions::new().write(true).create(true)).open(&log).map_err(fail)?;
        let held = runner::lock(&dir).await.map_err(fail)?;

        let recorder = recorder(&spec.program, &spec.args, &log);
        let recorded = recorder.is_some();
        let mut child = recorder.unwrap_or_else(|| {
            let mut plain = Command::new(&spec.program);
            plain.args(&spec.args);
            plain
        });
        crate::tools::bash::clean_env(&mut child);
        child.current_dir(cwd).stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        let ended = match child.spawn() {
            Ok(mut child) => tokio::select! {
                // Ctrl+C is for the command. Without a recorder it reaches
                // forge as well, which must not die of it.
                () = swallow_ctrl_c(), if !recorded => unreachable!(),
                ended = child.wait() => ended,
            },
            Err(e) => Err(e),
        };
        tidy(&log, recorded);
        let (exit_code, error) = match ended {
            Ok(status) => (status.code(), None),
            Err(why) => (None, Some(why.to_string())),
        };
        write_json(&dir, "end.json", &End { exit_code, stopped: false, error, ended: now() }).map_err(fail)?;
        drop(held);
        load(&id, dir).ok_or_else(|| "the command's record cannot be read back".into())
    }

    /// Write the end of the person's commands into the log of an idle session,
    /// where the agent finds it with the next message. A log has one writer: if
    /// a worker has it, that worker does this at its next turn. `false` if
    /// something is left to tell.
    pub fn tell(&self) -> Result<bool, SessionError> {
        let mut ended = self.list();
        ended.retain(|t| t.spec.person && !t.is_running());
        if ended.is_empty() {
            return Ok(true);
        }
        let events = read_events(&log_path(&self.sessions, &self.session))?;
        if untold(ended.clone(), &events).is_empty() {
            return Ok(true);
        }
        if is_held(&self.sessions, &self.session)? {
            return Ok(false);
        }
        let mut log = JsonlSession::open(&self.sessions, &self.session)?;
        let turn = log.events().last().map_or(0, |e| e.turn);
        // Asked again: another screen may have been faster.
        for task in untold(ended, log.events()) {
            log.append(turn, end_event(&task))?;
        }
        Ok(true)
    }
}

async fn swallow_ctrl_c() {
    loop {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn line(command: &str, asks: bool) -> Result<(PathBuf, Vec<String>), String> {
    let shell = platform::shell();
    let args: Vec<OsString> = shell.args(command);
    let args = args.into_iter().filter(|a| !(asks && a == "-NonInteractive"));
    let args: Option<Vec<String>> = args.map(|a| a.into_string().ok()).collect();
    Ok((shell.program().into(), args.ok_or("the command is not valid text")?))
}

/// `script` runs a command on a terminal of its own, passes everything through,
/// and keeps what was printed. Only what shows is kept, and a password does
/// not, unless it is typed before the prompt has turned the echo off. `None` where there is no `script` that we
/// know: the command then runs without a record.
fn recorder(program: &Path, args: &[String], log: &Path) -> Option<Command> {
    if cfg!(target_os = "macos") {
        // BSD's. Not tried on a Mac yet.
        let mut script = Command::new("script");
        script.arg("-q").arg(log).arg(program).args(args);
        return Some(script);
    }
    if !cfg!(target_os = "linux") {
        return None;
    }
    let version = std::process::Command::new("script").arg("--version").stdin(Stdio::null()).output().ok()?;
    if !String::from_utf8_lossy(&version.stdout).contains("util-linux") {
        return None;
    }
    let quoted = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let mut words = vec![quoted(program.to_str()?)];
    words.extend(args.iter().map(|a| quoted(a)));
    let mut script = Command::new("script");
    script.args(["--quiet", "--return", "--flush", "--command"]).arg(format!("exec {}", words.join(" "))).arg(log);
    Some(script)
}

/// Leave only what the command printed.
fn tidy(log: &Path, recorded: bool) {
    let bytes = if recorded { fs::read(log).unwrap_or_default() } else { Vec::new() };
    let text = String::from_utf8_lossy(&bytes);
    // Entering the other screen: an editor or a pager.
    let text = if !recorded {
        "(forge has no record of the output: this system has no `script` program it can use)\n"
    } else if text.contains("\u{1b}[?1049h") {
        "(a program that fills the screen; its output is not kept)\n"
    } else {
        let text = match text.split_once('\n') {
            Some((first, rest)) if first.starts_with("Script started") => rest,
            _ => &text,
        };
        text.rfind("\nScript done on ").map_or(text, |at| &text[..at])
    };
    let _ = fs::write(log, text);
}

#[cfg(test)]
mod tests {
    use super::needs_terminal;

    #[test]
    fn what_asks_or_draws_gets_the_terminal() {
        for yes in [
            "sudo pacman -Syu", "cd x && sudo make install", "/usr/bin/sudo ls", "ssh box", "vim a", "gh auth login",
            "git commit", "git rebase -i HEAD~2", "git add -p", "python3", "docker run -it alpine sh", "FOO=1 less a",
        ] {
            assert!(needs_terminal(yes), "{yes}");
        }
        for no in [
            "ls -la", "cargo test", "git commit -m x", "git status", "python3 a.py", "echo sudo", "grep -rn ssh .",
            "npm run dev",
        ] {
            assert!(!needs_terminal(no), "{no}");
        }
    }
}
