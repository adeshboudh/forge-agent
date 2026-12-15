//! A pane is a program on a PTY plus an emulator, so "what is on screen" has
//! one answer for a person and for the model (ticket #2, docs/notes/emulator.md).
//!
//! Every test drives a real program. The assertions are on the screen text, not
//! on the bytes the program wrote: the bytes are exactly what a pane exists to
//! interpret.

use std::time::{Duration, Instant};

use forge::pane::{Pane, PaneSpec};

/// Poll until the screen satisfies `done`. The reader thread feeds the emulator
/// asynchronously, so a test cannot read the screen the instant it writes.
/// NAIVE: polling. The real `wait` tool (ticket #7) is the same idea with a
/// pattern, a quiet period and a reported reason.
fn wait_for(pane: &Pane, done: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = pane.screen_text();
        if done(&text) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "screen never matched; last screen:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run(script: &str) -> Pane {
    Pane::spawn(&PaneSpec::command("sh", ["-c", script])).expect("pane starts")
}

#[test]
fn printed_lines_appear_one_per_row() {
    let pane = run("printf 'one\\ntwo\\n'; sleep 5");
    let text = wait_for(&pane, |t| t.contains("two"));
    assert_eq!(text, "one\ntwo");
}

#[test]
fn colour_codes_are_interpreted_not_shown() {
    let pane = run("printf '\\033[31mred\\033[0m plain'; sleep 5");
    let text = wait_for(&pane, |t| t.contains("plain"));
    assert_eq!(text, "red plain");
    assert!(!text.contains('\u{1b}'), "an escape byte reached the text");
}

#[test]
fn cursor_movement_overwrites_in_place() {
    // Back two columns from "abc", then write X: raw bytes would read "abcX".
    let pane = run("printf 'abc\\033[2DX'; sleep 5");
    let text = wait_for(&pane, |t| t.contains('X'));
    assert_eq!(text, "aXc");
}

#[test]
fn clear_screen_removes_what_was_there() {
    let pane = run("printf 'junk\\033[2J\\033[Hfresh'; sleep 5");
    let text = wait_for(&pane, |t| t.contains("fresh"));
    assert_eq!(text, "fresh");
}

#[test]
fn the_alternate_screen_replaces_the_main_one_like_vim_does() {
    let script = "printf 'main\\n'; printf '\\033[?1049h\\033[Halt'; sleep 5";
    let pane = run(script);
    let text = wait_for(&pane, |t| t.contains("alt"));
    assert_eq!(
        text, "alt",
        "the main screen must be hidden, not appended to"
    );
}

#[test]
fn typed_input_reaches_the_program_and_its_answer_is_on_screen() {
    let pane = run("read x; echo got:$x; sleep 5");
    pane.send(b"abc\n").unwrap();
    let text = wait_for(&pane, |t| t.lines().any(|l| l == "got:abc"));
    // The terminal echoed what was typed too: the screen shows both.
    assert!(text.lines().any(|l| l == "abc"), "no echo in:\n{text}");
}

#[test]
fn the_cursor_position_is_reported_as_row_and_column() {
    let pane = run("printf 'ab\\ncde'; sleep 5");
    wait_for(&pane, |t| t.contains("cde"));
    assert_eq!(pane.cursor(), (1, 3));
}

#[test]
fn the_program_sees_a_real_terminal_type_not_dumb() {
    let pane = run("printf 'term=%s' \"$TERM\"; sleep 5");
    let text = wait_for(&pane, |t| t.contains("term="));
    assert_eq!(text, "term=xterm-256color");
}

#[test]
fn dropping_a_pane_stops_its_program() {
    let pane = run("echo $$; sleep 60");
    let text = wait_for(&pane, |t| t.trim().parse::<u32>().is_ok());
    let pid: i32 = text.trim().parse().unwrap();
    drop(pane);
    let deadline = Instant::now() + Duration::from_secs(5);
    // Signal 0 sends nothing; it only reports whether the process exists.
    let alive = || {
        let pid = rustix::process::Pid::from_raw(pid).unwrap();
        rustix::process::test_kill_process(pid).is_ok()
    };
    while alive() {
        assert!(Instant::now() < deadline, "the program outlived its pane");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// Scrollback tail. 100 numbered lines on a 24-row screen leave the first 77
// above the visible area, so the model can read output that already scrolled
// off (a long build log) and not only the last 24 rows of it.

fn numbers(lines: &[String]) -> Vec<u32> {
    lines.iter().map(|l| l.trim().parse().unwrap()).collect()
}

fn scrolled() -> Pane {
    let pane = run("seq 1 100; sleep 5");
    wait_for(&pane, |t| t.contains("100"));
    pane
}

#[test]
fn lines_that_scrolled_off_are_in_the_tail_and_continue_into_the_screen() {
    let pane = scrolled();
    let snap = pane.snapshot(10);
    let tail = numbers(&snap.scrollback);
    assert_eq!(tail.len(), 10);
    assert!(
        tail.windows(2).all(|w| w[1] == w[0] + 1),
        "not consecutive: {tail:?}"
    );
    // No gap and no overlap between the history and the visible screen.
    let first_visible: u32 = snap.screen.lines().next().unwrap().parse().unwrap();
    assert_eq!(*tail.last().unwrap() + 1, first_visible);
    assert_eq!(snap.screen.lines().last(), Some("100"));
}

#[test]
fn the_tail_is_bounded_by_what_was_asked_and_by_what_exists() {
    let pane = scrolled();
    assert_eq!(pane.snapshot(5).scrollback.len(), 5);
    let all = pane.snapshot(100_000).scrollback;
    assert_eq!(
        numbers(&all).first(),
        Some(&1),
        "oldest line is the first one printed"
    );
    assert_eq!(pane.snapshot(0).scrollback.len(), 0);
}

#[test]
fn nothing_has_scrolled_off_yet_so_the_tail_is_empty() {
    let pane = run("printf 'hi'; sleep 5");
    wait_for(&pane, |t| t.contains("hi"));
    assert!(pane.snapshot(50).scrollback.is_empty());
}

#[test]
fn reading_history_does_not_move_the_live_view() {
    // The emulator keeps a scroll position inside the screen it shares with
    // every reader. Reading history must put it back, or the next reader would
    // see old lines where the live screen should be.
    let pane = scrolled();
    let before = pane.screen_text();
    pane.snapshot(50);
    assert_eq!(pane.screen_text(), before);
}

#[test]
fn the_alternate_screen_has_no_history() {
    // vim and friends draw on a screen with no scrollback; the model sees what
    // the person sees, which is that screen only.
    let pane = run("seq 1 100; printf '\\033[?1049h\\033[Halt'; sleep 5");
    wait_for(&pane, |t| t == "alt");
    let snap = pane.snapshot(50);
    assert_eq!(snap.screen, "alt");
    assert!(snap.scrollback.is_empty());
}

#[test]
fn a_snapshot_carries_the_cursor_taken_at_the_same_moment() {
    let pane = run("printf 'ab\\ncde'; sleep 5");
    wait_for(&pane, |t| t.contains("cde"));
    let snap = pane.snapshot(10);
    assert_eq!((snap.screen.as_str(), snap.cursor), ("ab\ncde", (1, 3)));
}
