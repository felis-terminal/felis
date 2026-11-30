//! Property: driven the way the event loop drives them, the frame clocks
//! and a real renderer show the trail where the user expects it. A frame
//! with no painted cursor shows none, a settled trail and a cursor shown
//! again stay inside the cursor cell, and a painted jump draws a trail between the two cells
//! however long the window sat idle before it.

use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake as TaskWake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use felis_client_core::config::{CursorBlinkMode, ShaderAnimation};
use felis_client_core::cursor_blink::BlinkClock;
use felis_client_core::frame_clocks::FrameClocks;
use felis_client_core::shader_clock::ShaderClock;
use felis_client_core::shader_events::StageAnimations;
use felis_grid::Grid;
use felis_grid::image_layout::ImageLayout;
use felis_render_core::palette::ThemeConfig;
use felis_render_core::{ImageData, ImageSource};
use felis_render_wgpu::wgpu::TextureFormat;
use felis_render_wgpu::{
    FontSource, FrameInput, PostStageSource, RenderContext, Renderer, RendererConfig,
    TRAIL_SHADER_SOURCE, TextureTarget,
};
use felis_shaping::{Font, FontStack};
use felis_vt::Parser;
use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};

use crate::frame_wake::{self, Shown};

const SIZE: (u32, u32) = (240, 120);
const CURSOR: [u8; 4] = [0xFF, 0x00, 0xFF, 0xFF];
const BLINK_MS: u64 = 500;
/// Longer than the trail takes to settle.
const SETTLE: Duration = Duration::from_secs(2);

/// Row, column.
type Cell = (u16, u16);

struct NoImages;

impl ImageSource for NoImages {
    fn image_data(&self, _: felis_protocol::ImageId) -> Option<ImageData<'_>> {
        None
    }
}

struct Unpark(Thread);

impl TaskWake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        thread::park();
    }
}

fn context() -> &'static RenderContext {
    // A context holds glyph sheets, which are not `Send` on every
    // platform, so it cannot sit in a `static`.
    thread_local! {
        static CTX: &'static RenderContext = Box::leak(Box::new(
            block_on(RenderContext::headless(None)).expect("a GPU adapter"),
        ));
    }
    CTX.with(|ctx| *ctx)
}

#[derive(Debug, Clone)]
struct Facts {
    blink: CursorBlinkMode,
    rows: u16,
    cols: u16,
}

#[derive(Debug, Clone)]
enum Op {
    Move(u16, u16),
    Visible(bool),
    Focused(bool),
    Idle(u64),
}

struct Reference;

impl ReferenceStateMachine for Reference {
    type State = Facts;
    type Transition = Op;

    fn init_state() -> BoxedStrategy<Facts> {
        prop_oneof![Just(CursorBlinkMode::Never), Just(CursorBlinkMode::Always)]
            .prop_map(|blink| {
                let (rows, cols) = grid_size();
                Facts { blink, rows, cols }
            })
            .boxed()
    }

    fn transitions(f: &Facts) -> BoxedStrategy<Op> {
        prop_oneof![
            5 => (0..f.rows, 0..f.cols).prop_map(|(r, c)| Op::Move(r, c)),
            1 => any::<bool>().prop_map(Op::Visible),
            1 => any::<bool>().prop_map(Op::Focused),
            4 => prop_oneof![0u64..50, 50u64..1_000, Just(SETTLE.as_millis() as u64)]
                .prop_map(Op::Idle),
        ]
        .boxed()
    }

    fn apply(f: Facts, _: &Op) -> Facts {
        f
    }
}

fn renderer(origin: Instant) -> Renderer {
    let cfg = RendererConfig {
        theme: ThemeConfig {
            fg: Some("#ffffff".to_owned()),
            bg: Some("#000000".to_owned()),
            cursor: Some("#ff00ff".to_owned()),
            ..ThemeConfig::default()
        },
        post_stages: vec![PostStageSource {
            label: "trail".to_owned(),
            wgsl: TRAIL_SHADER_SOURCE.to_owned(),
            params: Vec::new(),
        }],
        clock_origin: Some(origin),
        ..RendererConfig::default()
    };
    Renderer::new(
        context(),
        &cfg,
        FontSource::Stack(FontStack::new(Arc::new(Font::load_test_font()))),
        TextureFormat::Rgba8UnormSrgb,
    )
    .expect("renderer")
}

fn grid_size() -> (u16, u16) {
    let m = renderer(Instant::now()).cell_metrics();
    (
        u16::try_from(SIZE.1 / m.height).expect("a small grid"),
        u16::try_from(SIZE.0 / m.width).expect("a small grid"),
    )
}

/// The client's loop around one window, with the window and the surface
/// replaced by a readback target and the clock by `now`.
struct Window {
    renderer: Renderer,
    clocks: FrameClocks,
    grid: Grid,
    parser: Parser,
    now: Instant,
    focused: bool,
    blink_visible: bool,
    deadline: Option<Instant>,
    /// The cell the last frame painted the cursor in, if it painted one.
    painted_at: Option<Cell>,
    /// A jump the last frame first showed: from, to, and when.
    jump: Option<(Cell, Cell, Instant)>,
    last_frame: Option<Instant>,
}

impl Window {
    fn new(f: &Facts) -> Self {
        let now = Instant::now();
        let mut window = Self {
            renderer: renderer(now),
            clocks: FrameClocks::new(
                BlinkClock::new(f.blink, BLINK_MS, now),
                ShaderClock::new(ShaderAnimation::Never, now),
                StageAnimations::new(Vec::new(), now),
                now,
            ),
            grid: Grid::new(f.rows, f.cols),
            parser: Parser::new(),
            now,
            focused: true,
            blink_visible: true,
            deadline: None,
            painted_at: None,
            jump: None,
            last_frame: None,
        };
        window.wake(true);
        window
    }

    /// One `about_to_wait`, and the frame it asks for.
    fn wake(&mut self, event: bool) {
        let wake = frame_wake::wake(
            &mut self.clocks,
            self.now,
            Shown {
                screen: self.grid.screen(),
                viewport: 0,
                focused: self.focused,
                reconnecting: false,
                size: SIZE,
            },
            Some(&mut self.renderer),
            None,
        );
        if let Some(visible) = wake.blink_visible {
            self.blink_visible = visible;
        }
        self.deadline = wake.deadline;
        assert!(
            self.deadline.is_none_or(|d| d > self.now),
            "a deadline at or before now spins the loop"
        );
        // An event redraws the grid it changed; a clock asks itself.
        if event || wake.redraw {
            let settled = wake.trail.is_some_and(|t| settled(&t));
            self.frame(settled);
        }
    }

    fn frame(&mut self, settled: bool) {
        let mut target = TextureTarget::new_readback(context(), SIZE.0, SIZE.1);
        let _ = self
            .renderer
            .render(
                &mut target,
                FrameInput {
                    screen: self.grid.screen(),
                    dirty_images: &[],
                    images: &NoImages,
                    layout: &ImageLayout::new(),
                    viewport: 0,
                    viewport_max: 0,
                    now: self.now,
                },
            )
            .expect("a texture target has no surface to lose");
        self.grid.damage_mut().clear();
        let mut pixels = Vec::new();
        target.read_frame(&mut pixels).expect("readback");

        let cursor = self.grid.screen().cursor();
        let cell = (cursor.row, cursor.col);
        let painted = cursor.visible && self.focused && self.blink_visible;
        let rect = self.cell_px(cell);
        let (texels, _) = pixels.as_chunks::<4>();
        let colored = |inside: &dyn Fn(u32, u32) -> bool| {
            texels.iter().enumerate().any(|(i, t)| {
                let i = u32::try_from(i).expect("a small frame");
                *t == CURSOR && inside(i % SIZE.0, i / SIZE.0)
            })
        };
        if !painted {
            assert!(
                !colored(&|_, _| true),
                "no cursor painted, yet cursor-colored pixels"
            );
        } else if settled || self.painted_at.is_none() {
            assert!(
                !colored(&|x, y| outside(&[rect], x, y)),
                "a settled or reappearing cursor drew a trail"
            );
        }
        // The frame that first shows a jump starts the trail on the cell
        // the cursor left; the frames after it stretch it toward the new
        // one.
        let jump = self.jump.take();
        // Jumps away and back within one instant leave the trail where it
        // stood, which may be the cell the cursor lands on.
        let later = self.last_frame.is_none_or(|at| at < self.now);
        if let (true, Some(from), true) = (painted, self.painted_at, later)
            && cells_apart(from, cell) >= 3
        {
            assert!(
                colored(&|x, y| outside(&[rect], x, y)),
                "the first frame after a jump from {from:?} to {cell:?} drew no trail"
            );
            self.jump = Some((from, cell, self.now));
        } else if let Some((from, to, at)) = jump
            && painted
            && to == cell
            && !settled
        {
            if self.now == at {
                // A frame at the same instant has eased nothing yet.
                self.jump = jump;
                self.painted_at = Some(cell);
                self.last_frame = Some(self.now);
                return;
            }
            let from_rect = self.cell_px(from);
            assert!(
                colored(&|x, y| outside(&[rect, from_rect], x, y)),
                "the frame after a jump from {from:?} to {to:?} shows no trail between them"
            );
        }
        self.painted_at = painted.then_some(cell);
        self.last_frame = Some(self.now);
    }

    fn cell_px(&self, (row, col): Cell) -> [u32; 4] {
        let m = self.renderer.cell_metrics();
        [
            u32::from(col) * m.width,
            u32::from(row) * m.height,
            m.width,
            m.height,
        ]
    }

    fn idle(&mut self, d: Duration) {
        let end = self.now + d;
        while let Some(at) = self.deadline.filter(|&at| at <= end) {
            self.now = at;
            self.wake(false);
        }
        self.now = end;
    }
}

/// Off every rectangle by more than a pixel, so antialiased edges count
/// as inside.
fn outside(rects: &[[u32; 4]], x: u32, y: u32) -> bool {
    rects
        .iter()
        .all(|r| x + 1 < r[0] || x > r[0] + r[2] || y + 1 < r[1] || y > r[1] + r[3])
}

fn cells_apart(a: Cell, b: Cell) -> u16 {
    a.0.abs_diff(b.0).max(a.1.abs_diff(b.1))
}

fn settled(trail: &felis_client_core::cursor_trail::TrailGeometry) -> bool {
    let [left, top, width, height] = trail.cursor_rect;
    let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
    let xs = [left, left + width, left + width, left];
    let ys = [top, top, top + height, top + height];
    (0..4).all(|corner| {
        (0..4).any(|edge| {
            near(trail.corners_x[corner], xs[edge]) && near(trail.corners_y[corner], ys[edge])
        })
    })
}

struct TrailUnderTest;

impl StateMachineTest for TrailUnderTest {
    type SystemUnderTest = Window;
    type Reference = Reference;

    fn init_test(f: &Facts) -> Window {
        Window::new(f)
    }

    fn apply(mut w: Window, _: &Facts, op: Op) -> Window {
        match op {
            Op::Move(row, col) => {
                let cup = format!("\x1b[{};{}H", row + 1, col + 1);
                w.parser.advance(&mut w.grid, cup.as_bytes());
            }
            Op::Visible(on) => {
                w.parser
                    .advance(&mut w.grid, if on { b"\x1b[?25h" } else { b"\x1b[?25l" });
            }
            Op::Focused(on) => {
                // As the client's focus handler does, the renderer hears
                // of the edge too: it gates the cursor and the trail on it.
                w.focused = on;
                w.renderer.set_window_focused(on, w.now);
                if on {
                    w.clocks.blink.reset(w.now);
                }
            }
            Op::Idle(ms) => {
                w.idle(Duration::from_millis(ms));
                return w;
            }
        }
        w.wake(true);
        w
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn the_trail_shows_where_the_clocks_put_it(sequential 1..30 => TrailUnderTest);
}

/// #434's sequence, so every run checks it: a settled cursor, a long
/// idle, then a program jumping the cursor with no keypress before it.
#[test]
#[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
fn a_jump_after_an_idle_window_draws_a_trail() {
    let (rows, cols) = grid_size();
    let f = Facts {
        blink: CursorBlinkMode::Never,
        rows,
        cols,
    };
    let mut w = Window::new(&f);
    w = TrailUnderTest::apply(w, &f, Op::Idle(5_000));
    w = TrailUnderTest::apply(w, &f, Op::Move(rows - 1, cols - 1));
    assert!(w.jump.is_some(), "the jump was painted");
    drop(TrailUnderTest::apply(w, &f, Op::Idle(20)));
}
