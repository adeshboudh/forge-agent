//! Old looks at web pages leave the conversation, but never before the model
//! was told and had a reply to write down what it needs (`compaction::Leaving`).

use std::sync::Arc;

use forge::agent::compaction::plan_page_prune;
use forge::agent::context::PRUNED_PAGE_STUB;
use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::{ModelMessage, ModelRequest};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use serde_json::json;

const LOOK: &str = "mcp__browser__browser_batch";

/// An earlier run that looked at `pages` pages of `tokens` tokens each.
fn visited(pages: u32, tokens: usize, tool: &str) -> MemoryLog {
    let mut log = MemoryLog::default();
    log.append(0, EventPayload::UserMessage { text: "go".into() }).unwrap();
    for n in 1..=pages {
        let id = format!("look_{n}");
        let call = EventPayload::ToolCall {
            id: id.clone(),
            tool: tool.into(),
            args: json!({}),
        };
        log.append(n, call).unwrap();
        let result = EventPayload::ToolResult {
            id,
            ok: true,
            output: Some(format!("page {n} {}", "x".repeat(tokens * 4))),
            error: None,
            duration_ms: 1,
            truncated: false,
            site: None,
            pictures: vec![],
        };
        log.append(n, result).unwrap();
    }
    log
}

async fn run(log: &mut MemoryLog, replies: Vec<FakeTurn>) -> Vec<ModelRequest> {
    let provider = Arc::new(FakeProvider::new(replies));
    let (sender, _) = tokio::sync::mpsc::channel(1);
    let config = RunConfig::new("fake-1", std::env::temp_dir());
    Runtime::new(provider.clone(), Arc::new(ToolRegistry::default()), config)
        .run("continue", log, sender, Default::default())
        .await
        .unwrap();
    provider.requests()
}

/// How many of the pages are sent in full, and whether the warning is there.
fn sent(request: &ModelRequest) -> (usize, bool) {
    let pages = request.messages.iter().filter(
        |m| matches!(m, ModelMessage::Tool { content, .. } if content.starts_with("page ")),
    );
    let told = request.messages.iter().any(
        |m| matches!(m, ModelMessage::User { content } if content.contains("Only what you write")),
    );
    (pages.count(), told)
}

/// A reply that acts, with or without words. The tool does not exist, which is
/// enough to make another turn.
fn acts(text: &str) -> FakeTurn {
    FakeTurn {
        text: text.into(),
        ..calls_tool("nothing", json!({}))
    }
}

#[tokio::test]
async fn the_model_writes_its_notes_while_the_pages_are_there_and_then_they_go() {
    let mut log = visited(9, 3_000, LOOK);
    let notes = "Keep: page 2 says 2010, Galio fits.";
    let requests = run(&mut log, vec![acts(notes), acts(""), says("done")]).await;
    let seen: Vec<_> = requests.iter().map(sent).collect();
    println!("(pages in full, warned) per request: {seen:?}");
    assert_eq!(seen, [(9, true), (3, false), (3, false)]);

    let last = &requests[2].messages;
    assert!(last.iter().any(
        |m| matches!(m, ModelMessage::Assistant { content, .. } if content == notes)
    ));
    let gone = last.iter().filter(
        |m| matches!(m, ModelMessage::Tool { content, .. } if content == PRUNED_PAGE_STUB),
    );
    assert_eq!(gone.count(), 6, "each call keeps an answer");
    let whole = log.events().iter().filter(
        |e| matches!(&e.payload, EventPayload::ToolResult { output: Some(t), .. } if t.starts_with("page ")),
    );
    assert_eq!(whole.count(), 9, "the session file keeps them all");
}

#[tokio::test]
async fn a_model_that_writes_nothing_is_told_twice() {
    let mut log = visited(9, 3_000, LOOK);
    let requests = run(&mut log, vec![acts(""), acts(""), says("done")]).await;
    let seen: Vec<_> = requests.iter().map(sent).collect();
    assert_eq!(seen, [(9, true), (9, true), (3, false)]);
}

#[test]
fn a_short_visit_and_other_tools_are_left_alone() {
    let count = |pages, tokens, tool| plan_page_prune(visited(pages, tokens, tool).events()).len();
    assert_eq!(count(7, 3_000, LOOK), 0, "four old pages, 12,000 tokens");
    assert_eq!(count(3, 50_000, LOOK), 0, "the newest three always stay");
    assert_eq!(count(9, 3_000, "read_file"), 0);
    assert_eq!(count(9, 3_000, "mcp__browser__browser_snapshot"), 6);
}
