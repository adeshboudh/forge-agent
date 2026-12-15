//! The workspace chat pane (ticket #8), driven as the real `forge` binary in
//! a pseudo-terminal. Assertions are on the rendered screen text plus the
//! server for sessions and event ordering (the trace is printed, since
//! ordering is what is taught).

#[allow(dead_code, reason = "this test does not use the mock model server")]
mod support;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use forge::server::Client;
use support::tty::Tty;

fn state_dir(home: &Path) -> PathBuf {
    home.join(".forge-agent")
}

struct StopOnDrop {
    home: PathBuf,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = std::process::Command::new(env!("CARGO_BIN_EXE_forge"))
            .arg("server")
            .arg("stop")
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .output();
    }
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn space_for(client: &Client, folder: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let spaces = client.list_spaces().await.expect("list spaces");
        if let Some(space) = spaces.iter().find(|s| s.folder == folder) {
            return space.id.clone();
        }
        assert!(Instant::now() < deadline, "no space for {folder}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn answer(text: &str) -> (u16, String) {
    let body = serde_json::json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": text}}]});
    (200, body.to_string())
}

fn runs(command: &str) -> (u16, String) {
    let args = serde_json::json!({ "command": command }).to_string();
    let body = serde_json::json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1",
        "type": "function", "function": {"name": "bash", "arguments": args}}]}}]});
    (200, body.to_string())
}

async fn current_session(client: &Client, space: &str) -> String {
    within("session", async {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let spaces = client.list_spaces().await.expect("list spaces");
            if let Some(current) = spaces
                .iter()
                .find(|s| s.id == space)
                .and_then(|s| s.current_session.clone())
            {
                return current;
            }
            assert!(Instant::now() < deadline, "no current session");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
}

async fn follow(client: &Client, session: &str) -> Vec<forge::agent::events::Event> {
    let mut seen = Vec::new();
    within("run to end", async {
        loop {
            let (events, done) = client.subscribe(session, seen.len() as u64).await.unwrap();
            seen.extend(events);
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    seen
}

async fn focus_chat(tty: &mut Tty) {
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"h");
    tokio::time::sleep(Duration::from_millis(300)).await;
}

async fn quit(tty: &mut Tty) {
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn chat_streams_a_reply_as_the_first_pane() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mock = support::serve(vec![answer("STREAM-ANSWER")]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "k")],
        &[],
    );
    // The workspace chrome plus the chat pane.
    tty.wait_for("chat").await;
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;

    // Focus the chat (left of the shell): prefix h.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"h");
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Type a message and send it.
    tty.send(b"hello chat\r");
    // The reply streams into the pane.
    tty.wait_for("STREAM-ANSWER").await;

    // Event trace for ordering, like the server tests print.
    let session = within("session", async {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let spaces = client.list_spaces().await.expect("list spaces");
            if let Some(current) = spaces
                .iter()
                .find(|s| s.id == space)
                .and_then(|s| s.current_session.clone())
            {
                return current;
            }
            assert!(Instant::now() < deadline, "no current session");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let mut seen = Vec::new();
    within("run to end", async {
        loop {
            let (events, done) = client.subscribe(&session, seen.len() as u64).await.unwrap();
            seen.extend(events);
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let trace = forge::chat_pane::trace_types(&seen);
    eprintln!("trace: {trace}");
    assert!(trace.contains("run.start"), "{trace}");
    assert!(trace.contains("user.message"), "{trace}");
    assert!(trace.contains("assistant.message"), "{trace}");
    assert!(trace.contains("run.end"), "{trace}");

    quit(&mut tty).await;
}

#[tokio::test]
async fn chat_approves_a_tool_call_and_shows_the_result() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mock = support::serve(vec![runs("touch ran-marker"), answer("DONE-APPROVED")]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "k")],
        &[],
    );
    tty.wait_for("chat").await;
    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    focus_chat(&mut tty).await;

    tty.send(b"please run it\r");
    tty.wait_for("approve").await;
    assert!(
        !home.path().join("ran-marker").exists(),
        "nothing runs unapproved"
    );
    tty.send(b"y\r");
    tty.wait_for("DONE-APPROVED").await;
    assert!(home.path().join("ran-marker").exists());

    let session = current_session(&client, &space).await;
    let seen = follow(&client, &session).await;
    let trace = forge::chat_pane::trace_types(&seen);
    eprintln!("approval trace: {trace}");
    let q = trace.find("approval.required").expect("{trace}");
    let d = trace.find("approval.decision").expect("{trace}");
    let r = trace.find("tool.result").expect("{trace}");
    let a = trace.rfind("assistant.message").expect("{trace}");
    assert!(q < d && d < r && r < a, "{trace}");

    quit(&mut tty).await;
}

#[tokio::test]
async fn chat_denies_with_a_reason_and_queues_it_for_the_next_turn() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mock = support::serve(vec![runs("touch never-marker"), answer("AFTER-DENY")]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "k")],
        &[],
    );
    tty.wait_for("chat").await;
    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    focus_chat(&mut tty).await;

    tty.send(b"please run it\r");
    tty.wait_for("approve").await;
    tty.send(b"use /tmp instead\r");
    tty.wait_for("AFTER-DENY").await;
    assert!(
        !home.path().join("never-marker").exists(),
        "denied call never ran"
    );

    let session = current_session(&client, &space).await;
    let seen = follow(&client, &session).await;
    let trace = forge::chat_pane::trace_types(&seen);
    eprintln!("deny trace: {trace}");
    let text = serde_json::to_string(&seen).unwrap();
    assert!(text.contains("use /tmp instead"), "{trace}");

    quit(&mut tty).await;
}

#[tokio::test]
async fn chat_supports_help_new_logout_and_ctrl_c() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mock = support::serve(vec![answer("FIRST-ANSWER"), answer("SECOND-ANSWER")]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "k")],
        &[],
    );
    tty.wait_for("chat").await;
    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    focus_chat(&mut tty).await;

    tty.send(b"/help\r");
    tty.wait_for("/new").await;
    tty.wait_for("/connect").await;

    tty.send(b"first question\r");
    tty.wait_for("FIRST-ANSWER").await;
    let first = current_session(&client, &space).await;

    tty.send(b"/new\r");
    tty.wait_for("new session").await;
    tty.send(b"second question\r");
    tty.wait_for("SECOND-ANSWER").await;
    let second = current_session(&client, &space).await;
    assert_ne!(first, second, "a new session id");
    let spaces = client.list_spaces().await.unwrap();
    let info = spaces.iter().find(|s| s.id == space).unwrap();
    assert!(
        info.previous_sessions.contains(&first),
        "old stays resumable: {:?}",
        info.previous_sessions
    );

    tty.send(b"/logout\r");
    tty.wait_for("stored").await;

    tty.send(&[0x03]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(b"/help\r");
    tty.wait_for("commands").await;

    quit(&mut tty).await;
}

#[tokio::test]
async fn first_run_without_a_key_opens_connect_without_echoing_it() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = Tty::forge(home.path(), &[], &[]);
    tty.wait_for("chat").await;
    tty.wait_for("/connect").await;
    focus_chat(&mut tty).await;

    tty.send(b"1\r");
    tty.wait_for("API key").await;
    let secret = "sk-live-testkey-0123456789abcdef";
    tty.send(format!("{secret}\r").as_bytes());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !tty.screen().contains(secret),
        "the key was echoed:\n{}",
        tty.screen()
    );
    tty.send(&[0x03]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(b"/help\r");
    tty.wait_for("commands").await;

    quit(&mut tty).await;
}

#[tokio::test]
async fn chat_pane_splits_and_closes_without_killing_the_session() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mock = support::serve(vec![answer("STILL-HERE")]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "k")],
        &[],
    );
    tty.wait_for("chat").await;
    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    focus_chat(&mut tty).await;

    tty.send(b"hello\r");
    tty.wait_for("STILL-HERE").await;
    let session = current_session(&client, &space).await;

    // Split the chat pane itself (prefix v): a shell appears beside it.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"v");
    within("split", async {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let spaces = client.list_spaces().await.unwrap();
            let tab = spaces
                .iter()
                .find(|s| s.id == space)
                .and_then(|s| s.focused_tab.clone())
                .unwrap();
            let layout = client.get_layout(&space, &tab).await.unwrap();
            if layout.panes.len() == 3 {
                return;
            }
            assert!(Instant::now() < deadline, "no split: {layout:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    // Back to the chat (focus left) and close it (prefix x).
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"h");
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"x");
    within("closed", async {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let spaces = client.list_spaces().await.unwrap();
            let tab = spaces
                .iter()
                .find(|s| s.id == space)
                .and_then(|s| s.focused_tab.clone())
                .unwrap();
            let layout = client.get_layout(&space, &tab).await.unwrap();
            if layout.panes.len() == 2
                && layout
                    .panes
                    .iter()
                    .all(|p| p.kind == forge::server::PaneKind::Shell)
            {
                return;
            }
            assert!(Instant::now() < deadline, "chat not closed: {layout:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    // The session outlives its pane: still current and replayable.
    let spaces = client.list_spaces().await.unwrap();
    let current = spaces
        .iter()
        .find(|s| s.id == space)
        .and_then(|s| s.current_session.clone())
        .expect("session survives its pane");
    assert_eq!(current, session);
    let seen = follow(&client, &session).await;
    assert!(seen.iter().any(|e| matches!(
        &e.payload,
        forge::agent::events::EventPayload::AssistantMessage { .. }
    )));

    quit(&mut tty).await;
}

#[tokio::test]
async fn ctrl_c_cancels_the_run_without_closing_the_app() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mock = support::serve(vec![runs("sleep 5"), answer("NEVER")]).await;
    let mut tty = Tty::forge(
        home.path(),
        &[("FORGE_BASE_URL", &mock.url), ("MODEL_API_KEY", "k")],
        &[],
    );
    tty.wait_for("chat").await;
    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    focus_chat(&mut tty).await;

    tty.send(b"run it\r");
    tty.wait_for("approve").await;
    tty.send(b"y\r");
    // The tool is running; Ctrl-C in the chat cancels the run, not the app.
    tokio::time::sleep(Duration::from_millis(500)).await;
    tty.send(&[0x03]);
    tty.wait_for("Cancelled").await;
    // Still alive: help works and quit is clean.
    tty.send(b"/help\r");
    tty.wait_for("commands").await;

    let session = current_session(&client, &space).await;
    let seen = follow(&client, &session).await;
    let trace = forge::chat_pane::trace_types(&seen);
    eprintln!("cancel trace: {trace}");
    assert!(trace.contains("run.end"), "{trace}");

    quit(&mut tty).await;
}

#[tokio::test]
async fn resume_model_and_context_window_flags_stay_in_the_workspace() {
    // The old chat honoured these; now the workspace does. A bogus resume id
    // still opens the workspace (the error surfaces in status, not as a
    // fallback to the old chat).
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = Tty::forge(
        home.path(),
        &[("MODEL_API_KEY", "k")],
        &[
            "--resume",
            "no-such",
            "--model",
            "m",
            "--context-window",
            "1234",
        ],
    );
    tty.wait_for("chat").await;
    tty.wait_for("prefix").await;
    quit(&mut tty).await;
}
