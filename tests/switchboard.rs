use std::sync::Arc;

use forge::providers::fake::{FakeProvider, says};
use forge::providers::provider::{LlmProvider, ModelRequest, ProviderCapabilities, ProviderError};
use forge::providers::switchboard::Switchboard;
use tokio_util::sync::CancellationToken;

fn request(model: &str) -> ModelRequest {
    ModelRequest {
        messages: vec![],
        tools: vec![],
        model: model.into(),
        max_tokens: None,
        effort: None,
    }
}

#[tokio::test]
async fn with_no_provider_a_request_says_how_to_connect_and_goes_nowhere() {
    let board = Switchboard::new();
    assert!(!board.is_connected());
    assert_eq!(board.id(), "unconnected");
    let error = board
        .generate(request("m"), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("/connect"), "{error}");
}

#[tokio::test]
async fn a_connected_request_goes_to_that_provider_and_names_the_model_chosen_for_it() {
    let fake = Arc::new(FakeProvider::new(vec![says("hi")]));
    let board = Switchboard::new();
    board.connect("openai", fake.clone(), "gpt-chosen".into());

    // The runtime was built before any model was chosen, so it asks the
    // provider which model to use instead of trusting its own config.
    assert_eq!(board.model().as_deref(), Some("gpt-chosen"));
    let reply = board
        .generate(request("gpt-chosen"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "hi");
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(board.id(), "openai");
    board.disconnect();
    assert_eq!(board.model(), None);
}

#[tokio::test]
async fn connecting_again_switches_later_requests_and_disconnecting_stops_them() {
    let (a, b) = (
        Arc::new(FakeProvider::new(vec![says("a")])),
        Arc::new(FakeProvider::new(vec![says("b")])),
    );
    let board = Switchboard::new();
    board.connect("openai", a.clone(), "ma".into());
    board.connect("groq", b.clone(), "mb".into());

    let reply = board
        .generate(request("x"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "b");
    assert_eq!((a.requests().len(), b.requests().len()), (0, 1));

    board.disconnect();
    assert!(matches!(
        board.generate(request("x"), CancellationToken::new()).await,
        Err(ProviderError::Other(_))
    ));
}

#[tokio::test]
async fn capabilities_are_the_connected_providers_and_empty_without_one() {
    let caps = ProviderCapabilities {
        tool_calling: true,
        max_context_tokens: Some(1234),
        ..Default::default()
    };
    let board = Switchboard::new();
    assert_eq!(board.capabilities(), ProviderCapabilities::default());
    board.connect(
        "openai",
        Arc::new(FakeProvider::new(vec![]).with_capabilities(caps)),
        "m".into(),
    );
    assert_eq!(board.capabilities(), caps);
}

#[tokio::test]
async fn streaming_still_streams_through_the_board() {
    // `generate_streaming` has a default that drops the deltas. If the board
    // did not forward it, a connected user would silently lose streaming.
    use forge::providers::provider::{GenerateFuture, ModelResponse, ModelStopReason};
    use tokio::sync::mpsc;

    struct Streams;
    impl LlmProvider for Streams {
        fn id(&self) -> &str {
            "streams"
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        fn generate(&self, _: ModelRequest, _: CancellationToken) -> GenerateFuture<'_> {
            Box::pin(async { unreachable!("the board must call generate_streaming") })
        }
        fn generate_streaming(
            &self,
            _: ModelRequest,
            deltas: mpsc::Sender<String>,
            _: CancellationToken,
        ) -> GenerateFuture<'_> {
            Box::pin(async move {
                deltas.send("piece".into()).await.unwrap();
                Ok(ModelResponse {
                    text: "piece".into(),
                    tool_calls: vec![],
                    stop_reason: ModelStopReason::Stop,
                    usage: None,
                })
            })
        }
    }

    let board = Switchboard::new();
    board.connect("openai", Arc::new(Streams), "m".into());
    let (tx, mut rx) = mpsc::channel(4);
    board
        .generate_streaming(request("m"), tx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rx.recv().await.as_deref(), Some("piece"));
}

#[tokio::test]
async fn connecting_while_a_request_is_in_flight_does_not_wait_for_it() {
    // The lock must never be held across the model call, or `/connect` would
    // freeze until a slow reply finished.
    use forge::providers::provider::GenerateFuture;
    use tokio::sync::Notify;

    struct Slow(Arc<Notify>, Arc<Notify>);
    impl LlmProvider for Slow {
        fn id(&self) -> &str {
            "slow"
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        fn generate(&self, _: ModelRequest, _: CancellationToken) -> GenerateFuture<'_> {
            Box::pin(async move {
                self.0.notify_one(); // started
                self.1.notified().await; // wait to be released
                Err(ProviderError::Cancelled)
            })
        }
    }

    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let board = Arc::new(Switchboard::new());
    board.connect(
        "openai",
        Arc::new(Slow(started.clone(), release.clone())),
        "m".into(),
    );

    let in_flight = {
        let board = board.clone();
        tokio::spawn(async move { board.generate(request("m"), CancellationToken::new()).await })
    };
    started.notified().await;
    // Would deadlock here if the read lock were held across the await.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        board.connect("groq", Arc::new(FakeProvider::new(vec![])), "m2".into());
    })
    .await
    .expect("connect blocked behind an in-flight request");
    release.notify_one();
    let _ = in_flight.await;
}
