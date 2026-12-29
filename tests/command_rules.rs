//! The person's `bash` rules (`security::commands`): what they match, that they
//! only ever tighten, and that a file nobody can read stops the run.

use std::sync::{Arc, Mutex};

use forge::agent::events::{ApprovalChoice, EventPayload};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::security::commands::CommandRules;
use forge::security::permissions::{
    ApprovalFuture, ApprovalRequest, Approver, PermissionDecision, PermissionMode,
};
use forge::security::settings::{self, FILE, Permissions};
use forge::session::{EventLog, MemoryLog};
use forge::tools::bash::Bash;
use forge::tools::registry::ToolRegistry;
use serde_json::json;

fn rules(deny: &[&str], ask: &[&str]) -> CommandRules {
    let own = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    CommandRules::new(&own(deny), &own(ask)).unwrap()
}

fn denied(rule: &str, command: &str) -> bool {
    matches!(
        rules(&[rule], &[]).tighten(PermissionDecision::Allow, command),
        PermissionDecision::Deny { .. }
    )
}

#[test]
fn a_rule_finds_its_command_however_it_is_written() {
    for (rule, command) in [
        ("git push --force", "git push --force"),
        ("git push --force", "git push origin main --force"),
        ("git push --force", "git -C /repo push --force=true"),
        ("rm -rf", "rm -rf build"),
        ("rm -rf", "rm -fr build"),
        ("rm -rf", "rm -r -f build"),
        ("rm -rf", "rm -rfv build"),
        ("rm -rf", "/bin/rm -rf build"),
        ("rm -rf", "r\\m -r'f' build"),
        ("npm publish", "NODE_ENV=x npm publish"),
        ("mkfs*", "mkfs.ext4 /dev/sda1"),
        ("git push +*", "git push origin +main"),
        ("find -delete", "find . -name x -delete"),
    ] {
        assert!(denied(rule, command), "{rule} should match {command}");
    }
}

#[test]
fn a_rule_looks_inside_compound_wrapped_and_nested_commands() {
    for command in [
        "cd /tmp && rm -rf x",
        "ls; rm -rf x",
        "true || rm -rf x",
        "ls 2>&1 | rm -rf x",
        "sleep 1 & rm -rf x",
        "ls\nrm -rf x",
        "rm \\\n  -rf x",
        "(rm -rf x)",
        "echo \"$(rm -rf x)\"",
        "echo `rm -rf x`",
        "sudo rm -rf x",
        "timeout 5 rm -rf x",
        "ls | xargs rm -rf",
        "find . -exec rm -rf {} +",
        "if true; then rm -rf x; fi",
        "for f in *; do rm -rf $f; done",
        "bash -c 'rm -rf x'",
        "sudo bash -lc \"cd /tmp && rm -rf x\"",
        "eval 'rm -rf x'",
        "cat <<E\ndon't\nE\nrm -rf x",
    ] {
        assert!(denied("rm -rf", command), "should match: {command}");
    }
}

#[test]
fn a_rule_leaves_other_commands_alone() {
    for (rule, command) in [
        ("rm -rf", "rm -r build"),
        ("rm -rf", "rm notes.txt"),
        ("rm -rf", "echo 'rm -rf x'"),
        ("rm -rf", "grep -rf patterns rm"),
        ("rm -rf", "ls # rm -rf x"),
        ("rm -rf", "git commit -m 'stop using rm -rf; use trash'"),
        ("git push --force", "git push --force-with-lease"),
        ("git push --force", "git push origin main"),
        ("git push", "git status && echo push"),
        ("sudo", "grep -rn sudo docs"),
        ("npm publish", "npm run publish-docs"),
    ] {
        assert!(!denied(rule, command), "{rule} should not match {command}");
    }
}

/// The two limits the module comment admits to, so nobody mistakes this for a
/// sandbox, and so a change in either is noticed.
#[test]
fn a_rule_reads_text_so_it_can_be_fooled_and_can_match_too_much() {
    assert!(!denied("rm -rf", "$(echo cm0gLXJm | base64 -d) x"));
    assert!(denied("git push", "git stash push"));
}

#[test]
fn rules_only_tighten_and_deny_beats_ask() {
    let both = rules(&["git push --force"], &["git push"]);
    let ask = || PermissionDecision::Ask {
        reason: "mode".into(),
    };
    let deny = || PermissionDecision::Deny {
        reason: "plan mode is read-only".into(),
    };
    assert!(matches!(
        both.tighten(PermissionDecision::Allow, "git push"),
        PermissionDecision::Ask { reason } if reason.contains("git push")
    ));
    assert!(matches!(
        both.tighten(ask(), "git push --force"),
        PermissionDecision::Deny { .. }
    ));
    assert_eq!(both.tighten(deny(), "git push"), deny());
    assert_eq!(both.tighten(ask(), "ls"), ask());
    assert_eq!(
        CommandRules::default().tighten(PermissionDecision::Allow, "rm -rf /"),
        PermissionDecision::Allow
    );
}

fn load(json: &str) -> Result<Permissions, String> {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, json).unwrap();
    settings::load(home.path())
}

#[test]
fn no_file_is_no_rules_and_a_good_file_loads() {
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(settings::load(empty.path()), Ok(Permissions::default()));
    let loaded = load(r#"{"bash":{"deny":["git push --force"],"ask":["rm -rf"]}}"#).unwrap();
    assert_eq!(loaded.commands, rules(&["git push --force"], &["rm -rf"]));
    assert!(loaded.confine.is_none(), "confinement is asked for by name");
    let confine = load(r#"{"bash":{"confine":{}}}"#).unwrap().confine.unwrap();
    assert!(!confine.network, "no network unless allowed");
}

#[test]
fn a_file_that_cannot_be_used_is_an_error_not_no_rules() {
    for json in [
        "{ nope",
        r#"{"bash":{"denny":["rm -rf"]}}"#,
        r#"{"Bash":{"deny":["rm -rf"]}}"#,
        r#"{"bash":{"deny":"rm -rf"}}"#,
        r#"{"bash":{"deny":[" "]}}"#,
        r#"{"bash":{"confine":true}}"#,
        r#"{"bash":{"confine":{"netwrok":true}}}"#,
    ] {
        let error = load(json).unwrap_err();
        assert!(error.contains("permissions.json"), "{error}");
    }
}

/// Answers yes to everything and keeps the reasons it was given.
#[derive(Default)]
struct Yes(Mutex<Vec<String>>);

impl Approver for Yes {
    fn ask(&self, request: ApprovalRequest) -> ApprovalFuture<'_> {
        self.0.lock().unwrap().push(request.reason);
        Box::pin(async { ApprovalChoice::Allow })
    }
}

/// One `touch made` through the real loop. Returns the reasons asked, the
/// result's error, and whether the file was made.
async fn touch(mode: PermissionMode, rules: CommandRules) -> (Vec<String>, Option<String>, bool) {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("bash", json!({"command": "touch made"})),
        says("done"),
    ]));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Bash)).unwrap();
    let mut config = RunConfig::new("fake-1", dir.path().to_path_buf());
    config.mode = mode;
    config.command_rules = rules;
    let approver = Arc::new(Yes::default());
    let runtime =
        Runtime::new(provider, Arc::new(registry), config).with_approver(approver.clone());
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    runtime
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    let error = log.events().iter().find_map(|e| match &e.payload {
        EventPayload::ToolResult { error, .. } => Some(error.clone()),
        _ => None,
    });
    let asked = approver.0.lock().unwrap().clone();
    (asked, error.unwrap(), dir.path().join("made").exists())
}

#[cfg(unix)]
#[tokio::test]
async fn bypass_runs_a_command_unasked_unless_an_ask_rule_names_it() {
    let bypass = PermissionMode::Bypass;
    let (asked, _, made) = touch(bypass, CommandRules::default()).await;
    assert!(asked.is_empty() && made);

    let (asked, _, made) = touch(bypass, rules(&[], &["touch"])).await;
    assert_eq!(asked, ["matches your rule \"touch\""]);
    assert!(made);
}

#[cfg(unix)]
#[tokio::test]
async fn a_denied_command_never_runs_and_nobody_is_asked_in_any_mode() {
    for mode in [
        PermissionMode::Work,
        PermissionMode::Auto,
        PermissionMode::Bypass,
    ] {
        let (asked, error, made) = touch(mode, rules(&["touch"], &[])).await;
        assert!(asked.is_empty() && !made, "{mode:?}");
        assert!(error.unwrap().contains("the user's rule \"touch\""));
    }
}

/// One command in the loop with a sub-agent's setting: its questions are
/// answered for it. Returns the answers in the log, the error, and whether the
/// command ran. A real sub-agent has no `bash` yet, so this is the only way in.
#[cfg(unix)]
async fn as_worker(
    mode: PermissionMode,
    rules: CommandRules,
    command: &str,
) -> (Vec<forge::agent::events::ApprovalChoice>, String, bool) {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("bash", json!({ "command": command })),
        says("done"),
    ]));
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(Bash)).unwrap();
    let mut config = RunConfig::new("fake-1", dir.path().to_path_buf());
    config.mode = mode;
    config.command_rules = rules;
    config.auto_allow = true;
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    Runtime::new(provider, Arc::new(registry), config)
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    let mut answers = Vec::new();
    let mut said = String::new();
    for event in log.events() {
        match &event.payload {
            EventPayload::ApprovalDecision { decision, .. } => answers.push(*decision),
            EventPayload::ToolResult { error, .. } => said = error.clone().unwrap_or_default(),
            _ => {}
        }
    }
    (answers, said, dir.path().join("made").exists())
}

#[cfg(unix)]
#[tokio::test]
async fn nobody_says_yes_for_a_worker_to_what_a_person_should_see() {
    use forge::agent::events::ApprovalChoice::{Allow, Deny};
    // The folder is not a repository, so `git push` could not send anything.
    for mode in [PermissionMode::Work, PermissionMode::Auto] {
        for command in [
            "touch made; git push",
            "touch made; cat .env",
            "touch made; $TOOL --now",
            "touch made; rm -f other",
        ] {
            let (answers, said, made) = as_worker(mode, rules(&[], &[]), command).await;
            assert_eq!((answers, made), (vec![Deny], false), "{mode:?} {command}");
            assert!(said.contains("sub-agent"), "{said}");
        }
    }
    // The person's own `ask` rule means "ask me", in every mode.
    for mode in [
        PermissionMode::Work,
        PermissionMode::Auto,
        PermissionMode::Bypass,
    ] {
        let (answers, _, made) = as_worker(mode, rules(&[], &["touch"]), "touch made").await;
        assert_eq!((answers, made), (vec![Deny], false), "{mode:?}");
    }
    // Ordinary work is still answered for it, or needs no answer.
    let (answers, _, made) = as_worker(PermissionMode::Work, rules(&[], &[]), "touch made").await;
    assert_eq!((answers, made), (vec![Allow], true));
    let (answers, _, made) = as_worker(PermissionMode::Auto, rules(&[], &[]), "touch made").await;
    assert_eq!((answers, made), (vec![], true));
}
