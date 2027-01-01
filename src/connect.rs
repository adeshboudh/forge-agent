//! `/connect` and `/logout`: add or remove a provider from inside the chat.
//!
//! The one rule that shapes this file: **a key must never become an event.** A
//! line typed in chat is recorded as `user.message` and sent to the model.
//! These commands are handled before the runtime sees the line, and the key is
//! read with `Input::next_secret` (echo off), which is a different path from
//! the one that feeds the log. It also never travels on the command line
//! (`/connect sk-...` is refused, and the refusal does not repeat it).
//!
//! Nothing is saved until the model has passed `qualify`, so a mistyped key or
//! an unfit model leaves no trace. This module only changes what is *stored*.
//! `main.rs` then points the running session at it (`LiveAccounts`), so a first
//! run can type `/connect` and carry on in the same chat.
//!
//! NAIVE: line prompts, a flat numbered list, no paging. `forge tui` would want
//! a proper picker with a masked input box.

use std::future::Future;
use std::io::{self, Write};
use std::path::PathBuf;

use forge::providers::catalog::{ProviderInfo, find, valid_id};
use forge::providers::released::Offer;
use forge::providers::credentials::clean_key;
use forge::providers::openai_compatible::OpenAiCompatible;
use forge::providers::provider::ProviderError;
use forge::providers::qualify::{Check, Status, Verdict, qualify};
use forge::providers::selection::Selection;
use forge::providers::vault::Vault;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::chat::{Accounts, Input};

/// Longer lists are narrowed by typing part of a name: OpenRouter has hundreds.
const SHOWN: usize = 25;
/// Rounds of narrowing before giving up, so a confused user is not stuck.
const ROUNDS: usize = 8;

/// The two things that need a network, so the flow can be tested without one.
pub trait Backend {
    async fn models(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
    ) -> Result<Vec<String>, ProviderError>;

    async fn verdict(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
        model: &str,
    ) -> Verdict;
}

pub struct Live;

impl Backend for Live {
    async fn models(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
    ) -> Result<Vec<String>, ProviderError> {
        // The list is asked for the same way in both of OpenAI's protocols.
        OpenAiCompatible::new(provider.id, endpoint, key.map(str::to_owned))?.list_models().await
    }

    async fn verdict(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
        model: &str,
    ) -> Verdict {
        match forge::providers::connect(provider, endpoint, key.map(str::to_owned)) {
            Ok(adapter) => qualify(&*adapter, model, &CancellationToken::new()).await,
            Err(error) => Verdict {
                model: model.into(),
                checks: vec![Check {
                    name: "connects",
                    required: true,
                    status: Status::Fail(format!("{error:?}")),
                }],
            },
        }
    }
}

pub struct Connections<B, E> {
    /// `~/.forge-agent`.
    dir: PathBuf,
    env: E,
    backend: B,
}

impl<B: Backend, E: Fn(&str) -> Option<String>> Connections<B, E> {
    pub fn new(dir: PathBuf, env: E, backend: B) -> Self {
        Self { dir, env, backend }
    }

    fn credentials(&self) -> Vault {
        Vault::open(&self.dir, &self.env)
    }

    fn selection(&self) -> Selection {
        Selection::in_dir(&self.dir)
    }

    fn env_is_set(&self, var: &str) -> bool {
        (self.env)(var).is_some_and(|v| !v.trim().is_empty())
    }
}

/// Read a line unless Ctrl-C comes first. `None` is "stop asking".
async fn line<I: Input>(input: &mut I, interrupt: &Notify) -> Option<String> {
    tokio::select! {
        biased;
        () = interrupt.notified() => None,
        line = input.next_line() => line,
    }
}

/// Wait for `work` unless Ctrl-C comes first; dropping it cancels the request.
async fn unless_interrupted<T>(work: impl Future<Output = T>, interrupt: &Notify) -> Option<T> {
    tokio::select! {
        biased;
        () = interrupt.notified() => None,
        value = work => Some(value),
    }
}

fn show_verdict<W: Write>(out: &mut W, verdict: &Verdict) -> io::Result<()> {
    for check in &verdict.checks {
        match (&check.status, check.required) {
            (Status::Pass, _) => writeln!(out, "  ok    {}", check.name)?,
            (Status::Fail(why), true) => writeln!(out, "  FAIL  {}: {why}", check.name)?,
            (Status::Fail(why), false) => writeln!(out, "  warn  {}: {why}", check.name)?,
            (Status::Skipped, _) => writeln!(out, "  --    {} (not tried)", check.name)?,
        }
    }
    Ok(())
}

impl<B: Backend, E: Fn(&str) -> Option<String>> Connections<B, E> {
    async fn pick_provider<I: Input, W: Write>(
        &self,
        named: Option<&str>,
        input: &mut I,
        out: &mut W,
        interrupt: &Notify,
    ) -> io::Result<Option<&'static ProviderInfo>> {
        let offered = Offer::from_env(&self.env).providers();
        let find = |name: &str| offered.iter().copied().find(|p| p.id == name);
        if let Some(name) = named {
            return match find(name) {
                Some(provider) => Ok(Some(provider)),
                // The word is not repeated: it may be a key pasted by mistake.
                None => {
                    writeln!(
                        out,
                        "that is not a provider forge offers. Run /connect to pick one."
                    )?;
                    Ok(None)
                }
            };
        }
        let stored = self.credentials().providers().unwrap_or_default();
        writeln!(out, "connect which provider?")?;
        for (i, p) in offered.iter().enumerate() {
            let mark = if stored.iter().any(|s| s == p.id) {
                "  (key stored)"
            } else {
                ""
            };
            writeln!(out, "  {}) {} [{}]{mark}", i + 1, p.name, p.id)?;
        }
        write!(out, "number or name, Enter to cancel: ")?;
        out.flush()?;
        let Some(answer) = line(input, interrupt).await else {
            writeln!(out, "\ncancelled.")?;
            return Ok(None);
        };
        let answer = answer.trim();
        if answer.is_empty() {
            writeln!(out, "cancelled.")?;
            return Ok(None);
        }
        let chosen = answer
            .parse::<usize>()
            .ok()
            .and_then(|n| offered.get(n.wrapping_sub(1)).copied())
            .or_else(|| find(answer));
        if chosen.is_none() {
            writeln!(out, "that is not on the list.")?;
        }
        Ok(chosen)
    }

    /// `Ok(None)` after printing why there is no key to use.
    async fn ask_key<I: Input, W: Write>(
        &self,
        provider: &ProviderInfo,
        input: &mut I,
        out: &mut W,
        interrupt: &Notify,
    ) -> io::Result<Option<Option<String>>> {
        let Some(var) = provider.key_env else {
            return Ok(Some(None));
        };
        if self.env_is_set(var) {
            writeln!(
                out,
                "note: {var} is set and takes priority over a stored key. \
                 What you paste is stored for when it is unset."
            )?;
        }
        out.flush()?;
        let secret = tokio::select! {
            biased;
            () = interrupt.notified() => Ok(None),
            secret = input.next_secret("API key (hidden; Enter to cancel): ") => secret,
        };
        let raw = match secret {
            Err(why) => {
                writeln!(out, "\ncannot read a key safely: {why}")?;
                return Ok(None);
            }
            Ok(None) => {
                writeln!(out, "\ncancelled.")?;
                return Ok(None);
            }
            Ok(Some(raw)) => raw,
        };
        if raw.trim().is_empty() {
            writeln!(out, "cancelled.")?;
            return Ok(None);
        }
        match clean_key(&raw) {
            Ok(key) => Ok(Some(Some(key))),
            Err(why) => {
                writeln!(out, "{why}. Nothing was saved.")?;
                Ok(None)
            }
        }
    }

    async fn pick_model<I: Input, W: Write>(
        &self,
        provider: &ProviderInfo,
        models: Vec<String>,
        input: &mut I,
        out: &mut W,
        interrupt: &Notify,
    ) -> io::Result<Option<String>> {
        let mut verified = self.selection().verified(provider.id).unwrap_or_default();
        let offer = Offer::from_env(&self.env);
        let models = if offer == Offer::Tested {
            let ours = offer.models(provider.id, (!models.is_empty()).then_some(models));
            if ours.is_empty() {
                writeln!(out, "this provider no longer offers any model that forge was tested with.")?;
                return Ok(None);
            }
            writeln!(out, "(only models that forge was tested with are listed.)")?;
            verified.retain(|m| ours.contains(m));
            ours
        } else {
            models
        };
        let listed = !models.is_empty();
        // Image, speech and embedding models cannot run the agent: not offered,
        // though an exact id is still accepted (see `kinds`).
        let (models, hidden) = forge::providers::kinds::split(models);
        // Models already proven here come first, then the rest.
        let pool: Vec<String> = verified
            .iter()
            .cloned()
            .chain(models.iter().filter(|m| !verified.contains(m)).cloned())
            .collect();
        let default = provider
            .default_model
            .filter(|d| !listed || pool.iter().any(|m| m == d));
        let mut shown = pool.clone();
        if !listed {
            writeln!(out, "No model list available; type the model id.")?;
        }
        if !hidden.is_empty() {
            writeln!(
                out,
                "({} image, speech or embedding models hidden; type an exact id to use one.)",
                hidden.len()
            )?;
        }
        for _ in 0..ROUNDS {
            for (i, model) in shown.iter().take(SHOWN).enumerate() {
                let mark = if verified.contains(model) {
                    " (works here)"
                } else {
                    ""
                };
                writeln!(out, "  {}) {model}{mark}", i + 1)?;
            }
            if shown.len() > SHOWN {
                writeln!(
                    out,
                    "  ... {} more. Type part of a name to narrow the list.",
                    shown.len() - SHOWN
                )?;
            }
            match default {
                Some(d) => write!(out, "model (number or name, Enter for {d}): ")?,
                None => write!(out, "model (number or name, Enter to cancel): ")?,
            }
            out.flush()?;
            let Some(answer) = line(input, interrupt).await else {
                writeln!(out, "\ncancelled.")?;
                return Ok(None);
            };
            let answer = answer.trim();
            if answer.is_empty() {
                return match default {
                    Some(d) => Ok(Some(d.to_owned())),
                    None => {
                        writeln!(out, "cancelled.")?;
                        Ok(None)
                    }
                };
            }
            if let Ok(n) = answer.parse::<usize>()
                && (1..=shown.len().min(SHOWN)).contains(&n)
            {
                return Ok(Some(shown[n - 1].clone()));
            }
            if pool.iter().any(|m| m == answer)
                || hidden.iter().any(|m| m == answer)
                || (!listed && !answer.contains(char::is_whitespace))
            {
                return Ok(Some(answer.to_owned()));
            }
            let needle = answer.to_lowercase();
            let hits: Vec<String> = pool
                .iter()
                .filter(|m| m.to_lowercase().contains(&needle))
                .cloned()
                .collect();
            if hits.is_empty() {
                writeln!(out, "nothing matches. The full list again:")?;
                shown = pool.clone();
            } else {
                shown = hits;
            }
        }
        writeln!(out, "no model chosen; cancelled.")?;
        Ok(None)
    }
}

impl<B: Backend, E: Fn(&str) -> Option<String>> Accounts for Connections<B, E> {
    async fn connect<I: Input, W: Write>(
        &mut self,
        args: &str,
        input: &mut I,
        out: &mut W,
        interrupt: &Notify,
    ) -> io::Result<()> {
        let mut force = false;
        let mut named = None;
        for word in args.split_whitespace() {
            if word == "--force" {
                force = true;
            } else if named.is_none() {
                named = Some(word);
            } else {
                writeln!(out, "usage: /connect [provider] [--force]")?;
                return Ok(());
            }
        }

        let Some(provider) = self.pick_provider(named, input, out, interrupt).await? else {
            return Ok(());
        };
        writeln!(out, "{} ({})", provider.name, provider.base_url)?;
        if let Some(note) = provider.note {
            writeln!(out, "note: {note}")?;
        }
        let Some(key) = self.ask_key(provider, input, out, interrupt).await? else {
            return Ok(());
        };
        let endpoint = provider.endpoint(&self.env);

        // The model list doubles as the check that the key works at all.
        writeln!(out, "checking the key and listing models...")?;
        let models = match unless_interrupted(
            self.backend.models(provider, &endpoint, key.as_deref()),
            interrupt,
        )
        .await
        {
            None => return writeln!(out, "cancelled."),
            Some(Ok(models)) => models,
            Some(Err(ProviderError::Auth(_))) => {
                return writeln!(out, "the provider rejected that key. Nothing was saved.");
            }
            Some(Err(why)) => {
                writeln!(out, "could not list models ({why:?}).")?;
                Vec::new()
            }
        };

        let Some(model) = self
            .pick_model(provider, models, input, out, interrupt)
            .await?
        else {
            return Ok(());
        };

        writeln!(out, "testing {model} (a tool call and a reply)...")?;
        let Some(verdict) = unless_interrupted(
            self.backend
                .verdict(provider, &endpoint, key.as_deref(), &model),
            interrupt,
        )
        .await
        else {
            return writeln!(out, "cancelled. Nothing was saved.");
        };
        show_verdict(out, &verdict)?;
        let fits = verdict.fits();
        if !fits && !force {
            writeln!(
                out,
                "{model} does not fit this agent, so nothing was saved. \
                 /connect {} --force uses it anyway.",
                provider.id
            )?;
            return Ok(());
        }
        if !fits {
            writeln!(
                out,
                "using {model} anyway (--force); expect it to misbehave."
            )?;
        }

        // Only now, with the key accepted and the model usable, is anything kept.
        let saved = (|| -> Result<(), String> {
            if let Some(key) = &key {
                self.credentials()
                    .set(provider.id, key)
                    .map_err(|e| e.to_string())?;
            }
            let selection = self.selection();
            if fits {
                selection
                    .record_verified(provider.id, &model)
                    .map_err(|e| e.to_string())?;
            }
            selection
                .select(provider.id, &model)
                .map_err(|e| e.to_string())
        })();
        match saved {
            Ok(()) => writeln!(
                out,
                "connected {} with {model}. New sessions use it; this one keeps \
                 the provider it started with.",
                provider.name
            ),
            Err(why) => writeln!(out, "could not save: {why}"),
        }
    }

    async fn logout<W: Write>(&mut self, args: &str, out: &mut W) -> io::Result<()> {
        let credentials = self.credentials();
        let selection = self.selection();
        let id = match args.split_whitespace().next() {
            // Not echoed back: a mistake here may be a pasted key.
            Some(word) if !valid_id(word) => {
                return writeln!(out, "that is not a provider id.");
            }
            Some(word) => word.to_owned(),
            None => {
                let chosen = selection.selected().ok().flatten().map(|s| s.provider);
                let stored = credentials.providers().unwrap_or_default();
                match (chosen, stored.as_slice()) {
                    (Some(id), _) => id,
                    (None, [only]) => only.clone(),
                    (None, []) => return writeln!(out, "no stored keys."),
                    (None, many) => {
                        return writeln!(
                            out,
                            "which one? /logout <provider>, one of: {}",
                            many.join(", ")
                        );
                    }
                }
            }
        };
        // A word is only repeated back if it is a provider we know or hold a
        // key for. Shape alone is not enough: many keys are lowercase letters,
        // digits and dashes, so they pass `valid_id` too.
        let known = find(&id).is_some()
            || credentials
                .providers()
                .is_ok_and(|stored| stored.contains(&id));
        let name = if known { id.as_str() } else { "that provider" };
        let removed = match credentials.remove(&id) {
            Ok(removed) => removed,
            Err(why) => return writeln!(out, "could not remove it: {why}"),
        };
        if let Err(why) = selection.forget(&id) {
            return writeln!(
                out,
                "removed the key but could not update the selection: {why}"
            );
        }
        if removed {
            writeln!(out, "removed the stored key for {name}.")?;
        } else {
            writeln!(out, "no stored key for {name}.")?;
        }
        if let Some(var) = find(&id).and_then(|p| p.key_env)
            && self.env_is_set(var)
        {
            writeln!(out, "note: {var} is still set and will keep being used.")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    const KEY: &str = "sk-live-0123456789abcdef";

    /// Lines and secrets are separate queues, so a key that went down the
    /// wrong path is not found by the right one.
    struct Typed {
        lines: VecDeque<String>,
        secrets: VecDeque<String>,
        /// How many times each was asked for.
        asked: (usize, usize),
    }

    impl Typed {
        fn new(lines: &[&str], secrets: &[&str]) -> Self {
            Self {
                lines: lines.iter().map(|s| (*s).to_owned()).collect(),
                secrets: secrets.iter().map(|s| (*s).to_owned()).collect(),
                asked: (0, 0),
            }
        }
    }

    impl Input for Typed {
        async fn next_line(&mut self) -> Option<String> {
            self.asked.0 += 1;
            self.lines.pop_front()
        }
        async fn next_secret(&mut self, prompt: &str) -> Result<Option<String>, String> {
            self.asked.1 += 1;
            assert!(
                prompt.contains("hidden"),
                "the prompt must say input is hidden"
            );
            Ok(self.secrets.pop_front())
        }
    }

    /// A terminal that cannot hide input.
    struct Visible;

    impl Input for Visible {
        async fn next_line(&mut self) -> Option<String> {
            None
        }
        async fn next_secret(&mut self, _: &str) -> Result<Option<String>, String> {
            Err("cannot turn terminal echo off".into())
        }
    }

    struct Fake {
        models: Result<Vec<String>, ProviderError>,
        /// Models that pass; others fail with this reason.
        passes: Vec<&'static str>,
        calls: Mutex<Vec<(String, Option<String>, String)>>,
    }

    impl Fake {
        fn new(models: &[&str], passes: &[&'static str]) -> Self {
            Self {
                models: Ok(models.iter().map(|m| (*m).to_owned()).collect()),
                passes: passes.to_vec(),
                calls: Mutex::default(),
            }
        }
    }

    impl Backend for Fake {
        async fn models(
            &self,
            provider: &ProviderInfo,
            endpoint: &str,
            key: Option<&str>,
        ) -> Result<Vec<String>, ProviderError> {
            self.calls.lock().unwrap().push((
                format!("{}@{endpoint}", provider.id),
                key.map(str::to_owned),
                "models".into(),
            ));
            self.models.clone()
        }
        async fn verdict(
            &self,
            _: &ProviderInfo,
            _: &str,
            _: Option<&str>,
            model: &str,
        ) -> Verdict {
            let pass = self.passes.contains(&model);
            Verdict {
                model: model.into(),
                checks: vec![
                    Check {
                        name: "calls a tool",
                        required: true,
                        status: if pass {
                            Status::Pass
                        } else {
                            Status::Fail("it answered in text".into())
                        },
                    },
                    Check {
                        name: "reports token usage",
                        required: false,
                        status: Status::Fail("no token counts".into()),
                    },
                ],
            }
        }
    }

    type Env = fn(&str) -> Option<String>;

    /// Tests keep keys in memory: never the real keychain.
    fn no_env(name: &str) -> Option<String> {
        match name {
            "FORGE_SECRET_STORE" => Some("memory".into()),
            // These tests bring their own models.
            "FORGE_UNTESTED" => Some("1".into()),
            _ => None,
        }
    }

    fn setup(fake: Fake) -> (tempfile::TempDir, Connections<Fake, Env>) {
        let home = tempfile::tempdir().unwrap();
        let connections = Connections::new(home.path().join(".forge-agent"), no_env as Env, fake);
        (home, connections)
    }

    async fn connect(c: &mut Connections<Fake, Env>, args: &str, input: &mut Typed) -> String {
        let mut out = Vec::new();
        c.connect(args, input, &mut out, &Notify::new())
            .await
            .unwrap();
        String::from_utf8(out).unwrap()
    }

    fn stored(c: &Connections<Fake, Env>, id: &str) -> Option<String> {
        c.credentials()
            .get(id)
            .unwrap()
            .map(|s| s.expose().to_owned())
    }

    #[tokio::test]
    async fn a_good_key_and_model_are_saved_and_the_key_is_never_shown() {
        let (_home, mut c) = setup(Fake::new(&["m-small", "m-big"], &["m-big"]));
        // Provider by number, model by number; the key only on the secret path.
        let mut input = Typed::new(&["2", "2"], &[KEY]);
        let out = connect(&mut c, "", &mut input).await;

        assert_eq!(stored(&c, "openai").as_deref(), Some(KEY));
        let chosen = c.selection().selected().unwrap().unwrap();
        assert_eq!(
            (chosen.provider.as_str(), chosen.model.as_str()),
            ("openai", "m-big")
        );
        assert_eq!(c.selection().verified("openai").unwrap(), ["m-big"]);
        assert!(!out.contains(KEY), "the key was printed:\n{out}");
        assert!(out.contains("connected OpenAI with m-big"), "{out}");
        // The key was asked for through next_secret, exactly once.
        assert_eq!(input.asked.1, 1);
        // And the backend got it, which is what the listing and probe need.
        let calls = c.backend.calls.lock().unwrap().clone();
        assert_eq!(calls[0].1.as_deref(), Some(KEY));
    }

    #[tokio::test]
    async fn the_model_that_failed_is_not_saved_and_the_key_is_not_kept() {
        let (_home, mut c) = setup(Fake::new(&["m-bad"], &[]));
        let mut input = Typed::new(&["1"], &[KEY]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(
            out.contains("FAIL") && out.contains("answered in text"),
            "{out}"
        );
        assert!(out.contains("warn  reports token usage"), "{out}");
        assert!(out.contains("--force"), "{out}");
        assert_eq!(
            stored(&c, "openai"),
            None,
            "a failed model must leave no key"
        );
        assert_eq!(c.selection().selected().unwrap(), None);
        assert!(!out.contains(KEY));
    }

    #[tokio::test]
    async fn force_keeps_a_model_that_failed_but_does_not_vouch_for_it() {
        let (_home, mut c) = setup(Fake::new(&["m-bad"], &[]));
        let mut input = Typed::new(&["1"], &[KEY]);
        let out = connect(&mut c, "openai --force", &mut input).await;
        assert!(out.contains("anyway"), "{out}");
        assert_eq!(stored(&c, "openai").as_deref(), Some(KEY));
        assert_eq!(c.selection().selected().unwrap().unwrap().model, "m-bad");
        assert!(
            c.selection().verified("openai").unwrap().is_empty(),
            "forced is not proven"
        );
    }

    #[tokio::test]
    async fn a_rejected_key_saves_nothing_and_says_so() {
        let mut fake = Fake::new(&[], &[]);
        fake.models = Err(ProviderError::Auth("401".into()));
        let (_home, mut c) = setup(fake);
        let mut input = Typed::new(&[], &[KEY]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(out.contains("rejected that key"), "{out}");
        assert_eq!(stored(&c, "openai"), None);
        assert_eq!(c.selection().selected().unwrap(), None);
        assert_eq!(input.asked.0, 0, "it did not go on to ask for a model");
    }

    #[tokio::test]
    async fn a_key_typed_on_the_command_line_is_refused_and_not_repeated() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let mut input = Typed::new(&[], &[]);
        let out = connect(&mut c, KEY, &mut input).await;
        assert!(out.contains("not a provider forge offers"), "{out}");
        assert!(!out.contains(KEY) && !out.contains("sk-"), "{out}");
        assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
        assert!(
            c.backend.calls.lock().unwrap().is_empty(),
            "nothing was sent anywhere"
        );
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_hidden_is_not_read() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let mut out = Vec::new();
        c.connect("openai", &mut Visible, &mut out, &Notify::new())
            .await
            .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("cannot read a key safely"), "{out}");
        assert!(c.backend.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn blank_or_ended_input_cancels_at_every_step() {
        // (arguments, lines typed, secrets typed)
        let cases: [(&str, &[&str], &[&str]); 6] = [
            ("", &[""], &[]),          // no provider chosen
            ("", &[], &[]),            // input ended at the provider list
            ("openai", &[], &[""]),    // blank key
            ("openai", &[], &["   "]), // blank key, spaces only
            ("openai", &[], &[]),      // input ended at the key
            ("openai", &[""], &[KEY]), // no model chosen, and OpenAI has no default
        ];
        for (args, lines, secrets) in cases {
            let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
            let mut input = Typed::new(lines, secrets);
            let out = connect(&mut c, args, &mut input).await;
            assert!(
                out.contains("cancelled"),
                "{args:?} {lines:?} {secrets:?}: {out}"
            );
            assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
            assert_eq!(c.selection().selected().unwrap(), None);
        }
    }

    #[tokio::test]
    async fn a_pasted_key_with_spaces_inside_is_refused_without_quoting_it() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let mut input = Typed::new(&[], &["sk-one two"]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(
            out.contains("Nothing was saved") && !out.contains("sk-one"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn when_the_provider_lists_no_models_a_typed_id_is_accepted() {
        let mut fake = Fake::new(&[], &["my-model"]);
        fake.models = Err(ProviderError::Other("404".into()));
        let (_home, mut c) = setup(fake);
        let mut input = Typed::new(&["my-model"], &[KEY]);
        let out = connect(&mut c, "groq", &mut input).await;
        assert!(out.contains("could not list models"), "{out}");
        assert_eq!(c.selection().selected().unwrap().unwrap().model, "my-model");
    }

    #[tokio::test]
    async fn a_long_list_is_narrowed_by_typing_part_of_a_name() {
        let many: Vec<String> = (0..40).map(|i| format!("vendor/model-{i:02}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let (_home, mut c) = setup(Fake::new(&refs, &["vendor/model-37"]));
        // "37" matches only model-37, whose number in the narrowed list is 1.
        // (It is two digits, so it is read as a filter only if out of range:
        // 37 is out of the shown 25, so it filters.)
        let mut input = Typed::new(&["37", "1"], &[KEY]);
        let out = connect(&mut c, "openrouter", &mut input).await;
        assert!(out.contains("15 more"), "{out}");
        assert_eq!(
            c.selection().selected().unwrap().unwrap().model,
            "vendor/model-37",
            "{out}"
        );
    }

    #[tokio::test]
    async fn models_proven_here_come_first_and_are_marked() {
        let (_home, mut c) = setup(Fake::new(&["a", "b", "c"], &["c"]));
        c.selection().record_verified("openai", "c").unwrap();
        let mut input = Typed::new(&["1"], &[KEY]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(out.contains("1) c (works here)"), "{out}");
        assert_eq!(c.selection().selected().unwrap().unwrap().model, "c");
    }

    #[tokio::test]
    async fn image_speech_and_embedding_models_are_not_offered_but_an_exact_id_still_works() {
        let all = [
            "muse-spark-1.3",
            "muse-image-1.0",
            "sam-3.1",
            "muse-ember-1.1",
        ];
        let (_home, mut c) = setup(Fake::new(&all, &["muse-spark-1.3", "sam-3.1"]));
        let mut input = Typed::new(&["1"], &[KEY]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(out.contains("1) muse-spark-1.3"), "{out}");
        assert!(out.contains("2) muse-ember-1.1"), "{out}");
        assert!(
            !out.contains("muse-image-1.0") && !out.contains(") sam-3.1"),
            "{out}"
        );
        assert!(
            out.contains("2 image, speech or embedding models hidden"),
            "{out}"
        );

        // Typing the exact id of a hidden one is still taken, then probed like any.
        let (_home, mut c) = setup(Fake::new(&all, &["sam-3.1"]));
        let mut input = Typed::new(&["sam-3.1"], &[KEY]);
        connect(&mut c, "openai", &mut input).await;
        assert_eq!(c.selection().selected().unwrap().unwrap().model, "sam-3.1");
    }

    #[tokio::test]
    async fn the_default_model_is_taken_on_enter() {
        let (_home, mut c) = setup(Fake::new(&[], &["muse-ember-1.1"]));
        let mut input = Typed::new(&[""], &[KEY]);
        let out = connect(&mut c, "meta", &mut input).await;
        // Meta's note about training is shown before any key is asked for.
        assert!(out.contains("train on your prompts"), "{out}");
        assert_eq!(
            c.selection().selected().unwrap().unwrap().model,
            "muse-ember-1.1"
        );
    }

    #[tokio::test]
    async fn a_local_provider_needs_no_key_and_is_never_asked_for_one() {
        let (_home, mut c) = setup(Fake::new(&["llama"], &["llama"]));
        let mut input = Typed::new(&["1"], &[]);
        connect(&mut c, "ollama", &mut input).await;
        assert_eq!(input.asked.1, 0);
        assert_eq!(
            c.selection().selected().unwrap().unwrap().provider,
            "ollama"
        );
        assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn ctrl_c_at_a_prompt_cancels_and_saves_nothing() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let interrupt = Notify::new();
        interrupt.notify_one();
        let mut input = Typed::new(&["1"], &[KEY]);
        let mut out = Vec::new();
        c.connect("openai", &mut input, &mut out, &interrupt)
            .await
            .unwrap();
        assert!(String::from_utf8(out).unwrap().contains("cancelled"));
        assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_endpoint_comes_from_the_environment_override_when_set() {
        let home = tempfile::tempdir().unwrap();
        let env: Env = |name| match name {
            "FORGE_BASE_URL" => Some("http://localhost:9/v1".into()),
            _ => no_env(name),
        };
        let mut c = Connections::new(home.path().to_path_buf(), env, Fake::new(&["m"], &["m"]));
        let mut input = Typed::new(&["1"], &[KEY]);
        connect(&mut c, "openai", &mut input).await;
        assert_eq!(
            c.backend.calls.lock().unwrap()[0].0,
            "openai@http://localhost:9/v1"
        );
    }

    // --- /logout --------------------------------------------------------------

    async fn logout(c: &mut Connections<Fake, Env>, args: &str) -> String {
        let mut out = Vec::new();
        c.logout(args, &mut out).await.unwrap();
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn logout_removes_the_key_and_forgets_the_provider() {
        let (_home, mut c) = setup(Fake::new(&[], &[]));
        c.credentials().set("openai", KEY).unwrap();
        c.credentials().set("groq", "other").unwrap();
        c.selection().record_verified("openai", "m").unwrap();
        c.selection().select("openai", "m").unwrap();

        let out = logout(&mut c, "openai").await;
        assert!(out.contains("removed the stored key for openai"), "{out}");
        assert_eq!(stored(&c, "openai"), None);
        assert_eq!(stored(&c, "groq").as_deref(), Some("other"));
        assert_eq!(c.selection().selected().unwrap(), None);
        assert!(c.selection().verified("openai").unwrap().is_empty());
        assert!(!out.contains(KEY));
    }

    #[tokio::test]
    async fn logout_with_no_name_uses_the_selected_provider_or_asks() {
        let (_home, mut c) = setup(Fake::new(&[], &[]));
        c.credentials().set("openai", "a").unwrap();
        c.credentials().set("groq", "b").unwrap();
        let out = logout(&mut c, "").await;
        assert!(
            out.contains("which one?") && out.contains("groq, openai"),
            "{out}"
        );
        assert!(stored(&c, "openai").is_some(), "nothing was removed");

        c.selection().select("groq", "m").unwrap();
        logout(&mut c, "").await;
        assert_eq!(stored(&c, "groq"), None);
        assert!(stored(&c, "openai").is_some());
    }

    #[tokio::test]
    async fn logout_says_when_the_environment_still_provides_a_key() {
        let home = tempfile::tempdir().unwrap();
        let env: Env = |name| match name {
            "OPENAI_API_KEY" => Some("from-env".into()),
            _ => no_env(name),
        };
        let mut c = Connections::new(home.path().to_path_buf(), env, Fake::new(&[], &[]));
        c.credentials().set("openai", KEY).unwrap();
        let out = logout(&mut c, "openai").await;
        assert!(out.contains("OPENAI_API_KEY is still set"), "{out}");
    }

    #[tokio::test]
    async fn logout_does_not_repeat_something_that_is_not_a_provider_id() {
        let (_home, mut c) = setup(Fake::new(&[], &[]));
        // This key is lowercase, digits and dashes, so it has the *shape* of an
        // id. It must still not be echoed.
        let out = logout(&mut c, KEY).await;
        assert!(out.contains("no stored key for that provider"), "{out}");
        assert!(!out.contains("sk-"), "{out}");
        // One that cannot be an id at all.
        let out = logout(&mut c, "SK-Live_ABC").await;
        assert!(
            out.contains("not a provider id") && !out.contains("SK-"),
            "{out}"
        );
        assert_eq!(logout(&mut c, "").await.trim(), "no stored keys.");
        assert!(
            logout(&mut c, "groq")
                .await
                .contains("no stored key for groq")
        );
    }
}
