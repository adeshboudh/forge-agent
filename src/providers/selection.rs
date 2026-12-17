//! Which provider and model forge uses, and which models are known to work.
//!
//! `~/.forge-agent/selection.json`. Not secret (the keys are in
//! `credentials.json`), so it is only written atomically, not read-checked.
//! Its own file, not the `config.json` the spec sketches (section 17): that
//! one will gather unrelated settings, and a rewrite of a file this module
//! does not own would drop what it does not know.
//!
//! `verified` is what `qualify` proved *on this machine*. It replaces a shipped
//! model list, which would go stale and read as knowledge we do not have. It is
//! evidence about one provider at one time: a model can be withdrawn or changed
//! under the same id, so a later failure should not be argued with.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::catalog::valid_id;
use crate::private_file::write_atomic;

const FILE: &str = "selection.json";
const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selected {
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    version: u32,
    selected: Option<Selected>,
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

    fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    fn load(&self) -> Result<Data, SelectionError> {
        let path = self.path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Data {
                    version: VERSION,
                    ..Data::default()
                });
            }
            Err(e) => return Err(fail("cannot read", &path, e)),
        };
        let data: Data = serde_json::from_slice(&bytes).map_err(|e| {
            SelectionError(format!(
                "{} is not a valid selection file ({e}). Delete it to start over.",
                path.display()
            ))
        })?;
        if data.version != VERSION {
            return Err(SelectionError(format!(
                "{} is version {}, this forge reads version {VERSION}",
                path.display(),
                data.version
            )));
        }
        Ok(data)
    }

    fn save(&self, data: &Data) -> Result<(), SelectionError> {
        let body = serde_json::to_vec_pretty(data)
            .map_err(|e| SelectionError(format!("cannot encode the selection: {e}")))?;
        write_atomic(&self.dir, FILE, &body).map_err(|e| fail("cannot write", &self.path(), e))
    }

    pub fn selected(&self) -> Result<Option<Selected>, SelectionError> {
        Ok(self.load()?.selected)
    }

    /// Choose what to use from now on. Does not check that it works: the caller
    /// has just run `qualify`, or is honouring an explicit override.
    pub fn select(&self, provider: &str, model: &str) -> Result<(), SelectionError> {
        check(provider, model)?;
        let mut data = self.load()?;
        data.selected = Some(Selected {
            provider: provider.into(),
            model: model.into(),
        });
        self.save(&data)
    }

    /// Models that passed `qualify` for this provider, in the order proven.
    pub fn verified(&self, provider: &str) -> Result<Vec<String>, SelectionError> {
        Ok(self.load()?.verified.remove(provider).unwrap_or_default())
    }

    pub fn record_verified(&self, provider: &str, model: &str) -> Result<(), SelectionError> {
        check(provider, model)?;
        let mut data = self.load()?;
        let list = data.verified.entry(provider.into()).or_default();
        if !list.iter().any(|m| m == model) {
            list.push(model.into());
        }
        self.save(&data)
    }

    /// Forget these models for one provider: they stopped being offered.
    /// The selected model is left alone, so a running setup is not changed
    /// behind the user's back.
    pub fn unverify(&self, provider: &str, models: &[String]) -> Result<(), SelectionError> {
        let mut data = self.load()?;
        if let Some(list) = data.verified.get_mut(provider) {
            list.retain(|m| !models.contains(m));
        }
        self.save(&data)
    }

    /// A provider was disconnected: forget what was proven about it, and stop
    /// selecting it. Whatever was selected for another provider stays.
    pub fn forget(&self, provider: &str) -> Result<(), SelectionError> {
        let mut data = self.load()?;
        data.verified.remove(provider);
        if data
            .selected
            .as_ref()
            .is_some_and(|s| s.provider == provider)
        {
            data.selected = None;
        }
        self.save(&data)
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
