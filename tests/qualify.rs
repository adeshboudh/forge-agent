//! `qualify` against scripted models: one test per way a model can fail to fit.

use forge::providers::fake::{FakeProvider, FakeTurn, calls_tool, says};
use forge::providers::provider::{ModelMessage, ModelUsage, ProviderError};
use forge::providers::qualify::{Status, Verdict, qualify};
use serde_json::json;
use tokio_util::sync::CancellationToken;

async fn run(provider: &FakeProvider) -> Verdict {
    qualify(provider, "m", &CancellationToken::new()).await
}

fn counted(mut turn: FakeTurn) -> FakeTurn {
    turn.usage = Some(ModelUsage {
        input_tokens: 40,
        output_tokens: 5,
        cached_input_tokens: None,
    });
    turn
}

fn good_call() -> FakeTurn {
    counted(calls_tool("probe_echo", json!({"word": "forge"})))
}

fn status(v: &Verdict, name: &str) -> Status {
    v.checks
        .iter()
        .find(|c| c.name == name)
        .unwrap()
        .status
        .clone()
}

#[tokio::test]
async fn a_model_that_calls_the_tool_and_answers_fits() {
    let provider = FakeProvider::new(vec![good_call(), says("You said forge.")]);
    let v = run(&provider).await;
    assert!(v.fits(), "{v:?}");
    assert_eq!(v.why_not(), None);
    assert!(v.warnings().is_empty());
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn the_second_request_carries_the_call_and_its_result_with_the_same_id() {
    // The step many compatible servers break: the follow-up turn must echo
    // the call id the model chose.
    let provider = FakeProvider::new(vec![good_call(), says("ok")]);
    run(&provider).await;
    let second = &provider.requests()[1];
    let [
        ..,
        ModelMessage::Assistant { tool_calls, .. },
        ModelMessage::Tool { tool_call_id, .. },
    ] = second.messages.as_slice()
    else {
        panic!("wrong shape: {:?}", second.messages)
    };
    assert_eq!(&tool_calls[0].id, tool_call_id);
    assert_eq!(second.tools[0].name, "probe_echo");
    assert_eq!(second.model, "m");
}

#[tokio::test]
async fn a_model_that_answers_in_text_twice_does_not_fit_and_is_asked_no_more() {
    let provider = FakeProvider::new(vec![says("Sure, forge!"), says("Sure, forge!")]);
    let v = run(&provider).await;
    assert!(!v.fits());
    assert!(v.why_not().unwrap().contains("text instead of calling"));
    assert_eq!(status(&v, "answers after a tool result"), Status::Skipped);
    assert!(v.why_not().unwrap().contains("tried 2 times"));
    assert_eq!(provider.requests().len(), 2, "one retry, then it stops");
}

#[tokio::test]
async fn a_bad_first_draw_is_forgiven_once() {
    let provider = FakeProvider::new(vec![says("Sure!"), good_call(), says("You said forge.")]);
    let v = run(&provider).await;
    assert!(v.fits(), "{:?}", v.why_not());
    assert_eq!(provider.requests().len(), 3);
}

#[tokio::test]
async fn an_empty_reply_after_the_result_is_forgiven_once_too() {
    let provider = FakeProvider::new(vec![good_call(), says(""), says("You said forge.")]);
    assert!(run(&provider).await.fits());
}

#[tokio::test]
async fn the_probe_leaves_room_for_a_model_that_thinks_first() {
    let provider = FakeProvider::new(vec![good_call(), says("ok")]);
    run(&provider).await;
    assert!(provider.requests()[0].max_tokens.unwrap() >= 2048);
}

#[tokio::test]
async fn a_call_to_a_tool_that_was_not_offered_does_not_fit() {
    let provider = FakeProvider::new(vec![
        calls_tool("read_file", json!({"word": "x"})),
        calls_tool("read_file", json!({"word": "x"})),
    ]);
    let v = run(&provider).await;
    assert!(v.why_not().unwrap().contains("not offered"));
}

#[tokio::test]
async fn arguments_that_were_not_json_do_not_fit() {
    // The adapter passes unparseable argument text through as a JSON string.
    let bad = || calls_tool("probe_echo", json!("{word: forge"));
    let provider = FakeProvider::new(vec![bad(), bad()]);
    let v = run(&provider).await;
    assert!(!v.fits());
    assert!(v.why_not().unwrap().contains("arguments"));
}

#[tokio::test]
async fn a_model_that_cannot_use_the_result_does_not_fit() {
    for (second, why) in [
        (says("   "), "empty"),
        (
            calls_tool("probe_echo", json!({"word": "again"})),
            "called the tool again",
        ),
    ] {
        let provider = FakeProvider::new(vec![good_call(), second.clone(), second]);
        let v = run(&provider).await;
        assert!(!v.fits(), "{why}");
        assert!(v.why_not().unwrap().contains(why), "{:?}", v.why_not());
        assert_eq!(status(&v, "calls a tool"), Status::Pass);
    }
}

#[tokio::test]
async fn missing_token_counts_is_a_warning_not_a_rejection() {
    // `says` carries zero usage, which is what "not reported" looks like.
    let first = calls_tool("probe_echo", json!({"word": "forge"}));
    let provider = FakeProvider::new(vec![first, says("ok")]);
    let v = run(&provider).await;
    assert!(v.fits(), "usage is advisory");
    assert!(
        v.warnings()[0].contains("context fullness"),
        "{:?}",
        v.warnings()
    );
}

#[tokio::test]
async fn a_rejected_key_is_reported_as_the_key_not_the_model() {
    let provider = FakeProvider::new(vec![]).failing_with(ProviderError::Auth("401".into()));
    let v = run(&provider).await;
    assert!(!v.fits());
    assert!(v.why_not().unwrap().contains("key was rejected"));
}

#[tokio::test]
async fn an_unreachable_provider_is_reported_as_such() {
    let provider = FakeProvider::new(vec![]).failing_with(ProviderError::Transient("503".into()));
    let v = run(&provider).await;
    assert!(v.why_not().unwrap().contains("unavailable"));
}

#[tokio::test]
async fn cancelling_stops_the_probe() {
    let provider = FakeProvider::new(vec![good_call(), says("ok")]);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let v = qualify(&provider, "m", &cancel).await;
    assert!(!v.fits());
    assert_eq!(provider.requests().len(), 1);
}
