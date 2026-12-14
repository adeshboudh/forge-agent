//! `forge tui`: the terminal view over the session logs.
//!
//! It is a reader. It starts nothing and owns no session; closing it changes
//! nothing about any run (the CLI is not the agent, ARCHITECTURE.md section 16).
//!
//! The loop is blocking, not async: the only work is reading files and waiting
//! for a key, and `event::poll` already waits with a timeout.

mod fleet;
mod metrics;

use std::io;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use forge::session::list::list;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use fleet::View;

/// How often the list and the load are re-read.
/// NAIVE: `list` reads every log in full each time. A session index, or
/// watching the files for changes, replaces this when the list gets long.
const REFRESH: Duration = Duration::from_secs(1);

/// `init` switches to the alternate screen and raw mode, and installs a panic
/// hook that undoes both, so a crash does not leave the shell unusable.
pub fn run(sessions: &Path) -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, sessions);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, sessions: &Path) -> io::Result<()> {
    let mut view = View::default();
    let mut sampler = metrics::Sampler::default();
    let mut next_refresh = Instant::now();
    loop {
        if Instant::now() >= next_refresh {
            view.refresh(list(sessions).map_err(|e| e.to_string()), sampler.sample());
            next_refresh = Instant::now() + REFRESH;
        }
        terminal.draw(|frame| fleet::draw(frame, &view, SystemTime::now()))?;
        // Wakes on a key, a resize, or when the next refresh is due.
        if event::poll(next_refresh.saturating_duration_since(Instant::now()))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && !on_key(&mut view, key)
        {
            return Ok(());
        }
    }
}

/// False means quit. Raw mode turns off the terminal's own Ctrl-C handling, so
/// Ctrl-C arrives here as a key like any other and must be handled.
fn on_key(view: &mut View, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return false,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
        KeyCode::Char('j') | KeyCode::Down => view.move_selection(1),
        KeyCode::Char('k') | KeyCode::Up => view.move_selection(-1),
        _ => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn q_escape_and_ctrl_c_quit() {
        let mut view = View::default();
        for key in [
            press(KeyCode::Char('q'), KeyModifiers::NONE),
            press(KeyCode::Esc, KeyModifiers::NONE),
            press(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            assert!(!on_key(&mut view, key), "{key:?}");
        }
    }

    #[test]
    fn a_plain_c_does_not_quit() {
        let mut view = View::default();
        assert!(on_key(
            &mut view,
            press(KeyCode::Char('c'), KeyModifiers::NONE)
        ));
    }
}
