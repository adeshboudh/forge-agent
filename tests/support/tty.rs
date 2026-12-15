//! A real `forge` in a pseudo-terminal, for tests of anything that needs one:
//! the chat, the terminal view. The terminal is the point, since those refuse
//! anything else and Ctrl-C is a signal only a terminal sends.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// A running `forge` and its terminal.
pub struct Tty {
    writer: Box<dyn Write + Send>,
    seen: Arc<Mutex<String>>,
    child: Box<dyn Child + Send + Sync>,
    _master: Box<dyn MasterPty + Send>,
}

impl Tty {
    /// `env` is everything the process sees besides HOME, PATH and TERM.
    pub fn forge(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Self {
        Self::program(home, env, env!("CARGO_BIN_EXE_forge"), args)
    }

    /// Any program in a pseudo-terminal. `forge` delegates to this.
    pub fn program(home: &Path, env: &[(&str, &str)], prog: &str, args: &[&str]) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new(prog);
        command.args(args);
        command.cwd(home);
        command.env_clear();
        command.env("HOME", home);
        command.env("PATH", std::env::var_os("PATH").unwrap_or_default());
        command.env("TERM", "xterm");
        for (name, value) in env {
            command.env(name, value);
        }
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);

        let seen = Arc::new(Mutex::new(String::new()));
        let mut reader = pair.master.try_clone_reader().unwrap();
        let sink = seen.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                sink.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&chunk[..n]));
            }
        });
        Self {
            writer: pair.master.take_writer().unwrap(),
            seen,
            child,
            _master: pair.master,
        }
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
        self.writer.flush().unwrap();
    }

    pub fn line(&mut self, text: &str) {
        self.send(format!("{text}\n").as_bytes());
    }

    pub fn screen(&self) -> String {
        self.seen.lock().unwrap().clone()
    }

    /// Wait for `needle` to appear after the first `from` bytes of output.
    pub async fn wait_after(&self, from: usize, needle: &str) {
        for _ in 0..300 {
            if self
                .screen()
                .get(from..)
                .is_some_and(|s| s.contains(needle))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never saw {needle:?} in:\n{}", self.screen());
    }

    pub async fn wait_for(&self, needle: &str) {
        self.wait_after(0, needle).await;
    }

    pub async fn exit_code(&mut self) -> u32 {
        for _ in 0..300 {
            if let Ok(Some(status)) = self.child.try_wait() {
                return status.exit_code();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("forge did not exit:\n{}", self.screen());
    }
}

/// The line chat with stdout and stderr redirected to `chat.log` in `home`,
/// stdin on a pseudo-terminal.
///
/// Since ticket #6 plain `forge` on a terminal opens the workspace TUI, the
/// chat (kept for non-terminal stdout until ticket #13) is driven this way:
/// a shell runs `exec forge ... >chat.log 2>&1` with the PTY as its stdin.
/// Typing, echo control, approvals and Ctrl-C all behave as before; only
/// where the output lands changes, so `wait_for` polls the file.
pub struct Chat {
    tty: Tty,
    log: PathBuf,
}

impl Chat {
    pub fn start(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Self {
        let mut command = sh_quote(env!("CARGO_BIN_EXE_forge"));
        for arg in args {
            command.push(' ');
            command.push_str(&sh_quote(arg));
        }
        let script = format!("exec {command} >chat.log 2>&1");
        let tty = Tty::program(home, env, "sh", &["-c", &script]);
        Self {
            tty,
            log: home.join("chat.log"),
        }
    }

    pub fn line(&mut self, text: &str) {
        self.tty.line(text);
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.tty.send(bytes);
    }

    /// Bytes on the terminal itself (typed echo), not chat output. For
    /// absence checks, like a key typed with echo off.
    pub fn screen(&self) -> String {
        self.tty.screen()
    }

    /// Everything forge printed, both streams.
    pub fn output(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    pub async fn wait_for(&self, needle: &str) {
        self.wait_after(0, needle).await;
    }

    /// Wait for `needle` to appear after the first `from` bytes of output.
    pub async fn wait_after(&self, from: usize, needle: &str) {
        for _ in 0..300 {
            if self
                .output()
                .get(from..)
                .is_some_and(|s| s.contains(needle))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never saw {needle:?} in:\n{}", self.output());
    }

    pub async fn exit_code(&mut self) -> u32 {
        self.tty.exit_code().await
    }
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}
