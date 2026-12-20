//! `forge skill install`: add single skills from a repository or a folder, the
//! way skills.sh does (`npx skills add owner/repo`, with `--list`, `-s NAME`
//! and `-g`; read from its README mirrors, not from its source).
//!
//! A plugin is a whole repository kept as one unit; a skill is one folder with a
//! `SKILL.md`. So this finds the skill folders inside a source, shows them, asks,
//! and copies only the ones chosen. Where they go is `.agents/skills/<name>/` in
//! the project (or `~/.agents/skills/` with `-g`): the folder skills.sh uses for
//! agents that share one, and one `skills::discover` already reads.
//!
//! The fetch and the safety rules are the plugin ones (`plugins::fetch_from`,
//! `skills::read_plugin`): https only, no credentials, nothing in the repository
//! is run, links and secret-looking files are never copied.
//!
//! NAIVE: no lock file, so no `update` and no "which repository did this come
//! from". skills.sh keeps one and hashes the files. Skills are found by their
//! folder (`skills/<name>/SKILL.md` and a few siblings), not by reading a
//! manifest, and the name is the folder's, not the `name:` in the frontmatter.

use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::plugin_cli::{Resolved, resolve};
use crate::plugins;
use crate::security::paths::is_secret;
use crate::skills;

const FILE: &str = "SKILL.md";
/// Where skills are looked for inside a source, besides the source itself.
const SEARCH: [&str; 4] = ["skills", ".agents/skills", ".forge-agent/skills", ".claude/skills"];
/// Folders searched below each of those (a group such as `skills/.curated/x`).
const MAX_DEPTH: usize = 2;
const MAX_FOUND: usize = 100;
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_NESTING: usize = 4;

pub struct Install<'a> {
    pub home: &'a Path,
    pub cwd: &'a Path,
    pub target: &'a str,
    /// `-s NAME` (repeatable); `*` means every skill found.
    pub skills: &'a [String],
    /// Look for skills only inside this folder of the source.
    pub path: Option<&'a str>,
    /// Name for a single skill, when the folder's name will not do.
    pub name: Option<&'a str>,
    /// Only list what the source holds.
    pub list: bool,
    /// `~/.agents/skills` instead of the project's.
    pub global: bool,
    pub yes: bool,
    pub interactive: bool,
    pub protocols: &'a [&'a str],
}

/// A skill folder found in a source.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub name: String,
    pub dir: PathBuf,
    pub description: String,
}

/// Every skill folder in `root`: the folder itself if it has a `SKILL.md`
/// (named `root_name`), then those under `skills/` and its siblings. The first
/// of a name wins. Second value: folders that have a `SKILL.md` but a name
/// forge cannot use, with why.
///
/// `children`: also take the folders directly under `root` as skills. Used with
/// `--path`, where the person has named the folder that holds them.
pub fn find(root: &Path, root_name: &str, children: bool) -> (Vec<Found>, Vec<String>) {
    let (mut found, mut refused) = (Vec::new(), Vec::new());
    let mut add = |name: &str, dir: PathBuf, refused: &mut Vec<String>| {
        if !skills::is_name(name) {
            refused.push(format!("{name} (not a usable name: lowercase letters, digits, - and _)"));
        } else if found.len() < MAX_FOUND && found.iter().all(|f: &Found| f.name != name) {
            let description = skills::read_plugin(&dir.join(FILE), &dir)
                .map(|f| skills::description(&f.text))
                .unwrap_or_default();
            found.push(Found { name: name.to_owned(), dir, description });
        }
    };
    if is_skill(root) {
        add(root_name, root.to_owned(), &mut refused);
    }
    if children {
        collect(root, 0, &mut |name, dir| add(name, dir, &mut refused));
    }
    for sub in SEARCH {
        collect(&root.join(sub), 0, &mut |name, dir| add(name, dir, &mut refused));
    }
    (found, refused)
}

/// A real folder holding a regular `SKILL.md`: a link is not followed.
fn is_skill(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        && fs::symlink_metadata(dir.join(FILE)).is_ok_and(|m| m.is_file())
}

fn collect(dir: &Path, depth: usize, add: &mut dyn FnMut(&str, PathBuf)) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        // `file_type` does not follow a link.
        let Ok(kind) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !kind.is_dir() || name == ".git" {
            continue;
        }
        let path = entry.path();
        if is_skill(&path) {
            add(&name, path);
        } else if depth < MAX_DEPTH {
            collect(&path, depth + 1, add);
        }
    }
}

/// What copying one skill would do.
#[derive(Debug)]
pub struct Plan {
    pub name: String,
    from: PathBuf,
    /// Relative paths; `true` marks a folder.
    items: Vec<(PathBuf, bool)>,
    pub files: usize,
    pub bytes: u64,
    /// Left out of the copy, with why: links, secrets.
    pub skipped: Vec<String>,
}

/// Read a skill folder and say what copying it under `name` would do. Nothing is changed.
pub fn plan(name: &str, from: &Path) -> Result<Plan, String> {
    let mut p = Plan {
        name: name.to_owned(),
        from: from.to_owned(),
        items: Vec::new(),
        files: 0,
        bytes: 0,
        skipped: Vec::new(),
    };
    walk(from, from, 0, &mut p).map_err(|why| format!("{name}: {why}"))?;
    Ok(p)
}

fn walk(root: &Path, dir: &Path, depth: usize, p: &mut Plan) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path).to_owned();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            p.skipped.push(format!("{} (a link)", rel.display()));
        } else if kind.is_dir() {
            if entry.file_name() == ".git" {
                continue;
            }
            if depth + 1 > MAX_NESTING {
                return Err("folders nested too deep".into());
            }
            p.items.push((rel, true));
            walk(root, &path, depth + 1, p)?;
        } else if kind.is_file() {
            if is_secret(&rel) {
                p.skipped.push(format!("{} (looks like a secret)", rel.display()));
                continue;
            }
            p.files += 1;
            p.bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            if p.files > MAX_FILES {
                return Err(format!("too many files (more than {MAX_FILES})"));
            }
            if p.bytes > MAX_BYTES {
                return Err(format!("too big (more than {} MB)", MAX_BYTES / 1024 / 1024));
            }
            p.items.push((rel, false));
        } else {
            p.skipped.push(format!("{} (not a regular file)", rel.display()));
        }
    }
    Ok(())
}

/// Copy one planned skill into `dest_root/<name>`. It is built beside the
/// final place under a name `discover` ignores (it starts with `.`) and renamed
/// into position, so a failure leaves nothing half-installed.
pub fn copy(p: &Plan, dest_root: &Path) -> Result<(), String> {
    fs::create_dir_all(dest_root).map_err(|e| format!("cannot create {}: {e}", dest_root.display()))?;
    let target = dest_root.join(&p.name);
    let tmp = dest_root.join(format!(".installing-{}", p.name));
    if let Ok(meta) = fs::symlink_metadata(&tmp) {
        if !meta.is_dir() {
            return Err(format!("{} is in the way", tmp.display()));
        }
        fs::remove_dir_all(&tmp).map_err(|e| format!("cannot clear {}: {e}", tmp.display()))?;
    }
    let built = (|| -> Result<(), String> {
        fs::create_dir(&tmp).map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
        for (rel, is_dir) in &p.items {
            let (from, to) = (p.from.join(rel), tmp.join(rel));
            if *is_dir {
                fs::create_dir_all(&to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
            } else {
                // Looked at again: a file swapped for a link since the plan is not followed.
                if !fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
                    return Err(format!("{} changed while copying", from.display()));
                }
                fs::copy(&from, &to).map_err(|e| format!("cannot copy {}: {e}", from.display()))?;
            }
        }
        // `rename` over an empty folder succeeds, so look once more.
        if fs::symlink_metadata(&target).is_ok() {
            return Err(format!("\"{}\" is already installed", p.name));
        }
        fs::rename(&tmp, &target).map_err(|e| format!("cannot move into place: {e}"))
    })();
    if built.is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    built
}

/// Exit code: 0 done, 1 nothing installed (declined, refused, failed),
/// 2 invoked wrongly (bad target, nobody to ask, which skill is unclear).
pub fn install(
    o: &Install,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
    cancel: &AtomicBool,
) -> u8 {
    let fail = |err: &mut dyn Write, code: u8, why: &str| {
        let _ = writeln!(err, "forge skill install: {}", clean(why));
        code
    };
    let resolved = match resolve(o.target, o.cwd, o.home) {
        Ok(r) => r,
        Err(why) => return fail(err, 2, &why),
    };
    // Before a byte is downloaded: with nobody to ask and no --yes there is no
    // way to say yes. Listing changes nothing, so it needs no answer.
    if !o.list && !o.yes && !o.interactive {
        return fail(err, 2, "there is no terminal to ask on; add --yes to install without asking");
    }
    if let Some(name) = o.name
        && !skills::is_name(name)
    {
        return fail(err, 2, "--as needs a name of lowercase letters, digits, - and _");
    }
    let (dir, held) = match &resolved {
        Resolved::Folder(path) => (path.clone(), None),
        Resolved::Url(url) => {
            let _ = writeln!(out, "Cloning {} (this only downloads files)...", clean(url));
            match plugins::fetch_from(o.home, url, cancel, o.protocols, &plugins::LIMITS) {
                Ok(f) => (f.dir.clone(), Some(f)),
                Err(why) => return fail(err, 1, &why),
            }
        }
    };
    let root = match o.path {
        Some(rel) => match crate::marketplace::inside(&dir, Path::new(rel)) {
            Ok(p) => p,
            Err(why) => return fail(err, 1, &why),
        },
        None => dir.clone(),
    };
    let root_name = match (&held, o.path) {
        (_, Some(_)) | (None, _) => root.file_name().map(|n| n.to_string_lossy().into_owned()),
        (Some(f), None) => Some(f.name.clone()),
    }
    .unwrap_or_default();
    let (found, refused) = find(&root, &root_name, o.path.is_some());

    if found.is_empty() {
        for r in refused.iter().take(5) {
            let _ = writeln!(err, "Left out: {}", clean(r));
        }
        return fail(
            err,
            1,
            "no skills in it: a skill is a folder with a SKILL.md (looked in the folder itself, skills/, .agents/skills, .forge-agent/skills, .claude/skills)",
        );
    }
    if o.list {
        let _ = writeln!(out, "\n{}:", count(found.len()));
        for f in &found {
            let _ = writeln!(out, "  {:<28} {}", clean(&f.name), short(&f.description));
        }
        for r in refused.iter().take(5) {
            let _ = writeln!(out, "Left out: {}", clean(r));
        }
        return 0;
    }

    // Which ones.
    let chosen: Vec<&Found> = if o.skills.iter().any(|s| s == "*") {
        found.iter().collect()
    } else if o.skills.is_empty() {
        if found.len() > 1 {
            let _ = writeln!(out, "\n{}:", count(found.len()));
            for f in &found {
                let _ = writeln!(out, "  {:<28} {}", clean(&f.name), short(&f.description));
            }
            return fail(err, 2, "it holds several skills; pick with -s NAME (repeat it), or -s '*' for all");
        }
        found.iter().collect()
    } else {
        let mut picked = Vec::new();
        for want in o.skills {
            match found.iter().find(|f| &f.name == want) {
                Some(f) if picked.iter().all(|p: &&Found| p.name != f.name) => picked.push(f),
                Some(_) => {}
                None => {
                    let have: Vec<&str> = found.iter().take(20).map(|f| f.name.as_str()).collect();
                    return fail(err, 2, &format!("no skill named {want} here (it has: {})", have.join(", ")));
                }
            }
        }
        picked
    };
    if o.name.is_some() && chosen.len() != 1 {
        return fail(err, 2, "--as renames one skill; choose exactly one with -s NAME");
    }

    let dest_root = dest_root(o.home, o.cwd, o.global);
    let mut plans = Vec::new();
    for f in &chosen {
        let name = o.name.unwrap_or(&f.name);
        if fs::symlink_metadata(dest_root.join(name)).is_ok() {
            return fail(err, 1, &format!("\"{name}\" is already installed in {}; delete that folder first", dest_root.display()));
        }
        match plan(name, &f.dir) {
            Ok(p) => plans.push((p, f)),
            Err(why) => return fail(err, 1, &why),
        }
    }

    let _ = writeln!(out);
    if let Some(f) = &held {
        let _ = writeln!(out, "From     {}", clean(&f.url));
        let _ = writeln!(out, "Commit   {}", clean(&f.commit));
    } else {
        let _ = writeln!(out, "From     {}", clean(&dir.display().to_string()));
    }
    let _ = writeln!(out, "Into     {}", clean(&dest_root.display().to_string()));
    for (p, f) in &plans {
        let _ = writeln!(out, "\n  {}  {}", clean(&p.name), clean(&f.description));
        let extra = p.files.saturating_sub(1);
        let _ = writeln!(
            out,
            "    {} file{}, {} KB{}",
            p.files,
            if p.files == 1 { "" } else { "s" },
            p.bytes.div_ceil(1024),
            if extra > 0 { format!(" ({extra} besides SKILL.md)") } else { String::new() }
        );
        for s in p.skipped.iter().take(3) {
            let _ = writeln!(out, "    left out: {}", clean(s));
        }
    }
    let _ = writeln!(
        out,
        "\nA skill is instructions your model will follow, and a folder may hold scripts. \
         forge never runs them itself. Read them before you install."
    );
    if !o.yes {
        let _ = write!(out, "Install {}? [y/N] ", count(plans.len()));
        let _ = out.flush();
        let mut line = String::new();
        let _ = input.read_line(&mut line);
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            let _ = writeln!(out, "\nNothing was installed.");
            return 1;
        }
    }
    let mut done = Vec::new();
    for (p, _) in &plans {
        match copy(p, &dest_root) {
            Ok(()) => done.push(p.name.as_str()),
            Err(why) => {
                if !done.is_empty() {
                    let _ = writeln!(out, "Installed before the failure: {}", clean(&done.join(", ")));
                }
                return fail(err, 1, &why);
            }
        }
    }
    let _ = writeln!(out, "Installed {}. A new session picks them up.", clean(&done.join(", ")));
    0
}

/// A description for a list: one line, about 100 characters.
fn short(s: &str) -> String {
    let s = clean(s);
    if s.chars().count() <= 100 {
        return s;
    }
    let cut: String = s.chars().take(99).collect();
    format!("{cut}…")
}

fn count(n: usize) -> String {
    format!("{n} skill{}", if n == 1 { "" } else { "s" })
}

/// Text from a repository reaches the terminal here: control characters (an
/// escape sequence in a file name, say) are replaced.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

/// One skill folder that `discover` would read from a base folder.
struct Local {
    name: String,
    /// `.agents/skills` or `.forge-agent/skills`.
    dir: &'static str,
    path: PathBuf,
    /// A link: listed, never removed (the folder it leads to is not ours).
    link: bool,
    description: String,
}

/// The skills under `base`, in the order `discover` prefers them
/// (`.forge-agent` before `.agents`, then by name).
fn local(base: &Path) -> Vec<Local> {
    let mut all = Vec::new();
    for dir in skills::DIRS {
        let Ok(entries) = fs::read_dir(base.join(dir)) else { continue };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Ok(name) = entry.file_name().into_string() else { continue };
            let path = entry.path();
            if !skills::is_name(&name) || !path.join(FILE).is_file() {
                continue;
            }
            let link = fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
            let description = skills::read_plugin(&path.join(FILE), &path)
                .map(|f| skills::description(&f.text))
                .unwrap_or_default();
            all.push(Local { name, dir, path, link, description });
        }
    }
    all
}

/// The two bases, project first, as `(label, folder)`. Nothing is listed
/// twice when the project is the home folder.
fn bases<'a>(home: &'a Path, cwd: &'a Path) -> Vec<(&'static str, &'a Path)> {
    let same = matches!((fs::canonicalize(home), fs::canonicalize(cwd)), (Ok(a), Ok(b)) if a == b);
    if same { vec![("global", home)] } else { vec![("project", cwd), ("global", home)] }
}

/// A skill `discover` reads from the project or the home folder, as the list shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    pub name: String,
    /// `project` or `global`.
    pub scope: &'static str,
    /// `.agents/skills` or `.forge-agent/skills`.
    pub dir: &'static str,
    pub description: String,
    pub link: bool,
    /// Another skill of the same name loads instead of this one.
    pub hidden: bool,
}

/// What is installed, project first, in the order `discover` prefers.
pub fn installed(home: &Path, cwd: &Path) -> Vec<Installed> {
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (scope, base) in bases(home, cwd) {
        for l in local(base) {
            let hidden = !seen.insert(l.name.clone());
            rows.push(Installed { name: l.name, scope, dir: l.dir, description: l.description, link: l.link, hidden });
        }
    }
    rows
}

/// Where `install` puts skills: the project's `.agents/skills`, or the home folder's.
pub fn dest_root(home: &Path, cwd: &Path, global: bool) -> PathBuf {
    if global { home } else { cwd }.join(".agents/skills")
}

/// `forge skill list`: the skills `discover` reads from the project and the
/// home folder. Plugin skills are `forge plugin list`'s.
pub fn list(home: &Path, cwd: &Path, out: &mut dyn Write, _err: &mut dyn Write) -> u8 {
    let rows = installed(home, cwd);
    if rows.is_empty() {
        let _ = writeln!(out, "No skills in .agents/skills or ~/.agents/skills. Add one with: forge skill install owner/repo");
        return 0;
    }
    let _ = writeln!(out, "{:<26} {:<8} {:<22} NOTE", "NAME", "WHERE", "FOLDER");
    for r in rows {
        let mut note = Vec::new();
        if r.hidden {
            note.push("hidden by an earlier one".to_owned());
        }
        if r.link {
            note.push("a link".to_owned());
        }
        note.push(short(&r.description));
        let _ = writeln!(out, "{:<26} {:<8} {:<22} {}", clean(&r.name), r.scope, r.dir, note.join("; "));
    }
    0
}

/// `forge skill remove NAME [-g]`. Exit codes as `install`.
///
/// What may be deleted: a real folder directly under `.agents/skills` or
/// `.forge-agent/skills` of the project (or of the home folder with `-g`), named
/// by a name this module's own scan returned. A name is never joined to a path
/// until it matched; a link is refused; `remove_dir_all` does not follow links
/// inside. NAIVE: no trash, no undo, and a folder you edited is deleted as is.
#[allow(clippy::too_many_arguments)]
pub fn remove(
    home: &Path,
    cwd: &Path,
    name: &str,
    global: bool,
    yes: bool,
    interactive: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let fail = |err: &mut dyn Write, code: u8, why: &str| {
        let _ = writeln!(err, "forge skill remove: {}", clean(why));
        code
    };
    let target = match removal(home, cwd, name, global) {
        Ok(t) => t,
        Err(why) => return fail(err, 1, &why),
    };
    if !yes && !interactive {
        return fail(err, 2, "there is no terminal to ask on; add --yes to remove without asking");
    }
    if !yes {
        let _ = writeln!(
            out,
            "Remove {} from {}? It deletes that folder and cannot be undone.",
            clean(name),
            clean(&target.path.display().to_string())
        );
        let _ = write!(out, "Remove {}? [y/N] ", clean(name));
        let _ = out.flush();
        let mut line = String::new();
        let _ = input.read_line(&mut line);
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            let _ = writeln!(out, "\nNothing was removed.");
            return 1;
        }
    }
    match delete(&target) {
        Ok(()) => {
            let _ = writeln!(out, "Removed {}.", clean(name));
            0
        }
        Err(why) => fail(err, 1, &why),
    }
}

/// A skill folder that may be deleted: the checks have passed.
#[derive(Debug, Clone, PartialEq)]
pub struct Removal {
    pub path: PathBuf,
}

/// Decide whether `name` may be deleted, and which folder it is. Nothing is
/// changed. The name must match one this module's scan returned (so no path can
/// be typed); a link is refused; the folder must still sit directly in the
/// skills folder that was scanned.
pub fn removal(home: &Path, cwd: &Path, name: &str, global: bool) -> Result<Removal, String> {
    let (label, base) = if global { ("global", home) } else { ("project", cwd) };
    let here = local(base);
    let mut hits = here.iter().filter(|l| l.name == name);
    let (Some(found), second) = (hits.next(), hits.next()) else {
        let have: Vec<&str> = here.iter().map(|l| l.name.as_str()).collect();
        let hint = if global { "" } else { " (add -g for the ones in your home folder)" };
        return Err(format!(
            "no {label} skill named {name}{hint} (installed: {})",
            if have.is_empty() { "none".into() } else { have.join(", ") }
        ));
    };
    if second.is_some() {
        return Err(format!("{name} is in both .forge-agent/skills and .agents/skills; delete the folder you mean by hand"));
    }
    if found.link {
        return Err(format!("{name} is a link to another folder; delete the link yourself ({})", found.path.display()));
    }
    // The folder's real parent must still be the skills folder we scanned.
    let parent_ok = match (fs::canonicalize(&found.path), fs::canonicalize(base.join(found.dir))) {
        (Ok(p), Ok(skills_dir)) => p.parent() == Some(skills_dir.as_path()),
        _ => false,
    };
    if !parent_ok {
        return Err(format!("{name} does not sit directly in {}; not removed", found.dir));
    }
    Ok(Removal { path: found.path.clone() })
}

/// Delete what `removal` approved. `remove_dir_all` does not follow links inside.
pub fn delete(r: &Removal) -> Result<(), String> {
    fs::remove_dir_all(&r.path).map_err(|e| format!("cannot remove {}: {e}", r.path.display()))
}
