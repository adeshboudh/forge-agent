//! Runs the real binary against a mock model server.

mod support;

use std::fs;
use std::process::{Command, Output};

use serde_json::json;

fn forge(home: &std::path::Path, url: &str, key: Option<&str>) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .env_clear()
        .envs(support::os_basics())
        .env("HOME", home)
        .env("FORGE_SECRET_STORE", "file")
        .env("FORGE_BASE_URL", url)
        .current_dir(home);
    if let Some(key) = key {
        command.env("MODEL_API_KEY", key);
    }
    command
}

async fn output(mut command: Command) -> Output {
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

/// The model is told about the browser without anything being started: the
/// `npx` here is an empty file.
#[tokio::test]
async fn the_model_is_offered_the_browser_unless_it_is_off() {
    let answer = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "hi"}}]});
    // Without the screenshot: nothing says that this model sees pictures.
    for (setting, expected) in [("on", 13), ("off", 0)] {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::write(bin.join(if cfg!(windows) { "npx.cmd" } else { "npx" }), "").unwrap();
        let mut path = vec![bin];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let mock = support::serve(vec![(200, answer.to_string())]).await;
        let mut command = forge(home.path(), &mock.url, Some("k"));
        command
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("FORGE_BROWSER", setting)
            .arg("hello");
        let done = output(command).await;
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        let body = mock.seen.lock().unwrap()[0].body.clone();
        let offered = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t.to_string().contains("mcp__browser__browser_"))
            .count();
        assert_eq!(offered, expected, "FORGE_BROWSER={setting}");
        assert!(!home.path().join(".forge-agent/browser").exists());
    }
}

#[tokio::test]
async fn reads_a_file_and_answers() {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("note.txt"), "the sky is green\n").unwrap();
    let tool_call = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
        "function": {"name": "read_file", "arguments": "{\"path\":\"note.txt\"}"}}]}}]});
    // An escape sequence that would clear the screen if printed raw.
    let answer = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "It says green.\u{1b}[2J"}}]});
    let mock = support::serve(vec![
        (200, tool_call.to_string()),
        (200, answer.to_string()),
    ])
    .await;

    let mut command = forge(home.path(), &mock.url, Some("k"));
    command.args(["--model", "muse-spark-1.3-contributor", "what colour?"]);
    let done = output(command).await;
    let (stdout, stderr) = (
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr),
    );

    assert!(done.status.success(), "{stderr}");
    assert!(stdout.contains("It says green."), "{stdout}");
    assert!(
        !stdout.contains('\u{1b}'),
        "raw escape reached the terminal"
    );
    assert!(stderr.contains("read_file"), "{stderr}");
    // The data terms of a model that trains on your work are stated on every run.
    assert!(stderr.contains("train"), "{stderr}");

    let second = mock.seen.lock().unwrap()[1].body.clone();
    let result = second["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(result["role"], "tool");
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("the sky is green")
    );

    let sessions = home.path().join(".forge-agent/sessions");
    let logs = fs::read_dir(sessions)
        .unwrap()
        .filter(|f| {
            f.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "jsonl")
        })
        .count();
    assert_eq!(logs, 1);
}

#[tokio::test]
async fn a_missing_key_or_prompt_is_a_usage_error() {
    let home = tempfile::tempdir().unwrap();

    let mut command = forge(home.path(), "http://127.0.0.1:1/v1", None);
    command.arg("hi");
    let done = output(command).await;
    assert_eq!(done.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&done.stderr).contains("MODEL_API_KEY"));

    let done = output(forge(home.path(), "http://127.0.0.1:1/v1", Some("k"))).await;
    assert_eq!(done.status.code(), Some(2));
}

#[tokio::test]
async fn a_failed_run_exits_nonzero_and_says_why() {
    let home = tempfile::tempdir().unwrap();
    let body = json!({"error": {"message": "Unauthorized", "type": "authentication_error"}});
    let mock = support::serve(vec![(401, body.to_string())]).await;
    let mut command = forge(home.path(), &mock.url, Some("bad"));
    command.arg("hi");
    let done = output(command).await;

    assert_eq!(done.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&done.stderr).contains("Unauthorized"));
}

/// One run where the model asks to run a command that leaves a file behind,
/// with nobody at a terminal. Returns whether the command ran.
async fn command_ran_unattended(extra: &[&str]) -> bool {
    ran_unattended(extra, "echo ran> marker.txt").await
}

async fn ran_unattended(extra: &[&str], command: &str) -> bool {
    let home = tempfile::tempdir().unwrap();
    let args = json!({ "command": command }).to_string();
    let call = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
        "function": {"name": "bash", "arguments": args}}]}}]});
    let done = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "done"}}]});
    let mock = support::serve(vec![(200, call.to_string()), (200, done.to_string())]).await;
    let mut command = forge(home.path(), &mock.url, Some("k"));
    command.args(extra).arg("make a marker");
    // Piped stdin is how a container run looks: nobody can answer a question.
    command.stdin(std::process::Stdio::null());
    assert!(output(command).await.status.success());
    home.path().join("marker.txt").exists()
}

#[tokio::test]
async fn with_nobody_to_ask_each_mode_runs_what_it_does_not_ask_about() {
    const SKIP: &str = "--dangerously-skip-permissions";
    let deletes = "touch marker.txt; rm -f other";
    for (mode, echo, delete) in [
        // No `--mode` is `auto`.
        (&[][..], true, false),
        (&["--mode", "auto"], true, false),
        (&["--mode", "work"], false, false),
        (&[SKIP], true, true),
    ] {
        assert_eq!(command_ran_unattended(mode).await, echo, "{mode:?} echo");
        assert_eq!(ran_unattended(mode, deletes).await, delete, "{mode:?} rm");
    }
}

#[tokio::test]
async fn the_old_modes_and_the_flag_misused_are_errors_that_say_what_to_do() {
    let home = tempfile::tempdir().unwrap();
    for (args, says) in [
        (&["--mode", "full"][..], "`auto`"),
        (&["--mode", "sandbox"], "--dangerously-skip-permissions"),
        (&["--mode", "bypass"], "--dangerously-skip-permissions"),
        (&["--mode", "nope"], "plan|work|auto"),
        (&["--mode", "plan", "--dangerously-skip-permissions"], "cannot be used with"),
        (&["tui", "--mode", "full"], "`auto`"),
    ] {
        let mut command = forge(home.path(), "http://127.0.0.1:1", Some("k"));
        command.args(args);
        let out = output(command).await;
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success() && text.contains(says), "{args:?}: {text}");
    }
}

#[tokio::test]
async fn max_turns_ends_a_run_that_would_go_on() {
    let home = tempfile::tempdir().unwrap();
    // The model asks for a tool every time, so only the limit can stop it.
    let call = json!({"choices": [{"finish_reason": "tool_calls", "message": {
        "role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function",
        "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}]}}]});
    fs::write(home.path().join("a.txt"), "x").unwrap();
    let mock = support::serve(vec![(200, call.to_string()); 5]).await;
    let mut command = forge(home.path(), &mock.url, Some("k"));
    command.args(["--max-turns", "2", "loop"]);
    let done = output(command).await;
    assert!(
        !done.status.success(),
        "a run that hit its limit did not finish"
    );
    assert_eq!(mock.seen.lock().unwrap().len(), 2, "two turns, then stop");
}

/// From the settings file to the request and the log, through the real program.
#[tokio::test]
async fn the_chosen_level_of_thinking_reaches_the_model_and_the_log() {
    let answer = json!({"choices": [{"finish_reason": "stop", "message": {
        "role": "assistant", "content": "hi"}}]});
    // The second model was never given a level: what was chosen stays with its model.
    for (model, sent) in [("m1", json!("high")), ("m2", serde_json::Value::Null)] {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".forge-agent");
        let mut book = forge::providers::pricing::PriceBook::default();
        book.insert_efforts("meta", "m1", &["low", "high"]);
        book.insert_efforts("meta", "m2", &["low", "high"]);
        book.save(&dir).unwrap();
        let settings = forge::providers::selection::Selection::in_dir(&dir);
        settings.select("meta", model).unwrap();
        settings.set_thinking("meta", "m1", Some("high")).unwrap();
        let mock = support::serve(vec![(200, answer.to_string())]).await;
        let mut command = forge(home.path(), &mock.url, Some("k"));
        command.env("FORGE_BROWSER", "off").arg("hello");
        let done = output(command).await;
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        assert_eq!(mock.seen.lock().unwrap()[0].body["reasoning_effort"], sent, "{model}");
        let log = fs::read_dir(dir.join("sessions")).unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .unwrap();
        let first = fs::read_to_string(log).unwrap().lines().next().unwrap().to_owned();
        println!("{first}");
        let first: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first["effort"], sent, "{model}");
    }
}
