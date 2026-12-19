use std::fs;
use std::path::Path;
use std::process::Command;

use forge::project_dir::{DIR, ensure, ignored, warning};

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    dir
}

fn make(dir: &Path, sub: &str) {
    fs::create_dir_all(dir.join(DIR).join(sub)).unwrap();
    fs::write(dir.join(DIR).join(sub).join("note.md"), "x").unwrap();
}

#[test]
fn ensure_writes_a_nested_gitignore_and_never_overwrites_it() {
    let dir = tempfile::tempdir().unwrap();
    ensure(dir.path()).unwrap();
    let file = dir.path().join(DIR).join(".gitignore");
    assert!(fs::read_to_string(&file).unwrap().contains("sessions/"));

    // The user edits it; a second call leaves their version alone.
    fs::write(&file, "mine\n").unwrap();
    ensure(dir.path()).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine\n");
}

#[test]
fn the_nested_file_commits_work_and_skills_and_keeps_sessions_out() {
    let dir = repo();
    ensure(dir.path()).unwrap();
    make(dir.path(), "work");
    make(dir.path(), "skills");
    make(dir.path(), "sessions");
    git(dir.path(), &["add", "-A"]);
    let staged = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["diff", "--cached", "--name-only"])
        .output()
        .unwrap();
    let staged = String::from_utf8(staged.stdout).unwrap();
    assert!(staged.contains(".forge-agent/work/note.md"), "{staged}");
    assert!(staged.contains(".forge-agent/skills/note.md"), "{staged}");
    assert!(!staged.contains("sessions"), "{staged}");
    assert_eq!(warning(dir.path()), None);
}

#[test]
fn a_parent_rule_that_hides_the_folder_gets_a_warning_naming_it() {
    let dir = repo();
    fs::write(dir.path().join(".gitignore"), ".forge-agent/\n").unwrap();
    ensure(dir.path()).unwrap();
    make(dir.path(), "work");
    // The nested file cannot undo a parent that ignores the directory itself.
    assert_eq!(ignored(dir.path()), vec!["work"]);
    let text = warning(dir.path()).unwrap();
    assert!(text.contains(".forge-agent/work"), "{text}");
    assert!(!text.contains("skills"), "{text}");
}

#[test]
fn no_warning_outside_a_repository_or_when_the_folders_are_absent() {
    let plain = tempfile::tempdir().unwrap();
    make(plain.path(), "work");
    assert_eq!(warning(plain.path()), None);

    let empty = repo();
    fs::write(empty.path().join(".gitignore"), ".forge-agent/\n").unwrap();
    assert_eq!(warning(empty.path()), None);
}
