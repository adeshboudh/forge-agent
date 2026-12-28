use forge::tools::ask_user::{Answer, AskUser, answers_text, parse};
use forge::tools::tool::{Tool, ToolContext, ToolOutcome};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn question(header: &str, options: &[(&str, &str)]) -> Value {
    json!({
        "header": header,
        "question": format!("Which {header}?"),
        "options": options.iter().map(|(l, d)| json!({"label": l, "description": d})).collect::<Vec<_>>(),
    })
}

fn two() -> Value {
    question("Size", &[("Small", "one file"), ("Big", "a feature")])
}

async fn call(args: Value) -> ToolOutcome {
    let tool: std::sync::Arc<dyn Tool> = std::sync::Arc::new(AskUser);
    match tool.prepare(args) {
        Ok(invocation) => {
            let ctx = ToolContext {
                cwd: ".".into(),
                workspace_root: ".".into(),
                cancel: CancellationToken::new(),
                max_output_bytes: 100_000,
                call_id: "t".into(),
                artifacts_dir: None,
                mode: forge::security::permissions::PermissionMode::Work,
                write_lock: None,
                confine: None,
            };
            invocation.execute(ctx).await
        }
        Err(error) => ToolOutcome::fail(error),
    }
}

#[tokio::test]
async fn a_good_call_pauses_the_run_and_says_the_answer_comes_as_a_message() {
    let outcome = call(json!({"questions": [two()]})).await;
    assert!(outcome.ok, "{outcome:?}");
    assert!(outcome.metadata.unwrap().get("pause").is_some());
    assert!(outcome.output.unwrap().contains("next message"));
}

#[tokio::test]
async fn calls_the_screen_could_not_show_are_refused_before_anything_stops() {
    let five: Vec<Value> = (0..5).map(|_| two()).collect();
    let cases = [
        json!({"questions": []}),
        json!({"questions": five}),
        json!({"questions": [question("Size", &[("Only", "one")])]}),
        json!({"questions": [question("Size", &[("A", ""), ("B", ""), ("C", ""), ("D", ""), ("E", "")])]}),
        json!({"questions": [question("A header that is far too long", &[("A", ""), ("B", "")])]}),
        json!({"questions": [question("Size", &[("Same", ""), ("same", "")])]}),
        json!({"questions": [question("Size", &[("", ""), ("B", "")])]}),
    ];
    for args in cases {
        let outcome = call(args.clone()).await;
        assert!(!outcome.ok, "accepted {args}");
        assert!(
            outcome.metadata.is_none(),
            "a refused call must not pause the run: {args}"
        );
        assert_eq!(parse(&args), None, "the screen would show {args}");
    }
}

#[test]
fn the_screen_reads_the_same_questions_from_a_logged_call() {
    let args = json!({"questions": [two()]});
    let found = parse(&args).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].options[1].label, "Big");
    assert!(!found[0].multi_select);
}

#[test]
fn answers_come_back_in_the_persons_voice_with_own_words_marked() {
    let args = json!({"questions": [two(), question("Gate", &[("Design", ""), ("Plan", ""), ("Final", "")])]});
    let questions = parse(&args).unwrap();
    let answers = [
        Answer {
            picked: vec![1],
            other: String::new(),
        },
        Answer {
            picked: vec![0, 2],
            other: " and also stuck ".into(),
        },
    ];
    assert_eq!(
        answers_text(&questions, &answers),
        "My answers:\n- Size: Big\n- Gate: Design; Final; (my own answer) and also stuck"
    );
    // Nothing picked and nothing written is said plainly, not left blank.
    assert_eq!(
        answers_text(&questions[..1], &[Answer::default()]),
        "My answers:\n- Size: (no answer)"
    );
    // A position that is not an option is skipped, never a panic.
    assert_eq!(
        answers_text(
            &questions[..1],
            &[Answer {
                picked: vec![9],
                other: String::new()
            }]
        ),
        "My answers:\n- Size: (no answer)"
    );
}

mod in_the_loop {
    use std::sync::Arc;

    use forge::agent::events::{EventPayload, StopReason};
    use forge::agent::runtime::{RunConfig, Runtime};
    use forge::providers::fake::{FakeProvider, calls_tool, says};
    use forge::session::{EventLog, MemoryLog};
    use forge::tools::ask_user::{AskUser, parse};
    use forge::tools::registry::ToolRegistry;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    async fn run(
        script: Vec<forge::providers::fake::FakeTurn>,
        with_tool: bool,
    ) -> (StopReason, MemoryLog) {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = ToolRegistry::default();
        if with_tool {
            registry.register(Arc::new(AskUser)).unwrap();
        }
        let config = RunConfig::new("fake-1", dir.path().to_owned());
        let runtime = Runtime::new(
            Arc::new(FakeProvider::new(script)),
            Arc::new(registry),
            config,
        );
        let mut log = MemoryLog::default();
        let (render, _) = tokio::sync::mpsc::channel(1);
        let reason = runtime
            .run("build it", &mut log, render, CancellationToken::new())
            .await
            .unwrap();
        (reason, log)
    }

    #[tokio::test]
    async fn the_run_ends_needing_input_and_the_questions_are_in_the_log() {
        let args = json!({"questions": [super::two()]});
        // A second reply is scripted; the model must never get it.
        let (reason, log) = run(
            vec![calls_tool("ask_user", args.clone()), says("never reached")],
            true,
        )
        .await;
        assert_eq!(reason, StopReason::NeedsInput);
        let kinds: Vec<&str> = log
            .events()
            .iter()
            .map(|e| match &e.payload {
                EventPayload::ToolCall { .. } => "call",
                EventPayload::ToolResult { .. } => "result",
                EventPayload::AssistantMessage { .. } => "assistant",
                _ => "",
            })
            .filter(|k| !k.is_empty())
            .collect();
        assert_eq!(
            kinds,
            ["call", "result"],
            "no assistant reply after the pause"
        );
        // What the screen will read back is exactly what the model sent.
        let logged = log.events().iter().find_map(|e| match &e.payload {
            EventPayload::ToolCall { tool, args, .. } if tool == "ask_user" => Some(args.clone()),
            _ => None,
        });
        assert_eq!(parse(&logged.unwrap()).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn without_the_flag_the_tool_does_not_exist_and_nothing_pauses() {
        let args = json!({"questions": [super::two()]});
        let (reason, _) = run(
            vec![calls_tool("ask_user", args), says("ok, doing it myself")],
            false,
        )
        .await;
        assert_ne!(reason, StopReason::NeedsInput);
    }
}
