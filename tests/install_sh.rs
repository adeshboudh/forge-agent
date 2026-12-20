//! `scripts/install.sh`: which build it asks for. The download is a folder on
//! disk (`FORGE_RELEASE_URL=file://...`), so the archive name it fetches is
//! the thing observed: only the build for this machine's libc is in the folder.
#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn arch() -> &'static str {
    std::env::consts::ARCH
}

/// A release folder with exactly one archive, for `target`.
fn release(root: &Path, target: &str) -> PathBuf {
    let folder = root.join("release");
    let staging = root.join("staging");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("forge"), format!("#!/bin/sh\necho {target}\n")).unwrap();
    let archive = format!("forge-{target}.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-czf")
            .arg(folder.join(&archive))
            .arg("-C")
            .arg(&staging)
            .arg("forge")
            .status()
            .unwrap()
            .success()
    );
    let sum = Command::new("sha256sum").arg(folder.join(&archive)).output().unwrap();
    fs::write(folder.join(format!("{archive}.sha256")), sum.stdout).unwrap();
    folder
}

/// A directory to put first on PATH holding a stand-in `ldd` that prints `says`.
fn fake_ldd(root: &Path, says: &str) -> PathBuf {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let ldd = bin.join("ldd");
    fs::write(&ldd, format!("#!/bin/sh\necho '{says}' >&2\nexit 1\n")).unwrap();
    fs::set_permissions(&ldd, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn install(root: &Path, release: &Path, path_first: &Path, extra: &[(&str, &str)]) -> Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh");
    let mut command = Command::new("sh");
    command
        .arg(script)
        .env_clear()
        .env("HOME", root)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", path_first.display()),
        )
        .env("FORGE_INSTALL_DIR", root.join("out"))
        // The installer also looks for a musl loader file. Point it at a folder
        // with none, so the result does not depend on the machine running the test.
        .env("FORGE_LOADER_DIR", root)
        .env("FORGE_RELEASE_URL", format!("file://{}", release.display()));
    for (k, v) in extra {
        command.env(k, v);
    }
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_glibc_machine_gets_the_gnu_build() {
    let root = tempfile::tempdir().unwrap();
    let target = format!("{}-unknown-linux-gnu", arch());
    let rel = release(root.path(), &target);
    let bin = fake_ldd(root.path(), "ldd (Ubuntu GLIBC 2.35-0ubuntu3) 2.35");
    let out = install(root.path(), &rel, &bin, &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains(&target), "{}", text(&out.stdout));
}

#[test]
fn a_loader_file_alone_is_enough_to_be_called_musl() {
    // `ldd` says glibc, but the musl loader exists: the fallback in install.sh.
    let root = tempfile::tempdir().unwrap();
    let loaders = root.path().join("lib");
    fs::create_dir_all(&loaders).unwrap();
    fs::write(loaders.join("ld-musl-x86_64.so.1"), "").unwrap();
    let target = format!("{}-unknown-linux-musl", arch());
    let rel = release(root.path(), &target);
    let bin = fake_ldd(root.path(), "ldd (Ubuntu GLIBC 2.35-0ubuntu3) 2.35");
    let out = install(
        root.path(),
        &rel,
        &bin,
        &[("FORGE_LOADER_DIR", loaders.to_str().unwrap())],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains(&target), "{}", text(&out.stdout));
}

#[test]
fn a_musl_machine_gets_the_musl_build() {
    let root = tempfile::tempdir().unwrap();
    let target = format!("{}-unknown-linux-musl", arch());
    let rel = release(root.path(), &target);
    let bin = fake_ldd(root.path(), "musl libc (x86_64)\nVersion 1.2.4");
    let out = install(root.path(), &rel, &bin, &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains(&format!("forge-{target}.tar.gz")), "{}", text(&out.stdout));
    let ran = Command::new(root.path().join("out/forge")).output().unwrap();
    assert_eq!(text(&ran.stdout).trim(), target);
}

#[test]
fn a_musl_machine_with_only_the_gnu_build_published_fails_before_installing() {
    let root = tempfile::tempdir().unwrap();
    let rel = release(root.path(), &format!("{}-unknown-linux-gnu", arch()));
    let bin = fake_ldd(root.path(), "musl libc");
    let out = install(root.path(), &rel, &bin, &[]);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("is there a release for"), "{}", text(&out.stderr));
    assert!(!root.path().join("out/forge").exists());
}

#[test]
fn forge_target_picks_the_build_whatever_was_detected() {
    let root = tempfile::tempdir().unwrap();
    let rel = release(root.path(), "x86_64-unknown-linux-musl");
    let bin = fake_ldd(root.path(), "ldd (GNU libc) 2.35");
    let out = install(root.path(), &rel, &bin, &[("FORGE_TARGET", "x86_64-unknown-linux-musl")]);
    assert!(out.status.success(), "{}", text(&out.stderr));
}
