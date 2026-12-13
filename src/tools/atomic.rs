//! Replace a file in one step: write a temporary file beside it, then rename.
//! A crash leaves the old content or the new, never half of each.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub fn replace(path: &Path, content: &[u8]) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.forge-{}", std::process::id()));
    // `create_new` refuses to follow anything already planted at that name.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    // Permissions go on before the content, so a private file is never briefly
    // readable by others, and an executable script stays executable.
    let written = fs::metadata(path)
        .map_or(Ok(()), |existing| {
            file.set_permissions(existing.permissions())
        })
        .and_then(|()| file.write_all(content))
        .and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}
