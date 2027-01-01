//! The models forge offers: only ones that we ran ourselves.
//!
//! A provider lists everything it hosts, and models.dev says what a model should
//! be able to do. Neither says that it works in this loop, through this adapter.
//! So `/connect` and `/model` offer what is in `RELEASED` and nothing else, and a
//! line gets in there by being tested (docs/notes/releasing-models.md).
//!
//! opencode goes the other way: every model that models.dev lists, and the person
//! finds out. That is more choice, and the failures look like forge's.
//!
//! This decides what is *offered*, not what is allowed. `--model` and a model that
//! was chosen with an earlier forge still work, and `FORGE_UNTESTED=1` offers
//! everything: that is how the next one gets tested.

use serde_json::Value;

use super::catalog::{CATALOG, ProviderInfo};

pub struct Released {
    pub provider: &'static str,
    pub model: &'static str,
    /// The day it was last tested.
    pub tested: &'static str,
}

/// The best one of a provider first: that is the one picked to begin with.
pub const RELEASED: &[Released] = &[Released {
    provider: "meta",
    model: "muse-ember-1.1",
    tested: "2027-01-01",
}];

/// How old a model may be to become a candidate: about six months. Makers bring
/// out a better one for less money well within that.
pub const MAX_AGE_DAYS: i32 = 183;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// What a person gets.
    Tested,
    /// For whoever tests the next model.
    Everything,
}

impl Offer {
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Self {
        match env("FORGE_UNTESTED").as_deref() {
            Some("1") => Self::Everything,
            _ => Self::Tested,
        }
    }

    pub fn providers(self) -> Vec<&'static ProviderInfo> {
        CATALOG.iter().filter(|p| self == Self::Everything || !tested(p.id).is_empty()).collect()
    }

    /// Of the models the provider returned, the ones to offer. `None` is a
    /// provider that did not say: then every tested one, as we know their names.
    pub fn models(self, provider: &str, returned: Option<Vec<String>>) -> Vec<String> {
        match (self, returned) {
            (Self::Everything, returned) => returned.unwrap_or_default(),
            (Self::Tested, None) => tested(provider),
            (Self::Tested, Some(returned)) => {
                let mut models = tested(provider);
                models.retain(|m| returned.contains(m));
                models
            }
        }
    }
}

fn tested(provider: &str) -> Vec<String> {
    let ours = RELEASED.iter().filter(|r| r.provider == provider);
    ours.map(|r| r.model.to_owned()).collect()
}

/// Why this model (an entry of models.dev) cannot be a candidate, or `Ok`. What
/// the list says is only where testing starts. Age is no reason to stop offering
/// a model that was tested.
pub fn candidate(model: &Value, today: jiff::civil::Date) -> Result<(), &'static str> {
    let has = |what: &str| model.get(what).and_then(Value::as_bool) == Some(true);
    let released = model.get("release_date").and_then(Value::as_str);
    let age = released
        .and_then(|day| day.parse::<jiff::civil::Date>().ok())
        .and_then(|day| today.since(day).ok())
        .map(|span| span.get_days());
    if model.get("status").and_then(Value::as_str) == Some("deprecated") {
        Err("being retired")
    } else if !has("tool_call") {
        Err("no tool calling")
    } else if !has("reasoning") {
        Err("no thinking")
    } else if age.is_none_or(|days| days > MAX_AGE_DAYS) {
        Err("older than six months")
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::catalog::find;
    use serde_json::json;

    #[test]
    fn a_person_is_offered_only_tested_models_that_the_provider_still_has() {
        let offer = Offer::from_env(|_| None);
        assert_eq!(offer, Offer::Tested);
        for p in offer.providers() {
            assert!(!tested(p.id).is_empty(), "{} has nothing to offer", p.id);
        }
        let returned = Some(vec!["muse-new".to_owned(), "muse-ember-1.1".to_owned()]);
        assert_eq!(offer.models("meta", returned), ["muse-ember-1.1"]);
        assert!(offer.models("meta", Some(vec!["muse-new".into()])).is_empty());
        assert_eq!(offer.models("meta", None), ["muse-ember-1.1"]);
    }

    #[test]
    fn whoever_tests_is_offered_everything() {
        let offer = Offer::from_env(|name| (name == "FORGE_UNTESTED").then(|| "1".into()));
        assert_eq!(offer.providers().len(), CATALOG.len());
        assert_eq!(offer.models("meta", Some(vec!["muse-new".into()])), ["muse-new"]);
    }

    #[test]
    fn every_released_model_has_a_provider_and_a_default_is_a_released_one() {
        for r in RELEASED {
            assert!(find(r.provider).is_some(), "{}", r.provider);
        }
        for p in Offer::Tested.providers() {
            if let Some(default) = p.default_model {
                assert!(tested(p.id).iter().any(|m| m == default), "{default} was not tested");
            }
        }
    }

    #[test]
    fn a_candidate_calls_tools_thinks_and_is_recent() {
        let today = jiff::civil::date(2027, 1, 1);
        let model = |tools, thinks, day| json!({"tool_call": tools, "reasoning": thinks, "release_date": day});
        assert!(candidate(&model(true, true, "2026-09-21"), today).is_ok());
        assert!(candidate(&model(false, true, "2026-09-21"), today).is_err());
        assert!(candidate(&model(true, false, "2026-09-21"), today).is_err());
        assert!(candidate(&model(true, true, "2026-04-17"), today).is_err());
        assert!(candidate(&model(true, true, "soon"), today).is_err());
        assert!(candidate(&json!({}), today).is_err());
        let mut old = model(true, true, "2026-09-21");
        old["status"] = json!("deprecated");
        assert!(candidate(&old, today).is_err());
    }
}
