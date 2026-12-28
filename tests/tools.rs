use std::path::PathBuf;
use std::sync::Arc;

use forge::tools::registry::ToolRegistry;
use forge::tools::tool::{Tool, ToolContext, ToolOutcome, ToolRisk, TypedTool, truncate};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn ctx(cancel: CancellationToken) -> ToolContext {
    ToolContext {
        cwd: PathBuf::from("/repo"),
        workspace_root: PathBuf::from("/repo"),
        cancel,
        max_output_bytes: 1024,
        call_id: "t".into(),
        artifacts_dir: None,
        mode: forge::security::permissions::PermissionMode::Work,
        write_lock: None,
        confine: None,
    }
}

#[derive(Deserialize, JsonSchema)]
struct EchoArgs {
    text: String,
    #[serde(default = "one")]
    times: u8,
}

fn one() -> u8 {
    1
}

struct Echo(&'static str);

impl TypedTool for Echo {
    type Args = EchoArgs;
    fn name(&self) -> &'static str {
        self.0
    }
    fn description(&self) -> &'static str {
        "Echo text back, optionally repeated."
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    fn validate(&self, args: &EchoArgs) -> Result<(), String> {
        if (1..=5).contains(&args.times) {
            Ok(())
        } else {
            Err("times: must be between 1 and 5".into())
        }
    }
    async fn run(&self, args: EchoArgs, ctx: ToolContext) -> ToolOutcome {
        if ctx.cancel.is_cancelled() {
            return ToolOutcome::fail("cancelled");
        }
        ToolOutcome::success(args.text.repeat(args.times.into()))
    }
}

fn echo() -> Arc<dyn Tool> {
    Arc::new(Echo("echo"))
}

/// Prepare then execute, the way the dispatcher will.
async fn call(args: Value) -> Result<ToolOutcome, String> {
    let invocation = echo().prepare(args)?;
    Ok(invocation.execute(ctx(CancellationToken::new())).await)
}

#[tokio::test]
async fn valid_arguments_reach_the_handler_typed() {
    let outcome = call(json!({"text": "ab", "times": 3})).await.unwrap();
    assert_eq!(outcome.output.as_deref(), Some("ababab"));
    let defaulted = call(json!({"text": "hi"})).await.unwrap();
    assert_eq!(defaulted.output.as_deref(), Some("hi"));
}

#[tokio::test]
async fn invalid_arguments_fail_in_prepare_and_name_the_field() {
    let wrong_type = call(json!({"text": 42})).await.unwrap_err();
    assert!(
        wrong_type.starts_with("Invalid arguments for echo"),
        "{wrong_type}"
    );
    assert!(wrong_type.contains("text"), "{wrong_type}");

    let out_of_range = call(json!({"text": "x", "times": 99})).await.unwrap_err();
    assert!(out_of_range.contains("times"), "{out_of_range}");
}

#[tokio::test]
async fn non_objects_are_rejected() {
    // serde would otherwise read `["x", 2]` into the struct by position.
    for bad in [Value::Null, json!("text"), json!([]), json!(["x", 2])] {
        assert!(call(bad.clone()).await.is_err(), "accepted {bad}");
    }
}

#[tokio::test]
async fn cancellation_is_visible_to_the_tool() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let invocation = echo().prepare(json!({"text": "x"})).unwrap();
    let outcome = invocation.execute(ctx(cancel)).await;
    assert_eq!(outcome.error.as_deref(), Some("cancelled"));
}

#[test]
fn schema_is_generated_from_the_argument_type() {
    let schema = echo().parameters();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["text"]));
    assert!(schema["properties"]["times"].is_object());
    assert!(schema.get("$schema").is_none());
}

#[test]
fn truncate_marks_what_it_cut() {
    assert_eq!(truncate("hello", 1024), ("hello".to_owned(), false));
    let (text, cut) = truncate(&"x".repeat(5000), 100);
    assert!(cut);
    assert!(text.contains("[truncated: 5000 bytes exceeded the 100 byte limit]"));
    assert_eq!(text.find("[truncated"), Some(102));
}

#[test]
fn truncate_cuts_on_a_character_boundary() {
    let (text, _) = truncate("ééé", 3);
    assert!(text.starts_with("é\n\n[truncated"), "{text}");
}

#[test]
fn registry_keeps_order_and_rejects_duplicates() {
    let mut registry = ToolRegistry::default();
    for name in ["gamma", "alpha", "beta"] {
        registry.register(Arc::new(Echo(name))).unwrap();
    }
    assert_eq!(registry.names(), ["gamma", "alpha", "beta"]);
    assert!(registry.get("hallucinated").is_none());

    let error = registry.register(Arc::new(Echo("alpha"))).unwrap_err();
    assert!(error.contains("already registered"));

    let schema = serde_json::to_value(&registry.schemas()[0]).unwrap();
    let mut keys: Vec<_> = schema.as_object().unwrap().keys().collect();
    keys.sort();
    // No vendor-shaped `function` wrapper: that belongs to the adapter.
    assert_eq!(keys, ["description", "name", "parameters"]);
}

/// A stable order keeps the prompt prefix identical whatever order the program
/// registers tools in.
#[test]
fn schemas_are_sorted_by_name() {
    let mut registry = ToolRegistry::default();
    for name in ["gamma", "alpha", "beta"] {
        registry.register(Arc::new(Echo(name))).unwrap();
    }
    let names: Vec<String> = registry.schemas().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["alpha", "beta", "gamma"]);
}
