use std::sync::Arc;

use forge::tools::todo_write::{TodoItem, TodoStatus, TodoWrite, render};
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn item(id: &str, content: &str, status: &str) -> Value {
    json!({"id": id, "content": content, "status": status})
}

async fn call(args: Value) -> ToolOutcome {
    let ctx = ToolContext {
        cwd: ".".into(),
        workspace_root: ".".into(),
        cancel: CancellationToken::new(),
        max_output_bytes: 20_000,
        call_id: "t".into(),
        artifacts_dir: None,
        mode: forge::security::permissions::PermissionMode::Work,
        write_lock: None,
        confine: None,
    };
    match Arc::new(TodoWrite).prepare(args) {
        Ok(invocation) => invocation.execute(ctx).await,
        Err(error) => ToolOutcome::fail(error),
    }
}

async fn refusal(items: Vec<Value>) -> String {
    let outcome = call(json!({ "items": items })).await;
    assert!(!outcome.ok, "accepted: {:?}", outcome.output);
    outcome.error.unwrap()
}

#[test]
fn it_changes_nothing_so_it_is_read_only() {
    let tool: Arc<dyn Tool> = Arc::new(TodoWrite);
    assert_eq!(tool.name(), "todo_write");
    assert_eq!(tool.risk(), ToolRisk::ReadOnly);
}

#[test]
fn statuses_are_snake_case_in_the_log_and_in_the_schema() {
    let written = serde_json::to_value(TodoItem {
        id: "1".into(),
        content: "c".into(),
        status: TodoStatus::InProgress,
        check: None,
    })
    .unwrap();
    assert_eq!(written, item("1", "c", "in_progress"));
    let schema = Arc::new(TodoWrite).parameters().to_string();
    for name in ["pending", "in_progress", "completed"] {
        assert!(schema.contains(name), "{name} missing: {schema}");
    }
}

#[test]
fn render_is_one_marked_line_per_item_in_order() {
    let items: Vec<TodoItem> = serde_json::from_value(json!([
        item("1", "read the spec", "completed"),
        item("2", "write the tool", "in_progress"),
        item("3", "write the notes", "pending"),
    ]))
    .unwrap();
    assert_eq!(
        render(&items),
        "[x] 1: read the spec\n[>] 2: write the tool\n[ ] 3: write the notes"
    );
}

#[tokio::test]
async fn success_returns_the_rendered_list() {
    let outcome = call(json!({"items": [item("a", "do it", "pending")]})).await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert_eq!(outcome.output.unwrap(), "[ ] a: do it");
}

// An empty tool result reads to a model like a failure, and some provider APIs
// reject it, so clearing has to say something.
#[tokio::test]
async fn an_empty_list_clears_and_says_so() {
    let outcome = call(json!({"items": []})).await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert_eq!(outcome.output.unwrap(), "Todo list cleared.");
    // The runtime can leave the reminder out entirely.
    assert_eq!(render(&[]), "");
}

#[tokio::test]
async fn ids_must_be_present_and_unique() {
    for bad in ["", "  "] {
        let error = refusal(vec![item(bad, "c", "pending")]).await;
        assert!(error.contains("items[0].id"), "{error}");
    }
    let error = refusal(vec![item("1", "a", "pending"), item("1", "b", "pending")]).await;
    assert!(error.contains("items[1].id"), "{error}");
    assert!(error.contains("its own id"), "{error}");
}

#[tokio::test]
async fn ids_stay_short() {
    let error = refusal(vec![item(&"9".repeat(21), "c", "pending")]).await;
    assert!(error.contains("items[0].id"), "{error}");
    assert!(error.contains("20"), "{error}");
}

// The list is shown in a terminal, where an escape sequence can rewrite lines.
#[tokio::test]
async fn content_cannot_carry_terminal_escapes() {
    let error = refusal(vec![item("1", "a\u{1b}[2Kb", "pending")]).await;
    assert!(error.contains("items[0].content"), "{error}");
}

// An id is printed on the checklist line, so a newline in it forges a line.
#[tokio::test]
async fn an_id_cannot_forge_a_checklist_line() {
    let error = refusal(vec![item("1\n[x] 2", "c", "pending")]).await;
    assert!(error.contains("items[0].id"), "{error}");
}

#[tokio::test]
async fn content_must_be_one_short_non_empty_line() {
    let long = "x".repeat(201);
    for (content, needle) in [
        ("", "empty"),
        ("   ", "empty"),
        ("a\nb", "single line"),
        ("a\rb", "single line"),
        ("a\u{2028}b", "single line"),
        (long.as_str(), "200"),
    ] {
        let error = refusal(vec![item("1", content, "pending")]).await;
        assert!(error.contains("items[0].content"), "{content:?}: {error}");
        assert!(error.contains(needle), "{content:?}: {error}");
    }
}

// The limit is in characters: a byte count would refuse non-English text early.
#[tokio::test]
async fn two_hundred_characters_are_allowed_whatever_their_width() {
    let outcome = call(json!({"items": [item("1", &"é".repeat(200), "pending")]})).await;
    assert!(outcome.ok, "{:?}", outcome.error);
}

#[tokio::test]
async fn at_most_thirty_items() {
    let items = |n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| item(&i.to_string(), "c", "pending"))
            .collect()
    };
    assert!(call(json!({"items": items(30)})).await.ok);
    let error = refusal(items(31)).await;
    assert!(error.contains("30"), "{error}");
}

#[tokio::test]
async fn at_most_one_item_in_progress() {
    let error = refusal(vec![
        item("1", "a", "in_progress"),
        item("2", "b", "in_progress"),
    ])
    .await;
    assert!(error.contains("in_progress"), "{error}");
    assert!(error.contains("pending"), "{error}");
}

#[tokio::test]
async fn an_item_may_carry_a_check_one_line_long_and_it_shows_in_the_list() {
    let mut with = item("1", "fix it", "pending");
    with["check"] = json!("pytest tests/test_a.py");
    let outcome = call(json!({ "items": [with.clone()] })).await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert!(
        outcome
            .output
            .unwrap()
            .contains("fix it (check: pytest tests/test_a.py)")
    );

    with["check"] = json!("pytest\nrm -rf x");
    assert!(refusal(vec![with]).await.contains("items[0].check"));
}
