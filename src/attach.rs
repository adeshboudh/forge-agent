//! `forge attach`: watch a session, and answer its approvals if there is a
//! person here to do it (ARCHITECTURE.md section 12.1).
//!
//! The viewer and the session are separate processes joined by two things:
//! the log, which the viewer follows, and the control socket, which it answers
//! approvals through. Closing the viewer, however it ends, never touches the
//! session.

use std::collections::HashSet;
use std::io::{IsTerminal, stdin};
use std::path::Path;
use std::time::Duration;

use forge::agent::events::{ApprovalChoice, Event, EventPayload, StopReason};
use forge::security::permissions::{ApprovalRequest, Approver};
use forge::session::control::{Request, send};
use forge::session::follow::Follower;
use forge::session::state::{SessionState, session_state};
use forge::session::store::{check_id, log_path};

use crate::approval::Terminal;
use crate::render::Renderer;

const POLL: Duration = Duration::from_millis(100);
/// Reading the whole log to learn the state is wasteful, so only now and then.
const STATE_EVERY: u32 = 20;

/// Replay the latest run, then follow it to its end. The result is how it
/// ended, so the exit status can match a foreground run's.
pub async fn attach(sessions: &Path, id: &str) -> Result<StopReason, Box<dyn std::error::Error>> {
    check_id(id)?;
    if !log_path(sessions, id).is_file() {
        return Err(format!("no session {id:?}").into());
    }
    let mut follower = Follower::new(log_path(sessions, id));
    let mut renderer = Renderer::stdout();
    let mut decided: HashSet<String> = HashSet::new();

    let mut batch = follower.poll()?;
    keep_latest_run(&mut batch);

    let mut idle = 0;
    loop {
        // A question already answered, in this batch or an earlier one, is
        // history: asking it again would be nonsense.
        decided.extend(batch.iter().filter_map(|e| match &e.payload {
            EventPayload::ApprovalDecision { id, .. } => Some(id.clone()),
            _ => None,
        }));
        for event in &batch {
            if let Some(reason) = show(event, &decided, &mut renderer, sessions, id).await? {
                return Ok(reason);
            }
        }

        if batch.is_empty() {
            idle += 1;
            if idle % STATE_EVERY == 0 && session_state(sessions, id)? == SessionState::Interrupted
            {
                return Err(format!(
                    "session {id} is interrupted: nothing is running it. \
                     Continue it with: forge --resume {id} \"<prompt>\""
                )
                .into());
            }
        }
        tokio::time::sleep(POLL).await;
        batch = follower.poll()?;
    }
}

/// Earlier runs of a resumed session are history; a viewer that has just
/// arrived shows the one in progress. Applies to the first batch only.
pub fn keep_latest_run(first_batch: &mut Vec<Event>) {
    let latest = first_batch
        .iter()
        .rposition(|e| matches!(e.payload, EventPayload::RunStart { .. }))
        .unwrap_or(0);
    first_batch.drain(..latest);
}

/// Render one event. `Some` when it ends the run.
async fn show(
    event: &Event,
    decided: &HashSet<String>,
    renderer: &mut Renderer<std::io::Stdout>,
    sessions: &Path,
    session: &str,
) -> Result<Option<StopReason>, Box<dyn std::error::Error>> {
    match &event.payload {
        EventPayload::ApprovalRequired {
            id,
            tool,
            args,
            reason,
            can_remember,
            covers,
        } if !decided.contains(id) => {
            // Only a person at a terminal can consent. A script that attached
            // must not answer, and `Terminal` would answer no on its behalf.
            if !stdin().is_terminal() {
                eprintln!(
                    "waiting for approval: {tool} ({reason}). \
                     Attach from a terminal to answer it."
                );
                return Ok(None);
            }
            renderer.render(event);
            let choice = Terminal
                .ask(ApprovalRequest {
                    id: id.clone(),
                    tool: tool.clone(),
                    args: args.clone(),
                    reason: reason.clone(),
                    can_remember: *can_remember,
                    covers: covers.clone(),
                })
                .await;
            let answer = Request::Approve {
                id: id.clone(),
                allow: choice != ApprovalChoice::Deny,
                always: choice == ApprovalChoice::AllowAlways,
            };
            send(sessions, session, &answer).await?;
            Ok(None)
        }
        // Answered before we got here: nothing to ask, nothing to print.
        EventPayload::ApprovalRequired { .. } => Ok(None),
        EventPayload::RunEnd { reason } => {
            renderer.render(event);
            Ok(Some(*reason))
        }
        _ => {
            renderer.render(event);
            Ok(None)
        }
    }
}
