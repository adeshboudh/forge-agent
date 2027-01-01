//! Pictures a tool returned, kept beside the session's log.
//!
//! The log says *that* there was a picture and in which file; the bytes are in
//! the session's artifacts folder, where long command output already goes. In
//! the log itself a screenshot would be one line of a megabyte of base64, in a
//! file that is meant to be read with `grep`.
//!
//! So a picture can go missing while the log is whole. That is a note to the
//! model and never an error: a session must open without its pictures.

use std::io::Write;
use std::path::{Component, Path};
use std::sync::Arc;

use crate::agent::events::Picture;
use crate::providers::provider::{Image, ImageKind};
use crate::tools::bash::create_artifact;

/// More from one call are dropped, with a note. Meta takes 50 in a request.
pub const MAX_PER_CALL: usize = 4;
/// Far above a screenshot of a window (well under 1 MB), far below Meta's 50 MB.
pub const MAX_BYTES: usize = 5 * 1024 * 1024;

/// Keep `bytes` in `dir`. The format is read from the bytes: what the sender
/// calls them is a claim by a program we do not trust.
pub fn save(dir: &Path, call_id: &str, bytes: &[u8]) -> Result<Picture, String> {
    if bytes.len() > MAX_BYTES {
        return Err(format!("it is larger than {} MB", MAX_BYTES / 1024 / 1024));
    }
    let kind = ImageKind::of(bytes).ok_or("it is not a PNG, JPEG or WebP")?;
    let (mut file, path) = create_artifact(dir, call_id, kind.extension())
        .and_then(|(mut file, path)| file.write_all(bytes).map(|()| (file, path)))
        .map_err(|e| format!("it could not be saved: {e}"))?;
    file.flush().map_err(|e| format!("it could not be saved: {e}"))?;
    let name = path.file_name().unwrap_or_default();
    Ok(Picture {
        file: name.to_string_lossy().into_owned(),
        kind,
        bytes: bytes.len() as u64,
    })
}

/// Read a picture the log refers to.
///
/// NAIVE: blocking reads, for every picture on every request. They are small,
/// and old ones leave the context (`compaction::plan_picture_prune`).
pub fn load(dir: Option<&Path>, picture: &Picture) -> Result<Image, String> {
    let gone = || "its file is gone".to_owned();
    let name = Path::new(&picture.file);
    // A name and nothing else. The log is a file too, and one that was edited
    // must not make forge send `../../.ssh/id_rsa` to a provider.
    let mut parts = name.components();
    if !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) {
        return Err(gone());
    }
    let path = dir.ok_or_else(gone)?.join(name);
    // Not through a link, for the same reason.
    let meta = std::fs::symlink_metadata(&path).map_err(|_| gone())?;
    if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
        return Err(gone());
    }
    let data = std::fs::read(&path).map_err(|_| gone())?;
    let kind = ImageKind::of(&data).ok_or_else(gone)?;
    Ok(Image {
        kind,
        data: Arc::from(data),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    #[test]
    fn a_picture_comes_back_as_it_was_and_a_reused_call_id_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let first = save(dir.path(), "call/../1", PNG).unwrap();
        let second = save(dir.path(), "call/../1", b"\xff\xd8\xff jpeg").unwrap();
        let third = save(dir.path(), "call/../1", PNG).unwrap();
        assert_eq!(
            [&first.file, &second.file, &third.file],
            ["call1.png", "call1.jpg", "call1-2.png"]
        );
        let image = load(Some(dir.path()), &first).unwrap();
        assert_eq!((image.kind, &*image.data), (ImageKind::Png, PNG));
    }

    #[test]
    fn what_is_not_a_picture_or_is_too_large_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        assert!(save(dir.path(), "c", b"<svg onload=x>").is_err());
        let mut big = PNG.to_vec();
        big.resize(MAX_BYTES + 1, 0);
        assert!(save(dir.path(), "c", &big).unwrap_err().contains("larger"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_log_cannot_name_a_file_outside_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("artifacts");
        std::fs::create_dir(&dir).unwrap();
        // It even is a picture, so only the name can be what stops it.
        let outside = root.path().join("private.png");
        std::fs::write(&outside, PNG).unwrap();
        let named = |file: &str| Picture {
            file: file.into(),
            kind: ImageKind::Png,
            bytes: 1,
        };
        for file in ["../private.png", outside.to_str().unwrap(), "", ".", "gone.png"] {
            assert!(load(Some(&dir), &named(file)).is_err(), "{file}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, dir.join("link.png")).unwrap();
            assert!(load(Some(&dir), &named("link.png")).is_err());
        }
        assert!(load(None, &named("private.png")).is_err());
    }
}
