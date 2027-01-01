//! Key bindings: which key does what, read from `keybindings.json`.
//!
//! Python anchor: this is a `dict[str, list[str]]` loaded with `json.load`,
//! with the defaults as the dict you start from and the file's entries
//! replacing them one action at a time.
//!
//! Only chords are configurable: a key with a modifier (Ctrl, Alt, Shift) or a
//! function key. Plain keys (letters, Enter, Backspace, the arrows, PgUp/PgDn)
//! stay fixed, because they are the text box and the scrolling, and a bad edit
//! there would leave nothing to type or scroll with.
//!
//! NAIVE: the file is read once when the screen starts, so a change needs a
//! restart (the display settings re-read every second; keys do not). Real
//! TUIs (opencode, Claude Code's `keybindings.json`) watch the file; we defer
//! it because a half-saved file could unbind Ctrl+C in the middle of a session.

use std::collections::BTreeMap;
use std::path::Path;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

pub const FILE: &str = "keybindings.json";

/// Everything a chord can be bound to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Bind {
    Quit,
    Kill,
    Interrupt,
    Cancel,
    Background,
    Palette,
    Mode,
    Always,
    Newline,
    Clear,
    Paste,
    Wider,
    Narrower,
    FilePrev,
    FileNext,
    HunkPrev,
    HunkNext,
    Latest,
}

struct Info {
    bind: Bind,
    /// The name used in the file.
    name: &'static str,
    what: &'static str,
    defaults: &'static [&'static str],
}

const ALL: &[Info] = &[
    Info {
        bind: Bind::Quit,
        name: "quit",
        what: "quit, pressed twice (the agent keeps running)",
        defaults: &["Ctrl+C"],
    },
    Info {
        bind: Bind::Kill,
        name: "kill",
        what: "stop the agent and quit, pressed twice",
        defaults: &["Ctrl+K"],
    },
    Info {
        bind: Bind::Interrupt,
        name: "interrupt",
        what: "deny, close the diff, or interrupt; typed text: twice clears",
        defaults: &["Esc"],
    },
    Info {
        bind: Bind::Cancel,
        name: "cancel",
        what: "cancel the run (same as interrupt)",
        defaults: &["F4"],
    },
    Info {
        bind: Bind::Background,
        name: "background",
        what: "let the running command go on in the background",
        defaults: &["Ctrl+B"],
    },
    Info {
        bind: Bind::Palette,
        name: "palette",
        what: "open the command list",
        defaults: &["Ctrl+P"],
    },
    Info {
        bind: Bind::Mode,
        name: "mode",
        what: "next permission mode: plan, work, auto",
        defaults: &["Shift+Tab"],
    },
    Info {
        bind: Bind::Always,
        name: "always_allow",
        what: "allow the asked command, now and from here on in this folder",
        defaults: &["Ctrl+Y"],
    },
    Info {
        bind: Bind::Newline,
        name: "newline",
        what: "a line break in the message instead of sending",
        defaults: &["Alt+Enter", "Shift+Enter", "Ctrl+J"],
    },
    Info {
        bind: Bind::Clear,
        name: "clear_input",
        what: "clear what is typed (Claude Code's chat:clearInput)",
        defaults: &["Ctrl+L"],
    },
    Info {
        bind: Bind::Paste,
        name: "paste",
        what: "paste the clipboard; again, right after, opens a block as text",
        defaults: &["Ctrl+V"],
    },
    Info {
        bind: Bind::Wider,
        name: "sidebar_wider",
        what: "make the side panel wider",
        defaults: &["Alt+Left", "Alt+Shift+["],
    },
    Info {
        bind: Bind::Narrower,
        name: "sidebar_narrower",
        what: "make the side panel narrower",
        defaults: &["Alt+Right", "Alt+Shift+]"],
    },
    Info {
        bind: Bind::FilePrev,
        name: "file_prev",
        what: "pick the previous changed file",
        defaults: &["Ctrl+Up", "Alt+Up"],
    },
    Info {
        bind: Bind::FileNext,
        name: "file_next",
        what: "pick the next changed file",
        defaults: &["Ctrl+Down", "Alt+Down"],
    },
    Info {
        bind: Bind::HunkPrev,
        name: "hunk_prev",
        what: "previous hunk of the open diff",
        defaults: &["Alt+["],
    },
    Info {
        bind: Bind::HunkNext,
        name: "hunk_next",
        what: "next hunk of the open diff",
        defaults: &["Alt+]"],
    },
    Info {
        bind: Bind::Latest,
        name: "jump_to_latest",
        what: "back to the newest line of the transcript",
        defaults: &["Ctrl+End"],
    },
];

/// One key with its modifiers, in the form events are compared in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Chord {
    code: KeyCode,
    mods: KeyModifiers,
}

#[derive(Clone, Debug)]
pub struct Keymap {
    chords: BTreeMap<Bind, Vec<Chord>>,
}

impl Default for Keymap {
    fn default() -> Self {
        let chords = ALL
            .iter()
            .map(|i| {
                let list = i
                    .defaults
                    .iter()
                    .map(|d| parse(d).expect("a default binding parses"))
                    .collect();
                (i.bind, list)
            })
            .collect();
        Self { chords }
    }
}

impl Keymap {
    /// The defaults, then `keybindings.json` in `dir` on top, one action at a
    /// time. Anything wrong with the file is returned as text and the
    /// affected action keeps its default: a typo must not unbind Ctrl+C.
    pub fn load(dir: &Path) -> (Self, Vec<String>) {
        let mut map = Self::default();
        let path = dir.join(FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (map, Vec::new()),
            Err(e) => return (map, vec![format!("{}: {e}", path.display())]),
        };
        let problems = map.apply(&text);
        (map, problems)
    }

    fn apply(&mut self, text: &str) -> Vec<String> {
        let mut problems = Vec::new();
        let Ok(Value::Object(entries)) = serde_json::from_str::<Value>(text) else {
            return vec![format!(
                "{FILE}: not a JSON object like {{\"quit\": [\"Ctrl+C\"]}}"
            )];
        };
        for (name, value) in entries {
            let Some(info) = ALL.iter().find(|i| i.name == name) else {
                problems.push(format!("{FILE}: no action called {name:?}"));
                continue;
            };
            // "Ctrl+Q" alone is as good as ["Ctrl+Q"].
            let wanted: Vec<&str> = match &value {
                Value::String(one) => vec![one.as_str()],
                Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            let mut parsed = Vec::new();
            for text in &wanted {
                match parse(text) {
                    Ok(chord) => parsed.push(chord),
                    Err(why) => problems.push(format!("{FILE}: {name}: {text:?}: {why}")),
                }
            }
            if parsed.is_empty() {
                problems.push(format!("{FILE}: {name}: no usable key, kept the default"));
                continue;
            }
            self.chords.insert(info.bind, parsed);
        }
        // A key that does two things does only the first; say so.
        let mut seen: Vec<(Chord, Bind)> = Vec::new();
        for (bind, list) in &self.chords {
            for chord in list {
                match seen.iter().find(|(c, _)| c == chord) {
                    Some((_, other)) => problems.push(format!(
                        "{FILE}: {} is bound to both {} and {}",
                        show(*chord),
                        name_of(*other),
                        name_of(*bind)
                    )),
                    None => seen.push((*chord, *bind)),
                }
            }
        }
        problems
    }

    /// Whether this key event is one of the keys for `bind`.
    pub fn is(&self, bind: Bind, key: &KeyEvent) -> bool {
        let now = normalise(key);
        self.chords
            .get(&bind)
            .is_some_and(|list| list.iter().any(|c| *c == now))
    }

    /// `Ctrl+C / Alt+Left`: how the screens name the keys for `bind`.
    pub fn label(&self, bind: Bind) -> String {
        self.chords
            .get(&bind)
            .map(|list| {
                list.iter()
                    .map(|c| show(*c))
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .unwrap_or_default()
    }

    /// Every action with its keys and what it does, for the keybindings page.
    pub fn rows(&self) -> Vec<(String, &'static str)> {
        ALL.iter().map(|i| (self.label(i.bind), i.what)).collect()
    }
}

fn name_of(bind: Bind) -> &'static str {
    ALL.iter().find(|i| i.bind == bind).map_or("?", |i| i.name)
}

/// What terminals send for Shift plus a symbol key: `{` for Shift+`[`. Some
/// send the character, some send `[` with Shift held, so both are turned into
/// the second form before comparing. (US layout only: NAIVE.)
fn unshifted(c: char) -> Option<char> {
    Some(match c {
        '{' => '[',
        '}' => ']',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        ':' => ';',
        '"' => '\'',
        '|' => '\\',
        '+' => '=',
        '_' => '-',
        '~' => '`',
        _ => return None,
    })
}

fn normalise(key: &KeyEvent) -> Chord {
    // Only these three count: key-release and lock states are not chords.
    let mut mods =
        key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
    let code = match key.code {
        KeyCode::Char(c) => {
            if let Some(base) = unshifted(c) {
                mods |= KeyModifiers::SHIFT;
                KeyCode::Char(base)
            } else if c.is_uppercase() {
                mods |= KeyModifiers::SHIFT;
                KeyCode::Char(c.to_ascii_lowercase())
            } else {
                KeyCode::Char(c)
            }
        }
        // Shift+Tab arrives as its own key.
        KeyCode::BackTab => {
            mods |= KeyModifiers::SHIFT;
            KeyCode::Tab
        }
        other => other,
    };
    Chord { code, mods }
}

fn parse(text: &str) -> Result<Chord, String> {
    let mut mods = KeyModifiers::NONE;
    let mut parts: Vec<&str> = text.split('+').collect();
    // "Alt++" is Alt and the plus key: the split leaves two empty tails.
    if text.ends_with("++") {
        parts.truncate(parts.len() - 2);
        parts.push("+");
    }
    let Some(last) = parts.pop() else {
        return Err("empty".into());
    };
    for m in parts {
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => KeyModifiers::CONTROL,
            "alt" | "option" | "meta" => KeyModifiers::ALT,
            "shift" => KeyModifiers::SHIFT,
            other => return Err(format!("{other:?} is not Ctrl, Alt or Shift")),
        };
    }
    let code = match last.to_ascii_lowercase().as_str() {
        "esc" | "escape" => KeyCode::Esc,
        "enter" | "return" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "space" => KeyCode::Char(' '),
        "backspace" => KeyCode::Backspace,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        f if f.starts_with('f') && f[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => {
            KeyCode::F(f[1..].parse().unwrap_or(1))
        }
        _ => {
            let mut chars = last.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    let c = c.to_lowercase().next().unwrap_or(c);
                    KeyCode::Char(c)
                }
                _ => return Err(format!("{last:?} is not a key I know")),
            }
        }
    };
    // A plain key is the text box, not a chord. Function keys, Esc, Tab and
    // the like stand alone; a letter or symbol needs Ctrl or Alt.
    if let KeyCode::Char(_) = code
        && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return Err("a letter or symbol needs Ctrl or Alt, or it could not be typed".into());
    }
    // Normalise the same way events are, so "Shift+{" and "Shift+[" agree.
    let event = KeyEvent::new(code, mods);
    Ok(normalise(&event))
}

fn show(c: Chord) -> String {
    let mut out = String::new();
    for (flag, name) in [
        (KeyModifiers::CONTROL, "Ctrl"),
        (KeyModifiers::ALT, "Alt"),
        (KeyModifiers::SHIFT, "Shift"),
    ] {
        if c.mods.contains(flag) {
            out.push_str(name);
            out.push('+');
        }
    }
    out.push_str(&match c.code {
        KeyCode::Char(' ') => "Space".to_owned(),
        KeyCode::Char(ch) => ch.to_uppercase().to_string(),
        KeyCode::F(n) => format!("F{n}"),
        other => format!("{other:?}"),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn the_defaults_are_what_the_screens_always_did() {
        let k = Keymap::default();
        assert!(k.is(Bind::Quit, &key(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(k.is(Bind::Interrupt, &key(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(k.is(Bind::Cancel, &key(KeyCode::F(4), KeyModifiers::NONE)));
        assert!(k.is(Bind::Newline, &key(KeyCode::Enter, KeyModifiers::ALT)));
        assert!(k.is(Bind::Newline, &key(KeyCode::Enter, KeyModifiers::SHIFT)));
        assert!(!k.is(Bind::Newline, &key(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(!k.is(Bind::Quit, &key(KeyCode::Char('c'), KeyModifiers::NONE)));
        assert_eq!(k.label(Bind::Wider), "Alt+Left / Alt+Shift+[");
    }

    #[test]
    fn shift_and_a_bracket_match_however_the_terminal_reports_it() {
        let k = Keymap::default();
        let alt = KeyModifiers::ALT;
        let both = KeyModifiers::ALT | KeyModifiers::SHIFT;
        for (wide, code, mods) in [
            (true, KeyCode::Char('{'), alt),
            (true, KeyCode::Char('{'), both),
            (true, KeyCode::Char('['), both),
            (false, KeyCode::Char('['), alt),
        ] {
            assert_eq!(
                k.is(Bind::Wider, &key(code, mods)),
                wide,
                "{code:?} {mods:?}"
            );
        }
        // Alt+[ alone is the hunk key.
        assert!(k.is(Bind::HunkPrev, &key(KeyCode::Char('['), alt)));
    }

    #[test]
    fn a_file_replaces_one_action_and_leaves_the_rest() {
        let mut k = Keymap::default();
        let problems = k.apply(r#"{"quit": ["Ctrl+Q"], "cancel": "F5"}"#);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(k.is(Bind::Quit, &key(KeyCode::Char('q'), KeyModifiers::CONTROL)));
        assert!(!k.is(Bind::Quit, &key(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(k.is(Bind::Cancel, &key(KeyCode::F(5), KeyModifiers::NONE)));
        assert!(k.is(Bind::Kill, &key(KeyCode::Char('k'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn mistakes_are_reported_and_the_default_stays() {
        let mut k = Keymap::default();
        let problems = k.apply(
            r#"{"quit": ["Ctrl+Nope"], "flap": ["F9"], "kill": ["x"], "palette": ["Ctrl+K"]}"#,
        );
        let all = problems.join("\n");
        assert!(all.contains("Nope"), "{all}");
        assert!(all.contains("no action called \"flap\""), "{all}");
        assert!(all.contains("needs Ctrl or Alt"), "{all}");
        assert!(
            all.contains("bound to both"),
            "two actions on Ctrl+K: {all}"
        );
        assert!(k.is(Bind::Quit, &key(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(k.is(Bind::Kill, &key(KeyCode::Char('k'), KeyModifiers::CONTROL)));
        assert!(
            !Keymap::default().apply("[1, 2]").is_empty(),
            "not an object"
        );
    }

    #[test]
    fn a_missing_file_is_the_defaults_and_a_broken_one_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (k, problems) = Keymap::load(dir.path());
        assert!(problems.is_empty());
        assert!(k.is(Bind::Quit, &key(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        std::fs::write(dir.path().join(FILE), "{ not json").unwrap();
        let (k, problems) = Keymap::load(dir.path());
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(k.is(Bind::Quit, &key(KeyCode::Char('c'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn plus_alone_and_capital_letters_parse() {
        assert!(parse("Alt++").is_ok());
        let k = parse("Ctrl+Shift+P").unwrap();
        assert_eq!(
            k,
            normalise(&key(KeyCode::Char('P'), KeyModifiers::CONTROL))
        );
    }
}
