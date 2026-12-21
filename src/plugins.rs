//! Plugins: a folder of skills that someone else wrote, installed under the
//! user's own `~/.forge-agent/plugins/<name>/`.
//!
//! A plugin is a *bundle*, not a program. Claude Code's and Cloudflare's real
//! plugin folders (read from `~/.claude/plugins/marketplaces/`) show the shape:
//! a small manifest (`plugin.json`, in the root or in `.claude-plugin/`) and
//! content found by folder name (`skills/<name>/SKILL.md`), not listed in it.
//! The manifest also holds the parts that run code: `hooks`, `mcpServers`.
//!
//! Three rules, each one a place where this differs from copying them:
//!
//! - **Skills only.** Instructions are text the model may read. Hooks and MCP
//!   servers run programs when something happens, which is what the permission
//!   layer exists to stop. They are not loaded, and `Plugin::ignored` says so,
//!   so installing a plugin never silently does less than it claims.
//! - **The folder name is the plugin's name.** The manifest's `name` is not
//!   trusted: a plugin that calls itself `git` must not look like one the user
//!   made. Claude Code does the same (the name is the namespace).
//! - **Its skills are `<plugin>:<skill>`.** The colon cannot be in a plain skill
//!   name, so a plugin skill can never replace one the user or project wrote,
//!   and can never be replaced by one. That settles "who wins a clash" by
//!   making a clash impossible, instead of by an order someone must remember.
//!   Rejected: flat names with an order (the project wins today), because then
//!   installing a plugin could change what an old skill name means.
//!
//! NAIVE: `install` copies a folder from this machine; there is no download, no
//! marketplace, no version pin and no update. Profiles (`agents/`) are not read from a plugin
//! yet: a profile can name a model or another harness, which costs money or
//! runs another program, so it needs the user's approval, a later step.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;

use crate::security::paths::is_secret;
use crate::skills::{self, Skill, is_name};

/// Under the user's forge folder, never under a project: a repository must not
/// be able to bring plugins with it.
pub const DIR: &str = ".forge-agent/plugins";
/// Where a manifest may be, in the order tried. The second is Claude Code's.
const MANIFESTS: [&str; 3] = [
    "forge-plugin.json",
    ".claude-plugin/plugin.json",
    "plugin.json",
];
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_PLUGINS: usize = 20;
const MAX_SKILLS_EACH: usize = 30;
/// Beside the plugins folder, not inside it: a plugin can never be this file.
const SETTINGS: &str = ".forge-agent/plugins.json";
/// Manifest keys, and folders, that mean "this runs something". Said, not loaded.
const RUNS_CODE: [&str; 5] = ["hooks", "mcpServers", "lspServers", "commands", "agents"];

#[derive(Debug, Clone, PartialEq)]
pub struct Plugin {
    /// The folder's name.
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub root: PathBuf,
    /// What the plugin has that forge does not load, for the listing.
    pub ignored: Vec<String>,
    /// Off by the user's choice (`set_enabled`). The folder stays; its skills
    /// are not offered.
    pub enabled: bool,
}

#[derive(Deserialize, Default)]
struct Manifest {
    description: Option<String>,
    version: Option<String>,
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

/// Every plugin folder under `<home>/.forge-agent/plugins`, sorted by name (the
/// skill manifest is part of the cached prefix, so the order must not change).
/// A folder that is not a valid name, or is a link, is passed over.
pub fn scan(home: &Path) -> Vec<Plugin> {
    let off = disabled(home);
    let Ok(entries) = fs::read_dir(home.join(DIR)) else {
        return Vec::new();
    };
    let mut found: Vec<Plugin> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            // `file_type` does not follow a link: a link to a folder elsewhere
            // is not a plugin the user put here.
            if !is_name(&name) || !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let mut plugin = open(&name, entry.path());
            plugin.enabled = !off.contains(&name);
            Some(plugin)
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found.truncate(MAX_PLUGINS);
    found
}

fn open(name: &str, root: PathBuf) -> Plugin {
    let manifest = MANIFESTS
        .iter()
        .map(|file| root.join(file))
        .find_map(|path| read_manifest(&path))
        .unwrap_or_default();
    let mut ignored: Vec<String> = RUNS_CODE
        .iter()
        .filter(|key| manifest.rest.contains_key(**key) || is_real_dir(&root.join(key)))
        .map(|key| (*key).to_owned())
        .collect();
    ignored.dedup();
    Plugin {
        name: name.to_owned(),
        description: manifest
            .description
            .map(|d| clean(&d))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "(no description)".into()),
        version: manifest
            .version
            .map(|v| clean(&v))
            .filter(|v| !v.is_empty()),
        root,
        ignored,
        enabled: true,
    }
}

#[derive(Deserialize, serde::Serialize, Default)]
struct Settings {
    #[serde(default)]
    disabled: Vec<String>,
}

fn read_settings(home: &Path) -> Result<Settings, String> {
    let path = home.join(SETTINGS);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    serde_json::from_slice(&bytes).map_err(|e| format!("{} is not valid: {e}", path.display()))
}

/// Names the user switched off. NAIVE: a file that cannot be read switches
/// nothing off, so a damaged file turns plugins back on rather than hiding
/// them. `set_enabled` will not write over such a file, so the user's own text
/// is never lost; the cost is that the screen cannot change anything until the
/// file is fixed, and says why.
pub fn disabled(home: &Path) -> std::collections::BTreeSet<String> {
    read_settings(home)
        .map(|s| s.disabled.into_iter().collect())
        .unwrap_or_default()
}

/// Switch an installed plugin on or off. Only the user's own file is written,
/// never a project's: a repository must not choose which plugins run.
pub fn set_enabled(home: &Path, name: &str, enabled: bool) -> Result<(), String> {
    if !scan(home).iter().any(|p| p.name == name) {
        return Err(format!("no plugin named \"{name}\" is installed"));
    }
    let mut settings = read_settings(home)?;
    settings.disabled.retain(|n| n != name);
    if !enabled {
        settings.disabled.push(name.to_owned());
        settings.disabled.sort();
    }
    write_settings(home, &settings)
}

fn write_settings(home: &Path, settings: &Settings) -> Result<(), String> {
    let path = home.join(SETTINGS);
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    // Write beside it and rename, so a crash leaves the old file, not half a new one.
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text + "\n").map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

const MAX_BYTES: u64 = 20 * 1024 * 1024;
const MAX_FILES: usize = 2000;
const MAX_DEPTH: usize = 8;

/// What installing a folder would do, found by reading it and changing nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub name: String,
    /// `<name>:<skill>` for each skill that would load.
    pub skills: Vec<String>,
    /// What the folder has that forge will not load (hooks, MCP servers, ...).
    pub ignored: Vec<String>,
    pub files: usize,
    pub bytes: u64,
    /// Left out of the copy, with why: links, secrets.
    pub skipped: Vec<String>,
    src: PathBuf,
    plugins_dir: PathBuf,
    /// Relative paths to copy; `true` marks a folder.
    plan: Vec<(PathBuf, bool)>,
}

/// Look at a folder on this machine and say what installing it would do.
/// `name` is the folder name unless one is given.
///
/// NAIVE: a folder on this disk, copied. There is no download, no git, no
/// marketplace, no version pin. Nothing in it is run, ever: skills are text, and
/// hooks and MCP servers are reported in `ignored`. The one real risk is that a
/// skill is instructions the model will follow, so the screen shows the skills
/// and asks before copying. Marketplaces exist online (see docs/notes/plugins.md);
/// each is a way to *get* a folder, which can be a later step in front of this one.
pub fn preview(home: &Path, src: &Path, name: Option<&str>) -> Result<Preview, String> {
    let shown = src.display();
    let canon_src = fs::canonicalize(src).map_err(|e| format!("cannot read {shown}: {e}"))?;
    if !fs::metadata(&canon_src).is_ok_and(|m| m.is_dir()) {
        return Err(format!("{shown} is not a folder"));
    }
    let name = match name {
        Some(n) => n.to_owned(),
        None => src
            .file_name()
            .or_else(|| canon_src.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    if !is_name(&name) {
        return Err(format!(
            "\"{name}\" is not a usable plugin name (lowercase letters, digits, - and _). Give it a name."
        ));
    }
    let canon_home = fs::canonicalize(home).map_err(|e| format!("cannot read the home folder: {e}"))?;
    let plugins_dir = canon_home.join(DIR);
    if plugins_dir.starts_with(&canon_src) {
        return Err("the plugins folder is inside that folder; cannot copy a folder inside itself".into());
    }
    if canon_src.starts_with(&plugins_dir) {
        return Err("that folder is already installed (it is under the plugins folder)".into());
    }
    if fs::symlink_metadata(plugins_dir.join(&name)).is_ok() {
        return Err(format!("\"{name}\" is already installed; uninstall it first"));
    }
    let (mut plan, mut skipped, mut files, mut bytes) = (Vec::new(), Vec::new(), 0usize, 0u64);
    walk(&canon_src, &canon_src, 0, &mut plan, &mut skipped, &mut files, &mut bytes)?;
    let plugin = open(&name, canon_src.clone());
    let skills: Vec<String> = skills_of(&plugin).into_iter().map(|s| s.name).collect();
    if skills.is_empty() {
        return Err(
            "no skills in it: forge loads skills only (skills/<name>/SKILL.md), so nothing would load".into(),
        );
    }
    Ok(Preview {
        name,
        skills,
        ignored: plugin.ignored,
        files,
        bytes,
        skipped,
        src: canon_src,
        plugins_dir,
        plan,
    })
}

fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    plan: &mut Vec<(PathBuf, bool)>,
    skipped: &mut Vec<String>,
    files: &mut usize,
    bytes: &mut u64,
) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path).to_owned();
        // `file_type` does not follow a link: a link is never copied, so a
        // plugin cannot carry one that points at the person's files.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            skipped.push(format!("{} (a link)", rel.display()));
        } else if kind.is_dir() {
            // The clone's history is not part of the plugin.
            if entry.file_name() == ".git" {
                continue;
            }
            if depth + 1 > MAX_DEPTH {
                return Err("folders nested too deep".into());
            }
            plan.push((rel, true));
            walk(root, &path, depth + 1, plan, skipped, files, bytes)?;
        } else if kind.is_file() {
            if is_secret(&rel) {
                skipped.push(format!("{} (looks like a secret)", rel.display()));
                continue;
            }
            *files += 1;
            if *files > MAX_FILES {
                return Err(format!("too many files (more than {MAX_FILES})"));
            }
            *bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            if *bytes > MAX_BYTES {
                return Err(format!("too big (more than {} MB)", MAX_BYTES / 1024 / 1024));
            }
            plan.push((rel, false));
        } else {
            skipped.push(format!("{} (not a regular file)", rel.display()));
        }
    }
    Ok(())
}

/// A repository cloned into a scratch folder, waiting to be looked at and
/// installed with `preview` and `install` (pass `dir` and `Some(&name)`).
/// Dropping it deletes the clone, so a cancelled or finished install leaves
/// nothing behind, however the screen was left.
#[derive(Debug)]
pub struct Fetched {
    pub name: String,
    pub dir: PathBuf,
    /// The commit that was cloned, so what was read is what is named.
    pub commit: String,
    pub url: String,
    root: PathBuf,
}

impl Drop for Fetched {
    fn drop(&mut self) {
        // Only ever a folder this module made under ~/.forge-agent/tmp.
        if self.root.parent().is_some_and(|p| p.ends_with(".forge-agent/tmp")) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

pub struct Limits {
    pub seconds: u64,
    /// Size of the clone on disk, `.git` included.
    pub bytes: u64,
}

pub const LIMITS: Limits = Limits {
    seconds: 90,
    bytes: 60 * 1024 * 1024,
};

/// The last part of a URL, as the plugin's default name.
pub fn repo_name(url: &str) -> String {
    let last = url.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let last = last.strip_suffix(".git").unwrap_or(last);
    let clean: String = last
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "plugin".into()
    } else {
        clean
    }
}

/// Which commit of a repository to read. A `Sha` is the exact thing a
/// marketplace author pinned; a `Branch` can move after it was reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rev {
    Head,
    Branch(String),
    Sha(String),
}

pub(crate) fn check_url(url: &str, protocols: &[&str]) -> Result<(), String> {
    let bad = |why: &str| Err(format!("not a usable URL ({why}); give a plain https:// address"));
    if url.is_empty() || url.len() > 500 {
        return bad("empty or too long");
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return bad("it has spaces or control characters");
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return bad("it has no scheme://");
    };
    if !protocols.contains(&scheme) {
        return Err(format!(
            "\"{scheme}\" is not allowed here; only {} URLs are fetched",
            protocols.join(", ")
        ));
    }
    let authority = rest.split('/').next().unwrap_or("");
    if scheme != "file" && authority.is_empty() {
        return bad("no host");
    }
    // A login in the URL would be shown on screen and kept in the clone's config.
    if authority.contains('@') {
        return bad("it has a login in it");
    }
    if rest.trim_matches('/').is_empty() && scheme != "file" {
        return bad("no repository");
    }
    Ok(())
}

/// The `-c` settings every git step gets: only the named protocols (git's
/// `ext::` transport runs commands), no links materialised, no hooks. The list
/// is my own; I did not read how Claude Code or Codex clone.
fn safe_config(protocols: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = vec!["-c".into(), "protocol.allow=never".into()];
    for p in protocols {
        args.push("-c".into());
        args.push(format!("protocol.{p}.allow=always"));
    }
    for config in ["core.symlinks=false", "core.hooksPath=/dev/null"] {
        args.push("-c".into());
        args.push(config.into());
    }
    args
}

/// The arguments to `git clone`. The URL is the last thing but one and comes
/// after `--`, so nothing the person types can be read as an option. No
/// templates, no submodules, no history.
pub fn clone_args(url: &str, dest: &Path, protocols: &[&str]) -> Vec<String> {
    clone_args_at(url, dest, protocols, None)
}

/// `clone_args`, on a named branch or tag. `--branch=X` is one argument, and
/// `check_rev` has already refused an `X` that starts with `-`.
pub fn clone_args_at(url: &str, dest: &Path, protocols: &[&str], branch: Option<&str>) -> Vec<String> {
    let mut args = safe_config(protocols);
    for flag in ["clone", "--quiet", "--depth=1", "--single-branch", "--no-tags", "--template=", "--no-recurse-submodules"] {
        args.push(flag.into());
    }
    if let Some(branch) = branch {
        args.push(format!("--branch={branch}"));
    }
    args.push("--".into());
    args.push(url.to_owned());
    args.push(dest.display().to_string());
    args
}

/// The arguments to fetch one exact commit into a repository made with
/// `git init`. A `--branch` clone cannot name a sha, so a pinned commit takes
/// init, fetch, checkout. Needs the server to hand out a commit by hash (GitHub
/// does; some servers do not, and then this fails with git's message).
pub fn fetch_sha_args(url: &str, sha: &str, protocols: &[&str]) -> Vec<String> {
    let mut args = safe_config(protocols);
    for flag in ["fetch", "--quiet", "--depth=1", "--no-tags", "--no-recurse-submodules", "--"] {
        args.push(flag.into());
    }
    args.push(url.to_owned());
    args.push(sha.to_owned());
    args
}

/// What a person or a marketplace file may ask `git` to check out. Checked
/// again here, whoever built the value: a ref starting with `-` would be read
/// by git as an option.
pub(crate) fn check_rev(rev: &Rev) -> Result<(), String> {
    match rev {
        Rev::Head => Ok(()),
        Rev::Sha(sha) if sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()) => Ok(()),
        Rev::Sha(_) => Err("the sha is not 40 hex characters".into()),
        Rev::Branch(r)
            if !r.is_empty()
                && !r.starts_with(['-', '/', '.'])
                && !r.contains("..")
                && r.chars().all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c)) =>
        {
            Ok(())
        }
        Rev::Branch(_) => Err("the ref is not a plain branch or tag name".into()),
    }
}

/// Clone a public https repository into a scratch folder. Blocks (a clone can
/// take seconds), so the screen runs it on a thread. `cancel` stops it.
///
/// NAIVE: https only, public repositories only: the clone runs with no
/// credentials and with the person's own git config left out (`HOME` is the
/// scratch folder), so a private repository fails instead of prompting or
/// reaching for a stored login.
pub fn fetch(home: &Path, url: &str, cancel: &AtomicBool) -> Result<Fetched, String> {
    fetch_from(home, url, cancel, &["https"], &LIMITS)
}

/// `fetch` with the protocols and limits named. Tests clone local repositories
/// with `["file"]`; the program uses `["https"]`.
pub fn fetch_from(
    home: &Path,
    url: &str,
    cancel: &AtomicBool,
    protocols: &[&str],
    limits: &Limits,
) -> Result<Fetched, String> {
    fetch_rev(home, url, &Rev::Head, None, cancel, protocols, limits)
}

/// The whole thing: a commit or branch, and optionally one folder of the
/// repository as the plugin (`Fetched::dir` is then that folder, and the name
/// is its last part). A `Sha` is verified: if what was checked out is not that
/// commit, it is an error, since the pin is the reason for asking.
pub fn fetch_rev(
    home: &Path,
    url: &str,
    rev: &Rev,
    path: Option<&Path>,
    cancel: &AtomicBool,
    protocols: &[&str],
    limits: &Limits,
) -> Result<Fetched, String> {
    check_url(url, protocols)?;
    check_rev(rev)?;
    if let Some(path) = path
        && !path.components().all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err("the path goes outside the repository".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = home
        .join(".forge-agent/tmp")
        .join(format!("fetch-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&root).map_err(|e| format!("cannot create {}: {e}", root.display()))?;
    let repo = root.join("repo");
    // From here on, every way out drops this and deletes the clone.
    let mut fetched = Fetched {
        dir: repo.clone(),
        name: repo_name(url),
        commit: String::new(),
        url: url.to_owned(),
        root: root.clone(),
    };
    let run = Run { root: &root, protocols, cancel, limits, started: std::time::Instant::now(), watch: &repo };
    match rev {
        Rev::Head => run.git(clone_args(url, &repo, protocols), "clone")?,
        Rev::Branch(b) => run.git(clone_args_at(url, &repo, protocols, Some(b)), "clone")?,
        Rev::Sha(sha) => {
            fs::create_dir_all(&repo).map_err(|e| e.to_string())?;
            let mut init = safe_config(protocols);
            init.extend(["init", "--quiet", "--template="].map(String::from));
            init.push(repo.display().to_string());
            run.git(init, "init")?;
            let mut fetch = vec!["-C".to_owned(), repo.display().to_string()];
            fetch.extend(fetch_sha_args(url, sha, protocols));
            run.git(fetch, "fetch")?;
            let mut checkout = vec!["-C".to_owned(), repo.display().to_string()];
            checkout.extend(safe_config(protocols));
            checkout.extend(["checkout", "--quiet", "--detach", "FETCH_HEAD"].map(String::from));
            run.git(checkout, "checkout")?;
        }
    }
    if dir_size(&repo) > limits.bytes {
        return Err(format!("too big (over {} MB)", limits.bytes / 1024 / 1024));
    }
    let out = git_command(&root, protocols)
        .args(["-C"])
        .arg(&repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("git: {e}"))?;
    fetched.commit = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if let Rev::Sha(sha) = rev
        && !fetched.commit.eq_ignore_ascii_case(sha)
    {
        return Err(format!("got commit {} but {sha} was asked for", fetched.commit));
    }
    if let Some(path) = path {
        fetched.dir = crate::marketplace::inside(&repo, path)?;
        if let Some(last) = path.file_name().and_then(|n| n.to_str()) {
            fetched.name = last.to_owned();
        }
    }
    Ok(fetched)
}

/// What one git step needs to be bounded: it is stopped when cancelled, when
/// the time for the whole fetch runs out, or when the clone grows past the limit.
struct Run<'a> {
    root: &'a Path,
    protocols: &'a [&'a str],
    cancel: &'a AtomicBool,
    limits: &'a Limits,
    started: std::time::Instant,
    watch: &'a Path,
}

impl Run<'_> {
    fn git(&self, args: Vec<String>, what: &str) -> Result<(), String> {
        let errfile = self.root.join("git.err");
        let mut git = git_command(self.root, self.protocols);
        git.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(
                fs::File::create(&errfile)
                    .map(std::process::Stdio::from)
                    .map_err(|e| e.to_string())?,
            );
        let mut child = git.spawn().map_err(|e| format!("cannot start git ({e}); is it installed?"))?;
        let stop = |child: &mut std::process::Child, why: String| {
            let _ = child.kill();
            let _ = child.wait();
            Err(why)
        };
        let status = loop {
            if self.cancel.load(Ordering::Relaxed) {
                return stop(&mut child, "cancelled".into());
            }
            if self.started.elapsed() > std::time::Duration::from_secs(self.limits.seconds) {
                return stop(&mut child, format!("took too long (over {} s); stopped", self.limits.seconds));
            }
            if dir_size(self.watch) > self.limits.bytes {
                return stop(&mut child, format!("too big (over {} MB); stopped", self.limits.bytes / 1024 / 1024));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(40)),
                Err(e) => return Err(format!("git: {e}")),
            }
        };
        if !status.success() {
            let said = fs::read_to_string(&errfile).unwrap_or_default();
            let line = said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no message");
            return Err(format!("git {what} failed: {}", line.trim()));
        }
        Ok(())
    }
}

/// `git` with a bare environment: the person's global config (rewrite rules,
/// credential helpers, filters) is not read, and nothing may prompt.
fn git_command(root: &Path, protocols: &[&str]) -> std::process::Command {
    let mut git = std::process::Command::new("git");
    git.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()))
        .env("HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", protocols.join(":"))
        .env("LC_ALL", "C");
    // Proxy and certificate settings are how a network is reached, not git config.
    // So are SystemRoot and WINDIR: on Windows, Winsock loads its name-resolution
    // providers from there, and without them git fails with "getaddrinfo() thread
    // failed to start". Unset on other systems, so these two are skipped there.
    for var in [
        "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "NO_PROXY", "no_proxy",
        "SSL_CERT_FILE", "SSL_CERT_DIR", "SystemRoot", "WINDIR",
    ] {
        if let Some(value) = std::env::var_os(var) {
            git.env(var, value);
        }
    }
    git
}

#[cfg(test)]
mod tests {
    use super::*;

    // The environment is cleared on purpose; this pins what is let back in that
    // the network needs. Windows only: elsewhere SystemRoot is not set.
    #[cfg(windows)]
    #[test]
    fn git_gets_systemroot_so_windows_can_resolve_names() {
        let git = git_command(Path::new("."), &["https"]);
        let has = |name: &str| {
            git.get_envs()
                .any(|(k, v)| k.eq_ignore_ascii_case(name) && v.is_some())
        };
        assert!(has("SystemRoot"), "git would fail DNS lookups on Windows");
        assert!(!has("USERPROFILE"), "the person's profile must stay out");
    }
}

fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_owned()];
    let mut seen = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for entry in entries.flatten() {
            seen += 1;
            if seen > 100_000 {
                return u64::MAX;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

/// Copy a folder in as `~/.forge-agent/plugins/<name>`. Runs `preview` first, so
/// every refusal there applies; it never overwrites. The copy is built beside
/// the final place under a name `scan` ignores and renamed into position, so a
/// failure leaves nothing half-installed.
pub fn install(home: &Path, src: &Path, name: Option<&str>) -> Result<Preview, String> {
    let plan = preview(home, src, name)?;
    let target = plan.plugins_dir.join(&plan.name);
    let tmp = plan.plugins_dir.join(format!(".installing-{}", plan.name));
    fs::create_dir_all(&plan.plugins_dir)
        .map_err(|e| format!("cannot create {}: {e}", plan.plugins_dir.display()))?;
    // A leftover from a crash is ours (that name cannot be a plugin), but only
    // a real folder is removed.
    if let Ok(meta) = fs::symlink_metadata(&tmp) {
        if !meta.is_dir() {
            return Err(format!("{} is in the way", tmp.display()));
        }
        fs::remove_dir_all(&tmp).map_err(|e| format!("cannot clear {}: {e}", tmp.display()))?;
    }
    let copied = (|| -> Result<(), String> {
        fs::create_dir(&tmp).map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
        for (rel, is_dir) in &plan.plan {
            let (from, to) = (plan.src.join(rel), tmp.join(rel));
            if *is_dir {
                fs::create_dir_all(&to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
            } else {
                // Looked at again: a file swapped for a link since the preview is not followed.
                if !fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
                    return Err(format!("{} changed while copying", from.display()));
                }
                fs::copy(&from, &to).map_err(|e| format!("cannot copy {}: {e}", from.display()))?;
            }
        }
        fs::rename(&tmp, &target).map_err(|e| format!("cannot move into place: {e}"))
    })();
    if let Err(why) = copied {
        let _ = fs::remove_dir_all(&tmp);
        return Err(why);
    }
    Ok(plan)
}

/// Delete an installed plugin's folder. The one place forge removes a folder
/// it did not make in this run, so it is narrow:
///
/// - The name must be one `scan` returns: a valid name, and a real folder
///   directly under the plugins folder. A link there is not a plugin (scan does
///   not follow it), so a link to `~` can never be "uninstalled".
/// - The folder's real parent is checked again against the plugins folder.
/// - `remove_dir_all` does not follow links inside the plugin: it removes the
///   link, not what it points at (tested).
///
/// NAIVE: no trash and no undo. A plugin is a copy of something the user got
/// elsewhere, but it may hold edits of their own; the screen asks first.
pub fn uninstall(home: &Path, name: &str) -> Result<(), String> {
    let plugin = scan(home)
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("no plugin named \"{name}\" is installed"))?;
    let dir = home.join(DIR);
    let inside = fs::symlink_metadata(&plugin.root).is_ok_and(|m| m.is_dir())
        && match (plugin.root.parent().map(fs::canonicalize), fs::canonicalize(&dir)) {
            (Some(Ok(parent)), Ok(dir)) => parent == dir,
            _ => false,
        };
    if !inside {
        return Err(format!("\"{name}\" is not a plugin folder forge can remove"));
    }
    fs::remove_dir_all(&plugin.root)
        .map_err(|e| format!("cannot remove {}: {e}", plugin.root.display()))?;
    // Forget that it was switched off, so one put back later starts on. A file
    // that cannot be read is left alone, as `set_enabled` leaves it.
    if let Ok(mut settings) = read_settings(home)
        && settings.disabled.iter().any(|n| n == name)
    {
        settings.disabled.retain(|n| n != name);
        write_settings(home, &settings)?;
    }
    Ok(())
}

fn read_manifest(path: &Path) -> Option<Manifest> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST {
        return None;
    }
    // A manifest that is not valid JSON is the same as none: the plugin's
    // skills still load, with no description.
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// One line, no control characters, short: it goes in a listing and a prompt.
fn clean(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect()
}

/// The skills of every plugin, named `<plugin>:<skill>`.
///
/// Only real folders and real files count: a link inside a plugin is skipped,
/// so a plugin cannot point a skill at `~/.ssh` and have it read for the model.
/// (`skills::read` checks again where the file really leads when it is opened.)
pub fn skills(home: &Path) -> Vec<Skill> {
    scan(home)
        .iter()
        .filter(|p| p.enabled)
        .flat_map(skills_of)
        .collect()
}

/// One plugin's skills, whether or not it is switched on (the /plugins screen
/// lists a disabled plugin's skills too).
pub fn skills_of(plugin: &Plugin) -> Vec<Skill> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(plugin.root.join("skills")) else {
        return out;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            (is_name(&name) && e.file_type().ok()?.is_dir()).then_some(name)
        })
        .collect();
    names.sort();
    for name in names.into_iter().take(MAX_SKILLS_EACH) {
        let path = plugin.root.join("skills").join(&name).join("SKILL.md");
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let Ok(file) = skills::read_plugin(&path, &plugin.root) else {
            continue;
        };
        out.push(Skill {
            name: format!("{}:{name}", plugin.name),
            description: skills::description(&file.text),
            user_only: skills::user_only(&file.text),
            path,
            builtin: None,
            plugin_root: Some(plugin.root.clone()),
        });
    }
    out
}
