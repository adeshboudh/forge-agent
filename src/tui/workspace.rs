//! Where the agent is working, for the header: the git branch and the
//! directory.
//!
//! The branch is read from `.git/HEAD` rather than by running `git`: a file
//! read costs microseconds and cannot hang or prompt, and the header re-reads
//! it every second because the agent itself may switch branches. NAIVE: it
//! reads only what HEAD says. A repository with a corrupt HEAD, or one that
//! is not git (jj, a bare worktree layout we do not follow), shows no branch.

use std::path::{Path, PathBuf};

/// The current branch of the repository holding `dir`, or a short commit id
/// when HEAD is detached. `None` outside a repository.
pub fn branch(dir: &Path) -> Option<String> {
    let head = dir.ancestors().find_map(|d| head_file(&d.join(".git")))?;
    let text = std::fs::read_to_string(head).ok()?;
    let text = text.trim();
    match text.strip_prefix("ref: refs/heads/") {
        Some(name) => Some(name.to_owned()),
        // Detached: a bare commit id. Seven characters, as `git log` abbreviates.
        None if text.len() >= 7 && text.chars().all(|c| c.is_ascii_hexdigit()) => {
            Some(text[..7].to_owned())
        }
        None => None,
    }
}

/// `.git` is a folder in a clone and a file ("gitdir: ...") in a linked
/// worktree or a submodule; either way HEAD is in the folder it names.
fn head_file(git: &Path) -> Option<PathBuf> {
    if git.is_dir() {
        return Some(git.join("HEAD"));
    }
    let text = std::fs::read_to_string(git).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    let target = Path::new(target);
    let base = git.parent()?;
    Some(base.join(target).join("HEAD"))
}

/// What the header says about where the agent works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub branch: Option<String>,
    pub dir: String,
}

/// The place for `cwd`: read from disk, so call it on the refresh timer and
/// not once per frame.
pub fn place(cwd: &Path, home: Option<&Path>) -> Place {
    Place {
        branch: branch(cwd),
        dir: tidy(cwd, home),
    }
}

/// A path as a person writes it: `~/Projects/forge-agent`.
pub fn tidy(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo(head: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/HEAD"), head).unwrap();
        dir
    }

    #[test]
    fn a_branch_is_read_from_head_and_found_from_a_subfolder() {
        let dir = repo("ref: refs/heads/feat/rust-core\n");
        let deep = dir.path().join("src/tui");
        fs::create_dir_all(&deep).unwrap();
        assert_eq!(branch(&deep).as_deref(), Some("feat/rust-core"));
    }

    #[test]
    fn a_detached_head_shows_a_short_commit_id() {
        let dir = repo("89dc1d7a3b0f4e5d6c7b8a9f0e1d2c3b4a5f6e7d\n");
        assert_eq!(branch(dir.path()).as_deref(), Some("89dc1d7"));
    }

    #[test]
    fn a_linked_worktree_follows_its_gitdir_file() {
        let main = repo("ref: refs/heads/main\n");
        let work = main.path().join(".git/worktrees/w");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
        let tree = tempfile::tempdir().unwrap();
        fs::write(
            tree.path().join(".git"),
            format!("gitdir: {}\n", work.display()),
        )
        .unwrap();
        assert_eq!(branch(tree.path()).as_deref(), Some("topic"));
    }

    #[test]
    fn outside_a_repository_or_with_a_broken_head_there_is_no_branch() {
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(branch(plain.path()), None);
        assert_eq!(branch(repo("garbage").path()), None);
    }

    #[test]
    fn home_becomes_a_tilde() {
        let home = Path::new("/home/a");
        assert_eq!(tidy(Path::new("/home/a/p/forge"), Some(home)), "~/p/forge");
        assert_eq!(tidy(home, Some(home)), "~");
        assert_eq!(tidy(Path::new("/srv/x"), Some(home)), "/srv/x");
        assert_eq!(tidy(Path::new("/srv/x"), None), "/srv/x");
    }
}
