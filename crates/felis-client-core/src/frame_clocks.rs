//! The clocks a window's event loop wakes for, ticked together.
//!
//! The loop wakes only on an external event or at the deadline
//! [`FrameClocks::wake`] returns, so every clock here must read its own
//! state at the wake it is given and never assume an earlier one ran.

use std::time::Instant;

use felis_grid::ScreenBuffer;

use crate::cursor_blink::BlinkClock;
use crate::cursor_trail::{TrailClock, TrailGeometry, TrailMetrics};
use crate::pull::{PresentRetry, RedrawTurn};
use crate::shader_clock::ShaderClock;
use crate::shader_events::StageAnimations;

#[derive(Debug)]
pub struct FrameClocks {
    pub blink: BlinkClock,
    pub shader: ShaderClock,
    pub stages: StageAnimations,
    /// Owned by the window, not the connection: a reconnect leaves the
    /// surface as unpresentable as it was.
    pub present: PresentRetry,
    trail: TrailClock,
}

/// The cursor as the grid has it at this wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorFacts {
    /// DECTCEM.
    pub visible: bool,
    /// On the live viewport and inside the grid.
    pub on_screen: bool,
    /// The program asked for a blinking cursor (`DECSCUSR`).
    pub program_blink: bool,
}

impl CursorFacts {
    /// `viewport` is the rows `screen` is scrolled back.
    #[must_use]
    pub const fn of(screen: &ScreenBuffer, viewport: u32) -> Self {
        let cursor = screen.cursor();
        Self {
            visible: cursor.visible,
            on_screen: viewport == 0 && cursor.row < screen.rows() && cursor.col < screen.cols(),
            program_blink: screen.cursor_blink(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WakeInput {
    pub now: Instant,
    pub focused: bool,
    pub reconnecting: bool,
    pub cursor: CursorFacts,
    /// `Some` while a post-process chain is loaded.
    pub post: Option<TrailMetrics>,
    /// The deadline of a clock outside this struct.
    pub other_deadline: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wake {
    /// `Some` when the blink phase changed at this wake.
    pub blink_visible: Option<bool>,
    /// `Some` while a post-process chain is loaded.
    pub trail: Option<TrailGeometry>,
    /// A clock owes a repaint.
    pub redraw: bool,
    pub turn: RedrawTurn,
    pub deadline: Option<Instant>,
}

impl FrameClocks {
    #[must_use]
    pub fn new(
        blink: BlinkClock,
        shader: ShaderClock,
        stages: StageAnimations,
        now: Instant,
    ) -> Self {
        Self {
            blink,
            shader,
            stages,
            present: PresentRetry::default(),
            trail: TrailClock::new(now),
        }
    }

    /// `cursor_rect_uv` is called only when a chain is loaded and the
    /// cursor is painted: the rectangle of a hidden cursor would seed the
    /// trail at a place nothing drew.
    pub fn wake(&mut self, input: &WakeInput, cursor_rect_uv: impl FnOnce() -> [f32; 4]) -> Wake {
        let WakeInput {
            now,
            focused,
            reconnecting,
            cursor,
            post,
            other_deadline,
        } = *input;
        // A blinking caret on a disconnected window reads as a live shell
        // waiting for input.
        let caret_shown = cursor.visible && !reconnecting && focused && cursor.on_screen;
        let blink_changed = self.blink.tick(now, caret_shown, cursor.program_blink);
        let mut redraw = blink_changed;

        let (trail, trail_deadline) = if let Some(metrics) = post {
            let target = cursor_painted(cursor, focused, self.blink.visible()).then(cursor_rect_uv);
            redraw |= self.trail.update(now, target, metrics);
            (Some(self.trail.geometry(now)), self.trail.next_deadline())
        } else {
            self.trail.forget();
            (None, None)
        };

        let shader_active = focused && post.is_some();
        redraw |= self.shader.tick(now, shader_active);
        redraw |= self.stages.tick(now);

        let turn = self.present.turn(now);
        // While stalled the other clocks' redraws are held, so waking for
        // them would only spin the loop.
        let deadline = if self.present.stalled() {
            self.present.next_deadline()
        } else {
            [
                self.blink.next_deadline(caret_shown, cursor.program_blink),
                trail_deadline,
                self.shader.next_deadline(shader_active),
                self.stages.next_deadline(),
                other_deadline,
            ]
            .into_iter()
            .flatten()
            .min()
        };
        Wake {
            blink_visible: blink_changed.then(|| self.blink.visible()),
            trail,
            redraw,
            turn,
            deadline,
        }
    }
}

/// Whether the cell pass paints the cursor this frame, which is when the
/// trail follows it.
#[must_use]
pub const fn cursor_painted(cursor: CursorFacts, focused: bool, blink_visible: bool) -> bool {
    cursor.visible && focused && blink_visible && cursor.on_screen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scrolled_back_screen_has_no_cursor_on_it() {
        let screen = ScreenBuffer::with_scrollback(2, 4, 0);
        assert!(CursorFacts::of(&screen, 0).on_screen);
        assert!(!CursorFacts::of(&screen, 1).on_screen);
    }
}
