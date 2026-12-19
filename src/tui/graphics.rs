//! A real image on the start screen, where the terminal can draw one.
//!
//! A terminal is a grid of characters, so a picture has to be asked for with
//! an escape sequence the terminal understands, and the picture then sits on
//! top of the grid. There are three such protocols:
//!
//! - **Kitty graphics** (kitty, Ghostty, WezTerm): `ESC _ G <options> ; <base64> ESC \`.
//!   The picture has an id, so it can be replaced or deleted later.
//! - **iTerm2 inline images** (iTerm2, WezTerm): `ESC ] 1337 ; File=... : <base64> BEL`.
//! - **Sixel**: a bitmap encoded as text. Not done here.
//!
//! NAIVE, on purpose:
//! - Kitty and iTerm2 only. Sixel needs a colour quantiser and an encoder; the
//!   half-block glyph (brand.rs) is what everything else shows.
//! - The terminal is found by environment variables, not asked. A real client
//!   (the `ratatui-image` crate does this) queries the terminal and reads its
//!   answer, which is right over ssh and in tmux; the variables are a guess,
//!   so a guess that might be wrong is switched off in tmux and screen, and
//!   `FORGE_IMAGES=0` turns the image off everywhere.
//! - One picture, one id, one place: the logo.
//!
//! Python anchor: this is the `print("\x1b_G...")` you would write by hand.

/// 512 by 512 pixels: enough for a high-density screen at the size below, and
/// scaled down by the terminal (never up) on an ordinary one.
const LOGO: &[u8] = include_bytes!("../../assets/logo.png");

/// How many cells the logo covers. A cell is about twice as tall as it is
/// wide, so 16 by 8 is a square.
pub const LOGO_COLS: u16 = 16;
pub const LOGO_ROWS: u16 = 8;

/// The id the logo is drawn with, so drawing it again replaces it.
const ID: u32 = 7;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Protocol {
    Kitty,
    Iterm2,
}

/// Which protocol this terminal speaks, from its environment. `get` is how a
/// variable is read, so a test does not touch the real one.
pub fn detect(get: impl Fn(&str) -> Option<String>) -> Option<Protocol> {
    let has = |name: &str| get(name).is_some_and(|v| !v.is_empty());
    if get("FORGE_IMAGES").is_some_and(|v| v == "0" || v == "off") {
        return None;
    }
    // Inside a multiplexer the sequence goes to tmux, not to the terminal
    // behind it, and the picture would print as garbage.
    if has("TMUX") || has("STY") {
        return None;
    }
    let program = get("TERM_PROGRAM").unwrap_or_default();
    let term = get("TERM").unwrap_or_default();
    if has("KITTY_WINDOW_ID")
        || term == "xterm-kitty"
        || term == "xterm-ghostty"
        || program == "ghostty"
        || program == "WezTerm"
    {
        Some(Protocol::Kitty)
    } else if program == "iTerm.app" {
        Some(Protocol::Iterm2)
    } else {
        None
    }
}

/// The text that draws the logo in `cols` by `rows` cells with its top left
/// at the 0-based cell (`col`, `row`). The cursor is put back afterwards, so
/// what ratatui draws next is not displaced.
pub fn place(protocol: Protocol, col: u16, row: u16, cols: u16, rows: u16) -> Vec<u8> {
    let mut out = format!("\x1b7\x1b[{};{}H", row + 1, col + 1).into_bytes();
    let data = base64(LOGO);
    match protocol {
        Protocol::Kitty => {
            // a=T: transmit and show. f=100: PNG. c, r: size in cells.
            // z=-1: under the text, so a popup or a letter is never covered.
            // C=1: leave the cursor alone. q=2: no reply (a reply would arrive
            // as keystrokes). The data goes in pieces of at most 4096 bytes;
            // m=1 says more follows, m=0 that this is the last.
            let chunks: Vec<&[u8]> = data.as_bytes().chunks(4096).collect();
            for (i, chunk) in chunks.iter().enumerate() {
                let more = u8::from(i + 1 < chunks.len());
                let head = if i == 0 {
                    format!("a=T,f=100,i={ID},c={cols},r={rows},z=-1,C=1,q=2,m={more}")
                } else {
                    format!("m={more}")
                };
                out.extend_from_slice(format!("\x1b_G{head};").as_bytes());
                out.extend_from_slice(chunk);
                out.extend_from_slice(b"\x1b\\");
            }
        }
        Protocol::Iterm2 => {
            out.extend_from_slice(
                format!(
                    "\x1b]1337;File=inline=1;size={};width={cols};height={rows};\
                     preserveAspectRatio=1:{data}\x07",
                    LOGO.len()
                )
                .as_bytes(),
            );
        }
    }
    out.extend_from_slice(b"\x1b8");
    out
}

/// The text that removes the logo. iTerm2 has no delete: its picture is part
/// of the cells under it, and goes when they are drawn over.
pub fn clear(protocol: Protocol) -> Vec<u8> {
    match protocol {
        Protocol::Kitty => format!("\x1b_Ga=d,d=i,i={ID},q=2\x1b\\").into_bytes(),
        Protocol::Iterm2 => Vec::new(),
    }
}

/// Standard base64 with padding. Hand-written because it is fifteen lines and
/// a dependency for it would be the larger thing.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let n = (u32::from(group[0]) << 16)
            | (u32::from(*group.get(1).unwrap_or(&0)) << 8)
            | u32::from(*group.get(2).unwrap_or(&0));
        for i in 0..4 {
            // A short last group has fewer real sextets; the rest are padding.
            if i <= group.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn base64_matches_the_standard_examples() {
        // RFC 4648 section 10.
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded, "{plain:?}");
        }
    }

    #[test]
    fn the_terminal_is_told_by_its_environment_and_a_multiplexer_or_a_switch_turns_it_off() {
        assert_eq!(
            detect(env(&[("TERM_PROGRAM", "ghostty")])),
            Some(Protocol::Kitty)
        );
        assert_eq!(
            detect(env(&[("TERM", "xterm-kitty")])),
            Some(Protocol::Kitty)
        );
        assert_eq!(
            detect(env(&[("TERM_PROGRAM", "iTerm.app")])),
            Some(Protocol::Iterm2)
        );
        assert_eq!(detect(env(&[("TERM", "xterm-256color")])), None);
        assert_eq!(detect(env(&[("TERM", "alacritty")])), None);
        assert_eq!(
            detect(env(&[("TERM_PROGRAM", "ghostty"), ("TMUX", "/tmp/x")])),
            None
        );
        assert_eq!(
            detect(env(&[("TERM_PROGRAM", "ghostty"), ("FORGE_IMAGES", "0")])),
            None
        );
    }

    #[test]
    fn kitty_gets_the_png_in_pieces_under_the_text_and_with_the_cursor_put_back() {
        let sent = String::from_utf8(place(Protocol::Kitty, 1, 2, 8, 4)).unwrap();
        // Cursor saved, moved to row 3 column 2 (1-based), restored at the end.
        assert!(sent.starts_with("\x1b7\x1b[3;2H"), "{sent:.40}");
        assert!(sent.ends_with("\x1b8"));
        let pieces: Vec<&str> = sent.split("\x1b_G").skip(1).collect();
        assert!(!pieces.is_empty());
        assert!(
            pieces[0].starts_with("a=T,f=100,i=7,c=8,r=4,z=-1,C=1,q=2,m"),
            "{:.60}",
            pieces[0]
        );
        // Every piece but the last says more follows, and none is over 4096.
        for (i, piece) in pieces.iter().enumerate() {
            let (head, rest) = piece.split_once(';').unwrap();
            let last = i + 1 == pieces.len();
            assert!(head.ends_with(if last { "m=0" } else { "m=1" }), "{head}");
            let body = rest.trim_end_matches("\x1b8").trim_end_matches("\x1b\\");
            assert!(body.len() <= 4096, "{}", body.len());
        }
        // And the pieces, joined, are the PNG.
        let joined: String = pieces
            .iter()
            .map(|p| {
                let body = p.split_once(';').unwrap().1;
                body.trim_end_matches("\x1b8")
                    .trim_end_matches("\x1b\\")
                    .to_owned()
            })
            .collect();
        assert_eq!(joined, base64(LOGO));
        assert_eq!(&LOGO[..4], b"\x89PNG", "the embedded file is a PNG");
    }

    #[test]
    fn iterm2_gets_one_sequence_and_clearing_kitty_names_the_id() {
        let sent = String::from_utf8(place(Protocol::Iterm2, 0, 0, 8, 4)).unwrap();
        assert!(sent.contains("]1337;File=inline=1;"), "{sent:.80}");
        assert!(sent.contains("width=8;height=4"));
        assert!(clear(Protocol::Iterm2).is_empty());
        assert_eq!(clear(Protocol::Kitty), b"\x1b_Ga=d,d=i,i=7,q=2\x1b\\");
    }
}
