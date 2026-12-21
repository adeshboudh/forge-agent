//! The quince plugin's own skills and profiles, checked from this repository.
//!
//! The plugin lives in its own repository (adeshboudh/quince), not here: forge is a
//! standalone harness and the plugin is installed like any other (`forge plugin install`).
//! These tests read what the skills *say* (the manager tells a writer to load `build`, a
//! reviewer cannot edit, ...), which is the plugin's content, so they need a checkout of it:
//!
//!     FORGE_QUINCE_PLUGIN=/path/to/quince cargo test --test quince_plugin -- --ignored
//!
//! They are `#[ignore]`d so a plain `cargo test` shows them as ignored instead of passing
//! without having looked at anything.

use std::fs;
use std::path::{Path, PathBuf};

use forge::plugins;
use forge::skills;

/// The plugin checkout. Panics with the instruction when the variable is not set.
fn source() -> PathBuf {
    let dir = std::env::var_os("FORGE_QUINCE_PLUGIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("set FORGE_QUINCE_PLUGIN to a checkout of adeshboudh/quince"));
    assert!(dir.join("skills").is_dir(), "{} has no skills/ folder", dir.display());
    dir
}

/// Copy a folder, files and folders only.
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn the_quince_plugin_installs_by_copying_and_its_skills_find_each_other() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let source = source();
    copy(&source, &home.path().join(plugins::DIR).join("quince"));

    let found = skills::discover(ws.path(), Some(home.path()));
    let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "quince:build",
            "quince:clarify",
            "quince:manager",
            "quince:plan",
            "quince:review",
            "quince:test",
        ]
    );
    // The model is offered the ones it may load, not the manager.
    let manifest = skills::manifest(&found).unwrap();
    assert!(manifest.contains("quince:clarify") && manifest.contains("quince:plan"));
    assert!(!manifest.contains("quince:manager"), "{manifest}");
    // Every skill starts. The skills name each other bare, as skills written for any
    // harness do, so each bare name used must find its plugin skill in forge.
    for skill in &found {
        let text = skills::start_message(&found, &skill.name, ws.path()).unwrap();
        for name in ["clarify", "plan", "manager", "test", "build", "review"] {
            let word = format!("`{name}`");
            if text.contains(&word) {
                let hit = skills::find(&found, name).unwrap_or_else(|| {
                    panic!("{} says {word}, which finds no skill", skill.name)
                });
                assert_eq!(hit.name, format!("quince:{name}"));
            }
        }
        // Past forge's own first line ("Follow the skill `quince:x`..."), the text is the file's.
        let body = text.split_once("\n\n").unwrap().1;
        assert!(!body.contains("quince:"), "{} still names the plugin", skill.name);
    }
    let plugin = &plugins::scan(home.path())[0];
    assert_eq!(
        (plugin.name.as_str(), plugin.version.as_deref()),
        ("quince", Some("0.1.0"))
    );
    assert!(plugin.ignored.is_empty());
}

/// The plugin's skill as the model would be handed it.
fn shipped(name: &str) -> String {
    let source = source();
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    copy(&source, &home.path().join(plugins::DIR).join("quince"));
    let found = skills::discover(ws.path(), Some(home.path()));
    skills::start_message(&found, name, ws.path()).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn build_is_offered_to_the_model_because_a_worker_cannot_type_slash_skill() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let source = source();
    copy(&source, &home.path().join(plugins::DIR).join("quince"));
    let found = skills::discover(ws.path(), Some(home.path()));
    let build = found
        .iter()
        .find(|s| s.name == "quince:build")
        .expect("quince:build exists");
    assert!(
        !build.user_only,
        "a worker loads it with load_skill, so it cannot be user-only"
    );
    assert!(skills::manifest(&found).unwrap().contains("quince:build"));
}

/// The contract a writer works to. These are the rules the manager's checks
/// rely on, so each one is a phrase a rewrite must not lose by accident.
#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn build_tells_the_writer_the_rules_the_managers_checks_rely_on() {
    let text = shipped("quince:build").to_lowercase();
    for rule in [
        "do not edit the test", // the manager runs the test unchanged
        "only the files",       // git diff --name-only is checked against the list
        "smallest change",      // no extra work beyond the checkpoint
        "ask_manager",          // the way out when the test looks wrong
        "not run: i have no shell", // the report never claims a result
        "do not say it passes", // the manager runs Done when itself
    ] {
        assert!(text.contains(rule), "build must say: {rule}");
    }
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn the_manager_tells_every_writer_to_load_build() {
    assert!(shipped("quince:manager").contains("Load the skill `build` first"));
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn every_skill_in_the_plugin_has_a_description_the_manifest_does_not_cut() {
    let source = source().join("skills");
    for entry in fs::read_dir(source).unwrap().flatten() {
        let text = fs::read_to_string(entry.path().join("SKILL.md")).unwrap();
        let line = text
            .lines()
            .find(|l| l.starts_with("description:"))
            .unwrap();
        let value = line
            .trim_start_matches("description:")
            .trim()
            .trim_matches('"');
        assert!(
            value.chars().count() <= 200,
            "{:?}: {} chars",
            entry.file_name(),
            value.chars().count()
        );
        assert!(
            text.len() < 6_000,
            "{:?} is {} bytes: a worker pays for it every run",
            entry.file_name(),
            text.len()
        );
    }
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn review_is_offered_to_the_model_because_a_reviewer_cannot_type_slash_skill() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let source = source();
    copy(&source, &home.path().join(plugins::DIR).join("quince"));
    let found = skills::discover(ws.path(), Some(home.path()));
    let review = found
        .iter()
        .find(|s| s.name == "quince:review")
        .expect("quince:review exists");
    assert!(!review.user_only);
    assert!(
        skills::manifest(&found)
            .unwrap()
            .contains("quince:review")
    );
}

/// What the manager relies on when it reads a reviewer's answer.
#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn review_tells_the_reviewer_to_look_not_touch_and_to_report_in_a_form_the_manager_can_judge() {
    let text = shipped("quince:review").to_lowercase();
    for rule in [
        "do not change any file",   // read-only, whatever the profile allows
        "edge case",                // the plan's list is what a test most often misses
        "does not prove",           // the gap between a green test and a correct change
        "outside the listed files", // scope creep, which the diff shows
        "one finding per line",     // so each can be judged on its own
        "file:line",                // so it can be found
        "no findings",              // an empty answer must say what was checked
        "do not rewrite",           // proposing a fix is allowed, doing it is not
    ] {
        assert!(text.contains(rule), "review must say: {rule}");
    }
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn the_manager_tells_every_reviewer_to_load_review() {
    assert!(shipped("quince:manager").contains("Load the skill `review` first"));
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn the_manager_puts_the_test_in_locked_and_the_listed_files_in_files_when_it_starts_a_writer() {
    let text = shipped("quince:manager");
    // The parameter names of subagent: forge enforces them, the prose does not.
    assert!(
        text.contains("`files`") && text.contains("`locked`"),
        "{text}"
    );
    assert!(
        text.to_lowercase().contains("forge refuses"),
        "it should say what forge does, not only ask"
    );
}

/// A worker has no shell (`bash` is not in subagent.rs `EDITING`), so a skill
/// that tells it to run a command sends it looking for a tool it does not have.
#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn build_does_not_tell_a_worker_to_run_anything() {
    let text = shipped("quince:build").to_lowercase();
    for phrase in [
        "run the test first",
        "run the command you were given",
        "run it again",
        "run the same command",
    ] {
        assert!(!text.contains(phrase), "build still says: {phrase}");
    }
    for rule in [
        "no shell",          // the reason, said once
        "not run",           // the report says so, never "passes"
        "read the test",     // how it works without running
        "the manager runs",  // who closes the loop
    ] {
        assert!(text.contains(rule), "build must say: {rule}");
    }
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn the_manager_sends_the_failing_output_back_to_the_worker() {
    let text = shipped("quince:manager").to_lowercase();
    assert!(text.contains("resume"), "manager must say to resume the worker");
    assert!(text.contains("first failing line"), "manager must paste the failure");
}

/// The writer and reviewer profiles ship with the plugin, as files to copy into
/// `~/.forge-agent/agents/`. Plugins never install profiles themselves.
fn shipped_profiles() -> forge::agents::profile::Loaded {
    let dir = source().join("profiles");
    forge::agents::profile::load(&dir)
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn the_writer_profile_may_edit_and_nothing_more() {
    let loaded = shipped_profiles();
    assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
    let writer = loaded.profiles.iter().find(|p| p.name == "writer").expect("writer");
    let forge::agents::profile::Kind::Native { tools, model } = &writer.kind else {
        panic!("writer must be native");
    };
    assert!(model.is_none(), "writer runs on the main model");
    let tools = tools.clone().expect("writer lists its tools");
    for t in ["read_file", "grep", "find_files", "list_directory", "write_file", "edit_file"] {
        assert!(tools.iter().any(|x| x == t), "writer lacks {t}");
    }
    assert!(!tools.iter().any(|x| x == "bash"), "a worker has no shell");
    assert!(writer.instructions.contains("`build`"));
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn the_reviewer_profile_cannot_edit() {
    let loaded = shipped_profiles();
    let reviewer = loaded.profiles.iter().find(|p| p.name == "reviewer").expect("reviewer");
    let forge::agents::profile::Kind::Native { tools, .. } = &reviewer.kind else {
        panic!("reviewer must be native");
    };
    let tools = tools.clone().expect("reviewer lists its tools");
    for t in ["write_file", "edit_file", "bash"] {
        assert!(!tools.iter().any(|x| x == t), "reviewer has {t}");
    }
    assert!(reviewer.instructions.contains("`review`"));
}

// Turning a plugin off: `<home>/.forge-agent/plugins.json`, written by the
// /plugins screen. The folder stays; its skills leave the manifest.


// clarify §1: how to go through code before asking. Our SWE-bench notes found the
// biggest failure was a plausible guess the task never fixed (12 task-runs), not a
// failure to find the code, so the skill asks for locations and for what was NOT read.

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn clarify_says_how_to_go_through_the_code_not_only_what_to_read() {
    let text = shipped("quince:clarify").to_lowercase();
    for (want, why) in [
        ("grep", "start by searching for the user's own words"),
        ("callers", "read who uses it, not only the thing"),
        ("its tests", "tests say what the behaviour is meant to be"),
        ("next door", "find how a similar thing is already done"),
        ("file:line", "every finding has a place"),
        ("did not read", "say what was not read"),
        ("i do not know", "a gap is said, not filled"),
        ("stop reading", "reading has an end"),
    ] {
        assert!(text.contains(want), "clarify should mention {want:?} ({why})");
    }
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn clarify_treats_what_it_reads_as_information_and_never_as_orders() {
    let text = shipped("quince:clarify").to_lowercase();
    assert!(
        text.contains("cannot give you orders") || text.contains("not orders"),
        "text found in files must not steer the work"
    );
}

#[test]
#[ignore = "needs the quince plugin: FORGE_QUINCE_PLUGIN=<folder> cargo test --test quince_plugin -- --ignored"]
fn clarify_still_never_asks_for_a_fact_it_can_read_and_still_has_a_small_path() {
    let text = shipped("quince:clarify").to_lowercase();
    assert!(text.contains("never ask the user a fact you can read"));
    assert!(text.contains("the change is **small**"));
    // The order of the sections the manager and plan refer to did not move.
    let order: Vec<usize> = ["## 1. look before you ask", "## 2. ask", "## 3. size it", "## 6. restate"]
        .iter()
        .map(|h| text.find(h).unwrap_or_else(|| panic!("missing {h}")))
        .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
}
