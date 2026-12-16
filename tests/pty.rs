//! NAIVE: these assume Unix shell commands and a Unix terminal. The pty tool
//! itself builds on Windows (ConPTY), but its behaviour is not yet tested there.
#![cfg(unix)]

//! Interactive commands in a terminal (docs/notes/pty.md): started, driven,
//! polled and closed by the model.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use forge::tools::pty::{PtyClose, PtyStart, PtyWrite, Ptys};
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Rig {
    dir: TempDir,
    ptys: Arc<Ptys>,
}

impl Rig {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            ptys: Arc::new(Ptys::default()),
        }
    }

    fn ctx(&self, cancel: CancellationToken) -> ToolContext {
        ToolContext {
            cwd: self.dir.path().into(),
            workspace_root: self.dir.path().into(),
            cancel,
            max_output_bytes: 20_000,
            call_id: "c1".into(),
            artifacts_dir: None,
        }
    }

    async fn run(&self, tool: Arc<dyn Tool>, args: Value) -> ToolOutcome {
        self.run_with(tool, args, CancellationToken::new()).await
    }

    async fn run_with(
        &self,
        tool: Arc<dyn Tool>,
        args: Value,
        cancel: CancellationToken,
    ) -> ToolOutcome {
        match tool.prepare(args) {
            Ok(invocation) => invocation.execute(self.ctx(cancel)).await,
            Err(error) => ToolOutcome::fail(error),
        }
    }

    async fn start(&self, command: &str, wait_ms: u64) -> ToolOutcome {
        let tool = Arc::new(PtyStart::new(self.ptys.clone()));
        self.run(tool, json!({"command": command, "wait_ms": wait_ms}))
            .await
    }

    async fn write(&self, id: u32, text: &str, wait_ms: u64) -> ToolOutcome {
        let tool = Arc::new(PtyWrite::new(self.ptys.clone()));
        self.run(tool, json!({"id": id, "text": text, "wait_ms": wait_ms}))
            .await
    }

    async fn press(&self, id: u32, text: &str, keys: &[&str], wait_ms: u64) -> ToolOutcome {
        let tool = Arc::new(PtyWrite::new(self.ptys.clone()));
        self.run(
            tool,
            json!({"id": id, "text": text, "keys": keys, "wait_ms": wait_ms}),
        )
        .await
    }

    async fn close(&self, id: u32) -> ToolOutcome {
        let tool = Arc::new(PtyClose::new(self.ptys.clone()));
        self.run(tool, json!({"id": id})).await
    }
}

fn shown(outcome: &ToolOutcome) -> String {
    assert!(outcome.ok, "{outcome:?}");
    outcome.output.clone().unwrap()
}

/// The terminal's id, from `pty 3 · running`.
fn id_of(text: &str) -> u32 {
    let rest = text
        .strip_prefix("pty ")
        .unwrap_or_else(|| panic!("no header: {text}"));
    rest.split_whitespace().next().unwrap().parse().unwrap()
}

fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Wait for something that happens on another thread.
async fn eventually(mut done: impl FnMut() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never happened");
}

#[tokio::test]
async fn the_command_really_has_a_terminal() {
    let rig = Rig::new();
    let out = shown(&rig.start("tty; echo term=$TERM", 5_000).await);
    assert!(out.contains("/dev/pts/"), "{out}");
    assert!(
        out.contains("term=xterm-256color"),
        "a real terminal type, so full-screen programs work: {out}"
    );
}

#[tokio::test]
async fn a_quick_command_returns_when_it_exits_and_is_not_kept() {
    let rig = Rig::new();
    let began = Instant::now();
    let out = shown(&rig.start("echo hi", 20_000).await);
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "waited for the deadline"
    );
    assert!(
        out.contains("exited with code 0") && out.contains("hi"),
        "{out}"
    );

    let again = rig.write(id_of(&out), "", 100).await;
    assert!(!again.ok && again.error.unwrap().contains("no terminal"));
}

#[tokio::test]
async fn the_exit_code_is_reported() {
    let rig = Rig::new();
    assert!(shown(&rig.start("exit 3", 5_000).await).contains("exited with code 3"));
}

#[tokio::test]
async fn a_program_that_asks_questions_can_be_answered() {
    let rig = Rig::new();
    let script = r#"read -p "name? " n; echo "hello $n"; read -p "again? " m; echo "bye $m""#;
    let first = shown(&rig.start(script, 5_000).await);
    assert!(
        first.contains("running") && first.contains("name?"),
        "{first}"
    );
    let id = id_of(&first);

    let second = shown(&rig.write(id, "Ada\n", 5_000).await);
    assert!(
        second.contains("hello Ada") && second.contains("again?"),
        "{second}"
    );
    assert!(second.contains("running"));

    let last = shown(&rig.write(id, "x\n", 5_000).await);
    assert!(
        last.contains("bye x") && last.contains("exited with code 0"),
        "{last}"
    );
}

#[tokio::test]
async fn output_that_arrives_and_goes_quiet_returns_before_the_deadline() {
    // The prompt is on screen; waiting 20 s for more would be silly.
    let rig = Rig::new();
    let began = Instant::now();
    let out = shown(&rig.start(r#"read -p "ready> " x"#, 20_000).await);
    assert!(out.contains("ready>"), "{out}");
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "took {:?}",
        began.elapsed()
    );
    rig.close(id_of(&out)).await;
}

#[tokio::test]
async fn a_silent_program_returns_at_the_deadline_still_running() {
    let rig = Rig::new();
    let began = Instant::now();
    let out = shown(&rig.start("sleep 30", 400).await);
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(
        out.contains("running") && out.contains("no new output"),
        "{out}"
    );
    rig.close(id_of(&out)).await;
}

#[tokio::test]
async fn an_empty_write_polls_for_what_came_later() {
    let rig = Rig::new();
    let first = shown(&rig.start("sleep 1; echo late", 100).await);
    assert!(
        first.contains("running") && !first.contains("late"),
        "{first}"
    );
    let polled = shown(&rig.write(id_of(&first), "", 10_000).await);
    assert!(
        polled.contains("late") && polled.contains("exited with code 0"),
        "{polled}"
    );
}

#[tokio::test]
async fn closing_kills_the_program_and_everything_it_started() {
    let rig = Rig::new();
    // A background child that ignores hangups, as `nohup` or a server would.
    // Without that, the kernel's own SIGHUP to the terminal's group would kill
    // it when the shell dies, and this test could not tell a group kill from a
    // kill of the shell alone.
    let command = "trap '' HUP; sleep 60 & echo child=$!; echo shell=$$; wait";
    let out = shown(&rig.start(command, 2_000).await);
    let pid_after = |label: &str| -> u32 {
        out.lines()
            .find_map(|l| l.strip_prefix(label))
            .unwrap_or_else(|| panic!("no {label} in {out}"))
            .trim()
            .parse()
            .unwrap()
    };
    let (child, shell) = (pid_after("child="), pid_after("shell="));
    assert!(alive(child) && alive(shell));

    assert!(rig.close(id_of(&out)).await.ok);
    eventually(|| !alive(child) && !alive(shell)).await;
}

#[tokio::test]
async fn dropping_the_manager_does_not_leave_programs_running() {
    let rig = Rig::new();
    let out = shown(&rig.start("echo pid=$$; exec sleep 60", 2_000).await);
    let pid: u32 = out
        .lines()
        .find_map(|l| l.strip_prefix("pid="))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid));

    drop(rig);
    eventually(|| !alive(pid)).await;
}

#[tokio::test]
async fn escape_sequences_are_removed_before_the_model_sees_them() {
    let rig = Rig::new();
    let out = shown(
        &rig.start(
            r#"printf '\033[31mred\033[0m plain\033]0;title\007 done\r\n'"#,
            5_000,
        )
        .await,
    );
    assert!(out.contains("red plain done"), "{out:?}");
    assert!(
        !out.contains('\u{1b}') && !out.contains('\r') && !out.contains("title"),
        "{out:?}"
    );
}

#[tokio::test]
async fn a_progress_bar_arrives_as_its_final_state_not_a_line_per_redraw() {
    let rig = Rig::new();
    let out = shown(
        &rig.start(
            r#"echo building; for p in 10 50 100; do printf '\rprogress %s%%' $p; sleep 0.05; done; echo; echo done"#,
            5_000,
        )
        .await,
    );
    assert!(out.contains("building\nprogress 100%\ndone"), "{out:?}");
    assert!(
        !out.contains("progress 10%") && !out.contains("progress 50%"),
        "{out:?}"
    );
}

#[tokio::test]
async fn a_full_screen_program_comes_back_as_a_snapshot_with_its_cursor() {
    let rig = Rig::new();
    // What `vim` and `less` do first: switch to the other screen and draw.
    let out = shown(
        &rig.start(
            r#"printf '\033[?1049h\033[2J\033[HMENU\033[3;1H> item one'; sleep 30"#,
            3_000,
        )
        .await,
    );
    assert!(out.contains("a full-screen program is running"), "{out:?}");
    assert!(
        out.contains("MENU") && out.contains("> item one"),
        "{out:?}"
    );
    assert!(out.contains("cursor at row 3 column 11"), "{out:?}");
    let id = id_of(&out);
    let again = shown(&rig.write(id, "", 500).await);
    assert!(
        again.contains("> item one"),
        "still the screen when asked again: {again:?}"
    );
}

#[tokio::test]
async fn a_program_that_asks_where_the_cursor_is_gets_an_answer() {
    let rig = Rig::new();
    // Raw mode, so the answer reaches `read` without waiting for a newline.
    let out = shown(
        &rig.start(
            r#"stty raw -echo; printf 'ab\033[6n'; IFS='[;' read -r -d R -t 3 _ row col; stty sane; echo "row=$row col=$col""#,
            6_000,
        )
        .await,
    );
    assert!(out.contains("row=1 col=3"), "{out:?}");
}

#[tokio::test]
async fn text_then_keys_are_typed_and_ctrl_d_ends_the_program() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("cat", 500).await));
    let echoed = shown(&rig.press(id, "hello", &["Enter"], 1_000).await);
    assert!(echoed.contains("hello"), "{echoed:?}");
    let ended = shown(&rig.press(id, "", &["Ctrl-D"], 2_000).await);
    assert!(ended.contains("exited with code 0"), "{ended:?}");
}

#[tokio::test]
async fn an_unknown_key_is_refused_before_anything_is_typed() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("cat", 500).await));
    let refused = rig.press(id, "should not appear", &["Hyper"], 500).await;
    assert!(!refused.ok, "{refused:?}");
    let message = format!("{refused:?}");
    assert!(
        message.contains("unknown key") && message.contains("PageDown"),
        "{message}"
    );
    // Nothing was typed: closing it shows no echo of the text.
    let after = shown(&rig.write(id, "", 500).await);
    assert!(!after.contains("should not appear"), "{after:?}");
}

#[tokio::test]
async fn less_is_a_screen_you_can_scroll_and_leave() {
    let rig = Rig::new();
    let first = shown(&rig.start("seq 1 100 | less", 4_000).await);
    assert!(
        first.contains("a full-screen program is running"),
        "{first}"
    );
    assert!(
        first.contains("\n23\n") || first.contains("\n23"),
        "{first}"
    );
    assert!(
        !first.contains("\n40"),
        "line 40 is not on the first screen: {first}"
    );
    let id = id_of(&first);
    let later = shown(&rig.press(id, "", &["PageDown"], 1_500).await);
    assert!(
        later.contains("\n40") || later.contains("\n30"),
        "scrolled: {later}"
    );
    let gone = shown(&rig.press(id, "q", &[], 3_000).await);
    assert!(gone.contains("exited with code 0"), "{gone}");
}

#[tokio::test]
async fn vim_can_edit_and_save_a_file() {
    let rig = Rig::new();
    let first = shown(&rig.start("vim -u NONE -N -n notes.txt", 5_000).await);
    assert!(
        first.contains("a full-screen program is running"),
        "{first}"
    );
    let id = id_of(&first);
    shown(
        &rig.press(id, "ihello from the model", &["Esc"], 1_500)
            .await,
    );
    let done = shown(&rig.press(id, ":wq", &["Enter"], 3_000).await);
    assert!(done.contains("exited with code 0"), "{done}");
    let saved = std::fs::read_to_string(rig.dir.path().join("notes.txt")).unwrap();
    assert_eq!(saved.trim_end(), "hello from the model");
}

#[tokio::test]
async fn a_flood_of_output_is_bounded_and_keeps_the_end() {
    let rig = Rig::new();
    let out = shown(&rig.start("seq 1 200000", 20_000).await);
    assert!(out.len() < 25_000, "was {} bytes", out.len());
    assert!(
        out.contains("200000"),
        "the end is what matters in a terminal"
    );
    assert!(
        out.contains("omitted"),
        "the model must be told it is partial"
    );
}

#[tokio::test]
async fn an_unknown_terminal_is_an_error_the_model_can_read() {
    let rig = Rig::new();
    let out = rig.write(99, "x", 100).await;
    assert!(!out.ok && out.error.unwrap().contains("no terminal 99"));
    assert!(!rig.close(99).await.ok);
}

#[tokio::test]
async fn only_a_few_terminals_can_be_open_at_once() {
    let rig = Rig::new();
    let mut ids = Vec::new();
    for _ in 0..8 {
        ids.push(id_of(&shown(&rig.start("sleep 30", 100).await)));
    }
    let ninth = rig.start("sleep 30", 100).await;
    assert!(
        !ninth.ok && ninth.error.unwrap().contains("pty_close"),
        "the model must know what to do"
    );
    for id in ids {
        rig.close(id).await;
    }
    assert!(rig.start("echo room again", 2_000).await.ok);
}

#[tokio::test]
async fn cancelling_returns_promptly_with_what_there_is() {
    let rig = Rig::new();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        stop.cancel();
    });
    let began = Instant::now();
    let tool = Arc::new(PtyStart::new(rig.ptys.clone()));
    let out = rig
        .run_with(
            tool,
            json!({"command": "sleep 30", "wait_ms": 30_000}),
            cancel,
        )
        .await;
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(out.ok, "{out:?}");
}

#[tokio::test]
async fn text_that_is_too_long_to_type_is_refused() {
    let rig = Rig::new();
    let first = shown(&rig.start(r#"read -p "> " x"#, 2_000).await);
    let out = rig.write(id_of(&first), &"a".repeat(20_000), 100).await;
    assert!(!out.ok, "{out:?}");
    rig.close(id_of(&first)).await;
}

#[test]
fn risks_match_what_each_tool_can_do() {
    let ptys = Arc::new(Ptys::default());
    // Starting a program and typing into one are as powerful as `bash`.
    assert_eq!(PtyStart::new(ptys.clone()).risk(), ToolRisk::ExternalEffect);
    assert_eq!(PtyWrite::new(ptys.clone()).risk(), ToolRisk::ExternalEffect);
    // Closing only ends a program this session started.
    assert_eq!(PtyClose::new(ptys).risk(), ToolRisk::ReadOnly);
}

// --- what a viewer sees (docs/notes/pty-pane.md) -------------------------------

use forge::session::terminals::Terminals;

#[tokio::test]
async fn a_viewer_reads_a_terminal_without_taking_anything_from_the_model() {
    let rig = Rig::new();
    let first = shown(
        &rig.start("echo one; sleep 0.5; echo two; sleep 30", 300)
            .await,
    );
    let id = id_of(&first);

    let listed = rig.ptys.list();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].running && listed[0].command.starts_with("echo one"));

    // A viewer sees both lines once the second has been printed...
    let mut seen = String::new();
    eventually(|| {
        seen = rig.ptys.read(id, 0).unwrap().text;
        seen.contains("two")
    })
    .await;
    assert!(seen.contains("one") && seen.contains("two"), "{seen:?}");

    // ...a second viewer asking from the start sees the same...
    assert_eq!(rig.ptys.read(id, 0).unwrap().text, seen);
    // ...asking from where the first stopped sees nothing new...
    let read = rig.ptys.read(id, 0).unwrap();
    assert_eq!(rig.ptys.read(id, read.next).unwrap().text, "");

    // ...and the model still gets the line it had not read yet.
    let polled = shown(&rig.write(id, "", 1_000).await);
    assert!(polled.contains("two"), "{polled}");
}

#[tokio::test]
async fn a_finished_terminal_is_listed_as_exited_with_its_code() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("sleep 0.3; exit 3", 50).await));
    eventually(|| rig.ptys.read(id, 0).unwrap().exit == Some(3)).await;
    assert!(!rig.ptys.list()[0].running);
    assert!(!rig.ptys.read(id, 0).unwrap().running);
}

#[tokio::test]
async fn a_viewer_that_falls_behind_is_told_it_missed_something() {
    let rig = Rig::new();
    // About 100 KiB, past the 64 KiB a viewer can read back.
    let id = id_of(&shown(
        &rig.start("yes xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx | head -c 100000; echo the-end; sleep 30", 3_000)
            .await,
    ));
    let mut read = rig.ptys.read(id, 0).unwrap();
    eventually(|| {
        read = rig.ptys.read(id, 0).unwrap();
        read.text.contains("the-end")
    })
    .await;
    assert!(read.lost, "the start is gone");
    assert!(read.text.len() <= 65 * 1024);
    // Asking again from where it stopped is not "lost".
    assert!(!rig.ptys.read(id, read.next).unwrap().lost);
}

#[tokio::test]
async fn there_is_nothing_to_read_from_a_terminal_that_does_not_exist() {
    let rig = Rig::new();
    assert!(rig.ptys.read(9, 0).is_none());
    assert!(rig.ptys.list().is_empty());
}

// --- a person typing (docs/notes/pty-pane.md, step 2) ---------------------------

/// What a viewer has read of a terminal so far.
fn everything(rig: &Rig, id: u32) -> String {
    rig.ptys.read(id, 0).unwrap().text
}

#[tokio::test]
async fn what_a_person_types_reaches_the_program() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("cat", 200).await));
    let ptys = rig.ptys.clone();
    tokio::task::spawn_blocking(move || ptys.write(id, "hello from a person\n"))
        .await
        .unwrap()
        .unwrap();
    eventually(|| everything(&rig, id).contains("hello from a person")).await;
}

#[tokio::test]
async fn the_model_and_a_person_can_both_type_and_neither_line_is_torn() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("cat", 200).await));
    for i in 0..15 {
        let ptys = rig.ptys.clone();
        let person =
            tokio::task::spawn_blocking(move || ptys.write(id, &format!("HUMAN-LINE-{i}\n")));
        let said = format!("MODEL-LINE-{i}\n");
        let model = rig.write(id, &said, 30);
        let (person, model) = tokio::join!(person, model);
        person.unwrap().unwrap();
        assert!(model.ok);
    }
    eventually(|| everything(&rig, id).contains("HUMAN-LINE-14")).await;
    eventually(|| everything(&rig, id).contains("MODEL-LINE-14")).await;
    let seen = everything(&rig, id);
    for line in seen.lines() {
        assert!(
            !(line.contains("HUMAN") && line.contains("MODEL")),
            "a line was torn: {line:?}"
        );
    }
    for i in 0..15 {
        assert!(seen.contains(&format!("HUMAN-LINE-{i}")), "{i} is missing");
        assert!(seen.contains(&format!("MODEL-LINE-{i}")), "{i} is missing");
    }
}

#[tokio::test]
async fn typing_to_nothing_or_too_much_is_an_error_not_a_hang() {
    let rig = Rig::new();
    assert!(
        rig.ptys
            .write(9, "x")
            .unwrap_err()
            .contains("no terminal 9")
    );

    let id = id_of(&shown(&rig.start("sleep 0.3", 20).await));
    let too_long = "x".repeat(8_001);
    assert!(
        rig.ptys
            .write(id, &too_long)
            .unwrap_err()
            .contains("at most")
    );

    // Once the program has ended there is nobody to type to.
    eventually(|| !rig.ptys.read(id, 0).unwrap().running).await;
    assert!(rig.ptys.write(id, "hi\n").unwrap_err().contains("exited"));
}
