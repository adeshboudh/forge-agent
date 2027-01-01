//! A response's cost is worked out when it arrives and written into the log.

use std::sync::Arc;

use forge::agent::events::EventPayload;
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, FakeTurn, says};
use forge::providers::pricing::{Price, PriceBook};
use forge::providers::provider::ModelUsage;
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;

async fn usage_events(book: Option<PriceBook>, usage: ModelUsage) -> Vec<EventPayload> {
    let provider = Arc::new(FakeProvider::new(vec![FakeTurn {
        usage: Some(usage),
        ..says("done")
    }]));
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::new(
        provider,
        Arc::new(ToolRegistry::default()),
        RunConfig::new("fake-1", dir.path().to_path_buf()),
    );
    if let Some(book) = book {
        runtime = runtime.with_pricing(Arc::new(book));
    }
    let mut log = MemoryLog::default();
    let (sender, _) = tokio::sync::mpsc::channel(1);
    runtime
        .run("go", &mut log, sender, Default::default())
        .await
        .unwrap();
    log.events()
        .iter()
        .map(|e| e.payload.clone())
        .filter(|p| matches!(p, EventPayload::Usage { .. }))
        .collect()
}

fn used() -> ModelUsage {
    ModelUsage {
        input_tokens: 10_000,
        output_tokens: 1_000,
        cached_input_tokens: Some(8_000),
    }
}

#[tokio::test]
async fn the_usage_event_carries_cached_tokens_and_the_cost_at_that_moment() {
    let mut book = PriceBook::default();
    book.insert(
        "fake",
        "fake-1",
        Price {
            input: 1.0,
            output: 4.0,
            cache_read: Some(0.1),
        },
    );
    let events = usage_events(Some(book), used()).await;
    let [
        EventPayload::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cost_usd,
            ..
        },
    ] = events.as_slice()
    else {
        panic!("{events:?}")
    };
    assert_eq!((*input_tokens, *output_tokens), (10_000, 1_000));
    assert_eq!(*cache_read_tokens, Some(8_000));
    // 2k fresh at $1, 8k cached at $0.10, 1k out at $4, per million.
    let want = (2_000.0 * 1.0 + 8_000.0 * 0.1 + 1_000.0 * 4.0) / 1e6;
    assert!((cost_usd.unwrap() - want).abs() < 1e-12, "{cost_usd:?}");
}

#[tokio::test]
async fn a_model_with_no_published_price_has_no_cost_not_a_zero_one() {
    for book in [None, Some(PriceBook::default())] {
        let events = usage_events(book, used()).await;
        let [EventPayload::Usage { cost_usd, .. }] = events.as_slice() else {
            panic!()
        };
        assert_eq!(*cost_usd, None);
    }
}
