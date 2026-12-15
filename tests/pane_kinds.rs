//! Pane kinds observed through the server (ticket #10): a shell at a prompt is
//! a shell, a foreground child is a command, a tree with a listening port is
//! a server with its port, a program from the agent-name table is an agent,
//! and a label from the starting agent overrides detection.
//!
//! Real server, real client, real panes. No mocked sockets.

use std::time::{Duration, Instant};

use forge::pane_kinds::{PaneKind, PaneKindInfo, PaneState};
use forge::server::{Client, serve};

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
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

#[tokio::test]
async fn shell_at_a_prompt_is_a_shell() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = within("create space", client.create_space("/tmp"))
        .await
        .unwrap();
    let pane = within(
        "create pane",
        client.create_pane(&space, "sh", vec![], 24, 80),
    )
    .await
    .unwrap();

    let found = within(
        "shell kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Shell,
            "shell",
        ),
    )
    .await;
    assert_eq!(found.state, PaneState::Running);
    assert_eq!(found.port, None);
}

#[tokio::test]
async fn foreground_child_is_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sleep", vec!["30".into()], 24, 80)
        .await
        .unwrap();

    let found = within(
        "command kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Command,
            "command",
        ),
    )
    .await;
    assert_eq!(found.state, PaneState::Running);
}

#[tokio::test]
async fn listener_is_a_server_with_its_port() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    // An ephemeral port nobody else can take between our bind and the pane's.
    let port = {
        let bound = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        bound.local_addr().unwrap().port()
    };

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(
            &space,
            "python3",
            vec!["-m".into(), "http.server".into(), port.to_string()],
            24,
            80,
        )
        .await
        .unwrap();

    let found = within(
        "server kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Server && p.port == Some(port),
            &format!("server on port {port}"),
        ),
    )
    .await;
    assert_eq!(found.port, Some(port));
}

#[tokio::test]
async fn program_named_like_an_agent_is_an_agent() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    // A renamed binary is matched by name: copy `sleep` to a file called
    // `codex` (in the default agent-name table) and run that path.
    let bin = dir.path().join("codex");
    std::fs::copy("/bin/sleep", &bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(
            &space,
            &bin.display().to_string(),
            vec!["30".into()],
            24,
            80,
        )
        .await
        .unwrap();

    let found = within(
        "agent kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Agent,
            "agent",
        ),
    )
    .await;
    assert_eq!(found.label, None);
}

#[tokio::test]
async fn label_overrides_detection() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    // Sanity: without a label this is a shell.
    within(
        "shell kind",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Shell,
            "shell",
        ),
    )
    .await;

    client
        .set_pane_label(&space, &pane, "worker")
        .await
        .unwrap();
    let found = within(
        "labelled agent",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Agent && p.label.as_deref() == Some("worker"),
            "labelled agent",
        ),
    )
    .await;
    assert_eq!(found.kind, PaneKind::Agent);

    // Clearing the label returns to observation.
    client.set_pane_label(&space, &pane, "").await.unwrap();
    within(
        "shell again",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.kind == PaneKind::Shell && p.label.is_none(),
            "shell",
        ),
    )
    .await;
}

#[tokio::test]
async fn exited_pane_reports_exited() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "true", vec![], 24, 80)
        .await
        .unwrap();

    let found = within(
        "exited state",
        wait_for_kind(
            &client,
            &space,
            &pane,
            |p| p.state == PaneState::Exited,
            "exited",
        ),
    )
    .await;
    assert_eq!(found.state, PaneState::Exited);
}

#[tokio::test]
async fn kinds_and_labels_need_a_real_pane() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let error = client.pane_kinds("space-9").await.unwrap_err();
    assert!(error.to_string().contains("no such space"), "{error}");
    let error = client
        .set_pane_label(&space, "pane-9", "worker")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no such pane"), "{error}");
}
