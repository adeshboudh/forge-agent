//! A provider that fails for a moment must not end the run. Found on
//! Terminal-Bench: one reply stalled, and a task that takes 40 seconds scored 0.

mod support;

use std::sync::Arc;
use std::time::Duration;

use forge::agent::events::{EventPayload, StopReason};
use forge::agent::runtime::{RunConfig, Runtime};
use forge::providers::fake::{FakeProvider, says};
use forge::providers::openai_compatible::OpenAiCompatible;
use forge::providers::provider::{LlmProvider, ModelRequest, ProviderError};
use forge::session::{EventLog, MemoryLog};
use forge::tools::registry::ToolRegistry;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

async fn run(
    provider: Arc<dyn LlmProvider>,
    cancel: CancellationToken,
) -> (StopReason, Vec<(String, bool)>) {
    let runtime = Runtime::new(
        provider,
        Arc::new(ToolRegistry::default()),
        RunConfig::new("m", "/repo".into()),
    );
    let mut log = MemoryLog::default();
    let (render, _) = mpsc::channel(1);
    let reason = runtime.run("go", &mut log, render, cancel).await.unwrap();
    let errors = log
        .events()
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::Error {
                message,
                recoverable,
                ..
            } => Some((message.clone(), *recoverable)),
            _ => None,
        })
        .collect();
    (reason, errors)
}

fn down() -> ProviderError {
    ProviderError::Transient("HTTP 503".into())
}

// `start_paused` fakes the clock: the waits between retries take no real time.
#[tokio::test(start_paused = true)]
async fn a_passing_failure_is_retried_and_each_retry_is_recorded() {
    let provider = Arc::new(FakeProvider::new(vec![says("done")]).failing_times(2, down()));
    let began = tokio::time::Instant::now();
    let (reason, errors) = run(provider.clone(), CancellationToken::new()).await;

    assert_eq!(reason, StopReason::FinalResponse);
    assert_eq!(provider.requests().len(), 3);
    assert_eq!(began.elapsed(), Duration::from_secs(1 + 2));
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().all(|(_, recoverable)| *recoverable));
    assert!(
        errors[0].0.contains("retrying in 1 s (1 of 3)"),
        "{errors:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn it_gives_up_after_three_retries() {
    let provider = Arc::new(FakeProvider::new(vec![]).failing_with(down()));
    let (reason, errors) = run(provider.clone(), CancellationToken::new()).await;

    assert_eq!(reason, StopReason::Error);
    assert_eq!(provider.requests().len(), 4);
    assert_eq!(errors.last().unwrap(), &(down().to_string(), false));
}

#[tokio::test(start_paused = true)]
async fn a_bad_key_is_not_retried() {
    let auth = ProviderError::Auth("HTTP 401".into());
    let provider = Arc::new(FakeProvider::new(vec![]).failing_with(auth));
    let (reason, _) = run(provider.clone(), CancellationToken::new()).await;

    assert_eq!(reason, StopReason::Error);
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_ends_the_wait_between_retries() {
    let provider = Arc::new(FakeProvider::new(vec![]).failing_with(down()));
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        canceller.cancel();
    });
    let (reason, _) = run(provider.clone(), cancel).await;

    assert_eq!(reason, StopReason::Cancelled);
    assert_eq!(provider.requests().len(), 1);
}

/// A server that reads the request, sends `opening`, then says nothing more
/// while keeping the connection open.
async fn stalls_after(opening: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.read(&mut [0u8; 4096]).await;
        socket.write_all(opening.as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    url
}

#[tokio::test]
async fn a_silent_stream_fails_as_transient_and_keeps_what_had_arrived() {
    // Silent before the headers, and silent after one piece of text.
    let half = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n\
                data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n";
    for (opening, expected) in [("", 0), (half, 1)] {
        let provider = OpenAiCompatible::meta("k")
            .unwrap()
            .with_base_url(&stalls_after(opening).await)
            .with_idle_timeout(Duration::from_millis(200));
        let (sender, mut deltas) = mpsc::channel(8);
        let request = ModelRequest {
            messages: vec![],
            tools: vec![],
            model: "m".into(),
            max_tokens: None,
            effort: None,
        };
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            provider.generate_streaming(request, sender, CancellationToken::new()),
        )
        .await
        .expect("the adapter must give up on its own")
        .unwrap_err();

        assert!(matches!(error, ProviderError::Transient(_)), "{error:?}");
        assert!(error.to_string().contains("no data"), "{error}");
        let mut seen = 0;
        while deltas.try_recv().is_ok() {
            seen += 1;
        }
        assert_eq!(seen, expected);
    }
}
