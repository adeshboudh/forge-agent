//! Named keys for `pty_write`: what a keyboard sends when a key is pressed.
//!
//! Text is not enough to drive a full-screen program: leaving `vim` takes
//! Escape, moving in `less` takes an arrow, stopping a build takes Ctrl-C, and
//! none of those is a character. A model asked to write them as raw control
//! bytes inside JSON gets them wrong; a model asked for `Esc` or `Down` does
//! not. The list is closed on purpose: a name outside it is an error the model
//! can read, never a guess, and an approver reading `["Esc", ":wq", "Enter"]`
//! can tell what it does.
//!
//! The one catch is that arrows, Home and End send different bytes depending on
//! a mode the *program* switches on (`ESC O A` instead of `ESC [ A`), so the
//! caller says which mode the terminal is in.

/// What a name stands for in the default mode, and in the program's own mode
/// (`application`) where the two differ.
struct Key {
    name: &'static str,
    normal: &'static str,
    application: &'static str,
}

const fn same(name: &'static str, bytes: &'static str) -> Key {
    Key {
        name,
        normal: bytes,
        application: bytes,
    }
}

const fn moves(name: &'static str, normal: &'static str, application: &'static str) -> Key {
    Key {
        name,
        normal,
        application,
    }
}

// Sequences are xterm's, which is what `TERM=xterm-256color` promises.
const KEYS: &[Key] = &[
    same("Enter", "\r"),
    same("Tab", "\t"),
    same("Esc", "\x1b"),
    same("Backspace", "\x7f"),
    same("Delete", "\x1b[3~"),
    moves("Up", "\x1b[A", "\x1bOA"),
    moves("Down", "\x1b[B", "\x1bOB"),
    moves("Right", "\x1b[C", "\x1bOC"),
    moves("Left", "\x1b[D", "\x1bOD"),
    moves("Home", "\x1b[H", "\x1bOH"),
    moves("End", "\x1b[F", "\x1bOF"),
    same("PageUp", "\x1b[5~"),
    same("PageDown", "\x1b[6~"),
    same("F1", "\x1bOP"),
    same("F2", "\x1bOQ"),
    same("F3", "\x1bOR"),
    same("F4", "\x1bOS"),
    same("F5", "\x1b[15~"),
    same("F6", "\x1b[17~"),
    same("F7", "\x1b[18~"),
    same("F8", "\x1b[19~"),
    same("F9", "\x1b[20~"),
    same("F10", "\x1b[21~"),
    same("F11", "\x1b[23~"),
    same("F12", "\x1b[24~"),
];

/// What to tell a model that got a name wrong.
pub const NAMES: &str = "Enter, Tab, Esc, Backspace, Delete, Up, Down, Left, Right, Home, End, \
                         PageUp, PageDown, F1 to F12, and Ctrl-<letter> such as Ctrl-C";

/// The bytes for these keys, pressed in order. `application_cursor` is whether
/// the program asked for its own arrow-key mode.
pub fn encode(keys: &[String], application_cursor: bool) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    for name in keys {
        bytes.extend(one(name.trim(), application_cursor)?);
    }
    Ok(bytes)
}

fn one(name: &str, application_cursor: bool) -> Result<Vec<u8>, String> {
    if let Some(letter) = ctrl_letter(name) {
        // Ctrl-A is 1, Ctrl-C is 3, Ctrl-Z is 26: the letter with the top bits cleared.
        return Ok(vec![letter.to_ascii_uppercase() as u8 & 0x1f]);
    }
    let key = KEYS
        .iter()
        .find(|key| key.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("unknown key {name:?}. The keys are: {NAMES}"))?;
    let bytes = if application_cursor {
        key.application
    } else {
        key.normal
    };
    Ok(bytes.as_bytes().to_vec())
}

/// `Ctrl-C`, `ctrl-c` or `Ctrl+C`: the letter, if the name is exactly that.
fn ctrl_letter(name: &str) -> Option<char> {
    let rest = name
        .get(..5)
        .filter(|head| head.eq_ignore_ascii_case("ctrl-") || head.eq_ignore_ascii_case("ctrl+"))
        .map(|_| &name[5..])?;
    let mut chars = rest.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    /// The `terminals` skill lists the keys by name. If a key is added here or
    /// one is renamed and the skill is not, the model is told to press a key
    /// that does not exist, which no other test would notice.
    #[test]
    fn every_key_the_terminals_skill_lists_is_one_this_encoder_knows() {
        let skill = include_str!("../skills/terminals.md");
        let line = skill
            .lines()
            .find(|l| l.starts_with("Keys, by name: "))
            .expect("the skill lists the keys on a line that starts `Keys, by name: `");
        let list = line
            .trim_start_matches("Keys, by name: ")
            .split_once(", and ")
            .unwrap()
            .0;
        let mut seen = 0;
        for name in list.split(", ") {
            if name == "F1 to F12" {
                for n in 1..=12 {
                    assert!(encode(&keys(&[&format!("F{n}")]), false).is_ok(), "F{n}");
                }
            } else {
                assert!(encode(&keys(&[name]), false).is_ok(), "{name} is not a key");
            }
            seen += 1;
        }
        assert!(seen >= 13, "only {seen} names were listed");
        // And the other way: the list the encoder reports is the one the skill gives.
        assert!(
            NAMES.starts_with(list.replace('\n', " ").as_str()),
            "{NAMES}"
        );
    }

    #[test]
    fn the_editing_keys_send_what_a_keyboard_sends() {
        let sent = encode(
            &keys(&["Esc", "Enter", "Tab", "Backspace", "Delete"]),
            false,
        )
        .unwrap();
        assert_eq!(sent, b"\x1b\r\t\x7f\x1b[3~");
    }

    #[test]
    fn control_letters_are_the_letter_with_the_top_bits_cleared() {
        assert_eq!(encode(&keys(&["Ctrl-C"]), false).unwrap(), [3]);
        assert_eq!(encode(&keys(&["ctrl-d"]), false).unwrap(), [4]);
        assert_eq!(encode(&keys(&["Ctrl+Z"]), false).unwrap(), [26]);
        assert_eq!(encode(&keys(&["Ctrl-a"]), false).unwrap(), [1]);
    }

    #[test]
    fn arrows_use_the_mode_the_program_switched_on() {
        let names = keys(&["Up", "Down", "Right", "Left", "Home", "End"]);
        assert_eq!(
            encode(&names, false).unwrap(),
            b"\x1b[A\x1b[B\x1b[C\x1b[D\x1b[H\x1b[F"
        );
        assert_eq!(
            encode(&names, true).unwrap(),
            b"\x1bOA\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF"
        );
        // Keys with no second form do not change.
        assert_eq!(
            encode(&keys(&["PageDown"]), true).unwrap(),
            encode(&keys(&["PageDown"]), false).unwrap()
        );
    }

    #[test]
    fn function_keys_are_the_xterm_sequences() {
        let all: Vec<String> = (1..=12).map(|n| format!("F{n}")).collect();
        let sent = String::from_utf8(encode(&all, false).unwrap()).unwrap();
        assert!(sent.starts_with("\x1bOP\x1bOQ\x1bOR\x1bOS\x1b[15~\x1b[17~"));
        assert!(sent.ends_with("\x1b[23~\x1b[24~"));
    }

    #[test]
    fn names_are_not_case_sensitive_and_order_is_kept() {
        assert_eq!(encode(&keys(&["esc", "ENTER"]), false).unwrap(), b"\x1b\r");
        assert_eq!(
            encode(&keys(&["Down", "Down", "Enter"]), false).unwrap(),
            b"\x1b[B\x1b[B\r"
        );
    }

    #[test]
    fn a_name_outside_the_list_is_an_error_that_lists_the_names() {
        for bad in [
            "Ctrl-",
            "Ctrl-1",
            "Ctrl-CC",
            "Super",
            "",
            "\x1b",
            "Alt-F",
            "Shift-Tab",
        ] {
            let error = encode(&keys(&[bad]), false).unwrap_err();
            assert!(
                error.contains("unknown key") && error.contains("PageDown"),
                "{bad:?}: {error}"
            );
        }
        // One bad name sends nothing at all, not the good ones before it.
        assert!(encode(&keys(&["Enter", "Hyper"]), false).is_err());
    }
}
