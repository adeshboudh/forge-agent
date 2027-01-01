//! A picture's whole way: an MCP server returns it, a file and a line in the
//! log keep it, and the next request shows it, also in a later process.
#![cfg(unix)]

use std::path::Path;
use std::sync::Arc;

use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::mcp::tool::{Connection, RemoteTool};
use forge::mcp::{McpClient, McpTool};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::pricing::PriceBook;
use forge::providers::provider::{ModelMessage, ModelRequest};
use forge::session::EventLog;
use forge::session::store::{JsonlSession, log_path};
use forge::tools::registry::ToolRegistry;
use serde_json::json;

/// The tests here take turns. Some start a program and some reopen a session in
/// the same process. A new program holds copies of this process's open files
/// until its `exec`, a lock on another test's session among them, and that
/// session would then be "in use".
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const TILES: &[u8] = include_bytes!("fixtures/tiles.png");

/// A server that answers its one call with text, a picture, and something that
/// only says it is a picture.
async fn registry(pictures: bool) -> ToolRegistry {
    use base64::{Engine, prelude::BASE64_STANDARD};
    let (good, bad) = (BASE64_STANDARD.encode(TILES), BASE64_STANDARD.encode("<svg>"));
    let script = format!(
        r#"read l
echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-06-18","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"s","version":"0"}}}}}}'
read l; read l
echo '{{"jsonrpc":"2.0","id":2,"result":{{"content":[{{"type":"text","text":"took it"}},{{"type":"image","mimeType":"image/png","data":"{good}"}},{{"type":"image","mimeType":"image/png","data":"{bad}"}}]}}}}'
read l"#
    );
    let mut client = McpClient::spawn("sh", &["-c".into(), script], &[], &[], None).unwrap();
    client.initialize().await.unwrap();
    let shot = McpTool {
        name: "shot".into(),
        description: String::new(),
        input_schema: json!({"type": "object"}),
    };
    let tool = RemoteTool::new("s", shot, Connection::open(client), true, None).unwrap();
    let tool = if pictures { tool.with_pictures() } else { tool };
    let mut registry = ToolRegistry::default();
    registry.register(Arc::new(tool)).unwrap();
    registry
}

/// One run on the session in `dir`. Returns the last request.
async fn run(
    dir: &Path,
    resume: bool,
    registry: ToolRegistry,
    sees: bool,
    replies: Vec<FakeTurn>,
) -> ModelRequest {
    let mut log = if resume {
        JsonlSession::open(dir, "a").unwrap()
    } else {
        JsonlSession::create(dir, "a").unwrap()
    };
    let mut book = PriceBook::default();
    if sees {
        book.insert_sees_images("fake", "fake-1");
    }
    let mut config = RunConfig::new("fake-1", dir.to_path_buf());
    config.artifacts_dir = Some(dir.join("a").join("artifacts"));
    let provider = Arc::new(FakeProvider::new(replies));
    let (sender, _) = tokio::sync::mpsc::channel(1);
    Runtime::new(provider.clone(), Arc::new(registry), config)
        .with_pricing(Arc::new(book))
        .run("look", &mut log, sender, Default::default())
        .await
        .unwrap();
    provider.requests().pop().unwrap()
}

/// The tool result in a request: its text, and the pictures with it.
fn result(request: &ModelRequest) -> (String, Vec<Vec<u8>>) {
    let found = request.messages.iter().find_map(|m| match m {
        ModelMessage::Tool { content, images, .. } => Some((
            content.clone(),
            images.iter().map(|i| i.data.to_vec()).collect(),
        )),
        _ => None,
    });
    found.expect("a tool result")
}

#[tokio::test]
async fn a_picture_is_a_file_and_a_line_in_the_log_and_is_shown_again_after_a_resume() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let replies = || vec![calls_tool("mcp__s__shot", json!({})), says("done")];
    let sent = run(dir.path(), false, registry(true).await, true, replies()).await;
    let (text, images) = result(&sent);
    assert_eq!(images, [TILES]);
    assert!(text.contains("took it"), "{text}");
    assert!(text.ends_with("[a picture is not shown: it is not a PNG, JPEG or WebP]"), "{text}");

    let log = std::fs::read_to_string(log_path(dir.path(), "a")).unwrap();
    let line = log.lines().find(|l| l.contains("tool.result")).unwrap();
    println!("{line}");
    assert!(!log.contains("iVBOR"), "no base64 in the log");
    let event: forge::agent::events::Event = serde_json::from_str(line).unwrap();
    let EventPayload::ToolResult { pictures, .. } = event.payload else {
        panic!()
    };
    assert_eq!((pictures.len(), pictures[0].bytes), (1, TILES.len() as u64));
    let file = dir.path().join("a/artifacts").join(&pictures[0].file);
    assert_eq!(std::fs::read(&file).unwrap(), TILES);

    // A later process, then a model that cannot see, then a lost file.
    let again = |sees| run(dir.path(), true, ToolRegistry::default(), sees, vec![says("ok")]);
    assert_eq!(result(&again(true).await), (text, vec![TILES.to_vec()]));
    let (text, images) = result(&again(false).await);
    assert!(images.is_empty() && text.contains("this model takes no pictures"), "{text}");
    std::fs::remove_file(file).unwrap();
    let (text, images) = result(&again(true).await);
    assert!(images.is_empty() && text.contains("its file is gone"), "{text}");
}

#[tokio::test]
async fn pictures_of_a_server_that_was_not_given_leave_are_neither_kept_nor_sent() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let replies = vec![calls_tool("mcp__s__shot", json!({})), says("done")];
    let (text, images) = result(&run(dir.path(), false, registry(false).await, true, replies).await);
    assert!(images.is_empty() && text.contains("2 picture(s) not shown"), "{text}");
    assert!(!dir.path().join("a/artifacts").exists());
}

#[tokio::test]
async fn a_tool_for_pictures_is_offered_only_to_a_model_that_sees() {
    let _turn = TURN.lock().await;
    for sees in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let request = run(dir.path(), false, registry(true).await, sees, vec![says("ok")]).await;
        assert_eq!(request.tools.len(), usize::from(sees));
    }
}

/// No window is known here, so nothing else would ever drop a picture.
#[tokio::test]
async fn old_pictures_leave_the_request_and_stay_in_the_session() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let id = "a";
    let artifacts = dir.path().join(id).join("artifacts");
    let mut log = JsonlSession::create(dir.path(), id).unwrap();
    for turn in 1..=13 {
        let call = format!("call_{turn}");
        let picture = forge::session::pictures::save(&artifacts, &call, TILES).unwrap();
        let tool = EventPayload::ToolCall {
            id: call.clone(),
            tool: "mcp__s__shot".into(),
            args: json!({}),
        };
        let result = EventPayload::ToolResult {
            id: call,
            ok: true,
            output: Some("took it".into()),
            error: None,
            duration_ms: 1,
            truncated: false,
            site: None,
            pictures: vec![picture],
        };
        log.append(turn, tool).unwrap();
        log.append(turn, result).unwrap();
    }
    drop(log);

    let request = run(dir.path(), true, ToolRegistry::default(), true, vec![says("ok")]).await;
    let sent: Vec<(usize, &str)> = request
        .messages
        .iter()
        .filter_map(|m| match m {
            ModelMessage::Tool { content, images, .. } => Some((images.len(), content.as_str())),
            _ => None,
        })
        .collect();
    println!("{sent:#?}");
    assert_eq!(sent.len(), 13, "every call still has its result");
    assert!(sent[..9].iter().all(|(n, text)| *n == 0 && text.contains("old picture removed")));
    assert!(sent[9..].iter().all(|(n, text)| *n == 1 && *text == "took it"));
    assert_eq!(std::fs::read_dir(&artifacts).unwrap().count(), 13);
}
