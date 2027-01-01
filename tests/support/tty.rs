//! A real `forge` in a pseudo-terminal, for tests of anything that needs one:
//! the chat, the terminal view. The terminal is the point, since those refuse
//! anything else and Ctrl-C is a signal only a terminal sends.

use std::io::{Read, Write};
use std::path::Path;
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
        // A first run is offered the quince plugin before anything else; these tests
        // are about what comes after, so they start as a second run. `first_run` is
        // the one that does not.
        let folder = home.join(".forge-agent");
        std::fs::create_dir_all(&folder).unwrap();
        let marker = folder.join("offered-quince");
        if !marker.exists() {
            std::fs::write(marker, "").unwrap();
        }
        Self::first_run(home, env, args)
    }

    /// Like `forge`, but as a person's very first run: the offer is still to come.
    pub fn first_run(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_forge"));
        command.args(args);
        command.cwd(home);
        command.env_clear();
        command.env("HOME", home);
        command.env("FORGE_SECRET_STORE", "file");
        command.env("PATH", std::env::var_os("PATH").unwrap_or_default());
        command.env("TERM", "xterm");
        // Tests must not reach the network for the price list.
        command.env("FORGE_PRICES_URL", "off");
        command.env("FORGE_UPDATE_URL", "off");
        // Tests bring their own providers and models.
        command.env("FORGE_UNTESTED", "1");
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
