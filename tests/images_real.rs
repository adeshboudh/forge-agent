//! Whether a real model sees a picture a tool returned. Meta's docs say one in
//! the wrong message is ignored, not refused, so only asking can tell.
//! Ignored by default: it needs a key and costs a fraction of a cent. Run
//! `MODEL_API_KEY=... cargo test --test images_real -- --ignored --nocapture`.
//! `FORGE_MODEL` picks another model than the one below.

use forge::providers::openai_compatible::OpenAiCompatible;
use forge::providers::provider::{
    Image, ImageKind, LlmProvider, ModelMessage, ModelRequest, ModelToolCall,
};
use forge::tools::registry::ToolSchema;
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// Four tiles: green and red above blue and yellow.
const TILES: &[u8] = include_bytes!("fixtures/tiles.png");

#[tokio::test]
#[ignore = "calls a paid API; see the file comment"]
async fn the_model_can_tell_the_colors_of_a_picture_a_tool_returned() {
    let key = std::env::var("MODEL_API_KEY").expect("MODEL_API_KEY is not set");
    let model = std::env::var("FORGE_MODEL").unwrap_or_else(|_| "muse-ember-1.1".into());
    let request = ModelRequest {
        messages: vec![
            ModelMessage::User {
                content: "Take a screenshot. Then name the color of each of the four tiles, \
                          row by row, left to right, in one line."
                    .into(),
            },
            ModelMessage::Assistant {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "call_1".into(),
                    name: "screenshot".into(),
                    args: json!({}),
                }],
            },
            ModelMessage::Tool {
                tool_call_id: "call_1".into(),
                content: "The screenshot follows.".into(),
                ok: true,
                images: vec![Image {
                    kind: ImageKind::Png,
                    data: TILES.into(),
                }],
            },
        ],
        tools: vec![ToolSchema {
            name: "screenshot".into(),
            description: "Take a picture of the page.".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }],
        model,
        max_tokens: Some(2000),
        effort: None,
    };
    let reply = OpenAiCompatible::meta(key)
        .unwrap()
        .generate(request, CancellationToken::new())
        .await
        .unwrap();
    println!("{}\n{:?}", reply.text, reply.usage);
    let said = reply.text.to_lowercase();
    let at: Vec<_> = ["green", "red", "blue", "yellow"]
        .iter()
        .map(|color| said.find(color))
        .collect();
    assert!(
        at.iter().all(Option::is_some) && at.is_sorted(),
        "{}",
        reply.text
    );
}
