use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[cfg(unix)]
use forge::providers::selection::Selected;
use forge::providers::selection::Selection;

fn store() -> (tempfile::TempDir, Selection) {
    let home = tempfile::tempdir().unwrap();
    let store = Selection::in_dir(home.path().join(".forge-agent"));
    (home, store)
}

#[test]
fn nothing_is_selected_until_something_is() {
    let (_home, store) = store();
    assert_eq!(store.selected().unwrap(), None);
    assert!(store.verified("openai").unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_selection_persists_and_changing_it_replaces_it() {
    let (home, store) = store();
    store.select("openai", "gpt-a").unwrap();
    store.select("groq", "llama-b").unwrap();
    assert_eq!(
        store.selected().unwrap(),
        Some(Selected {
            provider: "groq".into(),
            model: "llama-b".into()
        })
    );
    // Another handle on the same directory sees it: it is on disk.
    let again = Selection::in_dir(home.path().join(".forge-agent"));
    assert_eq!(again.selected().unwrap().unwrap().model, "llama-b");
    let dir = home.path().join(".forge-agent");
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn proven_models_are_remembered_once_each_in_order() {
    let (_home, store) = store();
    store.record_verified("openai", "m2").unwrap();
    store.record_verified("openai", "m1").unwrap();
    store.record_verified("openai", "m2").unwrap();
    store.record_verified("groq", "g1").unwrap();
    assert_eq!(store.verified("openai").unwrap(), ["m2", "m1"]);
    assert_eq!(store.verified("groq").unwrap(), ["g1"]);
}

#[test]
fn unverifying_drops_only_those_models_for_that_provider_and_keeps_the_selection() {
    let (_home, store) = store();
    for m in ["m1", "m2", "m3"] {
        store.record_verified("openai", m).unwrap();
    }
    store.record_verified("groq", "m2").unwrap();
    store.select("openai", "m2").unwrap();
    store
        .unverify("openai", &["m2".into(), "m3".into()])
        .unwrap();
    assert_eq!(store.verified("openai").unwrap(), ["m1"]);
    assert_eq!(
        store.verified("groq").unwrap(),
        ["m2"],
        "other providers keep theirs"
    );
    assert_eq!(store.selected().unwrap().unwrap().model, "m2");
    store.unverify("nobody", &["x".into()]).unwrap();
}

#[test]
fn forgetting_a_provider_drops_its_proof_and_its_selection_but_not_others() {
    let (_home, store) = store();
    store.record_verified("openai", "m1").unwrap();
    store.record_verified("groq", "g1").unwrap();
    store.select("openai", "m1").unwrap();
    store.forget("openai").unwrap();
    assert!(store.verified("openai").unwrap().is_empty());
    assert_eq!(store.selected().unwrap(), None, "it was the selected one");
    assert_eq!(store.verified("groq").unwrap(), ["g1"]);

    store.select("groq", "g1").unwrap();
    store.forget("openai").unwrap();
    assert!(
        store.selected().unwrap().is_some(),
        "another provider's choice stays"
    );
}

#[test]
fn ids_that_could_break_the_file_or_a_request_are_refused() {
    let (_home, store) = store();
    for (provider, model) in [
        ("", "m"),
        ("OpenAI", "m"),
        ("openai", ""),
        ("openai", "a b"),
        ("openai", "a\nb"),
        ("openai", &"m".repeat(201)),
    ] {
        assert!(
            store.select(provider, model).is_err(),
            "{provider:?} {model:?}"
        );
        assert!(store.record_verified(provider, model).is_err());
    }
    assert_eq!(store.selected().unwrap(), None, "nothing half-saved");
}

#[test]
fn a_damaged_or_newer_file_is_an_error_and_is_not_overwritten() {
    let (home, store) = store();
    let dir = home.path().join(".forge-agent");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("selection.json");
    for text in [
        "{not json",
        r#"{"version":9,"selected":null,"verified":{}}"#,
    ] {
        fs::write(&path, text).unwrap();
        assert!(store.selected().is_err());
        assert!(store.select("openai", "m").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "left alone");
    }
}
