use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use forge::providers::catalog::{CATALOG, find};
use forge::providers::credentials::{Credentials, KeySource, Resolved, resolve_key};

const KEY: &str = "sk-test-0123456789abcdef";

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn no_env(_: &str) -> Option<String> {
    None
}

// --- the store ----------------------------------------------------------------

#[test]
fn a_stored_key_comes_back_and_the_file_is_owner_only() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".forge-agent");
    let store = Credentials::in_dir(&dir);
    assert_eq!(store.get("openai").unwrap(), None, "nothing stored yet");

    store.set("openai", KEY).unwrap();
    assert_eq!(store.get("openai").unwrap().unwrap().expose(), KEY);
    #[cfg(unix)]
    {
        assert_eq!(mode(&dir.join("credentials.json")), 0o600);
        assert_eq!(mode(&dir), 0o700);
    }
    // The temp file used to write it does not linger.
    let names: Vec<_> = fs::read_dir(&dir).unwrap().collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

#[test]
fn keys_for_other_providers_survive_a_change_and_a_removal() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    store.set("openai", "aaa").unwrap();
    store.set("groq", "bbb").unwrap();
    store.set("openai", "ccc").unwrap();
    assert_eq!(store.get("openai").unwrap().unwrap().expose(), "ccc");
    assert_eq!(store.providers().unwrap(), ["groq", "openai"]);

    assert!(store.remove("openai").unwrap());
    assert!(!store.remove("openai").unwrap(), "already gone");
    assert_eq!(store.get("groq").unwrap().unwrap().expose(), "bbb");
}

#[test]
fn a_pasted_key_is_trimmed_and_a_bad_paste_is_refused_without_quoting_it() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    store.set("openai", &format!("  {KEY}\r\n")).unwrap();
    assert_eq!(store.get("openai").unwrap().unwrap().expose(), KEY);

    for bad in ["", "   ", "sk-abc def", "sk-abc\ndef", "sk-\u{7}abc"] {
        let error = store.set("groq", bad).unwrap_err().to_string();
        assert!(!error.contains("sk-"), "the error quoted the key: {error}");
    }
    assert_eq!(store.get("groq").unwrap(), None, "nothing half-stored");
}

#[test]
fn provider_ids_that_could_confuse_the_file_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    for bad in ["", "OpenAI", "a b", "../x", "a\"b", &"x".repeat(41)] {
        assert!(store.set(bad, KEY).is_err(), "{bad:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_file_other_users_can_read_is_not_trusted_and_the_fix_is_named() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    store.set("openai", KEY).unwrap();
    let path = home.path().join("credentials.json");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

    for result in [
        store.get("openai").map(|_| ()),
        store.set("groq", "x").map(|_| ()),
        store.providers().map(|_| ()),
    ] {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("chmod 600"), "{error}");
        assert!(!error.contains(KEY));
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        store.get("openai").unwrap().is_some(),
        "fixed, so trusted again"
    );
}

#[cfg(unix)]
#[test]
fn a_damaged_file_is_an_error_that_does_not_quote_its_contents() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("credentials.json");
    fs::write(
        &path,
        format!("{{\"version\":1,\"keys\":{{\"openai\":\"{KEY}\""),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let error = Credentials::in_dir(home.path())
        .get("openai")
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a valid credentials file"), "{error}");
    assert!(!error.contains(KEY), "{error}");
}

#[cfg(unix)]
#[test]
fn a_file_from_a_newer_forge_is_refused_not_overwritten() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("credentials.json");
    fs::write(&path, r#"{"version":2,"keys":{}}"#).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let store = Credentials::in_dir(home.path());
    assert!(
        store
            .set("openai", KEY)
            .unwrap_err()
            .to_string()
            .contains("version 2")
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        r#"{"version":2,"keys":{}}"#
    );
}

#[test]
fn a_failed_write_leaves_the_old_file_whole() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("d");
    let store = Credentials::in_dir(&dir);
    store.set("openai", "old").unwrap();
    // A directory squatting on the temp name makes the write fail midway.
    let temp = dir.join(format!("credentials.json.tmp{}", std::process::id()));
    fs::create_dir(&temp).unwrap();
    assert!(store.set("openai", "new").is_err());
    assert_eq!(store.get("openai").unwrap().unwrap().expose(), "old");
}

#[test]
fn a_secret_never_prints() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    store.set("openai", KEY).unwrap();
    let secret = store.get("openai").unwrap();
    let shown = format!("{secret:?}");
    assert!(!shown.contains("sk-"), "{shown}");
    assert!(shown.contains("redacted"));
}

// --- which key wins -----------------------------------------------------------

fn openai() -> &'static forge::providers::catalog::ProviderInfo {
    find("openai").unwrap()
}

#[test]
fn the_environment_beats_the_file() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    store.set("openai", "from-file").unwrap();
    let env = |name: &str| (name == "OPENAI_API_KEY").then(|| "from-env".to_owned());
    let Resolved::Key(key, source) = resolve_key(openai(), env, &store).unwrap() else {
        panic!("no key")
    };
    assert_eq!(key.expose(), "from-env");
    assert_eq!(source, KeySource::Env("OPENAI_API_KEY"));
}

#[test]
fn the_file_is_used_when_the_variable_is_unset_or_blank() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    store.set("openai", "from-file").unwrap();
    for env in [None, Some("  ")] {
        let lookup = |_: &str| env.map(str::to_owned);
        let Resolved::Key(key, source) = resolve_key(openai(), lookup, &store).unwrap() else {
            panic!("no key")
        };
        assert_eq!((key.expose(), source), ("from-file", KeySource::Stored));
    }
}

#[test]
fn no_key_anywhere_is_missing_and_a_local_server_needs_none() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    assert_eq!(
        resolve_key(openai(), no_env, &store).unwrap(),
        Resolved::Missing
    );
    assert_eq!(
        resolve_key(find("ollama").unwrap(), no_env, &store).unwrap(),
        Resolved::NoKeyNeeded
    );
}

#[test]
fn a_key_stored_for_one_provider_is_never_used_for_another() {
    let home = tempfile::tempdir().unwrap();
    let store = Credentials::in_dir(home.path());
    store.set("openai", "openai-key").unwrap();
    // The thing to prevent: sending one vendor's key to another vendor's host.
    assert_eq!(
        resolve_key(find("groq").unwrap(), no_env, &store).unwrap(),
        Resolved::Missing
    );
}

// --- the catalog --------------------------------------------------------------

#[test]
fn every_catalog_entry_is_well_formed() {
    let mut ids = std::collections::HashSet::new();
    for p in CATALOG {
        assert!(ids.insert(p.id), "duplicate id {}", p.id);
        assert!(
            p.id.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "{}",
            p.id
        );
        assert!(
            !p.base_url.ends_with('/'),
            "{}: the adapter adds the slash",
            p.id
        );
        // A key is sent to this host, so it must be encrypted unless it is
        // this machine.
        assert!(
            p.base_url.starts_with("https://") || p.base_url.starts_with("http://localhost"),
            "{}: {}",
            p.id,
            p.base_url
        );
        if let Some(var) = p.key_env {
            assert!(var.ends_with("_KEY"), "{var}");
        }
    }
    assert_eq!(find("meta").unwrap().key_env, Some("MODEL_API_KEY"));
    assert!(find("nope").is_none());
}
