//! Where API keys live: `~/.forge-agent/credentials.json`, owner only.
//!
//! NAIVE: a plaintext file. Production tools use the OS keychain (macOS
//! Keychain, Secret Service, Windows Credential Manager) so a stolen backup or
//! a stray `cat` does not hand over the key. I have not checked what Codex or
//! Claude Code do beyond recalling a file under the home directory, so treat
//! that as unverified. A plaintext file is what ssh does for private keys, with
//! the same defence: the permissions, which we also *enforce on read*.
//!
//! Precedence (ARCHITECTURE.md 17): an environment variable beats the file, so
//! CI and one-off runs need no stored state.
//!
//! The key must not leak by accident, so it is a `Secret` whose `Debug` prints
//! nothing, and nothing here ever formats one into an error.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::catalog::ProviderInfo;

const FILE: &str = "credentials.json";
const VERSION: u32 = 1;

/// A key. `Debug` is redacted so `{:?}` in a log line or a test failure cannot
/// print it; the one way out is `expose`, which is easy to search for.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialError(pub String);

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CredentialError {}

fn failed(what: &str, path: &Path, error: impl fmt::Display) -> CredentialError {
    CredentialError(format!("{what} {}: {error}", path.display()))
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    keys: BTreeMap<String, String>,
}

pub struct Credentials {
    dir: PathBuf,
}

impl Credentials {
    /// `dir` is `~/.forge-agent`. Nothing is created until something is stored.
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// A missing file is an empty store. A file others can read is an error:
    /// the permissions are the only protection, so a loosened one is reported
    /// and the file is not trusted until it is fixed.
    fn load(&self) -> Result<BTreeMap<String, String>, CredentialError> {
        let path = self.path();
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(failed("cannot read", &path, e)),
        };
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(CredentialError(format!(
                "{} is readable by other users (mode {mode:o}). Run: chmod 600 {}",
                path.display(),
                path.display()
            )));
        }
        let bytes = fs::read(&path).map_err(|e| failed("cannot read", &path, e))?;
        // The parse error is withheld: serde quotes the text around the fault,
        // and that text is a key.
        let file: File = serde_json::from_slice(&bytes).map_err(|_| {
            CredentialError(format!(
                "{} is not a valid credentials file",
                path.display()
            ))
        })?;
        if file.version != VERSION {
            return Err(CredentialError(format!(
                "{} is version {}, this forge reads version {VERSION}",
                path.display(),
                file.version
            )));
        }
        Ok(file.keys)
    }

    /// Write a temp file, flush it to disk, then rename it over the real one.
    /// The old file is whole until the instant the new one replaces it, so a
    /// crash cannot leave half a key file. The temp file is created 0600, so
    /// there is no moment when the key sits in a readable file.
    ///
    /// NAIVE: two `forge login`s at once can each read the old file and the
    /// second rename drops the first's key. A lock file would fix it; nothing
    /// here runs concurrently yet.
    fn save(&self, keys: &BTreeMap<String, String>) -> Result<(), CredentialError> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(|e| failed("cannot create", &self.dir, e))?;
        let body = serde_json::to_vec_pretty(&File {
            version: VERSION,
            keys: keys.clone(),
        })
        .map_err(|e| CredentialError(format!("cannot encode credentials: {e}")))?;

        let temp = self.dir.join(format!("{FILE}.tmp{}", std::process::id()));
        let written = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(&body)?;
            file.sync_all()?;
            fs::rename(&temp, self.path())
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(failed("cannot write", &self.path(), e));
        }
        Ok(())
    }

    pub fn get(&self, provider: &str) -> Result<Option<Secret>, CredentialError> {
        Ok(self.load()?.remove(provider).map(Secret))
    }

    pub fn set(&self, provider: &str, key: &str) -> Result<(), CredentialError> {
        check_id(provider)?;
        let key = clean_key(key)?;
        let mut keys = self.load()?;
        keys.insert(provider.to_owned(), key);
        self.save(&keys)
    }

    /// Whether there was a key to remove.
    pub fn remove(&self, provider: &str) -> Result<bool, CredentialError> {
        let mut keys = self.load()?;
        let had = keys.remove(provider).is_some();
        if had {
            self.save(&keys)?;
        }
        Ok(had)
    }

    /// Which providers have a stored key. Names only, never keys.
    pub fn providers(&self) -> Result<Vec<String>, CredentialError> {
        Ok(self.load()?.into_keys().collect())
    }
}

/// Provider ids become JSON keys and are typed by people.
fn check_id(id: &str) -> Result<(), CredentialError> {
    let ok = !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(CredentialError(
            "a provider id is lowercase letters, digits and -".into(),
        ))
    }
}

/// Pasting adds a trailing newline or space more often than not, so trim. A
/// key with anything else invisible inside is a bad paste, and would otherwise
/// become a mysterious "unauthorized" from the server. The key itself is never
/// quoted in the error.
fn clean_key(raw: &str) -> Result<String, CredentialError> {
    let key = raw.trim();
    if key.is_empty() {
        return Err(CredentialError("the key is empty".into()));
    }
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CredentialError(
            "the key contains spaces or control characters; paste only the key".into(),
        ));
    }
    Ok(key.to_owned())
}

/// Where a key came from, so a user can be told which one is in effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// The variable's name.
    Env(&'static str),
    Stored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Key(Secret, KeySource),
    /// The provider needs no key (a local server).
    NoKeyNeeded,
    /// A key is needed and there is none; the caller says how to add one.
    Missing,
}

/// The key to use for `provider`: the environment first, then the file.
/// `env` is a parameter so tests need not touch the real environment.
pub fn resolve_key(
    provider: &ProviderInfo,
    env: impl Fn(&str) -> Option<String>,
    store: &Credentials,
) -> Result<Resolved, CredentialError> {
    let Some(var) = provider.key_env else {
        return Ok(Resolved::NoKeyNeeded);
    };
    // An empty variable is "unset" to a person, whatever the shell says.
    if let Some(value) = env(var)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    {
        return Ok(Resolved::Key(Secret(value), KeySource::Env(var)));
    }
    Ok(match store.get(provider.id)? {
        Some(key) => Resolved::Key(key, KeySource::Stored),
        None => Resolved::Missing,
    })
}
