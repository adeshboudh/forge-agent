//! NAIVE: these run the shell installer and a tar release, so they are Unix
//! only. install.ps1 and the zip release have no automated test yet; the Windows
//! installer is checked by hand (see HANDOFF.md).
#![cfg(unix)]

//! `forge update`, as the real binary: a mock release API says what is newest,
//! and a local folder stands in for the GitHub release the installer fetches.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::json;

/// The tests here take turns. Each copies a program and runs it, and a process
/// started by another test meanwhile holds that copy open for writing until its
/// own `exec`: "Text file busy".
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn tag_reply(tag: &str) -> (u16, String) {
    (200, json!({"tag_name": tag}).to_string())
}

fn target() -> String {
    let arch = std::env::consts::ARCH;
    let os = match std::env::consts::OS {
        "macos" => "apple-darwin",
        _ => "unknown-linux-gnu",
    };
    format!("{arch}-{os}")
}

fn run(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    assert!(output.status.code().is_some(), "killed by a signal");
    output
}

/// A release folder holding a stand-in `forge` that just says it is the new one.
fn release_folder(root: &Path, good_checksum: bool) -> PathBuf {
    let folder = root.join("release");
    fs::create_dir_all(&folder).unwrap();
    let staging = root.join("staging");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("forge"), "#!/bin/sh\necho updated-stub\n").unwrap();
    let archive = format!("forge-{}.tar.gz", target());
    let tar = Command::new("tar")
        .args(["-czf"])
        .arg(folder.join(&archive))
        .args(["-C"])
        .arg(&staging)
        .arg("forge")
        .status()
        .unwrap();
    assert!(tar.success());
    let sum = if good_checksum {
        // Linux has sha256sum; macOS has shasum.
        let out = Command::new("sha256sum")
            .arg(folder.join(&archive))
            .output()
            .or_else(|_| {
                Command::new("shasum")
                    .args(["-a", "256"])
                    .arg(folder.join(&archive))
                    .output()
            })
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    } else {
        "0000 x\n".into()
    };
    fs::write(folder.join(format!("{archive}.sha256")), sum).unwrap();
    folder
}

/// A copy of forge somewhere an installer would have put it.
fn installed_copy(root: &Path, under: &str) -> PathBuf {
    let dir = root.join(under);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("forge");
    fs::copy(env!("CARGO_BIN_EXE_forge"), &path).unwrap();
    path
}

fn update(binary: &Path, home: &Path, api: &str, release: Option<&Path>) -> Command {
    let mut command = Command::new(binary);
    command
        .env_clear()
        // The installer needs sh, tar and curl.
        .env("PATH", std::env::var("PATH").unwrap())
        .env("HOME", home)
        // The installer looks for a musl loader file; `home` has none, so the
        // glibc build is chosen whatever libc this machine has.
        .env("FORGE_LOADER_DIR", home)
        .env("FORGE_SECRET_STORE", "file")
        .env("FORGE_UPDATE_URL", api)
        .current_dir(home)
        .arg("update");
    if let Some(release) = release {
        command.env("FORGE_RELEASE_URL", format!("file://{}", release.display()));
    }
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test]
async fn a_newer_release_replaces_the_binary_that_was_run() {
    let _turn = TURN.lock().await;
    let root = tempfile::tempdir().unwrap();
    let binary = installed_copy(root.path(), "bin");
    let release = release_folder(root.path(), true);
    let mock = support::serve(vec![tag_reply("v99.0.0")]).await;

    let mut command = update(
        &binary,
        root.path(),
        &format!("{}/latest", mock.url),
        Some(&release),
    );
    let done = tokio::task::spawn_blocking(move || run(&mut command))
        .await
        .unwrap();
    let (stdout, stderr) = (text(&done.stdout), text(&done.stderr));
    assert!(done.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("-> v99.0.0"), "{stdout}");

    // The file at the same path is now the new release.
    let after = run(&mut Command::new(&binary));
    assert_eq!(text(&after.stdout).trim(), "updated-stub");
    // The lookup said who is asking and nothing else.
    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].head.contains("user-agent: forge-agent"),
        "{}",
        seen[0].head
    );
}

#[tokio::test]
async fn when_already_current_nothing_is_downloaded_or_changed() {
    let _turn = TURN.lock().await;
    let root = tempfile::tempdir().unwrap();
    let binary = installed_copy(root.path(), "bin");
    let before = fs::read(&binary).unwrap();
    let release = release_folder(root.path(), true);
    let current = format!("v{}", env!("CARGO_PKG_VERSION"));
    let mock = support::serve(vec![tag_reply(&current)]).await;

    let mut command = update(
        &binary,
        root.path(),
        &format!("{}/latest", mock.url),
        Some(&release),
    );
    let done = tokio::task::spawn_blocking(move || run(&mut command))
        .await
        .unwrap();
    assert!(done.status.success(), "{}", text(&done.stderr));
    assert!(
        text(&done.stdout).contains("up to date"),
        "{}",
        text(&done.stdout)
    );
    assert_eq!(fs::read(&binary).unwrap(), before);
}

#[tokio::test]
async fn a_failed_check_or_a_bad_download_leaves_the_installed_binary_alone() {
    let _turn = TURN.lock().await;
    let root = tempfile::tempdir().unwrap();
    let binary = installed_copy(root.path(), "bin");
    let before = fs::read(&binary).unwrap();

    // The release server is down.
    let down = support::serve(vec![(500, "oops".into())]).await;
    let mut command = update(&binary, root.path(), &format!("{}/latest", down.url), None);
    let done = tokio::task::spawn_blocking(move || run(&mut command))
        .await
        .unwrap();
    assert!(!done.status.success());
    assert!(
        text(&done.stderr).contains("could not check for updates"),
        "{}",
        text(&done.stderr)
    );

    // The tarball does not match its checksum.
    let bad = release_folder(&root.path().join("bad"), false);
    let mock = support::serve(vec![tag_reply("v99.0.0")]).await;
    let mut command = update(
        &binary,
        root.path(),
        &format!("{}/latest", mock.url),
        Some(&bad),
    );
    let done = tokio::task::spawn_blocking(move || run(&mut command))
        .await
        .unwrap();
    assert!(!done.status.success());
    assert!(
        text(&done.stderr).contains("checksum mismatch"),
        "{}",
        text(&done.stderr)
    );
    assert!(
        text(&done.stderr).contains("not changed"),
        "{}",
        text(&done.stderr)
    );

    assert_eq!(fs::read(&binary).unwrap(), before, "the binary was touched");
}

#[tokio::test]
async fn a_cargo_install_or_a_development_build_is_not_overwritten() {
    let _turn = TURN.lock().await;
    let root = tempfile::tempdir().unwrap();
    // Nothing is listening: refusing must come before any lookup.
    let nowhere = "http://127.0.0.1:1/latest";

    let cargo = installed_copy(root.path(), ".cargo/bin");
    let done = run(&mut update(&cargo, root.path(), nowhere, None));
    assert_eq!(done.status.code(), Some(2));
    assert!(
        text(&done.stderr).contains("cargo install"),
        "{}",
        text(&done.stderr)
    );

    let dev = installed_copy(root.path(), "work/target/debug");
    let done = run(&mut update(&dev, root.path(), nowhere, None));
    assert_eq!(done.status.code(), Some(2));
    assert!(
        text(&done.stderr).contains("development build"),
        "{}",
        text(&done.stderr)
    );
}
