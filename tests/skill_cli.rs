//! `forge skill install`: find skill folders in a repository or folder, show
//! them, ask, copy to `.agents/skills`. The library takes the input, output and
//! allowed URL schemes, so tests clone local repositories; the last test runs the
//! real binary.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use forge::skill_cli::{self, Install};

fn skill_at(dir: &Path, desc: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("SKILL.md"), format!("---\ndescription: {desc}\n---\nbody\n")).unwrap();
}

/// `skills/<name>/SKILL.md` for each name, under `<dir>/<repo>`.
fn source(dir: &Path, repo: &str, names: &[&str]) -> PathBuf {
    let root = dir.join(repo);
    fs::create_dir_all(&root).unwrap();
    for n in names {
        skill_at(&root.join("skills").join(n), &format!("does {n}"));
    }
    root
}

fn git(dir: &Path, args: &[&str]) {
    assert!(std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
}

fn repo(dir: &Path, name: &str, names: &[&str]) -> String {
    let root = source(dir, name, names);
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "x"]);
    format!("file://{}", root.display())
}

struct Run {
    code: u8,
    out: String,
    err: String,
}

#[derive(Default)]
struct Args<'a> {
    skills: Vec<&'a str>,
    path: Option<&'a str>,
    name: Option<&'a str>,
    list: bool,
    global: bool,
    yes: bool,
    tty: bool,
    typed: &'a str,
}

fn run(home: &Path, cwd: &Path, target: &str, a: Args) -> Run {
    let skills: Vec<String> = a.skills.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = skill_cli::install(
        &Install {
            home,
            cwd,
            target,
            skills: &skills,
            path: a.path,
            name: a.name,
            list: a.list,
            global: a.global,
            yes: a.yes,
            interactive: a.tty,
            protocols: &["file"],
        },
        &mut Cursor::new(a.typed.as_bytes().to_vec()),
        &mut out,
        &mut err,
        &AtomicBool::new(false),
    );
    Run { code, out: String::from_utf8(out).unwrap(), err: String::from_utf8(err).unwrap() }
}

fn installed(base: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(base.join(".agents/skills"))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn scratch(home: &Path) -> usize {
    fs::read_dir(home.join(".forge-agent/tmp")).map_or(0, |d| d.count())
}

fn dirs() -> (tempfile::TempDir, tempfile::TempDir) {
    (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
}

// ---- finding skills ----

#[test]
fn skills_are_found_at_the_root_under_skills_and_in_groups_and_links_are_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("pack");
    skill_at(&root, "the root one");
    skill_at(&root.join("skills/alpha"), "a");
    skill_at(&root.join("skills/.curated/beta"), "b");
    skill_at(&root.join(".claude/skills/gamma"), "c");
    // Same name twice: the first one wins.
    skill_at(&root.join(".agents/skills/alpha"), "later");
    // Not a usable name.
    skill_at(&root.join("skills/Bad Name"), "x");
    // A folder with no SKILL.md and no skill below it.
    fs::create_dir_all(root.join("skills/empty")).unwrap();
    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside");
        skill_at(&outside, "outside");
        std::os::unix::fs::symlink(&outside, root.join("skills/linked")).unwrap();
    }
    let (found, refused) = skill_cli::find(&root, "pack", false);
    let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
    // Sorted by folder name inside `skills/`, and `.curated` sorts before `alpha`.
    assert_eq!(names, ["pack", "beta", "alpha", "gamma"]);
    assert_eq!(found[2].description, "a");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("Bad Name"));
}

#[test]
fn list_shows_what_a_source_holds_and_installs_nothing_and_needs_no_terminal() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["alpha", "beta"]);
    let r = run(home.path(), cwd.path(), &src.display().to_string(), Args { list: true, ..Default::default() });
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.out.contains("2 skills") && r.out.contains("alpha") && r.out.contains("does beta"), "{}", r.out);
    assert!(installed(cwd.path()).is_empty() && installed(home.path()).is_empty());
}

#[test]
fn a_source_with_no_skill_is_refused() {
    let (home, cwd) = dirs();
    fs::create_dir_all(cwd.path().join("bare")).unwrap();
    let r = run(home.path(), cwd.path(), "bare", Args { yes: true, ..Default::default() });
    assert_eq!(r.code, 1);
    assert!(r.err.contains("no skills in it"), "{}", r.err);
}

// ---- choosing ----

#[test]
fn one_skill_needs_no_name_and_several_need_one() {
    let (home, cwd) = dirs();
    let one = source(cwd.path(), "one", &["alpha"]);
    let r = run(home.path(), cwd.path(), &one.display().to_string(), Args { yes: true, ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert_eq!(installed(cwd.path()), ["alpha"]);

    let many = source(cwd.path(), "many", &["x1", "x2"]);
    let t = many.display().to_string();
    let r = run(home.path(), cwd.path(), &t, Args { yes: true, ..Default::default() });
    assert_eq!(r.code, 2);
    assert!(r.err.contains("-s NAME") && r.out.contains("x1") && r.out.contains("x2"), "{}{}", r.out, r.err);
    assert_eq!(installed(cwd.path()), ["alpha"], "nothing was added");

    let r = run(home.path(), cwd.path(), &t, Args { yes: true, skills: vec!["x2"], ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert_eq!(installed(cwd.path()), ["alpha", "x2"]);

    let r = run(home.path(), cwd.path(), &t, Args { yes: true, skills: vec!["nope"], ..Default::default() });
    assert_eq!(r.code, 2);
    assert!(r.err.contains("no skill named nope") && r.err.contains("x1"), "{}", r.err);
}

#[test]
fn a_star_installs_all_and_a_repeated_name_installs_once() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["a1", "a2", "a3"]);
    let t = src.display().to_string();
    let r = run(home.path(), cwd.path(), &t, Args { yes: true, skills: vec!["a1", "a1", "a3"], ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert_eq!(installed(cwd.path()), ["a1", "a3"]);
    let (home2, cwd2) = dirs();
    let r = run(home2.path(), cwd2.path(), &t, Args { yes: true, skills: vec!["*"], ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert_eq!(installed(cwd2.path()), ["a1", "a2", "a3"]);
}

#[test]
fn path_narrows_the_search_and_as_renames_exactly_one() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["top"]);
    skill_at(&src.join("tools/inner/deep"), "d");
    let t = src.display().to_string();
    let r = run(home.path(), cwd.path(), &t, Args { list: true, path: Some("tools/inner"), ..Default::default() });
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.out.contains("1 skill:") && r.out.contains("deep"), "{}", r.out);
    assert!(!r.out.contains("top"));
    // The folder itself is the skill when it has a SKILL.md.
    let r = run(home.path(), cwd.path(), &t, Args { yes: true, path: Some("tools/inner/deep"), name: Some("renamed"), ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert_eq!(installed(cwd.path()), ["renamed"]);
    // Out of the repository is refused.
    let r = run(home.path(), cwd.path(), &t, Args { yes: true, path: Some("../"), ..Default::default() });
    assert_eq!(r.code, 1);
    // --as with several is refused.
    let many = source(cwd.path(), "many", &["m1", "m2"]);
    let r = run(home.path(), cwd.path(), &many.display().to_string(), Args { yes: true, skills: vec!["*"], name: Some("z"), ..Default::default() });
    assert_eq!(r.code, 2);
    assert!(r.err.contains("exactly one"), "{}", r.err);
    let r = run(home.path(), cwd.path(), &t, Args { yes: true, name: Some("Bad Name"), ..Default::default() });
    assert_eq!(r.code, 2);
}

// ---- asking ----

#[test]
fn only_a_yes_installs() {
    for (typed, installs) in [("y\n", true), ("Y\n", true), ("yes\n", true), ("n\n", false), ("\n", false), ("", false), ("yep\n", false)] {
        let (home, cwd) = dirs();
        let src = source(cwd.path(), "pack", &["alpha"]);
        let r = run(home.path(), cwd.path(), &src.display().to_string(), Args { tty: true, typed, ..Default::default() });
        assert!(r.out.contains("[y/N]"), "{}", r.out);
        assert_eq!(r.code == 0, installs, "{typed:?}: {}{}", r.out, r.err);
        assert_eq!(installed(cwd.path()).len(), usize::from(installs), "{typed:?}");
    }
}

#[test]
fn with_no_terminal_and_no_yes_it_refuses_before_it_clones() {
    let (home, cwd) = dirs();
    let url = repo(cwd.path(), "r", &["alpha"]);
    let r = run(home.path(), cwd.path(), &url, Args::default());
    assert_eq!(r.code, 2);
    assert!(r.err.contains("--yes") && !r.out.contains("Cloning"), "{}{}", r.out, r.err);
    assert!(installed(cwd.path()).is_empty());
}

#[test]
fn the_question_comes_after_what_is_shown_and_names_the_repository_and_commit() {
    let (home, cwd) = dirs();
    let url = repo(cwd.path(), "r", &["alpha"]);
    let r = run(home.path(), cwd.path(), &url, Args { tty: true, typed: "n\n", ..Default::default() });
    let (shown, ask) = (r.out.find("Commit").unwrap(), r.out.find("[y/N]").unwrap());
    assert!(shown < ask && r.out.contains("From") && r.out.contains("instructions your model will follow"), "{}", r.out);
    assert!(installed(cwd.path()).is_empty());
    assert_eq!(scratch(home.path()), 0, "the clone is deleted");
}

// ---- the copy ----

#[test]
fn a_clone_is_copied_without_git_and_the_clone_is_deleted() {
    let (home, cwd) = dirs();
    let url = repo(cwd.path(), "r", &["alpha"]);
    let r = run(home.path(), cwd.path(), &url, Args { yes: true, ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    let base = cwd.path().join(".agents/skills/alpha");
    assert!(base.join("SKILL.md").is_file() && !base.join(".git").exists());
    assert_eq!(scratch(home.path()), 0);
    // `discover` finds what was installed.
    let found = forge::skills::discover(cwd.path(), Some(home.path()));
    assert!(found.iter().any(|s| s.name == "alpha" && s.description == "does alpha"), "{found:?}");
}

#[test]
fn global_goes_to_the_home_folder() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["alpha"]);
    let r = run(home.path(), cwd.path(), &src.display().to_string(), Args { yes: true, global: true, ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert_eq!(installed(home.path()), ["alpha"]);
    assert!(installed(cwd.path()).is_empty());
}

#[test]
fn files_beside_the_skill_come_along_and_links_and_secrets_do_not() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["alpha"]);
    let a = src.join("skills/alpha");
    fs::create_dir_all(a.join("scripts")).unwrap();
    fs::write(a.join("scripts/run.sh"), "echo hi").unwrap();
    fs::write(a.join(".npmrc"), "token").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/passwd", a.join("passwd")).unwrap();
    let r = run(home.path(), cwd.path(), &src.display().to_string(), Args { yes: true, ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    let to = cwd.path().join(".agents/skills/alpha");
    assert!(to.join("scripts/run.sh").is_file());
    assert!(!to.join(".npmrc").exists() && !to.join("passwd").exists());
    assert!(r.out.contains("left out") && r.out.contains("besides SKILL.md"), "{}", r.out);
}

#[test]
fn an_installed_name_is_never_overwritten_and_nothing_is_half_done() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["alpha", "beta"]);
    let mine = cwd.path().join(".agents/skills/beta");
    skill_at(&mine, "mine");
    let r = run(home.path(), cwd.path(), &src.display().to_string(), Args { yes: true, skills: vec!["*"], ..Default::default() });
    assert_eq!(r.code, 1);
    assert!(r.err.contains("\"beta\" is already installed"), "{}", r.err);
    assert_eq!(installed(cwd.path()), ["beta"], "alpha was not added either");
    assert!(fs::read_to_string(mine.join("SKILL.md")).unwrap().contains("mine"));
}

#[test]
fn too_many_files_is_refused_and_leaves_nothing() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["alpha"]);
    for i in 0..201 {
        fs::write(src.join(format!("skills/alpha/f{i}")), "x").unwrap();
    }
    let r = run(home.path(), cwd.path(), &src.display().to_string(), Args { yes: true, ..Default::default() });
    assert_eq!(r.code, 1);
    assert!(r.err.contains("too many files"), "{}", r.err);
    assert!(installed(cwd.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn text_from_the_repository_cannot_send_escape_codes_to_the_terminal() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["alpha"]);
    skill_at(&src.join("skills/beta"), "\u{1b}[2Jwipe");
    std::os::unix::fs::symlink("/etc/passwd", src.join("skills/alpha/\u{1b}[2Jevil")).unwrap();
    let r = run(home.path(), cwd.path(), &src.display().to_string(), Args { yes: true, skills: vec!["*"], ..Default::default() });
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert!(!r.out.contains('\u{1b}') && !r.err.contains('\u{1b}'), "{:?}", r.out);
}

// ---- the real binary ----

fn forge(home: &Path, cwd: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_forge"))
        .args(args)
        .env("HOME", home)
        .env_remove("USERPROFILE")
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn the_binary_lists_refuses_without_a_terminal_and_installs_with_yes() {
    let (home, cwd) = dirs();
    let src = source(cwd.path(), "pack", &["alpha", "beta"]);
    let t = src.display().to_string();
    let list = forge(home.path(), cwd.path(), &["skill", "install", &t, "--list"]);
    assert_eq!(list.status.code(), Some(0), "{}", String::from_utf8_lossy(&list.stderr));
    assert!(String::from_utf8_lossy(&list.stdout).contains("alpha"));
    let no = forge(home.path(), cwd.path(), &["skill", "install", &t, "-s", "beta"]);
    assert_eq!(no.status.code(), Some(2));
    assert!(installed(cwd.path()).is_empty());
    let yes = forge(home.path(), cwd.path(), &["skill", "install", &t, "-s", "beta", "--yes"]);
    assert_eq!(yes.status.code(), Some(0), "{}", String::from_utf8_lossy(&yes.stderr));
    assert_eq!(installed(cwd.path()), ["beta"]);
    let dash = forge(home.path(), cwd.path(), &["skill", "install", "--yes", "--", "-x/y"]);
    assert_eq!(dash.status.code(), Some(2));
}
