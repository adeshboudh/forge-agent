use forge::agent::events::{Event, EventPayload, StopReason};
use serde_json::json;

fn ev(seq: u64, payload: EventPayload) -> Event {
    Event {
        seq,
        ts: "2026-08-16T00:00:00.000Z".into(),
        turn: 0,
        payload,
    }
}

fn message(text: &str) -> EventPayload {
    EventPayload::AssistantMessage {
        text: text.into(),
        is_final: true,
    }
}

#[test]
fn streaming_deltas_are_not_persisted() {
    assert!(!EventPayload::AssistantDelta { text: "hel".into() }.is_durable());
    assert!(
        !EventPayload::ToolOutput {
            id: "t1".into(),
            chunk: "...".into()
        }
        .is_durable()
    );
}

#[test]
fn messages_and_results_are_persisted() {
    assert!(message("hello").is_durable());
    let result = EventPayload::ToolResult {
        id: "t1".into(),
        ok: true,
        output: None,
        error: None,
        duration_ms: 3,
        truncated: false,
        site: None,
        pictures: vec![],
    };
    assert!(result.is_durable());
}

#[test]
fn streamed_turn_collapses_to_durable_events() {
    let stream = [
        ev(
            0,
            EventPayload::RunStart {
                input: "hi".into(),
                cwd: "/repo".into(),
                provider: "fake".into(),
                model: "fake-1".into(),
                context_window: None,
                mode: None,
                effort: None,
            },
        ),
        ev(1, EventPayload::AssistantDelta { text: "he".into() }),
        ev(2, EventPayload::AssistantDelta { text: "llo".into() }),
        ev(3, message("hello")),
        ev(
            4,
            EventPayload::RunEnd {
                reason: StopReason::FinalResponse,
            },
        ),
    ];

    let persisted: Vec<String> = stream
        .iter()
        .filter(|e| e.payload.is_durable())
        .map(|e| {
            serde_json::to_value(e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();

    assert_eq!(persisted, ["run.start", "assistant.message", "run.end"]);
}

#[test]
fn wire_format_is_stable() {
    let cases = [
        (
            message("hi"),
            json!({"type": "assistant.message", "text": "hi", "final": true}),
        ),
        (
            EventPayload::ToolResult {
                id: "t1".into(),
                ok: false,
                output: None,
                error: Some("nope".into()),
                duration_ms: 7,
                truncated: false,
                site: None,
                pictures: vec![],
            },
            json!({"type": "tool.result", "id": "t1", "ok": false, "error": "nope",
                   "durationMs": 7, "truncated": false}),
        ),
        (
            EventPayload::Usage {
                input_tokens: 10,
                output_tokens: 2,
                cache_read_tokens: None,
                cost_usd: None,
                summary: false,
            },
            json!({"type": "usage", "inputTokens": 10, "outputTokens": 2}),
        ),
        (
            EventPayload::RunEnd {
                reason: StopReason::MaxTurns,
            },
            json!({"type": "run.end", "reason": "max_turns"}),
        ),
    ];

    for (payload, mut expected) in cases {
        expected["seq"] = json!(4);
        expected["ts"] = json!("2026-08-16T00:00:00.000Z");
        expected["turn"] = json!(0);
        let event = ev(4, payload);
        assert_eq!(serde_json::to_value(&event).unwrap(), expected);
        assert_eq!(serde_json::from_value::<Event>(expected).unwrap(), event);
    }
}

#[test]
fn unknown_event_type_is_rejected() {
    let bogus = json!({"type": "not.a.real.event", "seq": 0, "ts": "x", "turn": 0});
    assert!(serde_json::from_value::<Event>(bogus).is_err());
}

#[test]
fn a_usage_event_without_cache_or_cost_still_reads_and_leaves_them_out() {
    // Logs written before these fields existed must keep loading.
    let old = r#"{"type":"usage","inputTokens":10,"outputTokens":2}"#;
    let payload: EventPayload = serde_json::from_str(old).unwrap();
    let EventPayload::Usage {
        cache_read_tokens,
        cost_usd,
        ..
    } = &payload
    else {
        panic!()
    };
    assert_eq!((*cache_read_tokens, *cost_usd), (None, None));
    assert_eq!(serde_json::to_string(&payload).unwrap(), old);

    let marked = r#"{"type":"usage","inputTokens":10,"outputTokens":2,"summary":true}"#;
    let payload: EventPayload = serde_json::from_str(marked).unwrap();
    assert!(matches!(payload, EventPayload::Usage { summary: true, .. }));
    assert_eq!(serde_json::to_string(&payload).unwrap(), marked);
}

#[test]
fn a_tool_result_carries_the_edit_site_and_older_logs_without_one_still_load() {
    use forge::agent::events::EditSite;
    let with = EventPayload::ToolResult {
        id: "c1".into(),
        ok: true,
        output: Some("Edited a.rs".into()),
        error: None,
        duration_ms: 3,
        truncated: false,
        site: Some(EditSite {
            line: 43,
            before: vec!["fn f(".into()],
            after: vec![],
        }),
        pictures: vec![],
    };
    let json = serde_json::to_string(&with).unwrap();
    assert!(
        json.contains(r#""site":{"line":43,"before":["fn f("]}"#),
        "{json}"
    );
    assert_eq!(serde_json::from_str::<EventPayload>(&json).unwrap(), with);
    // A line written before the field existed.
    let old = r#"{"type":"tool.result","id":"c1","ok":true,"output":"x","durationMs":1,"truncated":false}"#;
    assert!(matches!(
        serde_json::from_str::<EventPayload>(old).unwrap(),
        EventPayload::ToolResult { site: None, .. }
    ));
}
