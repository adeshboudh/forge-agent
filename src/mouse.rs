//! Mouse support for the single-screen workspace TUI (ticket #9).
//!
//! The problem: the TUI is a client; the server owns the panes. A mouse click
//! arrives as a screen coordinate, but acting on it needs a pane id, a tab id,
//! a space id or a split id, and a program that asked for mouse events
//! (vim, htop, less) needs the event re-encoded in the flavour it asked for
//! (X10 default, UTF-8 or SGR). Those translations need no I/O, so they live
//! here as pure functions with unit tests; `workspace_tui.rs` only calls
//! them, and the server only serves the mode/encoding and the scrolled rows.
//!
//! What other systems do (read 2026-12-16: crossterm 0.29 `event.rs`
//! `EnableMouseCapture` writes `?1000h ?1002h ?1003h ?1015h ?1006h`, so a
//! real terminal sends SGR and the tests below send SGR too; vt100 0.18.1
//! `screen.rs` tracks `MouseProtocolMode` and `MouseProtocolEncoding` set by
//! `?9 ?1000 ?1002 ?1003` and `?1005 ?1006`, and offers `contents_between`
//! for selections and `set_scrollback` for the scrolled view, both reused
//! here through `pane.rs`). tmux was probed, not read: it forwards mouse to
//! pane programs when they ask and otherwise uses it for selection and
//! scrolling, which is the shape copied here.
//!
//! Our choice: hit-test from the layout the server already sends (no new
//! geometry protocol), forward to programs that asked, otherwise click to
//! focus, drag borders to resize (as a split ratio), wheel to scroll history
//! kept client-side, drag to select with OSC 52. Rejected: teaching the
//! server screen coordinates (it must stay client-agnostic) and sending
//! diffs instead of full scrolled screens (an optimisation with its own sync
//! state; full screens are fine over this socket).
//!
//! NAIVE, labelled where it bites: selection joins wrapped rows with newlines
//! (the client cannot see the wrap flag); horizontal wheel buttons (66/67)
//! are best-effort; Shift-drag is ignored so terminals that bypass capture
//! on Shift keep their native selection. tmux and some terminals swallow
//! OSC 52, so selection copy may silently do nothing there.

use serde::{Deserialize, Serialize};

use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::pane::FormattedCell;
use crate::server::{LayoutPane, SpaceInfo};
use crate::tree::{Direction, Node};

/// One notch of the wheel moves the view this many rows.
pub const WHEEL_STEP: usize = 3;

/// A plain rectangle, so this module stays testable without ratatui types.
/// The TUI converts with `ScreenRect::from(ratatui_rect)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl ScreenRect {
    pub fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.x
            && y >= self.y
            && x < self.x.saturating_add(self.width)
            && y < self.y.saturating_add(self.height)
    }
}

impl From<ratatui::layout::Rect> for ScreenRect {
    fn from(r: ratatui::layout::Rect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

/// What a mouse press landed on. `Chrome` is anywhere that is TUI furniture
/// but not an actionable row (the agents placeholder, the status line, empty
/// tab-bar space).
#[derive(Debug, Clone, PartialEq)]
pub enum Hit {
    Pane { id: String },
    Tab { id: String },
    Space { id: String },
    Border(BorderHit),
    Chrome,
}

/// A press on a pane border: which split moves, and the two panes on either
/// side so the drag position converts to a ratio.
#[derive(Debug, Clone, PartialEq)]
pub struct BorderHit {
    pub split: String,
    pub direction: Direction,
    pub first: String,
    pub second: String,
}

/// Where one pane sits on screen: its layout rectangle shifted by the main
/// area's origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedPane {
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}

fn placed(pane: &LayoutPane, main: &ScreenRect) -> PlacedPane {
    PlacedPane {
        x: main.x.saturating_add(pane.col),
        y: main.y.saturating_add(pane.row),
        cols: pane.cols,
        rows: pane.rows,
    }
}

/// The pane under `(x, y)`, if any. Borders belong to their pane here;
/// call `border_at` first when a drag may be starting.
pub fn pane_at(panes: &[LayoutPane], main: &ScreenRect, x: u16, y: u16) -> Option<String> {
    panes
        .iter()
        .find(|p| placed(p, main).contains_point(x, y))
        .map(|p| p.id.clone())
}

impl PlacedPane {
    fn contains_point(&self, x: u16, y: u16) -> bool {
        x >= self.x
            && y >= self.y
            && x < self.x.saturating_add(self.cols)
            && y < self.y.saturating_add(self.rows)
    }
}

/// A press on the shared edge of two side-by-side or stacked panes. The
/// border columns/rows belong to the panes, so either pane's edge cell next
/// to a neighbour counts.
pub fn border_at(
    root: &Option<Node>,
    panes: &[LayoutPane],
    main: &ScreenRect,
    x: u16,
    y: u16,
) -> Option<BorderHit> {
    let rects: Vec<(&LayoutPane, PlacedPane)> =
        panes.iter().map(|p| (p, placed(p, main))).collect();
    for (i, (a, ra)) in rects.iter().enumerate() {
        for (b, rb) in rects.iter().skip(i + 1) {
            // Side by side: a left of b or b left of a.
            if ra.x.saturating_add(ra.cols) == rb.x || rb.x.saturating_add(rb.cols) == ra.x {
                let top = ra.y.max(rb.y);
                let bottom = (ra.y.saturating_add(ra.rows)).min(rb.y.saturating_add(rb.rows));
                if bottom > top && y >= top && y < bottom {
                    let edge_a = ra.x.saturating_add(ra.cols).saturating_sub(1);
                    let edge_b = rb.x.saturating_add(rb.cols).saturating_sub(1);
                    if x == edge_a || x == edge_b || x == ra.x.saturating_add(ra.cols) || x == rb.x
                    {
                        let (left, right) = if ra.x <= rb.x { (a, b) } else { (b, a) };
                        let root = root.as_ref()?;
                        let (split, _) =
                            find_split_between(root, &left.id, &right.id, Direction::Vertical)?;
                        return Some(BorderHit {
                            split,
                            direction: Direction::Vertical,
                            first: left.id.clone(),
                            second: right.id.clone(),
                        });
                    }
                }
            }
            // Stacked: one above the other.
            if ra.y.saturating_add(ra.rows) == rb.y || rb.y.saturating_add(rb.rows) == ra.y {
                let left = ra.x.max(rb.x);
                let right = (ra.x.saturating_add(ra.cols)).min(rb.x.saturating_add(rb.cols));
                if right > left && x >= left && x < right {
                    let edge_a = ra.y.saturating_add(ra.rows).saturating_sub(1);
                    let edge_b = rb.y.saturating_add(rb.rows).saturating_sub(1);
                    if y == edge_a || y == edge_b || y == ra.y.saturating_add(ra.rows) || y == rb.y
                    {
                        let (top_pane, bottom_pane) = if ra.y <= rb.y { (a, b) } else { (b, a) };
                        let root = root.as_ref()?;
                        let (split, _) = find_split_between(
                            root,
                            &top_pane.id,
                            &bottom_pane.id,
                            Direction::Horizontal,
                        )?;
                        return Some(BorderHit {
                            split,
                            direction: Direction::Horizontal,
                            first: top_pane.id.clone(),
                            second: bottom_pane.id.clone(),
                        });
                    }
                }
            }
        }
    }
    None
}

/// The deepest split with `a` and `b` on opposite sides and the wanted
/// direction. Returns the split id.
fn find_split_between(
    node: &Node,
    a: &str,
    b: &str,
    want: Direction,
) -> Option<(String, Direction)> {
    match node {
        Node::Pane { .. } => None,
        Node::Split {
            id,
            direction,
            first,
            second,
            ..
        } => {
            // Deeper matches win: a border inside a child split moves that
            // child, not the outer one.
            if let Some(deep) = find_split_between(first, a, b, want)
                .or_else(|| find_split_between(second, a, b, want))
            {
                return Some(deep);
            }
            let split = (first.contains_pane(a) && second.contains_pane(b))
                || (first.contains_pane(b) && second.contains_pane(a));
            if split && *direction == want {
                Some((id.clone(), *direction))
            } else {
                None
            }
        }
    }
}

trait ContainsPane {
    fn contains_pane(&self, pane: &str) -> bool;
}

impl ContainsPane for Node {
    fn contains_pane(&self, pane: &str) -> bool {
        match self {
            Node::Pane { pane: own } => own == pane,
            Node::Split { first, second, .. } => {
                first.contains_pane(pane) || second.contains_pane(pane)
            }
        }
    }
}

/// A drag on `hit` moves the border to `(x, y)`; this is the new ratio of
/// the first child's share. Clamped to the band the server accepts, so a
/// drag past the edge pins instead of erroring.
pub fn drag_ratio(hit: &BorderHit, panes: &[LayoutPane], main: &ScreenRect, x: u16, y: u16) -> f64 {
    let rect_of = |id: &str| panes.iter().find(|p| p.id == id).map(|p| placed(p, main));
    let (Some(rf), Some(rs)) = (rect_of(&hit.first), rect_of(&hit.second)) else {
        return 0.5;
    };
    match hit.direction {
        Direction::Vertical => {
            let start = rf.x.min(rs.x);
            let end = (rf.x.saturating_add(rf.cols)).max(rs.x.saturating_add(rs.cols));
            let total = end.saturating_sub(start).max(1);
            // The border cell still belongs to the first pane when the drag
            // sits on it.
            let first = x.saturating_sub(start).saturating_add(1).min(total);
            clamp_ratio(f64::from(first) / f64::from(total))
        }
        Direction::Horizontal => {
            let start = rf.y.min(rs.y);
            let end = (rf.y.saturating_add(rf.rows)).max(rs.y.saturating_add(rs.rows));
            let total = end.saturating_sub(start).max(1);
            let first = y.saturating_sub(start).saturating_add(1).min(total);
            clamp_ratio(f64::from(first) / f64::from(total))
        }
    }
}

fn clamp_ratio(ratio: f64) -> f64 {
    ratio.clamp(crate::tree::MIN_RATIO, crate::tree::MAX_RATIO)
}

/// Mirror of the tab bar `draw_tabs` renders: the space name, then one label
/// per tab in the same order the TUI draws them (sorted by id).
pub fn tab_label(index: usize, id: &str) -> String {
    format!(" {}:{} ", index + 1, truncate(id, 10))
}

pub fn space_label(space_id: &str) -> String {
    format!(" {} ", truncate(space_id, 18))
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The tab under `x` in a bar starting at `bar_x`, given the tabs the TUI
/// draws (sorted by id). Mirrors `draw_tabs`, so a test pins any drift.
pub fn tab_at(space_id: &str, tabs_sorted: &[String], bar_x: u16, x: u16) -> Option<String> {
    let mut cursor = bar_x.saturating_add(space_label(space_id).len() as u16);
    for (i, tab) in tabs_sorted.iter().enumerate() {
        let width = tab_label(i, tab).len() as u16;
        if x >= cursor && x < cursor.saturating_add(width) {
            return Some(tab.clone());
        }
        cursor = cursor.saturating_add(width);
    }
    None
}

/// The space on row `y` of the spaces list whose inner top is `list_y`.
/// `spaces_sorted` is the order the TUI draws (sorted by id).
pub fn space_at(spaces_sorted: &[SpaceInfo], list_y: u16, y: u16) -> Option<String> {
    let index = y.saturating_sub(list_y) as usize;
    // `saturating_sub` hides "above the list"; reject that explicitly.
    if y < list_y {
        return None;
    }
    spaces_sorted.get(index).map(|s| s.id.clone())
}

/// Which space row is visible at `y`, for tests that click a second space.
pub fn space_row(list_y: u16, index: usize) -> u16 {
    list_y.saturating_add(index as u16)
}

// ---------------------------------------------------------------------------
// Selection and clipboard.
// ---------------------------------------------------------------------------

/// Plain text between two pane-inner cells, for the OSC 52 copy. Rows join
/// with newlines; a wrapped row would ideally join without one, but the
/// client cannot see the wrap flag, so this is NAIVE and documented.
pub fn selection_text(rows: &[Vec<FormattedCell>], a: (u16, u16), b: (u16, u16)) -> String {
    let (start, end) = if (a.1, a.0) <= (b.1, b.0) {
        (a, b)
    } else {
        (b, a)
    };
    let mut out = Vec::new();
    for r in start.1..=end.1 {
        let Some(row) = rows.get(r as usize) else {
            continue;
        };
        let from = if r == start.1 { start.0 as usize } else { 0 };
        let to = if r == end.1 {
            end.0.saturating_add(1) as usize
        } else {
            row.len()
        };
        let mut line = String::new();
        for cell in row.iter().take(to).skip(from) {
            if cell.text.is_empty() {
                line.push(' ');
            } else {
                line.push_str(&cell.text);
            }
        }
        out.push(line.trim_end().to_owned());
    }
    // A trailing partial row of blanks is not a selection.
    while out.last().is_some_and(|l| l.is_empty()) && out.len() > 1 {
        out.pop();
    }
    out.join("\n")
}

/// Standard base64, hand-rolled so the clipboard needs no new dependency.
pub fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// The terminal escape that sets the clipboard. tmux and some terminals
/// block this sequence, so selection copy may silently do nothing there.
pub fn osc52_copy(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()))
}

/// Write the clipboard escape to our own terminal.
pub fn emit_osc52(text: &str) {
    use std::io::Write as _;
    let _ = write!(std::io::stdout(), "{}", osc52_copy(text));
    let _ = std::io::stdout().flush();
}

// ---------------------------------------------------------------------------
// Mouse-mode forwarding.
// ---------------------------------------------------------------------------

/// The mouse tracking a pane's program asked for, mirroring
/// `vt100::MouseProtocolMode` without depending on it over the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseMode {
    None,
    Press,
    PressRelease,
    ButtonMotion,
    AnyMotion,
}

/// The encoding the program asked for, mirroring
/// `vt100::MouseProtocolEncoding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseEncoding {
    Default,
    Utf8,
    Sgr,
}

pub fn mode_from_vt100(mode: vt100::MouseProtocolMode) -> MouseMode {
    match mode {
        vt100::MouseProtocolMode::None => MouseMode::None,
        vt100::MouseProtocolMode::Press => MouseMode::Press,
        vt100::MouseProtocolMode::PressRelease => MouseMode::PressRelease,
        vt100::MouseProtocolMode::ButtonMotion => MouseMode::ButtonMotion,
        vt100::MouseProtocolMode::AnyMotion => MouseMode::AnyMotion,
    }
}

pub fn encoding_from_vt100(encoding: vt100::MouseProtocolEncoding) -> MouseEncoding {
    match encoding {
        vt100::MouseProtocolEncoding::Default => MouseEncoding::Default,
        vt100::MouseProtocolEncoding::Utf8 => MouseEncoding::Utf8,
        vt100::MouseProtocolEncoding::Sgr => MouseEncoding::Sgr,
    }
}

/// Whether a program in `mode` wants this event. The wheel reports in every
/// tracking mode; motion granularity grows with the mode.
pub fn mouse_wanted(mode: MouseMode, kind: &MouseEventKind) -> bool {
    match kind {
        MouseEventKind::ScrollUp
        | MouseEventKind::ScrollDown
        | MouseEventKind::ScrollLeft
        | MouseEventKind::ScrollRight => mode != MouseMode::None,
        MouseEventKind::Down(_) => mode != MouseMode::None,
        MouseEventKind::Up(_) => matches!(
            mode,
            MouseMode::PressRelease | MouseMode::ButtonMotion | MouseMode::AnyMotion
        ),
        MouseEventKind::Drag(_) => matches!(mode, MouseMode::ButtonMotion | MouseMode::AnyMotion),
        MouseEventKind::Moved => mode == MouseMode::AnyMotion,
    }
}

/// Re-encode a terminal mouse event for the pane's program: `origin` is the
/// pane's screen origin, so the program sees its own 1-based coordinates.
/// Returns `None` when the program did not ask for this event.
pub fn encode_mouse(
    event: &MouseEvent,
    origin: (u16, u16),
    mode: MouseMode,
    encoding: MouseEncoding,
) -> Option<Vec<u8>> {
    if !mouse_wanted(mode, &event.kind) {
        return None;
    }
    // A press with Shift is the terminal's own selection (fall-through), so
    // it is filtered by the caller; the encoding still carries modifiers for
    // programs that want them (Ctrl/Alt drags in vim).
    let button = button_code(&event.kind)?;
    let mut code = button;
    if event.modifiers.contains(KeyModifiers::SHIFT) {
        code = code.saturating_add(4);
    }
    if event.modifiers.contains(KeyModifiers::ALT) {
        code = code.saturating_add(8);
    }
    if event.modifiers.contains(KeyModifiers::CONTROL) {
        code = code.saturating_add(16);
    }
    let col = event.column.saturating_sub(origin.0);
    let row = event.row.saturating_sub(origin.1);
    let release = matches!(event.kind, MouseEventKind::Up(_));
    match encoding {
        MouseEncoding::Sgr => {
            let action = if release { 'm' } else { 'M' };
            Some(format!("\x1b[<{};{};{}{action}", code, col + 1, row + 1).into_bytes())
        }
        MouseEncoding::Default => {
            // X10: single bytes at +32, coordinates clamp at 223.
            let coord = |v: u16| (v.saturating_add(1).min(223) as u8).saturating_add(32);
            Some(vec![
                0x1b,
                b'[',
                b'M',
                code.saturating_add(32),
                coord(col),
                coord(row),
            ])
        }
        MouseEncoding::Utf8 => {
            let mut out = vec![0x1b, b'[', b'M', code.saturating_add(32)];
            // Only the coordinates widen to UTF-8; the button stays one byte.
            let coord = |v: u16| v.saturating_add(1).min(2047);
            push_utf8(&mut out, u32::from(coord(col)).saturating_add(32));
            push_utf8(&mut out, u32::from(coord(row)).saturating_add(32));
            Some(out)
        }
    }
}

/// Button codes per the X10/SGR conventions: 0/1/2, 3 for release or
/// no-button motion, +32 while moving with a button held, 64-67 the wheel.
/// Horizontal wheel (66/67) is best-effort: few terminals agree on it.
fn button_code(kind: &MouseEventKind) -> Option<u8> {
    match kind {
        MouseEventKind::Down(MouseButton::Left) => Some(0),
        MouseEventKind::Down(MouseButton::Middle) => Some(1),
        MouseEventKind::Down(MouseButton::Right) => Some(2),
        MouseEventKind::Up(_) => Some(3),
        MouseEventKind::Drag(MouseButton::Left) => Some(32),
        MouseEventKind::Drag(MouseButton::Middle) => Some(33),
        MouseEventKind::Drag(MouseButton::Right) => Some(34),
        MouseEventKind::Moved => Some(35),
        MouseEventKind::ScrollUp => Some(64),
        MouseEventKind::ScrollDown => Some(65),
        MouseEventKind::ScrollLeft => Some(66),
        MouseEventKind::ScrollRight => Some(67),
    }
}

fn push_utf8(out: &mut Vec<u8>, value: u32) {
    if value < 0x80 {
        out.push(value as u8);
    } else if value < 0x800 {
        out.push((0xc0 | (value >> 6)) as u8);
        out.push((0x80 | (value & 0x3f)) as u8);
    } else {
        out.push((0xe0 | (value >> 12)) as u8);
        out.push((0x80 | ((value >> 6) & 0x3f)) as u8);
        out.push((0x80 | (value & 0x3f)) as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{LayoutPane, PaneInfo, SpaceInfo, TabInfo};

    fn pane(id: &str, row: u16, col: u16, rows: u16, cols: u16) -> LayoutPane {
        LayoutPane {
            id: id.into(),
            row,
            col,
            rows,
            cols,
            focused: false,
            running: true,
            kind: crate::server::PaneKind::Shell,
        }
    }

    fn two_panes() -> Vec<LayoutPane> {
        vec![pane("a", 0, 0, 22, 39), pane("b", 0, 39, 22, 39)]
    }

    fn split_root() -> Option<Node> {
        Node::Split {
            id: "split-1".into(),
            direction: Direction::Vertical,
            ratio: 0.5,
            first: Box::new(Node::Pane { pane: "a".into() }),
            second: Box::new(Node::Pane { pane: "b".into() }),
        }
        .into()
    }

    fn main_area() -> ScreenRect {
        ScreenRect {
            x: 22,
            y: 1,
            width: 78,
            height: 22,
        }
    }

    #[test]
    fn click_finds_the_pane_under_it() {
        let panes = two_panes();
        let main = main_area();
        assert_eq!(pane_at(&panes, &main, 30, 5).as_deref(), Some("a"));
        assert_eq!(pane_at(&panes, &main, 70, 5).as_deref(), Some("b"));
        assert_eq!(pane_at(&panes, &main, 10, 5), None);
        assert_eq!(pane_at(&panes, &main, 30, 23), None);
    }

    #[test]
    fn border_finds_the_split_between_neighbours() {
        let panes = two_panes();
        let main = main_area();
        // The shared edge: a's last column (22+39-1) and b's first (22+39).
        let hit = border_at(&split_root(), &panes, &main, 60, 5).expect("a's edge");
        assert_eq!(hit.split, "split-1");
        assert_eq!(hit.direction, Direction::Vertical);
        let hit = border_at(&split_root(), &panes, &main, 61, 5).expect("b's edge");
        assert_eq!(hit.split, "split-1");
        // Mid-pane is no border.
        assert_eq!(border_at(&split_root(), &panes, &main, 30, 5), None);
        // Without a tree there is no split to move.
        assert_eq!(border_at(&None, &panes, &main, 60, 5), None);
    }

    #[test]
    fn stacked_panes_share_a_horizontal_border() {
        let panes = vec![pane("a", 0, 0, 11, 78), pane("b", 11, 0, 11, 78)];
        let root = Some(Node::Split {
            id: "split-1".into(),
            direction: Direction::Horizontal,
            ratio: 0.5,
            first: Box::new(Node::Pane { pane: "a".into() }),
            second: Box::new(Node::Pane { pane: "b".into() }),
        });
        let main = main_area();
        let hit = border_at(&root, &panes, &main, 40, 11).expect("between rows");
        assert_eq!(hit.direction, Direction::Horizontal);
        assert_eq!(hit.split, "split-1");
    }

    #[test]
    fn drag_position_becomes_a_clamped_ratio() {
        let panes = two_panes();
        let main = main_area();
        let hit = border_at(&split_root(), &panes, &main, 60, 5).unwrap();
        // Dragging right of centre favours the first pane.
        let ratio = drag_ratio(&hit, &panes, &main, 70, 5);
        assert!(ratio > 0.5, "got {ratio}");
        let ratio = drag_ratio(&hit, &panes, &main, 23, 5);
        assert!(ratio < 0.5, "got {ratio}");
        // Dragging past the edge pins instead of erroring.
        assert_eq!(
            drag_ratio(&hit, &panes, &main, 200, 5),
            crate::tree::MAX_RATIO
        );
        assert_eq!(
            drag_ratio(&hit, &panes, &main, 0, 5),
            crate::tree::MIN_RATIO
        );
    }

    #[test]
    fn tabs_and_spaces_hit_their_rows() {
        let tabs = vec!["tab-1".to_owned(), "tab-2".to_owned()];
        // " space-1 " is 9 wide; " 1:tab-1 " starts at 9 and is 9 wide.
        assert_eq!(tab_at("space-1", &tabs, 0, 2), None);
        assert_eq!(tab_at("space-1", &tabs, 0, 10).as_deref(), Some("tab-1"));
        assert_eq!(tab_at("space-1", &tabs, 0, 18).as_deref(), Some("tab-2"));
        assert_eq!(tab_at("space-1", &tabs, 0, 40), None);

        let spaces = vec![
            SpaceInfo {
                id: "space-1".into(),
                folder: "/a".into(),
                panes: vec![PaneInfo {
                    id: "pane-1".into(),
                    running: true,
                }],
                tabs: vec![TabInfo {
                    id: "tab-1".into(),
                    focused: None,
                    panes: vec![],
                }],
                focused_tab: None,
                overlaps: vec![],
                current_session: None,
                previous_sessions: vec![],
            },
            SpaceInfo {
                id: "space-2".into(),
                folder: "/b".into(),
                panes: vec![],
                tabs: vec![],
                focused_tab: None,
                overlaps: vec![],
                current_session: None,
                previous_sessions: vec![],
            },
        ];
        assert_eq!(space_at(&spaces, 2, 1), None);
        assert_eq!(space_at(&spaces, 2, 2).as_deref(), Some("space-1"));
        assert_eq!(space_at(&spaces, 2, 3).as_deref(), Some("space-2"));
        assert_eq!(space_at(&spaces, 2, 4), None);
    }

    fn mouse(kind: MouseEventKind, col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn sgr_press_release_drag_and_wheel() {
        let origin = (22, 1);
        let press = mouse(MouseEventKind::Down(MouseButton::Left), 30, 5);
        assert_eq!(
            encode_mouse(&press, origin, MouseMode::PressRelease, MouseEncoding::Sgr),
            Some(b"\x1b[<0;9;5M".to_vec())
        );
        let release = mouse(MouseEventKind::Up(MouseButton::Left), 30, 5);
        assert_eq!(
            encode_mouse(
                &release,
                origin,
                MouseMode::PressRelease,
                MouseEncoding::Sgr
            ),
            Some(b"\x1b[<3;9;5m".to_vec())
        );
        let drag = mouse(MouseEventKind::Drag(MouseButton::Left), 31, 6);
        assert_eq!(
            encode_mouse(&drag, origin, MouseMode::ButtonMotion, MouseEncoding::Sgr),
            Some(b"\x1b[<32;10;6M".to_vec())
        );
        let wheel = mouse(MouseEventKind::ScrollUp, 30, 5);
        assert_eq!(
            encode_mouse(&wheel, origin, MouseMode::Press, MouseEncoding::Sgr),
            Some(b"\x1b[<64;9;5M".to_vec())
        );
    }

    #[test]
    fn modes_filter_what_the_program_asked_for() {
        let origin = (0, 0);
        let press = mouse(MouseEventKind::Down(MouseButton::Left), 5, 5);
        let release = mouse(MouseEventKind::Up(MouseButton::Left), 5, 5);
        let drag = mouse(MouseEventKind::Drag(MouseButton::Left), 5, 5);
        let moved = mouse(MouseEventKind::Moved, 5, 5);
        let wheel = mouse(MouseEventKind::ScrollDown, 5, 5);
        assert_eq!(
            encode_mouse(&press, origin, MouseMode::None, MouseEncoding::Sgr),
            None
        );
        // X10 press mode only wants the press; the wheel still reports.
        assert!(encode_mouse(&press, origin, MouseMode::Press, MouseEncoding::Sgr).is_some());
        assert_eq!(
            encode_mouse(&release, origin, MouseMode::Press, MouseEncoding::Sgr),
            None
        );
        assert!(encode_mouse(&wheel, origin, MouseMode::Press, MouseEncoding::Sgr).is_some());
        assert!(
            encode_mouse(
                &release,
                origin,
                MouseMode::PressRelease,
                MouseEncoding::Sgr
            )
            .is_some()
        );
        assert_eq!(
            encode_mouse(&drag, origin, MouseMode::PressRelease, MouseEncoding::Sgr),
            None
        );
        assert!(encode_mouse(&drag, origin, MouseMode::ButtonMotion, MouseEncoding::Sgr).is_some());
        assert_eq!(
            encode_mouse(&moved, origin, MouseMode::ButtonMotion, MouseEncoding::Sgr),
            None
        );
        assert!(encode_mouse(&moved, origin, MouseMode::AnyMotion, MouseEncoding::Sgr).is_some());
    }

    #[test]
    fn x10_and_utf8_encodings() {
        let origin = (0, 0);
        let press = mouse(MouseEventKind::Down(MouseButton::Left), 5, 5);
        assert_eq!(
            encode_mouse(&press, origin, MouseMode::Press, MouseEncoding::Default),
            Some(vec![0x1b, b'[', b'M', 32, 38, 38])
        );
        let utf8 = encode_mouse(&press, origin, MouseMode::Press, MouseEncoding::Utf8)
            .expect("utf8 encodes");
        assert_eq!(&utf8[..4], &[0x1b, b'[', b'M', 32]);
        // Modifiers ride in the button byte: Ctrl+press is 16.
        let ctrl = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 5,
            modifiers: KeyModifiers::CONTROL,
        };
        assert_eq!(
            encode_mouse(&ctrl, origin, MouseMode::Press, MouseEncoding::Sgr),
            Some(b"\x1b[<16;6;6M".to_vec())
        );
    }

    #[test]
    fn base64_and_osc52_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(osc52_copy("hi"), "\x1b]52;c;aGk=\x07");
    }

    fn cell(text: &str) -> FormattedCell {
        FormattedCell {
            text: text.into(),
            fg: crate::pane::TermColor::Default,
            bg: crate::pane::TermColor::Default,
            bold: false,
            italic: false,
            underline: false,
            inverse: false,
        }
    }

    #[test]
    fn selection_reads_between_two_cells() {
        let rows = vec![
            vec![cell("h"), cell("i"), cell(" "), cell(" ")],
            vec![cell("y"), cell("o"), cell("!"), cell(" ")],
        ];
        assert_eq!(selection_text(&rows, (0, 0), (1, 0)), "hi");
        assert_eq!(selection_text(&rows, (0, 0), (2, 1)), "hi\nyo!");
        // Order does not matter.
        assert_eq!(selection_text(&rows, (2, 1), (0, 0)), "hi\nyo!");
    }
}
