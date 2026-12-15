//! The one reader of standard input.
//!
//! Two things want lines from the terminal: the chat prompt, and an approval
//! question in the middle of a run. If each started its own blocking read, a
//! question that was cancelled (Ctrl-C) would leave its read waiting, and that
//! read would swallow the next line you typed: your next message, lost.
//!
//! So one thread reads for the whole process and queues lines. Whoever asks next
//! gets the next line, and a question that gives up simply stops asking.
//!
//! The thread starts on first use, so a run that never needs a terminal never
//! touches stdin. It is a plain thread because a blocked read cannot be
//! cancelled, and a runtime thread would keep the process from exiting.

use std::io::BufRead;
use std::sync::OnceLock;

use tokio::sync::{Mutex, mpsc};

use crate::chat::Input;

pub struct Lines {
    queue: Mutex<mpsc::UnboundedReceiver<String>>,
}

impl Lines {
    /// The next line typed, without its newline. `None` at end of input.
    /// Safe to cancel: a line is only taken when it is returned.
    pub async fn next_line(&self) -> Option<String> {
        self.queue.lock().await.recv().await
    }
}

pub fn stdin() -> &'static Lines {
    static LINES: OnceLock<Lines> = OnceLock::new();
    LINES.get_or_init(|| {
        let (sender, queue) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                // A read error or a closed queue both mean nobody is listening.
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Lines {
            queue: Mutex::new(queue),
        }
    })
}

/// The chat prompt's source of lines.
pub struct StdinInput;

impl Input for StdinInput {
    async fn next_line(&mut self) -> Option<String> {
        stdin().next_line().await
    }

    async fn next_secret(&mut self, prompt: &str) -> Result<Option<String>, String> {
        // Held across the await, so a cancelled read (Ctrl-C) drops it and
        // the terminal's echo comes back. Echo goes off first, then the prompt
        // appears: anything typed once the prompt is visible is already hidden.
        let _hidden = EchoOff::new()?;
        eprint!("{prompt}");
        let line = stdin().next_line().await;
        // The Enter was not echoed either; keep the next output off this line.
        eprintln!();
        Ok(line)
    }
}

/// Terminal echo off for as long as this lives.
///
/// The reader thread is already blocked in `read`, which is fine: echo is
/// done by the terminal driver as characters arrive, not by `read`, so
/// turning it off now affects the line about to be typed. Canonical mode stays
/// on, so backspace and paste still work.
struct EchoOff(Option<rustix::termios::Termios>);

impl EchoOff {
    /// Not a terminal (a pipe, a test): nothing is echoed, nothing to hide.
    /// A terminal whose echo cannot be turned off is an error: reading a key
    /// anyway would put it on the screen.
    fn new() -> Result<Self, String> {
        use rustix::termios::{LocalModes, OptionalActions, isatty, tcgetattr, tcsetattr};
        let stdin = std::io::stdin();
        if !isatty(&stdin) {
            return Ok(Self(None));
        }
        let saved = tcgetattr(&stdin).map_err(|e| format!("cannot read terminal settings: {e}"))?;
        let mut quiet = saved.clone();
        quiet.local_modes.remove(LocalModes::ECHO);
        tcsetattr(&stdin, OptionalActions::Now, &quiet)
            .map_err(|e| format!("cannot turn terminal echo off: {e}"))?;
        Ok(Self(Some(saved)))
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        if let Some(saved) = &self.0 {
            let _ = rustix::termios::tcsetattr(
                std::io::stdin(),
                rustix::termios::OptionalActions::Now,
                saved,
            );
        }
    }
}
