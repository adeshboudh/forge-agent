//! The one directory walk, so every searching tool skips the same things.

use std::path::Path;

use ignore::{Walk, WalkBuilder};

use crate::security::paths::is_private_dir;

/// Honours `.gitignore`, includes dotfiles, never enters `.git` or credential
/// directories, follows no symlinks and yields entries in name order.
pub fn walk(root: &Path) -> Walk {
    WalkBuilder::new(root)
        // Dotfiles such as `.github/` matter.
        .hidden(false)
        .require_git(false)
        // The same result on every machine.
        .git_global(false)
        .follow_links(false)
        .sort_by_file_name(Ord::cmp)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0 || (name != ".git" && !is_private_dir(&name))
        })
        .build()
}
