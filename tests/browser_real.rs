//! The built-in browser against a real page, from the model's call to the
//! click. Ignored by default: it opens a window, needs Node.js and an installed
//! Chromium browser, and downloads the driver the first time.
//! Run `cargo test --test browser_real -- --ignored --nocapture`.

use std::path::Path;

use forge::mcp::browser;
use forge::providers::provider::ModelToolCall;
use forge::security::commands::CommandRules;
use forge::security::permissions::{PermissionDecision, PermissionMode};
use forge::tools::dispatcher::{check, execute};
use forge::tools::registry::ToolRegistry;
use forge::tools::tool::ToolContext;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const PAGE: &str = r#"<title>Shop</title><style>.t{display:inline-block;width:80px;height:80px;margin:4px}</style>
<i class=t style="background:green"></i><i class=t style="background:red"></i><h1>Hello</h1><input aria-label="Name">
<button onclick="document.querySelector('h1').textContent='Hi '+document.querySelector('input').value;console.error('boom')">Greet</button>"#;

async fn serve() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = stream.read(&mut [0u8; 4096]).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    PAGE.len()
                );
                let _ = stream.write_all((head + PAGE).as_bytes()).await;
            });
        }
    });
    address
}

async fn call(registry: &ToolRegistry, cwd: &Path, tool: &str, args: Value) -> (bool, String) {
    // What the model has to say about each step that does something. The driver
    // refuses arguments it does not know, so this also tests that it is removed.
    let mut args = args;
    if forge::mcp::risk::ACTS.contains(&tool) {
        args["risk"] = json!("low");
    }
    let call = ModelToolCall {
        id: "c".into(),
        name: format!("mcp__browser__{tool}"),
        args,
    };
    let Ok(checked) = check(
        registry,
        PermissionMode::Auto,
        &CommandRules::default(),
        None,
        None,
        &call,
    ) else {
        panic!("{tool} was refused before it ran");
    };
    // A local page in `auto`: nothing here may stop to ask.
    assert_eq!(checked.decision, PermissionDecision::Allow, "{tool}");
    let ctx = ToolContext {
        cwd: cwd.into(),
        workspace_root: cwd.into(),
        cancel: CancellationToken::new(),
        max_output_bytes: 8000,
        call_id: "c".into(),
        artifacts_dir: Some(cwd.join("artifacts")),
        mode: PermissionMode::Auto,
        write_lock: None,
        confine: None,
    };
    let outcome = execute(checked, ctx).await;
    let text = format!("{outcome:?}").replace("\\n", "\n").replace("\\\"", "\"");
    println!("== {tool}\n{text}\n");
    (outcome.ok, text)
}

fn reference(snapshot: &str, element: &str) -> String {
    let line = snapshot.lines().find(|l| l.contains(element)).unwrap();
    line.split("[ref=").nth(1).unwrap().split(']').next().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens a real browser; see the file comment"]
async fn a_page_is_opened_read_typed_into_clicked_and_checked() {
    let home = tempfile::tempdir().unwrap();
    let mut registry = ToolRegistry::default();
    for tool in browser::tools(home.path(), &[]) {
        registry.register(tool).unwrap();
    }
    assert!(!home.path().join(".forge-agent").exists(), "nothing started yet");
    let url = serve().await;
    let cwd = home.path();

    let (ok, text) = call(&registry, cwd, "browser_navigate", json!({"url": url})).await;
    assert!(ok, "{text}");
    let (_, page) = call(&registry, cwd, "browser_snapshot", json!({})).await;
    let (name, greet) = (reference(&page, "\"Name\""), reference(&page, "\"Greet\""));
    let typed = json!({"target": name, "text": "Ada"});
    assert!(call(&registry, cwd, "browser_type", typed).await.0);
    assert!(call(&registry, cwd, "browser_click", json!({"target": greet})).await.0);
    let wait = json!({"text": "Hi Ada"});
    assert!(call(&registry, cwd, "browser_wait_for", wait).await.0);
    let (_, page) = call(&registry, cwd, "browser_snapshot", json!({})).await;
    assert!(page.contains("Hi Ada"), "{page}");
    // The picture is kept, and the refs still stand after it (the key press
    // below would ask otherwise). `FORGE_KEEP_SHOT` copies it out to look at.
    let whole = json!({"fullPage": true});
    for args in [json!({}), whole, json!({"target": greet, "element": "Greet"})] {
        let (ok, text) = call(&registry, cwd, "browser_take_screenshot", args).await;
        assert!(ok && text.contains("image/png"), "{text}");
    }
    let shots: Vec<_> = std::fs::read_dir(cwd.join("artifacts")).unwrap().flatten().collect();
    assert_eq!(shots.len(), 3);
    if let Some(keep) = std::env::var_os("FORGE_KEEP_SHOT") {
        for shot in &shots {
            std::fs::copy(shot.path(), Path::new(&keep).join(shot.file_name())).unwrap();
        }
    }
    // A whole turn in one call: type, click, look.
    let low = |tool: &str, mut args: Value| {
        args["risk"] = json!("low");
        json!({"tool": tool, "args": args})
    };
    let steps = json!([
        low("browser_type", json!({"target": name, "text": "Grace"})),
        low("browser_click", json!({"target": greet})),
        {"tool": "browser_wait_for", "args": {"text": "Hi Grace"}},
        {"tool": "browser_snapshot", "args": {}},
        {"tool": "browser_take_screenshot", "args": {}},
    ]);
    let (ok, text) = call(&registry, cwd, "browser_batch", json!({"steps": steps})).await;
    assert!(ok && text.contains("Hi Grace") && text.contains("image/png"), "{text}");
    let errors = json!({"level": "error"});
    assert!(call(&registry, cwd, "browser_console_messages", errors).await.1.contains("boom"));
    // The refs still stand after reading the console: no question, and it works.
    assert!(call(&registry, cwd, "browser_press_key", json!({"key": "Tab"})).await.0);
    assert!(call(&registry, cwd, "browser_close", json!({})).await.0);
    // Closing is not the end: the next call opens a new one. It is left open,
    // as when forge is quit in the middle; the window has to go with it.
    assert!(call(&registry, cwd, "browser_navigate", json!({"url": url})).await.0);
}
