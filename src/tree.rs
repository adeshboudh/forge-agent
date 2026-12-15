//! The space/tab/pane tree and its layout rules (ticket #5).
//!
//! The problem this solves: a space is not a flat list of shells. It holds
//! tabs, each tab splits into panes, and the client needs to know where each
//! pane is so it can draw borders and route keys. That geometry has rules
//! (ratios stay usable, panes never shrink past a minimum, focus moves
//! somewhere sensible when its pane closes), and those rules should not need
//! a PTY to test. So they live here, with no I/O: the server holds this plus
//! the real panes, and the glue is in `src/server.rs`.
//!
//! Model: a space holds tabs in creation order plus which one is focused. A
//! tab holds an optional binary split tree (`None` means an empty tab with no
//! panes) plus which leaf is focused. A split divides its rectangle between
//! two children: `Vertical` puts them side by side (columns split, like
//! tmux's `split-window -h` and herdr's `--direction right`), `Horizontal`
//! stacks them (rows split, like tmux's `split-window -v` and herdr's
//! `--direction down`). Ratios are the first child's share.
//!
//! NAIVE: no border width. The TUI (ticket #6) draws dividers between panes,
//! which will steal a row or column per split; this layout hands out the full
//! total so tests assert exact halves today and the TUI adjusts later.
//! NAIVE: minimum sizes are fixed constants, not measured from the program
//! inside (vim wants more than a prompt does). Ticket #9 (mouse wheel) or a
//! later layout pass can make them adaptive.

use serde::{Deserialize, Serialize};

/// Smallest usable pane. A prompt needs a line to type on and a line or two
/// of history above it; narrower than ten columns even `stty size` barely fits.
/// Below these the layout still splits evenly (see `split_len`) rather than
/// refusing, because a tiny terminal should show two small panes, not an error.
pub const MIN_ROWS: u16 = 3;
pub const MIN_COLS: u16 = 10;

/// Ratios outside this band make a sliver, not a pane. Dragging further is a
/// TUI concern (ticket #6); here it is an error so tests pin the boundary.
pub const MIN_RATIO: f64 = 0.1;
pub const MAX_RATIO: f64 = 0.9;

/// Which way a split divides its rectangle. `Vertical` is side by side and
/// splits the columns; `Horizontal` is stacked and splits the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Vertical,
    Horizontal,
}

/// One node of a tab's split tree. Leaves name panes; splits name the border
/// a resize drags (ticket #6), which is why splits carry stable ids.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Pane {
        pane: String,
    },
    Split {
        id: String,
        direction: Direction,
        ratio: f64,
        first: Box<Node>,
        second: Box<Node>,
    },
}

/// Where one pane ended up: offset from the tab's top-left plus its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneRect {
    pub pane: String,
    pub row: u16,
    pub col: u16,
    pub rows: u16,
    pub cols: u16,
}

/// What the tree layer can refuse. Fatal to the request, never to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeError(pub String);

impl std::fmt::Display for TreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TreeError {}

fn failed(what: impl Into<String>) -> TreeError {
    TreeError(what.into())
}

fn check_ratio(ratio: f64) -> Result<(), TreeError> {
    if !ratio.is_finite() || ratio < MIN_RATIO || ratio > MAX_RATIO {
        return Err(failed(format!(
            "a split ratio must stay between {MIN_RATIO} and {MAX_RATIO}, got {ratio}"
        )));
    }
    Ok(())
}

/// The first child's share of `total`, clamped so both sides stay usable.
/// When the total is too small for two minima it splits evenly instead of
/// erroring: a tiny terminal shows two small panes.
fn split_len(total: u16, ratio: f64, min: u16) -> u16 {
    if total < 2 * min {
        return total / 2;
    }
    let want = (f64::from(total) * ratio).round() as u16;
    want.clamp(min, total - min)
}

impl Node {
    fn leaves_into(&self, out: &mut Vec<String>) {
        match self {
            Node::Pane { pane } => out.push(pane.clone()),
            Node::Split { first, second, .. } => {
                first.leaves_into(out);
                second.leaves_into(out);
            }
        }
    }

    fn leaves(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.leaves_into(&mut out);
        out
    }

    fn contains(&self, pane: &str) -> bool {
        match self {
            Node::Pane { pane: own } => own == pane,
            Node::Split { first, second, .. } => first.contains(pane) || second.contains(pane),
        }
    }

    fn find_split_mut(&mut self, id: &str) -> Option<&mut Node> {
        // Check identity before borrowing the children: matching `first` and
        // `second` holds the borrow for the whole arm, which would forbid
        // returning `self` from inside it.
        if matches!(self, Node::Split { id: own, .. } if own == id) {
            return Some(self);
        }
        match self {
            Node::Pane { .. } => None,
            Node::Split { first, second, .. } => first
                .find_split_mut(id)
                .or_else(move || second.find_split_mut(id)),
        }
    }

    /// Replace the leaf `target` with `replacement`. Returns whether the
    /// target was found.
    fn replace_leaf(&mut self, target: &str, replacement: &Node) -> bool {
        match self {
            Node::Pane { pane } => {
                if pane == target {
                    *self = replacement.clone();
                    true
                } else {
                    false
                }
            }
            Node::Split { first, second, .. } => {
                first.replace_leaf(target, replacement) || second.replace_leaf(target, replacement)
            }
        }
    }

    /// Remove `target`, collapsing its parent split. Returns the new subtree
    /// (`None` when this subtree was exactly the removed leaf) and whether
    /// anything was removed. Collapsing keeps the sibling where the split
    /// was, so the remaining panes fill the freed space.
    fn remove_leaf(self, target: &str) -> (Option<Node>, bool) {
        match self {
            Node::Pane { pane } => {
                if pane == target {
                    (None, true)
                } else {
                    (Some(Node::Pane { pane }), false)
                }
            }
            Node::Split {
                id,
                direction,
                ratio,
                first,
                second,
            } => {
                // Move both children out first: recursing into one while
                // still holding the other's box confuses the borrow checker,
                // and rebuilding needs whichever side survived anyway.
                let first_node = *first;
                let second_node = *second;
                let (new_first, removed) = first_node.remove_leaf(target);
                if removed {
                    match new_first {
                        Some(kept) => (
                            Some(Node::Split {
                                id,
                                direction,
                                ratio,
                                first: Box::new(kept),
                                second: Box::new(second_node),
                            }),
                            true,
                        ),
                        // The first side was the leaf: the sibling takes over.
                        None => (Some(second_node), true),
                    }
                } else {
                    // Nothing left in the first side: the recursion hands an
                    // untouched subtree back, so the sibling is still whole.
                    let first_node = new_first.expect("an untouched subtree is handed back");
                    let (new_second, removed) = second_node.remove_leaf(target);
                    match (new_second, removed) {
                        (Some(kept), true) => (
                            Some(Node::Split {
                                id,
                                direction,
                                ratio,
                                first: Box::new(first_node),
                                second: Box::new(kept),
                            }),
                            true,
                        ),
                        // The second side was the leaf: the sibling takes over.
                        (None, true) => (Some(first_node), true),
                        (restored, false) => (
                            Some(Node::Split {
                                id,
                                direction,
                                ratio,
                                first: Box::new(first_node),
                                second: Box::new(
                                    restored.expect("an untouched subtree is handed back"),
                                ),
                            }),
                            false,
                        ),
                    }
                }
            }
        }
    }

    fn place(&self, row: u16, col: u16, rows: u16, cols: u16, out: &mut Vec<PaneRect>) {
        match self {
            Node::Pane { pane } => out.push(PaneRect {
                pane: pane.clone(),
                row,
                col,
                rows,
                cols,
            }),
            Node::Split {
                direction,
                ratio,
                first,
                second,
                ..
            } => match direction {
                Direction::Vertical => {
                    let first_cols = split_len(cols, *ratio, MIN_COLS);
                    let second_cols = cols.saturating_sub(first_cols);
                    first.place(row, col, rows, first_cols, out);
                    second.place(row, col + first_cols, rows, second_cols, out);
                }
                Direction::Horizontal => {
                    let first_rows = split_len(rows, *ratio, MIN_ROWS);
                    let second_rows = rows.saturating_sub(first_rows);
                    first.place(row, col, first_rows, cols, out);
                    second.place(row + first_rows, col, second_rows, cols, out);
                }
            },
        }
    }
}

/// One page of a space: a split tree plus which leaf has the keys.
#[derive(Debug, Clone)]
pub struct Tab {
    pub id: String,
    root: Option<Node>,
    pub focused: Option<String>,
    next_split: u64,
}

impl Tab {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            root: None,
            focused: None,
            next_split: 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn root(&self) -> Option<&Node> {
        self.root.as_ref()
    }

    /// Leaf ids left to right, top to bottom. This order is the focus order:
    /// `focus_next` and `focus_prev` cycle it.
    pub fn leaves(&self) -> Vec<String> {
        self.root.as_ref().map_or_else(Vec::new, Node::leaves)
    }

    pub fn contains(&self, pane: &str) -> bool {
        self.root.as_ref().is_some_and(|n| n.contains(pane))
    }

    pub fn split_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            collect_splits(root, &mut out);
        }
        out
    }

    /// The first pane of an empty tab. Splits need an existing leaf, so the
    /// server uses this once and `split` after.
    pub fn place(&mut self, pane: &str) -> Result<(), TreeError> {
        if self.root.is_some() {
            return Err(failed("this tab already has panes; split one instead"));
        }
        if self.contains(pane) {
            return Err(failed(format!("pane {pane:?} is already here")));
        }
        self.root = Some(Node::Pane {
            pane: pane.to_owned(),
        });
        self.focused = Some(pane.to_owned());
        Ok(())
    }

    /// Split `target`, putting the existing pane first and `new_pane` second.
    /// Returns the new split's id for `resize_split`.
    pub fn split(
        &mut self,
        target: &str,
        new_pane: &str,
        direction: Direction,
        ratio: f64,
    ) -> Result<String, TreeError> {
        check_ratio(ratio)?;
        let Some(root) = self.root.as_mut() else {
            return Err(failed("this tab is empty; place a pane first"));
        };
        if !root.contains(target) {
            return Err(failed(format!("no such pane {target:?} here")));
        }
        if root.contains(new_pane) {
            return Err(failed(format!("pane {new_pane:?} is already here")));
        }
        let id = format!("split-{}", self.next_split);
        self.next_split += 1;
        let replacement = Node::Split {
            id: id.clone(),
            direction,
            ratio,
            first: Box::new(Node::Pane {
                pane: target.to_owned(),
            }),
            second: Box::new(Node::Pane {
                pane: new_pane.to_owned(),
            }),
        };
        let done = root.replace_leaf(target, &replacement);
        debug_assert!(done);
        // New panes take focus, like tmux's split-window and herdr's split.
        self.focused = Some(new_pane.to_owned());
        Ok(id)
    }

    /// Remove one leaf, collapsing its parent. Returns whether the tab is
    /// now empty.
    pub fn remove(&mut self, pane: &str) -> Result<bool, TreeError> {
        let Some(root) = self.root.take() else {
            return Err(failed(format!("no such pane {pane:?} here")));
        };
        let (kept, removed) = root.remove_leaf(pane);
        if !removed {
            self.root = kept;
            return Err(failed(format!("no such pane {pane:?} here")));
        }
        self.root = kept;
        if self.focused.as_deref() == Some(pane) {
            // The neighbour takes focus: the first leaf left, matching the
            // tree order the client already draws.
            self.focused = self.leaves().into_iter().next();
        }
        Ok(self.root.is_none())
    }

    pub fn resize_split(&mut self, split: &str, ratio: f64) -> Result<(), TreeError> {
        check_ratio(ratio)?;
        let Some(root) = self.root.as_mut() else {
            return Err(failed(format!("no such split {split:?} here")));
        };
        match root.find_split_mut(split) {
            Some(Node::Split { ratio: current, .. }) => {
                *current = ratio;
                Ok(())
            }
            _ => Err(failed(format!("no such split {split:?} here"))),
        }
    }

    pub fn focus(&mut self, pane: &str) -> Result<(), TreeError> {
        if !self.contains(pane) {
            return Err(failed(format!("no such pane {pane:?} here")));
        }
        self.focused = Some(pane.to_owned());
        Ok(())
    }

    /// Cycle focus through the leaves in tree order.
    pub fn focus_next(&mut self) {
        let leaves = self.leaves();
        if leaves.is_empty() {
            return;
        }
        let at = self
            .focused
            .as_deref()
            .and_then(|f| leaves.iter().position(|l| l == f))
            .unwrap_or(0);
        self.focused = Some(leaves[(at + 1) % leaves.len()].clone());
    }

    /// Cycle focus backwards through the leaves in tree order.
    pub fn focus_prev(&mut self) {
        let leaves = self.leaves();
        if leaves.is_empty() {
            return;
        }
        let at = self
            .focused
            .as_deref()
            .and_then(|f| leaves.iter().position(|l| l == f))
            .unwrap_or(0);
        self.focused = Some(leaves[(at + leaves.len() - 1) % leaves.len()].clone());
    }

    /// Rectangles for every leaf inside a `rows` by `cols` tab.
    pub fn layout(&self, rows: u16, cols: u16) -> Vec<PaneRect> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.place(0, 0, rows, cols, &mut out);
        }
        out.sort_by(|a, b| a.pane.cmp(&b.pane));
        out
    }
}

fn collect_splits(node: &Node, out: &mut Vec<String>) {
    if let Node::Split {
        id, first, second, ..
    } = node
    {
        out.push(id.clone());
        collect_splits(first, out);
        collect_splits(second, out);
    }
}

/// A space's tabs in creation order plus which one is shown.
#[derive(Debug, Clone, Default)]
pub struct SpaceLayout {
    tabs: Vec<Tab>,
    pub focused_tab: Option<String>,
}

impl SpaceLayout {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tabs(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter()
    }

    pub fn get(&self, tab: &str) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == tab)
    }

    pub fn get_mut(&mut self, tab: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == tab)
    }

    pub fn create_tab(&mut self, tab: &str) -> Result<(), TreeError> {
        if self.get(tab).is_some() {
            return Err(failed(format!("tab {tab:?} already exists")));
        }
        self.tabs.push(Tab::new(tab));
        if self.focused_tab.is_none() {
            self.focused_tab = Some(tab.to_owned());
        }
        Ok(())
    }

    /// Close a tab. Returns the pane ids the server must drop.
    pub fn close_tab(&mut self, tab: &str) -> Result<Vec<String>, TreeError> {
        let at = self
            .tabs
            .iter()
            .position(|t| t.id == tab)
            .ok_or_else(|| failed(format!("no such tab {tab:?}")))?;
        let closed = self.tabs.remove(at);
        if self.focused_tab.as_deref() == Some(tab) {
            // Keep showing something: the tab that slid into this index, or
            // the new last one. An emptied space shows nothing until a tab
            // is created, which the server allows.
            self.focused_tab = self
                .tabs
                .get(at.min(self.tabs.len().saturating_sub(1)))
                .map(|t| t.id.clone());
        }
        Ok(closed.leaves())
    }

    pub fn focus_tab(&mut self, tab: &str) -> Result<(), TreeError> {
        if self.get(tab).is_none() {
            return Err(failed(format!("no such tab {tab:?}")));
        }
        self.focused_tab = Some(tab.to_owned());
        Ok(())
    }

    /// Which tab holds `pane`, if any.
    pub fn tab_with_pane(&self, pane: &str) -> Option<&str> {
        self.tabs
            .iter()
            .find(|t| t.contains(pane))
            .map(|t| t.id.as_str())
    }

    /// Remove one pane wherever it lives. Returns the tab it was in and
    /// whether that tab closed because it became empty.
    pub fn remove_pane(&mut self, pane: &str) -> Result<(String, bool), TreeError> {
        let at = self
            .tabs
            .iter()
            .position(|t| t.contains(pane))
            .ok_or_else(|| failed(format!("no such pane {pane:?}")))?;
        let tab_id = self.tabs[at].id.clone();
        let empty = self.tabs[at].remove(pane)?;
        if empty {
            self.tabs.remove(at);
            if self.focused_tab.as_deref() == Some(tab_id.as_str()) {
                self.focused_tab = self
                    .tabs
                    .get(at.min(self.tabs.len().saturating_sub(1)))
                    .map(|t| t.id.clone());
            }
            Ok((tab_id, true))
        } else {
            Ok((tab_id, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab_with_two() -> Tab {
        let mut tab = Tab::new("t1");
        tab.place("a").unwrap();
        tab.split("a", "b", Direction::Vertical, 0.5).unwrap();
        tab
    }

    #[test]
    fn an_empty_tab_takes_one_pane_then_splits() {
        let mut tab = Tab::new("t1");
        assert!(tab.is_empty());
        tab.place("a").unwrap();
        assert_eq!(tab.leaves(), vec!["a".to_owned()]);
        assert_eq!(tab.focused.as_deref(), Some("a"));
        // A second place is a split, not a pile.
        assert!(tab.place("b").is_err());
    }

    #[test]
    fn a_split_focuses_the_new_pane_and_leaves_cover_both() {
        let tab = tab_with_two();
        assert_eq!(tab.leaves(), vec!["a".to_owned(), "b".to_owned()]);
        assert_eq!(tab.focused.as_deref(), Some("b"));
    }

    #[test]
    fn ratios_outside_the_band_are_rejected() {
        let mut tab = tab_with_two();
        for bad in [0.0, 0.05, 0.95, 1.0, f64::NAN] {
            assert!(tab.split("a", "c", Direction::Vertical, bad).is_err());
            assert!(tab.resize_split("split-1", bad).is_err());
        }
    }

    #[test]
    fn vertical_splits_share_columns_and_horizontal_share_rows() {
        let tab = tab_with_two();
        let rects = tab.layout(24, 80);
        assert_eq!(rects.len(), 2);
        let width: u16 = rects.iter().map(|r| r.cols).sum();
        assert_eq!(width, 80);
        assert!(rects.iter().all(|r| r.rows == 24));

        let mut stacked = Tab::new("t2");
        stacked.place("a").unwrap();
        stacked.split("a", "b", Direction::Horizontal, 0.5).unwrap();
        let rects = stacked.layout(24, 80);
        let height: u16 = rects.iter().map(|r| r.rows).sum();
        assert_eq!(height, 24);
        assert!(rects.iter().all(|r| r.cols == 80));
    }

    #[test]
    fn resizing_moves_the_border() {
        let mut tab = tab_with_two();
        tab.resize_split("split-1", 0.75).unwrap();
        let rects = tab.layout(20, 100);
        let first = rects.iter().find(|r| r.pane == "a").unwrap();
        let second = rects.iter().find(|r| r.pane == "b").unwrap();
        assert_eq!((first.cols, second.cols), (75, 25));
    }

    #[test]
    fn tiny_terminals_split_evenly_instead_of_erroring() {
        let tab = tab_with_two();
        let rects = tab.layout(24, 12);
        assert_eq!(rects.len(), 2);
        let total: u16 = rects.iter().map(|r| r.cols).sum();
        assert_eq!(total, 12);
    }

    #[test]
    fn minimum_sizes_hold_on_a_full_terminal() {
        let mut tab = Tab::new("t1");
        tab.place("a").unwrap();
        tab.split("a", "b", Direction::Vertical, 0.5).unwrap();
        let rects = tab.layout(24, 80);
        assert!(rects.iter().all(|r| r.cols >= MIN_COLS));
        assert!(rects.iter().all(|r| r.rows >= MIN_ROWS));
    }

    #[test]
    fn removing_a_leaf_collapses_its_parent() {
        let mut tab = tab_with_two();
        // One leaf left, so the tab is not empty yet.
        assert!(!tab.remove("b").unwrap());
        assert_eq!(tab.leaves(), vec!["a".to_owned()]);
        // Removing the last leaf empties the tab.
        assert!(tab.remove("a").unwrap());
        assert!(tab.is_empty());
        assert_eq!(tab.focused, None);
    }

    #[test]
    fn closing_the_focused_pane_focuses_its_neighbour() {
        let mut tab = tab_with_two();
        tab.focus("a").unwrap();
        tab.remove("a").unwrap();
        assert_eq!(tab.focused.as_deref(), Some("b"));
    }

    #[test]
    fn focus_cycles_in_tree_order() {
        let mut tab = Tab::new("t1");
        tab.place("a").unwrap();
        tab.split("a", "b", Direction::Vertical, 0.5).unwrap();
        tab.split("b", "c", Direction::Horizontal, 0.5).unwrap();
        tab.focus("a").unwrap();
        tab.focus_next();
        assert_eq!(tab.focused.as_deref(), Some("b"));
        tab.focus_next();
        assert_eq!(tab.focused.as_deref(), Some("c"));
        tab.focus_next();
        assert_eq!(tab.focused.as_deref(), Some("a"));
        tab.focus_prev();
        assert_eq!(tab.focused.as_deref(), Some("c"));
    }

    #[test]
    fn closing_the_last_pane_closes_its_tab() {
        let mut spaces = SpaceLayout::new();
        spaces.create_tab("t1").unwrap();
        spaces.create_tab("t2").unwrap();
        let t1 = spaces.get_mut("t1").unwrap();
        t1.place("a").unwrap();
        let (_, closed) = spaces.remove_pane("a").unwrap();
        assert!(closed);
        assert!(spaces.get("t1").is_none());
        // Focus was on t1, so it moves on.
        assert_eq!(spaces.focused_tab.as_deref(), Some("t2"));
    }

    #[test]
    fn closing_the_last_tab_leaves_an_empty_space() {
        let mut spaces = SpaceLayout::new();
        spaces.create_tab("t1").unwrap();
        spaces.close_tab("t1").unwrap();
        assert!(spaces.tabs().next().is_none());
        assert_eq!(spaces.focused_tab, None);
    }

    #[test]
    fn unknown_ids_are_errors_not_panics() {
        let mut spaces = SpaceLayout::new();
        spaces.create_tab("t1").unwrap();
        assert!(spaces.close_tab("nope").is_err());
        assert!(spaces.focus_tab("nope").is_err());
        assert!(spaces.remove_pane("nope").is_err());
        let tab = spaces.get_mut("t1").unwrap();
        assert!(tab.split("nope", "b", Direction::Vertical, 0.5).is_err());
        assert!(tab.resize_split("split-9", 0.5).is_err());
        assert!(tab.focus("nope").is_err());
    }
}
