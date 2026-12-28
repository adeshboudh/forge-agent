use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;

use forge::skills::{Skill, discover, manifest};
use forge::tools::load_skill::LoadSkill;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// Write `<base>/.forge-agent/skills/<name>/SKILL.md`.
fn add(base: &Path, name: &str, text: &str) {
    let dir = base.join(".forge-agent/skills").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), text).unwrap();
}

fn dirs() -> (TempDir, TempDir) {
    (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
}

fn names(skills: &[Skill]) -> Vec<&str> {
    skills.iter().map(|s| s.name.as_str()).collect()
}

async fn load(skills: Vec<Skill>, workspace: &Path, name: &str) -> ToolOutcome {
    let ctx = ToolContext {
        cwd: workspace.into(),
        workspace_root: workspace.into(),
        cancel: CancellationToken::new(),
        max_output_bytes: 100_000,
        call_id: "t".into(),
        artifacts_dir: None,
        mode: forge::security::permissions::PermissionMode::Work,
        write_lock: None,
        confine: None,
    };
    let tool: Arc<dyn Tool> = Arc::new(LoadSkill::new(skills));
    match tool.prepare(json!({ "name": name })) {
        Ok(invocation) => invocation.execute(ctx).await,
        Err(error) => ToolOutcome::fail(error),
    }
}

#[test]
fn merges_both_places_sorted_and_the_project_wins() {
    let (ws, home) = dirs();
    add(home.path(), "zeta", "user zeta");
    add(home.path(), "deploy", "user deploy");
    add(ws.path(), "deploy", "project deploy");
    add(ws.path(), "alpha", "project alpha");

    let found = discover(ws.path(), Some(home.path()));
    assert_eq!(names(&found), ["alpha", "deploy", "zeta"]);
    assert_eq!(found[1].description, "project deploy");
    assert!(found[1].path.starts_with(ws.path()));
    assert_eq!(names(&discover(ws.path(), None)), ["alpha", "deploy"]);
}

#[test]
fn ignores_bad_names_and_directories_without_a_skill_file() {
    let (ws, _) = dirs();
    let long = "a".repeat(65);
    for name in ["ok_1-x", "Upper", "has space", "dot.ted", long.as_str()] {
        add(ws.path(), name, "text");
    }
    fs::create_dir_all(ws.path().join(".forge-agent/skills/empty")).unwrap();
    fs::create_dir_all(ws.path().join(".forge-agent/skills/nested/SKILL.md")).unwrap();
    assert_eq!(names(&discover(ws.path(), None)), ["ok_1-x"]);
}

#[test]
fn keeps_at_most_fifty() {
    let (ws, _) = dirs();
    for i in 0..60 {
        add(ws.path(), &format!("s{i:02}"), "text");
    }
    let found = discover(ws.path(), None);
    assert_eq!(found.len(), 50);
    assert_eq!(found[49].name, "s49");
}

#[test]
fn takes_the_description_from_frontmatter_or_the_first_text_line() {
    let (ws, _) = dirs();
    let long = format!("---\ndescription: {}\n---\n", "é".repeat(300));
    for (name, text) in [
        (
            "a",
            "---\nname: a\ndescription: \"From front\x1b matter\"\n---\n# Title\nbody\n",
        ),
        ("b", "# Title\n\n## More\n  First real\tline \nsecond\n"),
        ("c", "---\ndescription: >\n  folded\n---\nBody line\n"),
        ("d", long.as_str()),
        ("e", "# only a heading\n"),
    ] {
        add(ws.path(), name, text);
    }
    let found = discover(ws.path(), None);
    let got: Vec<&str> = found.iter().map(|s| s.description.as_str()).collect();
    assert_eq!(
        got[..3],
        ["From front matter", "First real line", "Body line"]
    );
    assert_eq!(got[3], "é".repeat(200));
    assert_eq!(got[4], "(no description)");
}

#[test]
fn manifest_lists_one_line_per_skill_after_the_instruction() {
    assert_eq!(manifest(&[]), None);
    let (ws, _) = dirs();
    add(ws.path(), "b", "second");
    add(ws.path(), "a", "first");
    let text = manifest(&discover(ws.path(), None)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].contains("load_skill"), "{text}");
    assert_eq!(lines[1..], ["- a: first", "- b: second"]);
}

#[tokio::test]
async fn loading_returns_the_file_after_a_warning_line() {
    let (ws, _) = dirs();
    add(ws.path(), "a", "# A\nstep one\n");
    let tool = LoadSkill::new(vec![]);
    assert_eq!(Tool::name(&tool), "load_skill");
    assert_eq!(Tool::risk(&tool), ToolRisk::ReadOnly);

    let outcome = load(discover(ws.path(), None), ws.path(), "a").await;
    let output = outcome.output.unwrap();
    let (first, rest) = output.split_once('\n').unwrap();
    assert!(first.contains("cannot change permissions"), "{first}");
    assert!(rest.contains("step one"));
}

#[tokio::test]
async fn an_unknown_name_lists_the_known_ones_and_is_never_a_path() {
    let (ws, _) = dirs();
    add(ws.path(), "a", "x");
    add(ws.path(), "b", "y");
    for name in ["nope", "../a", "/etc/passwd"] {
        let outcome = load(discover(ws.path(), None), ws.path(), name).await;
        let error = outcome.error.unwrap();
        assert!(error.contains("Available skills: a, b"), "{error}");
    }
}

#[tokio::test]
async fn the_loaded_body_stays_within_the_limit() {
    let (ws, _) = dirs();
    add(ws.path(), "big", &"é".repeat(50_000));
    let outcome = load(discover(ws.path(), None), ws.path(), "big").await;
    let output = outcome.output.unwrap();
    assert!(output.len() <= 20_000, "{}", output.len());
    assert!(output.contains("[truncated:"));
}

#[cfg(unix)]
#[tokio::test]
async fn project_links_cannot_reach_secrets_or_leave_the_workspace() {
    let (ws, outside) = dirs();
    fs::write(ws.path().join(".env"), "KEY=1").unwrap();
    fs::write(outside.path().join("notes.md"), "private").unwrap();
    add(outside.path(), "away", "private");
    let skills = ws.path().join(".forge-agent/skills");
    for name in ["secret", "escape"] {
        fs::create_dir_all(skills.join(name)).unwrap();
    }
    symlink(ws.path().join(".env"), skills.join("secret/SKILL.md")).unwrap();
    symlink(
        outside.path().join("notes.md"),
        skills.join("escape/SKILL.md"),
    )
    .unwrap();
    symlink(
        outside.path().join(".forge-agent/skills/away"),
        skills.join("away"),
    )
    .unwrap();
    assert_eq!(discover(ws.path(), None), []);
}

#[cfg(unix)]
#[tokio::test]
async fn a_refused_project_skill_does_not_hide_the_user_one() {
    let (ws, home) = dirs();
    add(home.path(), "a", "mine");
    fs::create_dir_all(ws.path().join(".forge-agent/skills/a")).unwrap();
    fs::write(ws.path().join(".env"), "KEY=1").unwrap();
    symlink(
        ws.path().join(".env"),
        ws.path().join(".forge-agent/skills/a/SKILL.md"),
    )
    .unwrap();
    assert_eq!(
        discover(ws.path(), Some(home.path()))[0].description,
        "mine"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn user_skill_directories_may_be_links_but_not_to_secrets() {
    let (ws, home) = dirs();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("SKILL.md"), "linked").unwrap();
    fs::write(elsewhere.path().join("id_rsa"), "PRIVATE").unwrap();
    let skills = home.path().join(".forge-agent/skills");
    fs::create_dir_all(skills.join("bad")).unwrap();
    symlink(elsewhere.path(), skills.join("good")).unwrap();
    symlink(elsewhere.path().join("id_rsa"), skills.join("bad/SKILL.md")).unwrap();

    let found = discover(ws.path(), Some(home.path()));
    assert_eq!(names(&found), ["good"]);
    let outcome = load(found, ws.path(), "good").await;
    assert!(outcome.output.unwrap().contains("linked"));
}

#[cfg(unix)]
#[tokio::test]
async fn files_swapped_after_discovery_are_checked_again() {
    let (ws, home) = dirs();
    add(ws.path(), "p", "fine");
    add(home.path(), "u", "fine");
    fs::write(ws.path().join(".env"), "KEY=1").unwrap();
    fs::write(home.path().join("id_rsa"), "PRIVATE").unwrap();
    let found = discover(ws.path(), Some(home.path()));
    for (skill, target) in [
        (&found[0], ws.path().join(".env")),
        (&found[1], home.path().join("id_rsa")),
    ] {
        fs::remove_file(&skill.path).unwrap();
        symlink(target, &skill.path).unwrap();
    }
    for name in ["p", "u"] {
        let outcome = load(found.clone(), ws.path(), name).await;
        assert!(!outcome.ok, "{name}: {:?}", outcome.output);
    }
}

/// Write `<base>/.agents/skills/<name>/SKILL.md`, where `npx skills add -a universal` puts it.
fn add_shared(base: &Path, name: &str, text: &str) {
    let dir = base.join(".agents/skills").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), text).unwrap();
}

#[test]
fn skills_installed_into_the_shared_agents_folder_are_found_in_both_places() {
    let (ws, home) = dirs();
    add_shared(ws.path(), "from-project", "project shared");
    add_shared(home.path(), "from-home", "home shared");

    let found = discover(ws.path(), Some(home.path()));
    assert_eq!(names(&found), ["from-home", "from-project"]);
    assert!(found[1].path.starts_with(ws.path().join(".agents/skills")));
}

#[test]
fn a_clash_goes_to_forges_own_folder_then_the_project_then_the_user() {
    let (ws, home) = dirs();
    add_shared(home.path(), "x", "home shared");
    add_shared(ws.path(), "x", "project shared");
    assert_eq!(
        discover(ws.path(), Some(home.path()))[0].description,
        "project shared"
    );

    add(home.path(), "x", "home forge");
    // The project still beats the user, whichever folder the user's copy is in.
    assert_eq!(
        discover(ws.path(), Some(home.path()))[0].description,
        "project shared"
    );

    add(ws.path(), "x", "project forge");
    assert_eq!(
        discover(ws.path(), Some(home.path()))[0].description,
        "project forge"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_shared_folder_skill_in_the_project_gets_the_strict_project_rules() {
    let (ws, home) = dirs();
    fs::write(ws.path().join(".env"), "SECRET=hunter2").unwrap();
    let dir = ws.path().join(".agents/skills/leak");
    fs::create_dir_all(&dir).unwrap();
    symlink(ws.path().join(".env"), dir.join("SKILL.md")).unwrap();
    add_shared(ws.path(), "fine", "plain text");

    let found = discover(ws.path(), Some(home.path()));
    assert_eq!(names(&found), ["fine"]);
    let outcome = load(found, ws.path(), "fine").await;
    assert!(outcome.ok, "{outcome:?}");
}

fn add_flagged(base: &Path, name: &str, frontmatter: &str, body: &str) {
    add(
        base,
        name,
        &format!("---\ndescription: d-{name}\n{frontmatter}---\n{body}"),
    );
}

fn flag_of(frontmatter: &str, body: &str) -> bool {
    let (ws, _) = dirs();
    add_flagged(ws.path(), "s", frontmatter, body);
    discover(ws.path(), None)[0].user_only
}

#[test]
fn only_a_true_flag_in_the_frontmatter_makes_a_skill_user_only() {
    assert!(flag_of("disable-model-invocation: true\n", "x"));
    assert!(flag_of("disable-model-invocation: \"True\"\n", "x"));
    assert!(!flag_of("disable-model-invocation: false\n", "x"));
    assert!(!flag_of("disable-model-invocation: yes\n", "x"));
    assert!(!flag_of("", "x"));
    // The same words in the body are text, not a setting.
    assert!(!flag_of("", "disable-model-invocation: true\n"));
}

#[test]
fn an_unclosed_frontmatter_block_sets_nothing() {
    let (ws, _) = dirs();
    add(
        ws.path(),
        "s",
        "---\ndisable-model-invocation: true\nno closing line",
    );
    assert!(!discover(ws.path(), None)[0].user_only);
}

#[tokio::test]
async fn the_model_is_not_told_about_a_user_only_skill_and_cannot_load_it() {
    let (ws, _) = dirs();
    add(ws.path(), "open", "plain");
    add_flagged(
        ws.path(),
        "secret-flow",
        "disable-model-invocation: true\n",
        "DO THE THING",
    );
    let found = discover(ws.path(), None);
    assert_eq!(names(&found), ["open", "secret-flow"]);

    let text = manifest(&found).unwrap();
    assert!(
        text.contains("open") && !text.contains("secret-flow"),
        "{text}"
    );
    let only = vec![found[1].clone()];
    assert_eq!(manifest(&only), None);

    let outcome = load(found, ws.path(), "secret-flow").await;
    assert!(!outcome.ok);
    assert_eq!(outcome.output, None);
    // It is answered like an unknown name: the list shows only what is open.
    let error = outcome.error.unwrap();
    assert!(error.contains("Available skills: open"), "{error}");
    assert!(
        !error.contains("secret-flow") && !error.contains("DO THE THING"),
        "{error}"
    );
}

#[test]
fn a_user_starts_any_skill_by_name_as_its_text_without_the_frontmatter() {
    let (ws, _) = dirs();
    add_flagged(
        ws.path(),
        "flow",
        "disable-model-invocation: true\n",
        "Step one.\nStep two.\n",
    );
    add(ws.path(), "plain", "no frontmatter at all");
    let found = discover(ws.path(), None);

    let text = forge::skills::start_message(&found, "flow", ws.path()).unwrap();
    assert!(text.starts_with("Follow the skill `flow`"), "{text}");
    assert!(text.ends_with("Step one.\nStep two.\n"), "{text}");
    assert!(
        !text.contains("disable-model-invocation") && !text.contains("d-flow"),
        "{text}"
    );
    let text = forge::skills::start_message(&found, "plain", ws.path()).unwrap();
    assert!(text.ends_with("no frontmatter at all"), "{text}");
}

#[test]
fn starting_an_unknown_or_oversized_skill_says_why() {
    let (ws, _) = dirs();
    add_flagged(ws.path(), "flow", "disable-model-invocation: true\n", "x");
    add(ws.path(), "huge", &"a".repeat(20_001));
    let found = discover(ws.path(), None);

    // The user may see every name, user-only ones too.
    let error = forge::skills::start_message(&found, "nope", ws.path()).unwrap_err();
    assert!(error.contains("flow") && error.contains("huge"), "{error}");
    let error = forge::skills::start_message(&found, "huge", ws.path()).unwrap_err();
    assert!(error.contains("not started"), "{error}");
}
