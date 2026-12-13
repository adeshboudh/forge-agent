//! A sorted, bounded list of names, shared by the tools that return one.

use std::collections::BTreeSet;

const MAX_ENTRIES: usize = 500;

/// A newline in a file name must not look like a second entry.
pub fn escape(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Keeps only the first lines in order, however many are added.
#[derive(Default)]
pub struct Listing {
    first: BTreeSet<(String, String)>,
    pub total: usize,
}

impl Listing {
    /// Sorted by `name` ignoring case, then shown as `line`.
    pub fn add(&mut self, name: &str, line: String) {
        self.total += 1;
        self.first.insert((name.to_lowercase(), line));
        if self.first.len() > MAX_ENTRIES {
            self.first.pop_last();
        }
    }

    /// The text within `max_bytes`, cut between lines, and whether any are
    /// missing.
    pub fn render(&self, max_bytes: usize, noun: &str) -> (String, bool) {
        let mut output = String::new();
        let mut shown = 0usize;
        for (_, line) in &self.first {
            if output.len() + line.len() + 1 > max_bytes {
                break;
            }
            if shown > 0 {
                output.push('\n');
            }
            output.push_str(line);
            shown += 1;
        }
        let truncated = shown < self.total;
        if truncated {
            output.push_str(&format!("\n\n[showing {shown} of {} {noun}]", self.total));
        }
        (output, truncated)
    }
}
