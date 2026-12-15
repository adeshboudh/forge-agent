//! Ticket #5: spaces, tabs and the pane tree, through the real client protocol.
//!
//! Every test drives a real server with real PTYs. No mocked sockets.

use std::time::{Duration, Instant};

use forge::server::{Client, LayoutInfo, serve};
use forge::tree::Direction;

fn client(dir: &std::path::Path) -> Client {
    Client::new(dir)
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), future)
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
) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = client
            .snapshot(space, pane, 0)
            .await
            .expect("snapshot reads");
        if done(&snap.screen) {
            return snap.screen;
        }
        assert!(
            Instant::now() < deadline,
            "screen never showed {want:?}; last screen:\n{}",
            snap.screen
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_screen(client: &Client, space: &str, pane: &str, want: &str) -> String {
    wait_for(client, space, pane, |screen| screen.contains(want), want).await
}

async fn layout(client: &Client, space: &str, tab: &str) -> LayoutInfo {
    within("get layout", client.get_layout(space, tab))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_space_starts_with_one_focused_tab() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = within("create space", client.create_space("/tmp"))
        .await
        .unwrap();
    let spaces = within("list spaces", client.list_spaces()).await.unwrap();
    let info = spaces.iter().find(|s| s.id == space).unwrap();
    assert_eq!(info.tabs.len(), 1, "a space opens with one tab");
    assert_eq!(info.focused_tab, Some(info.tabs[0].id.clone()));
}

#[tokio::test]
async fn split_resize_focus_and_close_work_through_the_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let tab = client.create_tab(&space).await.unwrap();
    client.focus_tab(&space, &tab).await.unwrap();

    // First pane goes into the empty tab via the legacy op.
    let first = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    // Splitting the focused pane focuses the new one.
    let (second, split) = client
        .split_pane(
            &space,
            &tab,
            &first,
            Direction::Vertical,
            0.5,
            "sh",
            vec![],
            "c1",
        )
        .await
        .unwrap();

    let shown = layout(&client, &space, &tab).await;
    assert_eq!(shown.panes.len(), 2);
    assert_eq!(shown.focused.as_deref(), Some(second.as_str()));
    assert!(shown.panes.iter().any(|p| p.focused && p.id == second));

    // Resize moves the border: the left pane grows.
    client
        .resize_split(&space, &tab, &split, 0.75, "c1")
        .await
        .unwrap();
    let shown = layout(&client, &space, &tab).await;
    let left = shown.panes.iter().find(|p| p.id == first).unwrap();
    let right = shown.panes.iter().find(|p| p.id == second).unwrap();
    assert!(
        left.cols > right.cols,
        "a 0.75 ratio should widen the first pane: {left:?} vs {right:?}"
    );

    // Focus moves back on request.
    client.focus_pane(&space, &tab, &first).await.unwrap();
    let shown = layout(&client, &space, &tab).await;
    assert_eq!(shown.focused.as_deref(), Some(first.as_str()));

    // Closing one pane leaves the tab with the other; closing the last
    // pane closes the tab.
    client.close_pane(&space, &second).await.unwrap();
    let shown = layout(&client, &space, &tab).await;
    assert_eq!(shown.panes.len(), 1);
    client.close_pane(&space, &first).await.unwrap();
    let spaces = client.list_spaces().await.unwrap();
    let info = spaces.iter().find(|s| s.id == space).unwrap();
    assert!(
        !info.tabs.iter().any(|t| t.id == tab),
        "the emptied tab is gone"
    );
}

#[tokio::test]
async fn extreme_ratios_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let tab = client.create_tab(&space).await.unwrap();
    client.focus_tab(&space, &tab).await.unwrap();
    let first = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    let (_, split) = client
        .split_pane(
            &space,
            &tab,
            &first,
            Direction::Vertical,
            0.5,
            "sh",
            vec![],
            "c1",
        )
        .await
        .unwrap();
    for bad in [0.0, 0.05, 0.95, 1.5] {
        let error = client
            .resize_split(&space, &tab, &split, bad, "c1")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("ratio"), "{error}");
    }
}

#[tokio::test]
async fn two_spaces_on_one_folder_each_report_the_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let first = client.create_space("/tmp").await.unwrap();
    let second = client.create_space("/tmp").await.unwrap();
    let other = client.create_space("/var").await.unwrap();

    let spaces = client.list_spaces().await.unwrap();
    let info = |id: &str| spaces.iter().find(|s| s.id == id).unwrap();
    assert!(info(&first).overlaps.contains(&second));
    assert!(info(&second).overlaps.contains(&first));
    assert!(
        info(&other).overlaps.is_empty(),
        "a space alone on its folder reports nothing"
    );
}

#[tokio::test]
async fn a_second_client_taking_control_detaches_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let first = client(dir.path());
    let second = client(dir.path());

    assert_eq!(first.take_control("c1").await.unwrap(), None);
    // The first client waits for someone to take over.
    let watch = tokio::spawn({
        let first = client(dir.path());
        async move { first.watch_control("c1").await }
    });
    // Give the watch a moment to reach the server before the takeover.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let previous = second.take_control("c2").await.unwrap();
    assert_eq!(previous.as_deref(), Some("c1"));
    within("detach notice", watch)
        .await
        .unwrap()
        .expect("the old controller is told");

    // The old controller no longer sets sizes.
    let space = second.create_space("/tmp").await.unwrap();
    let error = first.set_size(&space, 24, 80, "c1").await.unwrap_err();
    assert!(
        error.to_string().contains("not the controlling client"),
        "{error}"
    );
    second.set_size(&space, 24, 80, "c2").await.unwrap();
}

#[tokio::test]
async fn a_space_holds_session_ids_as_plain_data() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    client.set_session(&space, "s1").await.unwrap();
    client.set_session(&space, "s2").await.unwrap();

    let spaces = client.list_spaces().await.unwrap();
    let info = spaces.iter().find(|s| s.id == space).unwrap();
    assert_eq!(info.current_session.as_deref(), Some("s2"));
    assert_eq!(info.previous_sessions, vec!["s1".to_owned()]);
}

#[tokio::test]
async fn panes_get_real_pty_sizes_from_the_layout() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let tab = client.create_tab(&space).await.unwrap();
    client.focus_tab(&space, &tab).await.unwrap();
    let first = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    let (second, _) = client
        .split_pane(
            &space,
            &tab,
            &first,
            Direction::Vertical,
            0.5,
            "sh",
            vec![],
            "c1",
        )
        .await
        .unwrap();
    client.set_size(&space, 24, 80, "c1").await.unwrap();
    let shown = layout(&client, &space, &tab).await;
    assert_eq!(shown.panes.len(), 2);

    // `stty size` asks the kernel, not our records, how big each PTY is.
    for pane in [first, second] {
        let want = shown.panes.iter().find(|p| p.id == pane).unwrap();
        let expect = format!("{} {}", want.rows, want.cols);
        client
            .send_input(&space, &pane, "stty size\n")
            .await
            .unwrap();
        let screen = wait_for_screen(&client, &space, &pane, &expect).await;
        assert!(
            screen.lines().any(|l| l.trim() == expect),
            "pane {} should be {expect}, screen:\n{screen}",
            pane
        );
    }
}

#[tokio::test]
async fn closing_the_last_tab_leaves_an_empty_space_behind() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = client(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let spaces = client.list_spaces().await.unwrap();
    let start: Vec<String> = spaces
        .iter()
        .find(|s| s.id == space)
        .unwrap()
        .tabs
        .iter()
        .map(|t| t.id.clone())
        .collect();
    for tab in start {
        client.close_tab(&space, &tab).await.unwrap();
    }
    let spaces = client.list_spaces().await.unwrap();
    let info = spaces.iter().find(|s| s.id == space).unwrap();
    assert!(info.tabs.is_empty());
    // The space itself survives until it is closed.
    client.close_space(&space, true).await.unwrap();
}
