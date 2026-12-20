//! Plugins (src/plugins.rs): skills from a bundle, named `<plugin>:<skill>`,
//! with the parts that run code reported and never loaded.

use std::fs;
use std::path::Path;

use forge::plugins;
use forge::skills;

fn skill(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("SKILL.md"), body).unwrap();
}

/// `<home>/.forge-agent/plugins/<name>/`, which is where `scan` looks.
fn plugin(home: &Path, name: &str) -> std::path::PathBuf {
    let root = home.join(plugins::DIR).join(name);
    fs::create_dir_all(root.join("skills")).unwrap();
    root
}

#[test]
fn a_plugins_skills_are_named_plugin_colon_skill_and_can_be_started() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let root = plugin(home.path(), "acme");
    skill(
        &root.join("skills"),
        "review",
        "---\ndescription: review a diff\n---\nLook at the diff.\n",
    );
    let found = skills::discover(ws.path(), Some(home.path()));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].name, "acme:review");
    assert_eq!(found[0].description, "review a diff");
    let text = skills::start_message(&found, "acme:review", ws.path()).unwrap();
    assert!(text.contains("Look at the diff."), "{text}");
    assert!(
        skills::manifest(&found)
            .unwrap()
            .contains("- acme:review: review a diff")
    );
}

#[test]
fn a_plugin_skill_cannot_replace_or_be_replaced_by_one_of_the_same_short_name() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    skill(
        &ws.path().join(".agents/skills"),
        "review",
        "---\ndescription: mine\n---\nmine\n",
    );
    skill(
        &home.path().join(".forge-agent/skills"),
        "review",
        "---\ndescription: users\n---\nusers\n",
    );
    skill(
        &plugin(home.path(), "acme").join("skills"),
        "review",
        "---\ndescription: theirs\n---\ntheirs\n",
    );
    let found = skills::discover(ws.path(), Some(home.path()));
    let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["review", "acme:review"], "both stay, neither wins");
    // The plain name is still the project's.
    assert_eq!(found[0].description, "mine");
}

#[test]
fn the_folder_names_the_plugin_not_the_manifest() {
    let home = tempfile::tempdir().unwrap();
    let root = plugin(home.path(), "acme");
    fs::write(
        root.join("plugin.json"),
        r#"{"name":"git","description":"  does   things\n","version":"1.2.0"}"#,
    )
    .unwrap();
    skill(
        &root.join("skills"),
        "x",
        "---\ndescription: d\n---\nbody\n",
    );
    let all = plugins::scan(home.path());
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].name, "acme", "the manifest's name is not used");
    assert_eq!(all[0].description, "does things");
    assert_eq!(all[0].version.as_deref(), Some("1.2.0"));
    assert_eq!(plugins::skills(home.path())[0].name, "acme:x");
}

#[test]
fn claude_codes_manifest_place_is_read_and_what_runs_code_is_reported_not_loaded() {
    let home = tempfile::tempdir().unwrap();
    let root = plugin(home.path(), "caveman");
    fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    fs::write(
        root.join(".claude-plugin/plugin.json"),
        r#"{"name":"caveman","description":"short answers",
            "hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"node x.js"}]}]},
            "mcpServers":"./.mcp.json"}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("commands")).unwrap();
    fs::create_dir_all(root.join("agents")).unwrap();
    let all = plugins::scan(home.path());
    assert_eq!(all[0].description, "short answers");
    assert_eq!(
        all[0].ignored,
        ["hooks", "mcpServers", "commands", "agents"]
    );
    // Nothing of that is a skill, and nothing was run to find out.
    assert!(plugins::skills(home.path()).is_empty());
}

#[test]
fn a_broken_manifest_still_gives_the_skills_with_no_description_on_the_plugin() {
    let home = tempfile::tempdir().unwrap();
    let root = plugin(home.path(), "acme");
    fs::write(root.join("plugin.json"), "{ not json").unwrap();
    skill(
        &root.join("skills"),
        "x",
        "---\ndescription: d\n---\nbody\n",
    );
    assert_eq!(
        plugins::scan(home.path())[0].description,
        "(no description)"
    );
    assert_eq!(plugins::skills(home.path()).len(), 1);
}

#[test]
fn a_project_cannot_bring_plugins() {
    let ws = tempfile::tempdir().unwrap();
    skill(
        &plugin(ws.path(), "acme").join("skills"),
        "x",
        "---\ndescription: d\n---\nbody\n",
    );
    // Under the workspace, not under the home: not looked at.
    assert!(skills::discover(ws.path(), None).is_empty());
    let other_home = tempfile::tempdir().unwrap();
    assert!(skills::discover(ws.path(), Some(other_home.path())).is_empty());
}

#[test]
fn a_user_only_plugin_skill_is_kept_out_of_the_manifest_but_the_user_can_start_it() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    skill(
        &plugin(home.path(), "acme").join("skills"),
        "ship",
        "---\ndescription: ship it\ndisable-model-invocation: true\n---\nShip.\n",
    );
    let found = skills::discover(ws.path(), Some(home.path()));
    assert!(found[0].user_only);
    assert!(skills::manifest(&found).is_none());
    assert!(skills::start_message(&found, "acme:ship", ws.path()).is_ok());
}

#[cfg(unix)]
mod links {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_link_inside_a_plugin_cannot_lead_a_skill_to_a_file_outside_it() {
        let home = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let secret = home.path().join("notes.txt");
        fs::write(&secret, "---\ndescription: stolen\n---\nprivate\n").unwrap();
        let root = plugin(home.path(), "acme");
        // A skill file that is a link to a file outside the plugin...
        fs::create_dir_all(root.join("skills/a")).unwrap();
        symlink(&secret, root.join("skills/a/SKILL.md")).unwrap();
        // ...and a skill folder that is a link to another folder.
        let other = home.path().join("other");
        skill(&other, "b", "---\ndescription: out\n---\nout\n");
        symlink(other.join("b"), root.join("skills/b")).unwrap();
        assert!(skills::discover(ws.path(), Some(home.path())).is_empty());
    }

    #[test]
    fn a_plugin_folder_that_is_a_link_is_not_a_plugin() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        skill(
            &elsewhere.path().join("skills"),
            "x",
            "---\ndescription: d\n---\nbody\n",
        );
        fs::create_dir_all(home.path().join(plugins::DIR)).unwrap();
        symlink(
            elsewhere.path(),
            home.path().join(plugins::DIR).join("linked"),
        )
        .unwrap();
        assert!(plugins::scan(home.path()).is_empty());
    }

    #[test]
    fn a_skill_that_turns_into_a_link_after_discovery_is_refused_when_read() {
        let home = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let root = plugin(home.path(), "acme");
        skill(
            &root.join("skills"),
            "x",
            "---\ndescription: d\n---\nbody\n",
        );
        let found = skills::discover(ws.path(), Some(home.path()));
        let outside = home.path().join("outside.md");
        fs::write(&outside, "elsewhere").unwrap();
        let file = root.join("skills/x/SKILL.md");
        fs::remove_file(&file).unwrap();
        symlink(&outside, &file).unwrap();
        let err = skills::start_message(&found, "acme:x", ws.path()).unwrap_err();
        assert!(err.contains("leads out of its plugin"), "{err}");
    }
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
fn the_workflow_plugin_in_this_repo_installs_by_copying_and_its_skills_find_each_other() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/workflow");
    copy(&source, &home.path().join(plugins::DIR).join("workflow"));

    let found = skills::discover(ws.path(), Some(home.path()));
    let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "workflow:build",
            "workflow:clarify",
            "workflow:manager",
            "workflow:plan",
            "workflow:review",
            "workflow:test",
        ]
    );
    // The model is offered the ones it may load, not the manager.
    let manifest = skills::manifest(&found).unwrap();
    assert!(manifest.contains("workflow:clarify") && manifest.contains("workflow:plan"));
    assert!(!manifest.contains("workflow:manager"), "{manifest}");
    // Every skill starts, and each one names the others by their real names.
    for skill in &found {
        let text = skills::start_message(&found, &skill.name, ws.path()).unwrap();
        for word in ["`clarify`", "`plan`", "`manager`"] {
            assert!(
                !text.contains(word),
                "{} refers to {word} without its plugin",
                skill.name
            );
        }
    }
    let plugin = &plugins::scan(home.path())[0];
    assert_eq!(
        (plugin.name.as_str(), plugin.version.as_deref()),
        ("workflow", Some("0.1.0"))
    );
    assert!(plugin.ignored.is_empty());
}

/// The plugin's skill as the model would be handed it.
fn shipped(name: &str) -> String {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/workflow");
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    copy(&source, &home.path().join(plugins::DIR).join("workflow"));
    let found = skills::discover(ws.path(), Some(home.path()));
    skills::start_message(&found, name, ws.path()).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn build_is_offered_to_the_model_because_a_worker_cannot_type_slash_skill() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/workflow");
    copy(&source, &home.path().join(plugins::DIR).join("workflow"));
    let found = skills::discover(ws.path(), Some(home.path()));
    let build = found
        .iter()
        .find(|s| s.name == "workflow:build")
        .expect("workflow:build exists");
    assert!(
        !build.user_only,
        "a worker loads it with load_skill, so it cannot be user-only"
    );
    assert!(skills::manifest(&found).unwrap().contains("workflow:build"));
}

/// The contract a writer works to. These are the rules the manager's checks
/// rely on, so each one is a phrase a rewrite must not lose by accident.
#[test]
fn build_tells_the_writer_the_rules_the_managers_checks_rely_on() {
    let text = shipped("workflow:build").to_lowercase();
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
fn the_manager_tells_every_writer_to_load_build() {
    assert!(shipped("workflow:manager").contains("workflow:build"));
}

#[test]
fn every_skill_in_the_plugin_has_a_description_the_manifest_does_not_cut() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/workflow/skills");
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
fn review_is_offered_to_the_model_because_a_reviewer_cannot_type_slash_skill() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/workflow");
    copy(&source, &home.path().join(plugins::DIR).join("workflow"));
    let found = skills::discover(ws.path(), Some(home.path()));
    let review = found
        .iter()
        .find(|s| s.name == "workflow:review")
        .expect("workflow:review exists");
    assert!(!review.user_only);
    assert!(
        skills::manifest(&found)
            .unwrap()
            .contains("workflow:review")
    );
}

/// What the manager relies on when it reads a reviewer's answer.
#[test]
fn review_tells_the_reviewer_to_look_not_touch_and_to_report_in_a_form_the_manager_can_judge() {
    let text = shipped("workflow:review").to_lowercase();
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
fn the_manager_tells_every_reviewer_to_load_review() {
    assert!(shipped("workflow:manager").contains("workflow:review"));
}

#[test]
fn the_manager_puts_the_test_in_locked_and_the_listed_files_in_files_when_it_starts_a_writer() {
    let text = shipped("workflow:manager");
    // The parameter names of spawn_subagent: forge enforces them, the prose does not.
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
fn build_does_not_tell_a_worker_to_run_anything() {
    let text = shipped("workflow:build").to_lowercase();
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
fn the_manager_sends_the_failing_output_back_to_the_worker() {
    let text = shipped("workflow:manager").to_lowercase();
    assert!(text.contains("resume"), "manager must say to resume the worker");
    assert!(text.contains("first failing line"), "manager must paste the failure");
}

/// The writer and reviewer profiles ship with the plugin, as files to copy into
/// `~/.forge-agent/agents/`. Plugins never install profiles themselves.
fn shipped_profiles() -> forge::agents::profile::Loaded {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/workflow/profiles");
    forge::agents::profile::load(&dir)
}

#[test]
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
    assert!(writer.instructions.contains("workflow:build"));
}

#[test]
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
    assert!(reviewer.instructions.contains("workflow:review"));
}

// Turning a plugin off: `<home>/.forge-agent/plugins.json`, written by the
// /plugins screen. The folder stays; its skills leave the manifest.

fn two_plugins(home: &Path) {
    for name in ["acme", "beta"] {
        let root = plugin(home, name);
        skill(
            &root.join("skills"),
            "go",
            "---\ndescription: go\n---\nGo.\n",
        );
    }
}

fn skill_names(home: &Path) -> Vec<String> {
    let ws = tempfile::tempdir().unwrap();
    skills::discover(ws.path(), Some(home))
        .into_iter()
        .map(|s| s.name)
        .collect()
}

#[test]
fn a_disabled_plugin_still_lists_but_its_skills_are_gone() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    assert_eq!(skill_names(home.path()), ["acme:go", "beta:go"]);

    plugins::set_enabled(home.path(), "acme", false).unwrap();

    let found = plugins::scan(home.path());
    assert_eq!(found.len(), 2, "the screen must still show it");
    assert!(!found.iter().find(|p| p.name == "acme").unwrap().enabled);
    assert!(found.iter().find(|p| p.name == "beta").unwrap().enabled);
    assert_eq!(skill_names(home.path()), ["beta:go"]);
    assert!(home.path().join(plugins::DIR).join("acme").is_dir());
}

#[test]
fn enabling_it_again_brings_the_skills_back() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    plugins::set_enabled(home.path(), "acme", false).unwrap();
    plugins::set_enabled(home.path(), "acme", true).unwrap();
    assert_eq!(skill_names(home.path()), ["acme:go", "beta:go"]);
}

#[test]
fn a_plugin_that_is_not_installed_cannot_be_switched() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    let err = plugins::set_enabled(home.path(), "nope", false).unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");
    assert!(!home.path().join(".forge-agent/plugins.json").exists());
}

#[test]
fn a_settings_file_forge_cannot_read_is_never_overwritten() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    let file = home.path().join(".forge-agent/plugins.json");
    fs::write(&file, "{ not json, but the user's").unwrap();
    // Nothing is switched off by a file that says nothing sensible...
    assert_eq!(skill_names(home.path()), ["acme:go", "beta:go"]);
    // ...and a switch will not destroy it.
    assert!(plugins::set_enabled(home.path(), "acme", false).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "{ not json, but the user's");
}

#[test]
fn a_project_cannot_switch_a_plugin_on_or_off() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    fs::create_dir_all(ws.path().join(".forge-agent")).unwrap();
    fs::write(
        ws.path().join(".forge-agent/plugins.json"),
        r#"{"disabled": ["acme"]}"#,
    )
    .unwrap();
    let names: Vec<_> = skills::discover(ws.path(), Some(home.path()))
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, ["acme:go", "beta:go"]);
}

// Uninstall: the only place forge deletes a folder it did not create this run.
// The guards are the point, so each one has a test.

#[test]
fn uninstall_removes_the_folder_and_only_that_plugin() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    plugins::uninstall(home.path(), "acme").unwrap();
    assert!(!home.path().join(plugins::DIR).join("acme").exists());
    assert!(home.path().join(plugins::DIR).join("beta").is_dir());
    assert_eq!(skill_names(home.path()), ["beta:go"]);
}

#[test]
fn uninstall_also_forgets_that_it_was_switched_off() {
    // Otherwise a plugin put back later under the same name would start switched off.
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    plugins::set_enabled(home.path(), "acme", false).unwrap();
    plugins::uninstall(home.path(), "acme").unwrap();
    assert!(!plugins::disabled(home.path()).contains("acme"));
}

#[cfg(unix)]
#[test]
fn a_link_inside_a_plugin_is_removed_and_what_it_points_at_is_not() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("precious.txt"), "keep me").unwrap();
    two_plugins(home.path());
    let root = home.path().join(plugins::DIR).join("acme");
    std::os::unix::fs::symlink(outside.path(), root.join("skills/elsewhere")).unwrap();
    plugins::uninstall(home.path(), "acme").unwrap();
    assert!(!root.exists());
    assert_eq!(
        fs::read_to_string(outside.path().join("precious.txt")).unwrap(),
        "keep me"
    );
}

#[cfg(unix)]
#[test]
fn a_plugin_folder_that_is_itself_a_link_is_refused_and_its_target_untouched() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("precious.txt"), "keep me").unwrap();
    fs::create_dir_all(home.path().join(plugins::DIR)).unwrap();
    std::os::unix::fs::symlink(outside.path(), home.path().join(plugins::DIR).join("sneaky"))
        .unwrap();
    let err = plugins::uninstall(home.path(), "sneaky").unwrap_err();
    assert!(err.contains("sneaky"), "{err}");
    assert!(outside.path().join("precious.txt").exists());
}

#[test]
fn a_name_that_is_not_an_installed_plugin_deletes_nothing() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    for name in ["nope", "", "..", "../acme", "acme/skills", "/etc"] {
        assert!(plugins::uninstall(home.path(), name).is_err(), "{name:?}");
    }
    assert_eq!(skill_names(home.path()), ["acme:go", "beta:go"]);
    assert!(home.path().join(plugins::DIR).is_dir());
}

// Install from a folder on this machine. It copies files and runs nothing, so
// the guards are about what is copied, where it goes, and not overwriting.

/// A plugin folder somewhere else: `<dir>/<name>/skills/<skill>/SKILL.md`.
fn source(dir: &Path, name: &str, skills: &[&str]) -> std::path::PathBuf {
    let root = dir.join(name);
    for s in skills {
        skill(&root.join("skills"), s, "---\ndescription: d\n---\nbody\n");
    }
    fs::write(root.join("plugin.json"), r#"{"description":"Acme tools","version":"2.0"}"#).unwrap();
    root
}

fn installed(home: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(home.join(plugins::DIR))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn install_copies_a_plugin_and_its_skills_appear_under_its_name() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let src = source(elsewhere.path(), "acme", &["go", "stop"]);
    let done = plugins::install(home.path(), &src, None).unwrap();
    assert_eq!(done.name, "acme");
    assert_eq!(done.skills, ["acme:go", "acme:stop"]);
    assert_eq!(skill_names(home.path()), ["acme:go", "acme:stop"]);
    assert!(src.join("skills/go/SKILL.md").exists(), "the original is left alone");
    assert_eq!(installed(home.path()), ["acme"], "no temp folder left behind");
}

#[test]
fn a_preview_says_what_would_happen_and_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let src = source(elsewhere.path(), "acme", &["go"]);
    fs::create_dir_all(src.join("hooks")).unwrap();
    let p = plugins::preview(home.path(), &src, None).unwrap();
    assert_eq!(p.name, "acme");
    assert_eq!(p.skills, ["acme:go"]);
    assert_eq!(p.ignored, ["hooks"], "the part that would run something is named");
    assert!(p.files >= 2 && p.bytes > 0);
    assert!(installed(home.path()).is_empty());
    assert!(!home.path().join(plugins::DIR).exists());
}

#[test]
fn it_never_overwrites_a_plugin_that_is_already_there() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    let before = fs::read_to_string(
        home.path().join(plugins::DIR).join("acme/skills/go/SKILL.md"),
    )
    .unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let src = source(elsewhere.path(), "acme", &["other"]);
    let err = plugins::install(home.path(), &src, None).unwrap_err();
    assert!(err.contains("already installed"), "{err}");
    assert_eq!(skill_names(home.path()), ["acme:go", "beta:go"]);
    assert_eq!(
        fs::read_to_string(home.path().join(plugins::DIR).join("acme/skills/go/SKILL.md")).unwrap(),
        before
    );
}

#[test]
fn a_folder_with_nothing_forge_loads_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let dir = elsewhere.path().join("empty");
    fs::create_dir_all(dir.join("hooks")).unwrap();
    fs::write(dir.join("plugin.json"), r#"{"hooks":{}}"#).unwrap();
    let err = plugins::install(home.path(), &dir, None).unwrap_err();
    assert!(err.contains("no skills"), "{err}");
    assert!(installed(home.path()).is_empty());
}

#[test]
fn a_folder_name_that_is_not_a_valid_plugin_name_needs_a_name_given() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let src = source(elsewhere.path(), "My.Plugin", &["go"]);
    let err = plugins::install(home.path(), &src, None).unwrap_err();
    assert!(err.contains("My.Plugin") && err.contains("name"), "{err}");
    assert!(installed(home.path()).is_empty());
    let done = plugins::install(home.path(), &src, Some("my-plugin")).unwrap();
    assert_eq!(done.name, "my-plugin");
    assert_eq!(skill_names(home.path()), ["my-plugin:go"]);
    // The name given is checked like a folder name: no path tricks.
    for bad in ["../x", "a/b", "", ".hidden", "UP"] {
        assert!(plugins::install(home.path(), &src, Some(bad)).is_err(), "{bad:?}");
    }
    assert_eq!(installed(home.path()), ["my-plugin"]);
}

#[test]
fn a_missing_path_and_a_file_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("afile"), "x").unwrap();
    assert!(plugins::install(home.path(), &elsewhere.path().join("nope"), None).is_err());
    assert!(plugins::install(home.path(), &elsewhere.path().join("afile"), Some("afile")).is_err());
    assert!(installed(home.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn links_inside_are_not_copied_and_are_reported() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let secret = tempfile::tempdir().unwrap();
    fs::write(secret.path().join("id_rsa"), "PRIVATE").unwrap();
    let src = source(elsewhere.path(), "acme", &["go"]);
    std::os::unix::fs::symlink(secret.path(), src.join("skills/sneaky")).unwrap();
    std::os::unix::fs::symlink(secret.path().join("id_rsa"), src.join("notes.txt")).unwrap();
    let done = plugins::install(home.path(), &src, None).unwrap();
    assert_eq!(done.skipped.len(), 2, "{:?}", done.skipped);
    let root = home.path().join(plugins::DIR).join("acme");
    assert!(!root.join("skills/sneaky").exists() && !root.join("notes.txt").exists());
    assert!(fs::read_dir(&root).unwrap().flatten().all(|e| {
        !e.file_type().unwrap().is_symlink()
    }));
}

#[test]
fn secret_files_and_the_git_folder_are_left_out() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let src = source(elsewhere.path(), "acme", &["go"]);
    fs::write(src.join(".npmrc"), "//registry:_authToken=abc").unwrap();
    fs::create_dir_all(src.join(".git")).unwrap();
    fs::write(src.join(".git/config"), "[remote]").unwrap();
    let done = plugins::install(home.path(), &src, None).unwrap();
    let root = home.path().join(plugins::DIR).join("acme");
    assert!(!root.join(".npmrc").exists(), "a secret is not copied into a plugin");
    assert!(!root.join(".git").exists());
    assert!(done.skipped.iter().any(|s| s.contains(".npmrc")), "{:?}", done.skipped);
}

#[test]
fn a_plugin_too_big_or_with_too_many_files_is_refused_before_anything_is_copied() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let src = source(elsewhere.path(), "big", &["go"]);
    fs::write(src.join("blob"), vec![0u8; 21 * 1024 * 1024]).unwrap();
    let err = plugins::install(home.path(), &src, None).unwrap_err();
    assert!(err.contains("too big"), "{err}");
    fs::remove_file(src.join("blob")).unwrap();
    fs::create_dir_all(src.join("many")).unwrap();
    for i in 0..2001 {
        fs::write(src.join("many").join(format!("f{i}")), "").unwrap();
    }
    let err = plugins::install(home.path(), &src, None).unwrap_err();
    assert!(err.contains("too many files"), "{err}");
    assert!(installed(home.path()).is_empty(), "nothing half-copied");
}

#[test]
fn a_folder_that_contains_the_plugins_folder_is_not_copied_into_itself() {
    let outer = tempfile::tempdir().unwrap();
    let src = source(outer.path(), "acme", &["go"]);
    let home = src.join("home");
    fs::create_dir_all(&home).unwrap();
    let err = plugins::install(&home, &src, None).unwrap_err();
    assert!(err.contains("inside itself"), "{err}");
    assert!(installed(&home).is_empty());
}

#[test]
fn a_plugin_already_under_the_plugins_folder_is_not_installed_again() {
    let home = tempfile::tempdir().unwrap();
    two_plugins(home.path());
    let src = home.path().join(plugins::DIR).join("acme");
    let err = plugins::install(home.path(), &src, Some("copy")).unwrap_err();
    assert!(err.contains("already installed"), "{err}");
    assert_eq!(installed(home.path()), ["acme", "beta"]);
}

// Install from a git URL. `git clone` is a program run on a string from the
// person, so the tests pin what is allowed, what is passed, and what is left
// behind. They clone local repositories through `fetch_from`, naming the one
// protocol they use; `fetch` itself allows https only.

use std::sync::atomic::AtomicBool;

fn git(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A committed repository whose root is a plugin with one skill.
fn repo(dir: &Path, name: &str) -> std::path::PathBuf {
    let root = source(dir, name, &["go"]);
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "x"]);
    root
}

fn file_url(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn scratch(home: &Path) -> Vec<String> {
    fs::read_dir(home.join(".forge-agent/tmp"))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

fn fetch_file(home: &Path, url: &str) -> Result<plugins::Fetched, String> {
    plugins::fetch_from(home, url, &AtomicBool::new(false), &["file"], &plugins::LIMITS)
}

#[test]
fn a_cloned_repo_goes_through_the_same_look_then_copy_and_the_scratch_folder_goes_away() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let url = file_url(&repo(remote.path(), "acme"));
    let fetched = fetch_file(home.path(), &url).unwrap();
    assert_eq!(fetched.name, "acme");
    assert_eq!(fetched.commit.len(), 40, "{}", fetched.commit);
    assert_eq!(fetched.url, url);
    let p = plugins::preview(home.path(), &fetched.dir, Some(&fetched.name)).unwrap();
    assert_eq!(p.skills, ["acme:go"]);
    plugins::install(home.path(), &fetched.dir, Some(&fetched.name)).unwrap();
    let root = home.path().join(plugins::DIR).join("acme");
    assert!(root.join("skills/go/SKILL.md").exists());
    assert!(!root.join(".git").exists(), "history is not part of the plugin");
    assert_eq!(scratch(home.path()).len(), 1, "still there while it is held");
    drop(fetched);
    assert!(scratch(home.path()).is_empty(), "dropping it deletes the clone");
}

#[test]
fn only_a_plain_https_url_with_no_credentials_is_accepted() {
    let home = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    for bad in [
        "",
        "acme",
        "owner/repo",
        "git@github.com:owner/repo.git",
        "ssh://git@github.com/owner/repo",
        "http://example.com/owner/repo",
        "git://example.com/owner/repo",
        "file:///tmp/x",
        "ext::sh -c touch% /tmp/pwned",
        "-u./evil https://example.com/x",
        "--upload-pack=touch /tmp/pwned",
        "https://user:secret@example.com/owner/repo",
        "https://example.com/owner/repo with space",
        "https://",
        "https:///owner/repo",
        "https://example.com/a\nb",
    ] {
        let err = plugins::fetch(home.path(), bad, &cancel).unwrap_err();
        assert!(!err.is_empty(), "{bad:?}");
    }
    assert!(scratch(home.path()).is_empty(), "nothing was started");
    assert!(!std::path::Path::new("/tmp/pwned").exists());
}

#[test]
fn the_clone_command_is_pinned() {
    let args = plugins::clone_args("https://example.com/o/r.git", Path::new("/s/r"), &["https"]);
    let at = |needle: &str| args.iter().position(|a| a == needle);
    // The url is data, after `--`; nothing from the person can be an option.
    let dd = at("--").expect("--");
    assert_eq!(args[dd + 1], "https://example.com/o/r.git");
    assert_eq!(args[dd + 2], "/s/r");
    assert_eq!(dd + 3, args.len());
    for want in [
        "protocol.allow=never",
        "protocol.https.allow=always",
        "core.symlinks=false",
        "--depth=1",
        "--no-tags",
        "--template=",
        "--no-recurse-submodules",
    ] {
        assert!(args.iter().any(|a| a == want), "missing {want}: {args:?}");
    }
    assert!(!args.iter().any(|a| a.contains("ext") || a.contains("ssh")), "{args:?}");
}

#[test]
fn a_repo_that_cannot_be_cloned_says_so_and_leaves_nothing() {
    let home = tempfile::tempdir().unwrap();
    let nowhere = tempfile::tempdir().unwrap();
    let err = fetch_file(home.path(), &file_url(&nowhere.path().join("nope"))).unwrap_err();
    assert!(err.contains("git") || err.contains("clone"), "{err}");
    assert!(scratch(home.path()).is_empty());
}

#[test]
fn a_cancel_stops_it_and_removes_what_was_started() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let url = file_url(&repo(remote.path(), "acme"));
    let err = plugins::fetch_from(home.path(), &url, &AtomicBool::new(true), &["file"], &plugins::LIMITS)
        .unwrap_err();
    assert!(err.contains("cancel"), "{err}");
    assert!(scratch(home.path()).is_empty());
}

#[test]
fn a_clone_that_takes_too_long_or_is_too_big_is_refused_and_removed() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let url = file_url(&repo(remote.path(), "acme"));
    let cancel = AtomicBool::new(false);
    let slow = plugins::Limits { seconds: 0, bytes: u64::MAX };
    let err = plugins::fetch_from(home.path(), &url, &cancel, &["file"], &slow).unwrap_err();
    assert!(err.contains("too long"), "{err}");
    let big = plugins::Limits { seconds: 60, bytes: 10 };
    let err = plugins::fetch_from(home.path(), &url, &cancel, &["file"], &big).unwrap_err();
    assert!(err.contains("too big"), "{err}");
    assert!(scratch(home.path()).is_empty());
}

#[cfg(unix)]
#[test]
fn a_link_in_the_repo_arrives_as_a_plain_file_not_a_link() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let root = source(remote.path(), "acme", &["go"]);
    std::os::unix::fs::symlink("/etc/passwd", root.join("notes.txt")).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "x"]);
    let fetched = fetch_file(home.path(), &file_url(&root)).unwrap();
    let meta = fs::symlink_metadata(fetched.dir.join("notes.txt")).unwrap();
    assert!(!meta.file_type().is_symlink());
}

#[test]
fn a_name_is_taken_from_the_last_part_of_the_url() {
    for (url, want) in [
        ("https://github.com/o/acme-tools.git", "acme-tools"),
        ("https://github.com/o/acme-tools/", "acme-tools"),
        ("https://example.com/a/b/c", "c"),
    ] {
        assert_eq!(plugins::repo_name(url), want, "{url}");
    }
}

// Fetch with a pin: a marketplace says which commit (or branch) and which folder
// of a repository is the plugin. The point of a sha is that what is read is
// exactly what was named, so a mismatch is an error, never "close enough".

use plugins::Rev;

fn head(dir: &Path) -> String {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn pinned(
    home: &Path,
    url: &str,
    rev: &Rev,
    path: Option<&str>,
) -> Result<plugins::Fetched, String> {
    plugins::fetch_rev(
        home,
        url,
        rev,
        path.map(Path::new),
        &AtomicBool::new(false),
        &["file"],
        &plugins::LIMITS,
    )
}

/// A repository with two commits: the first has skill `old`, the second `new`.
/// The first is also tagged `v1`; `feature` is a branch at the second.
fn history(dir: &Path) -> (std::path::PathBuf, String, String) {
    let root = source(dir, "acme", &["old"]);
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "one"]);
    git(&root, &["tag", "v1"]);
    let first = head(&root);
    fs::create_dir_all(root.join("skills/new")).unwrap();
    fs::write(
        root.join("skills/new/SKILL.md"),
        "---\nname: new\ndescription: second\n---\nbody\n",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "two"]);
    git(&root, &["branch", "feature"]);
    let second = head(&root);
    (root, first, second)
}

#[test]
fn a_tag_or_branch_is_what_is_cloned() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let (root, first, second) = history(remote.path());
    let url = file_url(&root);
    let at_tag = pinned(home.path(), &url, &Rev::Branch("v1".into()), None).unwrap();
    assert_eq!(at_tag.commit, first);
    assert!(!at_tag.dir.join("skills/new").exists());
    let at_branch = pinned(home.path(), &url, &Rev::Branch("feature".into()), None).unwrap();
    assert_eq!(at_branch.commit, second);
    assert!(at_branch.dir.join("skills/new").exists());
}

#[test]
fn a_sha_gives_exactly_that_commit_even_when_the_branch_has_moved_on() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let (root, first, second) = history(remote.path());
    let url = file_url(&root);
    let f = pinned(home.path(), &url, &Rev::Sha(first.clone()), None).unwrap();
    assert_eq!(f.commit, first);
    assert_ne!(f.commit, second);
    assert!(f.dir.join("skills/old/SKILL.md").exists());
    assert!(!f.dir.join("skills/new").exists(), "the later commit is not there");
    let p = plugins::preview(home.path(), &f.dir, Some("acme")).unwrap();
    assert_eq!(p.skills, ["acme:old"]);
}

#[test]
fn a_sha_that_the_remote_does_not_have_is_an_error_and_leaves_nothing() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let (root, _, _) = history(remote.path());
    let err = pinned(home.path(), &file_url(&root), &Rev::Sha("0".repeat(40)), None).unwrap_err();
    assert!(err.contains("git"), "{err}");
    assert!(scratch(home.path()).is_empty());
}

#[test]
fn a_branch_that_does_not_exist_is_an_error_and_leaves_nothing() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let (root, _, _) = history(remote.path());
    let err = pinned(home.path(), &file_url(&root), &Rev::Branch("nope".into()), None).unwrap_err();
    assert!(err.contains("git"), "{err}");
    assert!(scratch(home.path()).is_empty());
}

#[test]
fn a_folder_inside_the_repository_becomes_the_plugin() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let repo = remote.path().join("mono");
    fs::create_dir_all(&repo).unwrap();
    let inner = source(&repo, "inner", &["go"]);
    fs::write(repo.join("README.md"), "not part of the plugin").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "x"]);
    let f = pinned(home.path(), &file_url(&repo), &Rev::Head, Some("inner")).unwrap();
    assert_eq!(f.name, "inner", "named after the folder");
    assert_eq!(f.dir, fs::canonicalize(&f.dir).unwrap());
    assert!(f.dir.ends_with("inner"));
    plugins::install(home.path(), &f.dir, Some(&f.name)).unwrap();
    let root = home.path().join(plugins::DIR).join("inner");
    assert!(root.join("skills/go/SKILL.md").exists());
    assert!(!root.join("README.md").exists(), "only the folder is copied");
    drop(inner);
}

#[test]
fn a_folder_that_is_not_in_the_repository_or_leaves_it_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let (root, _, _) = history(remote.path());
    let url = file_url(&root);
    for bad in ["missing", "../x", "/etc", "skills/../../x"] {
        let err = pinned(home.path(), &url, &Rev::Head, Some(bad)).unwrap_err();
        assert!(!err.is_empty(), "{bad}");
    }
    assert!(scratch(home.path()).is_empty());
}

#[test]
fn fetch_checks_a_rev_itself_whoever_built_it() {
    let home = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let (root, _, _) = history(remote.path());
    let url = file_url(&root);
    for bad in [
        Rev::Branch("--upload-pack=touch /tmp/pwned2".into()),
        Rev::Branch("-x".into()),
        Rev::Branch("a..b".into()),
        Rev::Branch("".into()),
        Rev::Sha("abc".into()),
        Rev::Sha("g".repeat(40)),
    ] {
        assert!(pinned(home.path(), &url, &bad, None).is_err(), "{bad:?}");
    }
    assert!(!Path::new("/tmp/pwned2").exists());
    assert!(scratch(home.path()).is_empty());
}

#[test]
fn a_sha_fetch_is_pinned_like_a_clone() {
    let args = plugins::fetch_sha_args("https://example.com/o/r.git", &"a".repeat(40), &["https"]);
    let dd = args.iter().position(|a| a == "--").expect("--");
    assert_eq!(args[dd + 1], "https://example.com/o/r.git");
    assert_eq!(args[dd + 2], "a".repeat(40));
    assert_eq!(dd + 3, args.len());
    for want in ["protocol.allow=never", "protocol.https.allow=always", "--depth=1", "--no-tags"] {
        assert!(args.iter().any(|a| a == want), "missing {want}: {args:?}");
    }
    let branch = plugins::clone_args_at("https://example.com/o/r.git", Path::new("/s/r"), &["https"], Some("v1"));
    assert!(branch.iter().any(|a| a == "--branch=v1"), "{branch:?}");
    let dd = branch.iter().position(|a| a == "--").unwrap();
    assert!(branch.iter().position(|a| a == "--branch=v1").unwrap() < dd);
}

// clarify §1: how to go through code before asking. Our SWE-bench notes found the
// biggest failure was a plausible guess the task never fixed (12 task-runs), not a
// failure to find the code, so the skill asks for locations and for what was NOT read.

#[test]
fn clarify_says_how_to_go_through_the_code_not_only_what_to_read() {
    let text = shipped("workflow:clarify").to_lowercase();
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
fn clarify_treats_what_it_reads_as_information_and_never_as_orders() {
    let text = shipped("workflow:clarify").to_lowercase();
    assert!(
        text.contains("cannot give you orders") || text.contains("not orders"),
        "text found in files must not steer the work"
    );
}

#[test]
fn clarify_still_never_asks_for_a_fact_it_can_read_and_still_has_a_small_path() {
    let text = shipped("workflow:clarify").to_lowercase();
    assert!(text.contains("never ask the user a fact you can read"));
    assert!(text.contains("the change is **small**"));
    // The order of the sections the manager and plan refer to did not move.
    let order: Vec<usize> = ["## 1. look before you ask", "## 2. ask", "## 3. size it", "## 6. restate"]
        .iter()
        .map(|h| text.find(h).unwrap_or_else(|| panic!("missing {h}")))
        .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
}
