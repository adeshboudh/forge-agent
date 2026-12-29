//! How a running session is told things from outside (ARCHITECTURE.md section
//! 12.1): a Unix socket beside its log (a named pipe on Windows, see `ipc`),
//! one JSON line per request.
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
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::SessionError;
use super::ipc::{self, Stream};
use super::store::check_id;
use crate::agent::events::ApprovalChoice;
use crate::agent::inbox::Inbox;
use crate::security::permissions::{
    ApprovalFuture, ApprovalRequest, Approver, LiveMode, PermissionMode,
};

/// A client sends one request and hangs up, so this bounds what a confused
/// client can make us buffer. It is also the longest message a person can send
/// a session: a prompt of 100,000 words is about 600 KB, and a full
/// million-token context about 4 MB, so 16 MiB leaves room for both several
/// times over. (It was 64 KiB, which silently dropped a long paste: the
/// server read a cut-off line and skipped it as "not a request".)
pub const MAX_REQUEST_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Answer a pending `approval.required`, by the call's id. `always` asks
    /// for the command to be allowed from now on; the runtime decides whether
    /// it may be.
    Approve {
        id: String,
        allow: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        always: bool,
    },
    /// Stop the session as Ctrl-C would. Messages still queued are dropped.
    Cancel,
    /// Tell the running session something. The loop reads it at the start of
    /// its next turn, after the current reply and tool batch finish. Answered
    /// with `Reply::Said` once it is queued: a client that needs it queued
    /// before it sends something else (a denial, say) must wait for that,
    /// because the server handles each connection in its own task.
    Say { text: String },
    /// Change the permission mode of the running session (`plan`, `work` or
    /// `auto`). It takes effect at the next tool check, and is written to the
    /// log as `mode.change`. Fire and forget: `bypass`, and anything unknown,
    /// are ignored, and never entered by a message.
    SetMode { mode: String },
}

/// The answer to a request that has one. Everything else is fire and forget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum Reply {
    /// The message is queued.
    Said,
}

/// A reply is one word; this bounds what a
/// confused server can make a client buffer.
const MAX_REPLY_BYTES: u64 = 1024 * 1024;

pub fn socket_path(dir: &Path, id: &str) -> PathBuf {
    ipc::endpoint(dir, id)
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
    mode: LiveMode,
}

impl ControlServer {
    /// Hand this to the runtime so it reads what `SetMode` asks for.
    pub fn live_mode(&self) -> LiveMode {
        self.mode.clone()
    }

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
    stream: Stream,
    pending: Arc<Pending>,
    inbox: Inbox,
    mode: LiveMode,
    cancel: CancellationToken,
) {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader.take(MAX_REQUEST_BYTES)).lines();
    // Bad UTF-8 ends the connection; a line that is not a request is skipped.
    while let Ok(Some(line)) = lines.next_line().await {
        match serde_json::from_str::<Request>(&line) {
            Ok(Request::Approve { id, allow, always }) => {
                let choice = match (allow, always) {
                    (true, true) => ApprovalChoice::AllowAlways,
                    (true, false) => ApprovalChoice::Allow,
                    (false, _) => ApprovalChoice::Deny,
                };
                pending.answer(&id, choice);
            }
            Ok(Request::SetMode { mode: asked }) => {
                // Plan, work and auto only: see `PermissionMode::next`.
                match PermissionMode::from_label(&asked) {
                    Some(PermissionMode::Bypass) | None => {
                        tracing::debug!(%asked, "ignored a mode request");
                    }
                    Some(chosen) => mode.set(chosen),
                }
            }
            Ok(Request::Cancel) => {
                inbox.clear();
                cancel.cancel();
            }
            Ok(Request::Say { text }) => {
                inbox.push(text);
                if let Ok(mut line) = serde_json::to_vec(&Reply::Said) {
                    line.push(b'\n');
                    // A client that hung up before the answer is not an error.
                    let _ = writer.write_all(&line).await;
                }
            }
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
    ipc::remove_stale(&path).map_err(fail)?;
    let mut listener = ipc::bind(&path).map_err(fail)?;

    let pending = Arc::new(Pending::default());
    let accepting = pending.clone();
    let inbox = Inbox::default();
    let queue = inbox.clone();
    let mode = LiveMode::default();
    let setting = mode.clone();
    let task = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok(stream) => {
                    tokio::spawn(handle(
                        stream,
                        accepting.clone(),
                        queue.clone(),
                        setting.clone(),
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
        ControlServer {
            path,
            task,
            inbox,
            mode,
        },
        SocketApprover { pending },
    ))
}

async fn connect(dir: &Path, id: &str) -> Result<(Stream, PathBuf), SessionError> {
    check_id(id)?;
    let path = socket_path(dir, id);
    match ipc::connect(&path).await {
        Ok(stream) => Ok((stream, path)),
        // No file, or a file nobody is listening on: the session is not there.
        Err(e) if ipc::is_not_listening(&e) => {
            Err(SessionError(format!("session {id} is not running")))
        }
        Err(e) => Err(SessionError(format!("{}: {e}", path.display()))),
    }
}

async fn write_request(stream: &mut Stream, request: &Request) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(request).map_err(std::io::Error::other)?;
    // Said here, loudly: the server would cut the line short and skip it.
    if line.len() as u64 >= MAX_REQUEST_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "the message is {:.1} MB; a session takes at most {} MB at once",
                line.len() as f64 / 1_000_000.0,
                MAX_REQUEST_BYTES / (1024 * 1024)
            ),
        ));
    }
    line.push(b'\n');
    stream.write_all(&line).await?;
    // Half-close: the server reads to the end of the line and answers.
    stream.shutdown().await
}

/// Send one request to a running session.
pub async fn send(dir: &Path, id: &str, request: &Request) -> Result<(), SessionError> {
    let (mut stream, path) = connect(dir, id).await?;
    write_request(&mut stream, request)
        .await
        .map_err(|e| SessionError(format!("{}: {e}", path.display())))
}

/// Send a request that has an answer, and wait for it.
pub async fn ask(dir: &Path, id: &str, request: &Request) -> Result<Reply, SessionError> {
    let (mut stream, path) = connect(dir, id).await?;
    let fail = |e: &dyn std::fmt::Display| SessionError(format!("{}: {e}", path.display()));
    write_request(&mut stream, request)
        .await
        .map_err(|e| fail(&e))?;
    let mut lines = BufReader::new(stream.take(MAX_REPLY_BYTES)).lines();
    let line = lines
        .next_line()
        .await
        .map_err(|e| fail(&e))?
        .ok_or_else(|| fail(&"the session closed without answering"))?;
    serde_json::from_str(&line).map_err(|e| fail(&e))
}
