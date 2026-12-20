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
    for (name, text) in [
        ("settings.json", "{not json"),
        (
            "settings.json",
            r#"{"selected":{"provider":"openai","model":"a b"}}"#,
        ),
        ("state.json", "{not json"),
        ("state.json", r#"{"version":9,"verified":{}}"#),
    ] {
        let path = dir.join(name);
        let _ = fs::remove_file(dir.join("settings.json"));
        let _ = fs::remove_file(dir.join("state.json"));
        fs::write(&path, text).unwrap();
        let broken = if name == "settings.json" {
            store.selected().is_err() && store.select("openai", "m").is_err()
        } else {
            store.verified("openai").is_err() && store.record_verified("openai", "m").is_err()
        };
        assert!(broken, "{name}: {text}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "left alone");
    }
}

#[test]
fn what_a_person_wrote_in_settings_survives_a_rewrite() {
    let (home, store) = store();
    let dir = home.path().join(".forge-agent");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("settings.json"),
        r#"{"note":"mine","later":{"a":[1,2]},"selected":{"provider":"groq","model":"g1"}}"#,
    )
    .unwrap();
    assert_eq!(store.selected().unwrap().unwrap().model, "g1");
    store.select("openai", "m1").unwrap();
    let text = fs::read_to_string(dir.join("settings.json")).unwrap();
    assert!(
        text.contains(r#""note": "mine""#) && text.contains(r#""later""#),
        "{text}"
    );
    // Forgetting the selected provider removes `selected` and still keeps the rest.
    store.forget("openai").unwrap();
    let text = fs::read_to_string(dir.join("settings.json")).unwrap();
    assert!(
        !text.contains("selected") && text.contains("mine"),
        "{text}"
    );
}

#[test]
fn the_proof_list_is_not_in_the_settings_file() {
    let (home, store) = store();
    store.record_verified("openai", "m1").unwrap();
    store.select("openai", "m1").unwrap();
    let dir = home.path().join(".forge-agent");
    let settings = fs::read_to_string(dir.join("settings.json")).unwrap();
    let state = fs::read_to_string(dir.join("state.json")).unwrap();
    assert!(settings.contains("selected") && !settings.contains("verified"));
    assert!(state.contains("verified") && !state.contains("selected"));
}

#[test]
fn an_old_selection_file_is_split_once_and_then_gone() {
    let (home, store) = store();
    let dir = home.path().join(".forge-agent");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("selection.json"),
        r#"{"version":1,"selected":{"provider":"meta","model":"muse-ember-1.1"},"verified":{"meta":["muse-ember-1.1"]}}"#,
    )
    .unwrap();
    // Any read does it, and it keeps everything.
    assert_eq!(store.verified("meta").unwrap(), ["muse-ember-1.1"]);
    assert_eq!(store.selected().unwrap().unwrap().model, "muse-ember-1.1");
    assert!(!dir.join("selection.json").exists());
    assert!(dir.join("settings.json").is_file() && dir.join("state.json").is_file());
}

#[test]
fn an_old_file_that_is_damaged_is_not_deleted_by_the_migration() {
    let (home, store) = store();
    let dir = home.path().join(".forge-agent");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("selection.json"), "{not json").unwrap();
    assert!(store.selected().is_err());
    assert_eq!(
        fs::read_to_string(dir.join("selection.json")).unwrap(),
        "{not json"
    );
    assert!(!dir.join("settings.json").exists());
}

#[test]
fn settings_that_already_exist_are_not_replaced_by_an_old_file() {
    let (home, store) = store();
    let dir = home.path().join(".forge-agent");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("settings.json"),
        r#"{"selected":{"provider":"groq","model":"g1"}}"#,
    )
    .unwrap();
    fs::write(
        dir.join("selection.json"),
        r#"{"version":1,"selected":{"provider":"meta","model":"old"},"verified":{}}"#,
    )
    .unwrap();
    assert_eq!(store.selected().unwrap().unwrap().model, "g1");
    assert!(
        dir.join("selection.json").exists(),
        "not ours to remove once settings exist"
    );
}

#[test]
fn the_header_shows_the_workspace_until_it_is_turned_off_and_other_keys_survive() {
    let (home, store) = store();
    assert!(store.show_workspace(), "on when nothing says otherwise");
    let dir = home.path().join(".forge-agent");
    store.select("openai", "gpt-a").unwrap();
    // A key forge does not know, written by hand, must survive the rewrite.
    let file = dir.join("settings.json");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    json["note"] = "mine".into();
    fs::write(&file, json.to_string()).unwrap();

    store.set_show_workspace(false).unwrap();
    assert!(!Selection::in_dir(&dir).show_workspace());
    let kept = fs::read_to_string(&file).unwrap();
    assert!(
        kept.contains("\"note\"") && kept.contains("gpt-a"),
        "{kept}"
    );
    store.set_show_workspace(true).unwrap();
    assert!(Selection::in_dir(&dir).show_workspace());
}
