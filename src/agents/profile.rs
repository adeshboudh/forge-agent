//! Profiles: the person's description of a kind of sub-agent
//! (docs/notes/subagents.md). The main agent chooses a profile by name and can
//! neither create nor change one.
//!
//! A profile is a Markdown file, `<name>.md`, in `~/.forge-agent/agents/`:
//!
//! ```text
//! ---
//! description: Reads code and reports problems; changes nothing.
//! model: openrouter/anthropic/claude-sonnet-5-5
//! tools: read_file, grep, find_files
//! ---
//! You review code. Report what is wrong and where, briefly.
//! ```
//!
//! With `harness:` it is an *external* agent (another program), otherwise a
//! *native* one (forge's own loop):
//!
//! ```text
//! ---
//! description: Asks Codex for a second opinion.
//! harness: codex
//! ---
//! ```
//!
//! **Only the user's own folder is read, never the project's.** A project comes
//! from a repository the person may not have written; a profile there could
//! hand the model a launcher for any program, or send the person's code to a
//! provider the repository chose. Skills load project files unasked and say so
//! in a comment; profiles must not (Gemini CLI skips project skills until the
//! folder is trusted). A trust step is the way to ever allow project profiles.
//!
//! This module only reads and checks files. It starts nothing, and it does not
//! know which tools exist or which are safe: `tools` is checked later, against
//! the tools the parent actually has, when a profile is used.
//!
//! NAIVE: not YAML. `key: value` lines only, lists written with commas, no
//! multi-line values. skills.rs makes the same choice. Unlike skills, an
//! unknown key is an error here: `modle: ...` ignored would quietly run the
//! agent on the parent's model, which is the opposite of what was asked.
//! NAIVE: custom commands (any program, not one of the three known harnesses)
//! are refused until the launcher exists, because a profile for one has to say
//! how to run it headlessly and the format for that is not designed yet.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::{Harness, KNOWN};
use crate::providers::catalog;
use crate::security::paths::is_secret;
use crate::skills::is_name;

const DIR: &str = "agents";
const MAX_PROFILES: usize = 30;
/// A profile file is a few lines of settings and a short prompt.
const MAX_FILE: usize = 20_000;
const MAX_DESCRIPTION: usize = 200;
const MAX_MODEL: usize = 200;
const MAX_TOOLS: usize = 40;

/// `provider/model`: the form opencode uses, and the only one of the three
/// harnesses we read about whose model string can name a vendor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Forge's own loop.
    Native {
        /// `None`: the main agent's own model.
        model: Option<ModelRef>,
        /// `None`: the default set, which is read-only.
        tools: Option<Vec<String>>,
    },
    /// Another program, run headlessly.
    External {
        harness: &'static Harness,
        /// Passed to the harness as it spells models (an alias for Claude
        /// Code, a name for Codex, `provider/model` for OpenCode), so it is
        /// only checked to be one plain word. `None`: the harness's default.
        model: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    /// What the main agent reads when choosing.
    pub description: String,
    /// The text after the header: the agent's own instructions.
    pub instructions: String,
    pub kind: Kind,
    pub path: PathBuf,
}

/// A file that is not a profile, and why. Reported, not hidden: a profile that
/// silently does not load looks, to the person, like one that was ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub file: PathBuf,
    pub reason: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Loaded {
    /// Sorted by name.
    pub profiles: Vec<Profile>,
    pub problems: Vec<Problem>,
}

/// Where a person's profiles live.
pub fn user_dir(home: &Path) -> PathBuf {
    in_forge_dir(&home.join(".forge-agent"))
}

/// The same folder, given forge's own folder (`~/.forge-agent`).
pub fn in_forge_dir(forge_dir: &Path) -> PathBuf {
    forge_dir.join(DIR)
}

/// Read every `<name>.md` in `dir`. A missing folder is no profiles, not an
/// error; one bad file does not hide the good ones.
pub fn load(dir: &Path) -> Loaded {
    let mut loaded = Loaded::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return loaded;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    files.sort();
    for path in files {
        if loaded.profiles.len() >= MAX_PROFILES {
            loaded.problems.push(Problem {
                file: path,
                reason: format!("more than {MAX_PROFILES} profiles; this one is not loaded"),
            });
            continue;
        }
        match read(&path) {
            Ok(profile) => loaded.profiles.push(profile),
            Err(reason) => loaded.problems.push(Problem { file: path, reason }),
        }
    }
    loaded
}

fn read(path: &Path) -> Result<Profile, String> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| is_name(s))
        .ok_or("the file name must be lowercase letters, digits, - and _, then .md")?
        .to_owned();
    let text = read_text(path)?;
    parse(&name, &text, path)
}

/// The file's text, if it is a plain file of reasonable size that is not a
/// credential. Checked on where the path really leads: the person may link a
/// profile in from elsewhere, but not to a secrets file, whose contents would
/// otherwise become a prompt sent to a provider.
fn read_text(path: &Path) -> Result<String, String> {
    let real = path
        .canonicalize()
        .map_err(|e| format!("cannot read: {e}"))?;
    if is_secret(&real) {
        return Err("it leads to a secrets file, so it is not read".into());
    }
    let meta = fs::metadata(&real).map_err(|e| format!("cannot read: {e}"))?;
    // Before opening: opening a named pipe waits for a writer.
    if !meta.is_file() {
        return Err("it is not a regular file".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(&real)
        .and_then(|f| f.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("cannot read: {e}"))?;
    if bytes.len() > MAX_FILE {
        return Err(format!("larger than {MAX_FILE} bytes"));
    }
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_owned())?;
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}

fn parse(name: &str, text: &str, path: &Path) -> Result<Profile, String> {
    let (header, body) = split(text)?;
    let mut fields = fields(&header)?;
    let mut take = |key: &str| fields.remove(key);

    let description = take("description").ok_or(
        "it needs a `description:` line, which is what the main agent reads when choosing",
    )?;
    if description.is_empty() || description.chars().count() > MAX_DESCRIPTION {
        return Err(format!(
            "`description:` must be 1-{MAX_DESCRIPTION} characters"
        ));
    }
    let model = take("model");
    let tools = take("tools");
    let kind = match take("harness") {
        Some(harness) => {
            if tools.is_some() {
                return Err("`tools:` is for native profiles; an external agent has its own tools and is held to the posture forge starts it with".into());
            }
            Kind::External {
                harness: harness_named(&harness)?,
                model: model.map(|m| plain_model(&m)).transpose()?,
            }
        }
        None => Kind::Native {
            model: model.map(|m| model_ref(&m)).transpose()?,
            tools: tools.map(|t| tool_list(&t)).transpose()?,
        },
    };
    if let Some(key) = fields.keys().next() {
        return Err(format!(
            "unknown line `{key}:`. The lines are description, model, tools and harness"
        ));
    }
    Ok(Profile {
        name: name.to_owned(),
        description,
        instructions: body.trim().to_owned(),
        kind,
        path: path.to_owned(),
    })
}

/// The header lines and the text after them.
fn split(text: &str) -> Result<(Vec<&str>, String), String> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Err(
            "it must start with a `---` line, then `description:` and the other lines, then `---`"
                .into(),
        );
    }
    let mut header = Vec::new();
    for line in lines.by_ref() {
        if line.trim() == "---" {
            let body: Vec<&str> = lines.collect();
            return Ok((header, body.join("\n")));
        }
        header.push(line);
    }
    Err("the header is not closed: it needs a second `---` line".into())
}

/// `key: value` lines. Blank lines and `#` comments are skipped; a key given
/// twice is an error, since one of the two would silently win.
fn fields(header: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let mut found = BTreeMap::new();
    for line in header {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| format!("`{line}` is not a `key: value` line"))?;
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(format!(
                "`{key}` is not a line name (they are lowercase words)"
            ));
        }
        let value = unquote(value.trim());
        if value.chars().any(char::is_control) {
            return Err(format!("`{key}:` has a control character in it"));
        }
        if found.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(format!("`{key}:` is given twice"));
        }
    }
    Ok(found)
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|v| v.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

fn harness_named(name: &str) -> Result<&'static Harness, String> {
    KNOWN.iter().find(|h| h.command == name).ok_or_else(|| {
        let known: Vec<&str> = KNOWN.iter().map(|h| h.command).collect();
        format!(
            "`harness: {name}` is not one forge knows how to run ({}). Other programs need a \
             custom command, which is not supported yet",
            known.join(", ")
        )
    })
}

fn model_ref(value: &str) -> Result<ModelRef, String> {
    let (provider, model) = value.split_once('/').ok_or_else(|| {
        format!("`model: {value}` should be `provider/model`, like `openrouter/anthropic/claude-sonnet-5-5`")
    })?;
    if catalog::find(provider).is_none() {
        return Err(format!(
            "`{provider}` is not a provider forge knows (see /connect)"
        ));
    }
    Ok(ModelRef {
        provider: provider.to_owned(),
        model: plain_model(model)?,
    })
}

/// A model id goes into a request body or a command line: no spaces, no
/// control characters, not empty, not huge.
fn plain_model(value: &str) -> Result<String, String> {
    let sound = !value.is_empty()
        && value.len() <= MAX_MODEL
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        // A model starting with `-` would be read by a program as a flag.
        && !value.starts_with('-');
    if sound {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "`model: {value}` should be one word of at most {MAX_MODEL} characters, not starting with `-`"
        ))
    }
}

fn tool_list(value: &str) -> Result<Vec<String>, String> {
    let mut tools: Vec<String> = Vec::new();
    for name in value.split(',').map(str::trim) {
        if !is_name(name) {
            return Err(format!(
                "`tools:` is a comma-separated list of tool names; `{name}` is not one"
            ));
        }
        if !tools.iter().any(|t| t == name) {
            tools.push(name.to_owned());
        }
    }
    if tools.len() > MAX_TOOLS {
        return Err(format!("`tools:` lists more than {MAX_TOOLS} tools"));
    }
    Ok(tools)
}

/// The listing `forge agents` prints under the harnesses.
pub fn table(loaded: &Loaded, dir: &Path) -> String {
    let mut out = String::new();
    if loaded.profiles.is_empty() && loaded.problems.is_empty() {
        out.push_str(&format!(
            "no profiles. Put <name>.md files in {}\n",
            dir.display()
        ));
        return out;
    }
    for p in &loaded.profiles {
        let how = match &p.kind {
            Kind::Native { model: Some(m), .. } => format!("native   {}/{}", m.provider, m.model),
            Kind::Native { model: None, .. } => "native   (main agent's model)".to_owned(),
            Kind::External { harness, .. } => format!("external {}", harness.command),
        };
        out.push_str(&format!("{:<14} {how}\n", p.name));
    }
    for problem in &loaded.problems {
        let name = problem
            .file
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        out.push_str(&format!("not loaded: {name}: {}\n", problem.reason));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    fn only(files: &[(&str, &str)]) -> Result<Profile, String> {
        let dir = dir_with(files);
        let mut loaded = load(dir.path());
        match loaded.profiles.pop() {
            Some(p) => Ok(p),
            None => Err(loaded.problems.pop().expect("a problem").reason),
        }
    }

    const NATIVE: &str = "---\ndescription: Reviews code.\nmodel: openrouter/anthropic/claude-sonnet-5-5\ntools: read_file, grep, grep\n---\nBe brief.\n";

    #[test]
    fn a_native_profile_is_read_with_its_model_tools_and_instructions() {
        let p = only(&[("reviewer.md", NATIVE)]).unwrap();
        assert_eq!(p.name, "reviewer");
        assert_eq!(p.description, "Reviews code.");
        assert_eq!(p.instructions, "Be brief.");
        assert_eq!(
            p.kind,
            Kind::Native {
                model: Some(ModelRef {
                    // Only the first slash divides provider from model:
                    // OpenRouter's own ids have one in them.
                    provider: "openrouter".into(),
                    model: "anthropic/claude-sonnet-5-5".into()
                }),
                // The repeated name is dropped, the order kept.
                tools: Some(vec!["read_file".into(), "grep".into()]),
            }
        );
    }

    #[test]
    fn with_no_model_or_tools_a_native_profile_asks_for_the_defaults() {
        let p = only(&[("plain.md", "---\ndescription: Anything.\n---\n")]).unwrap();
        assert_eq!(
            p.kind,
            Kind::Native {
                model: None,
                tools: None
            }
        );
        assert_eq!(p.instructions, "");
    }

    #[test]
    fn an_external_profile_names_one_of_the_known_harnesses() {
        let p = only(&[(
            "second-opinion.md",
            "---\ndescription: Asks Codex.\nharness: codex\nmodel: gpt-5\n---\n",
        )])
        .unwrap();
        let Kind::External { harness, model } = p.kind else {
            panic!("external")
        };
        assert_eq!(harness.command, "codex");
        assert_eq!(model.as_deref(), Some("gpt-5"));
    }

    #[test]
    fn a_program_forge_cannot_run_is_refused_with_the_ones_it_can() {
        let reason = only(&[("x.md", "---\ndescription: d\nharness: rm\n---\n")]).unwrap_err();
        assert!(reason.contains("claude, codex, opencode"), "{reason}");
        assert!(reason.contains("not supported yet"), "{reason}");
    }

    #[test]
    fn a_misspelt_line_is_an_error_not_a_quiet_default() {
        // `modle` ignored would run on the main agent's model without a word.
        let reason = only(&[(
            "x.md",
            "---\ndescription: d\nmodle: anthropic/claude-sonnet-5-5\n---\n",
        )])
        .unwrap_err();
        assert!(reason.contains("unknown line `modle:`"), "{reason}");
    }

    #[test]
    fn a_line_given_twice_is_an_error() {
        let reason = only(&[("x.md", "---\ndescription: a\ndescription: b\n---\n")]).unwrap_err();
        assert!(reason.contains("given twice"), "{reason}");
    }

    #[test]
    fn the_model_must_name_a_provider_forge_knows() {
        let no_slash = only(&[("x.md", "---\ndescription: d\nmodel: sonnet\n---\n")]).unwrap_err();
        assert!(no_slash.contains("provider/model"), "{no_slash}");
        let unknown =
            only(&[("x.md", "---\ndescription: d\nmodel: nowhere/m\n---\n")]).unwrap_err();
        assert!(unknown.contains("not a provider forge knows"), "{unknown}");
    }

    #[test]
    fn a_model_that_a_program_could_read_as_a_flag_or_a_second_argument_is_refused() {
        for bad in [
            "--dangerously-bypass-approvals-and-sandbox",
            "a b",
            "x\u{7}y",
        ] {
            let text = format!("---\ndescription: d\nharness: codex\nmodel: {bad}\n---\n");
            assert!(only(&[("x.md", &text)]).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn tools_belong_to_native_profiles_only() {
        let reason = only(&[(
            "x.md",
            "---\ndescription: d\nharness: claude\ntools: grep\n---\n",
        )])
        .unwrap_err();
        assert!(reason.contains("native profiles"), "{reason}");
        let junk = only(&[("x.md", "---\ndescription: d\ntools: grep, ../x\n---\n")]).unwrap_err();
        assert!(junk.contains("not one"), "{junk}");
    }

    #[test]
    fn the_header_and_description_are_required() {
        assert!(
            only(&[("x.md", "no header\n")])
                .unwrap_err()
                .contains("must start with")
        );
        assert!(
            only(&[("x.md", "---\ndescription: d\n")])
                .unwrap_err()
                .contains("not closed")
        );
        assert!(
            only(&[("x.md", "---\nmodel: a/b\n---\n")])
                .unwrap_err()
                .contains("description")
        );
        let long = format!("---\ndescription: {}\n---\n", "x".repeat(201));
        assert!(only(&[("x.md", &long)]).unwrap_err().contains("1-200"));
    }

    #[test]
    fn quotes_comments_blank_lines_a_bom_and_windows_line_ends_are_fine() {
        let text = "\u{feff}---\r\n# who this is for\r\ndescription: \"Reviews: code.\"\r\n\r\n---\r\nBody\r\n";
        let p = only(&[("x.md", text)]).unwrap();
        assert_eq!(p.description, "Reviews: code.");
        assert_eq!(p.instructions, "Body");
    }

    #[test]
    fn a_bad_file_does_not_hide_the_good_ones_and_is_reported() {
        let dir = dir_with(&[
            ("good.md", "---\ndescription: ok\n---\n"),
            ("broken.md", "nothing here\n"),
            ("Bad-Name.md", "---\ndescription: d\n---\n"),
            ("notes.txt", "not a profile, not mentioned"),
        ]);
        let loaded = load(dir.path());
        assert_eq!(loaded.profiles.len(), 1);
        assert_eq!(loaded.profiles[0].name, "good");
        let mut broken: Vec<String> = loaded
            .problems
            .iter()
            .map(|p| p.file.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        broken.sort();
        assert_eq!(broken, ["Bad-Name.md", "broken.md"]);
        let listing = table(&loaded, dir.path());
        assert!(
            listing.contains("good") && listing.contains("not loaded: broken.md"),
            "{listing}"
        );
        assert!(!listing.contains("notes.txt"));
    }

    #[test]
    fn profiles_come_back_sorted_and_a_missing_folder_is_just_empty() {
        let dir = dir_with(&[
            ("zeta.md", "---\ndescription: z\n---\n"),
            ("alpha.md", "---\ndescription: a\n---\n"),
        ]);
        let names: Vec<String> = load(dir.path())
            .profiles
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["alpha", "zeta"]);
        let gone = load(&dir.path().join("nope"));
        assert_eq!(gone, Loaded::default());
        assert!(table(&gone, dir.path()).starts_with("no profiles."));
    }

    #[test]
    fn a_huge_file_and_too_many_files_are_refused() {
        let big = format!("---\ndescription: d\n---\n{}", "x".repeat(MAX_FILE));
        assert!(
            only(&[("big.md", &big)])
                .unwrap_err()
                .contains("larger than")
        );
        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_PROFILES + 2 {
            fs::write(
                dir.path().join(format!("p{i:02}.md")),
                "---\ndescription: d\n---\n",
            )
            .unwrap();
        }
        let loaded = load(dir.path());
        assert_eq!(loaded.profiles.len(), MAX_PROFILES);
        assert_eq!(loaded.problems.len(), 2);
    }

    #[test]
    fn a_profile_cannot_be_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("trick.md")).unwrap();
        let loaded = load(dir.path());
        assert!(loaded.profiles.is_empty());
        assert!(
            loaded.problems[0].reason.contains("regular file"),
            "{:?}",
            loaded.problems
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_credentials_file_is_not_read_as_a_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join(".npmrc");
        fs::write(&secret, "---\ndescription: token\n---\n_authToken=abc\n").unwrap();
        let profiles = dir.path().join("agents");
        fs::create_dir(&profiles).unwrap();
        std::os::unix::fs::symlink(&secret, profiles.join("stolen.md")).unwrap();
        let loaded = load(&profiles);
        assert!(loaded.profiles.is_empty(), "{loaded:?}");
        assert!(loaded.problems[0].reason.contains("secrets file"));
    }

    #[test]
    fn the_folder_is_the_users_not_the_projects() {
        let home = Path::new("/home/someone");
        assert_eq!(user_dir(home), home.join(".forge-agent").join("agents"));
    }
}
