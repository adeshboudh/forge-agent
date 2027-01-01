//! Scrolling the chat: the wheel's glide, the thin bar, and the row heights
//! both need.
//!
//! What made it jerky was three things at once. A notch jumped three lines in
//! one frame; every wheel event drew a whole frame of its own, so a fast spin
//! queued more frames than could be drawn and went on after the hand stopped;
//! and the terminal could show a frame half written. So a notch is now a
//! distance still to go, paid off over the next frames ([`Glide`]), and the
//! event loop reads all the wheel events that wait before it draws once.
//!
//! A terminal moves text by whole lines, never by pixels, so one line a frame
//! is as smooth as this can be.

use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use super::watch::Shape;

/// The time between two steps of a glide: about 60 a second.
pub(super) const STEP: Duration = Duration::from_millis(16);
/// How far one notch of the wheel goes.
const NOTCH: i32 = 3;
/// The most that can be outstanding, so that a long spin stops with the hand.
const MOST: i32 = 45;

/// How long after the last step the rows count as standing still. Between two
/// notches of one scroll they do not.
const REST: Duration = Duration::from_millis(120);

/// Lines still to scroll: positive is up.
#[derive(Debug, Default)]
pub(super) struct Glide {
    left: i32,
    last: Option<Instant>,
}

impl Glide {
    pub fn notch(&mut self, up: bool) {
        let add = if up { NOTCH } else { -NOTCH };
        // Turned round: what was left of the other way is not wanted.
        if self.left.signum() == -add.signum() {
            self.left = 0;
        }
        self.left = (self.left + add).clamp(-MOST, MOST);
    }

    pub fn stop(&mut self) {
        self.left = 0;
        self.last = None;
    }

    /// How long until the rows count as standing still, or `None` if they do.
    pub fn resting(&self, now: Instant) -> Option<Duration> {
        if self.left != 0 {
            return Some(REST);
        }
        let left = (self.last? + REST).saturating_duration_since(now);
        (left > Duration::ZERO).then_some(left)
    }

    /// How long until the next step, or `None` at rest.
    pub fn due(&self, now: Instant) -> Option<Duration> {
        (self.left != 0).then(|| match self.last {
            Some(last) => (last + STEP).saturating_duration_since(now),
            None => Duration::ZERO,
        })
    }

    /// The step to take now, as (up, lines). A third of what is left, so a fast
    /// spin moves fast and every glide ends one line at a time.
    pub fn step(&mut self, now: Instant) -> Option<(bool, usize)> {
        if self.due(now)? > Duration::ZERO {
            return None;
        }
        self.last = Some(now);
        let lines = (self.left.abs() + 2) / 3;
        let up = self.left > 0;
        self.left -= if up { lines } else { -lines };
        Some((up, lines as usize))
    }
}

/// How many screen lines each row takes. The bar needs the height of the whole
/// chat on every frame, and working one out means wrapping the row's text, so
/// each is kept until the row, the width or the settings change.
#[derive(Debug, Default)]
pub(super) struct Heights {
    made_for: (u16, Shape),
    rows: Vec<Option<usize>>,
}

impl Heights {
    pub fn get(&mut self, row: usize, width: u16, shape: Shape, measure: impl Fn() -> usize) -> usize {
        if self.made_for != (width, shape) {
            self.made_for = (width, shape);
            self.rows.clear();
        }
        if self.rows.len() <= row {
            self.rows.resize(row + 1, None);
        }
        *self.rows[row].get_or_insert_with(measure)
    }

    /// The row changed.
    pub fn forget(&mut self, row: usize) {
        if let Some(height) = self.rows.get_mut(row) {
            *height = None;
        }
    }
}

/// The bar as last drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Bar {
    /// The column it runs in.
    pub track: Rect,
    /// Where the thumb starts, from the top of the track, and how long it is.
    pub at: usize,
    pub len: usize,
    /// How many lines can be above the pane.
    hidden: usize,
}

impl Bar {
    /// For `total` lines of which `room` show, `above` being over the pane.
    /// `None` when everything shows, or there is no room for a bar.
    pub fn new(track: Rect, total: usize, room: usize, above: usize) -> Option<Self> {
        let height = track.height as usize;
        let hidden = total.checked_sub(room).filter(|hidden| *hidden > 0)?;
        if height < 3 || track.width == 0 {
            return None;
        }
        let len = (height * room / total).clamp(1, height - 1);
        let free = height - len;
        let above = above.min(hidden);
        // Rounded, but at an end only when the chat is.
        let at = match above {
            0 => 0,
            a if a == hidden => free,
            a => ((a * free + hidden / 2) / hidden).clamp(1.min(free - 1), free.saturating_sub(1).max(1)),
        };
        Some(Self { track, at, len, hidden })
    }

    /// Where in the thumb the button went down; its middle for a press beside
    /// it, which brings the thumb there.
    pub fn grab(&self, y: u16) -> usize {
        let y = y.saturating_sub(self.track.y) as usize;
        if (self.at..self.at + self.len).contains(&y) { y - self.at } else { self.len / 2 }
    }

    /// How many lines are above the pane with the thumb dragged to `y`.
    pub fn above(&self, y: u16, grab: usize) -> usize {
        let free = self.track.height as usize - self.len;
        let at = (y.saturating_sub(self.track.y) as usize).saturating_sub(grab).min(free);
        (at * self.hidden + free / 2) / free
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notch_is_three_steps_of_a_line_and_a_spin_moves_faster_then_settles() {
        let start = Instant::now();
        let run = |notches: usize| {
            let mut glide = Glide::default();
            (0..notches).for_each(|_| glide.notch(true));
            let mut steps = Vec::new();
            let mut now = start;
            while let Some((up, lines)) = glide.step(now) {
                assert!(up);
                steps.push(lines);
                assert_eq!(glide.step(now), None, "one a frame");
                now += STEP;
            }
            steps
        };
        assert_eq!(run(1), [1, 1, 1]);
        assert_eq!(run(4), [4, 3, 2, 1, 1, 1]);
        assert_eq!(run(500).iter().sum::<usize>(), MOST as usize);
    }

    #[test]
    fn turning_the_wheel_round_answers_at_once() {
        let mut glide = Glide::default();
        (0..5).for_each(|_| glide.notch(true));
        glide.notch(false);
        assert_eq!(glide.step(Instant::now()), Some((false, 1)));
    }

    #[test]
    fn the_thumb_is_at_an_end_only_when_the_chat_is_and_follows_the_mouse() {
        let track = Rect::new(9, 2, 1, 20);
        assert_eq!(Bar::new(track, 20, 20, 0), None, "all of it shows");
        let bar = |above| Bar::new(track, 400, 20, above).unwrap();
        assert_eq!((bar(0).at, bar(0).len), (0, 1));
        assert_eq!(bar(1).at, 1);
        assert_eq!(bar(379).at, 18);
        assert_eq!(bar(380).at, 19);
        // Dragged to the two ends, and beyond them.
        assert_eq!(bar(100).above(0, 0), 0);
        assert_eq!(bar(100).above(99, 0), 380);
        // Every size: inside the track, and a press on the thumb moves nothing far.
        for total in 2..90 {
            for room in 1..total {
                for above in 0..=total - room {
                    let Some(bar) = Bar::new(track, total, room, above) else { continue };
                    assert!(bar.len >= 1 && bar.at + bar.len <= 20, "{bar:?}");
                }
            }
        }
    }
}
