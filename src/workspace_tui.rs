//! The single-screen workspace TUI (tickets #6 and #8): spaces, tabs and panes.
//!
//! Plain `forge` opens this on the current folder's space. It is a client:
//! the server owns every shell (`forge::server::Client`), this only draws
//! what the server reports and sends keys back. Closing it changes nothing
//! that runs. The chat is the first pane of the first tab (`PaneKind::Chat`,
//! no PTY); everything else is a shell.
//!
//! Input: every key goes to the focused pane as bytes, except one
//! prefix key (default Ctrl+Space) that unlocks forge commands. The prefix
//! pressed twice sends the prefix itself through. All commands live in ONE
//! table (`workspace_keys`), so the help overlay and the dispatcher agree.
//! Chat panes interpret their bytes locally (input line, approvals, slash
//! commands); shells forward them via `SendInput`.
//!
//! Mouse (ticket #9): click focuses panes, tabs and spaces; dragging a pane
//! border resizes it (as a split ratio); the wheel scrolls a pane's history
//! (client-side offset, back to live on new output); dragging selects text
//! and copies it through OSC 52; Shift-drag is ignored so the terminal keeps
//! its native selection. Events are forwarded to programs that asked for
//! them (vim, htop, less); the emulator knows the requested mode/encoding.
//! `mouse_capture = false` turns all of this off; scrolling keeps keyboard
//! equivalents (prefix PageUp/PageDown).
//!
//! NAIVE, labeled where it bites: pane borders steal a row/column the PTY
//! does not know about (the tree hands out full totals, `tree.rs`); a full
//! formatted screen per shell pane per tick, no diffs; focus next/prev cycles the
//! tree's leaf order but the pane list the client draws is id-sorted;
//! double-width characters overrun by a cell; chat input is end-only with no history.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use tokio::runtime::Handle;

use crate::chat_pane::{ChatManager, Effect, Submitted};
use crate::mouse::{self, BorderHit, ScreenRect};
use crate::pane::{FormattedSnapshot, TermColor};
use crate::pane_kinds::{PaneKind as ObservedKind, PaneKindInfo};
use crate::server::{Client, LayoutInfo, PaneKind, SpaceInfo};
use crate::tree::Node;
use crate::workspace_keys::{self, Action, Key, Keymap};

/// How long the loop waits for a key before redrawing. Fast enough that
/// typing echoes feel live; slow enough that two panes polling full screens
/// do not spin.
const POLL: Duration = Duration::from_millis(100);
/// A server call that does not answer must not freeze the screen.
const CALL: Duration = Duration::from_secs(2);

/// What `on_key` asks the loop to do. Local state (prefix, help) is already
/// updated; the loop carries out anything touching the server.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    Quit,
    /// Bytes for the focused shell pane.
    TypeBytes(Vec<u8>),
    /// Bytes for the focused chat pane (interpreted locally, never sent).
    ChatBytes(Vec<u8>),
    /// A prefix command for the loop to run against the server.
    Command(Action),
}

/// What `on_mouse` asks the loop to do. Scrolling, selection state and the
/// clipboard copy are already done; the loop carries out anything touching
/// the server. `Forward` needs one server read first (the program's mouse
/// mode), so the loop queries it and falls back to a click/scroll when the
/// program did not ask for the event.
#[derive(Debug, Clone)]
pub enum MouseAction {
    None,
    FocusPane {
        tab: String,
        pane: String,
    },
    FocusTab {
        tab: String,
    },
    SwitchSpace {
        space: String,
    },
    Resize {
        tab: String,
        split: String,
        ratio: f64,
    },
    Forward {
        pane: String,
        event: MouseEvent,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDir {
    Left,
    Right,
    Up,
    Down,
}

/// Pick the neighbour of `current` in `dir` by rectangle overlap. Panes that
/// only touch at a corner do not count; among several, the one sharing the
/// longest edge wins, ties by nearest centre.
pub fn focus_direction(
    panes: &[crate::server::LayoutPane],
    current: &str,
    dir: FocusDir,
) -> Option<String> {
    let here = panes.iter().find(|p| p.id == current)?;
    let (cx, cy) = (
        f64::from(here.col) + f64::from(here.cols) / 2.0,
        f64::from(here.row) + f64::from(here.rows) / 2.0,
    );
    let mut best: Option<(&crate::server::LayoutPane, u16, f64)> = None;
    for pane in panes {
        if pane.id == current {
            continue;
        }
        let overlap = match dir {
            FocusDir::Left | FocusDir::Right => {
                let (edge_here, edge_there) = match dir {
                    FocusDir::Left => (here.col, pane.col + pane.cols),
                    _ => (here.col + here.cols, pane.col),
                };
                if edge_there != edge_here
                    && !(dir == FocusDir::Left && pane.col + pane.cols > here.col)
                    && !(dir == FocusDir::Right && pane.col < here.col + here.cols)
                {
                    // Edges must meet; allow a 1-cell border gap either way.
                    let gap = if dir == FocusDir::Left {
                        here.col.saturating_sub(pane.col + pane.cols)
                    } else {
                        pane.col.saturating_sub(here.col + here.cols)
                    };
                    if gap > 1 {
                        continue;
                    }
                }
                let top = here.row.max(pane.row);
                let bottom = (here.row + here.rows).min(pane.row + pane.rows);
                bottom.saturating_sub(top)
            }
            FocusDir::Up | FocusDir::Down => {
                let gap = if dir == FocusDir::Up {
                    here.row.saturating_sub(pane.row + pane.rows)
                } else {
                    pane.row.saturating_sub(here.row + here.rows)
                };
                let ok = match dir {
                    FocusDir::Up => pane.row + pane.rows <= here.row + 1,
                    _ => pane.row >= here.row + here.rows.saturating_sub(1),
                };
                if !ok || gap > 1 {
                    continue;
                }
                let left = here.col.max(pane.col);
                let right = (here.col + here.cols).min(pane.col + pane.cols);
                right.saturating_sub(left)
            }
        };
        if overlap == 0 {
            continue;
        }
        // Must actually sit in that direction by centre.
        let (px, py) = (
            f64::from(pane.col) + f64::from(pane.cols) / 2.0,
            f64::from(pane.row) + f64::from(pane.rows) / 2.0,
        );
        let ahead = match dir {
            FocusDir::Left => px < cx,
            FocusDir::Right => px > cx,
            FocusDir::Up => py < cy,
            FocusDir::Down => py > cy,
        };
        if !ahead {
            continue;
        }
        let dist = (px - cx).hypot(py - cy);
        match &best {
            Some((_, edge, d)) if (*edge, *d) >= (overlap, dist) => {}
            _ => best = Some((pane, overlap, dist)),
        }
    }
    best.map(|(pane, _, _)| pane.id.clone())
}

/// Leaf ids in tree order (the focus cycle), from a layout's root.
pub fn leaves_in_order(root: &Option<Node>) -> Vec<String> {
    fn walk(node: &Node, out: &mut Vec<String>) {
        match node {
            Node::Pane { pane } => out.push(pane.clone()),
            Node::Split { first, second, .. } => {
                walk(first, out);
                walk(second, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(root) = root {
        walk(root, &mut out);
    }
    out
}

pub struct App {
    pub space: String,
    pub client_id: String,
    pub shell: String,
    pub keymap: Keymap,
    pub prefix_pending: bool,
    pub show_help: bool,
    pub status: Option<String>,
    pub spaces: Vec<SpaceInfo>,
    pub layout: Option<LayoutInfo>,
    pub panes: HashMap<String, FormattedSnapshot>,
    /// Last observed kinds for the current space's panes (ticket #10),
    /// refreshed every tick from the server. Clicking here is ticket #9's.
    pub kinds: HashMap<String, PaneKindInfo>,
    pub mouse_capture: bool,
    /// Scrollback offset per pane, in rows above live. Client-side only;
    /// new output returns the view to live (see the refresh in `run_loop`).
    pub scroll: HashMap<String, usize>,
    /// Last history total seen per pane, to notice new output while scrolled.
    pub scroll_total: HashMap<String, usize>,
    /// In-progress text selection: the pane and its press cell (pane-inner).
    pub select_start: Option<(String, u16, u16)>,
    pub select_end: Option<(u16, u16)>,
    /// An in-progress border drag.
    pub drag_border: Option<BorderHit>,
    /// A press that went to a mouse-aware program: drags and the release
    /// keep going to it until the button comes up.
    pub mouse_down_pane: Option<String>,
    /// The main area's rectangle on the last frame, kept so the mouse
    /// fallback can place selections after a server roundtrip.
    pub last_main: Option<ScreenRect>,
    /// One chat per space (ticket #8). No I/O here; the loop polls the
    /// server's sessions and feeds events in.
    pub chat: ChatManager,
    /// Spaces already given their first chat poll (session adopt, auto-connect).
    pub chat_init: HashSet<String>,
    pub state_dir: PathBuf,
    pub folder: String,
    pub resume: Option<String>,
    pub model: Option<String>,
    pub context_window: Option<u64>,
}

impl App {
    pub fn new(
        space: String,
        client_id: String,
        shell: String,
        keymap: Keymap,
        state_dir: PathBuf,
        folder: String,
    ) -> Self {
        let mouse_capture = keymap.mouse_capture;
        Self {
            space,
            client_id,
            shell,
            keymap,
            prefix_pending: false,
            show_help: false,
            status: None,
            spaces: Vec::new(),
            layout: None,
            panes: HashMap::new(),
            kinds: HashMap::new(),
            mouse_capture,
            scroll: HashMap::new(),
            scroll_total: HashMap::new(),
            select_start: None,
            select_end: None,
            drag_border: None,
            mouse_down_pane: None,
            last_main: None,
            chat: ChatManager::default(),
            chat_init: HashSet::new(),
            state_dir,
            folder,
            resume: None,
            model: None,
            context_window: None,
        }
    }

    pub fn focused_tab(&self) -> Option<&str> {
        self.layout.as_ref().and_then(|l| l.focused.as_deref())
    }

    pub fn focused_pane(&self) -> Option<&str> {
        self.layout.as_ref().and_then(|l| l.focused.as_deref())
    }

    pub fn focused_kind(&self) -> Option<PaneKind> {
        let focused = self.focused_pane()?;
        self.layout
            .as_ref()?
            .panes
            .iter()
            .find(|p| p.id == focused)
            .map(|p| p.kind)
    }

    /// Prefix state machine. Every action comes from the ONE keymap table,
    /// so the help overlay (built from the same table) cannot disagree.
    pub fn on_key(&mut self, event: KeyEvent) -> Outcome {
        let key = Key::new(event.code, event.modifiers);
        // Chat panes still honour the prefix (movable, splittable, closable
        // like any other); only the bytes path differs.
        let chat_focused = self.focused_kind() == Some(PaneKind::Chat);
        let to_pane = |bytes| {
            if chat_focused {
                Outcome::ChatBytes(bytes)
            } else {
                Outcome::TypeBytes(bytes)
            }
        };
        if self.prefix_pending {
            self.prefix_pending = false;
            if key == self.keymap.prefix {
                // The prefix twice sends the prefix itself through.
                return match workspace_keys::key_to_bytes(&key.code, &key.modifiers) {
                    Some(bytes) => to_pane(bytes),
                    None => {
                        self.status = Some("the prefix has no bytes to send".to_owned());
                        Outcome::None
                    }
                };
            }
            if event.code == KeyCode::Esc {
                return Outcome::None;
            }
            return match workspace_keys::lookup(&self.keymap.bindings, &key) {
                Some(Action::HelpToggle) => {
                    self.show_help = !self.show_help;
                    Outcome::None
                }
                Some(Action::Quit) => Outcome::Quit,
                Some(action) => Outcome::Command(action),
                None => {
                    self.status = Some(format!(
                        "no command on {} after the prefix",
                        workspace_keys::format_key(&key)
                    ));
                    Outcome::None
                }
            };
        }
        if key == self.keymap.prefix {
            self.prefix_pending = true;
            self.status = None;
            return Outcome::None;
        }
        match workspace_keys::event_to_bytes(&event) {
            Some(bytes) => to_pane(bytes),
            None => Outcome::None,
        }
    }

    /// One mouse event. Capture off or Shift held means ignore: with capture
    /// off the terminal never sends events, and Shift falls through to the
    /// terminal's own selection on terminals that bypass capture for it.
    /// Otherwise presses focus or start gestures, drags continue them, the
    /// wheel scrolls, and anything on a pane is offered to its program
    /// first (the loop checks the mode and falls back here when the program
    /// did not ask for the event).
    pub fn on_mouse(
        &mut self,
        event: MouseEvent,
        tabs: ScreenRect,
        spaces: ScreenRect,
        main: ScreenRect,
    ) -> MouseAction {
        if !self.mouse_capture {
            return MouseAction::None;
        }
        if event.modifiers.contains(KeyModifiers::SHIFT) {
            self.drag_border = None;
            self.select_start = None;
            self.mouse_down_pane = None;
            return MouseAction::None;
        }
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let pane = self
                    .pane_under(&main, event.column, event.row)
                    .or_else(|| self.focused_pane().map(str::to_owned));
                let Some(pane) = pane else {
                    return MouseAction::None;
                };
                // A border drag in progress owns the gesture; the wheel does
                // not disturb it.
                if self.drag_border.is_some() {
                    return MouseAction::None;
                }
                return MouseAction::Forward { pane, event };
            }
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => return MouseAction::None,
            _ => {}
        }
        // A press that went to a program owns drags and the release.
        if let Some(pane) = self.mouse_down_pane.clone() {
            match event.kind {
                MouseEventKind::Up(_) => {
                    self.mouse_down_pane = None;
                    return MouseAction::Forward { pane, event };
                }
                MouseEventKind::Drag(_) | MouseEventKind::Moved => {
                    return MouseAction::Forward { pane, event };
                }
                MouseEventKind::Down(_) => {}
                _ => return MouseAction::None,
            }
        }
        // An in-progress border drag owns every later button event.
        if let Some(hit) = self.drag_border.clone() {
            match event.kind {
                MouseEventKind::Drag(_) => {
                    let Some(layout) = self.layout.clone() else {
                        return MouseAction::None;
                    };
                    let ratio =
                        mouse::drag_ratio(&hit, &layout.panes, &main, event.column, event.row);
                    return MouseAction::Resize {
                        tab: layout.tab.clone(),
                        split: hit.split.clone(),
                        ratio,
                    };
                }
                MouseEventKind::Up(_) => {
                    self.drag_border = None;
                    return MouseAction::None;
                }
                _ => {}
            }
        }
        // An in-progress selection owns drags and the release.
        if self.select_start.is_some() {
            match event.kind {
                MouseEventKind::Drag(_) => {
                    if let Some((pane, _, _)) = self.select_start.clone()
                        && let Some((col, row)) =
                            self.pane_inner(&main, &pane, event.column, event.row)
                    {
                        self.select_end = Some((col, row));
                    }
                    return MouseAction::None;
                }
                MouseEventKind::Up(_) => {
                    self.finish_selection();
                    return MouseAction::None;
                }
                _ => {}
            }
        }
        match event.kind {
            MouseEventKind::Down(_) => {
                self.on_press(tabs, spaces, main, event.column, event.row, event)
            }
            MouseEventKind::Moved => MouseAction::None,
            _ => MouseAction::None,
        }
    }

    fn on_press(
        &mut self,
        tabs: ScreenRect,
        spaces: ScreenRect,
        main: ScreenRect,
        x: u16,
        y: u16,
        event: MouseEvent,
    ) -> MouseAction {
        use ratatui::crossterm::event::MouseButton as Button;
        let button = match event.kind {
            MouseEventKind::Down(button) => button,
            _ => return MouseAction::None,
        };
        // Borders first: they are chrome even when a program wants the mouse.
        if let Some(layout) = self.layout.clone()
            && let Some(hit) = mouse::border_at(&layout.root, &layout.panes, &main, x, y)
        {
            if button == Button::Left {
                self.drag_border = Some(hit);
            }
            return MouseAction::None;
        }
        // The tab bar.
        if tabs.contains(x, y) {
            let tabs_sorted = self.sorted_tabs();
            if let Some(tab) = mouse::tab_at(&self.space_label(), &tabs_sorted, tabs.x, x) {
                return MouseAction::FocusTab { tab };
            }
            return MouseAction::None;
        }
        // The spaces list (inside its border).
        if spaces.contains(x, y) {
            let list_y = spaces.y.saturating_add(1);
            if let Some(space) = mouse::space_at(&self.sorted_spaces(), list_y, y) {
                return MouseAction::SwitchSpace { space };
            }
            return MouseAction::None;
        }
        // A pane: the loop offers the event to its program first.
        if let Some(pane) = self.pane_under(&main, x, y) {
            if button == Button::Left {
                self.mouse_down_pane = Some(pane.clone());
            }
            return MouseAction::Forward { pane, event };
        }
        MouseAction::None
    }

    /// The press was not wanted by any program: a click focuses, and a left
    /// press starts a text selection. Called by the loop after the mode read.
    pub fn mouse_fallback(&mut self, pane: String, event: MouseEvent) -> MouseAction {
        match event.kind {
            MouseEventKind::Down(button) => {
                self.mouse_down_pane = None;
                let tab = self.layout.clone().map(|l| l.tab);
                // Focusing is a server call; selection starts locally.
                if button == ratatui::crossterm::event::MouseButton::Left
                    && let Some(main) = self.last_main
                    && let Some((col, row)) = self.pane_inner(&main, &pane, event.column, event.row)
                {
                    self.select_start = Some((pane.clone(), col, row));
                    self.select_end = Some((col, row));
                }
                if let Some(tab) = tab {
                    return MouseAction::FocusPane { tab, pane };
                }
                MouseAction::None
            }
            MouseEventKind::ScrollUp => {
                self.scroll_by(&pane, 1);
                MouseAction::None
            }
            MouseEventKind::ScrollDown => {
                self.scroll_by(&pane, -1);
                MouseAction::None
            }
            _ => {
                self.mouse_down_pane = None;
                MouseAction::None
            }
        }
    }

    fn pane_under(&self, main: &ScreenRect, x: u16, y: u16) -> Option<String> {
        let layout = self.layout.as_ref()?;
        mouse::pane_at(&layout.panes, main, x, y)
    }

    fn pane_inner(&self, main: &ScreenRect, pane: &str, x: u16, y: u16) -> Option<(u16, u16)> {
        let layout = self.layout.as_ref()?;
        let found = layout.panes.iter().find(|p| p.id == pane)?;
        Some((
            x.saturating_sub(main.x.saturating_add(found.col)),
            y.saturating_sub(main.y.saturating_add(found.row)),
        ))
    }

    /// Pane origin on screen, for re-encoding forwarded events.
    pub fn pane_origin(&self, main: &ScreenRect, pane: &str) -> Option<(u16, u16)> {
        let layout = self.layout.as_ref()?;
        let found = layout.panes.iter().find(|p| p.id == pane)?;
        Some((
            main.x.saturating_add(found.col),
            main.y.saturating_add(found.row),
        ))
    }

    fn sorted_tabs(&self) -> Vec<String> {
        let mut tabs: Vec<String> = self
            .spaces
            .iter()
            .find(|s| s.id == self.space)
            .map(|s| s.tabs.iter().map(|t| t.id.clone()).collect())
            .unwrap_or_default();
        tabs.sort();
        tabs
    }

    fn space_label(&self) -> String {
        mouse::space_label(&self.space)
    }

    fn sorted_spaces(&self) -> Vec<SpaceInfo> {
        let mut spaces = self.spaces.clone();
        spaces.sort_by(|a, b| a.id.cmp(&b.id));
        spaces
    }

    /// Move a pane's scrollback view. Positive is up (older), negative down.
    /// The server clamps on the next refresh; reaching live clears the view.
    pub fn scroll_by(&mut self, pane: &str, notches: i32) {
        let step = mouse::WHEEL_STEP;
        let entry = self.scroll.entry(pane.to_owned()).or_insert(0);
        if notches > 0 {
            *entry = entry.saturating_add((notches as usize).saturating_mul(step));
        } else {
            *entry = entry.saturating_sub((notches.unsigned_abs() as usize).saturating_mul(step));
        }
        if *entry == 0 {
            self.scroll.remove(pane);
        }
        // Any gesture cancels a selection in progress.
        self.select_start = None;
        self.select_end = None;
    }

    /// Keyboard scrolling: prefix PageUp/PageDown move the focused pane.
    pub fn scroll_focused(&mut self, notches: i32) {
        if let Some(pane) = self.focused_pane().map(str::to_owned) {
            self.scroll_by(&pane, notches);
        }
    }

    /// Copy the selected text through OSC 52 and clear the gesture.
    fn finish_selection(&mut self) {
        let selection = match (self.select_start.clone(), self.select_end) {
            (Some((pane, c0, r0)), Some((c1, r1))) => self
                .panes
                .get(&pane)
                .map(|snap| mouse::selection_text(&snap.rows, (c0, r0), (c1, r1))),
            _ => None,
        };
        self.select_start = None;
        self.select_end = None;
        if let Some(text) = selection
            && !text.trim().is_empty()
        {
            mouse::emit_osc52(&text);
        }
    }
}

fn ratatui_color(color: &TermColor) -> Color {
    match color {
        TermColor::Default => Color::Reset,
        TermColor::Idx(n) => match n {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::Gray,
            8 => Color::DarkGray,
            9 => Color::LightRed,
            10 => Color::LightGreen,
            11 => Color::LightYellow,
            12 => Color::LightBlue,
            13 => Color::LightMagenta,
            14 => Color::LightCyan,
            15 => Color::White,
            16..=231 => {
                let v = n - 16;
                let r = v / 36;
                let g = (v % 36) / 6;
                let b = v % 6;
                let level = |i: u8| if i == 0 { 0 } else { 55 + 40 * i };
                Color::Rgb(level(r), level(g), level(b))
            }
            _ => {
                let v = 8 + 10 * (n - 232);
                Color::Rgb(v, v, v)
            }
        },
        TermColor::Rgb(r, g, b) => Color::Rgb(*r, *g, *b),
    }
}

fn cell_style(
    fg: &TermColor,
    bg: &TermColor,
    bold: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
) -> ratatui::style::Style {
    let mut style = Style::new().fg(ratatui_color(fg)).bg(ratatui_color(bg));
    if bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if underline {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if inverse {
        style = style.add_modifier(Modifier::REVERSED);
    }
    style
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Areas: tabs on top, status at the bottom, spaces left, panes right.
pub struct Areas {
    pub tabs: Rect,
    pub spaces: Rect,
    pub agents: Rect,
    pub main: Rect,
    pub status: Rect,
}

pub fn areas(frame_area: Rect) -> Areas {
    let [tabs, middle, status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(frame_area);
    let [left, main] =
        Layout::horizontal([Constraint::Length(22), Constraint::Min(8)]).areas(middle);
    let [spaces, agents] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(7)]).areas(left);
    Areas {
        tabs,
        spaces,
        agents,
        main,
        status,
    }
}

pub fn draw(frame: &mut Frame, app: &App) {
    let all = areas(frame.area());
    draw_tabs(frame, all.tabs, app);
    draw_spaces(frame, all.spaces, app);
    draw_agents(frame, all.agents, app);
    draw_panes(frame, all.main, app);
    draw_status(frame, all.status, app);
    if app.show_help {
        draw_help(frame, frame.area(), app);
    }
}

fn current_space(app: &App) -> Option<&SpaceInfo> {
    app.spaces.iter().find(|s| s.id == app.space)
}

fn draw_tabs(frame: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::styled(
        format!(" {} ", truncate(&app.space, 18)),
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )];
    if let Some(space) = current_space(app) {
        let mut tabs = space.tabs.clone();
        tabs.sort_by(|a, b| a.id.cmp(&b.id));
        for (i, tab) in tabs.iter().enumerate() {
            let focused = space.focused_tab.as_deref() == Some(tab.id.as_str());
            let label = format!(" {}:{} ", i + 1, truncate(&tab.id, 10));
            let style = if focused {
                Style::new().fg(Color::Black).bg(Color::Cyan)
            } else {
                Style::new().fg(Color::Reset)
            };
            spans.push(Span::styled(label, style));
        }
    } else {
        spans.push(Span::raw(" (no space) "));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_spaces(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered().title("spaces");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut spaces = app.spaces.clone();
    spaces.sort_by(|a, b| a.id.cmp(&b.id));
    let lines: Vec<Line> = spaces
        .iter()
        .take(inner.height as usize)
        .map(|s| {
            let mark = if s.id == app.space { "▸" } else { " " };
            let warn = if s.overlaps.is_empty() { "" } else { " (!)" };
            let text = format!("{mark} {}{warn}", truncate(&s.folder, 16));
            let style = if s.id == app.space {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            Line::from(Span::styled(text, style))
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_agents(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered().title("agents");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let current = current_space(app);
    let session = current
        .and_then(|s| s.current_session.clone())
        .unwrap_or_else(|| "no session".to_owned());
    let mut lines = vec![Line::from(vec![
        Span::styled("● ", Style::new().fg(Color::Green)),
        Span::styled(
            format!("main {}", truncate(&session, 14)),
            Style::new().add_modifier(Modifier::BOLD),
        ),
    ])];
    // Every agent pane with its state, then every server pane with its port.
    // Shells and plain commands are not agents and stay out of this box; the
    // pane titles below still show their kinds.
    let mut agents: Vec<&PaneKindInfo> = app
        .kinds
        .values()
        .filter(|k| k.kind == ObservedKind::Agent)
        .collect();
    agents.sort_by(|a, b| a.pane.cmp(&b.pane));
    for info in agents {
        let name = info.label.clone().unwrap_or_else(|| info.pane.clone());
        // A sub-agent pane is outside forge's control; say so where the
        // person looks before typing into it (ticket #11).
        let mark = if info.ungoverned { " ungoverned" } else { "" };
        lines.push(Line::from(Span::styled(
            format!(
                "{} {} {}{}",
                info.state.glyph(),
                truncate(&name, 14),
                info.state.describe(),
                mark
            ),
            Style::new(),
        )));
    }
    let mut servers: Vec<&PaneKindInfo> = app
        .kinds
        .values()
        .filter(|k| k.kind == ObservedKind::Server)
        .collect();
    servers.sort_by(|a, b| a.pane.cmp(&b.pane));
    for info in servers {
        let port = info.port.map(|p| format!(":{p}")).unwrap_or_default();
        lines.push(Line::from(Span::styled(
            format!(
                "{} {}{} {}",
                info.state.glyph(),
                truncate(&info.pane, 10),
                port,
                info.state.describe()
            ),
            Style::new().fg(Color::Blue),
        )));
    }
    lines.truncate(inner.height as usize);
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_panes(frame: &mut Frame, area: Rect, app: &App) {
    let Some(layout) = &app.layout else {
        frame.render_widget(Paragraph::new("no tab yet"), area);
        return;
    };
    if layout.panes.is_empty() {
        frame.render_widget(Paragraph::new("no panes yet"), area);
        return;
    }
    // Two passes: blocks first (needs &mut Frame), cells after (needs the
    // buffer again). Collect the cell writes while the borrow allows. Chat
    // panes draw as text (transcript + input), shells as cells.
    struct Write {
        x: u16,
        y: u16,
        symbol: String,
        style: Style,
    }
    struct ChatDraw {
        rect: Rect,
        lines: Vec<Line<'static>>,
    }
    let mut writes: Vec<Write> = Vec::new();
    let mut blocks: Vec<(Rect, Block, bool)> = Vec::new();
    let mut chats: Vec<ChatDraw> = Vec::new();
    for pane in &layout.panes {
        let x = area.x.saturating_add(pane.col);
        let y = area.y.saturating_add(pane.row);
        let rect = Rect::new(
            x,
            y,
            pane.cols.min(area.width.saturating_sub(pane.col)),
            pane.rows.min(area.height.saturating_sub(pane.row)),
        );
        if rect.width < 3 || rect.height < 3 {
            continue;
        }
        let focused = layout.focused.as_deref() == Some(pane.id.as_str());
        let border = if focused {
            Style::new().fg(Color::Yellow)
        } else {
            Style::new().fg(Color::DarkGray)
        };
        if pane.kind == PaneKind::Chat {
            let block = Block::bordered().title("chat").border_style(border);
            let inner = block.inner(rect);
            blocks.push((rect, block, focused));
            let lines = match app.chat.get(&app.space) {
                Some(chat) => chat.draw_lines(inner.height as usize, inner.width as usize),
                None => vec![Line::from("chat…")],
            };
            chats.push(ChatDraw { rect: inner, lines });
            continue;
        }
        let kind = app
            .kinds
            .get(&pane.id)
            .map(|info| {
                // Permanent, so it still shows after the agent program exits
                // and the kind falls back to a shell (ticket #11).
                let mark = if info.ungoverned { ", ungoverned" } else { "" };
                match info.port {
                    Some(port) => format!(" [{}:{port}{mark}]", info.kind.describe()),
                    None => format!(" [{}{mark}]", info.kind.describe()),
                }
            })
            .unwrap_or_default();
        let title = if focused {
            format!("{}{kind} *", pane.id)
        } else if pane.running {
            format!("{}{kind}", pane.id)
        } else {
            format!("{}{kind} (dead)", pane.id)
        };
        let block = Block::bordered().title(title).border_style(border);
        let inner = block.inner(rect);
        blocks.push((rect, block, focused));
        if let Some(snap) = app.panes.get(&pane.id) {
            for (r, row) in snap.rows.iter().enumerate() {
                if r as u16 >= inner.height {
                    break;
                }
                for (c, cell) in row.iter().enumerate() {
                    if c as u16 >= inner.width {
                        break;
                    }
                    let symbol = if cell.text.is_empty() {
                        " ".to_owned()
                    } else {
                        cell.text.clone()
                    };
                    writes.push(Write {
                        x: inner.x + c as u16,
                        y: inner.y + r as u16,
                        symbol,
                        style: cell_style(
                            &cell.fg,
                            &cell.bg,
                            cell.bold,
                            cell.italic,
                            cell.underline,
                            cell.inverse,
                        ),
                    });
                }
            }
        }
    }
    for (rect, block, _) in blocks {
        frame.render_widget(block, rect);
    }
    for chat in &chats {
        frame.render_widget(Paragraph::new(chat.lines.clone()), chat.rect);
    }
    {
        let buf = frame.buffer_mut();
        for w in writes {
            if let Some(cell) = buf.cell_mut((w.x, w.y)) {
                cell.set_symbol(&w.symbol);
                cell.set_style(w.style);
            }
        }
    }
    // The terminal cursor sits where the focused pane's cursor is: a shell's
    // cursor from the emulator, or the chat input line's end.
    if let Some(focused) = layout.focused.as_deref()
        && let Some(pane) = layout.panes.iter().find(|p| p.id == focused)
    {
        if pane.kind == PaneKind::Chat {
            if let Some(chat) = app.chat.get(&app.space) {
                // Input line is last; cursor after "> " + shown input.
                let x = area.x.saturating_add(pane.col).saturating_add(1);
                let y = area.y.saturating_add(pane.row).saturating_add(1);
                // Find the chat's inner rect (borders take one cell).
                let inner_h = pane.rows.saturating_sub(2);
                // draw_lines shows transcript tail + dialog + input; input is
                // last line, so its row is inner height - 1 (if it fits).
                let row = inner_h.saturating_sub(1);
                let shown = if chat.secret { "" } else { &chat.input };
                let col = (2 + shown.chars().count() as u16).min(pane.cols.saturating_sub(2));
                // Only show when the pane is tall enough for the input line.
                if !chats.is_empty() {
                    frame.set_cursor_position((x + col, y + row));
                }
            }
        } else if let Some(snap) = app.panes.get(focused) {
            let x = area.x.saturating_add(pane.col).saturating_add(1);
            let y = area.y.saturating_add(pane.row).saturating_add(1);
            let (cr, cc) = snap.cursor;
            // Borders take one cell each side; a cursor outside the inner area
            // (because the PTY is border-sized) stays hidden, not wrapped.
            if cc < pane.cols.saturating_sub(2) && cr < pane.rows.saturating_sub(2) {
                frame.set_cursor_position((x + cc, y + cr));
            }
        }
    }
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App) {
    let dim = Style::new().fg(Color::DarkGray);
    let mut parts = vec![
        Span::styled(
            format!("prefix {}", workspace_keys::format_key(&app.keymap.prefix)),
            Style::new().fg(Color::Cyan),
        ),
        Span::styled("  / key help", dim),
    ];
    if app.prefix_pending {
        parts.push(Span::styled(
            "  prefix…",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(focused) = app.focused_pane() {
        parts.push(Span::styled(format!("  {focused}"), dim));
        if let Some(offset) = app.scroll.get(focused) {
            parts.push(Span::styled(
                format!("  scroll +{offset}"),
                Style::new().fg(Color::Yellow),
            ));
        }
    }
    if let Some(status) = &app.status {
        parts.push(Span::styled("  ", dim));
        parts.push(Span::styled(status.clone(), Style::new().fg(Color::Yellow)));
    }
    frame.render_widget(Paragraph::new(Line::from(parts)), area);
}

fn draw_help(frame: &mut Frame, area: Rect, app: &App) {
    let entries = workspace_keys::help_entries(&app.keymap.bindings);
    let mut lines = vec![Line::from(Span::styled(
        format!(
            "prefix {} then:",
            workspace_keys::format_key(&app.keymap.prefix)
        ),
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    ))];
    for (action, keys) in entries {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:>16}  ", keys.join(", ")),
                Style::new().fg(Color::Yellow),
            ),
            Span::raw(action.describe()),
        ]));
    }
    let height = (lines.len() + 2).min(area.height as usize).max(3) as u16;
    let width = 44.min(area.width);
    let popup = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title("keys")
                .border_style(Style::new().fg(Color::Yellow)),
        ),
        popup,
    );
}

pub fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "sh".to_owned())
}

fn client_id() -> String {
    format!(
        "tui-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_millisecond()
    )
}

async fn call<T>(
    future: impl Future<Output = Result<T, crate::server::ServerError>>,
) -> Result<T, String> {
    tokio::time::timeout(CALL, future)
        .await
        .map_err(|_| "the server did not answer".to_owned())?
        .map_err(|e| e.to_string())
}

async fn ensure_space(client: &Client, folder: &str) -> Result<String, String> {
    let spaces = call(client.list_spaces()).await?;
    if let Some(space) = spaces.iter().find(|s| s.folder == folder) {
        return Ok(space.id.clone());
    }
    call(client.create_space(folder)).await
}

/// Options the old line chat honoured that now move to the workspace.
#[derive(Debug, Default, Clone)]
pub struct WorkspaceOptions {
    pub resume: Option<String>,
    pub model: Option<String>,
    pub context_window: Option<u64>,
}

/// Open the folder's space, take control, size it to the screen and run the
/// loop. Restores the terminal on normal exit, on error and on panic
/// (`ratatui::init` installs the panic hook; the mouse hook below chains it
/// so reporting is turned off on panic too).
pub fn run(
    state_dir: &Path,
    folder: &Path,
    runtime: Handle,
    options: WorkspaceOptions,
) -> io::Result<()> {
    let keymap = workspace_keys::load_keymap(state_dir)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad keys: {e}")))?;
    let capture = keymap.mouse_capture;
    let mut terminal = ratatui::init();
    if capture {
        use ratatui::crossterm::execute;
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
        // `ratatui::init` installs a panic hook that restores the terminal;
        // chain it so mouse reporting is turned off on panic as well. A hard
        // kill (kill -9) still leaves reporting on until `reset`.
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
            previous(info);
        }));
    }
    let result = run_loop(&mut terminal, state_dir, folder, runtime, keymap, options);
    if capture {
        use ratatui::crossterm::execute;
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
    ratatui::restore();
    result
}

fn run_loop(
    terminal: &mut ratatui::DefaultTerminal,
    state_dir: &Path,
    folder: &Path,
    runtime: Handle,
    keymap: Keymap,
    options: WorkspaceOptions,
) -> io::Result<()> {
    let folder = folder.display().to_string();
    let outcome: Result<(), String> = runtime.block_on(async {
        crate::server::ensure_running(state_dir)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    });
    if let Err(error) = outcome {
        return Err(io::Error::other(error));
    }
    let client = Client::new(state_dir);
    let me = client_id();
    let shell = user_shell();
    let detached = Arc::new(AtomicBool::new(false));
    // Take control and start watching for a takeover. The watcher holds one
    // connection open; when another client takes over it sets the flag and
    // the loop below exits with the news.
    let setup: Result<String, String> = runtime.block_on(async {
        call(client.take_control(&me)).await?;
        ensure_space(&client, &folder).await
    });
    let space = match setup {
        Ok(space) => space,
        Err(error) => return Err(io::Error::other(error)),
    };
    {
        let client = client.clone();
        let me = me.clone();
        let flag = detached.clone();
        let rt = runtime.clone();
        std::thread::spawn(move || {
            rt.block_on(async move {
                let _ = client.watch_control(&me).await;
                flag.store(true, Ordering::SeqCst);
            });
        });
    }
    let mut app = App::new(
        space,
        me,
        shell,
        keymap,
        state_dir.to_path_buf(),
        folder.clone(),
    );
    app.resume = options.resume;
    app.model = options.model;
    app.context_window = options.context_window;
    let mut last_size: Option<(u16, u16)> = None;
    loop {
        if detached.load(Ordering::SeqCst) {
            eprintln!("forge: another client took over; leaving");
            return Ok(());
        }
        // The controlling client sets sizes: the main area (everything but
        // the chrome) is what the server's terminal size means.
        let sz = terminal.size()?;
        let main_rect = areas(Rect::new(0, 0, sz.width, sz.height)).main;
        let main_rows = main_rect.height.max(3);
        let main_cols = main_rect.width.max(10);
        if last_size != Some((main_rows, main_cols)) {
            let sized: Result<(), String> = runtime.block_on(async {
                call(client.set_size(&app.space, main_rows, main_cols, &app.client_id)).await?;
                Ok(())
            });
            if sized.is_ok() {
                last_size = Some((main_rows, main_cols));
            } else if let Err(error) = sized {
                app.status = Some(error);
            }
        }
        // Refresh what is drawn: spaces, the focused tab's layout and every
        // shell pane on it, plus the chat's events. Failures keep the last
        // screen and say so in the status.
        let refresh: Result<(), String> = runtime.block_on(async {
            let spaces = call(client.list_spaces()).await?;
            app.spaces = spaces;
            if !app.spaces.iter().any(|s| s.id == app.space) {
                let space = ensure_space(&client, &folder).await?;
                app.space = space;
            }
            let tab = app
                .spaces
                .iter()
                .find(|s| s.id == app.space)
                .and_then(|s| s.focused_tab.clone())
                .or_else(|| {
                    app.spaces
                        .iter()
                        .find(|s| s.id == app.space)
                        .and_then(|s| s.tabs.first().map(|t| t.id.clone()))
                });
            // An emptied space grows a fresh tab with a shell, so there is
            // always somewhere to type. Same when the focused tab has no
            // panes left. The very first tab (`tab-1`, a new space) grows a
            // chat pane first and then its shell, so the chat is the first
            // pane of the first tab; later tabs stay shell-only.
            let tab = match tab {
                Some(tab) => tab,
                None => {
                    let created = call(client.create_tab(&app.space)).await?;
                    call(client.focus_tab(&app.space, &created)).await?;
                    created
                }
            };
            let mut layout = call(client.get_layout(&app.space, &tab)).await?;
            if layout.panes.is_empty() {
                if tab == "tab-1" {
                    call(client.create_chat_pane(&app.space, &tab)).await?;
                    let shell = app.shell.clone();
                    call(client.create_pane(&app.space, &shell, vec![], main_rows, main_cols))
                        .await?;
                } else {
                    let shell = app.shell.clone();
                    call(client.create_pane(&app.space, &shell, vec![], main_rows, main_cols))
                        .await?;
                }
                layout = call(client.get_layout(&app.space, &tab)).await?;
            }
            app.layout = Some(layout);
            if let Some(layout) = app.layout.clone() {
                for pane in &layout.panes {
                    // Chat panes have no PTY: nothing to fetch.
                    if pane.kind == PaneKind::Chat {
                        continue;
                    }
                    let offset = app.scroll.get(&pane.id).copied().unwrap_or(0);
                    if offset == 0 {
                        match call(client.formatted(&app.space, &pane.id)).await {
                            Ok(snap) => {
                                app.panes.insert(pane.id.clone(), snap);
                            }
                            Err(error) => {
                                app.status = Some(error);
                            }
                        }
                        continue;
                    }
                    // Scrolled: serve the rows at the offset. New output
                    // returns the view to live.
                    match call(client.pane_view(&app.space, &pane.id, offset)).await {
                        Ok((snap, total, at)) => {
                            let known = app.scroll_total.get(&pane.id).copied();
                            if known.is_some_and(|last| last != total) {
                                app.scroll.remove(&pane.id);
                                app.scroll_total.insert(pane.id.clone(), total);
                                match call(client.formatted(&app.space, &pane.id)).await {
                                    Ok(live) => {
                                        app.panes.insert(pane.id.clone(), live);
                                    }
                                    Err(error) => {
                                        app.status = Some(error);
                                    }
                                }
                            } else {
                                app.scroll.insert(pane.id.clone(), at);
                                if at == 0 {
                                    app.scroll.remove(&pane.id);
                                }
                                app.scroll_total.insert(pane.id.clone(), total);
                                app.panes.insert(pane.id.clone(), snap);
                            }
                        }
                        Err(error) => {
                            app.status = Some(error);
                        }
                    }
                }
                // Drop panes that closed.
                let ids: Vec<String> = layout.panes.iter().map(|p| p.id.clone()).collect();
                app.panes.retain(|id, _| ids.contains(id));
                // Kinds are re-observed on every tick, so a shell that starts
                // a server flips to a server without any user action.
                match call(client.pane_kinds(&app.space)).await {
                    Ok(infos) => {
                        app.kinds = infos.into_iter().map(|i| (i.pane.clone(), i)).collect();
                    }
                    Err(error) => {
                        app.status = Some(error);
                    }
                }
                app.scroll.retain(|id, _| ids.contains(id));
                app.scroll_total.retain(|id, _| ids.contains(id));
            }
            // Remember the main area for mouse hit-testing after roundtrips.
            app.last_main = Some(ScreenRect::from(main_rect));
            // Chat: adopt the space's session once, auto-connect when keyless,
            // then poll new events into the transcript.
            if !app.chat_init.contains(&app.space) {
                app.chat_init.insert(app.space.clone());
                let server_current = app
                    .spaces
                    .iter()
                    .find(|s| s.id == app.space)
                    .and_then(|s| s.current_session.clone());
                let initial = app.resume.clone().or(server_current);
                if let Some(resume) = app.resume.clone() {
                    // Record the resumed session as current (old stays resumable).
                    let _ = call(client.set_session(&app.space, &resume)).await;
                }
                {
                    let chat = app.chat.for_space(&app.space);
                    chat.reset_for_session(initial.clone());
                    if crate::chat_pane::needs_key(&app.state_dir) && chat.connect.is_none() {
                        chat.push("no provider connected yet. Starting /connect.".into());
                        chat.connect = Some(crate::chat_pane::ConnectFlow::start(
                            app.state_dir.clone(),
                            String::new(),
                        ));
                    } else if initial.is_none() {
                        chat.push("Type a message to start. /help for commands.".into());
                    }
                }
            }
            let session = app.chat.get(&app.space).and_then(|c| c.session.clone());
            if let Some(session) = session {
                let offset = app.chat.get(&app.space).map(|c| c.offset).unwrap_or(0);
                match call(client.subscribe(&session, offset)).await {
                    Ok((events, done)) => {
                        app.chat.for_space(&app.space).apply_events(&events, done);
                    }
                    Err(error) => {
                        app.status = Some(error);
                    }
                }
            }
            {
                let chat = app.chat.for_space(&app.space);
                crate::chat_pane::drain_connect(chat);
            }
            Ok(())
        });
        if let Err(error) = refresh {
            app.status = Some(error);
        }
        terminal.draw(|frame| draw(frame, &app))?;
        if event::poll(POLL)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => match app.on_key(key) {
                    Outcome::None => {}
                    Outcome::Quit => return Ok(()),
                    Outcome::TypeBytes(bytes) => {
                        let Some(pane) = app.focused_pane().map(str::to_owned) else {
                            app.status = Some("no pane to type into".to_owned());
                            continue;
                        };
                        let data = String::from_utf8_lossy(&bytes).into_owned();
                        let result: Result<(), String> = runtime.block_on(async {
                            call(client.send_input(&app.space, &pane, &data)).await?;
                            Ok(())
                        });
                        if let Err(error) = result {
                            app.status = Some(error);
                        }
                    }
                    Outcome::ChatBytes(bytes) => {
                        // Ctrl-C in chat cancels the run (or the connect flow),
                        // never the app; quitting is prefix q.
                        if bytes == [0x03] {
                            let result: Result<(), String> = runtime
                                .block_on(async { handle_chat_cancel(&client, &mut app).await });
                            if let Err(error) = result {
                                app.status = Some(error);
                            }
                            continue;
                        }
                        let submitted = {
                            let chat = app.chat.for_space(&app.space);
                            // Keep echo in sync with a connect flow asking for a key.
                            if let Some(flow) = &chat.connect {
                                chat.secret = flow.is_secret.load(Ordering::SeqCst);
                            }
                            chat.on_bytes(&bytes)
                        };
                        let Some(submitted) = submitted else {
                            continue;
                        };
                        let result: Result<(), String> = runtime.block_on(async {
                            handle_chat_submitted(&client, &mut app, submitted).await
                        });
                        if let Err(error) = result {
                            app.status = Some(error);
                        }
                    }
                    Outcome::Command(action) => {
                        let result: Result<(), String> = runtime
                            .block_on(async { run_command(&client, &mut app, action).await });
                        if let Err(error) = result {
                            app.status = Some(error);
                        }
                    }
                },
                // A resize is picked up at the top of the next frame, when
                // the main area is remeasured and SetSize runs.
                Event::Resize(_, _) => {}
                Event::Mouse(mouse) => {
                    let whole = Rect::new(0, 0, sz.width, sz.height);
                    let clicked = areas(whole);
                    let action = app.on_mouse(
                        mouse,
                        ScreenRect::from(clicked.tabs),
                        ScreenRect::from(clicked.spaces),
                        ScreenRect::from(clicked.main),
                    );
                    let result: Result<(), String> = runtime.block_on(async {
                        run_mouse(&client, &mut app, action, ScreenRect::from(clicked.main)).await
                    });
                    if let Err(error) = result {
                        app.status = Some(error);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Ctrl-C with the chat focused: stop the connect flow or the running
/// session, never the app.
async fn handle_chat_cancel(client: &Client, app: &mut App) -> Result<(), String> {
    let space = app.space.clone();
    let chat = app.chat.for_space(&space);
    if chat.connect.is_some() {
        if let Some(flow) = &chat.connect {
            flow.cancel();
        }
        crate::chat_pane::drain_connect(chat);
        chat.connect = None;
        chat.secret = false;
        chat.push("cancelled.".into());
        return Ok(());
    }
    if let Some(session) = chat.session.clone()
        && !chat.last_done
    {
        call(client.cancel_session(&session)).await?;
        chat.push("cancelled that run.".into());
    }
    Ok(())
}

/// An Enter in chat: start, say, approve, or run a slash command.
async fn handle_chat_submitted(
    client: &Client,
    app: &mut App,
    submitted: Submitted,
) -> Result<(), String> {
    let space = app.space.clone();
    match submitted {
        Submitted::Message(text) => {
            let (session, running) = {
                let chat = app.chat.for_space(&space);
                (chat.session.clone(), chat.running())
            };
            let base_url = std::env::var("FORGE_BASE_URL").ok();
            let cwd = app.folder.clone();
            match (session, running) {
                (None, _) => {
                    let id = call(client.start_session(crate::server_sessions::StartParams {
                        prompt: text,
                        resume: None,
                        model: app.model.clone(),
                        mode: Some("work".into()),
                        context_window: app.context_window,
                        cwd,
                        base_url,
                        space: Some(space.clone()),
                    }))
                    .await?;
                    call(client.set_session(&space, &id)).await?;
                    app.chat.for_space(&space).session = Some(id);
                    app.chat.for_space(&space).offset = 0;
                }
                (Some(id), false) => {
                    // Idle: the next message is the next run in the same log.
                    // A finished session replays from its file; a live one
                    // continues. If the id is gone, start fresh instead.
                    let started = call(client.start_session(crate::server_sessions::StartParams {
                        prompt: text.clone(),
                        resume: Some(id.clone()),
                        model: app.model.clone(),
                        mode: Some("work".into()),
                        context_window: app.context_window,
                        cwd,
                        base_url,
                        space: Some(space.clone()),
                    }))
                    .await;
                    match started {
                        Ok(same) => {
                            debug_assert_eq!(same, id);
                        }
                        Err(error) if error.contains("no session") => {
                            let fresh =
                                call(client.start_session(crate::server_sessions::StartParams {
                                    prompt: text,
                                    resume: None,
                                    model: app.model.clone(),
                                    mode: Some("work".into()),
                                    context_window: app.context_window,
                                    cwd: app.folder.clone(),
                                    base_url: std::env::var("FORGE_BASE_URL").ok(),
                                    space: Some(space.clone()),
                                }))
                                .await?;
                            call(client.set_session(&space, &fresh)).await?;
                            let chat = app.chat.for_space(&space);
                            chat.reset_for_session(Some(fresh));
                        }
                        Err(error) => return Err(error),
                    }
                }
                (Some(id), true) => {
                    call(client.say_session(&id, &text)).await?;
                }
            }
            Ok(())
        }
        Submitted::ApprovalAnswer(line) => {
            let (id, tool_pending) = {
                let chat = app.chat.for_space(&space);
                match &chat.pending_approval {
                    Some(pending) => (pending.id.clone(), true),
                    None => (String::new(), false),
                }
            };
            if !tool_pending {
                return Ok(());
            }
            let (allow, reason) = crate::chat_pane::approval_answer(&line);
            // Deny-with-reason is `say` then `approve(false)`, in that order:
            // the denial lets the loop move on, so the reason must already
            // be queued or it lands a turn late (see `docs/notes/pty-pane.md`).
            if let Some(reason) = reason {
                let session = app
                    .chat
                    .get(&space)
                    .and_then(|c| c.session.clone())
                    .ok_or_else(|| "no session to answer in".to_owned())?;
                call(client.say_session(&session, &reason)).await?;
                call(client.approve_session(&session, &id, false)).await?;
            } else {
                let session = app
                    .chat
                    .get(&space)
                    .and_then(|c| c.session.clone())
                    .ok_or_else(|| "no session to answer in".to_owned())?;
                call(client.approve_session(&session, &id, allow)).await?;
            }
            Ok(())
        }
        Submitted::ConnectInput(line) => {
            let chat = app.chat.for_space(&space);
            if let Some(flow) = &chat.connect {
                flow.send_line(line);
            }
            crate::chat_pane::drain_connect(chat);
            Ok(())
        }
        Submitted::Slash(effect) => match effect {
            Effect::None => {
                // Help/unknown already pushed; a connect line is handled as
                // `ConnectInput`, not here. Drain any connect output now.
                let chat = app.chat.for_space(&space);
                crate::chat_pane::drain_connect(chat);
                if let Some(flow) = &chat.connect {
                    chat.secret = flow.is_secret.load(Ordering::SeqCst);
                }
                Ok(())
            }
            Effect::StartConnect(args) => {
                let chat = app.chat.for_space(&space);
                if chat.connect.is_some() {
                    chat.push("already connecting.".into());
                    return Ok(());
                }
                chat.connect = Some(crate::chat_pane::ConnectFlow::start(
                    app.state_dir.clone(),
                    args,
                ));
                crate::chat_pane::drain_connect(chat);
                Ok(())
            }
            Effect::Logout(args) => {
                let mut out = Vec::new();
                {
                    let mut flow = crate::chat_shared::Connections::new(
                        app.state_dir.clone(),
                        |name: &str| std::env::var(name).ok(),
                        crate::chat_shared::Live,
                    );
                    use crate::chat_shared::Accounts;
                    flow.logout(&args, &mut out)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                let text = String::from_utf8_lossy(&out).into_owned();
                let chat = app.chat.for_space(&space);
                for line in text.split('\n') {
                    if !line.is_empty() {
                        chat.push(line.to_owned());
                    }
                }
                Ok(())
            }
            Effect::New(message) => {
                {
                    let chat = app.chat.for_space(&space);
                    chat.reset_for_session(None);
                    chat.push("new session. Type a message to start.".into());
                }
                if let Some(msg) = message {
                    Box::pin(handle_chat_submitted(client, app, Submitted::Message(msg))).await?;
                }
                Ok(())
            }
        },
    }
}

async fn run_command(client: &Client, app: &mut App, action: Action) -> Result<(), String> {
    let Some(layout) = app.layout.clone() else {
        return Err("no tab open".to_owned());
    };
    let tab = layout.tab.clone();
    match action {
        Action::HelpToggle | Action::Quit => unreachable!("handled in on_key"),
        Action::PaneSplitRight => {
            let Some(pane) = layout.focused.clone() else {
                return Err("no pane to split".to_owned());
            };
            call(client.split_pane(
                &app.space,
                &tab,
                &pane,
                crate::tree::Direction::Vertical,
                0.5,
                &app.shell,
                vec![],
                &app.client_id,
            ))
            .await?;
            Ok(())
        }
        Action::PaneSplitDown => {
            let Some(pane) = layout.focused.clone() else {
                return Err("no pane to split".to_owned());
            };
            call(client.split_pane(
                &app.space,
                &tab,
                &pane,
                crate::tree::Direction::Horizontal,
                0.5,
                &app.shell,
                vec![],
                &app.client_id,
            ))
            .await?;
            Ok(())
        }
        Action::PaneClose => {
            let Some(pane) = layout.focused.clone() else {
                return Err("no pane to close".to_owned());
            };
            call(client.close_pane(&app.space, &pane)).await?;
            Ok(())
        }
        Action::PaneFocusLeft => focus(app, client, &layout, FocusDir::Left).await,
        Action::PaneFocusRight => focus(app, client, &layout, FocusDir::Right).await,
        Action::PaneFocusUp => focus(app, client, &layout, FocusDir::Up).await,
        Action::PaneFocusDown => focus(app, client, &layout, FocusDir::Down).await,
        Action::PaneFocusNext => cycle(app, client, &layout, 1).await,
        Action::PaneFocusPrev => cycle(app, client, &layout, -1).await,
        Action::TabNew => {
            let tab = call(client.create_tab(&app.space)).await?;
            call(client.focus_tab(&app.space, &tab)).await?;
            let size = app
                .layout
                .as_ref()
                .map(|l| (l.rows, l.cols))
                .unwrap_or((24, 80));
            call(client.create_pane(
                &app.space,
                &app.shell,
                vec![],
                size.0.max(3),
                size.1.max(10),
            ))
            .await?;
            Ok(())
        }
        // The keyboard equivalents of the mouse wheel: two notches a press.
        Action::PaneScrollUp => {
            app.scroll_focused(2);
            Ok(())
        }
        Action::PaneScrollDown => {
            app.scroll_focused(-2);
            Ok(())
        }
        Action::TabNext => step_tab(app, client, 1).await,
        Action::TabPrev => step_tab(app, client, -1).await,
        Action::TabClose => {
            call(client.close_tab(&app.space, &tab)).await?;
            Ok(())
        }
        Action::SpaceNext => step_space(app, client, 1).await,
        Action::SpacePrev => step_space(app, client, -1).await,
    }
}

async fn run_mouse(
    client: &Client,
    app: &mut App,
    action: MouseAction,
    main: ScreenRect,
) -> Result<(), String> {
    match action {
        MouseAction::None => Ok(()),
        MouseAction::FocusPane { tab, pane } => {
            call(client.focus_pane(&app.space, &tab, &pane)).await?;
            Ok(())
        }
        MouseAction::FocusTab { tab } => {
            call(client.focus_tab(&app.space, &tab)).await?;
            Ok(())
        }
        MouseAction::SwitchSpace { space } => {
            app.space = space;
            Ok(())
        }
        MouseAction::Resize { tab, split, ratio } => {
            call(client.resize_split(&app.space, &tab, &split, ratio, &app.client_id)).await?;
            Ok(())
        }
        // Offered to the program first; when it did not ask, a click
        // focuses and the wheel scrolls (see `App::mouse_fallback`).
        MouseAction::Forward { pane, event } => {
            let (mode, encoding) = call(client.pane_mouse(&app.space, &pane)).await?;
            let origin = app.pane_origin(&main, &pane).unwrap_or((main.x, main.y));
            match mouse::encode_mouse(&event, origin, mode, encoding) {
                Some(bytes) => {
                    // The emulator only tracks UTF-8 text, but forwarded
                    // mouse bytes are ASCII or well-formed UTF-8 by
                    // construction, so lossy conversion cannot corrupt them.
                    let data = String::from_utf8_lossy(&bytes).into_owned();
                    call(client.send_input(&app.space, &pane, &data)).await?;
                    if matches!(event.kind, MouseEventKind::Up(_)) {
                        app.mouse_down_pane = None;
                    }
                    Ok(())
                }
                None => match app.mouse_fallback(pane, event) {
                    MouseAction::FocusPane { tab, pane } => {
                        call(client.focus_pane(&app.space, &tab, &pane)).await?;
                        Ok(())
                    }
                    _ => Ok(()),
                },
            }
        }
    }
}

async fn focus(
    app: &mut App,
    client: &Client,
    layout: &LayoutInfo,
    dir: FocusDir,
) -> Result<(), String> {
    let Some(current) = layout.focused.clone() else {
        return Err("no pane focused".to_owned());
    };
    match focus_direction(&layout.panes, &current, dir) {
        Some(next) => {
            call(client.focus_pane(&app.space, &layout.tab, &next)).await?;
            Ok(())
        }
        None => {
            app.status = Some("no pane there".to_owned());
            Ok(())
        }
    }
}

async fn cycle(
    app: &mut App,
    client: &Client,
    layout: &LayoutInfo,
    step: i32,
) -> Result<(), String> {
    let order = leaves_in_order(&layout.root);
    if order.is_empty() {
        return Err("no panes to focus".to_owned());
    }
    let at = layout
        .focused
        .as_deref()
        .and_then(|f| order.iter().position(|p| p == f))
        .unwrap_or(0);
    let next = order[((at as i32 + step).rem_euclid(order.len() as i32)) as usize].clone();
    call(client.focus_pane(&app.space, &layout.tab, &next)).await?;
    Ok(())
}

async fn step_tab(app: &mut App, client: &Client, step: i32) -> Result<(), String> {
    let spaces = call(client.list_spaces()).await?;
    let Some(space) = spaces.iter().find(|s| s.id == app.space) else {
        return Err("no such space".to_owned());
    };
    if space.tabs.is_empty() {
        return Err("no tabs to switch to".to_owned());
    }
    let mut tabs: Vec<String> = space.tabs.iter().map(|t| t.id.clone()).collect();
    tabs.sort();
    let current = space.focused_tab.clone().unwrap_or_else(|| tabs[0].clone());
    let at = tabs.iter().position(|t| *t == current).unwrap_or(0);
    let next = tabs[((at as i32 + step).rem_euclid(tabs.len() as i32)) as usize].clone();
    call(client.focus_tab(&app.space, &next)).await?;
    Ok(())
}

async fn step_space(app: &mut App, client: &Client, step: i32) -> Result<(), String> {
    let spaces = call(client.list_spaces()).await?;
    if spaces.is_empty() {
        return Err("no spaces open".to_owned());
    }
    let mut ids: Vec<String> = spaces.iter().map(|s| s.id.clone()).collect();
    ids.sort();
    let at = ids.iter().position(|s| *s == app.space).unwrap_or(0);
    let next = ids[((at as i32 + step).rem_euclid(ids.len() as i32)) as usize].clone();
    app.space = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::LayoutPane;

    fn panes() -> Vec<LayoutPane> {
        vec![
            LayoutPane {
                id: "a".into(),
                row: 0,
                col: 0,
                rows: 24,
                cols: 40,
                focused: true,
                running: true,
                kind: crate::server::PaneKind::Shell,
            },
            LayoutPane {
                id: "b".into(),
                row: 0,
                col: 40,
                rows: 24,
                cols: 40,
                focused: false,
                running: true,
                kind: crate::server::PaneKind::Shell,
            },
        ]
    }

    #[test]
    fn left_and_right_find_the_neighbour() {
        assert_eq!(
            focus_direction(&panes(), "a", FocusDir::Right).as_deref(),
            Some("b")
        );
        assert_eq!(
            focus_direction(&panes(), "b", FocusDir::Left).as_deref(),
            Some("a")
        );
        assert_eq!(focus_direction(&panes(), "a", FocusDir::Left), None);
        assert_eq!(focus_direction(&panes(), "a", FocusDir::Up), None);
    }

    #[test]
    fn prefix_twice_sends_the_prefix_through() {
        let mut app = App::new(
            "s".into(),
            "c".into(),
            "sh".into(),
            Keymap::defaults(),
            PathBuf::from("/tmp"),
            "/tmp".into(),
        );
        let prefix = app.keymap.prefix;
        let event = KeyEvent::new(prefix.code, prefix.modifiers);
        assert_eq!(app.on_key(event), Outcome::None);
        assert!(app.prefix_pending);
        match app.on_key(event) {
            Outcome::TypeBytes(bytes) => assert_eq!(bytes, vec![0x00]),
            other => panic!("want bytes, got {other:?}"),
        }
        assert!(!app.prefix_pending);
    }

    #[test]
    fn unknown_after_prefix_says_so_and_clears() {
        let mut app = App::new(
            "s".into(),
            "c".into(),
            "sh".into(),
            Keymap::defaults(),
            PathBuf::from("/tmp"),
            "/tmp".into(),
        );
        let prefix = app.keymap.prefix;
        app.on_key(KeyEvent::new(prefix.code, prefix.modifiers));
        // `1` is no command in the default table.
        let out = app.on_key(KeyEvent::new(
            KeyCode::Char('1'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(out, Outcome::None);
        assert!(
            app.status
                .as_deref()
                .is_some_and(|s| s.contains("no command"))
        );
        assert!(!app.prefix_pending);
    }

    #[test]
    fn every_help_entry_dispatches() {
        let map = Keymap::defaults();
        for (action, keys) in workspace_keys::help_entries(&map.bindings) {
            for label in keys {
                let key = workspace_keys::parse_key(&label).unwrap();
                assert_eq!(workspace_keys::lookup(&map.bindings, &key), Some(action));
            }
        }
    }

    #[test]
    fn ctrl_c_forwards_instead_of_quitting() {
        let mut app = App::new(
            "s".into(),
            "c".into(),
            "sh".into(),
            Keymap::defaults(),
            PathBuf::from("/tmp"),
            "/tmp".into(),
        );
        let ctrl_c = KeyEvent::new(
            KeyCode::Char('c'),
            ratatui::crossterm::event::KeyModifiers::CONTROL,
        );
        assert_eq!(app.on_key(ctrl_c), Outcome::TypeBytes(vec![0x03]));
    }
}
