use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use forge::tools::bash::Bash;
#[cfg(unix)]
use forge::tools::grep::Grep;
#[cfg(unix)]
use forge::tools::read_file::ReadFile;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Fixture {
    workspace: TempDir,
    session: TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            workspace: tempfile::tempdir().unwrap(),
            session: tempfile::tempdir().unwrap(),
        }
    }

    fn artifacts(&self) -> PathBuf {
        self.session.path().join("artifacts")
    }

    fn ctx(&self, call_id: &str, cancel: CancellationToken) -> ToolContext {
        ToolContext {
            cwd: self.workspace.path().into(),
            workspace_root: self.workspace.path().into(),
            cancel,
            max_output_bytes: 20_000,
            call_id: call_id.into(),
            artifacts_dir: Some(self.artifacts()),
            mode: forge::security::permissions::PermissionMode::Work,
            write_lock: None,
            confine: None,
        }
    }

    async fn call(&self, tool: Arc<dyn Tool>, args: Value, ctx: ToolContext) -> ToolOutcome {
        match tool.prepare(args) {
            Ok(invocation) => invocation.execute(ctx).await,
            Err(error) => ToolOutcome::fail(error),
        }
    }

    async fn bash(&self, command: &str) -> ToolOutcome {
        let ctx = self.ctx("call-1", CancellationToken::new());
        self.call(Arc::new(Bash), json!({"command": command}), ctx)
            .await
    }
}

fn text(outcome: &ToolOutcome) -> String {
    outcome.output.clone().or(outcome.error.clone()).unwrap()
}

#[test]
fn it_is_an_external_effect_so_work_and_full_both_ask() {
    let tool: Arc<dyn Tool> = Arc::new(Bash);
    assert_eq!(tool.risk(), ToolRisk::ExternalEffect);
}

#[tokio::test]
async fn runs_in_the_workspace_and_interleaves_both_streams() {
    let fx = Fixture::new();
    fs::write(fx.workspace.path().join("here"), "").unwrap();
    let outcome = fx.bash("ls; echo two >&2; echo three").await;
    assert!(outcome.ok);
    assert_eq!(text(&outcome), "exit code 0\nhere\ntwo\nthree\n");
}

#[tokio::test]
async fn a_failing_command_keeps_its_output() {
    let fx = Fixture::new();
    let outcome = fx.bash("echo why; exit 3").await;
    assert!(!outcome.ok);
    assert_eq!(text(&outcome), "exit code 3\nwhy\n");
}

#[tokio::test]
async fn stdin_is_empty() {
    let fx = Fixture::new();
    assert_eq!(text(&fx.bash("cat").await), "exit code 0\n");
}

#[tokio::test]
async fn timeout_and_cancel_kill_the_whole_process_group() {
    let fx = Fixture::new();
    // The grandchild would create the file if it survived.
    let command = "echo started; (sleep 2; touch survived) & sleep 30";
    let started = Instant::now();
    let ctx = fx.ctx("a", CancellationToken::new());
    let timed_out = fx
        .call(
            Arc::new(Bash),
            json!({"command": command, "timeout_seconds": 1}),
            ctx,
        )
        .await;
    assert!(
        text(&timed_out).contains("timed out after 1s"),
        "{timed_out:?}"
    );
    assert!(text(&timed_out).contains("started"));

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        trigger.cancel();
    });
    let ctx = fx.ctx("b", cancel);
    let cancelled = fx
        .call(Arc::new(Bash), json!({"command": command}), ctx)
        .await;
    assert!(text(&cancelled).contains("cancelled"), "{cancelled:?}");
    assert!(started.elapsed() < Duration::from_secs(10));

    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!fx.workspace.path().join("survived").exists());
}

#[tokio::test]
async fn a_background_job_does_not_outlive_the_command_or_stall_it() {
    let fx = Fixture::new();
    let started = Instant::now();
    let outcome = fx.bash("sleep 30 & echo done").await;
    assert_eq!(text(&outcome), "exit code 0\ndone\n");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[cfg(unix)]
#[tokio::test]
async fn long_output_is_cut_in_the_middle_and_saved_privately() {
    let fx = Fixture::new();
    let outcome = fx.bash("seq 1 5000").await;
    let shown = text(&outcome);
    assert!(shown.len() < 7_000, "{}", shown.len());
    assert!(shown.starts_with("exit code 0\n1\n2\n"));
    assert!(shown.ends_with("4999\n5000\n"));
    assert!(shown.contains("omitted"), "{shown}");

    let log = fx.artifacts().join("call-1.log");
    assert!(shown.contains(log.to_str().unwrap()), "{shown}");
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 5000);
    assert_eq!(
        fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let dir = fs::metadata(fx.artifacts()).unwrap().permissions().mode();
    assert_eq!(dir & 0o777, 0o700);

    // The model can read it back, though it is outside the workspace.
    let path = log.to_str().unwrap();
    for (tool, args, needle) in [
        (
            Arc::new(ReadFile) as Arc<dyn Tool>,
            json!({"path": path, "offset": 2500, "limit": 1}),
            "2500",
        ),
        (
            Arc::new(Grep),
            json!({"path": path, "pattern": "^2501$"}),
            "2501",
        ),
    ] {
        let ctx = fx.ctx("c", CancellationToken::new());
        let outcome = fx.call(tool, args, ctx).await;
        assert!(text(&outcome).contains(needle), "{outcome:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn nothing_else_outside_the_workspace_becomes_readable() {
    let fx = Fixture::new();
    fs::create_dir_all(fx.artifacts()).unwrap();
    let other = fx.session.path().join("other.jsonl");
    fs::write(&other, "private").unwrap();
    std::os::unix::fs::symlink(&other, fx.artifacts().join("link.log")).unwrap();

    for path in [
        other.clone(),
        fx.artifacts().join("../other.jsonl"),
        fx.artifacts().join("link.log"),
    ] {
        let ctx = fx.ctx("c", CancellationToken::new());
        let args = json!({"path": path.to_str().unwrap()});
        let outcome = fx.call(Arc::new(ReadFile), args, ctx).await;
        assert!(!outcome.ok, "{path:?}");
    }
}

#[tokio::test]
async fn a_hostile_call_id_stays_inside_artifacts_and_overwrites_nothing() {
    let fx = Fixture::new();
    for _ in 0..2 {
        let ctx = fx.ctx("../../evil", CancellationToken::new());
        let args = json!({"command": "seq 1 5000"});
        assert!(fx.call(Arc::new(Bash), args, ctx).await.ok);
    }
    let entries: Vec<_> = fs::read_dir(fx.artifacts()).unwrap().collect();
    assert_eq!(entries.len(), 2);
    assert_eq!(fs::read_dir(fx.session.path()).unwrap().count(), 1);
}
