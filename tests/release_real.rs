//! Which models of a provider could be released: the ones models.dev says call
//! tools, think and are recent. Each is asked to call a tool, also at its lowest
//! and highest level of thinking: OpenAI's older API refused just that pair.
//! See docs/notes/releasing-models.md for what comes after this.
//!
//! Ignored by default: it needs a key and costs money, from under a cent to
//! about 60 cents a model. Run
//! `FORGE_PROVIDER=openai OPENAI_API_KEY=... cargo test --test release_real -- --ignored --nocapture`.
//! `FORGE_MODEL` tests just that one.

use forge::providers::catalog::find;
use forge::providers::provider::{ModelMessage, ModelRequest};
use forge::providers::qualify::{Status, qualify};
use forge::providers::released::candidate;
use forge::tools::registry::ToolSchema;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "calls a paid API; see the file comment"]
async fn the_candidates_of_a_provider() {
    let id = std::env::var("FORGE_PROVIDER").unwrap_or_else(|_| "meta".into());
    let only = std::env::var("FORGE_MODEL").ok();
    let provider = find(&id).expect("not a provider forge knows");
    let var = provider.key_env.expect("a provider with a key");
    let key = std::env::var(var).unwrap_or_else(|_| panic!("{var} is not set"));
    let list = reqwest::get(forge::providers::pricing::SOURCE).await.unwrap().bytes().await.unwrap();
    let list: Value = serde_json::from_slice(&list).unwrap();
    let adapter = forge::providers::connect(provider, provider.base_url, Some(key)).unwrap();
    let mut passed = 0;
    for (model, entry) in list[&id]["models"].as_object().expect("not listed by models.dev") {
        if only.as_ref().is_some_and(|only| only != model) {
            continue;
        }
        // Made for one field, and no better at code than the plain ones.
        if model.ends_with("-healthcare") {
            continue;
        }
        if let Err(why) = candidate(entry, jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now()).date()) {
            println!("skip  {model}: {why}");
            continue;
        }
        let verdict = qualify(&*adapter, model, &CancellationToken::new()).await;
        println!("{}  {model}", if verdict.fits() { "PASS" } else { "FAIL" });
        passed += usize::from(verdict.fits());
        for check in verdict.checks {
            if let Status::Fail(why) = check.status {
                println!("      {}: {why}", check.name);
            }
        }
        let options = entry["reasoning_options"].as_array().into_iter().flatten();
        let levels: Vec<&str> = options
            .filter_map(|o| o["values"].as_array())
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for level in levels.first().into_iter().chain(levels.last()) {
            let asked = ModelRequest {
                messages: vec![ModelMessage::User { content: "Call the tool `ping` once.".into() }],
                tools: vec![ToolSchema {
                    name: "ping".into(),
                    description: "Answers pong.".into(),
                    parameters: json!({"type": "object", "properties": {}}),
                }],
                model: model.clone(),
                max_tokens: Some(4096),
                effort: Some((*level).to_owned()),
            };
            match adapter.generate(asked, CancellationToken::new()).await {
                Ok(reply) if reply.tool_calls.len() == 1 => println!("      thinking {level}: ok"),
                Ok(reply) => println!("      thinking {level}: no call, {:?}", reply.stop_reason),
                Err(why) => println!("      thinking {level}: {why:?}"),
            }
        }
    }
    assert!(passed > 0, "no model of {id} passed");
}
