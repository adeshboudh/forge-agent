//! Messages typed to a session that is already running (docs/notes/steering.md).
//!
//! A queue, not a channel: the loop looks at it at fixed points, so nothing
//! has to wake it up. The control socket pushes, the loop drains, and neither
//! knows about the other, which keeps the runtime free of any socket code.
//!
//! NAIVE: unbounded, and in memory only. A crash loses what was queued, as in
//! pi; the viewer keeps its draft until a send succeeds. The socket is
//! owner-only and takes one request of at most 64 KiB, so a flood needs the
//! owner's own account.

use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct Inbox(Arc<Mutex<Vec<String>>>);

impl Inbox {
    /// Blank text is dropped: it would cost the model a turn for nothing.
    pub fn push(&self, text: String) {
        if !text.trim().is_empty() {
            self.0.lock().unwrap().push(text);
        }
    }

    /// Everything queued, in the order it was sent.
    pub fn drain(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }

    /// Cancelling drops what was queued: it was typed for a run that is gone.
    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}
