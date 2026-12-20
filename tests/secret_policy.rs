//! Policy: nobody reads a secrets file through a tool, whatever the mode.
//! The check is in the path layer, below the permission decision, so no mode
//! (`full`, `sandbox`) and no approval can lift it. An agent that needs a value
//! in `.env` sets it with a command and checks it is there by its length.

use std::sync::Arc;

use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, calls_tool, says};
use forge::security::permissions::PermissionMode;
use forge::session::{EventLog, MemoryLog};
use forge::tools::grep::Grep;
use forge::tools::read_file::ReadFile;
use forge::tools::registry::ToolRegistry;
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn no_mode_lets_a_tool_read_a_secrets_file_but_a_template_is_fine() {
    for mode in [
        PermissionMode::Plan,
        PermissionMode::Work,
        PermissionMode::Full,
        PermissionMode::Sandbox,
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "TOKEN=hunter2\n").unwrap();
        std::fs::write(dir.path().join(".env.staging.example"), "TOKEN=\n").unwrap();
        let provider = Arc::new(FakeProvider::new(vec![
            calls_tool("read_file", json!({"path": ".env"})),
            calls_tool("grep", json!({"pattern": "hunter2"})),
            calls_tool("read_file", json!({"path": ".env.staging.example"})),
            says("done"),
        ]));
        let mut registry = ToolRegistry::default();
        registry.register(Arc::new(ReadFile)).unwrap();
        registry.register(Arc::new(Grep)).unwrap();
        let mut config = RunConfig::new("fake-1", dir.path().to_owned());
        config.mode = mode;
        let runtime = Runtime::new(provider, Arc::new(registry), config);
        let mut log = MemoryLog::default();
        let (render, _) = tokio::sync::mpsc::channel(1);
        runtime
            .run("look", &mut log, render, CancellationToken::new())
            .await
            .unwrap();
        let results: Vec<(bool, String)> = log
            .events()
            .iter()
            .filter_map(|e| match &e.payload {
                EventPayload::ToolResult {
                    ok, output, error, ..
                } => Some((*ok, output.clone().or(error.clone()).unwrap_or_default())),
                _ => None,
            })
            .collect();
        let label = mode.label();
        assert!(!results[0].0, "{label}: .env was read: {results:?}");
        assert!(results[0].1.contains("secrets file"), "{label}: {results:?}");
        // A search never finds the value inside it either.
        assert!(results[1].1.starts_with("No matches"), "{label}: {results:?}");
        // A template names variables and holds no values.
        assert!(results[2].0 && results[2].1.contains("TOKEN"), "{label}: {results:?}");
    }
}
