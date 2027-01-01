//! What a model costs, and what a request cost (docs/notes/pricing.md).
//!
//! Prices come from models.dev, the public list opencode also reads, cached in
//! `~/.forge-agent/pricing.json`. The loop never fetches: it reads the cache,
//! and `refresh` (called by the TUI, in the background) writes it.
//!
//! A price is data keyed by `(provider id, model id)` strings, so this stays
//! provider-agnostic: no vendor wire format appears here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::catalog::CATALOG;
use crate::private_file::write_atomic;

pub const SOURCE: &str = "https://models.dev/api.json";
const FILE: &str = "pricing.json";
/// Prices change rarely; a day-old table is fine and spares the network.
const MAX_AGE_SECS: u64 = 24 * 60 * 60;
/// The real file is about 7 MB. A server sending far more is not models.dev.
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// USD per one million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Tokens served from the provider's prompt cache. `None` means no
    /// discount is published, so they cost the full input rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
}

impl Price {
    pub const FREE: Price = Price {
        input: 0.0,
        output: 0.0,
        cache_read: None,
    };

    /// What one response cost. `input_tokens` is the whole prompt, cached part
    /// included (the OpenAI way of counting, which our one adapter speaks).
    pub fn cost(
        &self,
        input_tokens: u64,
        cache_read_tokens: Option<u64>,
        output_tokens: u64,
    ) -> f64 {
        let cached = cache_read_tokens.unwrap_or(0).min(input_tokens);
        let fresh = input_tokens - cached;
        let cache_rate = self.cache_read.unwrap_or(self.input);
        (fresh as f64 * self.input
            + cached as f64 * cache_rate
            + output_tokens as f64 * self.output)
            / 1_000_000.0
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PriceBook {
    /// Unix seconds when it was fetched.
    pub fetched_at: u64,
    /// `"provider/model"` -> price.
    prices: BTreeMap<String, Price>,
    /// `"provider/model"` that models.dev marks `status: "deprecated"`.
    /// `None` is a cache written before we kept this, which says nothing
    /// either way: it reads as stale so the next refresh fills it in.
    #[serde(default)]
    deprecated: Option<BTreeSet<String>>,
    /// `"provider/model"` -> context window in tokens (models.dev's
    /// `limit.context`). Empty in a cache written before we kept it, which
    /// reads as stale so the next refresh fills it in.
    #[serde(default)]
    windows: BTreeMap<String, u64>,
    /// `"provider/model"` that takes pictures (models.dev's
    /// `modalities.input`). `None` is a cache written before we kept it, and
    /// stale like one without `deprecated`.
    #[serde(default)]
    images: Option<BTreeSet<String>>,
    /// `"provider/model"` -> how hard it can be told to think, weakest first
    /// (models.dev's `reasoning_options`). `None` is a cache written before we
    /// kept it, and stale like one without `deprecated`.
    #[serde(default)]
    efforts: Option<BTreeMap<String, Vec<String>>>,
}

fn key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// One short word. It comes from a file on the internet or one typed by hand,
/// and goes into a request and onto the screen.
pub fn valid_effort(level: &str) -> bool {
    !level.is_empty() && level.len() <= 16 && level.bytes().all(|b| b.is_ascii_lowercase())
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl PriceBook {
    /// Keeps only the providers we can reach, and only models with both an
    /// input and an output price: half a price would make a wrong total.
    pub fn from_models_dev(json: &[u8], now: u64) -> Result<Self, String> {
        let all: Value = serde_json::from_slice(json).map_err(|e| format!("not JSON: {e}"))?;
        let all = all.as_object().ok_or("not a provider map")?;
        let mut prices = BTreeMap::new();
        let mut deprecated = BTreeSet::new();
        let mut windows = BTreeMap::new();
        let mut images = BTreeSet::new();
        let mut efforts = BTreeMap::new();
        for provider in CATALOG {
            let Some(models) = all
                .get(provider.id)
                .and_then(|p| p.get("models"))
                .and_then(Value::as_object)
            else {
                continue;
            };
            for (id, model) in models {
                // Before the price checks: a retired model often has no
                // price left, and that is exactly when it must still be flagged.
                if model.get("status").and_then(Value::as_str) == Some("deprecated") {
                    deprecated.insert(key(provider.id, id));
                }
                // Also before the price checks: a window is useful with no price.
                if let Some(window) = model
                    .get("limit")
                    .and_then(|l| l.get("context"))
                    .and_then(Value::as_u64)
                    .filter(|w| *w > 0)
                {
                    windows.insert(key(provider.id, id), window);
                }
                if model
                    .pointer("/modalities/input")
                    .and_then(Value::as_array)
                    .is_some_and(|takes| takes.iter().any(|kind| kind == "image"))
                {
                    images.insert(key(provider.id, id));
                }
                // Only levels with a name. Some models take an on/off switch or
                // a token budget instead; those have no parameter in common
                // between providers, so they are not offered.
                let levels: Vec<String> = model
                    .get("reasoning_options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|option| option.get("type").and_then(Value::as_str) == Some("effort"))
                    .filter_map(|option| option.get("values").and_then(Value::as_array))
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|level| valid_effort(level))
                    .map(str::to_owned)
                    .collect();
                if !levels.is_empty() {
                    efforts.insert(key(provider.id, id), levels);
                }
                let Some(cost) = model.get("cost") else {
                    continue;
                };
                let (Some(input), Some(output)) = (
                    cost.get("input").and_then(Value::as_f64),
                    cost.get("output").and_then(Value::as_f64),
                ) else {
                    continue;
                };
                prices.insert(
                    key(provider.id, id),
                    Price {
                        input,
                        output,
                        cache_read: cost.get("cache_read").and_then(Value::as_f64),
                    },
                );
            }
        }
        if prices.is_empty() {
            return Err("no prices for any provider we know".into());
        }
        Ok(Self {
            fetched_at: now,
            prices,
            deprecated: Some(deprecated),
            windows,
            images: Some(images),
            efforts: Some(efforts),
        })
    }

    /// `None` is "no published price", which is not the same as free. Only a
    /// local server costs nothing.
    pub fn get(&self, provider: &str, model: &str) -> Option<Price> {
        if provider == "ollama" {
            return Some(Price::FREE);
        }
        self.prices.get(&key(provider, model)).copied()
    }

    /// The model's context window in tokens, if models.dev lists one. `None`
    /// is "not listed", which is not a guess at any size.
    pub fn window(&self, provider: &str, model: &str) -> Option<u64> {
        self.windows.get(&key(provider, model)).copied()
    }

    pub fn is_stale(&self, now: u64) -> bool {
        self.deprecated.is_none()
            || self.images.is_none()
            || self.efforts.is_none()
            || self.windows.is_empty()
            || now.saturating_sub(self.fetched_at) > MAX_AGE_SECS
    }

    /// True only when models.dev says so. A model it does not list at all is
    /// *not* reported: absent from the list is not the same as retired (see
    /// docs/notes/pricing.md), and a false alarm would be worse than silence.
    pub fn is_deprecated(&self, provider: &str, model: &str) -> bool {
        self.deprecated
            .as_ref()
            .is_some_and(|d| d.contains(&key(provider, model)))
    }

    /// Whether the model takes pictures. Per model, so not one of a provider's
    /// capabilities. Not listed is no: a picture sent to a model that cannot
    /// see is an error, or worse, silently ignored.
    pub fn sees_images(&self, provider: &str, model: &str) -> bool {
        self.images
            .as_ref()
            .is_some_and(|i| i.contains(&key(provider, model)))
    }

    /// The levels of thinking the model can be told to use, weakest first.
    /// Empty when it has none, or is not listed.
    pub fn efforts(&self, provider: &str, model: &str) -> &[String] {
        self.efforts
            .as_ref()
            .and_then(|e| e.get(&key(provider, model)))
            .map_or(&[], Vec::as_slice)
    }

    /// Say which levels a model has, like `insert` for prices.
    pub fn insert_efforts(&mut self, provider: &str, model: &str, levels: &[&str]) {
        let levels = levels.iter().map(|l| (*l).to_owned()).collect();
        let efforts = self.efforts.get_or_insert_default();
        efforts.insert(key(provider, model), levels);
    }

    /// Add or replace one price. For callers that know a price the list does
    /// not (and for tests).
    pub fn insert(&mut self, provider: &str, model: &str, price: Price) {
        self.prices.insert(key(provider, model), price);
    }

    /// Say that a model takes pictures, like `insert` for prices.
    pub fn insert_sees_images(&mut self, provider: &str, model: &str) {
        let images = self.images.get_or_insert_default();
        images.insert(key(provider, model));
    }

    /// Add or replace one window, like `insert` for prices.
    pub fn insert_window(&mut self, provider: &str, model: &str, tokens: u64) {
        self.windows.insert(key(provider, model), tokens);
    }

    pub fn len(&self) -> usize {
        self.prices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.prices.is_empty()
    }

    /// A missing or damaged file is "no prices yet", not an error: costs are
    /// then left out until a refresh succeeds.
    pub fn load(dir: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(dir.join(FILE)).ok()?).ok()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        write_atomic(dir, FILE, &bytes)
    }
}

/// Fetch, parse and cache the price list; the number of prices kept.
/// Skipped (returns `Ok(None)`) when the cache is still fresh.
pub async fn refresh(dir: &Path, url: &str, force: bool) -> Result<Option<usize>, String> {
    if url == "off" {
        return Ok(None);
    }
    let now = now_secs();
    if !force && PriceBook::load(dir).is_some_and(|b| !b.is_stale(now)) {
        return Ok(None);
    }
    // Building a client loads certificates, which blocks; off the async
    // threads so it cannot starve whatever else this runtime is doing.
    let client = tokio::task::spawn_blocking(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("{url}: {}", response.status()));
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("the price list is too large".into());
    }
    let book = PriceBook::from_models_dev(&bytes, now)?;
    book.save(dir).map_err(|e| e.to_string())?;
    Ok(Some(book.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "meta": {"models": {
        "muse-spark-1.3-contributor": {"cost": {"input": 0.1, "output": 0.2, "cache_read": 0.002}},
        "no-price": {"name": "x"},
        "half": {"cost": {"input": 1.0}},
        "old-no-price": {"status": "deprecated"},
        "old-priced": {"status": "deprecated", "cost": {"input": 1, "output": 2}},
        "big": {"limit": {"context": 1000000, "output": 8000}},
        "zero": {"limit": {"context": 0}},
        "new-beta": {"status": "beta"},
        "sees": {"modalities": {"input": ["text", "image"], "output": ["text"]}},
        "draws": {"modalities": {"input": ["text"], "output": ["image"]}}
      }},
      "openai": {"models": {"gpt-x": {"cost": {"input": 2, "output": 10}}}},
      "somebody-else": {"models": {"m": {"cost": {"input": 1, "output": 1}}}}
    }"#;

    fn book() -> PriceBook {
        PriceBook::from_models_dev(SAMPLE.as_bytes(), 1000).unwrap()
    }

    #[test]
    fn only_complete_prices_of_providers_we_know_are_kept() {
        let b = book();
        assert_eq!(b.len(), 3);
        assert!(b.get("meta", "no-price").is_none(), "absent is not free");
        assert!(
            b.get("meta", "half").is_none(),
            "half a price is not a price"
        );
        assert!(b.get("somebody-else", "m").is_none());
        assert_eq!(b.get("openai", "gpt-x").unwrap().output, 10.0);
    }

    #[test]
    fn a_context_window_is_what_models_dev_lists_even_with_no_price() {
        let b = book();
        assert_eq!(b.window("meta", "big"), Some(1_000_000));
        assert_eq!(b.window("meta", "zero"), None, "zero is not a window");
        assert_eq!(b.window("meta", "no-price"), None, "not listed: no guess");
        assert_eq!(b.window("openai", "big"), None, "keyed per provider");
        // A cache from before windows were kept is stale, so it gets refilled.
        let old: PriceBook =
            serde_json::from_str(r#"{"fetched_at": 1000, "prices": {}, "deprecated": []}"#)
                .unwrap();
        assert!(old.is_stale(1001));
    }

    #[test]
    fn deprecated_is_what_models_dev_says_even_with_no_price() {
        let b = book();
        assert!(b.is_deprecated("meta", "old-no-price"));
        assert!(b.is_deprecated("meta", "old-priced"));
        assert!(!b.is_deprecated("meta", "new-beta"), "beta is not retired");
        assert!(!b.is_deprecated("meta", "not-listed-at-all"));
        assert!(
            !b.is_deprecated("openai", "old-priced"),
            "keyed per provider"
        );
    }

    #[test]
    fn a_cache_from_before_we_kept_status_is_stale_at_once() {
        let old = r#"{"fetched_at": 1000, "prices": {}}"#;
        let b: PriceBook = serde_json::from_str(old).unwrap();
        assert!(b.is_stale(1001));
        assert!(!b.is_deprecated("meta", "x"));
    }

    #[test]
    fn only_a_model_listed_as_taking_pictures_is_sent_any() {
        let b = book();
        assert!(b.sees_images("meta", "sees"));
        assert!(!b.sees_images("meta", "draws"), "making them is not seeing");
        assert!(!b.sees_images("meta", "big"), "not stated");
        assert!(!b.sees_images("openai", "sees"), "keyed per provider");
        // A cache from before this was kept says no, and is refilled.
        let old: PriceBook = serde_json::from_str(
            r#"{"fetched_at": 1000, "prices": {}, "deprecated": [], "windows": {"a/b": 1}}"#,
        )
        .unwrap();
        assert!(old.is_stale(1001) && !old.sees_images("meta", "sees"));
    }

    #[test]
    fn the_levels_of_thinking_are_the_named_ones_the_list_gives() {
        let json = br#"{"meta": {"models": {
            "m": {"cost": {"input": 1, "output": 1}, "reasoning_options": [
                {"type": "toggle"},
                {"type": "effort", "values": ["low", "high", "Not a word", 3]}]},
            "switch": {"reasoning_options": [{"type": "toggle"}]},
            "plain": {}}}}"#;
        let b = PriceBook::from_models_dev(json, 1000).unwrap();
        assert_eq!(b.efforts("meta", "m"), ["low", "high"]);
        assert!(b.efforts("meta", "switch").is_empty() && b.efforts("meta", "plain").is_empty());
        assert!(b.efforts("openai", "m").is_empty(), "keyed per provider");
    }

    #[test]
    fn a_local_server_costs_nothing_whatever_the_model() {
        assert_eq!(book().get("ollama", "anything"), Some(Price::FREE));
    }

    #[test]
    fn cached_tokens_are_billed_at_the_cache_rate_and_taken_out_of_the_input() {
        let p = book().get("meta", "muse-spark-1.3-contributor").unwrap();
        // 10k prompt of which 8k cached, 1k out:
        // 2k*0.1 + 8k*0.002 + 1k*0.2 per million
        let cost = p.cost(10_000, Some(8_000), 1_000);
        let want = (2_000.0 * 0.1 + 8_000.0 * 0.002 + 1_000.0 * 0.2) / 1e6;
        assert!((cost - want).abs() < 1e-12, "{cost} vs {want}");
    }

    #[test]
    fn with_no_published_cache_discount_cached_tokens_cost_the_full_input_rate() {
        let p = book().get("openai", "gpt-x").unwrap();
        assert_eq!(p.cost(1_000_000, Some(400_000), 0), 2.0);
    }

    #[test]
    fn more_cached_than_input_is_clamped_not_negative() {
        let p = book().get("openai", "gpt-x").unwrap();
        assert_eq!(p.cost(100, Some(500), 0), p.cost(100, Some(100), 0));
    }

    #[test]
    fn the_cache_file_round_trips_and_goes_stale_after_a_day() {
        let dir = tempfile::tempdir().unwrap();
        book().save(dir.path()).unwrap();
        let loaded = PriceBook::load(dir.path()).unwrap();
        assert_eq!(loaded.len(), 3);
        assert!(!loaded.is_stale(1000 + 60));
        assert!(loaded.is_stale(1000 + MAX_AGE_SECS + 1));
        assert!(PriceBook::load(&dir.path().join("nope")).is_none());
    }

    #[test]
    fn a_list_with_nothing_we_can_use_is_an_error_and_never_replaces_the_cache() {
        assert!(PriceBook::from_models_dev(br#"{"x": {"models": {}}}"#, 1).is_err());
        assert!(PriceBook::from_models_dev(b"<html>", 1).is_err());
    }
}
