//! `forge plugin install`: the `/plugins` screen's look-first-then-copy for a
//! person at a shell or a script. It is a front for `plugins::fetch_rev`,
//! `preview` and `install`, so every guard lives in one place; this file only
//! decides what the words typed mean, prints what was found, and asks.
//!
//! Superpowers' README gives each agent one line (`devin plugins install
//! obra/superpowers`, `pi install git:github.com/obra/superpowers`) and leaves
//! updating to the agent. We do the same for install; update needs a record of
//! where a plugin came from, which does not exist yet.
//!
//! `list` and `remove` are the same two screens' rows and `u` key, as commands.
//!
//! NAIVE: no `update` here yet, and the whole repository is the plugin (a
//! marketplace's entries are reached from the `/plugins` screen).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::plugins;

pub struct Install<'a> {
    /// The person's home folder; the plugin goes under it.
    pub home: &'a Path,
    /// Where the command was run, for a relative folder.
    pub cwd: &'a Path,
    pub target: &'a str,
    pub name: Option<&'a str>,
    /// Install without asking.
    pub yes: bool,
    /// A person can answer a question (stdin is a terminal).
    pub interactive: bool,
    /// URL schemes a clone may use: `["https"]` in the program.
    pub protocols: &'a [&'a str],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Resolved {
    Folder(PathBuf),
    Url(String),
}

/// What `target` means. A folder that exists wins over the GitHub reading of
/// the same words (`owner/repo` can be either). Nothing is run here.
pub fn resolve(target: &str, cwd: &Path, home: &Path) -> Result<Resolved, String> {
    if target.is_empty() || target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("give a folder, an https:// address, or owner/repo".into());
    }
    if target.contains("://") {
        // `fetch` decides which schemes are allowed.
        return Ok(Resolved::Url(target.to_owned()));
    }
    if target == "~" {
        return Ok(Resolved::Folder(home.to_owned()));
    }
    if let Some(rest) = target.strip_prefix("~/") {
        return Ok(Resolved::Folder(home.join(rest)));
    }
    let here = cwd.join(target);
    if here.is_dir() {
        return Ok(Resolved::Folder(here));
    }
    if target.starts_with(['.', '/']) {
        return Err(format!("there is no folder {target}"));
    }
    if let Some((owner, repo)) = target.split_once('/')
        && owner_ok(owner)
        && repo_ok(repo)
    {
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        return Ok(Resolved::Url(format!("https://github.com/{owner}/{repo}.git")));
    }
    Err(format!(
        "{target} is not a folder here, an https:// address, or owner/repo (a GitHub repository)"
    ))
}

fn owner_ok(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn repo_ok(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Exit code: 0 installed, 1 not installed (declined, refused, failed),
/// 2 a problem with how it was invoked (bad target, nobody to ask).
pub fn install(
    o: &Install,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
    cancel: &AtomicBool,
) -> u8 {
    let fail = |err: &mut dyn Write, code: u8, why: &str| {
        let _ = writeln!(err, "forge plugin install: {}", clean(why));
        code
    };
    let resolved = match resolve(o.target, o.cwd, o.home) {
        Ok(r) => r,
        Err(why) => return fail(err, 2, &why),
    };
    // Decide this before a byte is downloaded: with nobody to ask and no
    // --yes there is no way to say yes, and a script must not install silently.
    if !o.yes && !o.interactive {
        return fail(
            err,
            2,
            "there is no terminal to ask on; add --yes to install without asking",
        );
    }
    // The name is known from the address, so a clash is found before cloning.
    if let Resolved::Url(url) = &resolved {
        let planned = o.name.map(str::to_owned).unwrap_or_else(|| plugins::repo_name(url));
        if crate::skills::is_name(&planned)
            && std::fs::symlink_metadata(o.home.join(plugins::DIR).join(&planned)).is_ok()
        {
            return fail(err, 1, &format!("\"{planned}\" is already installed; uninstall it first"));
        }
    }
    // `held` keeps a clone alive until the end of this function, then deletes it.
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
    let name = o.name.map(str::to_owned).or_else(|| held.as_ref().map(|f| f.name.clone()));
    let p = match plugins::preview(o.home, &dir, name.as_deref()) {
        Ok(p) => p,
        Err(why) => return fail(err, 1, &why),
    };

    let _ = writeln!(out, "\nPlugin   {}", clean(&p.name));
    match &held {
        Some(f) => {
            let _ = writeln!(out, "From     {}", clean(&f.url));
            let _ = writeln!(out, "Commit   {}", clean(&f.commit));
        }
        None => {
            let _ = writeln!(out, "From     {}", clean(&dir.display().to_string()));
        }
    }
    let _ = writeln!(out, "\n{}", skill_count(p.skills.len()));
    for skill in p.skills.iter().take(12) {
        let _ = writeln!(out, "  {}", clean(skill));
    }
    if p.skills.len() > 12 {
        let _ = writeln!(out, "  and {} more", p.skills.len() - 12);
    }
    let _ = writeln!(
        out,
        "\n{} files, {} KB copied; nothing in it is run.",
        p.files,
        p.bytes.div_ceil(1024)
    );
    if !p.ignored.is_empty() {
        let _ = writeln!(out, "Not loaded: {} (they run programs).", clean(&p.ignored.join(", ")));
    }
    for left_out in p.skipped.iter().take(5) {
        let _ = writeln!(out, "Left out: {}", clean(left_out));
    }
    if p.skipped.len() > 5 {
        let _ = writeln!(out, "Left out: {} more", p.skipped.len() - 5);
    }
    let _ = writeln!(
        out,
        "\nIts skills are instructions your model will follow. Read them before you install."
    );

    if !o.yes {
        let _ = write!(out, "Install {}? [y/N] ", clean(&p.name));
        let _ = out.flush();
        let mut line = String::new();
        let _ = input.read_line(&mut line);
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            let _ = writeln!(out, "\nNothing was installed.");
            return 1;
        }
    }
    match plugins::install(o.home, &dir, name.as_deref()) {
        Ok(done) => {
            let _ = writeln!(
                out,
                "Installed {} ({}). It is on; a new session picks it up.",
                clean(&done.name),
                skill_count(done.skills.len())
            );
            if !done.ignored.is_empty() {
                let _ = writeln!(out, "Not loaded: {}.", clean(&done.ignored.join(", ")));
            }
            0
        }
        Err(why) => fail(err, 1, &why),
    }
}

fn skill_count(n: usize) -> String {
    format!("{n} skill{}", if n == 1 { "" } else { "s" })
}

/// Text from a repository or a remote reaches a terminal here, so control
/// characters (an escape sequence in a file name, say) are replaced.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

/// `forge plugin list`: what is installed, whether it is on, and what will not
/// load. Read from disk each time; nothing is cached.
pub fn list(home: &Path, out: &mut dyn Write, _err: &mut dyn Write) -> u8 {
    let mut found = plugins::scan(home);
    found.sort_by(|a, b| a.name.cmp(&b.name));
    if found.is_empty() {
        let _ = writeln!(
            out,
            "No plugins in ~/{}. Add one with: forge plugin install owner/repo",
            plugins::DIR
        );
        return 0;
    }
    let rows: Vec<[String; 4]> = found
        .iter()
        .map(|p| {
            [
                clean(&p.name),
                clean(p.version.as_deref().unwrap_or("-")),
                plugins::skills_of(p).len().to_string(),
                if p.enabled { "on" } else { "off" }.to_owned(),
            ]
        })
        .collect();
    let head = ["NAME", "VERSION", "SKILLS", "STATUS"];
    let width: Vec<usize> = (0..4)
        .map(|i| rows.iter().map(|r| r[i].chars().count()).chain([head[i].len()]).max().unwrap_or(0))
        .collect();
    let line = |cells: [&str; 4]| {
        format!(
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}",
            cells[0],
            cells[1],
            cells[2],
            cells[3],
            w0 = width[0],
            w1 = width[1],
            w2 = width[2],
            w3 = width[3]
        )
    };
    let _ = writeln!(out, "{}", line(head).trim_end());
    for (row, p) in rows.iter().zip(&found) {
        let mut text = line([&row[0], &row[1], &row[2], &row[3]]);
        if !p.ignored.is_empty() {
            text.push_str(&format!("  {} not loaded", clean(&p.ignored.join(", "))));
        }
        let _ = writeln!(out, "{}", text.trim_end());
    }
    0
}

/// `forge plugin remove <name>`: deletes the folder and forgets it was ever
/// switched off. The name must be one `scan` returns (a real folder directly
/// under the plugins folder, never a link), so no path can be typed here, and
/// `plugins::uninstall` checks the same again before it deletes.
///
/// NAIVE: no trash and no undo, as in the `/plugins` screen; the question is
/// the guard.
pub fn remove(
    home: &Path,
    name: &str,
    yes: bool,
    interactive: bool,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let fail = |err: &mut dyn Write, code: u8, why: &str| {
        let _ = writeln!(err, "forge plugin remove: {}", clean(why));
        code
    };
    let found = plugins::scan(home);
    let Some(plugin) = found.iter().find(|p| p.name == name) else {
        let mut names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
        names.sort_unstable();
        let have = if names.is_empty() {
            "nothing is installed".to_owned()
        } else {
            format!("installed: {}", names.join(", "))
        };
        return fail(err, 1, &format!("no plugin named {name} ({have})"));
    };
    if !yes && !interactive {
        return fail(
            err,
            2,
            "there is no terminal to ask on; add --yes to remove without asking",
        );
    }
    if !yes {
        let _ = writeln!(
            out,
            "Remove {} ({}) from {}? It deletes that folder and cannot be undone.",
            clean(&plugin.name),
            skill_count(plugins::skills_of(plugin).len()),
            clean(&plugin.root.display().to_string())
        );
        let _ = write!(out, "Remove {}? [y/N] ", clean(&plugin.name));
        let _ = out.flush();
        let mut line = String::new();
        let _ = input.read_line(&mut line);
        if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes") {
            let _ = writeln!(out, "\nNothing was removed.");
            return 1;
        }
    }
    match plugins::uninstall(home, name) {
        Ok(()) => {
            let _ = writeln!(
                out,
                "Removed {}. A session already running may still list its skills.",
                clean(name)
            );
            0
        }
        Err(why) => fail(err, 1, &why),
    }
}
