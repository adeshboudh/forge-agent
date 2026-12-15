//! The single-screen TUI's keymap (ticket #6): one built-in table of named
//! actions that both the input handler and the on-screen key help read.
//!
//! The problem: a full-screen app that passes almost every key to the shell
//! still needs its own commands (new tab, split, focus, quit). If the help
//! text and the dispatcher each list keys separately they will disagree the
//! first time someone edits one. So there is ONE table (`default_bindings`):
//! the help overlay renders from it and `lookup` dispatches from it, and a
//! test pins that every help entry dispatches.
//!
//! Overriding: `~/.forge-agent/config.toml` may hold a `[keys]` section
//! mapping an action name (or `prefix`) to one key name, e.g.
//! `"pane.split_right" = "v"`. The file is read at startup; a bad name or a
//! bad key is an error, not a silent fallback (a typo that silently keeps the
//! default would teach the wrong keys). Full `forge config check` validation
//! is ticket #12; here the parser is NAIVE on purpose: one string per action,
//! no arrays, `#` comments, `[keys]` only.

use std::collections::HashMap;
use std::path::Path;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A key the TUI matches on: code plus modifiers. `KeyEvent` also carries
/// kind/state; only these two take part in matching (kind must be Press,
/// checked by the caller).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl Key {
    pub fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }
}

/// Every command the prefix key unlocks. Names are dotted so the config file
/// and the help read the same words the code uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    PaneSplitRight,
    PaneSplitDown,
    PaneClose,
    PaneFocusLeft,
    PaneFocusRight,
    PaneFocusUp,
    PaneFocusDown,
    PaneFocusNext,
    PaneFocusPrev,
    PaneScrollUp,
    PaneScrollDown,
    TabNew,
    TabNext,
    TabPrev,
    TabClose,
    SpaceNext,
    SpacePrev,
    HelpToggle,
    Quit,
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Action::PaneSplitRight => "pane.split_right",
            Action::PaneSplitDown => "pane.split_down",
            Action::PaneClose => "pane.close",
            Action::PaneFocusLeft => "pane.focus_left",
            Action::PaneFocusRight => "pane.focus_right",
            Action::PaneFocusUp => "pane.focus_up",
            Action::PaneFocusDown => "pane.focus_down",
            Action::PaneFocusNext => "pane.focus_next",
            Action::PaneFocusPrev => "pane.focus_prev",
            Action::PaneScrollUp => "pane.scroll_up",
            Action::PaneScrollDown => "pane.scroll_down",
            Action::TabNew => "tab.new",
            Action::TabNext => "tab.next",
            Action::TabPrev => "tab.prev",
            Action::TabClose => "tab.close",
            Action::SpaceNext => "space.next",
            Action::SpacePrev => "space.prev",
            Action::HelpToggle => "help.toggle",
            Action::Quit => "quit",
        }
    }

    pub fn all() -> &'static [Action] {
        &[
            Action::PaneSplitRight,
            Action::PaneSplitDown,
            Action::PaneClose,
            Action::PaneFocusLeft,
            Action::PaneFocusRight,
            Action::PaneFocusUp,
            Action::PaneFocusDown,
            Action::PaneFocusNext,
            Action::PaneFocusPrev,
            Action::PaneScrollUp,
            Action::PaneScrollDown,
            Action::TabNew,
            Action::TabNext,
            Action::TabPrev,
            Action::TabClose,
            Action::SpaceNext,
            Action::SpacePrev,
            Action::HelpToggle,
            Action::Quit,
        ]
    }

    pub fn from_name(name: &str) -> Option<Action> {
        Self::all().iter().find(|a| a.name() == name).copied()
    }

    /// One-line hint for the status bar / help.
    pub fn describe(&self) -> &'static str {
        match self {
            Action::PaneSplitRight => "split right",
            Action::PaneSplitDown => "split down",
            Action::PaneClose => "close pane",
            Action::PaneFocusLeft => "focus left",
            Action::PaneFocusRight => "focus right",
            Action::PaneFocusUp => "focus up",
            Action::PaneFocusDown => "focus down",
            Action::PaneFocusNext => "next pane",
            Action::PaneFocusPrev => "prev pane",
            Action::PaneScrollUp => "scroll up",
            Action::PaneScrollDown => "scroll down",
            Action::TabNew => "new tab",
            Action::TabNext => "next tab",
            Action::TabPrev => "prev tab",
            Action::TabClose => "close tab",
            Action::SpaceNext => "next space",
            Action::SpacePrev => "prev space",
            Action::HelpToggle => "key help",
            Action::Quit => "quit",
        }
    }
}

/// One row of the built-in table. An action may appear several times (e.g.
/// `h` and `Left` both focus left); the help groups them and the dispatcher
/// matches any of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub key: Key,
    pub action: Action,
}

fn k(code: KeyCode) -> Key {
    Key::new(code, KeyModifiers::NONE)
}

fn c(ch: char) -> Key {
    Key::new(KeyCode::Char(ch), KeyModifiers::NONE)
}

/// The ONE built-in table. Both the input handler (`lookup`) and the key
/// help (`help_entries`) read this, so they cannot disagree.
pub fn default_bindings() -> Vec<Binding> {
    vec![
        Binding {
            key: c('v'),
            action: Action::PaneSplitRight,
        },
        Binding {
            key: c('|'),
            action: Action::PaneSplitRight,
        },
        Binding {
            key: c('-'),
            action: Action::PaneSplitDown,
        },
        Binding {
            key: c('s'),
            action: Action::PaneSplitDown,
        },
        Binding {
            key: c('x'),
            action: Action::PaneClose,
        },
        Binding {
            key: c('h'),
            action: Action::PaneFocusLeft,
        },
        Binding {
            key: k(KeyCode::Left),
            action: Action::PaneFocusLeft,
        },
        Binding {
            key: c('l'),
            action: Action::PaneFocusRight,
        },
        Binding {
            key: k(KeyCode::Right),
            action: Action::PaneFocusRight,
        },
        Binding {
            key: c('k'),
            action: Action::PaneFocusUp,
        },
        Binding {
            key: k(KeyCode::Up),
            action: Action::PaneFocusUp,
        },
        Binding {
            key: c('j'),
            action: Action::PaneFocusDown,
        },
        Binding {
            key: k(KeyCode::Down),
            action: Action::PaneFocusDown,
        },
        Binding {
            key: c('o'),
            action: Action::PaneFocusNext,
        },
        Binding {
            key: k(KeyCode::Tab),
            action: Action::PaneFocusNext,
        },
        Binding {
            key: Key::new(KeyCode::Char('O'), KeyModifiers::SHIFT),
            action: Action::PaneFocusPrev,
        },
        Binding {
            key: k(KeyCode::BackTab),
            action: Action::PaneFocusPrev,
        },
        Binding {
            key: k(KeyCode::PageUp),
            action: Action::PaneScrollUp,
        },
        Binding {
            key: k(KeyCode::PageDown),
            action: Action::PaneScrollDown,
        },
        Binding {
            key: c('c'),
            action: Action::TabNew,
        },
        Binding {
            key: c('n'),
            action: Action::TabNext,
        },
        Binding {
            key: c('p'),
            action: Action::TabPrev,
        },
        Binding {
            key: c('d'),
            action: Action::TabClose,
        },
        Binding {
            key: c(']'),
            action: Action::SpaceNext,
        },
        Binding {
            key: c('['),
            action: Action::SpacePrev,
        },
        Binding {
            key: c('/'),
            action: Action::HelpToggle,
        },
        Binding {
            key: c('?'),
            action: Action::HelpToggle,
        },
        Binding {
            key: c('q'),
            action: Action::Quit,
        },
    ]
}

pub fn default_prefix() -> Key {
    Key::new(KeyCode::Char(' '), KeyModifiers::CONTROL)
}

/// Dispatch: which action does this key run, if any. Exact match on code
/// plus modifiers.
pub fn lookup(bindings: &[Binding], key: &Key) -> Option<Action> {
    bindings.iter().find(|b| b.key == *key).map(|b| b.action)
}

/// Group the table for the help overlay: one row per action, in `Action::all`
/// order, with every key bound to it.
pub fn help_entries(bindings: &[Binding]) -> Vec<(Action, Vec<String>)> {
    let mut out = Vec::new();
    for action in Action::all() {
        let keys: Vec<String> = bindings
            .iter()
            .filter(|b| b.action == *action)
            .map(|b| format_key(&b.key))
            .collect();
        if !keys.is_empty() {
            out.push((*action, keys));
        }
    }
    out
}

/// Canonical key name: `ctrl-space`, `h`, `left`, `?`. Inverse of `parse_key`
/// for the names it produces.
pub fn format_key(key: &Key) -> String {
    let mut parts = Vec::new();
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        parts.push("ctrl".to_owned());
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        parts.push("alt".to_owned());
    }
    // SHIFT is part of the character for uppercase/symbols (crossterm reports
    // `?` with no modifiers), so only name it for named keys where it matters.
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let base = match key.code {
        KeyCode::Char(' ') => "space".to_owned(),
        KeyCode::Char(ch) => ch.to_string(),
        KeyCode::Enter => "enter".to_owned(),
        KeyCode::Esc => "esc".to_owned(),
        KeyCode::Tab => "tab".to_owned(),
        KeyCode::BackTab => "backtab".to_owned(),
        KeyCode::Backspace => "backspace".to_owned(),
        KeyCode::Delete => "delete".to_owned(),
        KeyCode::Insert => "insert".to_owned(),
        KeyCode::Home => "home".to_owned(),
        KeyCode::End => "end".to_owned(),
        KeyCode::PageUp => "pageup".to_owned(),
        KeyCode::PageDown => "pagedown".to_owned(),
        KeyCode::Up => "up".to_owned(),
        KeyCode::Down => "down".to_owned(),
        KeyCode::Left => "left".to_owned(),
        KeyCode::Right => "right".to_owned(),
        KeyCode::F(n) => format!("f{n}"),
        _ => format!("{:?}", key.code),
    };
    if shift && !matches!(key.code, KeyCode::Char(_)) {
        parts.push("shift".to_owned());
    }
    parts.push(base);
    parts.join("-")
}

/// Parse one key name (`ctrl-space`, `h`, `left`, `f2`, `?`, `|`).
/// Modifiers prefix the key with `-` or `+` (`ctrl-shift-h`); the remainder is
/// the key. A trailing `-` is written `minus` so `ctrl--` never has to parse.
pub fn parse_key(text: &str) -> Result<Key, String> {
    let original = text.trim();
    if original.is_empty() {
        return Err("empty key name".to_owned());
    }
    let mut rest = original;
    let mut modifiers = KeyModifiers::empty();
    loop {
        let lower = rest.to_ascii_lowercase();
        if lower
            .strip_prefix("ctrl-")
            .or_else(|| lower.strip_prefix("ctrl+"))
            .is_some()
        {
            modifiers |= KeyModifiers::CONTROL;
            rest = &rest[5..];
        } else if lower
            .strip_prefix("alt-")
            .or_else(|| lower.strip_prefix("alt+"))
            .is_some()
        {
            modifiers |= KeyModifiers::ALT;
            rest = &rest[4..];
        } else if lower
            .strip_prefix("shift-")
            .or_else(|| lower.strip_prefix("shift+"))
            .is_some()
        {
            modifiers |= KeyModifiers::SHIFT;
            rest = &rest[6..];
        } else {
            break;
        }
        if rest.is_empty() {
            return Err(format!("key {original:?} names only modifiers"));
        }
    }
    let code = parse_key_code(rest)?;
    // Crossterm reports an uppercase letter with SHIFT held, so `X` matches
    // what the terminal actually sends.
    if let KeyCode::Char(ch) = code
        && ch.is_ascii_uppercase()
    {
        modifiers |= KeyModifiers::SHIFT;
    }
    Ok(Key::new(code, modifiers))
}

fn parse_key_code(name: &str) -> Result<KeyCode, String> {
    if name.chars().count() == 1 {
        // SAFETY: one char, so first is it.
        return Ok(KeyCode::Char(name.chars().next().unwrap()));
    }
    match name.to_ascii_lowercase().as_str() {
        "space" => Ok(KeyCode::Char(' ')),
        "enter" => Ok(KeyCode::Enter),
        "esc" | "escape" => Ok(KeyCode::Esc),
        "tab" => Ok(KeyCode::Tab),
        "backtab" => Ok(KeyCode::BackTab),
        "backspace" => Ok(KeyCode::Backspace),
        "delete" => Ok(KeyCode::Delete),
        "insert" => Ok(KeyCode::Insert),
        "home" => Ok(KeyCode::Home),
        "end" => Ok(KeyCode::End),
        "pageup" => Ok(KeyCode::PageUp),
        "pagedown" => Ok(KeyCode::PageDown),
        "up" => Ok(KeyCode::Up),
        "down" => Ok(KeyCode::Down),
        "left" => Ok(KeyCode::Left),
        "right" => Ok(KeyCode::Right),
        "minus" => Ok(KeyCode::Char('-')),
        "pipe" => Ok(KeyCode::Char('|')),
        "slash" => Ok(KeyCode::Char('/')),
        "question" => Ok(KeyCode::Char('?')),
        name if name.starts_with('f')
            && name.len() <= 3
            && name[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) =>
        {
            Ok(KeyCode::F(name[1..].parse().unwrap()))
        }
        _ => Err(format!(
            "unknown key {name:?}: use a single character (a, |, ?) or a name (space, enter, esc, tab, backspace, left, f2, minus, pipe)"
        )),
    }
}

/// The resolved keymap: the prefix plus the dispatch table, plus whether
/// the TUI captures the mouse (ticket #9). `mouse_capture = false` in
/// `config.toml` (outside `[keys]`) turns all mouse handling off; every
/// action keeps a keyboard equivalent.
#[derive(Debug, Clone)]
pub struct Keymap {
    pub prefix: Key,
    pub bindings: Vec<Binding>,
    pub mouse_capture: bool,
}

impl Keymap {
    pub fn defaults() -> Self {
        Self {
            prefix: default_prefix(),
            bindings: default_bindings(),
            mouse_capture: true,
        }
    }
}

/// Load `config.toml`'s `[keys]` section from the state dir, if it exists.
/// Missing file means defaults. A broken file is an error naming the file,
/// line and reason.
pub fn load_keymap(state_dir: &Path) -> Result<Keymap, String> {
    let path = state_dir.join("config.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Keymap::defaults()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    parse_keymap(&text, &path)
}

fn parse_keymap(text: &str, path: &Path) -> Result<Keymap, String> {
    let mut map = Keymap::defaults();
    // Overrides replace the whole binding list for one action.
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut replaced: HashMap<Action, Vec<Binding>> = HashMap::new();
    let mut in_keys = false;
    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let cleaned = strip_comment(raw);
        let line = cleaned.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(format!(
                    "{}:{line_no}: bad section {line:?}: want [keys]",
                    path.display()
                ));
            }
            in_keys = line[1..line.len() - 1].trim() == "keys";
            continue;
        }
        if !in_keys {
            // Outside `[keys]` only `mouse_capture` lives (ticket #9): a
            // bare `true`/`false` turning mouse handling off or on.
            let (name, value) = match raw_split_once(line) {
                Some(pair) => pair,
                None => continue,
            };
            if name.trim() != "mouse_capture" {
                continue;
            }
            let value = strip_comment(value).trim().to_owned();
            match value.as_str() {
                "true" => map.mouse_capture = true,
                "false" => map.mouse_capture = false,
                _ => {
                    return Err(format!(
                        "{}:{line_no}: bad value for \"mouse_capture\": want true or false",
                        path.display()
                    ));
                }
            }
            continue;
        }
        let (name, value) = raw_split_once(line).ok_or_else(|| {
            format!(
                "{}:{line_no}: bad line {line:?}: want name = \"key\"",
                path.display()
            )
        })?;
        // TOML dotted names must be quoted (`"tab.new" = "v"`); bare
        // `prefix` stays bare. Single quotes are literal, like TOML.
        let raw_name = name.trim();
        let name = if raw_name.starts_with('"') {
            parse_string_value(raw_name).ok_or_else(|| {
                format!(
                    "{}:{line_no}: bad name {raw_name:?}: quote it like \"tab.new\"",
                    path.display()
                )
            })?
        } else if raw_name.starts_with('\'') && raw_name.len() >= 2 && raw_name.ends_with('\'') {
            raw_name[1..raw_name.len() - 1].to_owned()
        } else {
            raw_name.to_owned()
        };
        if name.is_empty() {
            return Err(format!(
                "{}:{line_no}: bad line {line:?}: want name = \"key\"",
                path.display()
            ));
        }
        let value = value.trim();
        if let Some(first) = seen.insert(name.to_owned(), line_no) {
            return Err(format!(
                "{}:{line_no}: duplicate key {name:?} (first on line {first})",
                path.display()
            ));
        }
        let key_text = parse_string_value(value).ok_or_else(|| {
            format!(
                "{}:{line_no}: bad value for {name:?}: want a quoted key like \"v\" or \"ctrl-space\"",
                path.display()
            )
        })?;
        let key = parse_key(&key_text)
            .map_err(|e| format!("{}:{line_no}: bad key for {name:?}: {e}", path.display()))?;
        if name == "prefix" {
            map.prefix = key;
            continue;
        }
        let Some(action) = Action::from_name(&name) else {
            let mut valid: Vec<&str> = Action::all().iter().map(|a| a.name()).collect();
            valid.push("prefix");
            return Err(format!(
                "{}:{line_no}: unknown action {name:?}: want one of {}",
                path.display(),
                valid.join(", ")
            ));
        };
        replaced.insert(action, vec![Binding { key, action }]);
    }
    if replaced.is_empty() && map.prefix == default_prefix() && map.mouse_capture {
        return Ok(map);
    }
    if !replaced.is_empty() {
        let mut kept: Vec<Binding> = default_bindings()
            .into_iter()
            .filter(|b| !replaced.contains_key(&b.action))
            .collect();
        let mut extra: Vec<Binding> = replaced.into_values().flatten().collect();
        kept.append(&mut extra);
        map.bindings = kept;
    }
    Ok(map)
}

/// Cut a `#` comment, unless it sits inside a double-quoted string.
pub(crate) fn strip_comment(line: &str) -> String {
    let mut out = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in line.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '#' {
            break;
        } else {
            out.push(ch);
        }
    }
    out
}

fn raw_split_once(line: &str) -> Option<(&str, &str)> {
    let at = line.find('=')?;
    Some((&line[..at], &line[at + 1..]))
}

/// A double-quoted string with `\"` and `\\`. Anything else is an error
/// reported by returning `None`.
fn parse_string_value(value: &str) -> Option<String> {
    if value.len() < 2 || !value.starts_with('"') || !value.ends_with('"') {
        return None;
    }
    let inner = &value[1..value.len() - 1];
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            't' => out.push('\t'),
            _ => return None,
        }
    }
    Some(out)
}

/// Bytes to send a key to the pane's program, as a terminal would.
/// `None` means the key has no bytes (e.g. a function key we do not map).
/// Ctrl+Space (the default prefix) is NUL; Ctrl+C is 0x03, so Ctrl-C reaches
/// the program instead of forge.
pub fn key_to_bytes(code: &KeyCode, modifiers: &KeyModifiers) -> Option<Vec<u8>> {
    let ctrl = modifiers.contains(KeyModifiers::CONTROL);
    let alt = modifiers.contains(KeyModifiers::ALT);
    // Alt sends ESC first; the rest is the key without Alt.
    if alt {
        let mut plain = *modifiers;
        plain.remove(KeyModifiers::ALT);
        let mut out = vec![0x1b];
        out.extend(key_to_bytes(code, &plain)?);
        return Some(out);
    }
    match code {
        KeyCode::Char(' ') if ctrl => Some(vec![0x00]),
        KeyCode::Char(ch) if ctrl => {
            let lower = ch.to_ascii_lowercase();
            if lower.is_ascii_lowercase() {
                Some(vec![lower as u8 - b'a' + 1])
            } else {
                None
            }
        }
        KeyCode::Char(ch) => Some(ch.to_string().into_bytes()),
        KeyCode::Enter => Some(vec![b'\r']),
        KeyCode::Tab => Some(vec![b'\t']),
        KeyCode::BackTab => Some(b"\x1b[Z".to_vec()),
        KeyCode::Backspace => Some(vec![0x7f]),
        KeyCode::Esc => Some(vec![0x1b]),
        KeyCode::Left => Some(b"\x1b[D".to_vec()),
        KeyCode::Right => Some(b"\x1b[C".to_vec()),
        KeyCode::Up => Some(b"\x1b[A".to_vec()),
        KeyCode::Down => Some(b"\x1b[B".to_vec()),
        KeyCode::Home => Some(b"\x1b[H".to_vec()),
        KeyCode::End => Some(b"\x1b[F".to_vec()),
        KeyCode::PageUp => Some(b"\x1b[5~".to_vec()),
        KeyCode::PageDown => Some(b"\x1b[6~".to_vec()),
        KeyCode::Delete => Some(b"\x1b[3~".to_vec()),
        KeyCode::Insert => Some(b"\x1b[2~".to_vec()),
        KeyCode::F(1) => Some(b"\x1bOP".to_vec()),
        KeyCode::F(2) => Some(b"\x1bOQ".to_vec()),
        KeyCode::F(3) => Some(b"\x1bOR".to_vec()),
        KeyCode::F(4) => Some(b"\x1bOS".to_vec()),
        KeyCode::F(5) => Some(b"\x1b[15~".to_vec()),
        KeyCode::F(6) => Some(b"\x1b[17~".to_vec()),
        KeyCode::F(7) => Some(b"\x1b[18~".to_vec()),
        KeyCode::F(8) => Some(b"\x1b[19~".to_vec()),
        KeyCode::F(9) => Some(b"\x1b[20~".to_vec()),
        KeyCode::F(10) => Some(b"\x1b[21~".to_vec()),
        KeyCode::F(11) => Some(b"\x1b[23~".to_vec()),
        KeyCode::F(12) => Some(b"\x1b[24~".to_vec()),
        _ => None,
    }
}

pub fn event_to_bytes(event: &KeyEvent) -> Option<Vec<u8>> {
    key_to_bytes(&event.code, &event.modifiers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_of(bindings: &[Binding], action: Action) -> Key {
        bindings.iter().find(|b| b.action == action).unwrap().key
    }

    #[test]
    fn every_action_has_a_default_and_formats_back() {
        let bindings = default_bindings();
        for action in Action::all() {
            assert!(
                bindings.iter().any(|b| b.action == *action),
                "no default for {}",
                action.name()
            );
        }
        for text in ["ctrl-space", "h", "left", "f2", "?", "|", "tab", "backtab"] {
            let parsed = parse_key(text).unwrap();
            let back = format_key(&parsed);
            assert_eq!(parse_key(&back).unwrap(), parsed, "round trip for {text}");
        }
    }

    #[test]
    fn help_and_dispatch_read_the_same_table() {
        let bindings = default_bindings();
        let entries = help_entries(&bindings);
        assert_eq!(entries.len(), Action::all().len());
        for (action, keys) in entries {
            assert!(!keys.is_empty(), "help hides {}", action.name());
            for label in keys {
                let key = parse_key(&label)
                    .unwrap_or_else(|_| panic!("help shows {label:?} that does not parse"));
                assert_eq!(
                    lookup(&bindings, &key),
                    Some(action),
                    "help shows {label:?} but it dispatches elsewhere"
                );
            }
        }
        // And every binding shows in the help.
        for binding in &bindings {
            let (_, keys) = help_entries(&bindings)
                .into_iter()
                .find(|(a, _)| *a == binding.action)
                .unwrap();
            assert!(keys.contains(&format_key(&binding.key)));
        }
        let _ = key_of(&bindings, Action::Quit);
    }

    #[test]
    fn ctrl_space_is_nul_and_ctrl_c_is_0x03() {
        let prefix = parse_key("ctrl-space").unwrap();
        assert_eq!(prefix, default_prefix());
        assert_eq!(
            key_to_bytes(&prefix.code, &prefix.modifiers),
            Some(vec![0x00])
        );
        let ctrl_c = Key::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(
            key_to_bytes(&ctrl_c.code, &ctrl_c.modifiers),
            Some(vec![0x03])
        );
    }

    #[test]
    fn overrides_replace_one_action_and_prefix() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[keys]\n\"tab.new\" = \"z\"\n\"prefix\" = \"ctrl-a\"\n",
        )
        .unwrap();
        let map = load_keymap(dir.path()).unwrap();
        assert_eq!(map.prefix, parse_key("ctrl-a").unwrap());
        assert_eq!(
            lookup(&map.bindings, &parse_key("z").unwrap()),
            Some(Action::TabNew)
        );
        // The old default for that action is gone, others stay.
        assert_eq!(lookup(&map.bindings, &parse_key("c").unwrap()), None);
        assert_eq!(
            lookup(&map.bindings, &parse_key("n").unwrap()),
            Some(Action::TabNext)
        );
    }

    #[test]
    fn bad_config_names_the_file_line_and_reason() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[keys]\n\"nope\" = \"z\"\n").unwrap();
        let error = load_keymap(dir.path()).unwrap_err();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains(":2:"), "{error}");
        assert!(error.contains("unknown action"), "{error}");

        std::fs::write(&path, "[keys]\n\"tab.new\" = \"not-a-key!!!\"\n").unwrap();
        let error = load_keymap(dir.path()).unwrap_err();
        assert!(error.contains("bad key"), "{error}");
    }

    #[test]
    fn missing_file_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let map = load_keymap(dir.path()).unwrap();
        assert_eq!(map.prefix, default_prefix());
        assert_eq!(map.bindings.len(), default_bindings().len());
        assert!(map.mouse_capture);
    }

    #[test]
    fn scroll_has_keyboard_defaults() {
        let bindings = default_bindings();
        assert_eq!(
            lookup(&bindings, &parse_key("pageup").unwrap()),
            Some(Action::PaneScrollUp)
        );
        assert_eq!(
            lookup(&bindings, &parse_key("pagedown").unwrap()),
            Some(Action::PaneScrollDown)
        );
    }

    #[test]
    fn mouse_capture_parses_outside_keys() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "mouse_capture = false\n[keys]\n\"tab.new\" = \"z\"\n",
        )
        .unwrap();
        let map = load_keymap(dir.path()).unwrap();
        assert!(!map.mouse_capture);
        assert_eq!(
            lookup(&map.bindings, &parse_key("z").unwrap()),
            Some(Action::TabNew)
        );

        std::fs::write(dir.path().join("config.toml"), "mouse_capture = yes\n").unwrap();
        let error = load_keymap(dir.path()).unwrap_err();
        assert!(error.contains("mouse_capture"), "{error}");
    }
}
