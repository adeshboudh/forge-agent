//! Which provider and model forge uses, and which models are known to work.
//!
//! Two files in `~/.forge-agent`, because they are two different things (the
//! split Claude Code makes between `settings.json` and its own state file, and
//! Codex between `config.toml` and its caches; read from their docs, not their
//! source):
//!
//! - **`settings.json`**: what the *person* chose. Meant to be edited by hand,
//!   so a rewrite keeps every key this module does not know about (a note, or a
//!   setting a newer forge added) instead of dropping it. Today the only key is
//!   `selected`; more preferences (default mode, context window) go here.
//! - **`state.json`**: what forge *found out* on this machine: `verified`, the
//!   models that passed `qualify`. Not for editing. It replaces a shipped model
//!   list, which would go stale and read as knowledge we do not have, and it is
//!   evidence about one provider at one time: a model can be withdrawn or
//!   changed under the same id, so a later failure should not be argued with.
//!
//! Neither is secret (keys are in `credentials.json`, which stays its own file
//! with its own permissions). `pricing.json` is a downloaded cache, not a
//! setting, so it is left alone.
//!
//! **Migration.** Older forge kept both in `selection.json`. The first read
//! that finds that file and no `settings.json` splits it: `state.json` first,
//! then `settings.json`, then the old file is removed. A crash between steps
//! leaves the old file, so the next read does it again; nothing is lost.
//!
//! NAIVE: no project-level settings file. When one exists it must not be able
//! to set providers or keys (a cloned repo would choose where your code goes).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::catalog::valid_id;
use super::pricing::PriceBook;
use crate::private_file::write_atomic;

const SETTINGS: &str = "settings.json";
const STATE: &str = "state.json";
const LEGACY: &str = "selection.json";
const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selected {
    pub provider: String,
    pub model: String,
}

/// `settings.json`. `other` is every key we do not know, kept as written.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected: Option<Selected>,
    /// Show the git branch and directory in the screen's header. Absent means
    /// yes: a setting nobody touched should not hide something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    show_workspace: Option<bool>,
    /// A blank line between messages in the transcript. Absent means no: a
    /// blank row is a whole line of height, more than most people want.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_spacing: Option<bool>,
    /// Every step of the agent in the transcript, with what it ran and what
    /// came back. Absent means no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verbose: Option<bool>,
    /// `"provider/model"` -> how hard it should think. Per model, because the
    /// levels differ. Absent means that the model decides.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    thinking: BTreeMap<String, String>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

/// `state.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    version: u32,
    verified: BTreeMap<String, Vec<String>>,
}

/// The shape `selection.json` had.
#[derive(Debug, Deserialize)]
struct Legacy {
    version: u32,
    selected: Option<Selected>,
    #[serde(default)]
    verified: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionError(pub String);

impl std::fmt::Display for SelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SelectionError {}

pub struct Selection {
    dir: PathBuf,
}

impl Selection {
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Read a file, or `None` if it is not there.
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, SelectionError> {
        let path = self.path(name);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(fail("cannot read", &path, e)),
        }
    }

    fn write<T: Serialize>(&self, name: &str, value: &T) -> Result<(), SelectionError> {
        let body = serde_json::to_vec_pretty(value)
            .map_err(|e| SelectionError(format!("cannot encode {name}: {e}")))?;
        write_atomic(&self.dir, name, &body).map_err(|e| fail("cannot write", &self.path(name), e))
    }

    /// Split an old `selection.json`, if that is all there is.
    fn migrate(&self) -> Result<(), SelectionError> {
        if self.path(SETTINGS).exists() {
            return Ok(());
        }
        let Some(bytes) = self.read(LEGACY)? else {
            return Ok(());
        };
        let path = self.path(LEGACY);
        let old: Legacy = serde_json::from_slice(&bytes).map_err(|e| {
            SelectionError(format!(
                "{} is not a valid selection file ({e}). Delete it to start over.",
                path.display()
            ))
        })?;
        if old.version != VERSION {
            return Err(SelectionError(format!(
                "{} is version {}, this forge reads version {VERSION}",
                path.display(),
                old.version
            )));
        }
        self.write(
            STATE,
            &State {
                version: VERSION,
                verified: old.verified,
            },
        )?;
        self.write(
            SETTINGS,
            &Settings {
                selected: old.selected,
                show_workspace: None,
                message_spacing: None,
                verbose: None,
                thinking: BTreeMap::new(),
                other: Map::new(),
            },
        )?;
        fs::remove_file(&path).map_err(|e| fail("cannot remove", &path, e))
    }

    fn settings(&self) -> Result<Settings, SelectionError> {
        self.migrate()?;
        let Some(bytes) = self.read(SETTINGS)? else {
            return Ok(Settings::default());
        };
        let path = self.path(SETTINGS);
        let settings: Settings = serde_json::from_slice(&bytes).map_err(|e| {
            SelectionError(format!(
                "{} is not valid JSON for forge's settings ({e}). Fix it, or delete it to start over.",
                path.display()
            ))
        })?;
        // A person can edit this file, so what they wrote is checked as what we
        // write is: a model id goes into a request body.
        if let Some(s) = &settings.selected {
            check(&s.provider, &s.model)
                .map_err(|e| SelectionError(format!("{}: selected: {e}", path.display())))?;
        }
        Ok(settings)
    }

    fn state(&self) -> Result<State, SelectionError> {
        self.migrate()?;
        let Some(bytes) = self.read(STATE)? else {
            return Ok(State {
                version: VERSION,
                ..State::default()
            });
        };
        let path = self.path(STATE);
        let state: State = serde_json::from_slice(&bytes).map_err(|e| {
            SelectionError(format!(
                "{} is not a valid state file ({e}). Delete it to start over; forge will test the model again.",
                path.display()
            ))
        })?;
        if state.version != VERSION {
            return Err(SelectionError(format!(
                "{} is version {}, this forge reads version {VERSION}",
                path.display(),
                state.version
            )));
        }
        Ok(state)
    }

    pub fn selected(&self) -> Result<Option<Selected>, SelectionError> {
        Ok(self.settings()?.selected)
    }

    /// Choose what to use from now on. Does not check that it works: the caller
    /// has just run `qualify`, or is honouring an explicit override.
    pub fn select(&self, provider: &str, model: &str) -> Result<(), SelectionError> {
        check(provider, model)?;
        let mut settings = self.settings()?;
        settings.selected = Some(Selected {
            provider: provider.into(),
            model: model.into(),
        });
        self.write(SETTINGS, &settings)
    }

    /// How hard this model should think; `None` leaves it to the model. A level
    /// the model is not known to have is not used: models change, and a wrong
    /// word makes the provider refuse every request.
    pub fn thinking(&self, provider: &str, model: &str) -> Option<String> {
        let level = self.settings().ok()?.thinking.remove(&format!("{provider}/{model}"))?;
        let book = PriceBook::load(&self.dir)?;
        book.efforts(provider, model).contains(&level).then_some(level)
    }

    pub fn set_thinking(
        &self,
        provider: &str,
        model: &str,
        level: Option<&str>,
    ) -> Result<(), SelectionError> {
        check(provider, model)?;
        let mut settings = self.settings()?;
        let key = format!("{provider}/{model}");
        match level {
            Some(level) => settings.thinking.insert(key, level.to_owned()),
            None => settings.thinking.remove(&key),
        };
        self.write(SETTINGS, &settings)
    }

    /// Whether the header shows the branch and directory. True unless turned
    /// off. A settings file that cannot be read is also true: a display
    /// preference is not worth failing a screen over, and the same error
    /// reaches the person where it matters (choosing a model).
    pub fn show_workspace(&self) -> bool {
        self.settings()
            .ok()
            .and_then(|s| s.show_workspace)
            .unwrap_or(true)
    }

    pub fn set_show_workspace(&self, show: bool) -> Result<(), SelectionError> {
        let mut settings = self.settings()?;
        settings.show_workspace = Some(show);
        self.write(SETTINGS, &settings)
    }

    /// Whether the transcript has a blank line between messages. False unless
    /// turned on.
    pub fn message_spacing(&self) -> bool {
        self.settings()
            .ok()
            .and_then(|s| s.message_spacing)
            .unwrap_or(false)
    }

    pub fn set_message_spacing(&self, on: bool) -> Result<(), SelectionError> {
        let mut settings = self.settings()?;
        settings.message_spacing = Some(on);
        self.write(SETTINGS, &settings)
    }

    /// Whether the transcript shows every step with its command and output.
    /// False unless turned on.
    pub fn verbose(&self) -> bool {
        self.settings().ok().and_then(|s| s.verbose).unwrap_or(false)
    }

    pub fn set_verbose(&self, on: bool) -> Result<(), SelectionError> {
        let mut settings = self.settings()?;
        settings.verbose = Some(on);
        self.write(SETTINGS, &settings)
    }

    /// Models that passed `qualify` for this provider, in the order proven.
    pub fn verified(&self, provider: &str) -> Result<Vec<String>, SelectionError> {
        Ok(self.state()?.verified.remove(provider).unwrap_or_default())
    }

    pub fn record_verified(&self, provider: &str, model: &str) -> Result<(), SelectionError> {
        check(provider, model)?;
        let mut state = self.state()?;
        let list = state.verified.entry(provider.into()).or_default();
        if !list.iter().any(|m| m == model) {
            list.push(model.into());
        }
        self.write(STATE, &state)
    }

    /// Forget these models for one provider: they stopped being offered.
    /// The selected model is left alone, so a running setup is not changed
    /// behind the user's back.
    pub fn unverify(&self, provider: &str, models: &[String]) -> Result<(), SelectionError> {
        let mut state = self.state()?;
        if let Some(list) = state.verified.get_mut(provider) {
            list.retain(|m| !models.contains(m));
        }
        self.write(STATE, &state)
    }

    /// A provider was disconnected: forget what was proven about it, and stop
    /// selecting it. Whatever was selected for another provider stays.
    pub fn forget(&self, provider: &str) -> Result<(), SelectionError> {
        let mut state = self.state()?;
        let mut settings = self.settings()?;
        state.verified.remove(provider);
        let selected_here = settings
            .selected
            .as_ref()
            .is_some_and(|s| s.provider == provider);
        if selected_here {
            settings.selected = None;
        }
        self.write(STATE, &state)?;
        if selected_here {
            self.write(SETTINGS, &settings)?;
        }
        Ok(())
    }
}

fn check(provider: &str, model: &str) -> Result<(), SelectionError> {
    if !valid_id(provider) {
        return Err(SelectionError(
            "a provider id is lowercase letters, digits and -".into(),
        ));
    }
    // A model id goes into a request body and into JSON; nothing legitimate
    // has whitespace or control characters in it.
    let sound = !model.is_empty()
        && model.len() <= 200
        && !model.chars().any(|c| c.is_whitespace() || c.is_control());
    if sound {
        Ok(())
    } else {
        Err(SelectionError(
            "a model id is 1-200 characters with no spaces".into(),
        ))
    }
}

fn fail(what: &str, path: &Path, error: impl std::fmt::Display) -> SelectionError {
    SelectionError(format!("{what} {}: {error}", path.display()))
}
