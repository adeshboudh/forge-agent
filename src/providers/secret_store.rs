//! Where an API key lives between runs, behind one small interface.
//!
//! Step 1 of replacing the plaintext `credentials.json` (docs/notes/keyring.md).
//! Nothing calls this yet: `Credentials` is still what `/connect` uses.
//!
//! Python anchor: `SecretStore` is a `typing.Protocol`, `KeyringStore` is what
//! Python's `keyring` package does, `MemoryStore` is the test double.
//!
//! The real store is the OS's own: Windows Credential Manager, or the Secret
//! Service on Linux (GNOME Keyring, KWallet), through the `keyring` crate. The
//! key is encrypted at rest and handed out per login session. It does *not*
//! stop other programs running as you from asking for it.
//!
//! One entry per provider: service `forge-agent`, account = the provider id.
//! There is deliberately no "list providers": the stores differ in whether
//! they can enumerate, so the set of connected providers is kept elsewhere
//! (settings.json, a later step), as names only.
//!
//! When no store is reachable (a headless box, a locked keyring) this says so
//! in the error. It never falls back to a file by itself: a silent downgrade
//! to plaintext is the thing this replaces.
//!
//! Care with `keyring::Error`: `BadEncoding` and `BadDataFormat` carry the
//! stored bytes, so no error here is built by formatting one.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use super::catalog::valid_id;
use super::credentials::{CredentialError, Credentials, Secret, clean_key};

const SERVICE: &str = "forge-agent";

pub trait SecretStore: Send + Sync {
    /// `Ok(None)` is "no key stored", not an error.
    fn get(&self, provider: &str) -> Result<Option<Secret>, CredentialError>;
    fn set(&self, provider: &str, key: &str) -> Result<(), CredentialError>;
    /// Whether there was a key to remove.
    fn remove(&self, provider: &str) -> Result<bool, CredentialError>;
}

fn check_provider(provider: &str) -> Result<(), CredentialError> {
    if valid_id(provider) {
        Ok(())
    } else {
        Err(CredentialError(
            "a provider id is lowercase letters, digits and -".into(),
        ))
    }
}

/// The operating system's secret store.
///
/// These calls block (on Linux they talk D-Bus to the keyring daemon), so an
/// async caller wraps them in `spawn_blocking`, like any other blocking call.
pub struct KeyringStore {
    service: String,
}

impl KeyringStore {
    pub fn new() -> Self {
        Self::with_service(SERVICE)
    }

    /// A different service name, so a test never touches a real forge key.
    pub fn with_service(service: &str) -> Self {
        Self {
            service: service.to_owned(),
        }
    }

    fn entry(&self, provider: &str) -> Result<keyring::Entry, CredentialError> {
        check_provider(provider)?;
        keyring::Entry::new(&self.service, provider).map_err(|e| unavailable(&e))
    }
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self::new()
    }
}

/// A fixed sentence per kind of failure; see the module comment for why the
/// error is never formatted.
fn unavailable(error: &keyring::Error) -> CredentialError {
    use keyring::Error as E;
    let why = match error {
        E::NoDefaultStore | E::NotSupportedByStore(_) => {
            "no secret store on this system (on Linux, GNOME Keyring or KWallet must be running)"
        }
        E::NoStorageAccess(_) => "the secret store is locked or refused access",
        E::PlatformFailure(_) => "the secret store failed",
        E::Ambiguous(_) => "several entries match this provider; remove the extras by hand",
        E::BadEncoding(_) | E::BadDataFormat(..) | E::BadStoreFormat(_) => {
            "the stored entry is not a key forge wrote"
        }
        E::TooLong(..) | E::Invalid(..) => "the secret store refused this entry",
        E::NoEntry => "no key stored",
        _ => "the secret store reported an error",
    };
    CredentialError(why.into())
}

impl SecretStore for KeyringStore {
    fn get(&self, provider: &str) -> Result<Option<Secret>, CredentialError> {
        match self.entry(provider)?.get_password() {
            Ok(key) => Ok(Some(Secret::new(key))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(unavailable(&e)),
        }
    }

    fn set(&self, provider: &str, key: &str) -> Result<(), CredentialError> {
        let key = clean_key(key)?;
        self.entry(provider)?
            .set_password(&key)
            .map_err(|e| unavailable(&e))
    }

    fn remove(&self, provider: &str) -> Result<bool, CredentialError> {
        match self.entry(provider)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(unavailable(&e)),
        }
    }
}

/// Keeps keys in memory only. For tests, and for a session where the person
/// chose not to store anything: the key dies with the process.
#[derive(Default)]
pub struct MemoryStore {
    keys: Mutex<BTreeMap<String, String>>,
}

impl SecretStore for MemoryStore {
    fn get(&self, provider: &str) -> Result<Option<Secret>, CredentialError> {
        check_provider(provider)?;
        let keys = self.keys.lock().unwrap();
        Ok(keys.get(provider).cloned().map(Secret::new))
    }

    fn set(&self, provider: &str, key: &str) -> Result<(), CredentialError> {
        check_provider(provider)?;
        let key = clean_key(key)?;
        self.keys.lock().unwrap().insert(provider.to_owned(), key);
        Ok(())
    }

    fn remove(&self, provider: &str) -> Result<bool, CredentialError> {
        check_provider(provider)?;
        Ok(self.keys.lock().unwrap().remove(provider).is_some())
    }
}

/// The old plaintext file is a store too, kept as an explicit opt-in
/// (`FORGE_SECRET_STORE=file`) for a machine with no secret store. It still
/// enforces owner-only permissions on read.
impl SecretStore for Credentials {
    fn get(&self, provider: &str) -> Result<Option<Secret>, CredentialError> {
        check_provider(provider)?;
        Credentials::get(self, provider)
    }

    fn set(&self, provider: &str, key: &str) -> Result<(), CredentialError> {
        Credentials::set(self, provider, key)
    }

    fn remove(&self, provider: &str) -> Result<bool, CredentialError> {
        check_provider(provider)?;
        Credentials::remove(self, provider)
    }
}

/// Which store a process uses; chosen by `FORGE_SECRET_STORE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    /// The operating system's. The default.
    Os,
    /// `~/.forge-agent/credentials.json`, plaintext, owner only. Opt-in.
    File,
    /// This process's memory, per forge directory: nothing survives. Tests,
    /// and a person who wants nothing stored.
    Memory,
}

/// One memory store per directory, shared by every `open_store` in the
/// process, because callers open the store afresh for each operation.
fn memory_for(dir: &Path) -> Arc<MemoryStore> {
    static ALL: OnceLock<Mutex<HashMap<PathBuf, Arc<MemoryStore>>>> = OnceLock::new();
    let mut all = ALL.get_or_init(Default::default).lock().unwrap();
    all.entry(dir.to_owned()).or_default().clone()
}

/// An unknown value is the OS store, the safe default: a typo must not be
/// able to pick the plaintext file.
pub fn open_store(
    dir: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> (StoreKind, Arc<dyn SecretStore>) {
    match env("FORGE_SECRET_STORE").as_deref().map(str::trim) {
        Some("file") => (StoreKind::File, Arc::new(Credentials::in_dir(dir))),
        Some("memory") => (StoreKind::Memory, memory_for(dir)),
        _ => (StoreKind::Os, Arc::new(KeyringStore::new())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk-test-0123456789abcdef";

    /// The behaviour every store must have, run against each implementation.
    fn contract(store: &dyn SecretStore) {
        assert_eq!(store.get("openai").unwrap(), None, "nothing stored yet");
        store.set("openai", &format!("  {KEY}\r\n")).unwrap();
        store.set("groq", "bbb").unwrap();
        assert_eq!(
            store.get("openai").unwrap().unwrap().expose(),
            KEY,
            "trimmed"
        );
        store.set("openai", "ccc").unwrap();
        assert_eq!(store.get("openai").unwrap().unwrap().expose(), "ccc");
        assert!(store.remove("openai").unwrap());
        assert!(!store.remove("openai").unwrap(), "already gone");
        assert_eq!(
            store.get("groq").unwrap().unwrap().expose(),
            "bbb",
            "others stay"
        );
        assert!(
            store.set("openai", "has space").is_err(),
            "bad paste refused"
        );
        let refused = store.set("Bad Id", KEY).unwrap_err();
        assert!(!refused.0.contains(KEY));
        assert!(store.get("../x").is_err());
        store.remove("groq").unwrap();
    }

    #[test]
    fn the_plaintext_file_keeps_the_contract_too() {
        let dir = tempfile::tempdir().unwrap();
        contract(&Credentials::in_dir(dir.path()));
    }

    #[test]
    fn only_the_words_file_and_memory_leave_the_os_store() {
        let dir = Path::new("/x");
        let kind = |v: Option<&'static str>| open_store(dir, &move |_| v.map(String::from)).0;
        assert_eq!(kind(None), StoreKind::Os);
        assert_eq!(kind(Some("file")), StoreKind::File);
        assert_eq!(kind(Some("memory")), StoreKind::Memory);
        assert_eq!(
            kind(Some("fle")),
            StoreKind::Os,
            "a typo is the safe default"
        );
    }

    #[test]
    fn memory_stores_are_per_directory_and_shared_within_one() {
        let env = |_: &str| Some("memory".to_owned());
        let (_, a1) = open_store(Path::new("/mem-a"), &env);
        let (_, a2) = open_store(Path::new("/mem-a"), &env);
        let (_, b) = open_store(Path::new("/mem-b"), &env);
        a1.set("openai", "k1").unwrap();
        assert_eq!(a2.get("openai").unwrap().unwrap().expose(), "k1");
        assert_eq!(b.get("openai").unwrap(), None);
    }

    #[test]
    fn the_memory_store_keeps_the_contract() {
        contract(&MemoryStore::default());
    }

    /// Talks to the real OS store, so it is not part of a plain `cargo test`
    /// (CI has no keyring). Run it where one exists:
    /// `cargo test secret_store -- --ignored`
    #[test]
    #[ignore = "needs a running secret store"]
    fn the_os_store_keeps_the_contract() {
        contract(&KeyringStore::with_service("forge-agent-test"));
    }
}
