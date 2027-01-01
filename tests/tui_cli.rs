//! These drive the real program in a pseudo-terminal, with Unix-only plumbing
//! (see tests/support/tty.rs). Not run on Windows yet.
#![cfg(unix)]

//! `forge tui`, run as the real binary in a pseudo-terminal, against a session
//! that is really waiting on a real control socket. The unit tests draw into a
//! buffer; this is the check that the whole thing works as a program: raw
//! mode, the thread that blocks on the keyboard, and an answer typed with `y`
//! arriving at the session that asked.

#[allow(dead_code, reason = "this test does not use the mock model server")]
mod support;

use std::path::Path;
use std::time::Duration;

use forge::agent::events::{ApprovalChoice, Event, EventPayload};
use forge::security::permissions::{ApprovalRequest, Approver};
use forge::session::control::serve;
use serde_json::json;
use support::tty::Tty;
use tokio_util::sync::CancellationToken;

fn log(sessions: &Path, id: &str, payloads: Vec<EventPayload>) {
    let lines: Vec<String> = payloads
        .into_iter()
        .enumerate()
        .map(|(seq, payload)| {
            serde_json::to_string(&Event {
                seq: seq as u64,
                ts: "2026-12-14T10:00:00Z".into(),
                turn: 1,
                payload,
            })
            .unwrap()
        })
        .collect();
    std::fs::write(
        sessions.join(format!("{id}.jsonl")),
        lines.join("\n") + "\n",
    )
    .unwrap();
}

fn waiting_session(sessions: &Path, id: &str) {
    log(
        sessions,
        id,
        vec![
            EventPayload::RunStart {
                input: "build it".into(),
                cwd: "/w".into(),
                provider: "p".into(),
                model: "m".into(),
                context_window: None,
                mode: None,
                effort: None,
            },
            EventPayload::UserMessage {
                text: "build it".into(),
            },
            EventPayload::ApprovalRequired {
                id: "call-1".into(),
                tool: "bash".into(),
                args: json!({"command": "make release"}),
                reason: "runs a command".into(),
                can_remember: false,
                covers: None,
            },
        ],
    );
}

fn sessions_dir(home: &Path) -> std::path::PathBuf {
    let dir = home.join(".forge-agent/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("timed out")
}

#[tokio::test]
async fn enter_reaches_the_session_that_is_waiting_as_an_allow() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let (_server, approver) = serve(&sessions, "s1", CancellationToken::new()).unwrap();
    let waiting = tokio::spawn(async move {
        approver
            .ask(ApprovalRequest {
                id: "call-1".into(),
                tool: "bash".into(),
                args: json!({"command": "make release"}),
                reason: "runs a command".into(),
                can_remember: false,
                covers: None,
            })
            .await
    });

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    // The dialog shows the whole command before anyone can allow it.
    tty.wait_for("command?").await;
    // A space between words may be skipped by ratatui's frame diff, so each
    // needle is one word.
    tty.wait_for("release").await;
    // Enter ignores a question's first instant, so a stray press cannot allow.
    tokio::time::sleep(Duration::from_millis(700)).await;
    tty.send(b"\r");

    assert_eq!(within(waiting).await.unwrap(), ApprovalChoice::Allow);

    // Ctrl-C leaves (there is no list to go back to), and the exit is clean.
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn leaving_the_view_does_not_touch_the_session() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let cancel = CancellationToken::new();
    let (_server, _approver) = serve(&sessions, "s1", cancel.clone()).unwrap();

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    tty.wait_for("command?").await;
    // Ctrl-C: in raw mode the terminal does not turn it into a signal.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!cancel.is_cancelled());
}

#[tokio::test]
async fn into_a_pipe_it_refuses_with_a_usage_error() {
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_forge"))
        .arg("tui")
        .env_clear()
        .env("HOME", home.path())
        .env("FORGE_SECRET_STORE", "file")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("needs a terminal"));
}

#[tokio::test]
async fn a_message_typed_in_the_watch_pane_reaches_the_running_session() {
    let home = tempfile::tempdir().unwrap();
    let sessions = sessions_dir(home.path());
    waiting_session(&sessions, "s1");
    let (server, _approver) = serve(&sessions, "s1", CancellationToken::new()).unwrap();
    let inbox = server.inbox();

    let mut tty = Tty::forge(home.path(), &[], &["tui", "--session", "s1"]);
    tty.wait_for("command?").await;
    // The input is always live and `y` and `q` are letters, not commands.
    // With the question open, a typed line is the reason for denying it.
    tty.send(b"yes quit\r");

    let mut got = Vec::new();
    for _ in 0..200 {
        got = inbox.drain();
        if !got.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(got, ["yes quit"]);
    tty.wait_for("queued").await;

    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

/// The whole path a person takes: no session exists, `forge tui` asks what to
/// do, the task is typed, a real worker starts against a mock model, and its
/// answer shows on the watch pane. Nothing here is faked on the forge side.
#[tokio::test]
async fn a_typed_task_starts_the_agent_and_its_answer_shows() {
    let home = tempfile::tempdir().unwrap();
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "pineapple done"}}]});
    let mock = support::serve(vec![(200, body.to_string())]).await;

    let mut tty = Tty::forge(
        home.path(),
        &[
            ("FORGE_BASE_URL", mock.url.as_str()),
            ("MODEL_API_KEY", "k"),
        ],
        &["tui"],
    );
    tty.wait_for("agent").await;
    tty.send(b"say the word\r");
    tty.wait_for("pineapple").await;
    // Ctrl-C leaves; the session already finished, and forge says how to get back.
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn a_slash_lists_the_commands_and_exit_leaves() {
    let home = tempfile::tempdir().unwrap();
    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("agent").await;
    tty.send(b"/");
    // The list names its commands, and no task was started by typing.
    tty.wait_for("sessions").await;
    tty.send(b"exit\r");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn a_pasted_line_break_stays_in_the_prompt_and_does_not_start_a_task() {
    let home = tempfile::tempdir().unwrap();
    let mut tty = Tty::forge(home.path(), &[], &["tui"]);
    tty.wait_for("agent").await;
    // The real check that forge asked the terminal to mark pastes: the escape
    // that turns it on (the markers below parse either way).
    assert!(
        tty.screen().contains("\x1b[?2004h"),
        "bracketed paste not enabled"
    );
    // A paste as a terminal sends it: wrapped in the bracketed-paste markers,
    // which forge asks for. Without them the \r would be an Enter keypress.
    tty.send(b"\x1b[200~first\r\nsecond\x1b[201~");
    tty.wait_for("2 lines").await;
    // Still the start screen, still asking, nothing started.
    let screen = tty.screen();
    assert!(screen.contains("what should the agent do?"), "{screen}");
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
    // And off again on the way out, so the shell is not left in that mode.
    assert!(tty.screen().contains("\x1b[?2004l"));
}

/// A task of about 100,000 words, pasted whole: past the old 8,000-character
/// cap, past the socket's old 64 KiB, and past what one command-line argument
/// can hold. It must reach the model unchanged.
#[tokio::test]
async fn a_pasted_task_of_a_hundred_thousand_words_reaches_the_agent_whole() {
    let home = tempfile::tempdir().unwrap();
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "pineapple done"}}]});
    let mock = support::serve(vec![(200, body.to_string())]).await;
    let long = "alpha beta gamma delta\n".repeat(25_000);
    assert!(long.split_whitespace().count() >= 100_000);

    let mut tty = Tty::forge(
        home.path(),
        &[
            ("FORGE_BASE_URL", mock.url.as_str()),
            ("MODEL_API_KEY", "k"),
        ],
        &["tui"],
    );
    tty.wait_for("agent").await;
    let mut paste = b"\x1b[200~".to_vec();
    paste.extend(long.replace('\n', "\r").as_bytes());
    paste.extend(b"\x1b[201~");
    tty.send(&paste);
    tty.wait_for("25001").await; // the header line counts the lines pasted
    tty.send(b"\r");
    tty.wait_for("pineapple").await;

    let sessions = home.path().join(".forge-agent/sessions");
    let log = std::fs::read_dir(&sessions)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .expect("a session log");
    let first = std::fs::read_to_string(log).unwrap();
    let start: serde_json::Value = first
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|e| e["type"] == "run.start")
        .unwrap();
    // Trimmed at the ends, as a typed task is; nothing in the middle is lost.
    assert_eq!(start["input"].as_str().unwrap(), long.trim());
    // Twice: the first Ctrl-C only warns.
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn bare_forge_opens_the_screen_and_ctrl_c_leaves() {
    let home = tempfile::tempdir().unwrap();
    // No `tui`, no prompt: the full-screen interface, not the line chat.
    let mut tty = Tty::forge(home.path(), &[("MODEL_API_KEY", "k")], &[]);
    tty.wait_for("forge").await;
    let screen = tty.screen();
    assert!(!screen.contains("chat: /help"), "the line chat started: {screen}");
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[test]
fn bare_forge_into_a_pipe_refuses_with_a_usage_error() {
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_forge"))
        .env("HOME", home.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("not a terminal"), "{err}");
}

#[tokio::test]
async fn a_first_run_offers_the_quince_plugin_once_and_installs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let mut tty = Tty::first_run(home.path(), &[("MODEL_API_KEY", "k")], &[]);
    tty.wait_for("quince").await;
    // The offer says that it asks once. Waited for: a frame arrives in pieces.
    tty.wait_for("asks").await;
    // Esc skips it; the screen it was opened over is the start screen.
    tty.send(&[0x1b]);
    tty.send(&[0x1b]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!home.path().join(".forge-agent/plugins").exists(), "nothing was installed");
    assert!(home.path().join(".forge-agent/offered-quince").exists());
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);

    // The second run is not asked.
    let mut again = Tty::first_run(home.path(), &[("MODEL_API_KEY", "k")], &[]);
    tty_waits_for_the_start_screen(&mut again).await;
    assert!(!again.screen().contains("asks only once"), "{}", again.screen());
    again.send(&[0x03]);
    again.send(&[0x03]);
    assert_eq!(again.exit_code().await, 0);
}

async fn tty_waits_for_the_start_screen(tty: &mut Tty) {
    tty.wait_for("forge").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
}

/// The check runs in the background, so the notice appears on a screen that is
/// already up; and again after quitting, where the command can be typed.
#[tokio::test]
async fn a_newer_release_is_said_on_the_start_screen_and_after_quitting() {
    let home = tempfile::tempdir().unwrap();
    let reply = json!({"tag_name": "v99.1.2"}).to_string();
    let mock = support::serve(vec![(200, reply)]).await;
    let env = [("FORGE_UPDATE_URL", mock.url.as_str())];
    // The second start is within a day, and the mock has one answer only: what
    // it shows comes from the file.
    for _ in 0..2 {
        let mut tty = Tty::forge(home.path(), &env, &["tui"]);
        tty.wait_for("99.1.2").await;
        let before = tty.screen().len();
        tty.send(b"/exit\r");
        assert_eq!(tty.exit_code().await, 0);
        tty.wait_after(before, "Update with: forge update").await;
    }
    assert_eq!(mock.seen.lock().unwrap().len(), 1, "asked once");
}

fn reply(content: &str, call: Option<serde_json::Value>) -> (u16, String) {
    let calls: Vec<_> = call
        .iter()
        .map(|args| json!({"id": "c1", "type": "function",
                           "function": {"name": "bash", "arguments": args.to_string()}}))
        .collect();
    let why = if calls.is_empty() { "stop" } else { "tool_calls" };
    let message = if calls.is_empty() {
        json!({"role": "assistant", "content": content})
    } else {
        json!({"role": "assistant", "content": content, "tool_calls": calls})
    };
    (200, json!({"choices": [{"finish_reason": why, "message": message}]}).to_string())
}

/// The whole way: the agent starts a task and ends its answer, the task ends
/// later, and forge calls the agent again with nobody typing.
#[tokio::test]
async fn an_agent_that_waits_for_a_task_goes_on_when_it_ends() {
    let home = tempfile::tempdir().unwrap();
    let task = json!({"command": "sleep 2; echo ready; exit 3", "background": true});
    let mock = support::serve(vec![
        reply("", Some(task)),
        reply("papaya waiting", None),
        reply("QXQX seen", None),
    ])
    .await;
    let env = [("FORGE_BASE_URL", mock.url.as_str()), ("MODEL_API_KEY", "k")];
    let mut tty = Tty::forge(home.path(), &env, &["tui"]);
    tty.wait_for("agent").await;
    tty.send(b"test it\r");
    tty.wait_for("papaya").await;
    tty.wait_for("in the background").await;
    tty.wait_for("QXQX").await;
    let last = mock.seen.lock().unwrap()[2].body["messages"].to_string();
    assert!(last.contains("Background task t1 ended") && last.contains("exit code 3") && last.contains("ready"));
    assert!(!last.contains("(a background task ended)"), "no words in the person's mouth");
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

/// Typed after `!`: one command with empty input, and one that asks on the
/// terminal. The agent hears of both with the next message, and of nothing typed.
#[tokio::test]
async fn shell_mode_runs_commands_and_the_agent_hears_of_them() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![reply("QXQX", None)]).await;
    let env = [("FORGE_BASE_URL", mock.url.as_str()), ("MODEL_API_KEY", "k")];
    let mut tty = Tty::forge(home.path(), &env, &["tui"]);
    tty.wait_for("agent").await;
    tty.send(b"!");
    tty.wait_for("shell mode").await;
    tty.send(b"echo W$((40+2))Z; exit 3\r");
    tty.wait_for("W42Z").await;
    assert!(mock.seen.lock().unwrap().is_empty(), "no model was asked");

    // `!!`: forge does not know that this asks.
    let from = tty.screen().len();
    // The prompt is spelled so that the command line on the screen does not match:
    // what is typed before echo is off is shown, and so recorded.
    tty.send(b"!!read -rsp 'Pa''ss: ' p; echo; echo J${#p}J\r");
    tty.wait_after(from, "Pass: ").await;
    tty.send(b"hunter2\r");
    tty.wait_after(from, "J7J").await;
    // The screen is back.
    tokio::time::sleep(Duration::from_millis(500)).await;
    tty.send(b"go on\r");
    tty.wait_for("QXQX").await;

    let messages = mock.seen.lock().unwrap()[0].body["messages"].to_string();
    assert!(messages.contains("ran a command themselves"), "{messages}");
    assert!(messages.contains("W42Z") && messages.contains("exit code 3") && messages.contains("J7J"), "{messages}");
    assert!(!messages.contains("Script"), "{messages}");
    let sessions = sessions_dir(home.path());
    let secret = std::process::Command::new("grep").args(["-r", "hunter2"]).arg(&sessions).output().unwrap();
    assert!(secret.stdout.is_empty(), "what was typed is in no file");
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn ctrl_c_leaves_a_task_running_and_ctrl_k_stops_it() {
    for (key, lives) in [(0x03, true), (0x0b, false)] {
        let home = tempfile::tempdir().unwrap();
        let task = json!({"command": "sleep 100", "background": true});
        let mock = support::serve(vec![reply("", Some(task)), reply("papaya", None)]).await;
        let env = [("FORGE_BASE_URL", mock.url.as_str()), ("MODEL_API_KEY", "k")];
        let mut tty = Tty::forge(home.path(), &env, &["tui"]);
        tty.wait_for("agent").await;
        tty.send(b"serve it\r");
        tty.wait_for("papaya").await;
        tty.send(&[key]);
        tty.wait_for("and its task").await;
        tty.send(&[key]);
        assert_eq!(tty.exit_code().await, 0);
        let all = forge::tasks::everywhere(&sessions_dir(home.path()));
        let [(session, task)] = all.as_slice() else { panic!("{all:?}") };
        assert_eq!(task.is_running(), lives);
        let tasks = forge::tasks::Tasks::new(&sessions_dir(home.path()), session, Default::default());
        tasks.stop("t1").await.unwrap();
    }
}

/// The newest lines show while a command runs. Ctrl+B lets it go on alone, the
/// person's and the agent's, and it is the same process as before.
#[tokio::test]
async fn ctrl_b_moves_a_running_command_to_the_background() {
    let home = tempfile::tempdir().unwrap();
    let slow = "echo pid $$; for i in 1 2 3 4 5 6 7 8; do echo W$((i*111))Z; sleep 0.5; done; exit 4";
    let mock = support::serve(vec![
        reply("", Some(json!({"command": slow}))),
        reply("QXQX", None),
        reply("JKJK", None),
    ])
    .await;
    let env = [("FORGE_BASE_URL", mock.url.as_str()), ("MODEL_API_KEY", "k")];
    let mut tty = Tty::forge(home.path(), &env, &["tui"]);
    tty.wait_for("agent").await;
    // The person's. Single words: spaces that are there already are not sent again.
    tty.send(format!("!{slow}\r").as_bytes());
    tty.wait_for("W111Z").await;
    tty.wait_for("Ctrl+B").await;
    tty.send(&[0x02]);
    tty.wait_for("Moved").await;
    let all = || forge::tasks::everywhere(&sessions_dir(home.path()));
    assert!(all()[0].1.is_running(), "it goes on");

    // The agent's: the call comes back at once, and it goes on.
    let from = tty.screen().len();
    tty.send(b"test it\r");
    tty.wait_after(from, "W111Z").await;
    tty.wait_after(from, "Ctrl+B").await;
    tty.send(&[0x02]);
    tty.wait_for("QXQX").await;
    let second = mock.seen.lock().unwrap()[1].body["messages"].to_string();
    assert!(second.contains("Moved to the background by the user as t2"), "{second}");
    // It ends, and the agent is called again.
    tty.wait_for("JKJK").await;
    let third = mock.seen.lock().unwrap()[2].body["messages"].to_string();
    assert!(third.contains("Background task t2 ended") && third.contains("exit code 4") && third.contains("W888Z"));
    assert!(third.contains("ran a command themselves"), "the first one is told too");
    for (_, task) in all() {
        let log = std::fs::read_to_string(task.log()).unwrap();
        assert_eq!(log.matches("pid ").count(), 1, "started once: {log}");
        assert!(log.contains("W888Z"));
    }
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

/// The programs that Ctrl+click starts, with stand-ins for the desktop's own: a
/// page goes to the browser, and an `.html` file to the editor all the same.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn ctrl_click_starts_the_browser_and_the_text_editor() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let seen = home.path().join("seen");
    for (name, does) in [
        ("xdg-open", format!("echo \"web $*\" >> {}", seen.display())),
        ("gtk-launch", format!("echo \"file $*\" >> {}", seen.display())),
        ("xdg-mime", "echo \"ed.desktop\"".to_owned()),
    ] {
        std::fs::write(bin.join(name), format!("#!/bin/sh\n{does}\n")).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(home.path().join("page.html"), "<p>hi</p>").unwrap();
    let mock = support::serve(vec![reply("https://a.test/?q=$(id)&b\n\npage.html\n\nQXQX", None)]).await;
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let env = [
        ("FORGE_BASE_URL", mock.url.as_str()),
        ("MODEL_API_KEY", "k"),
        ("PATH", path.as_str()),
        ("DISPLAY", ":99"),
    ];
    let mut tty = Tty::forge(home.path(), &env, &["tui"]);
    tty.wait_for("agent").await;
    tty.send(b"go\r");
    tty.wait_for("QXQX").await;
    // The pointer is a hand over a link, and the terminal's own beside it.
    let from = tty.screen().len();
    for row in 2..20 {
        tty.send(format!("\x1b[<35;4;{row}M").as_bytes());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tty.wait_after(from, "\x1b]22;pointer\x1b\\").await;
    tty.send(b"\x1b[<35;4;1M");
    tty.wait_after(from, "\x1b]22;\x1b\\").await;
    // Ctrl and the left button, on every row: only the links do something.
    for row in 2..20 {
        tty.send(format!("\x1b[<16;4;{row}M\x1b[<16;4;{row}m").as_bytes());
    }
    let page = home.path().canonicalize().unwrap().join("page.html");
    let want = [format!("file ed.desktop {}", page.display()), "web https://a.test/?q=$(id)&b".to_owned()];
    let mut got = Vec::new();
    for _ in 0..100 {
        let text = std::fs::read_to_string(&seen).unwrap_or_default();
        got = text.lines().map(str::to_owned).collect();
        got.sort();
        if got.len() >= want.len() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(got, want);
    tty.send(&[0x03]);
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}
