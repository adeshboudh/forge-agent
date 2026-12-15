//! `forge server start|stop|status`, run as the real binary with a temp HOME.
//! The daemon is real: `start` leaves a process behind that `status` sees
//! and `stop` ends.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn forge(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .current_dir(home);
    command
}

async fn output(mut command: Command) -> Output {
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Stops the temp HOME's server when the test ends, so a failing assert
/// cannot leave a daemon behind.
struct StopOnDrop {
    home: PathBuf,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = forge(&self.home).arg("server").arg("stop").output();
    }
}

async fn server(home: &Path, args: &[&str]) -> (bool, String, String) {
    let mut command = forge(home);
    command.arg("server").args(args);
    let done = output(command).await;
    (
        done.status.success(),
        text(&done.stdout),
        text(&done.stderr),
    )
}

#[tokio::test]
async fn status_and_stop_when_nothing_is_running() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };

    let (ok, out, _) = server(home.path(), &["status"]).await;
    assert!(ok);
    assert!(out.contains("not running"), "{out}");

    let (ok, _, err) = server(home.path(), &["stop"]).await;
    assert!(ok, "{err}");
    assert!(err.contains("not running"), "{err}");
}

#[tokio::test]
async fn start_is_idempotent_and_stop_ends_it() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };

    let (ok, out, _) = server(home.path(), &["start"]).await;
    assert!(ok, "{out}");
    assert!(out.contains("started"), "{out}");

    // Starting twice is fine: the second call finds the first server.
    let (ok, out, _) = server(home.path(), &["start"]).await;
    assert!(ok, "{out}");
    assert!(out.contains("already running"), "{out}");

    let (ok, out, _) = server(home.path(), &["status"]).await;
    assert!(ok, "{out}");
    assert!(out.contains("running"), "{out}");
    assert!(out.contains("spaces 0"), "{out}");

    let (ok, _, _) = server(home.path(), &["stop"]).await;
    assert!(ok);

    let (ok, out, _) = server(home.path(), &["status"]).await;
    assert!(ok);
    assert!(out.contains("not running"), "{out}");
}
