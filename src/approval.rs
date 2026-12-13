//! Asks on the terminal. The question itself is printed by the renderer when it
//! receives `approval.required`, so output stays in order.

use std::io::{IsTerminal, stdin};

use forge::agent::events::ApprovalChoice;
use forge::security::permissions::{ApprovalFuture, ApprovalRequest, Approver};
use tokio::sync::oneshot;

/// NAIVE: a `y` typed before the question appears still counts.
pub struct Terminal;

impl Approver for Terminal {
    fn ask(&self, _: ApprovalRequest) -> ApprovalFuture<'_> {
        Box::pin(async {
            // Piped input is not a person consenting.
            if !stdin().is_terminal() {
                eprintln!("  refused: no terminal to ask on");
                return ApprovalChoice::Deny;
            }
            let (answer, answered) = oneshot::channel();
            // A plain thread: a blocked read cannot be cancelled, and the
            // runtime would wait for a pool thread on exit.
            std::thread::spawn(move || {
                let mut line = String::new();
                let yes = stdin().read_line(&mut line).is_ok()
                    && matches!(line.trim(), "y" | "Y" | "yes");
                let _ = answer.send(yes);
            });
            match answered.await {
                Ok(true) => ApprovalChoice::Allow,
                _ => ApprovalChoice::Deny,
            }
        })
    }
}
