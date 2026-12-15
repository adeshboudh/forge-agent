//! Ticket #12's CLI surface, run as the real binary with a temp HOME:
//! `config check|default|reset-keys`, `completion`, `doctor` and
//! `server reload-config`. The state directory is a temp dir with owner-only
//! permissions; a local mock server stands in for provider reachability and
//! the release endpoint (see `tests/update_cli.rs`). Nothing here touches
//! the real `~/.forge-agent` or the network.

mod support;

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::json;

fn forge(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        // A known terminal so `doctor`'s terminal check has something to
        // assess; stdout stays a pipe (a warn, never a fail).
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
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

/// `~/.forge-agent` with owner-only permissions, as `doctor` wants it.
fn state_dir(home: &Path) -> PathBuf {
    let dir = home.join(".forge-agent");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    dir
}

fn tag_reply(tag: &str) -> (u16, String) {
    (200, json!({"tag_name": tag}).to_string())
}

#[tokio::test]
async fn config_check_accepts_a_valid_file() {
    let home = tempfile::tempdir().unwrap();
    let dir = state_dir(home.path());
    fs::write(
        dir.join("config.toml"),
        "mouse_capture = false\n[keys]\n\"tab.new\" = \"z\"\n",
    )
    .unwrap();

    let mut command = forge(home.path());
    command.arg("config").arg("check");
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    assert!(
        text(&done.stdout).contains("config ok"),
        "{}",
        text(&done.stdout)
    );
}

#[tokio::test]
async fn config_check_names_the_file_line_and_key() {
    let home = tempfile::tempdir().unwrap();
    let dir = state_dir(home.path());
    let path = dir.join("config.toml");
    fs::write(&path, "[keys]\n\"nope\" = \"z\"\n").unwrap();

    let mut command = forge(home.path());
    command.arg("config").arg("check");
    let done = output(command).await;
    assert!(!done.status.success());
    let err = text(&done.stderr);
    assert!(err.contains(&path.display().to_string()), "{err}");
    assert!(err.contains(":2:"), "{err}");
    assert!(err.contains("nope"), "{err}");
}

#[tokio::test]
async fn config_check_warns_on_unknown_keys_but_passes() {
    let home = tempfile::tempdir().unwrap();
    let dir = state_dir(home.path());
    // A future ticket's keys: unknown today, never an error.
    fs::write(
        dir.join("config.toml"),
        "frobnicate = 1\n[agents]\nclaude = \"claude\"\n",
    )
    .unwrap();

    let mut command = forge(home.path());
    command.arg("config").arg("check");
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    let out = text(&done.stdout);
    assert!(out.contains("warning"), "{out}");
    assert!(out.contains("frobnicate"), "{out}");
}

#[tokio::test]
async fn config_default_prints_a_complete_commented_default() {
    let home = tempfile::tempdir().unwrap();

    let mut command = forge(home.path());
    command.arg("config").arg("default");
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    let out = text(&done.stdout);
    for marker in ["[keys]", "prefix", "mouse_capture", "[agents]", "tab.new"] {
        assert!(out.contains(marker), "missing {marker}:\n{out}");
    }
    // Commented out, so redirecting it parses as defaults.
    for line in out.lines() {
        assert!(line.trim().starts_with('#'), "uncommented: {line:?}");
    }
}

#[tokio::test]
async fn config_reset_keys_backs_up_and_removes_only_keys() {
    let home = tempfile::tempdir().unwrap();
    let dir = state_dir(home.path());
    let before = "# mine\nmouse_capture = false\n[keys]\n\"tab.new\" = \"z\"\n[agents]\nclaude = \"claude\"\n";
    fs::write(dir.join("config.toml"), before).unwrap();

    let mut command = forge(home.path());
    command.arg("config").arg("reset-keys");
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));

    let backups: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("config.toml.") && name.ends_with(".bak"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(fs::read_to_string(&backups[0]).unwrap(), before);

    let after = fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(!after.contains("[keys]"), "{after}");
    assert!(!after.contains("tab.new"), "{after}");
    assert!(after.contains("mouse_capture"), "{after}");
    assert!(after.contains("[agents]"), "{after}");
}

#[tokio::test]
async fn completion_prints_for_bash_zsh_and_fish() {
    for shell in ["bash", "zsh", "fish"] {
        let home = tempfile::tempdir().unwrap();
        let mut command = forge(home.path());
        command.arg("completion").arg(shell);
        let done = output(command).await;
        assert!(done.status.success(), "{shell}: {}", text(&done.stderr));
        let out = text(&done.stdout);
        assert!(!out.trim().is_empty(), "{shell}: empty");
        assert!(out.contains("forge"), "{shell}:\n{out}");
    }
}

#[tokio::test]
async fn version_still_works() {
    let home = tempfile::tempdir().unwrap();
    let mut command = forge(home.path());
    command.arg("--version");
    let done = output(command).await;
    assert!(done.status.success(), "{}", text(&done.stderr));
    assert!(
        text(&done.stdout).contains(env!("CARGO_PKG_VERSION")),
        "{}",
        text(&done.stdout)
    );
}

#[tokio::test]
async fn doctor_passes_with_a_key_and_mocks_and_fails_on_a_bad_config() {
    let home = tempfile::tempdir().unwrap();
    state_dir(home.path());
    // Reachability: one cheap GET answered 200.
    let reach = support::serve(vec![(200, r#"{"data":[]}"#.into())]).await;
    let current = format!("v{}", env!("CARGO_PKG_VERSION"));
    let latest = support::serve(vec![tag_reply(&current)]).await;

    let mut command = forge(home.path());
    command
        .env("MODEL_API_KEY", "k")
        .env("FORGE_BASE_URL", &reach.url)
        .env("FORGE_UPDATE_URL", format!("{}/latest", latest.url))
        .arg("doctor");
    let done = output(command).await;
    let (out, err) = (text(&done.stdout), text(&done.stderr));
    assert!(done.status.success(), "{out}\n{err}");
    // Seven checks, one line each.
    for name in [
        "config:",
        "state-dir:",
        "server:",
        "credentials:",
        "reachability:",
        "terminal:",
        "version:",
    ] {
        assert!(out.contains(name), "missing {name}:\n{out}");
    }
    assert!(out.lines().count() >= 7, "{out}");
    assert!(out.contains("pass"), "{out}");

    // A broken config fails the run and names file, line and key.
    let dir = home.path().join(".forge-agent");
    let path = dir.join("config.toml");
    fs::write(&path, "[keys]\n\"nope\" = \"z\"\n").unwrap();
    let mut command = forge(home.path());
    command
        .env("MODEL_API_KEY", "k")
        .env("FORGE_BASE_URL", &reach.url)
        .env("FORGE_UPDATE_URL", format!("{}/latest", latest.url))
        .arg("doctor");
    let done = output(command).await;
    assert!(!done.status.success());
    let out = text(&done.stdout);
    assert!(out.contains("config: fail"), "{out}");
    assert!(out.contains(":2:"), "{out}");
    assert!(out.contains("nope"), "{out}");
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
async fn server_reload_config_applies_without_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };

    let (ok, _, _) = server(home.path(), &["start"]).await;
    assert!(ok);

    let dir = home.path().join(".forge-agent");
    fs::write(dir.join("config.toml"), "[keys]\n\"tab.new\" = \"z\"\n").unwrap();
    let (ok, out, _) = server(home.path(), &["reload-config"]).await;
    assert!(ok, "{out}");
    assert!(out.contains("reloaded"), "{out}");

    // A typo fails the reload and names file, line and key — while the
    // server keeps running.
    fs::write(dir.join("config.toml"), "[keys]\n\"nope\" = \"z\"\n").unwrap();
    let (ok, _, err) = server(home.path(), &["reload-config"]).await;
    assert!(!ok, "an invalid config reloaded");
    assert!(err.contains(":2:"), "{err}");
    assert!(err.contains("nope"), "{err}");

    let (ok, out, _) = server(home.path(), &["status"]).await;
    assert!(ok && out.contains("running"), "{out}");

    // Fix it: the same server picks the fix up, no restart involved.
    fs::write(dir.join("config.toml"), "[keys]\n\"tab.new\" = \"z\"\n").unwrap();
    let (ok, out, _) = server(home.path(), &["reload-config"]).await;
    assert!(ok, "{out}");
}
