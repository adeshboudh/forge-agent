//! The pane's formatted screen for the TUI (ticket #6): colours and cursor,
//! not only plain text. Real server, real client, real panes.

use std::time::{Duration, Instant};

use forge::server::{Client, serve};

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn wait_for(
    client: &Client,
    space: &str,
    pane: &str,
    done: impl Fn(&str) -> bool,
    want: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = client
            .snapshot(space, pane, 0)
            .await
            .expect("snapshot reads");
        if done(&snap.screen) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "screen never showed {want:?}; last screen:\n{}",
            snap.screen
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn formatted_carries_colours_cursor_and_text_together() {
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

    within(
        "coloured output",
        client.send_input(
            &space,
            &pane,
            "printf '\\033[31mred\\033[0m plain\\n'; sleep 5\n",
        ),
    )
    .await
    .unwrap();
    within(
        "red on screen",
        wait_for(
            &client,
            &space,
            &pane,
            // The echo contains the same words, so wait for the command's
            // own output line, like the server tests do.
            |s| s.lines().any(|l| l.trim() == "red plain"),
            "a line reading red plain",
        ),
    )
    .await;

    let drawn = within("formatted", client.formatted(&space, &pane))
        .await
        .unwrap();
    assert!(!drawn.rows.is_empty(), "no rows");
    assert!(
        (drawn.cursor.0 as usize) < drawn.rows.len(),
        "cursor row off screen: {:?} in {} rows",
        drawn.cursor,
        drawn.rows.len()
    );
    let flat: String = drawn
        .rows
        .iter()
        .flat_map(|row| row.iter().map(|c| c.text.clone()))
        .collect::<Vec<_>>()
        .join("");
    assert!(flat.contains("red"), "plain text missing in:\n{flat}");
    assert!(flat.contains("plain"), "second word missing in:\n{flat}");
    let coloured = drawn
        .rows
        .iter()
        .flat_map(|row| row.iter())
        .any(|c| !matches!(c.fg, forge::pane::TermColor::Default));
    assert!(coloured, "no coloured cell in:\n{flat}");
}

#[tokio::test]
async fn formatted_on_the_alternate_screen_has_no_history_but_has_a_picture() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    client
        .send_input(&space, &pane, "printf '\\033[?1049h\\033[Halt'; sleep 5\n")
        .await
        .unwrap();
    within(
        "alt screen",
        wait_for(&client, &space, &pane, |s| s == "alt", "alt"),
    )
    .await;

    let drawn = client.formatted(&space, &pane).await.unwrap();
    let flat: String = drawn
        .rows
        .iter()
        .flat_map(|row| row.iter().map(|c| c.text.clone()))
        .collect::<Vec<_>>()
        .join("");
    assert!(flat.contains("alt"), "alt screen missing in formatted");
    let plain = client.snapshot(&space, &pane, 50).await.unwrap();
    assert!(
        plain.scrollback.is_empty(),
        "alt screen must have no history"
    );
}

#[tokio::test]
async fn plain_snapshot_still_reads_text_without_colours() {
    let dir = tempfile::tempdir().unwrap();
    let _server = serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    client
        .send_input(
            &space,
            &pane,
            "printf '\\033[31mred\\033[0m plain'; sleep 5\n",
        )
        .await
        .unwrap();
    within(
        "plain",
        wait_for(&client, &space, &pane, |s| s.contains("plain"), "plain"),
    )
    .await;
    let plain = client.snapshot(&space, &pane, 0).await.unwrap();
    assert!(
        !plain.screen.contains('\u{1b}'),
        "escape leaked into plain text"
    );
}
