//! Workspace path containment (ARCHITECTURE.md section 9).
//!
//! This module alone decides whether a path is inside the workspace. Every
//! path comes from the model, so it is hostile input by default.
//!
//! NAIVE: the check and the later open are two steps, so a process that swaps a
//! directory for a symlink in between wins. Production closes that by resolving
//! relative to an open directory (`openat2` with `RESOLVE_BENEATH` on Linux).
//! We revisit it with sandboxing.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// Same limit the Linux kernel uses before giving up with `ELOOP`.
const MAX_SYMLINK_HOPS: u32 = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub absolute: PathBuf,
    pub relative: PathBuf,
}

/// Is `target` at or beneath `root`, both already absolute and resolved?
///
/// `Path::starts_with` compares whole components, unlike `str::starts_with`,
/// so `/repo-evil` is not inside `/repo`.
pub fn is_inside(root: &Path, target: &Path) -> bool {
    target.starts_with(root)
}

/// A directory that holds only credentials. Walkers do not enter it.
pub fn is_private_dir(name: &str) -> bool {
    [".ssh", ".aws", ".gnupg"]
        .iter()
        .any(|private| name.eq_ignore_ascii_case(private))
}

/// Does this path name a file that usually holds credentials?
///
/// Whatever a tool reads is sent to the model provider and written to the
/// session log, so these are refused outright.
///
/// NAIVE: judged by name only. A key pasted into another file, or a hard link
/// to one of these, gets through. Production also scans content. Tools that
/// walk directories (`grep`) must call this for every file they find.
pub fn is_secret(relative: &Path) -> bool {
    const NAMES: [&str; 9] = [
        ".netrc",
        ".npmrc",
        ".pypirc",
        "credentials",
        "credentials.json",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
        "id_rsa",
    ];
    // A template names the variables and holds no values, so it may be read:
    // `.env.example`, and as well `.env.staging.example` or
    // `.env.production.sample`. Anything else that starts with `.env` is not.
    const TEMPLATE_ENDS: [&str; 3] = [".example", ".sample", ".template"];

    let lower: Vec<String> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    if lower.iter().any(|part| is_private_dir(part)) {
        return true;
    }
    let Some(name) = lower.last().map(String::as_str) else {
        return false;
    };
    if name.starts_with(".env.") && TEMPLATE_ENDS.iter().any(|end| name.ends_with(end)) {
        return false;
    }
    NAMES.contains(&name)
        || name.starts_with(".env.")
        || [".env", ".pem", ".key"]
            .iter()
            .any(|end| name.ends_with(end))
}

/// Resolve a path that is about to be read. Besides the workspace, this
/// session's own artifacts folder is readable: saved command output. A folder inside it may be named too (so one `grep`
/// can search every saved segment), nothing else outside the workspace may, and nothing here is writable (see `resolve_for_write`).
pub fn resolve_for_read(
    input: &str,
    workspace_root: &Path,
    artifacts_dir: Option<&Path>,
) -> Result<Resolved, String> {
    let requested = Path::new(input);
    // Both sides are canonical, so `..` and symlinks cannot lead back out.
    if requested.is_absolute()
        && let Some(Ok(dir)) = artifacts_dir.map(Path::canonicalize)
        && let Ok(file) = requested.canonicalize()
        && file.starts_with(&dir)
        && (file.is_file() || file.is_dir())
    {
        return Ok(Resolved {
            absolute: file.clone(),
            relative: file,
        });
    }
    resolve_in_workspace(input, workspace_root)
}

/// Resolve a path that is about to be changed.
///
/// On top of the read rules, `.git`, `.forge-agent` and `.agents/skills` are off
/// limits. A file written into `.git/hooks` runs on the next commit without any
/// approval, and forge's own settings and skills must not be edited by the model
/// they govern. `.agents/skills` is where `npx skills add` puts skills, which forge
/// reads too (see `skills`); the rest of `.agents/` is other tools' and stays open.
pub fn resolve_for_write(input: &str, workspace_root: &Path) -> Result<Resolved, String> {
    let found = resolve_in_workspace(input, workspace_root)?;
    let requested = Path::new(input);
    let protected = [found.relative.as_path(), requested].iter().any(|path| {
        let names: Vec<_> = path.components().map(|c| c.as_os_str()).collect();
        names.iter().any(|name| {
            name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".forge-agent")
        }) || names.windows(2).any(|pair| {
            pair[0].eq_ignore_ascii_case(".agents") && pair[1].eq_ignore_ascii_case("skills")
        })
    });
    if protected {
        return Err(format!(
            "{input} is inside a protected directory, so it is not written"
        ));
    }
    Ok(found)
}

/// Fold `.` and `..` textually, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn parts(path: &Path) -> impl DoubleEndedIterator<Item = OsString> + '_ {
    path.components().map(|c| c.as_os_str().to_owned())
}

/// Follow every symlink, one component at a time.
///
/// `Path::canonicalize` is not enough: it fails on a missing target, and a
/// *dangling* symlink looks missing while still redirecting a later write.
/// So we read each link ourselves and keep going, whether or not it exists.
fn resolve_links(path: &Path) -> Result<PathBuf, String> {
    let mut pending: VecDeque<OsString> = parts(path).collect();
    let mut resolved = PathBuf::new();
    let mut hops = 0;

    while let Some(part) = pending.pop_front() {
        // Only link targets can still contain these.
        if part == "." {
            continue;
        }
        if part == ".." {
            resolved.pop();
            continue;
        }
        // Pushing "/" replaces the whole path, which is what an absolute link means.
        resolved.push(&part);
        // A drive prefix (`\\?\C:`) or a root has no name and is never a link.
        // Windows refuses to read its metadata ("Incorrect function"), so a
        // canonical Windows path would fail here before its first folder.
        if resolved.file_name().is_none() {
            continue;
        }

        match resolved.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err("too many symbolic links".into());
                }
                let target = resolved.read_link().map_err(|e| e.to_string())?;
                resolved.pop();
                for next in parts(&target).rev() {
                    pending.push_front(next);
                }
            }
            Ok(_) => {}
            // Nothing there yet: legitimate for a file about to be written.
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(e) => return Err(format!("cannot resolve path: {e}")),
        }
    }
    Ok(resolved)
}

/// Resolve a model-supplied path against the workspace, or say why not.
///
/// The error is a plain message because it goes back to the model, which can
/// correct itself on the next turn.
pub fn resolve_in_workspace(input: &str, workspace_root: &Path) -> Result<Resolved, String> {
    if input.is_empty() {
        return Err("path is empty".into());
    }
    if input.contains('\0') {
        return Err("path contains a null byte".into());
    }

    let root = workspace_root
        .canonicalize()
        .map_err(|e| format!("cannot open workspace: {e}"))?;
    // `join` with an absolute input discards `root`; containment catches that.
    let requested = normalize(&root.join(input));
    let absolute = resolve_links(&requested)?;

    let Ok(relative) = absolute.strip_prefix(&root) else {
        return Err(format!(
            "path escapes the workspace: {input} resolves outside {}",
            root.display()
        ));
    };
    // Both names: a harmless one may link to a secret, and the reverse.
    let asked_for = requested.strip_prefix(&root).unwrap_or(&requested);
    if is_secret(relative) || is_secret(asked_for) {
        return Err(format!(
            "{input} looks like a secrets file, so it is not read"
        ));
    }
    let relative = if relative.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        relative.to_path_buf()
    };
    Ok(Resolved { absolute, relative })
}
