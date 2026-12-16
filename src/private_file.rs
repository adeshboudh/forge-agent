//! Write a small file so that nobody can ever read half of it, or read it who
//! should not. Shared by everything under `~/.forge-agent` that holds settings.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use crate::platform::{create_private_dir, private_file};

/// Replace `dir/name` with `bytes`.
///
/// The directory is created 0700. The bytes go to a temp file created 0600 in
/// the same directory (so there is no moment when the content sits in a file
/// others can read), are flushed to disk, and are renamed over the real file.
/// The old file is whole until the instant the new one replaces it, so a crash
/// leaves one or the other, never a torn file.
///
/// NAIVE: two writers at once can each read the old content and the second
/// rename drops the first's change. A lock file would fix it; nothing writes
/// these files concurrently yet.
pub fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    create_private_dir(dir)?;
    let temp = dir.join(format!("{name}.tmp{}", std::process::id()));
    let written = (|| {
        let mut file = private_file(OpenOptions::new().write(true).create_new(true)).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, dir.join(name))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}
