//! The marketplace list inside `/plugins`: what is in it, a type-to-filter box,
//! and what each entry will fetch. The flow (cloning, confirming, installing)
//! lives in the parent module; this holds the data and draws it.
//!
//! NAIVE: one list, filtered by typing. Claude Code's screen has tabs, favourites,
//! update marks and usage counts; none of that is here. No remembered
//! marketplaces: you type the address each time, and the clone is deleted when
//! you leave.

use std::path::PathBuf;

use forge::marketplace::{Catalogue, Entry, Source};
use forge::plugins::{Fetched, Rev};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{AMBER, DIM};

pub struct Market {
    pub catalogue: Catalogue,
    /// Where the files are: the folder that was typed, or the clone.
    pub base: PathBuf,
    /// Set when it was cloned. Dropping the market deletes the clone.
    pub _held: Option<Fetched>,
    /// What to show as "from": the address or the folder typed.
    pub label: String,
    pub commit: Option<String>,
    pub filter: String,
    /// Index into `visible()`.
    pub sel: usize,
}

impl Market {
    pub fn visible(&self) -> Vec<&Entry> {
        let f = self.filter.to_lowercase();
        self.catalogue
            .entries
            .iter()
            .filter(|e| {
                f.is_empty()
                    || e.name.to_lowercase().contains(&f)
                    || e.description.to_lowercase().contains(&f)
            })
            .collect()
    }

    pub fn picked(&self) -> Option<Entry> {
        self.visible().get(self.sel).map(|e| (*e).clone())
    }

    /// Lines for the overlay, and the line to keep on screen.
    pub fn lines(&self) -> (Vec<Line<'static>>, Option<usize>) {
        let dim = Style::new().fg(DIM);
        let c = &self.catalogue;
        let mut lines = Vec::new();
        let by = c.owner.as_deref().map(|o| format!(" · by {o}")).unwrap_or_default();
        let name = if c.name.is_empty() { "(unnamed marketplace)" } else { &c.name };
        lines.push(Line::styled(
            format!(
                " {}{} · {} plugins",
                crate::render::one_line(name, 40),
                crate::render::one_line(&by, 30),
                c.entries.len()
            ),
            Style::new().fg(AMBER).add_modifier(Modifier::BOLD),
        ));
        if !c.description.is_empty() {
            lines.push(Line::styled(format!(" {}", crate::render::one_line(&c.description, 92)), dim));
        }
        lines.push(Line::raw(""));
        lines.push(if self.filter.is_empty() {
            Line::styled(" type to filter by name or description", dim)
        } else {
            Line::from(vec![
                Span::styled(" filter › ", Style::new().fg(AMBER)),
                Span::raw(crate::render::one_line(&self.filter, 80)),
            ])
        });
        let first = lines.len();
        let visible = self.visible();
        if visible.is_empty() {
            lines.push(Line::styled(" nothing matches", dim));
            return (lines, None);
        }
        for (i, e) in visible.iter().enumerate() {
            let (text, style) = match &e.source {
                Source::Refused(why) => (format!("not installable: {why}"), dim),
                _ => (e.description.clone(), Style::new()),
            };
            let style = if i == self.sel { style.add_modifier(Modifier::REVERSED) } else { style };
            lines.push(Line::styled(
                format!(
                    " {:<26} {}",
                    crate::render::one_line(&e.name, 26),
                    crate::render::one_line(&text, 66)
                ),
                style,
            ));
        }
        (lines, Some(first + self.sel))
    }
}

/// What the confirmation says about where an entry's files come from, and
/// whether they can change: a sha is fixed, a branch or the default is not.
pub fn provenance(market: &Market, entry: &Entry, commit: Option<&str>) -> Vec<String> {
    let mut from = vec![format!("From marketplace {}", market.catalogue.name)];
    match &entry.source {
        Source::Git { url, rev, path } => {
            from.push(format!("Repository {url}"));
            if let Some(path) = path {
                from.push(format!("Folder {}", path.display()));
            }
            let short: String = commit.unwrap_or("").chars().take(7).collect();
            from.push(match rev {
                Rev::Sha(_) => format!("commit {short} (pinned by the marketplace)"),
                Rev::Branch(b) => format!("commit {short} (not pinned: {b} can change)"),
                Rev::Head => format!("commit {short} (not pinned: the default branch can change)"),
            });
        }
        _ => {
            from.push(format!("Marketplace at {}", market.label));
            if let Some(c) = &market.commit {
                from.push(format!("commit {}", c.chars().take(7).collect::<String>()));
            }
        }
    }
    from
}
