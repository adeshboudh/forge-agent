//! Starting a session that outlives the terminal (ARCHITECTURE.md section 12.1).
//!
//! No daemon: the command starts a copy of itself, the worker, and leaves. The
//! worker opens the session and serves its control socket, and `forge attach`,
//! `forge cancel` and `forge ps` find it by its files, never by asking a
//! supervisor.

use std::env;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use forge::platform::{create_private_dir, private_file};
use forge::session::control::socket_path;
use forge::session::ipc;
use forge::session::store::log_path;

const START_TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(25);

/// On Linux a replaced binary's path reads `.../forge (deleted)`, which is
/// nowhere. Without this the person sees "No such file or directory".
fn updated_while_running() -> String {
    "forge was updated or rebuilt while it was running, so it cannot start a session \
     from the old copy. Quit and start forge again."
        .to_owned()
}

/// Run `forge --worker <id> <args>` detached, and return once its socket
/// accepts connections: that, not the process merely existing, is what makes
/// `attach` and `cancel` work straight away.
///
/// The worker's stderr goes to `<id>.err`, because nothing else will ever see
/// it. If the worker dies before it is reachable, that file says why.
/// NAIVE: the file is never cleaned up.
///
/// `prompt` is the task, kept apart from `args` because it can be huge. A
/// command line is not a place for 100,000 words: Linux refuses one argument
/// over 128 KiB and Windows a whole line over 32 KB, and every other user of
/// the machine can read it in the process list. So a short prompt goes as the
/// last argument as before, and a long one goes in a private file the worker
/// reads and deletes (`--prompt-file`). NAIVE: the threshold is a guess that
/// stays well under both limits; always using the file would also keep short
/// prompts out of the process list, and is the better default once nothing
/// else (the `--detach` path's tests) depends on the argument.
pub async fn start(
    sessions: &Path,
    id: &str,
    args: &[String],
    prompt: Option<&str>,
) -> Result<(), String> {
    let file = match prompt {
        Some(text) if text.len() > ARGV_PROMPT_MAX => Some(write_prompt(sessions, id, text)?),
        _ => None,
    };
    let result = start_worker(
        sessions,
        id,
        args,
        prompt.filter(|_| file.is_none()),
        file.as_deref(),
    )
    .await;
    // The worker deletes it once read; if it never got that far, nobody will.
    if let (Err(_), Some(path)) = (&result, &file) {
        let _ = fs::remove_file(path);
    }
    result
}

/// Longest prompt passed on the command line, in bytes.
const ARGV_PROMPT_MAX: usize = 16 * 1024;

fn write_prompt(sessions: &Path, id: &str, text: &str) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    create_private_dir(sessions)
        .map_err(|e| format!("cannot create the sessions directory: {e}"))?;
    let path = sessions.join(format!("{id}.prompt"));
    private_file(OpenOptions::new().create_new(true).write(true))
        .open(&path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("cannot write the prompt to {}: {e}", path.display()))?;
    Ok(path)
}

async fn start_worker(
    sessions: &Path,
    id: &str,
    args: &[String],
    prompt: Option<&str>,
    prompt_file: Option<&Path>,
) -> Result<(), String> {
    let fail = |what: &str, e: std::io::Error| format!("{what}: {e}");
    create_private_dir(sessions).map_err(|e| fail("cannot create the sessions directory", e))?;
    let err_path = sessions.join(format!("{id}.err"));
    let err = private_file(OpenOptions::new().create(true).append(true))
        .open(&err_path)
        .map_err(|e| fail("cannot open the session's error file", e))?;

    let exe = env::current_exe().map_err(|e| fail("cannot find forge", e))?;
    // Updated or rebuilt while running: the worker must be the same version as
    // this process (they speak a socket protocol), so say so, never guess.
    if !exe.exists() {
        return Err(updated_while_running());
    }
    let mut command = Command::new(exe);
    command
        .arg("--worker")
        .arg(id)
        .args(args)
        .args(
            prompt_file
                .map(|p| ["--prompt-file".as_ref(), p.as_os_str()])
                .into_iter()
                .flatten(),
        )
        // After `--`, so a task that starts with a dash ("--no-color is ...")
        // is the task, not a flag forge does not know.
        .args(prompt.into_iter().flat_map(|p| ["--", p]))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err);
    // The worker must outlive this terminal. Unix does it in the worker, which
    // starts a new session of its own. Windows does it here: a process with no
    // console, in a group of its own, is not ended when the console closes.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    forge::platform::keep_std_handles_from_children();
    // Std still gives the worker the stdio named above: it duplicates those as
    // inheritable for the child. Only the parent's own handles are held back.
    let mut child = command
        .spawn()
        .map_err(|e| fail("cannot start the session", e))?;

    let socket = socket_path(sessions, id);
    let mut waited = Duration::ZERO;
    while waited < START_TIMEOUT {
        if ipc::connect(&socket).await.is_ok() {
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn a_replaced_binary_reads_as_a_path_that_is_gone() {
        // What /proc/self/exe gives after the file is replaced.
        let gone = Path::new("/nowhere/target/debug/forge (deleted)");
        assert!(!gone.exists());
        // And the running test binary is not mistaken for a replaced one.
        assert!(std::env::current_exe().unwrap().exists());
        assert!(super::updated_while_running().contains("Quit and start forge again"));
    }
}
