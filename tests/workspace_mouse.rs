//! Mouse support (ticket #9), driven as the real `forge` binary in a
//! pseudo-terminal. The tests send SGR mouse sequences the way a terminal
//! with capture enabled would, and assert on the server (focus, layout) and
//! on the rendered screen (scroll indicator, forwarded bytes, restore).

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
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Poll the server until the focused tab's layout has a focused pane.
async fn focused_pane(client: &Client, space: &str) -> (String, String, Vec<String>) {
    let deadline = Instant::now() + Duration::from_secs(30);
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
    let deadline = Instant::now() + Duration::from_secs(30);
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
    let deadline = Instant::now() + Duration::from_secs(30);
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

/// Tab-1 holds the chat pane next to the shell since ticket #8, which moves
/// every coordinate these tests click. New tabs are shell-only, so each test
/// does its work in a fresh one: the geometry below stays "one shell pane".
async fn fresh_shell_tab(tty: &mut Tty, client: &Client, space: &str) -> String {
    within("chat pane", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, _, panes) = focused_pane(client, space).await;
            if panes.len() == 2 {
                return;
            }
            assert!(Instant::now() < deadline, "tab-1 never grew its chat pane");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"c");
    within("fresh tab", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (tab, _, panes) = focused_pane(client, space).await;
            if tab != "tab-1" && panes.len() == 1 {
                return tab;
            }
            assert!(Instant::now() < deadline, "the fresh tab never opened");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
}

fn start(home: &Path) -> Tty {
    Tty::forge(home, &[], &[])
}

async fn quit(tty: &mut Tty) {
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"q");
}

/// SGR mouse sequences, as a terminal with capture on sends them.
/// Coordinates are 0-based screen cells here, 1-based on the wire.
fn press(x: u16, y: u16) -> Vec<u8> {
    format!("\x1b[<0;{};{}M", x + 1, y + 1).into_bytes()
}

fn release(x: u16, y: u16) -> Vec<u8> {
    format!("\x1b[<3;{};{}m", x + 1, y + 1).into_bytes()
}

fn drag(x: u16, y: u16) -> Vec<u8> {
    format!("\x1b[<32;{};{}M", x + 1, y + 1).into_bytes()
}

fn wheel_up(x: u16, y: u16) -> Vec<u8> {
    format!("\x1b[<64;{};{}M", x + 1, y + 1).into_bytes()
}

async fn click(tty: &mut Tty, x: u16, y: u16) {
    tty.send(&press(x, y));
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(&release(x, y));
}

/// The TUI is 100x24: tabs on row 0, the left panel 22 wide, main at x=22.
const MAIN_X: u16 = 22;
const MAIN_Y: u16 = 1;

#[tokio::test]
async fn click_focuses_tabs_and_panes() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    let work_tab = fresh_shell_tab(&mut tty, &client, &space).await;
    let (_, first, _) = within("pane", focused_pane(&client, &space)).await;

    // Split: the new pane takes focus.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"v");
    let second = within("split", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, focused, panes) = focused_pane(&client, &space).await;
            if panes.len() == 2 && focused != first {
                return focused;
            }
            assert!(Instant::now() < deadline, "the split never landed");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    // New tab, then click back on the first tab in the tab bar.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"c");
    tty.wait_for("tab-3").await;
    // " space-1 " (9) + " 1:tab-1 " (9) + " 2:tab-2 " (9): tab-2 spans x=18..27.
    click(&mut tty, 22, 0).await;
    within("tab click", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let spaces = client.list_spaces().await.expect("list spaces");
            let info = spaces.iter().find(|s| s.id == space).expect("space");
            if info.focused_tab.as_deref() == Some(work_tab.as_str()) {
                return;
            }
            assert!(Instant::now() < deadline, "tab click never switched");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    // Click the first pane: it is left of the border at screen x=22+39.
    assert_ne!(first, second);
    click(&mut tty, MAIN_X + 8, MAIN_Y + 4).await;
    within("pane click", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, focused, _) = focused_pane(&client, &space).await;
            if focused == first {
                return;
            }
            assert!(Instant::now() < deadline, "click never focused {first}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    quit(&mut tty).await;
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn border_drag_changes_the_layout() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    fresh_shell_tab(&mut tty, &client, &space).await;
    let (tab, first, _) = within("pane", focused_pane(&client, &space)).await;

    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"v");
    within("split", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let layout = client.get_layout(&space, &tab).await.expect("layout");
            if layout.panes.len() == 2 {
                return;
            }
            assert!(Instant::now() < deadline, "the split never landed");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let before = client.get_layout(&space, &tab).await.expect("layout");
    let first_cols = before
        .panes
        .iter()
        .find(|p| p.id == first)
        .expect("first pane")
        .cols;

    // Press on the shared border (a's last column), drag right, release.
    // Main area is 78 wide starting at x=22; the border sits near x=60.
    tty.send(&press(MAIN_X + first_cols - 1, MAIN_Y + 4));
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(&drag(MAIN_X + first_cols + 9, MAIN_Y + 4));
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.send(&release(MAIN_X + first_cols + 9, MAIN_Y + 4));
    within("dragged", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let layout = client.get_layout(&space, &tab).await.expect("layout");
            let now = layout
                .panes
                .iter()
                .find(|p| p.id == first)
                .expect("first pane")
                .cols;
            if now > first_cols {
                return;
            }
            assert!(Instant::now() < deadline, "the drag never resized");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    quit(&mut tty).await;
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn wheel_scrolls_history_and_output_returns_to_live() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    fresh_shell_tab(&mut tty, &client, &space).await;
    let (_, focused, _) = within("pane", focused_pane(&client, &space)).await;

    // A marker line, then enough output to fill the scrollback. No trailing
    // sleep: the shell idles at its prompt, so no new output lands while
    // scrolled until the test sends some.
    client
        .send_input(&space, &focused, "echo SCROLLBASE; seq 1 200\n")
        .await
        .unwrap();
    within(
        "marker",
        pane_shows(&client, &space, &focused, "SCROLLBASE"),
    )
    .await;
    // Wait for the tail itself, not the echo: a whole line reading 200.
    within("output", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let snap = client
                .snapshot(&space, &focused, 0)
                .await
                .expect("snapshot");
            if snap.screen.lines().any(|l| l.trim() == "200") {
                return;
            }
            assert!(Instant::now() < deadline, "no tail yet");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    // Let the shell go quiet so scrolled output stays scrolled.
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Scroll up hard: the server clamps to what history exists. The view is
    // static until the wheel moves it, so measure from here: the status and
    // the old marker only appear in new output once scrolled.
    let mark = tty.screen().len();
    for _ in 0..70 {
        tty.send(&wheel_up(MAIN_X + 10, MAIN_Y + 5));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The status names the offset and the old marker is visible again.
    tty.wait_after(mark, "scroll +").await;
    tty.wait_after(mark, "SCROLLBASE").await;

    // New output returns the view to live: the fresh marker only shows in
    // new frames once the offset is gone.
    let live = tty.screen().len();
    client
        .send_input(&space, &focused, "echo LIVEBACK\n")
        .await
        .unwrap();
    tty.wait_after(live, "LIVEBACK").await;

    quit(&mut tty).await;
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn program_with_mouse_mode_receives_the_event() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    fresh_shell_tab(&mut tty, &client, &space).await;
    let (_, focused, _) = within("pane", focused_pane(&client, &space)).await;

    // A program that asks for SGR mouse tracking, then hex-dumps the exact
    // bytes it receives. Python, not od: od block-buffers its output, so a
    // short event would never show; Python flushes the line itself.
    client
        .send_input(
            &space,
            &focused,
            "printf '\\033[?1000h\\033[?1006h'; python3 -c 'import sys; d=sys.stdin.buffer.read(20); print(\"GOT\", \" \".join(f\"{b:02x}\" for b in d), flush=True)'\n",
        )
        .await
        .unwrap();
    within("mouse mode", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (mode, _) = client.pane_mouse(&space, &focused).await.expect("mode");
            if mode != forge::mouse::MouseMode::None {
                return;
            }
            assert!(Instant::now() < deadline, "the program never asked");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    // Click the pane: python prints the forwarded bytes as hex. The pane's
    // line discipline only delivers input line by line, so a newline after
    // the click completes the read; read(20) takes the event bytes first.
    click(&mut tty, MAIN_X + 10, MAIN_Y + 5).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    client.send_input(&space, &focused, "\n").await.unwrap();
    within(
        "forwarded",
        pane_shows(&client, &space, &focused, "GOT 1b 5b 3c"),
    )
    .await;

    // Leave od and quit cleanly.
    client.close_pane(&space, &focused).await.unwrap();
    quit(&mut tty).await;
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn mouse_capture_off_ignores_the_mouse_but_keeps_the_keyboard() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    std::fs::create_dir_all(state_dir(home.path())).unwrap();
    std::fs::write(
        state_dir(home.path()).join("config.toml"),
        "mouse_capture = false\n",
    )
    .unwrap();
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;

    let client = Client::new(&state_dir(home.path()));
    let folder = home.path().display().to_string();
    let space = within("space", space_for(&client, &folder)).await;
    fresh_shell_tab(&mut tty, &client, &space).await;
    let (_, first, _) = within("pane", focused_pane(&client, &space)).await;

    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"v");
    let second = within("split", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, focused, panes) = focused_pane(&client, &space).await;
            if panes.len() == 2 {
                return focused;
            }
            assert!(Instant::now() < deadline, "the split never landed");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    // A click on the first pane is ignored with capture off.
    click(&mut tty, MAIN_X + 8, MAIN_Y + 4).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (_, still, _) = focused_pane(&client, &space).await;
    assert_eq!(still, second, "the mouse moved focus with capture off");

    // The keyboard still moves focus and splits.
    tty.send(&[0x00]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    tty.send(b"h");
    within("keyboard focus", async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, focused, _) = focused_pane(&client, &space).await;
            if focused == first {
                return;
            }
            assert!(Instant::now() < deadline, "the keyboard never moved focus");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;

    quit(&mut tty).await;
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn mouse_reporting_is_turned_off_after_quit() {
    let home = tempfile::tempdir().unwrap();
    let _guard = StopOnDrop {
        home: home.path().to_owned(),
    };
    let mut tty = start(home.path());
    tty.wait_for("prefix").await;
    quit(&mut tty).await;
    assert_eq!(tty.exit_code().await, 0);
    // Leaving every tracking mode is the disable running on a clean exit.
    for needle in ["?1000l", "?1002l", "?1003l", "?1006l"] {
        assert!(
            tty.screen().contains(needle),
            "no {needle} in:\n{}",
            tty.screen().chars().take(2000).collect::<String>()
        );
    }
}

/// The new server ops, without a terminal: scrolled cells and mouse mode.
#[tokio::test]
async fn scrolled_view_and_mouse_mode() {
    let dir = tempfile::tempdir().unwrap();
    let _server = forge::server::serve(dir.path()).unwrap();
    let client = Client::new(dir.path());

    let space = client.create_space("/tmp").await.unwrap();
    let pane = client
        .create_pane(&space, "sh", vec![], 24, 80)
        .await
        .unwrap();
    client
        .send_input(&space, &pane, "seq 1 50; sleep 5\n")
        .await
        .unwrap();
    // The tail itself, not the echo: a whole line reading 50.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = client.snapshot(&space, &pane, 0).await.unwrap();
        if snap.screen.lines().any(|l| l.trim() == "50") {
            break;
        }
        assert!(Instant::now() < deadline, "no output");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // No program asked yet.
    let (mode, _) = client.pane_mouse(&space, &pane).await.unwrap();
    assert_eq!(mode, forge::mouse::MouseMode::None);

    // The scrolled view shows older rows with a total and a clamped offset.
    let (view, total, at) = client.pane_view(&space, &pane, 10).await.unwrap();
    assert!(total >= 10, "no history in total={total}");
    assert_eq!(at, 10);
    let lines: Vec<String> = view
        .rows
        .iter()
        .map(|r| r.iter().map(|c| c.text.clone()).collect::<String>())
        .collect();
    assert!(
        !lines.iter().any(|l| l.trim() == "50"),
        "scrolled view still shows the tail"
    );

    // Clamped past the end.
    let (_, total2, at2) = client.pane_view(&space, &pane, total + 100).await.unwrap();
    assert_eq!(total2, total);
    assert_eq!(at2, total);

    // Asking enables the mode the server reports.
    client
        .send_input(
            &space,
            &pane,
            "printf '\\033[?1000h\\033[?1006h'; sleep 5\n",
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (mode, encoding) = client.pane_mouse(&space, &pane).await.unwrap();
        if mode != forge::mouse::MouseMode::None {
            assert_eq!(mode, forge::mouse::MouseMode::PressRelease);
            assert_eq!(encoding, forge::mouse::MouseEncoding::Sgr);
            break;
        }
        assert!(Instant::now() < deadline, "mode never enabled");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
