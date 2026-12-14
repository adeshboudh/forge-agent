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
}
