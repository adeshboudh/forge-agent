//! Starting a session that outlives the terminal (ARCHITECTURE.md section 12.1).
//!
//! No daemon: the command starts a copy of itself, the worker, and leaves. The
//! worker opens the session and serves its control socket, and `forge attach`,
//! `forge cancel` and `forge ps` find it by its files, never by asking a
//! supervisor.

use std::env;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use forge::session::control::socket_path;
use forge::session::store::log_path;
use tokio::net::UnixStream;

const START_TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(25);

/// Run `forge --worker <id> <args>` detached, and return once its socket
/// accepts connections: that, not the process merely existing, is what makes
/// `attach` and `cancel` work straight away.
///
/// The worker's stderr goes to `<id>.err`, because nothing else will ever see
/// it. If the worker dies before it is reachable, that file says why.
/// NAIVE: the file is never cleaned up.
pub async fn start(sessions: &Path, id: &str, args: &[String]) -> Result<(), String> {
    let fail = |what: &str, e: std::io::Error| format!("{what}: {e}");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(sessions)
        .map_err(|e| fail("cannot create the sessions directory", e))?;
    let err_path = sessions.join(format!("{id}.err"));
    let err = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&err_path)
        .map_err(|e| fail("cannot open the session's error file", e))?;

    let mut child = Command::new(env::current_exe().map_err(|e| fail("cannot find forge", e))?)
        .arg("--worker")
        .arg(id)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err)
        .spawn()
        .map_err(|e| fail("cannot start the session", e))?;

    let socket = socket_path(sessions, id);
    let mut waited = Duration::ZERO;
    while waited < START_TIMEOUT {
        if UnixStream::connect(&socket).await.is_ok() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            // A worker that is already gone did start if it ran: a short
            // session can finish before we first look. Its exit code says
            // which: 0 finished, 1 stopped for a reason it recorded in the log
            // (a turn limit, a model error). Anything else is a failure, and
            // its last line of stderr is the explanation.
            if matches!(status.code(), Some(0)) {
                return Ok(());
            }
            if matches!(status.code(), Some(1)) && log_path(sessions, id).is_file() {
                return Ok(());
            }
            let said = fs::read_to_string(&err_path).unwrap_or_default();
            return Err(match said.trim().lines().last() {
                // The worker reports as `forge: <reason>`; ours adds the prefix.
                Some(line) => line.strip_prefix("forge: ").unwrap_or(line).to_owned(),
                None => format!("the session exited while starting ({status})"),
            });
        }
        tokio::time::sleep(POLL).await;
        waited += POLL;
    }
    Err(format!(
        "the session did not start within {} seconds; see {}",
        START_TIMEOUT.as_secs(),
        err_path.display()
    ))
}
