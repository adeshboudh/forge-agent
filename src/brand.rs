//! forge's identity as the program uses it: the colours, the banner, and
//! Spark, the mascot whose glyph shows what the agent is doing. The files that
//! define the brand are in `docs/brand/` (BRAND.md); this is the same thing in
//! the form a terminal can draw.
//!
//! Spark's glyphs are Unicode (the four-point stars from the Dingbats block),
//! not ASCII, so every mark has a plain-ASCII twin. `ascii()` chooses.

use std::sync::OnceLock;

/// The palette, as RGB so the interface can wrap them in its own colour type.
pub const EMBER: (u8, u8, u8) = (0xff, 0x6b, 0x1a);
pub const GLOW: (u8, u8, u8) = (0xff, 0xb3, 0x47);
pub const HOT_WHITE: (u8, u8, u8) = (0xff, 0xe9, 0xc7);

/// What the agent is doing, as Spark shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    /// Waiting for you.
    Ready,
    /// Running. The two frames alternate, so it twinkles.
    Working(u64),
    /// A command waits for your answer.
    Asking,
    /// The run ended in an error.
    Failed,
}

/// Spark for `mood`: two or three characters, the same width in both sets so
/// the header does not jump when the set changes.
pub fn spark(mood: Mood) -> &'static str {
    spark_in(mood, ascii())
}

fn spark_in(mood: Mood, ascii: bool) -> &'static str {
    match (mood, ascii) {
        (Mood::Ready, false) => "✦  ",
        (Mood::Ready, true) => "*  ",
        // One frame in four is the dim star: a slow twinkle, not a strobe.
        (Mood::Working(tick), false) => {
            if tick / 4 % 2 == 0 {
                "✦  "
            } else {
                "✧  "
            }
        }
        (Mood::Working(tick), true) => {
            if tick / 4 % 2 == 0 {
                "*  "
            } else {
                "+  "
            }
        }
        (Mood::Asking, false) => "✦! ",
        (Mood::Asking, true) => "*! ",
        (Mood::Failed, false) => "✧× ",
        (Mood::Failed, true) => "+x ",
    }
}

/// Forge Sparks: the hammer with sparks drifting off it. The header shows it
/// while the agent works. Seven frames, eight cells wide in both sets, from the
/// Stitch mock (`forge_tui_watching_session`, "1. Forge Sparks"). The mock steps
/// every 110 ms; the screen's clock is 80 ms a tick, so it runs a little fast.
pub fn forge_sparks(tick: u64) -> &'static str {
    forge_sparks_in(tick, ascii())
}

fn forge_sparks_in(tick: u64, ascii: bool) -> &'static str {
    const FANCY: [&str; 7] = [
        "⚒       ",
        "⚒✦      ",
        "⚒ ✦ ·   ",
        "⚒  ✦ ˚  ",
        "⚒   · ⊹ ",
        "⚒     · ",
        "⚒       ",
    ];
    const PLAIN: [&str; 7] = [
        "T       ", "T*      ", "T * .   ", "T  * '  ", "T   . + ", "T     . ", "T       ",
    ];
    let frames = if ascii { &PLAIN } else { &FANCY };
    frames[(tick % frames.len() as u64) as usize]
}

/// Braille Orbit: two braille cells that chase each other round. The active
/// step shows it while the model writes ("3. Braille Orbit" in the same mock).
/// Two cells wide in both sets.
pub fn orbit(tick: u64) -> &'static str {
    orbit_in(tick, ascii())
}

fn orbit_in(tick: u64, ascii: bool) -> &'static str {
    const FANCY: [&str; 8] = ["⣾⠁", "⣽⠂", "⣻⠄", "⢿⡀", "⡿⢀", "⣟⠠", "⣯⠐", "⣷⠈"];
    const PLAIN: [&str; 8] = ["| ", "/ ", "- ", "\\ ", "| ", "/ ", "- ", "\\ "];
    let frames = if ascii { &PLAIN } else { &FANCY };
    frames[(tick % frames.len() as u64) as usize]
}

/// The logo as text, for a terminal that can draw it.
pub fn banner() -> &'static str {
    banner_in(ascii())
}

fn banner_in(ascii: bool) -> &'static str {
    if ascii {
        " \\\n  \\    *\n  /\n /    ___   forge\n"
    } else {
        " ▀▄\n   ▀▄    ✦\n   ▄▀\n ▄▀    ▂▂▂   forge\n"
    }
}

/// The block-letter FORGE of the start screen, six rows, 43 cells wide, or
/// `None` where only ASCII may be drawn: the letters are box-drawing glyphs
/// and a flattened ASCII copy would not read as the word. The caller falls
/// back to Spark and the name on one line.
pub fn wordmark() -> Option<[&'static str; 6]> {
    wordmark_in(ascii())
}

fn wordmark_in(ascii: bool) -> Option<[&'static str; 6]> {
    (!ascii).then_some([
        "███████╗ ██████╗ ██████╗  ██████╗ ███████╗",
        "██╔════╝██╔═══██╗██╔══██╗██╔════╝ ██╔════╝",
        "█████╗  ██║   ██║██████╔╝██║  ███╗█████╗  ",
        "██╔══╝  ██║   ██║██╔══██╗██║   ██║██╔══╝  ",
        "██║     ╚██████╔╝██║  ██║╚██████╔╝███████╗",
        "╚═╝      ╚═════╝ ╚═╝  ╚═╝ ╚═════╝ ╚══════╝",
    ])
}

/// Whether to draw only ASCII. Chosen once.
///
/// `FORGE_ASCII=1` forces it and `FORGE_ASCII=0` forbids it. Otherwise it is
/// guessed from the environment: a terminal that says it is `dumb` or the bare
/// Linux console, a Unix locale that is not UTF-8, or a Windows terminal that
/// is not a modern one (Windows Terminal, VS Code and most others set a variable
/// we can see; the old console host sets none).
///
/// NAIVE: a guess from environment variables, not a query of the terminal. A
/// terminal that lies gets the wrong set, which `FORGE_ASCII` corrects.
pub fn ascii() -> bool {
    static CHOICE: OnceLock<bool> = OnceLock::new();
    *CHOICE.get_or_init(|| {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        decide(
            &var("FORGE_ASCII"),
            &var("TERM"),
            &[var("LC_ALL"), var("LC_CTYPE"), var("LANG")],
            cfg!(windows),
            ["WT_SESSION", "TERM_PROGRAM", "ConEmuPID", "ALACRITTY_LOG"]
                .iter()
                .any(|name| !var(name).is_empty()),
        )
    })
}

fn decide(forced: &str, term: &str, locales: &[String], windows: bool, modern: bool) -> bool {
    match forced {
        "1" | "true" | "yes" => return true,
        "0" | "false" | "no" => return false,
        _ => {}
    }
    if term == "dumb" || term == "linux" {
        return true;
    }
    if windows {
        return !modern;
    }
    // The first locale variable that is set decides, as in POSIX.
    match locales.iter().find(|v| !v.is_empty()) {
        Some(locale) => {
            let locale = locale.to_ascii_lowercase();
            !(locale.contains("utf-8") || locale.contains("utf8"))
        }
        // Nothing set: assume UTF-8. Every current system defaults to it.
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn width(text: &str) -> usize {
        text.chars().count()
    }

    #[test]
    fn every_mood_has_an_ascii_twin_of_the_same_width() {
        for mood in [
            Mood::Ready,
            Mood::Working(0),
            Mood::Working(4),
            Mood::Asking,
            Mood::Failed,
        ] {
            let (fancy, plain) = (spark_in(mood, false), spark_in(mood, true));
            assert_eq!(width(fancy), width(plain), "{mood:?}");
            assert!(plain.is_ascii(), "{plain:?} is not ASCII");
        }
    }

    #[test]
    fn working_twinkles_and_the_other_moods_do_not() {
        assert_ne!(
            spark_in(Mood::Working(0), false),
            spark_in(Mood::Working(4), false)
        );
        assert_eq!(
            spark_in(Mood::Working(0), false),
            spark_in(Mood::Working(3), false)
        );
        assert_eq!(spark_in(Mood::Ready, false), "✦  ");
    }

    #[test]
    fn forge_sparks_has_seven_frames_that_move_and_a_plain_twin_of_the_same_width() {
        let fancy: Vec<_> = (0..7).map(|t| forge_sparks_in(t, false)).collect();
        assert!(fancy.iter().any(|f| *f != fancy[0]), "it never moves");
        for t in 0..7 {
            let (a, b) = (forge_sparks_in(t, false), forge_sparks_in(t, true));
            assert_eq!(width(a), 8, "{a:?}");
            assert_eq!(width(a), width(b), "frame {t}");
            assert!(b.is_ascii(), "{b:?}");
        }
        // It loops.
        assert_eq!(forge_sparks_in(0, false), forge_sparks_in(7, false));
    }

    #[test]
    fn the_orbit_visits_eight_different_frames_two_cells_wide() {
        let mut seen: Vec<_> = (0..8).map(|t| orbit_in(t, false)).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 8);
        for t in 0..8 {
            assert_eq!(width(orbit_in(t, false)), 2);
            assert_eq!(width(orbit_in(t, true)), 2);
            assert!(orbit_in(t, true).is_ascii());
        }
        assert_eq!(orbit_in(0, false), orbit_in(8, false));
    }

    #[test]
    fn the_ascii_banner_is_ascii_and_the_same_shape() {
        assert!(banner_in(true).is_ascii());
        assert_eq!(
            banner_in(true).lines().count(),
            banner_in(false).lines().count()
        );
        assert!(!banner_in(false).is_ascii());
    }

    #[test]
    fn the_choice_follows_the_environment() {
        let utf8 = vec![String::new(), String::new(), "en_US.UTF-8".to_owned()];
        let c = vec![String::new(), String::new(), "C".to_owned()];
        // A forced choice beats everything.
        assert!(decide("1", "xterm", &utf8, false, true));
        assert!(!decide("0", "dumb", &c, false, false));
        // A dumb terminal and the Linux console cannot draw it.
        assert!(decide("", "dumb", &utf8, false, true));
        assert!(decide("", "linux", &utf8, false, true));
        // Unix: the locale decides, and an unset locale is taken as UTF-8.
        assert!(!decide("", "xterm-256color", &utf8, false, false));
        assert!(decide("", "xterm-256color", &c, false, false));
        assert!(!decide("", "xterm-256color", &[], false, false));
        // LC_ALL wins over LANG, as in POSIX.
        let mixed = vec!["C".to_owned(), String::new(), "en_US.UTF-8".to_owned()];
        assert!(decide("", "xterm", &mixed, false, false));
        // Windows: only a terminal known to be modern gets the Unicode set.
        assert!(!decide("", "", &[], true, true));
        assert!(decide("", "", &[], true, false));
    }
}
