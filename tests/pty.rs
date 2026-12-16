//! NAIVE: these assume Unix shell commands and a Unix terminal. The pty tool
//! itself builds on Windows (ConPTY), but its behaviour is not yet tested there.
#![cfg(unix)]

//! Interactive commands in a terminal (docs/notes/pty.md): started, driven,
//! polled and closed by the model.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use forge::tools::grep::Grep;
use forge::tools::pty::{PtyClose, PtyStart, PtyWrite, Ptys};
use forge::tools::read_file::ReadFile;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Rig {
    dir: TempDir,
    ptys: Arc<Ptys>,
    /// A session folder beside the workspace, as in a real run, so that
    /// reading a log needs the artifacts exception and not the workspace.
    session: Option<TempDir>,
}

impl Rig {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            ptys: Arc::new(Ptys::default()),
            session: None,
        }
    }

    /// A rig whose terminals keep logs.
    fn logged() -> Self {
        Self {
            session: Some(tempfile::tempdir().unwrap()),
            ..Self::new()
        }
    }

    fn artifacts(&self) -> Option<PathBuf> {
        self.session.as_ref().map(|s| s.path().join("artifacts"))
    }

    fn ctx(&self, cancel: CancellationToken) -> ToolContext {
        ToolContext {
            cwd: self.dir.path().into(),
            workspace_root: self.dir.path().into(),
            cancel,
            max_output_bytes: 20_000,
            call_id: "c1".into(),
            artifacts_dir: self.artifacts(),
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

/// The folder named on the `log:` line of a result.
fn log_dir(out: &str) -> PathBuf {
    let line = out
        .lines()
        .find_map(|l| l.strip_prefix("log: "))
        .unwrap_or_else(|| panic!("no log line in {out:?}"));
    PathBuf::from(line.split(" (").next().unwrap())
}

/// Grep the log until the line is there: the terminal writes it from another
/// thread, a moment after the call that returned.
async fn grep_until_found(rig: &Rig, pattern: &str, path: &Path) -> String {
    for _ in 0..100 {
        let outcome = rig
            .run(
                Arc::new(Grep),
                json!({"pattern": pattern, "path": path.to_str().unwrap()}),
            )
            .await;
        let text = outcome.output.clone().unwrap_or_default();
        if outcome.ok && !text.starts_with("No matches") {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{pattern} never reached the log");
}

#[tokio::test]
async fn output_past_what_the_model_saw_is_in_the_log_and_grep_finds_it() {
    let rig = Rig::logged();
    let out = shown(&rig.start("seq 1 200000", 20_000).await);
    assert!(out.contains("omitted"), "the model was shown only the end");
    assert!(
        !out.contains("\n123456\n"),
        "line 123456 was cut from what it saw"
    );
    let dir = log_dir(&out);
    assert!(dir.starts_with(rig.artifacts().unwrap()), "{dir:?}");
    // The session folder is outside the workspace, so this is the exception at work.
    assert!(!dir.starts_with(rig.dir.path()));
    let found = grep_until_found(&rig, "^123456$", &dir).await;
    assert!(found.contains("123456"), "{found}");
}

#[tokio::test]
async fn a_segment_can_be_read_with_read_file_too() {
    let rig = Rig::logged();
    let out = shown(&rig.start("echo first; echo second", 5_000).await);
    let dir = log_dir(&out);
    let mut text = String::new();
    eventually(|| {
        let segment = std::fs::read_dir(&dir)
            .ok()
            .and_then(|mut d| d.next())
            .and_then(Result::ok);
        text = segment
            .map(|e| std::fs::read_to_string(e.path()).unwrap_or_default())
            .unwrap_or_default();
        text.contains("second")
    })
    .await;
    assert_eq!(text, "first\nsecond\n", "plain text, whole lines");
    let first = dir.join("0001.log");
    let read = shown(
        &rig.run(Arc::new(ReadFile), json!({"path": first.to_str().unwrap()}))
            .await,
    );
    assert!(read.contains("second"), "{read}");
}

#[tokio::test]
async fn the_log_is_announced_once_and_again_only_when_output_was_cut() {
    let rig = Rig::logged();
    let first = shown(
        &rig.start("bash -c 'read go; seq 1 100000; sleep 30'", 1_000)
            .await,
    );
    assert!(first.contains("log: "), "{first}");
    let id = id_of(&first);
    let quiet = shown(&rig.write(id, "", 300).await);
    assert!(!quiet.contains("log: "), "nothing to say: {quiet}");
    let flood = shown(&rig.write(id, "go\n", 3_000).await);
    assert!(
        flood.contains("omitted") && flood.contains("log: "),
        "cut output points to the log"
    );
}

#[tokio::test]
async fn a_terminal_with_nowhere_to_keep_a_log_never_mentions_one() {
    let rig = Rig::new();
    let out = shown(&rig.start("echo plain", 3_000).await);
    assert!(out.contains("plain") && !out.contains("log"), "{out}");
}

#[tokio::test]
async fn the_logs_go_when_the_session_ends_and_a_finished_commands_log_stays_until_then() {
    let rig = Rig::logged();
    let out = shown(&rig.start("seq 1 50000", 10_000).await);
    assert!(
        out.contains("exited with code 0"),
        "the command is already over"
    );
    let dir = log_dir(&out);
    grep_until_found(&rig, "^50000$", &dir).await;
    assert!(dir.is_dir(), "searchable although the terminal is gone");
    let Rig { ptys, session, .. } = rig;
    drop(ptys);
    assert!(!dir.exists(), "the session is over, and so is its log");
    drop(session);
}

#[tokio::test]
async fn what_a_crashed_run_left_behind_is_cleared_when_the_first_terminal_starts() {
    let rig = Rig::logged();
    let stale = rig.artifacts().unwrap().join("terminals/1");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("0001.log"), "from the dead run\n").unwrap();
    let out = shown(&rig.start("echo fresh", 3_000).await);
    let dir = log_dir(&out);
    assert_eq!(dir, stale, "ids start again at 1");
    let mut text = String::new();
    eventually(|| {
        text = std::fs::read_to_string(dir.join("0001.log")).unwrap_or_default();
        text.contains("fresh")
    })
    .await;
    assert!(!text.contains("from the dead run"), "{text:?}");
}

#[tokio::test]
async fn a_log_that_cannot_be_made_is_said_once_and_the_terminal_still_works() {
    let mut rig = Rig::logged();
    // A file where the artifacts folder should be: nothing can be created.
    let session = rig.session.take().unwrap();
    std::fs::write(session.path().join("artifacts"), "in the way").unwrap();
    rig.session = Some(session);
    let first = shown(&rig.start("bash -c 'echo up; sleep 30'", 2_000).await);
    assert!(first.contains("up"), "the terminal works: {first}");
    assert!(first.contains("no log is being kept"), "{first}");
    let id = id_of(&first);
    let second = shown(&rig.write(id, "", 300).await);
    assert!(
        !second.contains("no log"),
        "said once, not every call: {second}"
    );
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
        seen = rig.ptys.read(id).unwrap().screen;
        seen.contains("two")
    })
    .await;
    assert!(seen.contains("one") && seen.contains("two"), "{seen:?}");

    // ...a second viewer, and the first looking again, see the same: a look
    // takes nothing, because each is a snapshot and not a share of a stream...
    assert_eq!(rig.ptys.read(id).unwrap().screen, seen);
    assert_eq!(rig.ptys.read(id).unwrap().screen, seen);

    // ...and the model still gets the line it had not read yet.
    let polled = shown(&rig.write(id, "", 1_000).await);
    assert!(polled.contains("two"), "{polled}");
}

#[tokio::test]
async fn a_finished_terminal_is_listed_as_exited_with_its_code() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("sleep 0.3; exit 3", 50).await));
    eventually(|| rig.ptys.read(id).unwrap().exit == Some(3)).await;
    assert!(!rig.ptys.list()[0].running);
    assert!(!rig.ptys.read(id).unwrap().running);
}

#[tokio::test]
async fn a_viewer_sees_the_screen_as_it_is_not_everything_that_scrolled_by() {
    let rig = Rig::new();
    let id = id_of(&shown(&rig.start("seq 1 200; sleep 30", 3_000).await));
    let mut screen = String::new();
    eventually(|| {
        screen = rig.ptys.read(id).unwrap().screen;
        screen.contains("200")
    })
    .await;
    let rows = screen.lines().count();
    assert!(rows <= 24, "{rows} rows: one screen, like a real terminal");
    assert!(
        !screen.contains("\n1\n"),
        "the start has scrolled off: {screen}"
    );
    // What scrolled off is in the log, for searching.
}

#[tokio::test]
async fn a_viewer_sees_a_full_screen_program_as_the_picture_it_drew() {
    let rig = Rig::new();
    // Clear the screen, draw at a position: only an emulator gets this right.
    let id = id_of(&shown(
        &rig.start(
            "printf 'junk\\n\\033[2J\\033[5;10HDRAWN HERE\\033[1;1HTOP'; sleep 30",
            1_000,
        )
        .await,
    ));
    let mut screen = String::new();
    eventually(|| {
        screen = rig.ptys.read(id).unwrap().screen;
        screen.contains("DRAWN HERE")
    })
    .await;
    let rows: Vec<&str> = screen.lines().collect();
    assert_eq!(rows[0], "TOP", "{screen:?}");
    assert_eq!(
        rows[4], "         DRAWN HERE",
        "row 5, column 10: {screen:?}"
    );
    assert!(!screen.contains("junk"), "cleared: {screen:?}");
}

#[tokio::test]
async fn a_viewer_is_told_a_log_could_not_be_made() {
    let rig = Rig::logged();
    // A file where the artifacts folder should be: nothing can be created.
    std::fs::write(rig.artifacts().unwrap(), "in the way").unwrap();
    let id = id_of(&shown(&rig.start("sleep 30", 300).await));
    let trouble = rig.ptys.read(id).unwrap().log_trouble;
    assert!(trouble.is_some_and(|t| !t.is_empty()));
}

#[tokio::test]
async fn a_viewer_is_told_when_the_log_stops_being_written_and_not_before() {
    let rig = Rig::logged();
    let out = shown(
        &rig.start("bash -c 'seq 1 5; read go; seq 1 100; sleep 30'", 1_000)
            .await,
    );
    let id = id_of(&out);
    assert_eq!(rig.ptys.read(id).unwrap().log_trouble, None, "{out}");
    // The disk goes away under the terminal: its log folder is deleted.
    std::fs::remove_dir_all(log_dir(&out)).unwrap();
    rig.write(id, "go\n", 500).await;
    let mut trouble = None;
    eventually(|| {
        trouble = rig.ptys.read(id).unwrap().log_trouble;
        trouble.is_some()
    })
    .await;
    assert!(trouble.is_some_and(|t| !t.is_empty()));
    // The terminal itself carries on.
    assert!(rig.ptys.read(id).unwrap().running);
}

#[tokio::test]
async fn there_is_nothing_to_read_from_a_terminal_that_does_not_exist() {
    let rig = Rig::new();
    assert!(rig.ptys.read(9).is_none());
    assert!(rig.ptys.list().is_empty());
}

// --- a person typing (docs/notes/pty-pane.md, step 2) ---------------------------

/// What a viewer has read of a terminal so far.
fn everything(rig: &Rig, id: u32) -> String {
    rig.ptys.read(id).unwrap().screen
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
    // Logged, because 30 lines and their echoes are more than a screen: what
    // scrolled off is in the log, the rest is on the screen.
    let rig = Rig::logged();
    let started = shown(&rig.start("cat", 200).await);
    let (id, logs) = (id_of(&started), log_dir(&started));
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
    let everything_so_far = || {
        let mut text = String::new();
        for entry in std::fs::read_dir(&logs).into_iter().flatten().flatten() {
            text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
        }
        text.push('\n');
        text + &self::everything(&rig, id)
    };
    eventually(|| everything_so_far().contains("MODEL-LINE-14")).await;
    eventually(|| everything_so_far().contains("HUMAN-LINE-14")).await;
    let seen = everything_so_far();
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
    eventually(|| !rig.ptys.read(id).unwrap().running).await;
    assert!(rig.ptys.write(id, "hi\n").unwrap_err().contains("exited"));
}
