//! Reading a marketplace: a git repository with `.claude-plugin/marketplace.json`
//! that lists plugins and says where each one is. The shape comes from the three
//! real files in `~/.claude/plugins/marketplaces/` (316 entries in the largest),
//! not from a spec I read.
//!
//! Reading runs nothing and fetches nothing. The file is data from someone else:
//! every value is checked before it can become a path or a URL, and an entry
//! that fails a check is kept in the list as `Source::Refused(reason)`, so the
//! person sees why, instead of it silently vanishing.
//!
//! NAIVE: the entry kinds seen in the real files are handled (`"./path"`,
//! `url`, `git-subdir`, plus `github` owner/repo). `command` sources (run a
//! program to find the plugin) are always refused; so are `npm` and anything
//! unknown. `strict`, `skills`, `lspServers`, `renames`, categories and tags
//! are not read: forge loads skills only (see `plugins.rs`).

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::plugins::Rev;
use crate::skills::is_name;

const FILE: &str = ".claude-plugin/marketplace.json";
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A folder inside this marketplace's own repository (empty = its root).
    Here(PathBuf),
    /// Another repository, optionally a folder inside it.
    Git { url: String, rev: Rev, path: Option<PathBuf> },
    /// Not followed, and why.
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub description: String,
    pub source: Source,
}

#[derive(Debug, Clone)]
pub struct Catalogue {
    pub name: String,
    pub description: String,
    pub owner: Option<String>,
    pub entries: Vec<Entry>,
}

/// `Ok(None)`: the folder has no marketplace file (or it is not a plain file).
/// `Err`: it has one and it cannot be used; the person is told, not left guessing.
pub fn read(dir: &Path) -> Result<Option<Catalogue>, String> {
    read_with(dir, &["https"])
}

/// `read`, naming the URL schemes an entry may use. The program: https only.
/// Tests list local repositories with `["file"]`.
pub fn read_with(dir: &Path, protocols: &[&str]) -> Result<Option<Catalogue>, String> {
    let file = dir.join(FILE);
    let Ok(meta) = fs::symlink_metadata(&file) else {
        return Ok(None);
    };
    // A link could point at any file on the machine.
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > MAX_BYTES {
        return Err("marketplace.json is too big (over 1 MB)".into());
    }
    let bytes = fs::read(&file).map_err(|e| format!("cannot read marketplace.json: {e}"))?;
    let json: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("marketplace.json is not valid JSON: {e}"))?;
    let list = json.get("plugins").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    if list.len() > MAX_ENTRIES {
        return Err(format!("marketplace.json lists too many plugins (over {MAX_ENTRIES})"));
    }
    let text = |v: &Value, key: &str| one_line(v.get(key).and_then(Value::as_str).unwrap_or(""));
    Ok(Some(Catalogue {
        name: text(&json, "name"),
        description: text(&json, "description"),
        owner: json.get("owner").and_then(|o| o.get("name")).and_then(Value::as_str).map(one_line),
        entries: list.iter().filter_map(|v| entry(v, protocols)).collect(),
    }))
}

fn entry(v: &Value, protocols: &[&str]) -> Option<Entry> {
    let name = v.get("name")?.as_str()?.to_owned();
    let description = one_line(v.get("description").and_then(Value::as_str).unwrap_or(""));
    let source = if !is_name(&name) {
        // The name becomes a folder under ~/.forge-agent/plugins.
        Source::Refused("the name cannot be a plugin folder (a-z, 0-9, _ and - only)".into())
    } else {
        match v.get("source") {
            Some(s) => source(s, protocols).unwrap_or_else(Source::Refused),
            None => Source::Refused("no source".into()),
        }
    };
    Some(Entry { name: one_line(&name), description, source })
}

fn source(v: &Value, protocols: &[&str]) -> Result<Source, String> {
    match v {
        Value::String(path) => {
            // Say "outside" before "must start with ./": `../x` is the dangerous one.
            if path.contains('\\') || Path::new(path).components().any(|c| c == Component::ParentDir) {
                return Err(relative("../").unwrap_err());
            }
            let rest = path.strip_prefix("./").ok_or("a local source must start with ./")?;
            Ok(Source::Here(relative(rest)?))
        }
        Value::Object(o) => {
            let get = |k: &str| o.get(k).and_then(Value::as_str);
            let kind = get("source").unwrap_or("");
            match kind {
                "url" | "git-subdir" => {
                    let url = get("url").ok_or("no url")?;
                    crate::plugins::check_url(url, protocols)?;
                    let path = match get("path") {
                        Some(p) => Some(relative(p)?),
                        None => None,
                    };
                    Ok(Source::Git { url: url.to_owned(), rev: rev(get("sha"), get("ref"))?, path })
                }
                "github" => {
                    let repo = get("repo").ok_or("no repo")?;
                    let ok = repo.split('/').count() == 2
                        && repo.split('/').all(|p| {
                            !p.is_empty()
                                && p != "."
                                && p != ".."
                                && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                        });
                    if !ok {
                        return Err("the repo must look like owner/name".into());
                    }
                    Ok(Source::Git {
                        url: format!("https://github.com/{repo}.git"),
                        rev: rev(get("sha"), get("ref"))?,
                        path: None,
                    })
                }
                "command" => Err("it runs a program to find the plugin; forge never does".into()),
                other => Err(format!("source kind \"{other}\" is not supported")),
            }
        }
        _ => Err("this kind of source is not supported".into()),
    }
}

/// A sha beats a ref: it is the exact commit the author pinned.
fn rev(sha: Option<&str>, reference: Option<&str>) -> Result<Rev, String> {
    let rev = match (sha, reference) {
        (Some(sha), _) => Rev::Sha(sha.to_ascii_lowercase()),
        (None, Some(r)) => Rev::Branch(r.to_owned()),
        (None, None) => Rev::Head,
    };
    crate::plugins::check_rev(&rev)?;
    Ok(rev)
}

/// A path that stays below where it starts: no `..`, not absolute, no `\`.
fn relative(path: &str) -> Result<PathBuf, String> {
    let outside = || "the path goes outside the repository".to_owned();
    if path.contains('\\') || path.contains('\0') {
        return Err(outside());
    }
    let mut clean = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(p) => clean.push(p),
            Component::CurDir => {}
            _ => return Err(outside()),
        }
    }
    Ok(clean)
}

/// `root/rel`, resolved, and proven to be inside `root`. A link in the
/// repository that points elsewhere is the case this exists for.
pub fn inside(root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let root = fs::canonicalize(root).map_err(|e| format!("cannot read {}: {e}", root.display()))?;
    let full = fs::canonicalize(root.join(rel))
        .map_err(|_| format!("{} is not in the repository", rel.display()))?;
    if full.starts_with(&root) {
        Ok(full)
    } else {
        Err("that path leads outside the repository".into())
    }
}

/// One line of plain text: control characters dropped, spaces collapsed, cut at
/// 300 characters. Descriptions come from the file's author and reach the screen.
fn one_line(s: &str) -> String {
    let mut out = String::new();
    for word in s.split_whitespace() {
        let word: String = word.chars().filter(|c| !c.is_control()).collect();
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&word);
    }
    out.chars().take(300).collect()
}
