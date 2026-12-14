//! How a running session is told things from outside (ARCHITECTURE.md section
//! 12.1): a Unix socket beside its log, one JSON line per request.
//!
//! No daemon. The session process listens, and `forge attach` or `forge
//! cancel` connect. A dead session refuses the connection, so "is it alive?"
//! needs no pid file and no guessing.
//!
//! NAIVE: approvals, cancellation and messages travel here. Output comes from
//! following the log, and keystrokes for a PTY wait for the terminal view.
//! Socket paths are limited to about 100 bytes by the operating system, so a
//! very long `HOME` fails to bind.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::SessionError;
use super::store::check_id;
use crate::agent::events::ApprovalChoice;
use crate::agent::inbox::Inbox;
use crate::security::permissions::{ApprovalFuture, ApprovalRequest, Approver};

/// A client sends one request and hangs up, so this bounds what a confused
/// client can make us buffer.
const MAX_REQUEST_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Answer a pending `approval.required`, by the call's id.
    Approve { id: String, allow: bool },
    /// Stop the session as Ctrl-C would. Messages still queued are dropped.
    Cancel,
    /// Tell the running session something. The loop reads it at the start of
    /// its next turn, after the current reply and tool batch finish.
    Say { text: String },
}

pub fn socket_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.sock"))
}

/// An answer, or somebody waiting for one.
enum Slot {
    Waiting(oneshot::Sender<ApprovalChoice>),
    Answered(ApprovalChoice),
}

/// Approvals by call id. The runtime logs a question before it starts waiting
/// for the answer, so a client following the log can answer first. Without
/// `Answered`, that fast answer would be dropped and the session would wait
/// for ever.
#[derive(Default)]
struct Pending(Mutex<HashMap<String, Slot>>);

impl Pending {
    fn answer(&self, id: &str, choice: ApprovalChoice) {
        let mut slots = self.0.lock().unwrap();
        match slots.remove(id) {
            Some(Slot::Waiting(waiter)) => {
                // A closed receiver means the wait was cancelled: nothing to do.
                let _ = waiter.send(choice);
            }
            // Early, or a repeat: the latest answer stands until it is used.
            _ => {
                slots.insert(id.to_owned(), Slot::Answered(choice));
            }
        }
    }

    fn wait(&self, id: &str) -> Result<ApprovalChoice, oneshot::Receiver<ApprovalChoice>> {
        let mut slots = self.0.lock().unwrap();
        if let Some(Slot::Answered(choice)) = slots.remove(id) {
            return Ok(choice);
        }
        let (waiter, receiver) = oneshot::channel();
        slots.insert(id.to_owned(), Slot::Waiting(waiter));
        Err(receiver)
    }
}

/// Answers approvals from whoever writes to the socket.
pub struct SocketApprover {
    pending: Arc<Pending>,
}

impl Approver for SocketApprover {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_> {
        Box::pin(async move {
            match self.pending.wait(&request.id) {
                Ok(choice) => choice,
                // A sender that vanished is not consent.
                Err(receiver) => receiver.await.unwrap_or(ApprovalChoice::Deny),
            }
        })
    }
}

/// Keeps the socket open. Dropping it closes and removes the socket, so a
/// stale file never looks like a live session.
pub struct ControlServer {
    path: PathBuf,
    task: JoinHandle<()>,
    inbox: Inbox,
}

impl ControlServer {
    /// Hand this to the runtime so it reads what `Say` queues.
    pub fn inbox(&self) -> Inbox {
        self.inbox.clone()
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_file(&self.path);
    }
}

async fn handle(
    stream: UnixStream,
    pending: Arc<Pending>,
    inbox: Inbox,
    cancel: CancellationToken,
) {
    let mut lines = BufReader::new(stream.take(MAX_REQUEST_BYTES)).lines();
    // Bad UTF-8 ends the connection; a line that is not a request is skipped.
    while let Ok(Some(line)) = lines.next_line().await {
        match serde_json::from_str::<Request>(&line) {
            Ok(Request::Approve { id, allow }) => {
                let choice = if allow {
                    ApprovalChoice::Allow
                } else {
                    ApprovalChoice::Deny
                };
                pending.answer(&id, choice);
            }
            Ok(Request::Cancel) => {
                inbox.clear();
                cancel.cancel();
            }
            Ok(Request::Say { text }) => inbox.push(text),
            Err(error) => tracing::debug!(%error, "ignored a control request"),
        }
    }
}

/// Listen for this session. The caller must already hold the session's lock,
/// which is what makes it safe to replace a socket file a crash left behind.
pub fn serve(
    dir: &Path,
    id: &str,
    cancel: CancellationToken,
) -> Result<(ControlServer, SocketApprover), SessionError> {
    check_id(id)?;
    let path = socket_path(dir, id);
    let fail = |e: std::io::Error| SessionError(format!("{}: {e}", path.display()));
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(fail(e)),
    }
    let listener = UnixListener::bind(&path).map_err(fail)?;
    // The directory is private too, but a socket is a remote control.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(fail)?;

    let pending = Arc::new(Pending::default());
    let accepting = pending.clone();
    let inbox = Inbox::default();
    let queue = inbox.clone();
    let task = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(handle(
                        stream,
                        accepting.clone(),
                        queue.clone(),
                        cancel.clone(),
                    ));
                }
                Err(error) => {
                    tracing::warn!(%error, "control socket stopped accepting");
                    break;
                }
            }
        }
    });
    Ok((
        ControlServer { path, task, inbox },
        SocketApprover { pending },
    ))
}

/// Send one request to a running session.
pub async fn send(dir: &Path, id: &str, request: &Request) -> Result<(), SessionError> {
    check_id(id)?;
    let path = socket_path(dir, id);
    let mut stream = match UnixStream::connect(&path).await {
        Ok(stream) => stream,
        // No file, or a file nobody is listening on: the session is not there.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Err(SessionError(format!("session {id} is not running")));
        }
        Err(e) => return Err(SessionError(format!("{}: {e}", path.display()))),
    };
    let mut line = serde_json::to_vec(request).map_err(|e| SessionError(e.to_string()))?;
    line.push(b'\n');
    let sent = async {
        stream.write_all(&line).await?;
        stream.shutdown().await
    };
    sent.await
        .map_err(|e| SessionError(format!("{}: {e}", path.display())))
}
