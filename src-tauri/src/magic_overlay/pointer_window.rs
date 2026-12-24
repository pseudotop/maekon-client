//! How long the click highlight keeps the overlay window.

use std::time::{Duration, Instant};

/// Creating the WebView costs about a second of CPU time, so the window outlives a single
/// click. It is transparent and click-through while nothing is drawn on it.
const LINGER: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub(super) struct PointerWindow {
    needed_until: Option<Instant>,
}

impl PointerWindow {
    /// Keeps the window for `LINGER` from `now`. Returns whether a removal was already pending;
    /// that one then waits for the new time.
    pub(super) fn extend(&mut self, now: Instant) -> bool {
        self.needed_until.replace(now + LINGER).is_some()
    }

    pub(super) fn is_needed(&self) -> bool {
        self.needed_until.is_some()
    }

    /// Gives the window up when its time is over. Otherwise returns when to ask again.
    pub(super) fn release(&mut self, now: Instant) -> Option<Instant> {
        self.needed_until = self.needed_until.filter(|until| now < *until);
        self.needed_until
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_share_one_window_until_no_click_came_for_a_while() {
        let start = Instant::now();
        let at = |second| start + Duration::from_secs(second);
        let mut window = PointerWindow::default();
        assert!(!window.is_needed());

        // The first click schedules the removal, later ones only move it.
        assert!(!window.extend(at(0)));
        assert!(window.extend(at(1)));
        assert!(window.extend(at(50)));

        assert_eq!(window.release(at(60)), Some(at(110)));
        assert!(window.is_needed());
        assert_eq!(window.release(at(110)), None);
        assert!(!window.is_needed());

        assert!(!window.extend(at(200)), "a later click starts over");
    }
}
