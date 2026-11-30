//! Client-side cursor-blink clock.
//!
//! The daemon forwards the blink flag from `DECSCUSR`; animation is client-side.
//! [`BlinkClock::next_deadline`] returns `None` when steady so idle windows
//! burn no CPU.

use std::time::{Duration, Instant};

use crate::config::CursorBlinkMode;

/// A `blink_interval_ms = 0` would otherwise wake the event loop as fast
/// as it can spin.
const MIN_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug)]
pub struct BlinkClock {
    mode: CursorBlinkMode,
    /// Half-period.
    interval: Duration,
    on: bool,
    since: Instant,
    /// Whether the last tick found blinking wanted.
    blinking: bool,
}

impl BlinkClock {
    pub fn new(mode: CursorBlinkMode, interval_ms: u64, now: Instant) -> Self {
        Self {
            mode,
            interval: Duration::from_millis(interval_ms).max(MIN_INTERVAL),
            on: true,
            since: now,
            blinking: false,
        }
    }

    pub fn reconfigure(&mut self, mode: CursorBlinkMode, interval_ms: u64, now: Instant) {
        *self = Self::new(mode, interval_ms, now);
    }

    /// `shown`: the caret is on screen for a user to see. A hidden caret
    /// blinks in no mode, or an idle window would wake for nothing.
    const fn active(&self, shown: bool, program_wants_blink: bool) -> bool {
        shown
            && match self.mode {
                CursorBlinkMode::Never => false,
                CursorBlinkMode::Always => true,
                CursorBlinkMode::Program => program_wants_blink,
            }
    }

    /// Called on cursor movement and input: xterm / kitty restart the
    /// blink rather than leaving the caret mid-"off" where you just typed.
    pub const fn reset(&mut self, now: Instant) {
        self.on = true;
        self.since = now;
    }

    /// `true` when the visible phase changed and a repaint is owed.
    pub fn tick(&mut self, now: Instant, shown: bool, program_wants_blink: bool) -> bool {
        let blinking = self.active(shown, program_wants_blink);
        let was_blinking = std::mem::replace(&mut self.blinking, blinking);
        if !self.blinking {
            if self.on {
                return false;
            }
            self.reset(now);
            return true;
        }
        // Inactive, the caret sat solid-on with `since` left wherever it
        // was, so the phase restarts here rather than turning off at once.
        if !was_blinking {
            self.since = now;
            return false;
        }
        if now.duration_since(self.since) < self.interval {
            return false;
        }
        self.on = !self.on;
        self.since = now;
        true
    }

    pub const fn visible(&self) -> bool {
        self.on
    }

    /// `None` when steady, so the loop parks on `ControlFlow::Wait`.
    pub fn next_deadline(&self, shown: bool, program_wants_blink: bool) -> Option<Instant> {
        self.active(shown, program_wants_blink)
            .then(|| self.since + self.interval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(mode: CursorBlinkMode) -> (BlinkClock, Instant) {
        let now = Instant::now();
        (BlinkClock::new(mode, 500, now), now)
    }

    #[test]
    fn never_mode_stays_solid_on_with_no_wakeup() {
        let (mut c, t0) = clock(CursorBlinkMode::Never);
        assert!(!c.tick(t0 + Duration::from_secs(10), true, true));
        assert!(c.visible());
        assert!(c.next_deadline(true, true).is_none(), "steady ⇒ no timer");
    }

    #[test]
    fn always_mode_toggles_each_interval_even_for_steady_request() {
        let (mut c, t0) = clock(CursorBlinkMode::Always);
        assert!(!c.tick(t0, true, false));
        assert!(
            !c.tick(t0 + Duration::from_millis(499), true, false),
            "before period"
        );
        assert!(
            c.tick(t0 + Duration::from_millis(500), true, false),
            "first toggle"
        );
        assert!(!c.visible(), "now in the off phase");
        assert!(
            c.next_deadline(true, false).is_some(),
            "blink ⇒ timer armed"
        );
    }

    #[test]
    fn program_mode_follows_the_decscusr_request() {
        let (mut c, t0) = clock(CursorBlinkMode::Program);
        assert!(!c.tick(t0 + Duration::from_secs(5), true, false));
        assert!(c.visible());
        assert!(c.next_deadline(true, false).is_none());
        let asked = t0 + Duration::from_secs(5);
        assert!(
            !c.tick(asked, true, true),
            "a blink starts with a full on phase"
        );
        assert!(c.visible());
        assert_eq!(
            c.next_deadline(true, true),
            Some(asked + Duration::from_millis(500))
        );
        assert!(c.tick(asked + Duration::from_millis(500), true, true));
        assert!(!c.visible());
    }

    #[test]
    fn a_first_tick_after_a_delay_starts_with_a_full_on_phase() {
        let (mut c, t0) = clock(CursorBlinkMode::Always);
        let first = t0 + Duration::from_secs(5);
        assert!(!c.tick(first, true, false));
        assert!(c.visible());
        assert_eq!(
            c.next_deadline(true, false),
            Some(first + Duration::from_millis(500))
        );
    }

    #[test]
    fn reset_restores_solid_on_after_input() {
        let (mut c, t0) = clock(CursorBlinkMode::Always);
        assert!(!c.tick(t0, true, true));
        assert!(c.tick(t0 + Duration::from_millis(500), true, true));
        assert!(!c.visible(), "off phase");
        c.reset(t0 + Duration::from_millis(600));
        assert!(c.visible());
        assert!(
            !c.tick(t0 + Duration::from_secs(1), true, true),
            "reset re-armed the period"
        );
        assert!(c.tick(t0 + Duration::from_millis(1100), true, true));
    }

    #[test]
    fn switching_off_mid_off_phase_snaps_back_on() {
        let (mut c, t0) = clock(CursorBlinkMode::Program);
        assert!(!c.tick(t0, true, true));
        assert!(
            c.tick(t0 + Duration::from_millis(500), true, true),
            "toggle to off"
        );
        assert!(!c.visible());
        assert!(c.tick(t0 + Duration::from_millis(600), true, false));
        assert!(c.visible());
    }

    #[test]
    fn reconfigure_adopts_the_new_mode_and_restarts_the_phase() {
        let (mut c, t0) = clock(CursorBlinkMode::Always);
        assert!(!c.tick(t0, true, true));
        assert!(
            c.tick(t0 + Duration::from_millis(500), true, true),
            "off phase"
        );
        assert!(!c.visible());

        let reload = t0 + Duration::from_millis(700);
        c.reconfigure(CursorBlinkMode::Never, 500, reload);
        assert!(c.visible(), "reconfigure restarts solid-on");
        assert!(
            c.next_deadline(true, true).is_none(),
            "the new `never` mode governs, even with the program asking to blink",
        );
        assert!(!c.tick(reload + Duration::from_secs(10), true, true));
    }

    #[test]
    fn zero_interval_is_floored_not_busy_looping() {
        let now = Instant::now();
        let mut c = BlinkClock::new(CursorBlinkMode::Always, 0, now);
        assert!(!c.tick(now, true, true));
        assert!(!c.tick(now + Duration::from_millis(10), true, true));
        assert!(c.tick(now + MIN_INTERVAL, true, true));
    }
}
