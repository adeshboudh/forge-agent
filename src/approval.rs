//! Asks on the terminal. The question itself is printed by the renderer when it
//! receives `approval.required`, so output stays in order.

use std::io::{IsTerminal, stdin};

use forge::agent::events::ApprovalChoice;
use forge::security::permissions::{ApprovalFuture, ApprovalRequest, Approver};

/// NAIVE: a `y` typed before the question appears still counts.
pub struct Terminal;

impl Approver for Terminal {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_> {
        Box::pin(async move {
            // Piped input is not a person consenting.
            if !stdin().is_terminal() {
                eprintln!("  refused: no terminal to ask on");
                return ApprovalChoice::Deny;
            }
            // The shared reader, not a read of our own: if this question is
            // cancelled, the next line typed is still there for the prompt.
            match crate::input::stdin().next_line().await {
                Some(line) if matches!(line.trim(), "y" | "Y" | "yes") => ApprovalChoice::Allow,
                Some(line)
                    if request.can_remember && matches!(line.trim(), "a" | "A" | "always") =>
                {
                    ApprovalChoice::AllowAlways
                }
                _ => ApprovalChoice::Deny,
            }
        })
    }
}
