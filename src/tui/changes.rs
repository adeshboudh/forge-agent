//! What the agent changed, rebuilt from the session log.
//!
//! The log already holds everything needed: a `tool.call` for `edit_file`
//! carries `old_text` and `new_text`, one for `write_file` carries the whole
//! new content. So the diff panel needs no git and no file reads, and it shows
//! what *the agent* did, not whatever else is dirty in the folder. The cost is
//! that it can only show what the log says (see the NAIVE notes below).
//!
//! Pure data, no I/O: `Watch` feeds it events and the drawing code reads it.

use std::collections::HashMap;

use forge::agent::events::EditSite;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Same,
    Add,
    Del,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
}

/// One edit: a whole `edit_file` call, not a git-style hunk (an edit that
/// changes two far-apart lines is one hunk with the lines between them as
/// unchanged). Where it landed comes from the log (`site`), recorded by the
/// tool as it ran, because reading the file now would show a later state. An
/// edit with no site (a log from before it was recorded, a `write_file`, an
/// edit still waiting on approval) is shown without line numbers.
#[derive(Clone, Debug)]
pub struct Hunk {
    pub title: String,
    pub lines: Vec<Line>,
    pub site: Option<EditSite>,
}

impl Hunk {
    /// (added, removed) line counts.
    pub fn counts(&self) -> (usize, usize) {
        let count = |kind| self.lines.iter().filter(|l| l.kind == kind).count();
        (count(Kind::Add), count(Kind::Del))
    }
}

#[derive(Clone, Debug, Default)]
pub struct FileChange {
    pub path: String,
    pub hunks: Vec<Hunk>,
}

impl FileChange {
    pub fn counts(&self) -> (usize, usize) {
        self.hunks.iter().fold((0, 0), |(a, d), h| {
            let (ha, hd) = h.counts();
            (a + ha, d + hd)
        })
    }
}

#[derive(Debug, Default)]
pub struct Changes {
    files: Vec<FileChange>,
    /// Calls that have been asked for but have not finished, by call id. A
    /// call that fails, or is denied, never reaches `files`.
    inflight: HashMap<String, (String, Hunk)>,
}

impl Changes {
    pub fn files(&self) -> &[FileChange] {
        &self.files
    }

    /// A `tool.call`. Only the two tools that write files matter here; a
    /// call whose arguments do not parse is ignored (the tool will reject it).
    pub fn called(&mut self, id: &str, tool: &str, args: &Value) {
        let path = args.get("path").and_then(Value::as_str);
        let hunk = match (tool, path) {
            ("edit_file", Some(_)) => {
                let (Some(old), Some(new)) = (
                    args.get("old_text").and_then(Value::as_str),
                    args.get("new_text").and_then(Value::as_str),
                ) else {
                    return;
                };
                Hunk {
                    title: "edit".into(),
                    lines: diff_lines(old, new),
                    site: None,
                }
            }
            ("write_file", Some(_)) => {
                let Some(content) = args.get("content").and_then(Value::as_str) else {
                    return;
                };
                // NAIVE: the file's old content is not in the log, so an
                // overwrite shows as all added. A new file is exactly right.
                Hunk {
                    title: "whole file (what it replaced is not recorded)".into(),
                    lines: content
                        .lines()
                        .map(|t| Line {
                            kind: Kind::Add,
                            text: t.to_owned(),
                        })
                        .collect(),
                    site: None,
                }
            }
            _ => return,
        };
        self.inflight
            .insert(id.to_owned(), (path.unwrap_or_default().to_owned(), hunk));
    }

    /// A `tool.result`. Only a call that succeeded changed anything; returns
    /// its (added, removed) line counts when it did.
    pub fn finished(
        &mut self,
        id: &str,
        ok: bool,
        site: Option<&EditSite>,
    ) -> Option<(usize, usize)> {
        let (path, mut hunk) = self.inflight.remove(id)?;
        hunk.site = site.cloned();
        if !ok {
            return None;
        }
        let counts = hunk.counts();
        match self.files.iter_mut().find(|f| f.path == path) {
            Some(file) => file.hunks.push(hunk),
            None => self.files.push(FileChange {
                path,
                hunks: vec![hunk],
            }),
        }
        Some(counts)
    }

    /// The change a call would make, for an approval that has not been
    /// answered: the same hunk, drawn before anything is written.
    pub fn pending(&self, id: &str) -> Option<(&str, &Hunk)> {
        self.inflight.get(id).map(|(p, h)| (p.as_str(), h))
    }
}

/// Line diff by longest common subsequence.
///
/// NAIVE: O(old x new) time and memory. Past `LIMIT` cells it gives up and
/// shows everything old as removed and everything new as added, which is still
/// correct, just noisier. A Myers diff (what git and the `similar` crate use)
/// is linear in the size of the *change*; it replaces this if edits get big.
pub fn diff_lines(old: &str, new: &str) -> Vec<Line> {
    const LIMIT: usize = 250_000;
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let line = |kind, t: &str| Line {
        kind,
        text: t.to_owned(),
    };
    if a.len() * b.len() > LIMIT {
        return a
            .iter()
            .map(|t| line(Kind::Del, t))
            .chain(b.iter().map(|t| line(Kind::Add, t)))
            .collect();
    }
    // lcs[i][j] = length of the LCS of a[i..] and b[j..], flattened.
    let w = b.len() + 1;
    let mut lcs = vec![0u32; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i * w + j] = if a[i] == b[j] {
                lcs[(i + 1) * w + j + 1] + 1
            } else {
                lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            out.push(line(Kind::Same, a[i]));
            i += 1;
            j += 1;
        } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
            out.push(line(Kind::Del, a[i]));
            i += 1;
        } else {
            out.push(line(Kind::Add, b[j]));
            j += 1;
        }
    }
    out.extend(a[i..].iter().map(|t| line(Kind::Del, t)));
    out.extend(b[j..].iter().map(|t| line(Kind::Add, t)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kinds(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|l| match l.kind {
                Kind::Same => ' ',
                Kind::Add => '+',
                Kind::Del => '-',
            })
            .collect()
    }

    #[test]
    fn an_unchanged_line_inside_an_edit_stays_unchanged() {
        let d = diff_lines("a\nb\nc", "a\nB\nc");
        assert_eq!(kinds(&d), " -+ ");
        assert_eq!(d[1].text, "b");
        assert_eq!(d[2].text, "B");
    }

    #[test]
    fn pure_additions_and_removals() {
        assert_eq!(kinds(&diff_lines("", "x\ny")), "++");
        assert_eq!(kinds(&diff_lines("x\ny", "")), "--");
        assert_eq!(kinds(&diff_lines("x", "x")), " ");
    }

    #[test]
    fn a_huge_edit_falls_back_to_all_removed_then_all_added() {
        let old = "x\n".repeat(600);
        let new = "y\n".repeat(600);
        let d = diff_lines(&old, &new);
        assert_eq!(d.len(), 1200);
        assert!(d[..600].iter().all(|l| l.kind == Kind::Del));
        assert!(d[600..].iter().all(|l| l.kind == Kind::Add));
    }

    #[test]
    fn only_a_successful_call_becomes_a_change() {
        let mut c = Changes::default();
        let args = json!({"path": "a.rs", "old_text": "x", "new_text": "y"});
        c.called("1", "edit_file", &args);
        assert!(c.files().is_empty(), "asked for is not done");
        assert!(c.pending("1").is_some());
        c.finished("1", false, None);
        assert!(c.files().is_empty(), "a failed edit changed nothing");
        assert!(c.pending("1").is_none());

        c.called("2", "edit_file", &args);
        c.finished("2", true, None);
        assert_eq!(c.files().len(), 1);
        assert_eq!(c.files()[0].counts(), (1, 1));
    }

    #[test]
    fn edits_to_one_file_are_hunks_of_one_file_in_order() {
        let mut c = Changes::default();
        for (id, new) in [("1", "one"), ("2", "two")] {
            c.called(
                id,
                "edit_file",
                &json!({"path": "a.rs", "old_text": "x", "new_text": new}),
            );
            c.finished(id, true, None);
        }
        assert_eq!(c.files().len(), 1);
        assert_eq!(c.files()[0].hunks.len(), 2);
        assert_eq!(c.files()[0].hunks[1].lines[1].text, "two");
    }

    #[test]
    fn a_written_file_is_all_added_and_other_tools_are_ignored() {
        let mut c = Changes::default();
        c.called(
            "1",
            "write_file",
            &json!({"path": "n.rs", "content": "a\nb\nc\n"}),
        );
        c.finished("1", true, None);
        assert_eq!(c.files()[0].counts(), (3, 0));
        c.called("2", "bash", &json!({"command": "ls"}));
        c.finished("2", true, None);
        assert_eq!(c.files().len(), 1);
    }

    #[test]
    fn arguments_that_do_not_parse_are_ignored() {
        let mut c = Changes::default();
        c.called("1", "edit_file", &json!({"path": "a.rs"}));
        c.called("2", "write_file", &json!({"content": "x"}));
        assert!(c.pending("1").is_none() && c.pending("2").is_none());
    }
}
