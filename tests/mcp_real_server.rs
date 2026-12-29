//! Opt-in smoke test against a real MCP server. Ignored by default: it needs
//! a program we do not ship. Set FORGE_MCP_SMOKE to a JSON object like
//! `{"command":"node","args":["cli.js"],"url":"data:text/html,<h1>hi</h1>"}`
//! (optionally `"tools": [...]` for an allowlist, and `"calls": [["tool", {args}], ...]`
//! to choose the calls made; without `calls` it calls Playwright's navigate and snapshot)
//! and run `cargo test --test mcp_real_server -- --ignored --nocapture`.
//! It prints what the server offered and what a call returned, so a person can
//! see the real protocol traffic our fake servers only imitate.
//!
//! Playwright MCP writes `.playwright-mcp/` into the current directory, which
//! for `cargo test` is the repository. It ignores itself in git; delete it after.

use std::path::PathBuf;

use forge::mcp::config::ServerConfig;
use forge::mcp::servers;
use forge::providers::provider::ModelToolCall;
use forge::security::commands::CommandRules;
use forge::security::permissions::PermissionMode;
use forge::tools::dispatcher::{check, execute};
use forge::tools::registry::ToolRegistry;
use forge::tools::tool::ToolContext;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn ctx() -> ToolContext {
    ToolContext {
        cwd: PathBuf::from("."),
        workspace_root: PathBuf::from("."),
        cancel: CancellationToken::new(),
        max_output_bytes: 4000,
        call_id: "smoke".into(),
        artifacts_dir: None,
        mode: PermissionMode::Auto,
        write_lock: None,
        confine: None,
    }
}

#[tokio::test]
#[ignore = "needs a real MCP server; see the file comment"]
async fn a_real_server_lists_validates_and_runs_a_tool() {
    let spec: Value = serde_json::from_str(&std::env::var("FORGE_MCP_SMOKE").unwrap()).unwrap();
    let server = ServerConfig {
        screen: None,
        name: "smoke".into(),
        command: spec["command"].as_str().unwrap().into(),
        args: spec["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect(),
        env: vec![],
        pass_env: vec![],
        read_only: vec![],
        tools: spec.get("tools").map(|t| {
            t.as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap().to_owned())
                .collect()
        }),
    };
    let started = servers::start(&[server]).await;
    println!(
        "{} tools, {} warnings",
        started.tools.len(),
        started.warnings.len()
    );
    for w in &started.warnings {
        println!("WARNING: {w}");
    }
    let mut registry = ToolRegistry::default();
    for tool in started.tools {
        registry.register(tool).unwrap();
    }
    for schema in registry.schemas() {
        println!("  {}", schema.name);
    }

    let call = |name: &str, args: Value| ModelToolCall {
        id: "c".into(),
        name: name.into(),
        args,
    };
    // Which calls to make: `"calls": [["tool", {args}], ...]`, tool names as the
    // server spells them. Default is the two Playwright calls this was written for.
    let calls: Vec<(String, Value)> = match spec.get("calls").and_then(Value::as_array) {
        Some(list) => list
            .iter()
            .map(|c| {
                (
                    format!("mcp__smoke__{}", c[0].as_str().unwrap()),
                    c[1].clone(),
                )
            })
            .collect(),
        None => vec![
            (
                "mcp__smoke__browser_navigate".into(),
                json!({"url": spec["url"].as_str().unwrap()}),
            ),
            ("mcp__smoke__browser_snapshot".into(), json!({})),
        ],
    };
    for (name, args) in calls {
        let name = name.as_str();
        let checked = check(
            &registry,
            PermissionMode::Auto,
            &CommandRules::default(),
            None,
            None,
            &call(name, args),
        )
        .unwrap_or_else(|e| panic!("{name} refused: {e:?}"));
        let outcome = execute(checked, ctx()).await;
        println!(
            "--- {name}: ok={}\n{}",
            outcome.ok,
            outcome.output.or(outcome.error).unwrap_or_default()
        );
    }
}
