//! Where a run's context window comes from: the flag, else the model list,
//! else nothing (forge does not guess one).

use std::sync::Arc;

use forge::agent::compaction::CompactionConfig;
use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, says};
use forge::providers::pricing::PriceBook;
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use tokio_util::sync::CancellationToken;

/// The window the run recorded in its `run.start`.
async fn recorded(book: Option<PriceBook>, flag: Option<u64>) -> Option<u64> {
    let provider = Arc::new(FakeProvider::new(vec![says("done")]));
    let mut config = RunConfig::new("fake-1", "/repo".into());
    config.compaction = flag.map(CompactionConfig::new);
    let mut runtime = Runtime::new(provider, Arc::new(ToolRegistry::default()), config);
    if let Some(book) = book {
        runtime = runtime.with_pricing(Arc::new(book));
    }
    let mut log = MemoryLog::default();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    runtime
        .run("go", &mut log, tx, CancellationToken::new())
        .await
        .unwrap();
    log.events().iter().find_map(|e| match &e.payload {
        EventPayload::RunStart { context_window, .. } => Some(*context_window),
        _ => None,
    })?
}

fn listed() -> PriceBook {
    let mut book = PriceBook::default();
    book.insert_window("fake", "fake-1", 1_000_000);
    book
}

#[tokio::test]
async fn the_models_listed_window_is_used_when_no_flag_is_given() {
    assert_eq!(recorded(Some(listed()), None).await, Some(1_000_000));
}

#[tokio::test]
async fn the_flag_wins_over_the_list() {
    assert_eq!(recorded(Some(listed()), Some(50_000)).await, Some(50_000));
}

#[tokio::test]
async fn a_model_the_list_does_not_have_gets_no_window_rather_than_a_guess() {
    assert_eq!(recorded(Some(PriceBook::default()), None).await, None);
    assert_eq!(recorded(None, None).await, None, "no list at all");
}
