//! A marketplace is a git repository with `.claude-plugin/marketplace.json`
//! listing plugins (shape read from the three real files in
//! `~/.claude/plugins/marketplaces/`). Reading it runs nothing and fetches
//! nothing: it says where each entry's plugin is, and refuses the kinds forge
//! must not follow.

use std::fs;
use std::path::{Path, PathBuf};

use forge::marketplace::{self, Source};
use forge::plugins::Rev;

fn market(dir: &Path, json: &str) {
    let file = dir.join(".claude-plugin/marketplace.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, json).unwrap();
}

fn read(json: &str) -> marketplace::Catalogue {
    let dir = tempfile::tempdir().unwrap();
    market(dir.path(), json);
    marketplace::read(dir.path()).unwrap().expect("a catalogue")
}

const SHA: &str = "faf5305385de8afed9468904e8639be737aff39e";

/// One entry of each shape that exists in the real files.
const REAL_SHAPES: &str = r#"{
  "$schema": "https://anthropic.com/claude-code/marketplace.schema.json",
  "name": "demo-market",
  "description": "Demo",
  "owner": {"name": "Acme", "email": "a@example.com"},
  "renames": {"old": "new"},
  "plugins": [
    {"name": "here-root", "description": "root plugin", "source": "./", "category": "x"},
    {"name": "here-sub", "description": "in a folder", "source": "./plugins/sub"},
    {"name": "pinned-sub", "description": "d", "source": {"source": "git-subdir",
       "url": "https://github.com/o/r.git", "path": "plugins/p", "ref": "main",
       "sha": "faf5305385de8afed9468904e8639be737aff39e"}},
    {"name": "pinned-url", "description": "d", "source": {"source": "url",
       "url": "https://github.com/o/r2.git", "sha": "faf5305385de8afed9468904e8639be737aff39e"}},
    {"name": "branch-only", "description": "d", "source": {"source": "git-subdir",
       "url": "https://github.com/o/r3.git", "path": "p", "ref": "v1.2"}},
    {"name": "github-short", "description": "d", "source": {"source": "github", "repo": "o/r4"}},
    {"name": "xcode", "description": "d", "source": {"source": "command",
       "command": "xcrun agent plugin path --plugin-format claude", "mode": "link"}}
  ]
}"#;

fn source_of<'a>(c: &'a marketplace::Catalogue, name: &str) -> &'a Source {
    &c.entries.iter().find(|e| e.name == name).unwrap_or_else(|| panic!("{name}")).source
}

#[test]
fn it_reads_the_header_and_every_shape_of_entry() {
    let c = read(REAL_SHAPES);
    assert_eq!((c.name.as_str(), c.description.as_str()), ("demo-market", "Demo"));
    assert_eq!(c.owner.as_deref(), Some("Acme"));
    assert_eq!(c.entries.len(), 7);
    assert_eq!(source_of(&c, "here-root"), &Source::Here(PathBuf::new()));
    assert_eq!(source_of(&c, "here-sub"), &Source::Here(PathBuf::from("plugins/sub")));
    assert_eq!(
        source_of(&c, "pinned-sub"),
        &Source::Git {
            url: "https://github.com/o/r.git".into(),
            rev: Rev::Sha(SHA.into()),
            path: Some(PathBuf::from("plugins/p")),
        }
    );
    assert_eq!(
        source_of(&c, "pinned-url"),
        &Source::Git { url: "https://github.com/o/r2.git".into(), rev: Rev::Sha(SHA.into()), path: None }
    );
    assert_eq!(
        source_of(&c, "branch-only"),
        &Source::Git {
            url: "https://github.com/o/r3.git".into(),
            rev: Rev::Branch("v1.2".into()),
            path: Some(PathBuf::from("p")),
        }
    );
    assert_eq!(
        source_of(&c, "github-short"),
        &Source::Git { url: "https://github.com/o/r4.git".into(), rev: Rev::Head, path: None }
    );
    assert_eq!(c.entries[1].description, "in a folder");
}

#[test]
fn a_sha_beats_a_ref_because_it_is_the_exact_thing_that_was_looked_at() {
    let c = read(REAL_SHAPES);
    let Source::Git { rev, .. } = source_of(&c, "pinned-sub") else { panic!() };
    assert_eq!(rev, &Rev::Sha(SHA.into()));
}

#[test]
fn a_command_source_is_refused_whatever_it_says() {
    let c = read(REAL_SHAPES);
    let Source::Refused(why) = source_of(&c, "xcode") else { panic!("{:?}", source_of(&c, "xcode")) };
    assert!(why.contains("program"), "{why}");
}

#[test]
fn sources_that_could_reach_outside_or_run_something_are_refused_with_a_reason() {
    for (source, word) in [
        (r#""../outside""#, "outside"),
        (r#""./a/../../outside""#, "outside"),
        (r#""/etc""#, "./"),
        (r#""plugins/x""#, "./"),
        (r#""./a\\b""#, "outside"),
        (r#"{"source":"url","url":"http://example.com/r.git"}"#, "https"),
        (r#"{"source":"url","url":"git@github.com:o/r.git"}"#, "https"),
        (r#"{"source":"url","url":"https://user:pw@example.com/r.git"}"#, "login"),
        (r#"{"source":"url","url":"https://example.com/r.git","sha":"abc"}"#, "sha"),
        (r#"{"source":"git-subdir","url":"https://example.com/r.git","path":"../x"}"#, "outside"),
        (r#"{"source":"git-subdir","url":"https://example.com/r.git","path":"/abs"}"#, "outside"),
        (r#"{"source":"git-subdir","url":"https://example.com/r.git","ref":"--upload-pack=x"}"#, "ref"),
        (r#"{"source":"github","repo":"o/r/../../x"}"#, "repo"),
        (r#"{"source":"npm","package":"x"}"#, "not supported"),
        (r#"42"#, "not supported"),
    ] {
        let c = read(&format!(
            r#"{{"name":"m","plugins":[{{"name":"p","description":"d","source":{source}}}]}}"#
        ));
        let Source::Refused(why) = &c.entries[0].source else {
            panic!("{source} was accepted: {:?}", c.entries[0].source);
        };
        assert!(why.to_lowercase().contains(word), "{source}: {why}");
    }
}

#[test]
fn an_entry_whose_name_cannot_be_a_plugin_folder_is_listed_but_refused() {
    let c = read(r#"{"name":"m","plugins":[{"name":"Bad Name!","description":"d","source":"./x"},
        {"name":"../evil","description":"d","source":"./x"}]}"#);
    for e in &c.entries {
        assert!(matches!(&e.source, Source::Refused(w) if w.contains("name")), "{e:?}");
    }
}

#[test]
fn missing_fields_do_not_break_it_and_junk_entries_are_skipped() {
    let c = read(r#"{"plugins":[{"name":"a","source":"./a"}, "junk", 7, {"description":"no name","source":"./b"}]}"#);
    assert_eq!(c.name, "");
    assert_eq!(c.entries.len(), 1, "{:?}", c.entries);
    assert_eq!(c.entries[0].description, "");
}

#[test]
fn descriptions_are_one_clean_line() {
    let c = read(
        "{\"name\":\"m\",\"plugins\":[{\"name\":\"a\",\"description\":\"line one\\n\\u001b[31mred\\tand   spaces\",\"source\":\"./a\"}]}",
    );
    let d = &c.entries[0].description;
    assert!(!d.contains('\n') && !d.contains('\u{1b}') && !d.contains("  "), "{d:?}");
}

#[test]
fn no_file_means_not_a_marketplace_and_a_broken_one_is_an_error_not_silence() {
    let dir = tempfile::tempdir().unwrap();
    assert!(marketplace::read(dir.path()).unwrap().is_none());
    market(dir.path(), "{ not json");
    let err = marketplace::read(dir.path()).unwrap_err();
    assert!(err.contains("marketplace.json"), "{err}");
    market(dir.path(), r#"{"name":"m"}"#);
    assert!(marketplace::read(dir.path()).unwrap().unwrap().entries.is_empty());
}

#[test]
fn a_huge_file_or_too_many_entries_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    market(dir.path(), &format!(r#"{{"name":"m","pad":"{}"}}"#, "x".repeat(2 * 1024 * 1024)));
    assert!(marketplace::read(dir.path()).unwrap_err().contains("too big"));
    let many: Vec<String> = (0..1001)
        .map(|i| format!(r#"{{"name":"p{i}","description":"d","source":"./p{i}"}}"#))
        .collect();
    market(dir.path(), &format!(r#"{{"name":"m","plugins":[{}]}}"#, many.join(",")));
    assert!(marketplace::read(dir.path()).unwrap_err().contains("too many"));
}

#[cfg(unix)]
#[test]
fn a_marketplace_file_that_is_a_link_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("m.json"), r#"{"name":"m"}"#).unwrap();
    fs::create_dir_all(dir.path().join(".claude-plugin")).unwrap();
    std::os::unix::fs::symlink(other.path().join("m.json"), dir.path().join(".claude-plugin/marketplace.json")).unwrap();
    assert!(marketplace::read(dir.path()).unwrap().is_none());
}

#[test]
fn a_path_inside_the_marketplace_resolves_and_one_that_leaves_it_does_not() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("plugins/a")).unwrap();
    let got = marketplace::inside(dir.path(), Path::new("plugins/a")).unwrap();
    assert!(got.ends_with("plugins/a"));
    assert_eq!(marketplace::inside(dir.path(), Path::new("")).unwrap(), fs::canonicalize(dir.path()).unwrap());
    assert!(marketplace::inside(dir.path(), Path::new("plugins/missing")).is_err());
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("plugins/leak")).unwrap();
        let err = marketplace::inside(dir.path(), Path::new("plugins/leak")).unwrap_err();
        assert!(err.contains("outside"), "{err}");
    }
}
