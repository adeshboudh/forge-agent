//! Sub-agent panes (ticket #11): the main agent can start another agent program
//! in a pane. Such panes carry a permanent ungoverned marker, starting one
//! asks with a reason that names the agent, and agent writes there are never
//! refused for a person typing.
//!
//! Real server, real client, real panes, fake provider. No mocked sockets.

use std::sync::Arc;
use std::time::{Duration, Instant};

use forge::agent::events::{Event, EventPayload};
use forge::pane::InputSource;
use forge::pane_kinds::{PaneKind, PaneKindInfo};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::server::{Client, serve, serve_with_fake};
use forge::server_sessions::StartParams;
use serde_json::json;

fn params(prompt: &str, space: Option<String>, mode: Option<String>, cwd: &str) -> StartParams {
    StartParams {
        prompt: prompt.into(),
        resume: None,
        model: None,
        mode,
        context_window: None,
        cwd: cwd.into(),
        base_url: None,
        space,
    }
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// A fake agent program: a small shell script under the name `codex` (one of
/// the default agent-table names). It blocks in `sleep` so the pane outlives
/// the test, the way a real agent CLI would.
fn fake_agent(dir: &tempfile::TempDir) -> String {
    let path = dir.path().join("codex");
    std::fs::write(&path, "#!/bin/sh\nsleep 30\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path.display().to_string()
}

/// Poll `pane_kinds` until one entry for `pane` satisfies `done`.
async fn wait_for_kind(
    client: &Client,
    space: &str,
    pane: &str,
    done: impl Fn(&PaneKindInfo) -> bool,
    want: &str,
) -> PaneKindInfo {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let panes = client.pane_kinds(space).await.expect("pane kinds read");
        if let Some(found) = panes.iter().find(|p| p.pane == pane)
            && done(found)
        {
            return found.clone();
        }
        assert!(
            Instant::now() < deadline,
            "pane never became {want:?}; last kinds:\n{panes:?}",
            panes = client.pane_kinds(space).await.unwrap_or_default(),
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn types(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .map(|e| {
            serde_json::to_value(e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn results(events: &[Event]) -> Vec<(bool, String)> {
    events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult {
                ok, output, error, ..
            } => Some((
                *ok,
                output.clone().or_else(|| error.clone()).unwrap_or_default(),
            )),
            _ => None,
        })
        .collect()
}

fn approval_reasons(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ApprovalRequired { tool, reason, .. } => {
                Some((tool.clone(), reason.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn delegate_skill_ships_and_loads() {
    use forge::skills::discover;
    use forge::tools::load_skill::LoadSkill;
    use forge::tools::tool::{Tool, ToolContext};
    use tokio_util::sync::CancellationToken;

    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let found = discover(&root, None);
    let skill = found
        .iter()
        .find(|s| s.name == "delegate")
        .expect("delegate ships in .forge-agent/skills/delegate/SKILL.md");
    assert!(!skill.description.is_empty(), "{skill:?}");
    let ctx = ToolContext {
        cwd: root.clone(),
        workspace_root: root,
        cancel: CancellationToken::new(),
        max_output_bytes: 100_000,
        call_id: "t".into(),
        artifacts_dir: None,
    };
    let tool: Arc<dyn Tool> = Arc::new(LoadSkill::new(found));
    let invocation = tool.prepare(json!({ "name": "delegate" })).unwrap();
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(invocation.execute(ctx));
    let body = outcome.output.or(outcome.error).unwrap_or_default();
    assert!(body.contains("no reporting channel"), "{body}");
    assert!(body.lines().count() < 60, "the skill stays small");
}

#[tokio::test]
async fn observed_agent_pane_carries_a_permanent_marker() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());
    let codex = fake_agent(&dir);

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, &codex, vec![], 24, 80)
        .await
        .unwrap();

    // Observed, not labelled: the shell script runs under an agent-table name.
    let found = within(
        "agent kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Agent && p.ungoverned,
            "ungoverned agent",
        ),
    )
    .await;
    assert_eq!(found.label, None);
    assert_eq!(found.port, None);

    // The agents list (the server reply) shows the sub-agent pane.
    let panes = client.pane_kinds(&space).await.unwrap();
    assert!(
        panes
            .iter()
            .any(|p| p.pane == pane && p.kind == PaneKind::Agent && p.ungoverned),
        "agents list shows the sub-agent pane: {panes:?}"
    );

    // The marker is permanent: clearing the label does not remove it, and the
    // model has no tool that could (there is no label tool in its registry).
    client.set_pane_label(&space, &pane, "").await.unwrap();
    let panes = client.pane_kinds(&space).await.unwrap();
    let still = panes.iter().find(|p| p.pane == pane).unwrap();
    assert!(
        still.ungoverned,
        "marker survives label clearing: {still:?}"
    );
}

#[tokio::test]
async fn labelled_shell_pane_is_marked_ungoverned_forever() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    within(
        "shell kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Shell && !p.ungoverned,
            "plain shell",
        ),
    )
    .await;

    // The agent that started it labels it as a sub-agent: the kind flips and
    // the permanent marker sticks, even after the label is cleared again.
    client
        .set_pane_label(&space, &pane, "worker")
        .await
        .unwrap();
    within(
        "labelled agent",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Agent && p.ungoverned,
            "labelled sub-agent",
        ),
    )
    .await;
    client.set_pane_label(&space, &pane, "").await.unwrap();
    let panes = client.pane_kinds(&space).await.unwrap();
    assert!(
        panes.iter().any(|p| p.pane == pane && p.ungoverned),
        "marker survives: {panes:?}"
    );
}

#[tokio::test]
async fn starting_an_agent_asks_named_and_plan_forbids() {
    let dir = tempfile::tempdir().unwrap();
    let codex = fake_agent(&dir);
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("pane_run", json!({"program": codex, "args": []})),
        says("started"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();

    // Work: asks, names the ungovernable agent in the reason, then runs.
    let session = client
        .start_session(params(
            "start a helper",
            Some(space.clone()),
            Some("work".into()),
            "/tmp",
        ))
        .await
        .unwrap();
    let approval = within("approval to appear", async {
        loop {
            let (events, _) = client.subscribe(&session, 0).await.unwrap();
            if let Some(found) = approval_reasons(&events).into_iter().next() {
                break found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(approval.0, "pane_run");
    assert!(
        approval.1.contains("govern"),
        "the reason names the ungovernable agent: {:?}",
        approval.1
    );
    let (events, _) = client.subscribe(&session, 0).await.unwrap();
    let id = events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::ApprovalRequired { id, .. } => Some(id.clone()),
            _ => None,
        })
        .unwrap();
    client.approve_session(&session, &id, true).await.unwrap();
    let seen = within("run to end", async {
        loop {
            let (events, done) = client.subscribe(&session, 0).await.unwrap();
            if done {
                break events;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    eprintln!("work trace: {}", types(&seen).join(" "));
    let order: Vec<String> = types(&seen);
    let asked = order.iter().position(|t| t == "approval.required").unwrap();
    let decided = order.iter().position(|t| t == "approval.decision").unwrap();
    assert!(asked < decided, "the question comes before the answer");
    let out = results(&seen);
    assert!(out[0].0, "{out:?}");

    // Plan: forbidden with no question asked.
    let dir = tempfile::tempdir().unwrap();
    let codex = fake_agent(&dir);
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("pane_run", json!({"program": codex, "args": []})),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    let session = client
        .start_session(params(
            "start a helper",
            Some(space),
            Some("plan".into()),
            "/tmp",
        ))
        .await
        .unwrap();
    let seen = within("run to end", async {
        loop {
            let (events, done) = client.subscribe(&session, 0).await.unwrap();
            if done {
                break events;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    eprintln!("plan trace: {}", types(&seen).join(" "));
    assert!(!types(&seen).contains(&"approval.required".to_owned()));
    let out = results(&seen);
    assert!(!out[0].0, "{out:?}");
    assert!(out[0].1.contains("Permission denied"), "{out:?}");
}

#[tokio::test]
async fn agent_writes_reach_a_sub_agent_pane_while_a_shell_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());
    let codex = fake_agent(&dir);

    let space = client.create_space("/tmp").await.unwrap();
    let shell = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    let agent = client
        .create_pane(&space, &codex, vec![], 24, 80)
        .await
        .unwrap();
    // The marker lands even before the first kinds poll (set at creation) and
    // stays once the kind is observed after the pane started.
    within(
        "agent kind",
        wait_for_kind(
            &client,
            &space,
            &agent,
            |p| p.kind == PaneKind::Agent && p.ungoverned,
            "ungoverned agent",
        ),
    )
    .await;

    // The person is typing in both panes right now.
    client
        .send_input(&space, &shell, "echo person\n")
        .await
        .unwrap();
    client
        .send_input(&space, &agent, "echo person\n")
        .await
        .unwrap();

    // The plain shell refuses the agent's write; the sub-agent pane takes it.
    let error = client
        .send_input_as(&space, &shell, "echo agent\n", InputSource::Agent)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("typing"),
        "shell keeps the 2-second rule: {error}"
    );
    client
        .send_input_as(&space, &agent, "echo agent\n", InputSource::Agent)
        .await
        .expect("sub-agent panes are never refused for typing");
}

#[tokio::test]
async fn late_discovery_marks_the_pane_too() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());
    let codex = fake_agent(&dir);

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    within(
        "shell kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Shell && !p.ungoverned,
            "plain shell",
        ),
    )
    .await;

    // The shell turns into an agent after it started; discovery marks it.
    client
        .send_input(&space, &pane, &format!("exec {codex}\n"))
        .await
        .unwrap();
    within(
        "agent kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Agent && p.ungoverned,
            "late-discovered agent",
        ),
    )
    .await;

    // Still typing: the write lands anyway.
    client
        .send_input(&space, &pane, "echo person\n")
        .await
        .unwrap();
    client
        .send_input_as(&space, &pane, "echo agent\n", InputSource::Agent)
        .await
        .expect("late-discovered sub-agent panes are never refused");
}
