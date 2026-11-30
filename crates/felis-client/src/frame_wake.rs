//! What one wake of the event loop asks of the frame clocks and hands to
//! the renderer, apart from the window and the surface.

use std::time::Instant;

use felis_client_core::cursor_trail::TrailMetrics;
use felis_client_core::frame_clocks::{CursorFacts, FrameClocks, Wake, WakeInput};
use felis_client_core::grid::ScreenBuffer;
use felis_render_wgpu::{Renderer, TrailState};

/// The screen as the window shows it at this wake.
#[derive(Clone, Copy)]
pub(crate) struct Shown<'a> {
    pub(crate) screen: &'a ScreenBuffer,
    pub(crate) viewport: u32,
    pub(crate) focused: bool,
    pub(crate) reconnecting: bool,
    /// The size of the surface the next frame draws into.
    pub(crate) size: (u32, u32),
}

/// Wakes the clocks and pushes the blink phase and the trail into
/// `renderer`, which is `None` before the window has one.
pub(crate) fn wake(
    clocks: &mut FrameClocks,
    now: Instant,
    shown: Shown<'_>,
    renderer: Option<&mut Renderer>,
    other_deadline: Option<Instant>,
) -> Wake {
    let Shown {
        screen,
        viewport,
        focused,
        reconnecting,
        size,
    } = shown;
    let cursor = screen.cursor();
    let on_screen = viewport == 0 && cursor.row < screen.rows() && cursor.col < screen.cols();
    // With no shader the trail clock would arm wake-ups for an animation
    // no pass draws.
    let post = renderer
        .as_deref()
        .filter(|renderer| renderer.has_post_shader())
        .map(|renderer| {
            let metrics = renderer.cell_metrics();
            TrailMetrics {
                viewport_px: [size.0 as f32, size.1 as f32],
                cell_px: [metrics.width as f32, metrics.height as f32],
            }
        });
    let input = WakeInput {
        now,
        focused,
        reconnecting,
        cursor: CursorFacts {
            visible: cursor.visible,
            on_screen,
            program_blink: screen.cursor_blink(),
        },
        post,
        other_deadline,
    };
    let Some(renderer) = renderer else {
        return clocks.wake(&input, || [0.0; 4]);
    };
    let wake = clocks.wake(&input, || {
        renderer.cursor_rect_uv(screen, cursor.row, cursor.col, size)
    });
    if let Some(visible) = wake.blink_visible {
        renderer.set_cursor_blink_visible(visible);
    }
    if let Some(trail) = wake.trail {
        renderer.set_trail_state(TrailState {
            cursor_rect: trail.cursor_rect,
            prev_cursor_rect: trail.prev_cursor_rect,
            corners_x: trail.corners_x,
            corners_y: trail.corners_y,
            seconds_since_change: trail.seconds_since_change,
        });
    }
    wake
}
