use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use forge::security::paths::{is_inside, resolve_in_workspace};
use tempfile::TempDir;

/// `<tmp>/workspace`, `<tmp>/outside` and the prefix twin `<tmp>/workspace-evil`.
fn fixture() -> (TempDir, PathBuf, PathBuf) {
    let base = tempfile::tempdir().unwrap();
    let real = base.path().canonicalize().unwrap();
    let (root, outside, evil) = (
        real.join("workspace"),
        real.join("outside"),
        real.join("workspace-evil"),
    );
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&evil).unwrap();
    fs::write(root.join("src/app.ts"), "inside\n").unwrap();
    fs::write(outside.join("secrets.txt"), "stolen\n").unwrap();
    fs::write(evil.join("loot.txt"), "loot\n").unwrap();
    (base, root, outside)
}

#[track_caller]
fn assert_rejected(input: &str, root: &Path, needle: &str) {
    match resolve_in_workspace(input, root) {
        Err(reason) => assert!(reason.contains(needle), "unexpected reason: {reason}"),
        Ok(found) => panic!("{input:?} was accepted as {:?}", found.absolute),
    }
}

#[test]
fn accepts_paths_inside_the_workspace() {
    let (_tmp, root, _) = fixture();
    let found = resolve_in_workspace("src/app.ts", &root).unwrap();
    assert_eq!(found.relative, Path::new("src/app.ts"));
}

#[test]
fn accepts_the_workspace_root_itself() {
    let (_tmp, root, _) = fixture();
    assert_eq!(
        resolve_in_workspace(".", &root).unwrap().relative,
        Path::new(".")
    );
}

#[test]
fn rejects_traversal_and_outside_paths() {
    let (_tmp, root, _) = fixture();
    let evil = format!("{}-evil/loot.txt", root.display());
    for input in [
        "../outside/secrets.txt",
        "src/../../outside/secrets.txt",
        "/etc/passwd",
        evil.as_str(),
    ] {
        assert_rejected(input, &root, "escapes the workspace");
    }
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_that_point_outside() {
    let (_tmp, root, outside) = fixture();
    symlink(&outside, root.join("escape-hatch")).unwrap();
    symlink(outside.join("secrets.txt"), root.join("passwd-link")).unwrap();

    assert_rejected("escape-hatch/secrets.txt", &root, "escapes the workspace");
    assert_rejected("passwd-link", &root, "escapes the workspace");
    // Not created yet, but the parent already leads outside.
    assert_rejected("escape-hatch/planted.txt", &root, "escapes the workspace");
}

#[cfg(unix)]
#[test]
fn rejects_dangling_symlink_pointing_outside() {
    let (_tmp, root, outside) = fixture();
    symlink(outside.join("planted.txt"), root.join("absolute")).unwrap();
    symlink("../outside/planted.txt", root.join("relative")).unwrap();
    symlink("absolute", root.join("chain")).unwrap();

    for input in ["absolute", "relative", "chain"] {
        assert_rejected(input, &root, "escapes the workspace");
    }
}

#[cfg(unix)]
#[test]
fn rejects_symlink_loop() {
    let (_tmp, root, _) = fixture();
    symlink("b", root.join("a")).unwrap();
    symlink("a", root.join("b")).unwrap();
    assert_rejected("a", &root, "too many symbolic links");
}

#[cfg(unix)]
#[test]
fn allows_a_symlink_that_stays_inside() {
    let (_tmp, root, _) = fixture();
    symlink(root.join("src/app.ts"), root.join("app-link")).unwrap();
    let found = resolve_in_workspace("app-link", &root).unwrap();
    assert_eq!(found.relative, Path::new("src/app.ts"));
}

#[test]
fn allows_paths_that_do_not_exist_yet() {
    let (_tmp, root, _) = fixture();
    assert!(resolve_in_workspace("src/new/file.ts", &root).is_ok());
}

#[test]
fn rejects_null_bytes_and_empty_paths() {
    let (_tmp, root, _) = fixture();
    assert_rejected("safe.txt\0../../etc/passwd", &root, "null byte");
    assert_rejected("", &root, "empty");
}

#[test]
fn is_inside_compares_components_not_prefixes() {
    let inside = |target: &str| is_inside(Path::new("/repo"), Path::new(target));
    assert!(inside("/repo"));
    assert!(inside("/repo/src/a.ts"));
    // A file whose name merely starts with dots is inside.
    assert!(inside("/repo/..notes"));
    assert!(!inside("/repo-evil/loot"));
    assert!(!inside("/repository"));
    assert!(!inside("/etc/passwd"));
    assert!(!inside("/"));
}

#[test]
fn rejects_secret_files_by_name() {
    let (_tmp, root, _) = fixture();
    for input in [
        ".env",
        "src/.ENV.local",
        "prod.env",
        "server.pem",
        "tls.key",
        "id_ed25519",
        ".netrc",
        "credentials.json",
        ".ssh/config",
        ".aws/anything",
    ] {
        assert_rejected(input, &root, "secrets file");
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_cannot_disguise_a_secret_either_way() {
    let (_tmp, root, _) = fixture();
    fs::write(root.join(".env"), "KEY=1\n").unwrap();
    fs::write(root.join("plain.txt"), "KEY=2\n").unwrap();
    symlink(".env", root.join("notes.txt")).unwrap();
    symlink("plain.txt", root.join(".env.local")).unwrap();

    assert_rejected("notes.txt", &root, "secrets file");
    assert_rejected(".env.local", &root, "secrets file");
}

#[test]
fn allows_templates_and_lookalikes() {
    let (_tmp, root, _) = fixture();
    for input in [
        ".env.example",
        ".env.sample",
        "src/env.rs",
        "monkey.txt",
        "id_rsa.pub",
    ] {
        assert!(resolve_in_workspace(input, &root).is_ok(), "{input}");
    }
}
