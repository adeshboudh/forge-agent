//! `forge plugin install`: the same look-first-then-copy as the `/plugins` screen,
//! for a person at a shell or a script. The library does the work (the tests
//! inject the input, the output and the allowed URL schemes); one test at the
//! end runs the real binary.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use forge::plugin_cli::{self, Install, Resolved};

fn skill(root: &Path, name: &str) {
    let d = root.join("skills").join(name);
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("SKILL.md"), "---\ndescription: d\n---\nbody\n").unwrap();
}

fn folder(dir: &Path, name: &str, skills: &[&str]) -> PathBuf {
    let root = dir.join(name);
    for s in skills {
        skill(&root, s);
    }
    fs::write(root.join("plugin.json"), r#"{"description":"Acme tools","version":"2.0"}"#).unwrap();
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

fn repo(dir: &Path, name: &str, skills: &[&str]) -> String {
    let root = folder(dir, name, skills);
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

fn run(home: &Path, cwd: &Path, target: &str, name: Option<&str>, yes: bool, tty: bool, typed: &str) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = plugin_cli::install(
        &Install { home, cwd, target, name, yes, interactive: tty, protocols: &["file"] },
        &mut Cursor::new(typed.as_bytes().to_vec()),
        &mut out,
        &mut err,
        &AtomicBool::new(false),
    );
    Run { code, out: String::from_utf8(out).unwrap(), err: String::from_utf8(err).unwrap() }
}

fn plugins_in(home: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(home.join(forge::plugins::DIR))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn scratch(home: &Path) -> usize {
    fs::read_dir(home.join(".forge-agent/tmp")).map_or(0, |d| d.count())
}

// ---- what the target means ----

#[test]
fn a_target_is_a_url_a_folder_here_or_a_github_owner_and_repo() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    fs::create_dir_all(cwd.path().join("mine/plugin")).unwrap();
    let r = |t: &str| plugin_cli::resolve(t, cwd.path(), home.path());
    assert_eq!(r("https://github.com/o/r").unwrap(), Resolved::Url("https://github.com/o/r".into()));
    assert_eq!(
        r("adeshboudh/workflow").unwrap(),
        Resolved::Url("https://github.com/adeshboudh/workflow.git".into())
    );
    // A folder that exists wins over the GitHub reading of the same words.
    assert_eq!(r("mine/plugin").unwrap(), Resolved::Folder(cwd.path().join("mine/plugin")));
    assert_eq!(r("./mine/plugin").unwrap(), Resolved::Folder(cwd.path().join("./mine/plugin")));
    assert_eq!(r("~/x").unwrap(), Resolved::Folder(home.path().join("x")));
}

#[test]
fn words_that_are_not_a_target_are_refused_before_anything_runs() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    for bad in [
        "",
        "workflow",
        "../nope",
        "a/b/c",
        "-x/y",
        "o/-r",
        "o/r ",
        "o/r;rm",
        "ssh://git@github.com/o/r",
        "git@github.com:o/r.git",
        "o/..",
        "./missing",
    ] {
        let got = plugin_cli::resolve(bad, cwd.path(), home.path());
        // ssh:// and git@ reach `fetch`, which refuses them; the rest stop here.
        let ok_to_pass_on = bad.starts_with("ssh://");
        assert!(got.is_err() || ok_to_pass_on, "{bad:?} gave {got:?}");
    }
}

// ---- install ----

#[test]
fn with_yes_a_folder_is_looked_at_printed_and_installed() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let src = folder(cwd.path(), "acme", &["go", "stop"]);
    let r = run(home.path(), cwd.path(), &src.display().to_string(), None, true, false, "");
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    for want in ["acme", "acme:go", "acme:stop", "2 skills", "Installed acme"] {
        assert!(r.out.contains(want), "{want}: {}", r.out);
    }
    // What was shown is printed before it is done, so a log has both.
    assert!(r.out.find("acme:go").unwrap() < r.out.find("Installed acme").unwrap());
    assert_eq!(plugins_in(home.path()), ["acme"]);
}

#[test]
fn without_yes_a_person_at_a_terminal_is_asked_and_only_y_or_yes_installs() {
    for (typed, installs) in [("y\n", true), ("Y\n", true), ("yes\n", true), ("n\n", false), ("\n", false), ("", false), ("yep\n", false)] {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let src = folder(cwd.path(), "acme", &["go"]);
        let r = run(home.path(), cwd.path(), &src.display().to_string(), None, false, true, typed);
        assert!(r.out.contains("Install acme? [y/N]"), "{typed:?}: {}", r.out);
        assert_eq!(plugins_in(home.path()), if installs { vec!["acme"] } else { vec![] }, "{typed:?}");
        assert_eq!(r.code, if installs { 0 } else { 1 }, "{typed:?}");
        if !installs {
            assert!(r.out.contains("Nothing was installed"), "{typed:?}: {}", r.out);
        }
    }
}

#[test]
fn with_no_terminal_and_no_yes_it_refuses_before_it_downloads_anything() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let url = repo(remote.path(), "acme", &["go"]);
    let r = run(home.path(), cwd.path(), &url, None, false, false, "y\n");
    assert_eq!(r.code, 2, "{}{}", r.out, r.err);
    assert!(r.err.contains("--yes"), "{}", r.err);
    assert_eq!(scratch(home.path()), 0, "nothing was cloned");
    assert!(plugins_in(home.path()).is_empty(), "a typed y with no terminal is not an answer");
}

#[test]
fn a_git_address_is_cloned_shown_with_its_commit_and_the_clone_is_deleted() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let url = repo(remote.path(), "acme", &["go"]);
    let r = run(home.path(), cwd.path(), &url, None, true, false, "");
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert!(r.out.contains(&url), "{}", r.out);
    assert!(r.out.contains("Commit   "), "{}", r.out);
    assert_eq!(plugins_in(home.path()), ["acme"]);
    assert_eq!(scratch(home.path()), 0);
    assert!(!home.path().join(forge::plugins::DIR).join("acme/.git").exists());
}

#[test]
fn as_names_the_plugin_and_a_declined_clone_is_deleted_too() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let url = repo(remote.path(), "acme", &["go"]);
    let r = run(home.path(), cwd.path(), &url, Some("tools"), false, true, "n\n");
    assert_eq!(r.code, 1);
    assert!(r.out.contains("Install tools?"), "{}", r.out);
    assert_eq!(scratch(home.path()), 0, "declining leaves nothing behind");
    let r = run(home.path(), cwd.path(), &url, Some("tools"), true, false, "");
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert_eq!(plugins_in(home.path()), ["tools"]);
}

#[test]
fn what_will_not_load_and_what_is_left_out_are_said_before_the_question() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let src = folder(cwd.path(), "acme", &["go"]);
    fs::create_dir_all(src.join("hooks")).unwrap();
    fs::write(src.join(".npmrc"), "x").unwrap();
    let r = run(home.path(), cwd.path(), &src.display().to_string(), None, false, true, "n\n");
    let q = r.out.find("[y/N]").unwrap();
    for want in ["Not loaded: hooks", "Left out:", ".npmrc", "instructions your model will follow"] {
        let at = r.out.find(want).unwrap_or_else(|| panic!("{want}: {}", r.out));
        assert!(at < q, "{want} must come before the question: {}", r.out);
    }
}

#[test]
fn refusals_say_why_exit_one_and_change_nothing() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let src = folder(cwd.path(), "acme", &["go"]);
    let empty = cwd.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let target = src.display().to_string();
    assert_eq!(run(home.path(), cwd.path(), &target, None, true, false, "").code, 0);
    let again = run(home.path(), cwd.path(), &target, None, true, false, "");
    assert_eq!(again.code, 1);
    assert!(again.err.contains("already installed"), "{}", again.err);
    let none = run(home.path(), cwd.path(), &empty.display().to_string(), Some("empty"), true, false, "");
    assert_eq!(none.code, 1);
    assert!(none.err.contains("no skills"), "{}", none.err);
    let bad = run(home.path(), cwd.path(), "nothing/here/at/all", None, true, false, "");
    assert_eq!(bad.code, 2, "{}{}", bad.out, bad.err);
    assert_eq!(plugins_in(home.path()), ["acme"]);
}

#[test]
fn a_cancel_during_the_clone_stops_it_and_leaves_nothing() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let url = repo(remote.path(), "acme", &["go"]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = plugin_cli::install(
        &Install { home: home.path(), cwd: cwd.path(), target: &url, name: None, yes: true, interactive: false, protocols: &["file"] },
        &mut Cursor::new(Vec::new()),
        &mut out,
        &mut err,
        &AtomicBool::new(true),
    );
    assert_eq!(code, 1);
    assert!(String::from_utf8(err).unwrap().contains("cancel"));
    assert_eq!(scratch(home.path()), 0);
    assert!(plugins_in(home.path()).is_empty());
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
fn the_binary_installs_with_yes_and_refuses_without_a_terminal() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let src = folder(cwd.path(), "acme", &["go"]);
    let target = src.display().to_string();
    let no = forge(home.path(), cwd.path(), &["plugin", "install", &target]);
    assert_eq!(no.status.code(), Some(2), "{}", String::from_utf8_lossy(&no.stderr));
    assert!(plugins_in(home.path()).is_empty());
    let yes = forge(home.path(), cwd.path(), &["plugin", "install", &target, "--yes", "--as", "tools"]);
    assert_eq!(yes.status.code(), Some(0), "{}", String::from_utf8_lossy(&yes.stderr));
    assert!(String::from_utf8_lossy(&yes.stdout).contains("Installed tools"));
    assert_eq!(plugins_in(home.path()), ["tools"]);
    // A target that starts with a dash is data, not an option.
    let dash = forge(home.path(), cwd.path(), &["plugin", "install", "--yes", "--", "-x/y"]);
    assert_eq!(dash.status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn text_from_the_repository_cannot_send_escape_codes_to_the_terminal() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let src = folder(cwd.path(), "acme", &["go"]);
    // A link is left out and its name is printed; that name is the repository's.
    std::os::unix::fs::symlink("/etc/passwd", src.join("\u{1b}[2Jevil")).unwrap();
    let r = run(home.path(), cwd.path(), &src.display().to_string(), None, true, false, "");
    assert_eq!(r.code, 0, "{}{}", r.out, r.err);
    assert!(r.out.contains("Left out:"), "{}", r.out);
    assert!(!r.out.contains('\u{1b}') && !r.err.contains('\u{1b}'), "{:?}", r.out);
}

#[test]
fn an_address_whose_name_is_already_installed_is_refused_before_anything_is_cloned() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let src = folder(cwd.path(), "acme", &["go"]);
    assert_eq!(run(home.path(), cwd.path(), &src.display().to_string(), None, true, false, "").code, 0);
    // The address does not exist: reaching git would give a git error, not this one.
    let r = run(home.path(), cwd.path(), "file:///nonexistent/acme", None, true, false, "");
    assert_eq!(r.code, 1, "{}{}", r.out, r.err);
    assert!(r.err.contains("already installed"), "{}", r.err);
    assert!(!r.out.contains("Cloning"), "{}", r.out);
    // The same holds when --as picks the name.
    let r = run(home.path(), cwd.path(), "file:///nonexistent/other", Some("acme"), true, false, "");
    assert!(r.err.contains("already installed"), "{}", r.err);
}

// ---- list and remove ----

fn list(home: &Path) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = plugin_cli::list(home, &mut out, &mut err);
    Run { code, out: String::from_utf8(out).unwrap(), err: String::from_utf8(err).unwrap() }
}

fn remove(home: &Path, name: &str, yes: bool, tty: bool, typed: &str) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = plugin_cli::remove(
        home,
        name,
        yes,
        tty,
        &mut Cursor::new(typed.as_bytes().to_vec()),
        &mut out,
        &mut err,
    );
    Run { code, out: String::from_utf8(out).unwrap(), err: String::from_utf8(err).unwrap() }
}

/// An installed plugin, put there the way `install` would.
fn put(home: &Path, name: &str, manifest: &str, skills: &[&str]) -> PathBuf {
    let root = home.join(forge::plugins::DIR).join(name);
    for s in skills {
        skill(&root, s);
    }
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("plugin.json"), manifest).unwrap();
    root
}

#[test]
fn list_with_nothing_installed_says_so_and_succeeds() {
    let home = tempfile::tempdir().unwrap();
    let r = list(home.path());
    assert_eq!(r.code, 0, "{}", r.err);
    assert!(r.out.contains("No plugins"), "{}", r.out);
    assert!(r.out.contains("forge plugin install"), "tells how to add one: {}", r.out);
}

#[test]
fn list_shows_name_version_skills_status_and_what_does_not_load() {
    let home = tempfile::tempdir().unwrap();
    put(home.path(), "beta", r#"{"description":"b","hooks":{}}"#, &["run"]);
    put(home.path(), "acme", r#"{"description":"a","version":"1.2.0"}"#, &["go", "stop"]);
    forge::plugins::set_enabled(home.path(), "beta", false).unwrap();
    let r = list(home.path());
    assert_eq!(r.code, 0, "{}", r.err);
    let row = |name: &str| r.out.lines().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("{name}: {}", r.out)).to_owned();
    let acme = row("acme");
    assert!(acme.contains("1.2.0") && acme.contains("2") && acme.contains("on"), "{acme}");
    let beta = row("beta");
    assert!(beta.contains("off") && beta.contains("hooks not loaded") && beta.contains('-'), "{beta}");
    assert!(r.out.lines().next().unwrap().starts_with("NAME"), "{}", r.out);
    assert!(r.out.find("acme").unwrap() < r.out.find("beta").unwrap(), "alphabetical");
}

#[test]
fn list_never_prints_control_characters_from_a_manifest() {
    let home = tempfile::tempdir().unwrap();
    put(home.path(), "acme", "{\"version\":\"1.0\\u001b[2J\"}", &["go"]);
    let r = list(home.path());
    assert!(!r.out.contains('\u{1b}'), "{:?}", r.out);
    assert!(r.out.contains("acme"), "{}", r.out);
}

#[test]
fn remove_asks_naming_what_goes_and_only_y_or_yes_deletes() {
    for (typed, removed) in [("y\n", true), ("yes\n", true), ("n\n", false), ("\n", false), ("", false), ("sure\n", false)] {
        let home = tempfile::tempdir().unwrap();
        put(home.path(), "acme", r#"{"description":"a"}"#, &["go", "stop"]);
        let r = remove(home.path(), "acme", false, true, typed);
        assert!(r.out.contains("Remove acme (2 skills)"), "{typed:?}: {}", r.out);
        assert!(r.out.contains("cannot be undone"), "{typed:?}: {}", r.out);
        let q = r.out.find("[y/N]").unwrap();
        assert!(r.out.find("cannot be undone").unwrap() < q);
        assert_eq!(plugins_in(home.path()), if removed { vec![] } else { vec!["acme".to_string()] }, "{typed:?}");
        assert_eq!(r.code, if removed { 0 } else { 1 }, "{typed:?}");
        if removed {
            assert!(r.out.contains("Removed acme"), "{}", r.out);
        } else {
            assert!(r.out.contains("Nothing was removed"), "{}", r.out);
        }
    }
}

#[test]
fn remove_with_yes_does_not_ask_and_with_no_terminal_and_no_yes_it_refuses() {
    let home = tempfile::tempdir().unwrap();
    put(home.path(), "acme", r#"{}"#, &["go"]);
    let no = remove(home.path(), "acme", false, false, "y\n");
    assert_eq!(no.code, 2, "{}{}", no.out, no.err);
    assert!(no.err.contains("--yes"), "{}", no.err);
    assert_eq!(plugins_in(home.path()), ["acme"], "a typed y with no terminal is not an answer");
    let yes = remove(home.path(), "acme", true, false, "");
    assert_eq!(yes.code, 0, "{}{}", yes.out, yes.err);
    assert!(!yes.out.contains("[y/N]"));
    assert!(plugins_in(home.path()).is_empty());
}

#[test]
fn remove_of_an_unknown_name_lists_what_is_installed_and_deletes_nothing() {
    let home = tempfile::tempdir().unwrap();
    put(home.path(), "acme", r#"{}"#, &["go"]);
    let r = remove(home.path(), "acm", true, false, "");
    assert_eq!(r.code, 1, "{}{}", r.out, r.err);
    assert!(r.err.contains("no plugin named acm") && r.err.contains("acme"), "{}", r.err);
    assert_eq!(plugins_in(home.path()), ["acme"]);
}

#[test]
fn remove_cannot_be_aimed_at_a_folder_outside_the_plugins_folder() {
    let home = tempfile::tempdir().unwrap();
    put(home.path(), "acme", r#"{}"#, &["go"]);
    let victim = home.path().join(".forge-agent/victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), "x").unwrap();
    let outside = home.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    for bad in ["../victim", "..", ".", "", "a/b", "/etc", "acme/../../victim", "~", "-r", "acme/"] {
        let r = remove(home.path(), bad, true, false, "");
        assert!(r.code == 1 || r.code == 2, "{bad:?}: {}{}", r.out, r.err);
    }
    assert!(victim.join("keep.txt").exists());
    assert!(outside.exists());
    assert_eq!(plugins_in(home.path()), ["acme"]);
}

#[cfg(unix)]
#[test]
fn remove_does_not_follow_a_link_that_stands_in_for_a_plugin() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    skill(elsewhere.path(), "go");
    fs::create_dir_all(home.path().join(forge::plugins::DIR)).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), home.path().join(forge::plugins::DIR).join("linked")).unwrap();
    let r = remove(home.path(), "linked", true, false, "");
    assert_eq!(r.code, 1, "{}{}", r.out, r.err);
    assert!(elsewhere.path().join("skills/go/SKILL.md").exists(), "the target was not touched");
}

#[test]
fn removing_a_switched_off_plugin_also_forgets_that_it_was_off() {
    let home = tempfile::tempdir().unwrap();
    put(home.path(), "acme", r#"{}"#, &["go"]);
    forge::plugins::set_enabled(home.path(), "acme", false).unwrap();
    assert_eq!(remove(home.path(), "acme", true, false, "").code, 0);
    let settings = fs::read_to_string(home.path().join(".forge-agent/plugins.json")).unwrap();
    assert!(!settings.contains("acme"), "{settings}");
}

#[test]
fn the_binary_lists_and_removes() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let empty = forge(home.path(), cwd.path(), &["plugin", "list"]);
    assert_eq!(empty.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&empty.stdout).contains("No plugins"));
    let src = folder(cwd.path(), "acme", &["go"]);
    let target = src.display().to_string();
    forge(home.path(), cwd.path(), &["plugin", "install", &target, "--yes"]);
    let shown = forge(home.path(), cwd.path(), &["plugin", "list"]);
    assert!(String::from_utf8_lossy(&shown.stdout).contains("acme"), "{}", String::from_utf8_lossy(&shown.stdout));
    let no = forge(home.path(), cwd.path(), &["plugin", "remove", "acme"]);
    assert_eq!(no.status.code(), Some(2), "no terminal, no --yes");
    assert_eq!(plugins_in(home.path()), ["acme"]);
    let yes = forge(home.path(), cwd.path(), &["plugin", "remove", "acme", "--yes"]);
    assert_eq!(yes.status.code(), Some(0), "{}", String::from_utf8_lossy(&yes.stderr));
    assert!(plugins_in(home.path()).is_empty());
}
