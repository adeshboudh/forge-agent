//! The process that owns one background command (`forge --task <folder>`).
//!
//! It knows nothing of sessions, models or the screen. It starts what
//! `task.json` names, writes what that prints to `output.log`, and says in
//! `end.json` how it ended.
//!
//! NAIVE: if this process is killed, on Unix the command lives on without an
//! owner until it next writes to the closed pipe, and the task reads as lost.
//! On Windows the command ends with it. Production puts the command in a cgroup.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::{DETACHED, End, Spec, now, read_json, write_json};
use crate::platform::{self, ProcessTree, private_file};
use crate::session::ipc;

/// Between asking a command to end and killing it.
const GRACE: Duration = Duration::from_secs(5);
/// How long to wait for the last output once the command is gone.
const DRAIN: Duration = Duration::from_secs(1);
const MAX_LOG: u64 = 50 * 1024 * 1024;

pub async fn run(dir: &Path) -> io::Result<()> {
    // Leave the terminal's session, so closing the terminal does not end us.
    #[cfg(unix)]
    let _ = rustix::process::setsid();
    // Held until this process is gone, which is how others know.
    let _lock = lock(dir).await?;
    let spec: Spec =
        read_json(&dir.join("task.json")).ok_or_else(|| io::Error::other("task.json cannot be read"))?;
    let (exit_code, stopped, error) = match command(dir, &spec).await {
        Ok((status, stopped)) => (status.code(), stopped, None),
        Err(why) => (None, false, Some(why.to_string())),
    };
    let _ = ipc::remove_stale(&spec.socket);
    write_json(dir, "end.json", &End { exit_code, stopped, error, ended: now() })
}

/// Somebody who looks holds the lock for a moment, so one failure means nothing.
pub(super) async fn lock(dir: &Path) -> io::Result<File> {
    let mut file = private_file(OpenOptions::new().write(true).create(true)).open(dir.join("lock"))?;
    for _ in 0..200 {
        if file.try_lock().is_ok() {
            // Tells "not yet locked" from "no longer locked" (`tasks::load`).
            file.write_all(b"held")?;
            return Ok(file);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err(io::Error::other("another runner has this task"))
}

async fn command(dir: &Path, spec: &Spec) -> io::Result<(ExitStatus, bool)> {
    let mut log = Log::create(dir, MAX_LOG)?;
    ipc::remove_stale(&spec.socket)?;
    let mut listener = ipc::bind(&spec.socket)?;

    // One pipe for both, which keeps an error next to the output around it.
    let (mut reader, writer) = io::pipe()?;
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    platform::lead_group(&mut command);
    let mut child = command.spawn()?;
    // It still holds the writing end; the reading would never end.
    drop(command);
    let tree = ProcessTree::of(child.id());

    let (sender, mut chunks) = mpsc::channel::<Vec<u8>>(16);
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(n @ 1..) = reader.read(&mut buffer) {
            if sender.blocking_send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    // A call waits for this one: when its process goes away, so does the command.
    let (gone_sender, mut gone) = mpsc::channel::<()>(1);
    if spec.call.is_some() {
        let detached = dir.join(DETACHED);
        std::thread::spawn(move || {
            let _ = io::stdin().read(&mut [0; 1]);
            if !detached.exists() {
                let _ = gone_sender.blocking_send(());
            }
        });
    }

    let far = Duration::from_secs(60 * 60 * 24 * 365);
    let deadline = sleep_until(Instant::now() + far);
    tokio::pin!(deadline);
    let mut status = None;
    let mut stopped = false;
    let mut open = true;
    // Until the command has ended and all it printed is read. The pipe may close
    // long before the command ends, if it closes its own output.
    while open || status.is_none() {
        tokio::select! {
            chunk = chunks.recv(), if open => match chunk {
                Some(chunk) => log.write(&chunk),
                None => open = false,
            },
            exited = child.wait(), if status.is_none() => {
                status = Some(exited?);
                // What it left behind goes too, as with `bash`: otherwise
                // `server &` would be a task with no end and no owner.
                tree.kill();
                deadline.as_mut().reset(Instant::now() + DRAIN);
            }
            Some(()) = gone.recv(), if !stopped && status.is_none() => {
                stopped = true;
                deadline.as_mut().reset(Instant::now());
            }
            gently = told_to_stop(&mut listener), if !stopped && status.is_none() => {
                stopped = true;
                let grace = if gently && tree.ask() { GRACE } else { Duration::ZERO };
                deadline.as_mut().reset(Instant::now() + grace);
            }
            () = &mut deadline => {
                if status.is_some() {
                    break;
                }
                tree.kill();
                deadline.as_mut().reset(Instant::now() + far);
            }
        }
    }
    Ok((status.expect("the loop ends only after the command"), stopped))
}

/// Returns when somebody says so, and whether the command may finish first. Anyone who can reach the socket is this user.
async fn told_to_stop(listener: &mut ipc::Listener) -> bool {
    loop {
        match listener.accept().await {
            Ok(mut stream) => {
                let mut word = [0; 4];
                let read = tokio::time::timeout(Duration::from_secs(1), stream.read_exact(&mut word));
                if matches!(read.await, Ok(Ok(_))) && [b"stop", b"kill"].contains(&&word) {
                    return &word == b"stop";
                }
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// The newest output is always kept, since an error is usually at the end: a
/// full log becomes `output.1.log`, and the one before it goes.
struct Log {
    dir: PathBuf,
    file: File,
    size: u64,
    max: u64,
}

impl Log {
    fn create(dir: &Path, max: u64) -> io::Result<Self> {
        let file = private_file(OpenOptions::new().append(true).create(true)).open(dir.join("output.log"))?;
        Ok(Self { dir: dir.into(), file, size: 0, max })
    }

    /// A disk that is full must not end the command.
    fn write(&mut self, chunk: &[u8]) {
        if self.size + chunk.len() as u64 > self.max && self.size > 0 {
            // Windows renames a file only once nobody has it open for writing
            // without sharing; std opens files shared, so this works there too.
            let moved = fs::rename(self.dir.join("output.log"), self.dir.join("output.1.log"));
            if moved.is_ok()
                && let Ok(next) = Self::create(&self.dir, self.max)
            {
                *self = next;
            }
        }
        if self.file.write_all(chunk).is_ok() {
            self.size += chunk.len() as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_log_keeps_the_newest_output() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Log::create(dir.path(), 10).unwrap();
        for chunk in ["first.", "secon", "third.", "fourth"] {
            log.write(chunk.as_bytes());
        }
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!((read("output.1.log").as_str(), read("output.log").as_str()), ("third.", "fourth"));
    }
}
