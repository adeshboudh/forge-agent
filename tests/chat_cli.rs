//! `forge` with no prompt, run as the real binary inside a pseudo-terminal.
//! A terminal is the point: the loop refuses anything else, Ctrl-C is a
//! signal only a terminal sends, and approvals are typed.

mod support;

use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

/// A running `forge` and its terminal.
struct Tty {
    writer: Box<dyn Write + Send>,
    seen: Arc<Mutex<String>>,
    child: Box<dyn Child + Send + Sync>,
    _master: Box<dyn MasterPty + Send>,
}

impl Tty {
    fn forge(home: &Path, url: &str, args: &[&str]) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_forge"));
        command.args(args);
        command.cwd(home);
        command.env_clear();
        command.env("HOME", home);
        command.env("FORGE_BASE_URL", url);
        command.env("MODEL_API_KEY", "k");
        command.env("PATH", std::env::var_os("PATH").unwrap_or_default());
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);

        let seen = Arc::new(Mutex::new(String::new()));
        let mut reader = pair.master.try_clone_reader().unwrap();
        let sink = seen.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                sink.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&chunk[..n]));
            }
        });
        Self {
            writer: pair.master.take_writer().unwrap(),
            seen,
            child,
            _master: pair.master,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
        self.writer.flush().unwrap();
    }

    fn line(&mut self, text: &str) {
        self.send(format!("{text}\n").as_bytes());
    }

    fn screen(&self) -> String {
        self.seen.lock().unwrap().clone()
    }

    /// Wait for `needle` to appear after the first `from` bytes of output.
    async fn wait_after(&self, from: usize, needle: &str) {
        for _ in 0..300 {
            if self
                .screen()
                .get(from..)
                .is_some_and(|s| s.contains(needle))
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never saw {needle:?} in:\n{}", self.screen());
    }

    async fn wait_for(&self, needle: &str) {
        self.wait_after(0, needle).await;
    }

    async fn exit_code(&mut self) -> u32 {
        for _ in 0..300 {
            if let Ok(Some(status)) = self.child.try_wait() {
                return status.exit_code();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("forge did not exit:\n{}", self.screen());
    }
}

fn answer(text: &str) -> (u16, String) {
    let body = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": text}}]});
    (200, body.to_string())
}

fn runs(command: &str) -> (u16, String) {
    let args = json!({ "command": command }).to_string();
    let body = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1",
        "type": "function", "function": {"name": "bash", "arguments": args}}]}}]});
    (200, body.to_string())
}

fn sent(mock: &support::Mock, request: usize) -> String {
    let seen = mock.seen.lock().unwrap();
    let body: &Value = &seen[request].body;
    body["messages"].to_string()
}

fn run_starts(home: &Path) -> usize {
    let mut total = 0;
    for entry in std::fs::read_dir(home.join(".forge-agent/sessions")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "jsonl") {
            total += std::fs::read_to_string(path)
                .unwrap()
                .matches("\"run.start\"")
                .count();
        }
    }
    total
}

#[tokio::test]
async fn each_line_is_a_turn_of_one_conversation() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![answer("ANSWER-ONE"), answer("ANSWER-TWO")]).await;
    let mut tty = Tty::forge(home.path(), &mock.url, &[]);

    tty.wait_for("> ").await;
    tty.line("first question");
    tty.wait_for("ANSWER-ONE").await;
    tty.line("second question");
    tty.wait_for("ANSWER-TWO").await;
    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);

    let second = sent(&mock, 1);
    for part in ["first question", "ANSWER-ONE", "second question"] {
        assert!(second.contains(part), "{part} missing from {second}");
    }
    assert_eq!(run_starts(home.path()), 2);
    let sessions = std::fs::read_dir(home.path().join(".forge-agent/sessions"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "jsonl")
        })
        .count();
    assert_eq!(sessions, 1, "one chat is one session");
}

#[tokio::test]
async fn an_approval_is_answered_at_the_same_prompt() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker"), answer("DONE-ANSWER")]).await;
    let mut tty = Tty::forge(home.path(), &mock.url, &[]);

    tty.wait_for("> ").await;
    tty.line("please run it");
    tty.wait_for("Allow?").await;
    assert!(
        !home.path().join("ran-marker").exists(),
        "nothing runs unapproved"
    );
    tty.line("y");
    tty.wait_for("DONE-ANSWER").await;
    assert!(home.path().join("ran-marker").exists());

    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn ctrl_c_stops_the_run_and_the_next_line_is_not_swallowed() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![runs("touch ran-marker"), answer("AFTER-ANSWER")]).await;
    let mut tty = Tty::forge(home.path(), &mock.url, &[]);

    tty.wait_for("> ").await;
    tty.line("please run it");
    tty.wait_for("Allow?").await;

    // Stop the run while the approval question is waiting for a typed answer.
    // That question must not stay behind reading the next line you type.
    tty.send(&[0x03]);
    tty.wait_for("stopped: Cancelled").await;
    let after_stop = tty.screen().len();
    tty.wait_after(after_stop.saturating_sub(40), "> ").await;

    tty.line("after the interruption");
    tty.wait_for("AFTER-ANSWER").await;
    assert!(
        sent(&mock, 1).contains("after the interruption"),
        "the line never reached the model"
    );
    assert!(!home.path().join("ran-marker").exists());

    tty.line("/exit");
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn ctrl_d_leaves() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![]).await;
    let mut tty = Tty::forge(home.path(), &mock.url, &[]);
    tty.wait_for("> ").await;
    tty.send(&[0x04]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn ctrl_c_at_the_prompt_leaves() {
    let home = tempfile::tempdir().unwrap();
    let mock = support::serve(vec![]).await;
    let mut tty = Tty::forge(home.path(), &mock.url, &[]);
    tty.wait_for("> ").await;
    tty.send(&[0x03]);
    assert_eq!(tty.exit_code().await, 0);
}

#[tokio::test]
async fn resume_without_a_prompt_continues_that_session() {
    let home = tempfile::tempdir().unwrap();
    let first = support::serve(vec![answer("EARLIER-ANSWER")]).await;
    let mut tty = Tty::forge(home.path(), &first.url, &["--detach", "earlier question"]);
    assert_eq!(tty.exit_code().await, 0);
    let id = tty
        .screen()
        .lines()
        .find(|l| !l.trim().is_empty() && !l.contains("forge:"))
        .unwrap()
        .trim()
        .to_owned();

    // The detached run finishes on its own.
    for _ in 0..100 {
        if run_starts(home.path()) == 1
            && std::fs::read_to_string(
                home.path()
                    .join(format!(".forge-agent/sessions/{id}.jsonl")),
            )
            .unwrap()
            .contains("run.end")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let second = support::serve(vec![answer("LATER-ANSWER")]).await;
    let mut chat = Tty::forge(home.path(), &second.url, &["--resume", &id]);
    chat.wait_for("> ").await;
    chat.line("later question");
    chat.wait_for("LATER-ANSWER").await;
    chat.line("/exit");
    assert_eq!(chat.exit_code().await, 0);

    let said = sent(&second, 0);
    assert!(
        said.contains("earlier question") && said.contains("EARLIER-ANSWER"),
        "{said}"
    );
    assert_eq!(run_starts(home.path()), 2);
}
