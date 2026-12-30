//! What a window's pointer does: select text, report to the program, or
//! scroll. One state machine, because each rule reads the others' state: a
//! release goes where its press went, and a drag is a selection only when
//! its press was not the program's.

use std::time::{Duration, Instant};

use felis_protocol::messages::{
    GridMsg, InputMsg, MouseAction, MouseButton, MouseEvent, ViewportAnchor,
};

use crate::keymap::Modifiers;
use crate::selection::{GridPos, Selection, SelectionMode};
use crate::shadow::ShadowScreen;
use crate::viewport::scroll_request;

/// Positive `y` is away from the user (scroll up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WheelDelta {
    /// Notches, from a wheel.
    Lines(f32, f32),
    /// Physical pixels, from a touchpad.
    Pixels(f64, f64),
}

/// The state outside the pointer that decides where a gesture goes.
#[derive(Clone, Copy)]
pub struct PointerContext<'a> {
    pub shadow: &'a ShadowScreen,
    pub effective_minor: u16,
    pub mods: Modifiers,
}

/// What only the frontend can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerRequest {
    /// Paste the X11 / Wayland PRIMARY selection; nothing where there is
    /// none.
    PastePrimary,
    /// A selection gesture ended with text selected.
    CopyToPrimary,
    /// Notches to grow the font by.
    Zoom(i32),
}

#[must_use]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PointerOutput {
    /// To send in order.
    pub messages: Vec<InputMsg>,
    /// Whether [`Pointer::selection`] may differ from before the call.
    pub selection_changed: bool,
    pub request: Option<PointerRequest>,
}

impl PointerOutput {
    fn selected() -> Self {
        Self {
            selection_changed: true,
            ..Self::default()
        }
    }

    fn request(request: PointerRequest) -> Self {
        Self {
            request: Some(request),
            ..Self::default()
        }
    }

    const fn send(messages: Vec<InputMsg>) -> Self {
        Self {
            messages,
            selection_changed: false,
            request: None,
        }
    }
}

/// The parts of a screen a selection is anchored to, taken before a
/// [`GridMsg`] is applied to it.
#[derive(Debug, Clone, Copy)]
pub struct ScreenView {
    alt_screen: bool,
    viewport: (u32, Option<ViewportAnchor>),
}

impl ScreenView {
    #[must_use]
    pub const fn of(shadow: &ShadowScreen) -> Self {
        Self {
            alt_screen: shadow.alt_screen(),
            viewport: (shadow.viewport(), shadow.viewport_anchor()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Place {
    cell: GridPos,
    /// For `?1016`, whose button and wheel events carry no position of
    /// their own.
    pixel: (u16, u16),
}

/// Buttons and the wheel act where [`Self::moved`] last put the pointer,
/// and do nothing before it has. A window system that can deliver either
/// without a motion first needs its position passed to `moved` as well.
#[derive(Debug, Default)]
pub struct Pointer {
    /// `None` while the pointer is outside the window.
    place: Option<Place>,
    held: HeldButtons,
    drag: DragState,
    clicks: ClickStreak,
    wheel: Wheel,
}

/// One wheel stream's memory.
#[derive(Debug, Default)]
struct Wheel {
    /// Sub-row residue of touchpad deltas; without it every pixel event
    /// would collapse to one row.
    residue_px: f64,
    last_at: Option<Instant>,
    /// Whether Ctrl was down as the stream began: a Ctrl press that lands
    /// during leftover trackpad inertia must not turn the scroll into a
    /// zoom.
    zooms: bool,
}

impl Pointer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn cell(&self) -> Option<GridPos> {
        self.place.map(|place| place.cell)
    }

    #[must_use]
    pub fn is_held(&self, button: MouseButton) -> bool {
        self.held.is_held(button)
    }

    #[must_use]
    pub const fn selection(&self) -> Option<Selection> {
        match self.drag {
            DragState::Selected(selection) => Some(selection),
            DragState::Idle | DragState::Pending(..) => None,
        }
    }

    /// For a screen whose size changed: the daemon reflows the text under
    /// a selection's cells.
    pub const fn clear_selection(&mut self) {
        self.drag = DragState::Idle;
    }

    /// Drops a selection the message moved the text out from under, and
    /// says whether it did. `before` is the view before `msg` was applied
    /// to `shadow`.
    #[must_use]
    pub fn on_grid(&mut self, msg: &GridMsg, before: ScreenView, shadow: &ShadowScreen) -> bool {
        let dropped = matches!(self.drag, DragState::Selected(_))
            && grid_change_invalidates_selection(
                msg,
                before.alt_screen,
                shadow.alt_screen(),
                before.viewport,
            );
        if dropped {
            self.drag = DragState::Idle;
        }
        dropped
    }

    /// The layout changed under a still pointer: no gesture, only a new
    /// place.
    pub const fn relocate(&mut self, cell: GridPos, pixel: (u16, u16)) {
        self.place = Some(Place { cell, pixel });
    }

    pub const fn left_window(&mut self) {
        self.place = None;
    }

    /// `cell` is clamped to the grid and `pixel` is 1-based, as
    /// `felis_render_core::layout`'s `cell_at` and `report_pixel` give
    /// them.
    pub fn moved(
        &mut self,
        cell: GridPos,
        pixel: (u16, u16),
        ctx: PointerContext<'_>,
    ) -> PointerOutput {
        let same_cell = self.cell() == Some(cell);
        self.relocate(cell, pixel);
        if same_cell {
            return PointerOutput::default();
        }
        let left = self.held.is_held(MouseButton::Left);
        match &mut self.drag {
            DragState::Selected(selection) if left || self.held.is_held(MouseButton::Right) => {
                selection.extend(cell);
                return PointerOutput::selected();
            }
            // A new cell with the button down is a drag, not the click.
            DragState::Pending(anchor, mode) if left => {
                let mut selection = match mode {
                    SelectionMode::Linear => Selection::new(*anchor),
                    SelectionMode::Rectangle => Selection::new_rectangle(*anchor),
                };
                selection.extend(cell);
                self.drag = DragState::Selected(selection);
                return PointerOutput::selected();
            }
            _ => {}
        }
        let action = if self.held.is_empty() {
            MouseAction::Motion
        } else {
            MouseAction::Drag
        };
        PointerOutput::send(self.report(self.held.last(), action, ctx.mods))
    }

    pub fn pressed(
        &mut self,
        button: MouseButton,
        now: Instant,
        ctx: PointerContext<'_>,
    ) -> PointerOutput {
        let Some(cell) = self.cell() else {
            return PointerOutput::default();
        };
        let mouse_mode = ctx.shadow.mouse_protocol_active();
        let shift = ctx.mods.shift_key();
        let selects = should_start_selection(mouse_mode, shift);
        if button == MouseButton::Left && selects {
            self.drag = self.left_press_selects(cell, now, ctx);
            self.held.press(button, PressRouting::Grabbed);
            return PointerOutput::selected();
        }
        // Forwarded to the program: no multi-click selection is being
        // built.
        if button == MouseButton::Left {
            self.clicks.reset();
        }
        // Right+Press starts a rectangle selection (xterm convention).
        if button == MouseButton::Right && selects {
            self.drag = DragState::Selected(Selection::new_rectangle(cell));
            self.held.press(button, PressRouting::Grabbed);
            return PointerOutput::selected();
        }
        // Middle-click pastes PRIMARY (xterm / urxvt / alacritty / kitty),
        // Shift overriding mouse mode. The selection stays: xterm defines
        // paste as independent of it.
        if button == MouseButton::Middle && selects {
            return PointerOutput::request(PointerRequest::PastePrimary);
        }
        let dismissed = forwarded_press_dismisses_selection(button)
            && matches!(self.drag, DragState::Selected(_));
        if dismissed {
            self.drag = DragState::Idle;
        }
        self.held.press(button, PressRouting::Forwarded);
        PointerOutput {
            messages: self.report(Some(button), MouseAction::Press, ctx.mods),
            selection_changed: dismissed,
            request: None,
        }
    }

    fn left_press_selects(
        &mut self,
        cell: GridPos,
        now: Instant,
        ctx: PointerContext<'_>,
    ) -> DragState {
        // Alt+press anchors a rectangle (macOS Option+drag; right-drag is
        // the xterm sibling). A "rectangle word" has no meaning, so the
        // streak resets.
        if ctx.mods.alt_key() {
            self.clicks.reset();
            return DragState::Pending(cell, SelectionMode::Rectangle);
        }
        let screen = ctx.shadow.screen();
        match self.clicks.record(now, cell) {
            2 => DragState::Selected(
                Selection::word_at(screen, cell).unwrap_or_else(|| Selection::new(cell)),
            ),
            3 => DragState::Selected(
                Selection::line_at(screen, cell.row).unwrap_or_else(|| Selection::new(cell)),
            ),
            // A click with no drag leaves nothing highlighted: the user
            // clicked to dismiss, not to select.
            _ => DragState::Pending(cell, SelectionMode::Linear),
        }
    }

    /// A release takes the path its own press took; the mouse mode or
    /// Shift can flip while the button is down.
    pub fn released(&mut self, button: MouseButton, ctx: PointerContext<'_>) -> PointerOutput {
        if self.place.is_none() {
            return PointerOutput::default();
        }
        match self.held.release(button) {
            Some(PressRouting::Grabbed) => {
                // A click that never dragged leaves a stranded anchor.
                if matches!(self.drag, DragState::Pending(..)) {
                    self.drag = DragState::Idle;
                }
                // Nothing is selected after a click with no drag, or when
                // the grid moved mid-hold.
                if self.selection().is_some() {
                    PointerOutput::request(PointerRequest::CopyToPrimary)
                } else {
                    PointerOutput::default()
                }
            }
            Some(PressRouting::Forwarded) => {
                PointerOutput::send(self.report(Some(button), MouseAction::Release, ctx.mods))
            }
            // The frontend took the press for itself, or it landed before
            // this window had the pointer; the program saw no press.
            None => PointerOutput::default(),
        }
    }

    /// `line_multiplier` scales a notch, not a touchpad's pixels.
    pub fn wheel(
        &mut self,
        delta: WheelDelta,
        cell_height_px: f64,
        line_multiplier: f64,
        now: Instant,
        ctx: PointerContext<'_>,
    ) -> PointerOutput {
        if self.place.is_none() {
            return PointerOutput::default();
        }
        let gap = self
            .wheel
            .last_at
            .map(|last| now.saturating_duration_since(last));
        self.wheel.last_at = Some(now);
        let ctrl = ctx.mods.control_key();
        if wheel_starts_new_stream(gap) {
            self.wheel.zooms = ctrl;
        }
        let ticks = wheel_y_ticks(delta);
        // Ctrl+wheel zoom (kitty, alacritty, browsers) preempts the program
        // even in mouse mode, so a tmux user can still zoom.
        if self.wheel.zooms && ctrl {
            return if ticks == 0 {
                PointerOutput::default()
            } else {
                PointerOutput::request(PointerRequest::Zoom(ticks))
            };
        }
        let on_alt = ctx.shadow.alt_screen();
        let shift = ctx.mods.shift_key();
        // Shift+wheel escapes a mouse-grabbing program (htop, mc,
        // vim+mouse) to page through history, as kitty / wezterm do.
        let encoding = if shift && !on_alt {
            WheelEncoding::Scroll
        } else {
            wheel_encoding_for(ctx.shadow.mouse_protocol_active(), on_alt)
        };
        let scroll = |rows| scroll_request(ctx.shadow, ctx.effective_minor, rows);
        PointerOutput::send(match encoding {
            WheelEncoding::MouseButtons => wheel_buttons(delta)
                .into_iter()
                .flat_map(|button| self.report(Some(button), MouseAction::Press, ctx.mods))
                .collect(),
            WheelEncoding::ArrowKeys => {
                let bytes = wheel_arrow_bytes(delta, shift);
                if bytes.is_empty() {
                    Vec::new()
                } else {
                    vec![InputMsg::KeyBytes(bytes)]
                }
            }
            // One tick is one half-page (kitty's scroll_half_page): a
            // half-page per trackpad pixel is unusable.
            WheelEncoding::Scroll if shift => {
                let half_page = i32::from(ctx.shadow.screen().rows() / 2).max(1);
                (0..ticks.unsigned_abs())
                    .filter_map(|_| scroll(half_page * ticks.signum()))
                    .collect()
            }
            WheelEncoding::Scroll => {
                let rows = wheel_pixels_to_rows(
                    delta,
                    cell_height_px,
                    line_multiplier,
                    &mut self.wheel.residue_px,
                );
                scroll(rows).into_iter().collect()
            }
        })
    }

    /// The single place a 0-based [`GridPos`] becomes the wire's 1-based
    /// `(x=col, y=row)`: the X10/SGR mouse encodings are 1-based and the
    /// daemon's encoder emits it unchanged.
    fn report(
        &self,
        button: Option<MouseButton>,
        action: MouseAction,
        mods: Modifiers,
    ) -> Vec<InputMsg> {
        self.place
            .map(|Place { cell, pixel }| {
                InputMsg::Mouse(MouseEvent {
                    button,
                    action,
                    mods: mods.to_input_mods(),
                    x: cell.col.saturating_add(1),
                    y: cell.row.saturating_add(1),
                    px: pixel.0,
                    py: pixel.1,
                })
            })
            .into_iter()
            .collect()
    }
}

/// Recorded at press time because the routing cannot be re-derived at
/// release: the mouse-mode / Shift predicate ([`should_start_selection`])
/// can flip mid-hold, and either direction breaks the press/release
/// pairing a reporting program relies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PressRouting {
    /// Consumed client-side (a selection gesture, Ctrl+Left hyperlink
    /// open, Middle paste); the release must stay silent too.
    Grabbed,
    /// Its release owes the program a matching report.
    Forwarded,
}

/// A `Vec` rather than a map: insertion order is what the motion arm reads
/// to pick the button it reports a drag under.
#[derive(Debug, Default)]
struct HeldButtons(Vec<(MouseButton, PressRouting)>);

impl HeldButtons {
    /// A repeat press with no intervening release replaces the entry:
    /// winit never sends two presses of one button without a release, so
    /// the repeat is proof the release was missed (a `CursorLeft` mid-hold
    /// makes `MouseInput` bail before the release path).
    fn press(&mut self, button: MouseButton, routing: PressRouting) {
        self.0.retain(|(b, _)| *b != button);
        self.0.push((button, routing));
    }

    /// `None` means no press was recorded: the caller drops the release
    /// rather than handing the program a release with no press.
    fn release(&mut self, button: MouseButton) -> Option<PressRouting> {
        let idx = self.0.iter().position(|(b, _)| *b == button)?;
        Some(self.0.remove(idx).1)
    }

    fn is_held(&self, button: MouseButton) -> bool {
        self.0.iter().any(|(b, _)| *b == button)
    }

    const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What a drag report is attributed to.
    fn last(&self) -> Option<MouseButton> {
        self.0.last().map(|(b, _)| *b)
    }
}

/// "Dragging" vs "settled" is deliberately not a variant split: it is
/// derived from `Pointer::held`, so a missed release cannot
/// desynchronize two copies of the same fact.
#[derive(Debug, Default)]
enum DragState {
    #[default]
    Idle,
    /// A single click landed here; the first drag motion into a new cell
    /// promotes it, a plain release discards it (xterm / alacritty
    /// convention). The mode is fixed at press time: Alt+press anchors a
    /// Rectangle.
    Pending(GridPos, SelectionMode),
    /// Extending while a starting button is held, persisting after
    /// release for the copy path.
    Selected(Selection),
}

/// 500 ms matches xterm's default `multiClickTime` and kitty / alacritty.
const CLICK_INTERVAL: Duration = Duration::from_millis(500);

/// Cycles 1 → 2 → 3 → 1: single-click drag anchor, word
/// (`Selection::word_at`), row (`Selection::line_at`).
#[derive(Debug, Default)]
struct ClickStreak {
    last_at: Option<Instant>,
    last_cell: Option<GridPos>,
    count: u8,
}

impl ClickStreak {
    fn record(&mut self, now: Instant, cell: GridPos) -> u8 {
        let same_cell = self.last_cell == Some(cell);
        let in_window = self
            .last_at
            .is_some_and(|t| now.duration_since(t) <= CLICK_INTERVAL);
        let next = if same_cell && in_window {
            (self.count % 3) + 1
        } else {
            1
        };
        self.last_at = Some(now);
        self.last_cell = Some(cell);
        self.count = next;
        next
    }

    /// Called when the program grabs the press.
    const fn reset(&mut self) {
        self.last_at = None;
        self.last_cell = None;
        self.count = 0;
    }
}

/// Mouse mode on but Shift held is the xterm convention for "override the
/// program's mouse capture, this drag is mine".
const fn should_start_selection(mouse_mode_active: bool, shift_held: bool) -> bool {
    !mouse_mode_active || shift_held
}

/// A press is the "click elsewhere" gesture whether or not the program
/// consumes it. Middle is the exception: its no-mouse-mode meaning is
/// "paste PRIMARY", which xterm defines as independent of selection
/// state.
const fn forwarded_press_dismisses_selection(button: MouseButton) -> bool {
    matches!(button, MouseButton::Left | MouseButton::Right)
}

/// True if a rehydrate replaced every row, scrollback entered under the
/// highlight, or the `?1049` alt-screen swapped. `alt_screen_before`/`alt_screen_now` bracket `Shadow::apply`
/// because `ModeFlags` resends unchanged alt-screen bits on unrelated mode
/// updates; only an actual transition indicates a screen swap.
fn grid_change_invalidates_selection(
    msg: &GridMsg,
    alt_screen_before: bool,
    alt_screen_now: bool,
    viewport_before: (u32, Option<ViewportAnchor>),
) -> bool {
    matches!(msg, GridMsg::RehydrateBegin)
        || alt_screen_before != alt_screen_now
        || viewport_message_enters_scrollback(msg, viewport_before)
}

/// The selection holds visible-row coordinates, so a view that moves
/// drops it (xterm), into history or back to live. An offset grown by
/// exactly the rows output pushed keeps it: same lines on screen.
fn viewport_message_enters_scrollback(
    msg: &GridMsg,
    (offset_before, anchor_before): (u32, Option<ViewportAnchor>),
) -> bool {
    let GridMsg::ViewportState {
        lines_from_bottom,
        anchor,
        ..
    } = msg
    else {
        return false;
    };
    if *lines_from_bottom == 0 {
        return offset_before > 0;
    }
    let same_lines = anchor_before
        .zip(*anchor)
        .and_then(|(before, now)| before.rows_until(now))
        .is_some_and(|grown| i64::from(*lines_from_bottom) - i64::from(offset_before) == grown);
    !same_lines
}

/// Matches xterm's `alternateScroll` (default-on since patch #221),
/// alacritty's `scrolling.alternate_scroll`, and kitty: the wheel must do
/// something in `less` / `man` / `vim`, which sit on the alt screen
/// without mouse mode. Primary-screen wheel scrolls scrollback, as every
/// modern terminal does; xterm's "drop" is the outlier.
#[derive(Debug, PartialEq, Eq)]
enum WheelEncoding {
    /// `?1000` / `?1002` / `?1003`: raw buttons via [`wheel_buttons`].
    MouseButtons,
    /// Alt-screen pager: `ESC [ A` / `ESC [ B` via [`wheel_arrow_bytes`].
    ArrowKeys,
    /// Primary screen, no mouse mode: `InputMsg::Viewport`.
    Scroll,
}

/// The `Scroll` arm needs no viewport state: the daemon clamps an
/// over-deep request.
const fn wheel_encoding_for(mouse_mode_active: bool, on_alternate_screen: bool) -> WheelEncoding {
    if mouse_mode_active {
        WheelEncoding::MouseButtons
    } else if on_alternate_screen {
        WheelEncoding::ArrowKeys
    } else {
        WheelEncoding::Scroll
    }
}

/// `f64::signum` returns `1.0` for positive zero (IEEE 754), which would
/// synthesize a spurious tick on an axis with no motion.
fn signum_or_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else if v > 0.0 {
        1.0
    } else {
        -1.0
    }
}

/// Positive = up. Line-deltas round to nearest (≥ 1 if non-zero);
/// pixel-deltas collapse to ±1 so touchpad smooth-scroll doesn't
/// synthesize a swarm of events per swipe.
fn wheel_y_ticks(delta: WheelDelta) -> i32 {
    let dy = match delta {
        WheelDelta::Lines(_, y) => f64::from(y),
        WheelDelta::Pixels(_, py) => signum_or_zero(py),
    };
    let mag = dy.abs();
    if mag == 0.0 {
        return 0;
    }
    let count = (mag.round() as i32).max(1);
    if dy > 0.0 { count } else { -count }
}

/// Positive scrolls into history. `LineDelta` scales by `line_multiplier`
/// and clears `pixel_accum_y` so device switches discard stale residue.
/// `PixelDelta` ignores the multiplier (touchpad deltas are already
/// velocity-scaled) and accumulates sub-cell pixels across events.
fn wheel_pixels_to_rows(
    delta: WheelDelta,
    cell_height_px: f64,
    line_multiplier: f64,
    pixel_accum_y: &mut f64,
) -> i32 {
    let cell_height_px = cell_height_px.max(1.0);
    match delta {
        WheelDelta::Lines(_, y) => {
            *pixel_accum_y = 0.0;
            (f64::from(y) * line_multiplier).round() as i32
        }
        WheelDelta::Pixels(_, py) => {
            *pixel_accum_y += py;
            let rows = (*pixel_accum_y / cell_height_px).trunc() as i32;
            *pixel_accum_y = f64::mul_add(f64::from(rows), -cell_height_px, *pixel_accum_y);
            rows
        }
    }
}

/// Shift+wheel sends `PageUp` / `PageDown`, as xterm `alternateScroll`,
/// alacritty, and kitty do. Always CSI form regardless of DECCKM,
/// matching `encode_named`, so wheel- and key-driven arrows produce
/// identical bytes.
fn wheel_arrow_bytes(delta: WheelDelta, shift_held: bool) -> Vec<u8> {
    let ticks = wheel_y_ticks(delta);
    if ticks == 0 {
        return Vec::new();
    }
    let seq: &[u8] = match (ticks > 0, shift_held) {
        (true, false) => b"\x1b[A",
        (false, false) => b"\x1b[B",
        (true, true) => b"\x1b[5~",
        (false, true) => b"\x1b[6~",
    };
    seq.repeat(ticks.unsigned_abs() as usize)
}

/// Stream events arrive within frames; new gestures follow a human-scale
/// pause. On macOS, winit collapses trackpad inertia onto ordinary
/// `MouseWheel` events without distinct phase data, leaving the inter-event
/// gap as the only signal.
const WHEEL_STREAM_IDLE: Duration = Duration::from_millis(100);

/// Whether the zoom-vs-scroll decision must be taken afresh from the live
/// modifiers (`None` = first event ever).
fn wheel_starts_new_stream(since_prev: Option<Duration>) -> bool {
    since_prev.is_none_or(|gap| gap >= WHEEL_STREAM_IDLE)
}

fn wheel_buttons(delta: WheelDelta) -> Vec<MouseButton> {
    // xterm's encoding is one button per tick: N events for line-deltas
    // ≥ 1.0, a single event for pixel-deltas.
    let (x, y) = match delta {
        WheelDelta::Lines(x, y) => (f64::from(x), f64::from(y)),
        WheelDelta::Pixels(px, py) => (signum_or_zero(px), signum_or_zero(py)),
    };
    let mut out = Vec::new();
    let yticks = y.abs().round() as u32;
    let yticks = yticks.max(u32::from(y.abs() > 0.0));
    for _ in 0..yticks {
        out.push(if y > 0.0 {
            MouseButton::WheelUp
        } else {
            MouseButton::WheelDown
        });
    }
    let xticks = x.abs().round() as u32;
    let xticks = xticks.max(u32::from(x.abs() > 0.0));
    for _ in 0..xticks {
        out.push(if x > 0.0 {
            MouseButton::WheelRight
        } else {
            MouseButton::WheelLeft
        });
    }
    out
}

#[cfg(test)]
mod tests;
