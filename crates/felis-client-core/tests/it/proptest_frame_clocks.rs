//! Property: under any sequence of cursor, focus, shader and present
//! events with idle gaps between them, the frame clocks keep the event
//! loop's contract when they are woken the way the loop wakes them: at
//! each event, and otherwise only at the deadline they last returned.

use std::time::{Duration, Instant};

use felis_client_core::config::{CursorBlinkMode, ShaderAnimation, ShaderEvent, StageAnimation};
use felis_client_core::cursor_blink::BlinkClock;
use felis_client_core::cursor_trail::{TrailGeometry, TrailMetrics};
use felis_client_core::frame_clocks::{CursorFacts, FrameClocks, Wake, WakeInput, cursor_painted};
use felis_client_core::pull::RedrawTurn;
use felis_client_core::redraw::RedrawScheduler;
use felis_client_core::shader_clock::ShaderClock;
use felis_client_core::shader_events::StageAnimations;
use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};

const ROWS: u16 = 24;
const COLS: u16 = 80;
const CELL_PX: [f32; 2] = [10.0, 20.0];
const VIEWPORT_PX: [f32; 2] = [800.0, 480.0];
const REFRESH: Duration = Duration::from_millis(16);
const BLINK_MS: u64 = 500;
const BELL_RUN_MS: u32 = 300;
/// Longer than a bell run, and than the trail takes to settle.
const SETTLE: Duration = Duration::from_secs(3);

// Independent inputs the model varies one at a time, not states of one machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
struct Facts {
    blink: CursorBlinkMode,
    animate: ShaderAnimation,
    row: u16,
    col: u16,
    visible: bool,
    on_screen: bool,
    program_blink: bool,
    focused: bool,
    reconnecting: bool,
    post: bool,
    present_fails: bool,
}

impl Facts {
    const fn cursor(&self) -> CursorFacts {
        CursorFacts {
            visible: self.visible,
            on_screen: self.on_screen,
            program_blink: self.program_blink,
        }
    }

    /// The caret is on screen for a user to see blink.
    const fn caret_shown(&self) -> bool {
        self.visible && !self.reconnecting && self.focused && self.on_screen
    }

    const fn blinks(&self) -> bool {
        self.caret_shown()
            && match self.blink {
                CursorBlinkMode::Never => false,
                CursorBlinkMode::Always => true,
                CursorBlinkMode::Program => self.program_blink,
            }
    }

    fn animates(&self) -> bool {
        self.animate == ShaderAnimation::Focused && self.post && self.focused
    }

    const fn apply(&mut self, op: &Op) {
        match *op {
            Op::Move { row, col } => (self.row, self.col) = (row, col),
            Op::Visible(on) => self.visible = on,
            Op::OnScreen(on) => self.on_screen = on,
            Op::Focused(on) => self.focused = on,
            Op::Reconnecting(on) => self.reconnecting = on,
            Op::ProgramBlink(on) => self.program_blink = on,
            Op::Post(on) => self.post = on,
            Op::PresentFails(on) => self.present_fails = on,
            Op::Bell | Op::Idle(_) => {}
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Move { row: u16, col: u16 },
    Visible(bool),
    OnScreen(bool),
    Focused(bool),
    Reconnecting(bool),
    ProgramBlink(bool),
    Post(bool),
    Bell,
    PresentFails(bool),
    Idle(u64),
}

struct Reference;

impl ReferenceStateMachine for Reference {
    type State = Facts;
    type Transition = Op;

    fn init_state() -> BoxedStrategy<Facts> {
        (
            prop_oneof![
                Just(CursorBlinkMode::Never),
                Just(CursorBlinkMode::Always),
                Just(CursorBlinkMode::Program),
            ],
            prop_oneof![Just(ShaderAnimation::Never), Just(ShaderAnimation::Focused)],
            any::<bool>(),
        )
            .prop_map(|(blink, animate, post)| Facts {
                blink,
                animate,
                row: 0,
                col: 0,
                visible: true,
                on_screen: true,
                program_blink: false,
                focused: true,
                reconnecting: false,
                post,
                present_fails: false,
            })
            .boxed()
    }

    fn transitions(_: &Facts) -> BoxedStrategy<Op> {
        prop_oneof![
            6 => (0..ROWS, 0..COLS).prop_map(|(row, col)| Op::Move { row, col }),
            2 => any::<bool>().prop_map(Op::Visible),
            1 => any::<bool>().prop_map(Op::OnScreen),
            2 => any::<bool>().prop_map(Op::Focused),
            1 => any::<bool>().prop_map(Op::Reconnecting),
            1 => any::<bool>().prop_map(Op::ProgramBlink),
            1 => any::<bool>().prop_map(Op::Post),
            2 => Just(Op::Bell),
            1 => any::<bool>().prop_map(Op::PresentFails),
            6 => prop_oneof![0u64..50, 50u64..1_000, Just(SETTLE.as_millis() as u64)]
                .prop_map(Op::Idle),
        ]
        .boxed()
    }

    fn apply(mut state: Facts, op: &Op) -> Facts {
        state.apply(op);
        state
    }
}

fn cell_rect(row: u16, col: u16) -> [f32; 4] {
    [
        f32::from(col) * CELL_PX[0] / VIEWPORT_PX[0],
        f32::from(row) * CELL_PX[1] / VIEWPORT_PX[1],
        CELL_PX[0] / VIEWPORT_PX[0],
        CELL_PX[1] / VIEWPORT_PX[1],
    ]
}

/// Whether some corner sits at least half a pixel off `rect`'s: the
/// trail draws something.
fn trail_drawn(trail: &TrailGeometry, rect: [f32; 4]) -> bool {
    let [left, top, width, height] = rect;
    let xs = [left + width, left + width, left, left];
    let ys = [top, top + height, top + height, top];
    (0..4).any(|i| {
        (trail.corners_x[i] - xs[i]).abs() * VIEWPORT_PX[0] >= 0.5
            || (trail.corners_y[i] - ys[i]).abs() * VIEWPORT_PX[1] >= 0.5
    })
}

/// The farthest any corner of `trail` sits from the same corner of
/// `rect`, in cells along either axis.
fn cells_apart(trail: &TrailGeometry, rect: [f32; 4]) -> f32 {
    let [left, top, width, height] = rect;
    let xs = [left + width, left + width, left, left];
    let ys = [top, top + height, top + height, top];
    (0..4)
        .map(|i| {
            let dx = (trail.corners_x[i] - xs[i]).abs() * VIEWPORT_PX[0] / CELL_PX[0];
            let dy = (trail.corners_y[i] - ys[i]).abs() * VIEWPORT_PX[1] / CELL_PX[1];
            dx.max(dy)
        })
        .fold(0.0, f32::max)
}

/// The event loop around the clocks: what felis-client does at each
/// `about_to_wait` and at the redraw a flush asks for.
struct Loop {
    clocks: FrameClocks,
    redraw: RedrawScheduler,
    facts: Facts,
    now: Instant,
    deadline: Option<Instant>,
    /// What the renderer was last told.
    blink_visible: bool,
    /// The trail at the last wake that painted the cursor, while
    /// presenting: a stalled window skips frames, so its trail may snap.
    trail_seen: Option<TrailGeometry>,
    /// The last wake painted the cursor with a chain loaded.
    painted_before: bool,
    /// Since when the caret has shown solid, while it blinks.
    on_since: Option<Instant>,
}

impl Loop {
    fn new(facts: &Facts) -> Self {
        let now = Instant::now();
        let stages = StageAnimations::new(
            vec![Some(StageAnimation {
                on: vec![ShaderEvent::Bell],
                duration_ms: BELL_RUN_MS,
            })],
            now,
        );
        let mut this = Self {
            clocks: FrameClocks::new(
                BlinkClock::new(facts.blink, BLINK_MS, now),
                ShaderClock::new(facts.animate, now),
                stages,
                now,
            ),
            redraw: RedrawScheduler::new(),
            facts: facts.clone(),
            now,
            deadline: None,
            blink_visible: true,
            trail_seen: None,
            painted_before: false,
            on_since: None,
        };
        this.wake();
        this
    }

    fn wake(&mut self) -> Wake {
        let facts = &self.facts;
        let input = WakeInput {
            now: self.now,
            focused: facts.focused,
            reconnecting: facts.reconnecting,
            cursor: facts.cursor(),
            post: facts.post.then_some(TrailMetrics {
                viewport_px: VIEWPORT_PX,
                cell_px: CELL_PX,
            }),
            other_deadline: None,
        };
        let stalled = self.clocks.present.stalled();
        let (row, col) = (facts.row, facts.col);
        let wake = self.clocks.wake(&input, || cell_rect(row, col));
        if let Some(visible) = wake.blink_visible {
            self.blink_visible = visible;
        }
        self.check_blink(&wake);

        if let Some(deadline) = wake.deadline {
            assert!(
                deadline > self.now,
                "a deadline at or before now spins the loop"
            );
        }
        assert_eq!(
            wake.trail.is_some(),
            self.facts.post,
            "trail geometry only with a chain"
        );
        if stalled {
            assert_ne!(
                wake.turn,
                RedrawTurn::Free,
                "a stalled present holds or retries"
            );
        }
        if self.clocks.present.stalled() {
            assert_eq!(
                wake.deadline,
                self.clocks.present.next_deadline(),
                "stalled: only the retry wakes"
            );
        }
        self.check_trail(&wake);

        if wake.redraw || wake.turn == RedrawTurn::Retry {
            self.redraw.request();
        }
        if wake.turn != RedrawTurn::Hold && self.redraw.flush() {
            if self.facts.present_fails {
                self.clocks.present.unpresented(self.now, REFRESH);
            } else {
                self.redraw.painted();
                self.clocks.present.presented();
            }
        }
        self.deadline = wake.deadline;
        wake
    }

    /// A blinking caret's on phase lasts a whole interval, however long
    /// the blink was off before it started.
    fn check_blink(&mut self, wake: &Wake) {
        if !self.facts.blinks() {
            self.on_since = None;
            return;
        }
        match wake.blink_visible {
            Some(false) => {
                let since = self.on_since.take().unwrap_or(self.now);
                assert!(
                    self.now - since >= Duration::from_millis(BLINK_MS),
                    "the caret turned off {:?} into its on phase",
                    self.now - since,
                );
            }
            Some(true) => self.on_since = Some(self.now),
            None if self.blink_visible => {
                self.on_since.get_or_insert(self.now);
            }
            None => {}
        }
    }

    fn check_trail(&mut self, wake: &Wake) {
        let facts = &self.facts;
        let painted =
            facts.post && cursor_painted(facts.cursor(), facts.focused, self.blink_visible);
        let painted_before = std::mem::replace(&mut self.painted_before, painted);
        let first_sighting = painted && !painted_before;
        if !painted || self.clocks.present.stalled() {
            self.trail_seen = None;
            return;
        }
        let trail = wake.trail.expect("a chain is loaded");
        let here = cell_rect(facts.row, facts.col);
        if first_sighting {
            assert!(
                !trail_drawn(&trail, here),
                "a cursor first painted at {:?} draws no trail from where it was before",
                (facts.row, facts.col),
            );
        } else if let Some(before) = self.trail_seen {
            // Two cells is the start threshold itself, where float rounding
            // decides; three is past it.
            let apart = cells_apart(&before, here);
            assert!(
                apart < 3.0 || trail_drawn(&trail, here),
                "a jump to {:?}, {apart} cells from the trail's last corners, draws a trail",
                (facts.row, facts.col),
            );
        }
        self.trail_seen = Some(trail);
    }

    fn idle(&mut self, duration: Duration) {
        let end = self.now + duration;
        let mut wakes = 0u128;
        while let Some(deadline) = self.deadline.filter(|&at| at <= end) {
            self.now = deadline;
            self.wake();
            wakes += 1;
        }
        // A 16 ms frame clock per running clock, plus the blink and the
        // retry's own cadence.
        let bound = 4 * duration.as_millis() / REFRESH.as_millis() + 16;
        assert!(wakes <= bound, "{wakes} wakes in {duration:?}");
        self.now = end;
        if duration >= SETTLE {
            let busy =
                self.facts.blinks() || self.facts.animates() || self.clocks.present.stalled();
            if !busy {
                assert_eq!(
                    self.deadline, None,
                    "idle after every animation ended: {:?}",
                    self.facts
                );
            }
        }
    }

    fn event(&mut self, op: &Op) {
        let was_focused = self.facts.focused;
        self.facts.apply(op);
        match *op {
            Op::Focused(true) if !was_focused => {
                self.clocks.blink.reset(self.now);
                self.blink_visible = true;
                self.on_since = None;
            }
            Op::Bell => {
                for start in self.clocks.stages.fire(&ShaderEvent::Bell, self.now) {
                    // The renderer drew no stage it did not load.
                    if !self.facts.post {
                        self.clocks.stages.cancel(start.stage);
                    }
                }
                self.redraw.request();
            }
            _ => {}
        }
        self.wake();
    }
}

struct FrameClocksUnderTest;

impl StateMachineTest for FrameClocksUnderTest {
    type SystemUnderTest = Loop;
    type Reference = Reference;

    fn init_test(facts: &Facts) -> Loop {
        Loop::new(facts)
    }

    fn apply(mut sut: Loop, _: &Facts, op: Op) -> Loop {
        match op {
            Op::Idle(ms) => sut.idle(Duration::from_millis(ms)),
            ref other => sut.event(other),
        }
        sut
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn frame_clocks_keep_the_event_loop_contract(sequential 1..60 => FrameClocksUnderTest);
}
