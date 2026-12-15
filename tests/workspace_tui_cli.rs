//! The single-screen workspace TUI (ticket #6), driven as the real `forge`
//! binary in a pseudo-terminal. Assertions are on the rendered screen text,
//! plus the server for which pane is focused (the screen shows a star, but a
//! star added to an old title can arrive in pieces, so the server pins it).

#[allow(dead_code, reason = "this test does not use the mock model server")]
mod support;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use forge::server::Client;
use support::tty::Tty;

fn state_dir(home: &Path) -> PathBuf {
    home.join(".forge-agent")
}

/// Stop the temp HOME's server when the test ends. Closing the TUI must not
/// stop anything by itself, so tests clean up explicitly.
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
    tokio::time::timeout(Duration::from_secs(15), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Poll the server until the focused tab's layout has a focused pane.
async fn focused_pane(client: &Client, space: &str) -> (String, String, Vec<String>) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let spaces = client.list_spaces().await.expect("list spaces");
        let info = spaces.iter().find(|s| s.id == space).expect("our space");
        if let Some(tab) = info
            .focused_tab
            .clone()
            .or_else(|| info.tabs.first().map(|t| t.id.clone()))
        {
            let layout = client.get_layout(space, &tab).await.expect("layout");
            if let Some(focused) = layout.focused.clone() {
                let panes = layout.panes.iter().map(|p| p.id.clone()).collect();
                return (tab, focused, panes);
            }
        }
        assert!(Instant::now() < deadline, "no focused pane in {info:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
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

async fn pane_shows(client: &Client, space: &str, pane: &str, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let snap = client.snapshot(space, pane, 0).await.expect("snapshot");
        if snap.screen.contains(want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "pane {pane} never showed {want:?}; last screen:\n{}",
            snap.screen
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn start(home: &Path) -> Tty {
    Tty::forge(home, &[], &[])
}

#[tokio::test]
async fn opens_on_the_folders_space_and_typing_reaches_the_shell() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    // The chrome: spaces list, the first tab and pane, the prefix hint.
    tty.wait_for("spaces").await;
    tty.wait_for("agents").await;
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    let (_, focused, _) = within("pane", focused_pane(&client, &space)).await;

    // Typing goes to the focused shell pane like a normal terminal.
    tty.send(b"echo helloTUI\r");
    within(
        "shell output",
        pane_shows(&client, &space, &focused, "helloTUI"),
    )
    .await;
    tty.wait_for("helloTUI").await;

    // Quit: prefix then q. The exit is clean.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn prefix_commands_open_a_tab_split_and_move_focus() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    within("pane", focused_pane(&client, &space)).await;

    // New tab: prefix c. A second tab appears in the tab bar; the new tab
    // starts with its own first shell pane.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"c");
    tty.wait_for("tab-2").await;
    let (tab, first, panes) = within("new tab", async {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (tab, focused, panes) = focused_pane(&client, &space).await;
            if panes.len() == 1 {
                return (tab, focused, panes);
            }
            assert!(
                Instant::now() < deadline,
                "new tab never settled: {panes:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert_eq!(panes.len(), 1, "the new tab starts with one pane");
    assert_eq!(panes[0], first);

    // Split it: prefix v. Poll the server for the second pane id (the title
    // of the tab's first pane already matches a "pane-N" needle).
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"v");
    let second = within("split", async {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (_, focused, panes) = focused_pane(&client, &space).await;
            if panes.len() == 2 {
                let new = panes.into_iter().find(|p| *p != first).unwrap();
                assert_eq!(focused, new, "the split focuses the new pane");
                return new;
            }
            assert!(Instant::now() < deadline, "the split never landed");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    tty.wait_for(&second).await;

    // What is typed lands in the focused pane.
    tty.send(b"echo FOCUS2\r");
    within("routed", pane_shows(&client, &space, &second, "FOCUS2")).await;
    tty.wait_for("FOCUS2").await;

    // Focus left: prefix h. The server pins the move; a marker proves the
    // typing follows it.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"h");
    let (_, now, _): (String, String, Vec<String>) = within("focus", async {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (_, focused, _) = focused_pane(&client, &space).await;
            if focused != second {
                return (tab.clone(), focused, vec![]);
            }
            assert!(Instant::now() < deadline, "focus never moved off {second}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    tty.send(b"echo FOCUS1\r");
    within("rerouted", pane_shows(&client, &space, &now, "FOCUS1")).await;
    tty.wait_for("FOCUS1").await;

    // Key help comes from the same table: it lists the actions.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"/");
    tty.wait_for("split").await;
    tty.wait_for("quit").await;

    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn prefix_twice_sends_the_prefix_through() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    // A printable prefix makes the sent key visible in the shell.
    std::fs::create_dir_all(state_dir(home.path())).unwrap();
    std::fs::write(
        state_dir(home.path()).join("config.toml"),
        "[keys]\n\"prefix\" = \"z\"\n",
    )
    .unwrap();
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    let (_, focused, _) = within("pane", focused_pane(&client, &space)).await;

    // z twice: the first arms the prefix, the second goes to the shell.
    tty.send(b"z");
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(b"z");
    within("through", pane_shows(&client, &space, &focused, "z")).await;
    // Run it: sh answers "not found", proving the shell received the key.
    tty.send(b"\r");
    within("ran", pane_shows(&client, &space, &focused, "not found")).await;

    tty.send(b"z");
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn user_overrides_replace_a_default_binding() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    std::fs::create_dir_all(state_dir(home.path())).unwrap();
    std::fs::write(
        state_dir(home.path()).join("config.toml"),
        "[keys]\n\"tab.new\" = \"z\"\n",
    )
    .unwrap();
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    // The override works: prefix z opens a tab.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"z");
    tty.wait_for("tab-2").await;

    // The old default for that action is gone: prefix c reports it.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"c");
    tty.wait_for("no").await;

    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn terminal_is_restored_after_quit() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"q");
    assert_eq!(tty.exit_code().await, 0);
    // Leaving the alternate screen is the restore running on a clean exit.
    assert!(
        tty.screen().contains("?1049l"),
        "no alternate-screen leave in:\n{}",
        tty.screen().chars().take(2000).collect::<String>()
    );
}

#[tokio::test]
async fn bad_keys_config_stops_with_a_clear_error() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    std::fs::create_dir_all(state_dir(home.path())).unwrap();
    std::fs::write(
        state_dir(home.path()).join("config.toml"),
        "[keys]\n\"tab.new\" = \"not-a-key!!!\"\n",
    )
    .unwrap();
    let mut tty = start(home.path());
    tty.wait_for("bad").await;
    assert_eq!(tty.exit_code().await, 1);
}
