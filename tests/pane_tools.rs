//! Agent pane tools (ticket #7): the main agent drives panes in its own space.
//!
//! Every test drives a real server with a real client, a fake provider and
//! real panes. No mocked sockets: the assertions are on screen text read
//! through the server and on the agent event trace, like the TUI sees it.
//!
//! Pane ids are counters from a fresh server, so the first pane created is
//! always `pane-1`. The fake provider scripts below rely on that instead of
//! learning ids at runtime.

use std::sync::Arc;
use std::time::Duration;

use forge::agent::events::{Event, EventPayload, StopReason};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::server::{Client, serve_with_fake};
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
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Poll `subscribe` until the run ends, returning every event seen. Approves
/// every approval it meets, so tests about something else are not blocked by the
/// prompt that `pane_*` programs now raise in both work and full mode; the tests
/// about permissions answer the prompt themselves (`approval_id`).
async fn follow(client: &Client, session: &str) -> Vec<Event> {
    let mut seen = Vec::new();
    within("run to end", async {
        loop {
            let (events, done) = client.subscribe(session, seen.len() as u64).await.unwrap();
            for event in &events {
                if let EventPayload::ApprovalRequired { id, .. } = &event.payload {
                    let _ = client.approve_session(session, id, true).await;
                }
            }
            seen.extend(events);
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    seen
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

async fn approval_id(client: &Client, session: &str) -> String {
    within("approval to appear", async {
        loop {
            let (events, _) = client.subscribe(session, 0).await.unwrap();
            if let Some(id) = events
                .iter()
                .filter_map(|e| match &e.payload {
                    EventPayload::ApprovalRequired { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .next()
            {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
}

#[tokio::test]
async fn pane_read_shows_the_pane_and_needs_no_approval() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("pane_read", json!({"pane": "pane-1", "tail_lines": 20})),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    client
        .send_input(&space, "pane-1", "echo pane-marker-1\n")
        .await
        .unwrap();

    let session = client
        .start_session(params("read it", Some(space), None, "/tmp"))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    eprintln!("trace: {}", types(&events).join(" "));
    // Reads need no approval: no approval.required/decision in the trace.
    assert!(!types(&events).contains(&"approval.required".to_owned()));
    let out = results(&events);
    assert_eq!(out.len(), 1);
    assert!(out[0].0, "{out:?}");
    assert!(
        out[0].1.contains("pane-marker-1"),
        "the model sees what the person sees: {out:?}"
    );
    assert!(matches!(
        &events.last().unwrap().payload,
        EventPayload::RunEnd {
            reason: StopReason::FinalResponse
        }
    ));
}

#[tokio::test]
async fn the_old_pty_tools_are_gone_from_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("pty_start", json!({"command": "echo hi"})),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();

    let session = client
        .start_session(params("go", Some(space), None, "/tmp"))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    let out = results(&events);
    assert_eq!(out.len(), 1);
    assert!(!out[0].0, "{out:?}");
    assert!(out[0].1.contains("Unknown tool"), "{out:?}");
}

#[tokio::test]
async fn pane_send_asks_in_work_and_full_and_is_denied_in_plan() {
    // Work: asks, then runs once approved. The trace shows the permission.
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "pane_send",
            json!({"pane": "pane-1", "text": "echo sent-by-agent\n"}),
        ),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();

    let session = client
        .start_session(params(
            "type it",
            Some(space.clone()),
            Some("work".into()),
            "/tmp",
        ))
        .await
        .unwrap();
    // Let the 2-second typing window from `create_pane` setup (no person
    // input here) pass before the agent writes: nothing to wait on, since no
    // person typed. Approve as soon as the question appears.
    let need = approval_id(&client, &session).await;
    client.approve_session(&session, &need, true).await.unwrap();
    let events = follow(&client, &session).await;
    eprintln!("work trace: {}", types(&events).join(" "));
    assert!(types(&events).contains(&"approval.required".to_owned()));
    assert!(types(&events).contains(&"approval.decision".to_owned()));
    let out = results(&events);
    assert!(out[0].0, "{out:?}");
    let snap = client.snapshot(&space, "pane-1", 0).await.unwrap();
    assert!(snap.screen.contains("sent-by-agent"), "{}", snap.screen);

    // Plan: forbidden, no question asked, the tool never runs.
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("pane_send", json!({"pane": "pane-1", "text": "echo no\n"})),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    let session = client
        .start_session(params("type it", Some(space), Some("plan".into()), "/tmp"))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    eprintln!("plan trace: {}", types(&events).join(" "));
    assert!(!types(&events).contains(&"approval.required".to_owned()));
    let out = results(&events);
    assert!(!out[0].0, "{out:?}");
    assert!(out[0].1.contains("Permission denied"), "{out:?}");

    // Full: still asks, like `bash` (a pane can run anything the person can).
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "pane_send",
            json!({"pane": "pane-1", "text": "echo full-allowed\n"}),
        ),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    let session = client
        .start_session(params(
            "type it",
            Some(space.clone()),
            Some("full".into()),
            "/tmp",
        ))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    eprintln!("full trace: {}", types(&events).join(" "));
    assert!(types(&events).contains(&"approval.required".to_owned()));
    let out = results(&events);
    assert!(out[0].0, "{out:?}");
    let snap = client.snapshot(&space, "pane-1", 0).await.unwrap();
    assert!(snap.screen.contains("full-allowed"), "{}", snap.screen);
}

#[tokio::test]
async fn the_agent_cannot_touch_another_spaces_pane() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("pane_read", json!({"pane": "pane-2"})),
        calls_tool(
            "pane_send",
            json!({"pane": "pane-2", "text": "echo evil\n"}),
        ),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());

    let mine = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&mine, "sh", vec![], 24, 80)
        .await
        .unwrap();
    let other = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&other, "sh", vec![], 24, 80)
        .await
        .unwrap();

    let session = client
        .start_session(params(
            "snoop",
            Some(mine.clone()),
            Some("full".into()),
            "/tmp",
        ))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    let out = results(&events);
    assert_eq!(out.len(), 2);
    for (ok, text) in &out {
        assert!(!ok, "{out:?}");
        assert!(text.contains("pane-2"), "{out:?}");
        assert!(
            !text.contains(&other),
            "must not leak the other space: {out:?}"
        );
    }
    let _ = mine;
}

#[tokio::test]
async fn person_typing_blocks_the_agent_write_and_it_can_retry() {
    let dir = tempfile::tempdir().unwrap();
    // The first write lands inside the grace window and is refused; the agent
    // waits out the window with a (read-only) pane_wait, then retries the
    // same write in the same space and succeeds.
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "pane_send",
            json!({"pane": "pane-1", "text": "echo agent-retry\n"}),
        ),
        calls_tool("pane_wait", json!({"pane": "pane-1", "timeout_ms": 2300})),
        calls_tool(
            "pane_send",
            json!({"pane": "pane-1", "text": "echo agent-retry\n"}),
        ),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();

    // The person types; the agent writes inside 2 seconds of that keystroke.
    client
        .send_input(&space, "pane-1", "echo person-was-here\n")
        .await
        .unwrap();
    let session = client
        .start_session(params(
            "type now",
            Some(space.clone()),
            Some("full".into()),
            "/tmp",
        ))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    let out = results(&events);
    assert_eq!(out.len(), 3, "{out:?}");
    assert!(!out[0].0, "{out:?}");
    assert!(out[0].1.contains("typing"), "{out:?}");
    assert!(out[0].1.contains("retry"), "{out:?}");
    assert!(out[1].0 && out[1].1.contains("timed out"), "{out:?}");
    assert!(out[2].0, "{out:?}");
    let snap = client.snapshot(&space, "pane-1", 0).await.unwrap();
    assert!(snap.screen.contains("agent-retry"), "{}", snap.screen);
}

#[tokio::test]
async fn pane_wait_reports_pattern_quiet_and_timeout() {
    // Pattern: already on screen from the person's command.
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "pane_wait",
            json!({"pane": "pane-1", "pattern": "wait-marker", "timeout_ms": 5000}),
        ),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    client
        .send_input(&space, "pane-1", "echo wait-marker\n")
        .await
        .unwrap();
    let session = client
        .start_session(params("wait", Some(space), None, "/tmp"))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    let out = results(&events);
    assert!(out[0].0, "{out:?}");
    assert!(out[0].1.contains("pattern"), "{out:?}");

    // Quiet: a pane sitting at a prompt goes quiet quickly.
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "pane_wait",
            json!({"pane": "pane-1", "quiet_ms": 400, "timeout_ms": 5000}),
        ),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let session = client
        .start_session(params("wait", Some(space), None, "/tmp"))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    let out = results(&events);
    assert!(out[0].0, "{out:?}");
    assert!(out[0].1.contains("quiet"), "{out:?}");

    // Timeout: a pattern that never arrives and no quiet watch.
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool(
            "pane_wait",
            json!({"pane": "pane-1", "pattern": "never-appears-xyz", "timeout_ms": 600}),
        ),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    let session = client
        .start_session(params("wait", Some(space), None, "/tmp"))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    let out = results(&events);
    assert!(out[0].0, "{out:?}");
    assert!(out[0].1.contains("timed out"), "{out:?}");
}

#[tokio::test]
async fn create_split_close_and_list_cover_the_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(FakeProvider::new(vec![
        calls_tool("pane_create", json!({"program": "sh", "args": []})),
        calls_tool("pane_list", json!({})),
        calls_tool(
            "pane_split",
            json!({"pane": "pane-1", "program": "sh", "args": []}),
        ),
        calls_tool("pane_close", json!({"pane": "pane-2"})),
        calls_tool("pane_list", json!({})),
        says("done"),
    ]));
    let _server = serve_with_fake(dir.path(), provider).unwrap();
    let client = Client::new(dir.path());
    let space = client.create_space("/tmp").await.unwrap();

    let session = client
        .start_session(params(
            "manage panes",
            Some(space.clone()),
            Some("full".into()),
            "/tmp",
        ))
        .await
        .unwrap();
    let events = follow(&client, &session).await;
    eprintln!("trace: {}", types(&events).join(" "));
    let out = results(&events);
    assert_eq!(out.len(), 5, "{out:?}");
    assert!(out[0].0 && out[0].1.contains("pane-1"), "{out:?}");
    assert!(out[1].0 && out[1].1.contains("pane-1"), "{out:?}");
    assert!(out[2].0 && out[2].1.contains("pane-2"), "{out:?}");
    assert!(out[3].0, "{out:?}");
    assert!(out[4].0 && !out[4].1.contains("pane-2"), "{out:?}");
    // The server agrees with the model's last listing.
    let spaces = client.list_spaces().await.unwrap();
    let mine = spaces.iter().find(|s| s.id == space).unwrap();
    assert_eq!(mine.panes.len(), 1, "{mine:?}");
}
