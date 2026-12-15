//! `/connect` and `/logout`: add or remove a provider from inside the chat.
//!
//! Shared by the line chat (`src/chat.rs`) and the workspace chat pane
//! (`src/chat_pane.rs`, ticket #8). The traits live here so both can use
//! the same flow; key entry stays on `Input::next_secret` (echo off).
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

//! Shared connect flow (see module docs).

use tokio::sync::Notify;

/// Where lines come from. Same contract as the line chat's `Input`: a secret
/// (a key) travels a different path from a line, and a terminal that cannot
/// hide input must refuse rather than echo a key.
///
/// Desugared `impl Future` (not `async fn`) so clippy's `async_fn_in_trait`
/// stays quiet: every implementor is in our own code with `Send` futures.
pub trait Input {
    /// The next line, or `None` at end of input.
    fn next_line(&mut self) -> impl std::future::Future<Output = Option<String>>;
    /// A line the terminal must not show: an API key. `Err` means it could
    /// not be hidden, and the caller must not read one anyway.
    fn next_secret(
        &mut self,
        prompt: &str,
    ) -> impl std::future::Future<Output = Result<Option<String>, String>>;
}

/// What `/connect` and `/logout` do. Same contract as the line chat's
/// `Accounts`: these commands never reach the runtime.
pub trait Accounts {
    fn connect<I: Input, W: Write>(
        &mut self,
        args: &str,
        input: &mut I,
        out: &mut W,
        interrupt: &Notify,
    ) -> impl std::future::Future<Output = std::io::Result<()>>;
    fn logout<W: Write>(
        &mut self,
        args: &str,
        out: &mut W,
    ) -> impl std::future::Future<Output = std::io::Result<()>>;
}

use std::future::Future;
use std::io::{self, Write};
use std::path::PathBuf;

use crate::providers::catalog::{CATALOG, ProviderInfo, find, valid_id};
use crate::providers::credentials::{Credentials, clean_key};
use crate::providers::openai_compatible::OpenAiCompatible;
use crate::providers::provider::ProviderError;
use crate::providers::qualify::{Check, Status, Verdict, qualify};
use crate::providers::selection::Selection;
use tokio_util::sync::CancellationToken;

// `Input`/`Accounts` live here now, shared by the line chat and the chat pane.

/// Longer lists are narrowed by typing part of a name: OpenRouter has hundreds.
const SHOWN: usize = 25;
/// Rounds of narrowing before giving up, so a confused user is not stuck.
const ROUNDS: usize = 8;

/// The two things that need a network, so the flow can be tested without one.
pub trait Backend {
    fn models(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
    ) -> impl std::future::Future<Output = Result<Vec<String>, ProviderError>>;
    fn verdict(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
        model: &str,
    ) -> impl std::future::Future<Output = Verdict>;
}

pub struct Live;

fn adapter(
    provider: &ProviderInfo,
    endpoint: &str,
    key: Option<&str>,
) -> Result<OpenAiCompatible, ProviderError> {
    OpenAiCompatible::new(provider.id, endpoint, key.map(str::to_owned))
}

impl Backend for Live {
    async fn models(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
    ) -> Result<Vec<String>, ProviderError> {
        adapter(provider, endpoint, key)?.list_models().await
    }

    async fn verdict(
        &self,
        provider: &ProviderInfo,
        endpoint: &str,
        key: Option<&str>,
        model: &str,
    ) -> Verdict {
        match adapter(provider, endpoint, key) {
            Ok(adapter) => qualify(&adapter, model, &CancellationToken::new()).await,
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
    pub backend: B,
}

impl<B: Backend, E: Fn(&str) -> Option<String>> Connections<B, E> {
    pub fn new(dir: PathBuf, env: E, backend: B) -> Self {
        Self { dir, env, backend }
    }

    pub fn credentials(&self) -> Credentials {
        Credentials::in_dir(&self.dir)
    }

    pub fn selection(&self) -> Selection {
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
        if let Some(name) = named {
            return match find(name) {
                Some(provider) => Ok(Some(provider)),
                // The word is not repeated: it may be a key pasted by mistake.
                None => {
                    writeln!(
                        out,
                        "that is not a known provider. Run /connect to pick one."
                    )?;
                    Ok(None)
                }
            };
        }
        let stored = self.credentials().providers().unwrap_or_default();
        writeln!(out, "connect which provider?")?;
        for (i, p) in CATALOG.iter().enumerate() {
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
            .and_then(|n| CATALOG.get(n.wrapping_sub(1)))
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
        let verified = self.selection().verified(provider.id).unwrap_or_default();
        let listed = !models.is_empty();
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
