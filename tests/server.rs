//! The per-user forge server (ticket #3, ADR 0001): one process owns spaces and
//! shells, reachable over a Unix socket.
//!
//! Every test drives a real server with a real client and real panes. No
//! mocked sockets: the assertions are on screen text read through the server,
//! like a TUI client would see it.

use std::time::{Duration, Instant};

use forge::pane::Snapshot;
use forge::server::{Client, ServerError, serve, socket_path};

fn client(dir: &std::path::Path) -> Client {
    Client::new(dir)
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Poll until the pane's screen satisfies `done`.
async fn wait_for(
    client: &Client,
    space: &str,
    pane: &str,
    done: impl Fn(&str) -> bool,
    want: &str,
) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = client
            .snapshot(space, pane, 0)
            .await
            .expect("snapshot reads");
        if done(&snap.screen) {
            return snap;
        }
        assert!(
            Instant::now() < deadline,
            "screen never showed {want:?}; last screen:\n{}",
            snap.screen
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Poll until the pane's screen contains `want`.
async fn wait_for_screen(client: &Client, space: &str, pane: &str, want: &str) -> Snapshot {
    wait_for(client, space, pane, |screen| screen.contains(want), want).await
}

#[tokio::test]
async fn create_a_space_list_it_create_a_pane_type_and_read_the_screen() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = within("create space", client.create_space("/tmp"))
        .await
        .unwrap();
    let spaces = within("list spaces", client.list_spaces()).await.unwrap();
    assert_eq!(spaces.len(), 1);
    assert_eq!(spaces[0].id, space);
    assert_eq!(spaces[0].folder, "/tmp");

    let pane = within(
        "create pane",
        client.create_pane(&space, "sh", vec![], 24, 80),
    )
    .await
    .unwrap();

    within(
        "send input",
        client.send_input(&space, &pane, "echo hello\n"),
    )
    .await
    .unwrap();
    let snap = within(
        "hello on screen",
        wait_for(
            &client,
            &space,
            &pane,
            |screen| {
                // The terminal echoes the typing too ("echo hello" contains
                // "hello"), so wait for the command's own output line.
                screen.lines().any(|l| l.trim() == "hello")
            },
            "a line reading hello",
        ),
    )
    .await;
    assert!(
        snap.screen.lines().any(|l| l.trim() == "hello"),
        "unexpected screen:\n{}",
        snap.screen
    );
}

#[tokio::test]
async fn a_pane_keeps_running_after_its_client_disconnects() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();

    let space = client(dir.path()).create_space("/tmp").await.unwrap();
    let pane = client(dir.path())
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    client(dir.path())
        .send_input(&space, &pane, "echo still-here\n")
        .await
        .unwrap();
    // The first client is gone: each request is its own connection, so
    // dropping it disconnects everything it held.
    drop(client(dir.path()));

    let later = Client::new(dir.path());
    let snap = within(
        "screen after reconnect",
        wait_for_screen(&later, &space, &pane, "still-here"),
    )
    .await;
    assert!(snap.screen.contains("still-here"));
    let spaces = later.list_spaces().await.unwrap();
    assert!(spaces[0].panes.iter().any(|p| p.id == pane && p.running));
}

#[tokio::test]
async fn closing_the_last_space_stops_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec!["-c".into(), "sleep 30".into()], 24, 80)
        .await
        .unwrap();
    client.close_pane(&space, &pane).await.unwrap();
    client.close_space(&space, false).await.unwrap();

    within("server shutdown", server.shutdown()).await;
    assert!(
        !socket_path(dir.path()).exists(),
        "the socket must go away with the server"
    );
    let error = client.list_spaces().await.unwrap_err();
    assert!(is_not_running(&error), "{error}");
}

#[tokio::test]
async fn closing_a_space_with_live_shells_needs_force() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec!["-c".into(), "sleep 30".into()], 24, 80)
        .await
        .unwrap();

    let error = client.close_space(&space, false).await.unwrap_err();
    assert!(error.to_string().contains("live"), "{error}");
    // The space is still there.
    assert_eq!(client.list_spaces().await.unwrap().len(), 1);
    // Force closes it.
    client.close_space(&space, true).await.unwrap();
}

#[tokio::test]
async fn shutdown_with_live_shells_needs_force() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec!["-c".into(), "sleep 30".into()], 24, 80)
        .await
        .unwrap();

    let error = client.shutdown(false).await.unwrap_err();
    assert!(error.to_string().contains("live"), "{error}");
    client.shutdown(true).await.unwrap();
}

#[tokio::test]
async fn status_reports_pid_spaces_and_panes() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let status = client.status().await.unwrap();
    assert_eq!(status.pid, std::process::id());
    assert_eq!((status.spaces, status.panes), (0, 0));

    let space = client.create_space("/tmp").await.unwrap();
    client
        .create_pane(&space, "sh", vec!["-c".into(), "sleep 30".into()], 24, 80)
        .await
        .unwrap();
    let status = client.status().await.unwrap();
    assert_eq!((status.spaces, status.panes), (1, 1));
}

#[tokio::test]
async fn a_dead_server_refuses_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let client = client(dir.path());

    // No file at all.
    let error = client.list_spaces().await.unwrap_err();
    assert!(is_not_running(&error), "{error}");

    // A socket file with nobody behind it is the same answer, not a hang.
    std::fs::write(socket_path(dir.path()), "").unwrap();
    let error = client.list_spaces().await.unwrap_err();
    assert!(is_not_running(&error), "{error}");
}

#[tokio::test]
async fn a_leftover_socket_from_a_crash_does_not_block_a_new_server() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(socket_path(dir.path()), "left by a crash").unwrap();
    let _server = serve(dir.path()).unwrap();
    client(dir.path()).list_spaces().await.unwrap();
}

#[tokio::test]
async fn bad_requests_are_errors_not_a_dead_server() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    // Unknown ids.
    for error in [
        client.snapshot("space-9", "pane-9", 0).await.unwrap_err(),
        client
            .send_input("space-9", "pane-9", "hi")
            .await
            .unwrap_err(),
        client.close_pane("space-9", "pane-9").await.unwrap_err(),
        client.close_space("space-9", false).await.unwrap_err(),
    ] {
        assert!(error.to_string().contains("no such space"), "{error}");
    }

    // A pane with nowhere to draw.
    let space = client.create_space("/tmp").await.unwrap();
    let error = client
        .create_pane(&space, "sh", vec![], 0, 80)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("row"), "{error}");

    // Junk on the socket does not kill the server.
    let mut stream = tokio::net::UnixStream::connect(socket_path(dir.path()))
        .await
        .unwrap();
    use tokio::io::AsyncWriteExt;
    for junk in [b"not json\n".as_slice(), b"{\"reply\":", b"\xff\xfe\n"] {
        stream.write_all(junk).await.unwrap();
    }
    drop(stream);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(client.list_spaces().await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_socket_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let mode = std::fs::metadata(socket_path(dir.path()))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "a socket anyone can write to is a remote control for anyone"
    );
}

fn is_not_running(error: &ServerError) -> bool {
    error.to_string().contains("not running")
}
