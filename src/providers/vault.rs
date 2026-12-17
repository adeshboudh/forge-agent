//! The keys forge holds, one per connected provider: a `SecretStore` for the
//! keys themselves plus a list of provider *names*.
//!
//! Step 2a of docs/notes/keyring.md. Same four calls as the old file-backed
//! `Credentials` (`get`, `set`, `remove`, `providers`), so switching a caller
//! over is a rename. Nothing calls it yet.
//!
//! Why a list of names at all: a secret store answers "the key for X", but
//! Windows and Linux differ on "which providers have one", and `/logout`, the
//! picker and sub-agent profiles all need that. The names are not secret and
//! live in `connected.json`. NAIVE: that file moves into `settings.json` in
//! step 3.
//!
//! The store is the truth, the list is a hint. A crash between "key stored"
//! and "name written" leaves a key the list lacks (`get` still works), and a
//! name whose key was deleted by hand is dropped by `providers`, which asks the
//! store before it answers.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::credentials::{CredentialError, Credentials, Secret};
use super::secret_store::{SecretStore, StoreKind, open_store};
use crate::private_file::write_atomic;

const INDEX: &str = "connected.json";
const LEGACY: &str = "credentials.json";

#[derive(Default, Serialize, Deserialize)]
struct Index {
    providers: Vec<String>,
}

pub struct Vault {
    /// `~/.forge-agent`.
    dir: PathBuf,
    store: Arc<dyn SecretStore>,
    /// With the plaintext file *as* the store, "move it into the store" would
    /// delete the only copy. Migration refuses to run then.
    file_is_store: bool,
}

/// What moving the old plaintext file into the store did.
#[derive(Debug, PartialEq, Eq)]
pub enum Migration {
    /// There was no old file.
    Nothing,
    /// These providers' keys are now in the store, and the file is deleted.
    Moved(Vec<String>),
}

impl Vault {
    pub fn new(dir: impl Into<PathBuf>, store: Arc<dyn SecretStore>) -> Self {
        Self {
            dir: dir.into(),
            store,
            file_is_store: false,
        }
    }

    /// The store `FORGE_SECRET_STORE` names (see `open_store`), read through
    /// the caller's `env` so tests need not touch the real environment.
    pub fn open(dir: impl Into<PathBuf>, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let dir = dir.into();
        let (kind, store) = open_store(&dir, env);
        Self {
            dir,
            store,
            file_is_store: kind == StoreKind::File,
        }
    }

    fn names(&self) -> Vec<String> {
        // A missing or damaged list is an empty one: it is only a hint.
        fs::read(self.dir.join(INDEX))
            .ok()
            .and_then(|b| serde_json::from_slice::<Index>(&b).ok())
            .map(|i| i.providers)
            .unwrap_or_default()
    }

    fn save_names(&self, mut names: Vec<String>) -> Result<(), CredentialError> {
        names.sort();
        names.dedup();
        let body = serde_json::to_vec_pretty(&Index { providers: names })
            .map_err(|_| CredentialError("cannot encode the provider list".into()))?;
        write_atomic(&self.dir, INDEX, &body)
            .map_err(|e| CredentialError(format!("cannot write {INDEX}: {e}")))
    }

    pub fn get(&self, provider: &str) -> Result<Option<Secret>, CredentialError> {
        self.store.get(provider)
    }

    /// Key first, name second: see the module comment for why that order.
    pub fn set(&self, provider: &str, key: &str) -> Result<(), CredentialError> {
        self.store.set(provider, key)?;
        let mut names = self.names();
        names.push(provider.to_owned());
        self.save_names(names)
    }

    /// Whether there was a key to remove.
    pub fn remove(&self, provider: &str) -> Result<bool, CredentialError> {
        let had = self.store.remove(provider)?;
        let names: Vec<String> = self.names().into_iter().filter(|n| n != provider).collect();
        self.save_names(names)?;
        Ok(had)
    }

    /// Providers that have a key, names only. Each listed name is checked
    /// against the store, so a key deleted behind our back is not reported.
    pub fn providers(&self) -> Result<Vec<String>, CredentialError> {
        let mut out = Vec::new();
        for name in self.names() {
            if self.store.get(&name)?.is_some() {
                out.push(name);
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Move keys from the old plaintext `credentials.json` into the store.
    ///
    /// The file is deleted only after every key in it has been written *and
    /// read back equal*. Any failure leaves the file exactly as it was, so a
    /// failed migration loses nothing. A provider that already has a different
    /// key in the store is a conflict: nothing is overwritten and the file
    /// stays, for the person to decide.
    pub fn migrate_legacy_file(&self) -> Result<Migration, CredentialError> {
        let path = self.dir.join(LEGACY);
        if self.file_is_store || !path.exists() {
            return Ok(Migration::Nothing);
        }
        let old = Credentials::in_dir(&self.dir);
        let providers = old.providers()?;
        let mut moved = Vec::new();
        for provider in &providers {
            let Some(key) = old.get(provider)? else {
                continue;
            };
            match self.store.get(provider)? {
                Some(existing) if existing.expose() == key.expose() => {}
                Some(_) => {
                    return Err(CredentialError(format!(
                        "{provider} already has a different key in the secret store; \
                         {LEGACY} was left alone"
                    )));
                }
                None => {
                    self.store.set(provider, key.expose())?;
                    let back = self.store.get(provider)?;
                    if back.as_ref().map(Secret::expose) != Some(key.expose()) {
                        return Err(CredentialError(format!(
                            "the secret store did not keep the {provider} key; \
                             {LEGACY} was left alone"
                        )));
                    }
                }
            }
            moved.push(provider.clone());
        }
        let mut names = self.names();
        names.extend(moved.iter().cloned());
        self.save_names(names)?;
        fs::remove_file(&path).map_err(|e| {
            CredentialError(format!("moved the keys but cannot delete {LEGACY}: {e}"))
        })?;
        Ok(Migration::Moved(moved))
    }
}

impl SecretStore for Vault {
    fn get(&self, provider: &str) -> Result<Option<Secret>, CredentialError> {
        Vault::get(self, provider)
    }

    fn set(&self, provider: &str, key: &str) -> Result<(), CredentialError> {
        Vault::set(self, provider, key)
    }

    fn remove(&self, provider: &str) -> Result<bool, CredentialError> {
        Vault::remove(self, provider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::secret_store::MemoryStore;

    const KEY: &str = "sk-test-0123456789abcdef";

    fn vault() -> (tempfile::TempDir, Arc<MemoryStore>, Vault) {
        let home = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::default());
        let v = Vault::new(home.path(), store.clone());
        (home, store, v)
    }

    #[test]
    fn several_providers_at_once_and_the_list_holds_names_never_keys() {
        let (home, _, v) = vault();
        v.set("openai", KEY).unwrap();
        v.set("groq", "bbb").unwrap();
        assert_eq!(v.providers().unwrap(), ["groq", "openai"]);
        assert_eq!(v.get("groq").unwrap().unwrap().expose(), "bbb");
        let on_disk = fs::read_to_string(home.path().join("connected.json")).unwrap();
        assert!(
            !on_disk.contains(KEY) && !on_disk.contains("bbb"),
            "{on_disk}"
        );

        assert!(v.remove("openai").unwrap());
        assert!(!v.remove("openai").unwrap());
        assert_eq!(v.providers().unwrap(), ["groq"]);
    }

    #[test]
    fn a_name_whose_key_vanished_is_not_reported_and_an_unlisted_key_still_works() {
        let (_h, store, v) = vault();
        v.set("openai", KEY).unwrap();
        store.remove("openai").unwrap(); // deleted behind our back
        assert!(v.providers().unwrap().is_empty());
        store.set("groq", "bbb").unwrap(); // stored, never listed
        assert_eq!(v.get("groq").unwrap().unwrap().expose(), "bbb");
    }

    fn legacy(home: &std::path::Path, pairs: &[(&str, &str)]) {
        let old = Credentials::in_dir(home);
        for (p, k) in pairs {
            old.set(p, k).unwrap();
        }
    }

    #[test]
    fn migration_moves_every_key_then_deletes_the_plaintext_file() {
        let (home, _, v) = vault();
        assert_eq!(v.migrate_legacy_file().unwrap(), Migration::Nothing);
        legacy(home.path(), &[("openai", KEY), ("groq", "bbb")]);
        let done = v.migrate_legacy_file().unwrap();
        assert_eq!(done, Migration::Moved(vec!["groq".into(), "openai".into()]));
        assert!(!home.path().join("credentials.json").exists());
        assert_eq!(v.get("openai").unwrap().unwrap().expose(), KEY);
        assert_eq!(v.providers().unwrap(), ["groq", "openai"]);
        assert_eq!(v.migrate_legacy_file().unwrap(), Migration::Nothing, "once");
    }

    #[test]
    fn a_different_key_already_in_the_store_stops_the_migration_and_keeps_the_file() {
        let (home, store, v) = vault();
        store.set("openai", "newer").unwrap();
        legacy(home.path(), &[("openai", KEY)]);
        let err = v.migrate_legacy_file().unwrap_err();
        assert!(
            err.0.contains("different key") && !err.0.contains(KEY),
            "{err}"
        );
        assert!(home.path().join("credentials.json").exists());
        assert_eq!(v.get("openai").unwrap().unwrap().expose(), "newer");
    }

    #[test]
    fn with_the_file_as_the_store_migration_does_nothing_and_keeps_the_file() {
        let home = tempfile::tempdir().unwrap();
        legacy(home.path(), &[("openai", KEY)]);
        let v = Vault::open(home.path(), &|_| Some("file".into()));
        assert_eq!(v.migrate_legacy_file().unwrap(), Migration::Nothing);
        assert_eq!(v.get("openai").unwrap().unwrap().expose(), KEY);
    }

    /// A store that accepts writes and forgets them: the read-back must catch it.
    struct Forgetful;
    impl SecretStore for Forgetful {
        fn get(&self, _: &str) -> Result<Option<Secret>, CredentialError> {
            Ok(None)
        }
        fn set(&self, _: &str, _: &str) -> Result<(), CredentialError> {
            Ok(())
        }
        fn remove(&self, _: &str) -> Result<bool, CredentialError> {
            Ok(false)
        }
    }

    #[test]
    fn a_store_that_does_not_keep_the_key_never_costs_the_plaintext_file() {
        let home = tempfile::tempdir().unwrap();
        legacy(home.path(), &[("openai", KEY)]);
        let v = Vault::new(home.path(), Arc::new(Forgetful));
        assert!(v.migrate_legacy_file().is_err());
        assert_eq!(
            Credentials::in_dir(home.path())
                .get("openai")
                .unwrap()
                .unwrap()
                .expose(),
            KEY,
            "the file still has the key"
        );
    }
}
