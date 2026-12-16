//! The terminal log: what a terminal has finished printing, kept on disk so the
//! model can search it after it scrolled out of view (docs/adr/0002).
//!
//! The model is shown at most `max_output_bytes` of a terminal's output per
//! call, so a long build's early errors are gone from what it can see. Without
//! a copy they are gone for good. The copy is plain text, one file per segment,
//! under the session's artifacts folder, where `grep` and `read_file` already
//! may read (bash saves its long output there too).
//!
//! It is a rolling window, not an archive. A segment is closed after 25 MiB or
//! an hour, and deleted once its newest line is more than 12 hours old; the
//! whole log is held under 50 MiB. Age needs segments: truncating one big file
//! from the front would rewrite it on every cut. There is no timer. The sweep
//! runs when a segment closes and when the model looks at the terminal, which
//! is the only time anyone could notice a stale file.
//!
//! NAIVE, on purpose: the numbers are constants, not settings; the hour and
//! size limits are per terminal, not across terminals; a log that cannot be
//! written is dropped for good, not retried; and a line wrapped across a
//! segment boundary is split in two there.
//!
//! A log that fails must never stop the terminal: it records why and goes quiet,
//! and the caller tells the model once.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::platform::{create_private_dir, private_file};

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A segment is closed once it reaches this many bytes...
    pub segment_bytes: u64,
    /// ...or has been open this long.
    pub segment_age: Duration,
    /// A closed segment is deleted once its newest line is older than this.
    pub max_age: Duration,
    /// All segments together stay under this, oldest deleted first.
    pub max_total: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            segment_bytes: 25 * 1024 * 1024,
            segment_age: Duration::from_secs(60 * 60),
            max_age: Duration::from_secs(12 * 60 * 60),
            max_total: 50 * 1024 * 1024,
        }
    }
}

struct Segment {
    path: PathBuf,
    bytes: u64,
    opened: SystemTime,
    last_write: SystemTime,
}

pub struct TerminalLog {
    dir: PathBuf,
    limits: Limits,
    closed: VecDeque<Segment>,
    current: Option<(File, Segment)>,
    next: u32,
    /// The last line written has no newline yet: the next text supplies it.
    open_line: bool,
    lines: u64,
    /// Why nothing more is being written, once something went wrong.
    failure: Option<String>,
}

impl TerminalLog {
    /// Makes the folder (owner-only); the first segment is opened by the first
    /// text, so a silent terminal leaves no empty file.
    pub fn create(dir: &Path, limits: Limits) -> Result<Self, String> {
        create_private_dir(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(Self {
            dir: dir.to_owned(),
            limits,
            closed: VecDeque::new(),
            current: None,
            next: 1,
            open_line: false,
            lines: 0,
            failure: None,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Newlines written so far, which is how many lines `grep -c ''` would count.
    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// Why the log stopped, if it did.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Add finished text. It may begin with the newline that ends the previous
    /// line (the emulator hands text over that way) and may end mid-line.
    pub fn append(&mut self, text: &str, now: SystemTime) {
        if text.is_empty() || self.failure.is_some() {
            return;
        }
        if let Err(error) = self.write(text, now) {
            self.failure = Some(error.to_string());
            // Nothing will be written again, so nothing keeps these files alive.
            self.current = None;
        }
    }

    fn write(&mut self, text: &str, now: SystemTime) -> std::io::Result<()> {
        let mut text = text;
        let due = self.current.as_ref().is_some_and(|(_, segment)| {
            segment.bytes >= self.limits.segment_bytes
                || since(now, segment.opened) >= self.limits.segment_age
        });
        if due {
            self.close_current()?;
            self.sweep(now);
        }
        if self.current.is_none() {
            // An earlier segment ended its last line already, so the break the
            // text starts with is there; a first segment has nothing before it.
            if self.next > 1 && !self.open_line {
                text = text.strip_prefix('\n').unwrap_or(text);
            }
            self.open_segment(now)?;
        }
        let (file, segment) = self.current.as_mut().expect("opened above");
        file.write_all(text.as_bytes())?;
        segment.bytes += text.len() as u64;
        segment.last_write = now;
        self.lines += text.bytes().filter(|&b| b == b'\n').count() as u64;
        self.open_line = !text.ends_with('\n');
        Ok(())
    }

    fn open_segment(&mut self, now: SystemTime) -> std::io::Result<()> {
        let path = self.dir.join(format!("{:04}.log", self.next));
        self.next += 1;
        let file = private_file(OpenOptions::new().write(true).create_new(true)).open(&path)?;
        self.current = Some((
            file,
            Segment {
                path,
                bytes: 0,
                opened: now,
                last_write: now,
            },
        ));
        Ok(())
    }

    /// End the open line (so a segment is made of whole lines) and move the
    /// current segment to the closed ones.
    fn close_current(&mut self) -> std::io::Result<()> {
        if let Some((mut file, mut segment)) = self.current.take() {
            if self.open_line {
                file.write_all(b"\n")?;
                segment.bytes += 1;
                self.lines += 1;
                self.open_line = false;
            }
            self.closed.push_back(segment);
        }
        Ok(())
    }

    /// Delete what is too old or past the size limit. Best effort: a file that
    /// cannot be deleted is left, and tried again at the next sweep.
    pub fn sweep(&mut self, now: SystemTime) {
        // A segment nobody has written to for the whole window holds only old
        // lines, so the open one can go too.
        let idle = self
            .current
            .as_ref()
            .is_some_and(|(_, segment)| since(now, segment.last_write) > self.limits.max_age);
        if idle {
            let _ = self.close_current();
        }
        while let Some(oldest) = self.closed.front() {
            if since(now, oldest.last_write) <= self.limits.max_age {
                break;
            }
            let _ = std::fs::remove_file(&oldest.path);
            self.closed.pop_front();
        }
        let open_bytes = self.current.as_ref().map_or(0, |(_, s)| s.bytes);
        while self.closed.iter().map(|s| s.bytes).sum::<u64>() + open_bytes > self.limits.max_total
        {
            let Some(oldest) = self.closed.pop_front() else {
                break;
            };
            let _ = std::fs::remove_file(&oldest.path);
        }
    }

    /// The terminal ended: add what was still on its screen, and close.
    pub fn finish(&mut self, screen: &str, now: SystemTime) {
        if !screen.is_empty() {
            let separator = if self.open_line { "\n" } else { "" };
            self.append(&format!("{separator}{screen}\n"), now);
        }
        if self.failure.is_none() {
            let _ = self.close_current();
        }
    }
}

/// How long ago `then` was, never negative (a clock set back is "just now").
fn since(now: SystemTime, then: SystemTime) -> Duration {
    now.duration_since(then).unwrap_or(Duration::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    fn at(hours: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + HOUR * (1000 + hours as u32)
    }

    fn small() -> Limits {
        Limits {
            segment_bytes: 100,
            ..Limits::default()
        }
    }

    /// Everything in the folder, oldest segment first, as one text.
    fn everything(dir: &Path) -> String {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        names.sort();
        names
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect()
    }

    fn files(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn text_is_written_as_it_comes_and_lines_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = TerminalLog::create(&dir.path().join("t1"), Limits::default()).unwrap();
        assert_eq!(files(log.dir()), 0, "a silent terminal leaves no file");
        log.append("one", at(0));
        log.append("\ntwo", at(0));
        log.append("\nthree", at(0));
        assert_eq!(everything(log.dir()), "one\ntwo\nthree");
        assert_eq!(
            log.lines(),
            2,
            "newlines, so the open last line is not yet counted"
        );
    }

    #[test]
    fn the_screen_left_at_the_end_is_added_as_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = TerminalLog::create(&dir.path().join("t"), Limits::default()).unwrap();
        log.append("one\ntwo", at(0));
        log.finish("three\nfour", at(0));
        assert_eq!(everything(log.dir()), "one\ntwo\nthree\nfour\n");
        // A program that printed less than a screen has only the screen.
        let mut short = TerminalLog::create(&dir.path().join("s"), Limits::default()).unwrap();
        short.finish("only\nthis", at(0));
        assert_eq!(everything(short.dir()), "only\nthis\n");
    }

    #[test]
    fn a_segment_closes_at_its_size_and_no_line_is_lost_or_doubled() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = TerminalLog::create(&dir.path().join("t"), small()).unwrap();
        let mut want = String::new();
        for i in 1..=40 {
            // The emulator's shape: each row after the first starts with the break.
            log.append(
                &format!("{}line {i:02} xxxxxxxx", if i == 1 { "" } else { "\n" }),
                at(0),
            );
            want.push_str(&format!("line {i:02} xxxxxxxx\n"));
        }
        log.finish("", at(0));
        assert!(files(log.dir()) > 3, "{} files", files(log.dir()));
        assert_eq!(everything(log.dir()), want);
        // Every segment is whole lines: it ends in a newline and starts with text.
        for entry in std::fs::read_dir(log.dir()).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(text.ends_with('\n') && !text.starts_with('\n'), "{text:?}");
        }
    }

    #[test]
    fn a_segment_closes_after_an_hour_even_if_it_is_small() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = TerminalLog::create(&dir.path().join("t"), Limits::default()).unwrap();
        log.append("early", at(0));
        log.append("\nstill the first", at(0) + Duration::from_secs(30 * 60));
        assert_eq!(files(log.dir()), 1);
        log.append("\nlater", at(2));
        assert_eq!(files(log.dir()), 2);
        assert_eq!(everything(log.dir()), "early\nstill the first\nlater");
    }

    #[test]
    fn a_segment_whose_newest_line_is_older_than_the_window_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = TerminalLog::create(&dir.path().join("t"), Limits::default()).unwrap();
        log.append("from the start", at(0));
        log.append("\nan hour later", at(2)); // closes the first segment
        assert_eq!(files(log.dir()), 2);
        log.sweep(at(11));
        assert_eq!(files(log.dir()), 2, "11 hours after the first: kept");
        log.sweep(at(13));
        assert_eq!(files(log.dir()), 1, "13 hours: the first segment is gone");
        assert_eq!(everything(log.dir()), "an hour later");
    }

    #[test]
    fn a_terminal_that_went_quiet_loses_its_log_when_the_window_passes() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = TerminalLog::create(&dir.path().join("t"), Limits::default()).unwrap();
        log.append("a server's last words", at(0));
        log.sweep(at(5));
        assert_eq!(files(log.dir()), 1);
        log.sweep(at(13));
        assert_eq!(files(log.dir()), 0, "nothing in it is recent any more");
        // It starts again when the terminal speaks.
        log.append("\nback", at(14));
        assert_eq!(everything(log.dir()), "back");
    }

    #[test]
    fn the_total_stays_under_the_cap_and_the_newest_survives() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            segment_bytes: 100,
            max_total: 350,
            ..Limits::default()
        };
        let mut log = TerminalLog::create(&dir.path().join("t"), limits).unwrap();
        for i in 1..=60 {
            log.append(
                &format!(
                    "{}line {i:02} xxxxxxxxxxxxxxxx",
                    if i == 1 { "" } else { "\n" }
                ),
                at(0),
            );
        }
        log.sweep(at(0));
        let total: u64 = std::fs::read_dir(log.dir())
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        assert!(total <= 350, "{total} bytes");
        let text = everything(log.dir());
        assert!(
            text.contains("line 60") && !text.contains("line 01"),
            "{text}"
        );
    }

    #[test]
    fn a_log_that_cannot_be_written_goes_quiet_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("t");
        let mut log = TerminalLog::create(&folder, Limits::default()).unwrap();
        log.append("fine", at(0));
        assert!(log.failure().is_none());
        // The disk goes away under it: the folder is deleted.
        std::fs::remove_dir_all(&folder).unwrap();
        log.append("\nlost", at(2));
        log.append("\nand then lost again", at(3));
        let why = log.failure().expect("it should have noticed");
        assert!(!why.is_empty());
        // It never panics and never tries again.
        log.finish("screen", at(4));
        assert!(!folder.exists());
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        // A file where the folder should go.
        assert!(TerminalLog::create(&blocker.join("t"), Limits::default()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_files_are_readable_by_their_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut log = TerminalLog::create(&dir.path().join("t"), Limits::default()).unwrap();
        log.append("secret-ish", at(0));
        let entry = std::fs::read_dir(log.dir())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(
            entry.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let folder = std::fs::metadata(log.dir()).unwrap().permissions().mode() & 0o777;
        assert_eq!(folder, 0o700);
    }
}
