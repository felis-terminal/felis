use felis_protocol::messages::{ModifyOtherKeys, MouseProtocol};

use super::*;

const fn at(row: u16, col: u16) -> GridPos {
    GridPos { row, col }
}

const fn mode_flags(
    bracketed_paste: bool,
    alt_screen: bool,
    mouse_protocol: MouseProtocol,
) -> GridMsg {
    GridMsg::ModeFlags {
        bracketed_paste,
        alt_screen,
        mouse_protocol,
        application_cursor: false,
        modify_other_keys: ModifyOtherKeys::Off,
        application_keypad: false,
        win32_input_mode: false,
        reverse_video: false,
    }
}

/// A 10x20 screen in the given modes.
fn screen(alt_screen: bool, mouse_protocol: MouseProtocol) -> ShadowScreen {
    let mut shadow = ShadowScreen::new(10, 20);
    shadow
        .apply(&mode_flags(false, alt_screen, mouse_protocol))
        .expect("apply");
    shadow
}

fn with(shadow: &ShadowScreen, mods: Modifiers) -> PointerContext<'_> {
    PointerContext {
        shadow,
        effective_minor: u16::MAX,
        mods,
    }
}

fn plain(shadow: &ShadowScreen) -> PointerContext<'_> {
    with(shadow, Modifiers::empty())
}

/// What the program is told, without the pixels.
fn reports(output: &PointerOutput) -> Vec<(Option<MouseButton>, MouseAction, u16, u16)> {
    output
        .messages
        .iter()
        .map(|msg| match msg {
            InputMsg::Mouse(event) => (event.button, event.action, event.x, event.y),
            other => panic!("not a mouse report: {other:?}"),
        })
        .collect()
}

fn pointer_at(cell: GridPos) -> Pointer {
    let mut pointer = Pointer::new();
    pointer.relocate(cell, (1, 1));
    pointer
}

#[test]
fn a_drag_selects_and_its_release_offers_the_text_to_primary() {
    let shadow = screen(false, MouseProtocol::Off);
    let mut pointer = pointer_at(at(1, 2));
    drop(pointer.pressed(MouseButton::Left, Instant::now(), plain(&shadow)));
    assert_eq!(
        pointer.selection(),
        None,
        "a press alone highlights nothing"
    );

    let dragged = pointer.moved(at(1, 6), (1, 1), plain(&shadow));
    assert_eq!(dragged, PointerOutput::selected());
    let selection = pointer.selection().expect("selected");
    assert_eq!(selection.range(), ((1, 2), (1, 6)));

    let released = pointer.released(MouseButton::Left, plain(&shadow));
    assert_eq!(
        released,
        PointerOutput::request(PointerRequest::CopyToPrimary)
    );
    assert!(pointer.selection().is_some(), "it stays for the copy chord");
}

#[test]
fn a_click_without_a_drag_dismisses_the_selection_and_copies_nothing() {
    let shadow = screen(false, MouseProtocol::Off);
    let mut pointer = pointer_at(at(0, 0));
    let start = Instant::now();
    drop(pointer.pressed(MouseButton::Left, start, plain(&shadow)));
    drop(pointer.moved(at(0, 5), (1, 1), plain(&shadow)));
    drop(pointer.released(MouseButton::Left, plain(&shadow)));

    let pressed = pointer.pressed(MouseButton::Left, start, plain(&shadow));
    assert!(pressed.selection_changed);
    let released = pointer.released(MouseButton::Left, plain(&shadow));
    assert_eq!(released, PointerOutput::default());
    assert_eq!(pointer.selection(), None);
}

#[test]
fn a_program_that_reports_the_mouse_gets_press_drag_and_release() {
    let shadow = screen(false, MouseProtocol::AnyMotion);
    let mut pointer = pointer_at(at(1, 2));
    let left = Some(MouseButton::Left);
    let pressed = pointer.pressed(MouseButton::Left, Instant::now(), plain(&shadow));
    assert_eq!(reports(&pressed), [(left, MouseAction::Press, 3, 2)]);
    let dragged = pointer.moved(at(1, 3), (1, 1), plain(&shadow));
    assert_eq!(reports(&dragged), [(left, MouseAction::Drag, 4, 2)]);
    let released = pointer.released(MouseButton::Left, plain(&shadow));
    assert_eq!(reports(&released), [(left, MouseAction::Release, 4, 2)]);
    let moved = pointer.moved(at(2, 3), (1, 1), plain(&shadow));
    assert_eq!(reports(&moved), [(None, MouseAction::Motion, 4, 3)]);
}

#[test]
fn a_release_follows_its_press_though_the_mouse_mode_flipped_between() {
    let off = screen(false, MouseProtocol::Off);
    let on = screen(false, MouseProtocol::AnyMotion);

    let mut pointer = pointer_at(at(0, 0));
    drop(pointer.pressed(MouseButton::Left, Instant::now(), plain(&off)));
    let released = pointer.released(MouseButton::Left, plain(&on));
    assert_eq!(released.messages, [], "the program saw no press");

    drop(pointer.pressed(MouseButton::Left, Instant::now(), plain(&on)));
    let released = pointer.released(MouseButton::Left, plain(&off));
    assert_eq!(reports(&released).len(), 1, "the program is owed a release");
}

#[test]
fn shift_takes_the_drag_and_the_middle_click_from_the_program() {
    let shadow = screen(false, MouseProtocol::AnyMotion);
    let shift = with(&shadow, Modifiers::SHIFT);
    let mut pointer = pointer_at(at(0, 0));
    drop(pointer.pressed(MouseButton::Left, Instant::now(), shift));
    let dragged = pointer.moved(at(0, 3), (1, 1), shift);
    assert_eq!(dragged, PointerOutput::selected());
    drop(pointer.released(MouseButton::Left, shift));

    let pasted = pointer.pressed(MouseButton::Middle, Instant::now(), shift);
    assert_eq!(pasted, PointerOutput::request(PointerRequest::PastePrimary));
    assert!(pointer.selection().is_some(), "a paste leaves it alone");
    let released = pointer.released(MouseButton::Middle, shift);
    assert_eq!(released, PointerOutput::default());
}

#[test]
fn a_press_the_program_takes_dismisses_the_selection_in_the_same_step() {
    let off = screen(false, MouseProtocol::Off);
    let on = screen(false, MouseProtocol::AnyMotion);
    let mut pointer = pointer_at(at(0, 0));
    drop(pointer.pressed(MouseButton::Right, Instant::now(), plain(&off)));
    drop(pointer.released(MouseButton::Right, plain(&off)));
    assert!(pointer.selection().is_some());

    let pressed = pointer.pressed(MouseButton::Left, Instant::now(), plain(&on));
    assert!(pressed.selection_changed);
    assert_eq!(reports(&pressed).len(), 1);
    assert_eq!(pointer.selection(), None);
}

#[test]
fn alt_drag_selects_a_rectangle() {
    let shadow = screen(false, MouseProtocol::Off);
    let mut pointer = pointer_at(at(0, 0));
    let alt = with(&shadow, Modifiers::ALT);
    drop(pointer.pressed(MouseButton::Left, Instant::now(), alt));
    drop(pointer.moved(at(2, 3), (1, 1), alt));
    let selection = pointer.selection().expect("selected");
    assert_eq!(selection.mode(), SelectionMode::Rectangle);
}

#[test]
fn a_pointer_outside_the_window_does_nothing() {
    let shadow = screen(false, MouseProtocol::AnyMotion);
    let mut pointer = pointer_at(at(0, 0));
    pointer.left_window();
    let now = Instant::now();
    let pressed = pointer.pressed(MouseButton::Left, now, plain(&shadow));
    assert_eq!(pressed, PointerOutput::default());
    let notch = WheelDelta::Lines(0.0, 1.0);
    let wheeled = pointer.wheel(notch, 20.0, 1.0, now, plain(&shadow));
    assert_eq!(wheeled, PointerOutput::default());
}

#[test]
fn a_wheel_goes_to_the_program_the_pager_or_the_scrollback() {
    let notch = |shadow: &ShadowScreen, mods| {
        pointer_at(at(0, 0))
            .wheel(
                WheelDelta::Lines(0.0, 1.0),
                20.0,
                3.0,
                Instant::now(),
                with(shadow, mods),
            )
            .messages
    };
    let none = Modifiers::empty();
    let reporting = screen(false, MouseProtocol::AnyMotion);
    assert!(matches!(notch(&reporting, none)[..], [InputMsg::Mouse(_)]));
    assert_eq!(
        notch(&screen(true, MouseProtocol::Off), none),
        [InputMsg::KeyBytes(b"\x1b[A".to_vec())]
    );
    assert_eq!(
        notch(&screen(false, MouseProtocol::Off), none),
        [InputMsg::ViewportStep { rows: 3 }]
    );
    assert_eq!(
        notch(&reporting, Modifiers::SHIFT),
        [InputMsg::ViewportStep { rows: 5 }],
        "Shift pages by half the ten rows, over the program"
    );
}

#[test]
fn ctrl_pressed_during_a_scroll_does_not_turn_it_into_a_zoom() {
    let shadow = screen(false, MouseProtocol::Off);
    let ctrl = with(&shadow, Modifiers::CONTROL);
    let mut pointer = pointer_at(at(0, 0));
    let notch = WheelDelta::Lines(0.0, 1.0);
    let start = Instant::now();
    drop(pointer.wheel(notch, 20.0, 1.0, start, plain(&shadow)));
    let inertia = pointer.wheel(notch, 20.0, 1.0, start + Duration::from_millis(10), ctrl);
    assert_eq!(inertia.request, None);

    let fresh = pointer.wheel(notch, 20.0, 1.0, start + Duration::from_secs(1), ctrl);
    assert_eq!(fresh, PointerOutput::request(PointerRequest::Zoom(1)));
    let sideways = WheelDelta::Pixels(50.0, 0.0);
    let still = pointer.wheel(sideways, 20.0, 1.0, start + Duration::from_secs(1), ctrl);
    assert_eq!(still, PointerOutput::default());
}

#[test]
fn a_screen_swap_drops_the_selection_once() {
    let before = screen(false, MouseProtocol::Off);
    let after = screen(true, MouseProtocol::Off);
    let swap = mode_flags(false, true, MouseProtocol::Off);
    let mut pointer = pointer_at(at(0, 0));
    drop(pointer.pressed(MouseButton::Right, Instant::now(), plain(&before)));
    assert!(pointer.on_grid(&swap, ScreenView::of(&before), &after));
    assert_eq!(pointer.selection(), None);
    assert!(!pointer.on_grid(&swap, ScreenView::of(&before), &after));
}

#[test]
fn a_rehydrate_drops_the_selection_even_onto_a_like_screen() {
    let shadow = screen(false, MouseProtocol::Off);
    let mut pointer = pointer_at(at(0, 0));
    drop(pointer.pressed(MouseButton::Right, Instant::now(), plain(&shadow)));
    drop(pointer.released(MouseButton::Right, plain(&shadow)));
    assert!(pointer.on_grid(&GridMsg::RehydrateBegin, ScreenView::of(&shadow), &shadow));
    assert_eq!(pointer.selection(), None);
}

mod click_streak {
    use super::*;

    #[test]
    fn click_streak_first_press_returns_one() {
        let mut s = ClickStreak::default();
        assert_eq!(s.record(Instant::now(), at(3, 5)), 1);
    }

    #[test]
    fn click_streak_cycles_one_two_three_one_when_all_in_window_same_cell() {
        let mut s = ClickStreak::default();
        let t0 = Instant::now();
        // The 4th press starts the cycle over (xterm / kitty / alacritty).
        assert_eq!(s.record(t0, at(1, 1)), 1);
        assert_eq!(s.record(t0 + Duration::from_millis(50), at(1, 1)), 2);
        assert_eq!(s.record(t0 + Duration::from_millis(100), at(1, 1)), 3);
        assert_eq!(s.record(t0 + Duration::from_millis(150), at(1, 1)), 1);
    }

    #[test]
    fn click_streak_resets_to_one_on_different_cell() {
        let mut s = ClickStreak::default();
        let t0 = Instant::now();
        assert_eq!(s.record(t0, at(1, 1)), 1);
        assert_eq!(s.record(t0 + Duration::from_millis(50), at(1, 1)), 2);
        assert_eq!(s.record(t0 + Duration::from_millis(60), at(5, 5)), 1);
    }

    #[test]
    fn click_streak_resets_to_one_after_window_expires() {
        let mut s = ClickStreak::default();
        let t0 = Instant::now();
        assert_eq!(s.record(t0, at(1, 1)), 1);
        assert_eq!(
            s.record(t0 + CLICK_INTERVAL + Duration::from_millis(1), at(1, 1)),
            1
        );
    }

    #[test]
    fn click_streak_reset_drops_state() {
        let mut s = ClickStreak::default();
        let t0 = Instant::now();
        assert_eq!(s.record(t0, at(1, 1)), 1);
        assert_eq!(s.record(t0 + Duration::from_millis(10), at(1, 1)), 2);
        s.reset();
        assert_eq!(s.record(t0 + Duration::from_millis(20), at(1, 1)), 1);
    }
}

mod wheel {
    use super::*;

    #[test]
    fn wheel_encoding_routes_by_grid_state() {
        assert_eq!(
            wheel_encoding_for(true, true),
            WheelEncoding::MouseButtons,
            "mouse-mode wins regardless of alt screen",
        );
        assert_eq!(wheel_encoding_for(true, false), WheelEncoding::MouseButtons);
        assert_eq!(
            wheel_encoding_for(false, true),
            WheelEncoding::ArrowKeys,
            "alt-screen pager UX wins when mouse-mode off",
        );
        assert_eq!(
            wheel_encoding_for(false, false),
            WheelEncoding::Scroll,
            "primary + no-mouse drives the scrollback viewport",
        );
    }

    /// Up and down are the CSI arrows whatever DECCKM says, and with
    /// Shift held Page Up / Page Down, the bytes `encode_named` sends
    /// for the keys themselves, so wheel and key never differ.
    #[test]
    fn wheel_arrow_bytes_encodes_each_delta_and_shift_state() {
        let cases: &[(&str, WheelDelta, bool, &[u8])] = &[
            (
                "one arrow per line tick up",
                WheelDelta::Lines(0.0, 3.0),
                false,
                b"\x1b[A\x1b[A\x1b[A",
            ),
            (
                "one arrow per line tick down",
                WheelDelta::Lines(0.0, -2.0),
                false,
                b"\x1b[B\x1b[B",
            ),
            // The way `wheel_buttons` counts a notch.
            (
                "a pixel delta down collapses to one arrow",
                WheelDelta::Pixels(0.0, -42.0),
                false,
                b"\x1b[B",
            ),
            (
                "a pixel delta up collapses to one arrow",
                WheelDelta::Pixels(0.0, 7.0),
                false,
                b"\x1b[A",
            ),
            // A pure horizontal scroll over a pager must not eat the wheel.
            (
                "a zero line delta is silent",
                WheelDelta::Lines(0.0, 0.0),
                false,
                b"",
            ),
            (
                "a horizontal-only pixel delta is silent",
                WheelDelta::Pixels(50.0, 0.0),
                false,
                b"",
            ),
            // No pager interprets `ESC [ C` / `ESC [ D` as scroll.
            (
                "the horizontal axis does not leak",
                WheelDelta::Lines(2.0, 1.0),
                false,
                b"\x1b[A",
            ),
            (
                "shift turns up into PageUp",
                WheelDelta::Lines(0.0, 1.0),
                true,
                b"\x1b[5~",
            ),
            (
                "shift turns down into PageDown",
                WheelDelta::Lines(0.0, -1.0),
                true,
                b"\x1b[6~",
            ),
            (
                "shift keeps one key per line tick",
                WheelDelta::Lines(0.0, 3.0),
                true,
                b"\x1b[5~\x1b[5~\x1b[5~",
            ),
            (
                "shift keeps a pixel delta at one key",
                WheelDelta::Pixels(0.0, -42.0),
                true,
                b"\x1b[6~",
            ),
        ];
        for (label, delta, shift_held, want) in cases {
            assert_eq!(wheel_arrow_bytes(*delta, *shift_held), *want, "{label}");
        }
    }

    #[test]
    fn wheel_stream_first_event_opens_a_stream() {
        assert!(wheel_starts_new_stream(None));
    }

    #[test]
    fn wheel_stream_inertia_inherits_the_opening_decision() {
        // Trackpad inertia arrives back-to-back with its gesture;
        // re-arming the latch there would let a Ctrl press during
        // momentum reclassify a scroll as a zoom.
        assert!(!wheel_starts_new_stream(Some(
            WHEEL_STREAM_IDLE.saturating_sub(Duration::from_millis(1))
        )));
        assert!(!wheel_starts_new_stream(Some(Duration::ZERO)));
    }

    #[test]
    fn wheel_stream_human_pause_opens_a_new_stream() {
        assert!(wheel_starts_new_stream(Some(WHEEL_STREAM_IDLE)));
        assert!(wheel_starts_new_stream(Some(
            WHEEL_STREAM_IDLE + Duration::from_millis(50)
        )));
    }

    proptest::proptest! {
    // Bounded: winit never emits NaN / Inf, which would make the round()
    // rule meaningless.
    #[test]
    fn wheel_y_ticks_total_for_arbitrary_finite_line_delta(
        x in proptest::num::f32::NORMAL,
        y in -1024.0_f32..=1024.0_f32,
    ) {
        let ticks = wheel_y_ticks(WheelDelta::Lines(x, y));
        if y > 0.0 {
            proptest::prop_assert!(ticks > 0, "y={} should produce up-ticks, got {}", y, ticks);
        } else if y < 0.0 {
            proptest::prop_assert!(ticks < 0, "y={} should produce down-ticks, got {}", y, ticks);
        } else {
            proptest::prop_assert_eq!(ticks, 0, "zero y must drop horizontal motion");
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let expected_mag = f64::from(y).abs().round().max(if y == 0.0 { 0.0 } else { 1.0 }) as u32;
        proptest::prop_assert_eq!(ticks.unsigned_abs(), expected_mag);
    }

    #[test]
    fn wheel_y_ticks_pixel_delta_collapses_to_signum(
        px in -10_000.0_f64..=10_000.0_f64,
        py in -10_000.0_f64..=10_000.0_f64,
    ) {
        let ticks = wheel_y_ticks(WheelDelta::Pixels(px, py));
        let expected = if py > 0.0 { 1 } else if py < 0.0 { -1 } else { 0 };
        proptest::prop_assert_eq!(ticks, expected, "px={} py={}", px, py);
    }

    #[test]
    fn wheel_arrow_bytes_length_matches_tick_count_times_seq_len(
        y in -1024.0_f32..=1024.0_f32,
        shift_held in proptest::bool::ANY,
    ) {
        let bytes = wheel_arrow_bytes(WheelDelta::Lines(0.0, y), shift_held);
        let ticks = wheel_y_ticks(WheelDelta::Lines(0.0, y));
        let seq_len: usize = match (ticks > 0, shift_held) {
            (_, false) => 3,                 // ESC [ A   or   ESC [ B
            (_, true) => 4,                  // ESC [ 5 ~ or   ESC [ 6 ~
        };
        let expected_len = if ticks == 0 { 0 } else { ticks.unsigned_abs() as usize * seq_len };
        proptest::prop_assert_eq!(bytes.len(), expected_len);
    }

    // The multiplier is deliberately far from 1: a pixel delta that
    // honoured it would break conservation against the cell height.
    #[test]
    fn wheel_pixels_to_rows_conserves_every_pixel_of_a_gesture(
        cell_h in proptest::prop_oneof![proptest::strategy::Just(0.0_f64), 1.0_f64..=200.0_f64],
        deltas in proptest::collection::vec(-5_000.0_f64..=5_000.0_f64, 1..16),
    ) {
        let effective = cell_h.max(1.0);
        let mut accum = 0.0_f64;
        let mut rows_total = 0_i64;
        let mut pixels_total = 0.0_f64;
        for dy in deltas {
            let pending = accum + dy;
            let rows = wheel_pixels_to_rows(
                WheelDelta::Pixels(0.0, dy),
                cell_h,
                17.0,
                &mut accum,
            );
            rows_total += i64::from(rows);
            pixels_total += dy;
            proptest::prop_assert!(
                accum.abs() < effective + 1e-9,
                "residue {} holds a whole {}-px row",
                accum,
                effective,
            );
            proptest::prop_assert!(
                accum * pending >= 0.0,
                "residue {} overshot past {} pending px",
                accum,
                pending,
            );
        }
        #[allow(clippy::cast_precision_loss)]
        let reconstructed = (rows_total as f64).mul_add(effective, accum);
        let tolerance = 1e-6 * pixels_total.abs().max(1.0);
        proptest::prop_assert!(
            (reconstructed - pixels_total).abs() <= tolerance,
            "{} rows of {} px plus {} residue != {} px scrolled",
            rows_total,
            effective,
            accum,
            pixels_total,
        );
    }

    #[test]
    fn wheel_pixels_to_rows_line_delta_scales_and_drops_the_residue(
        cell_h in 1.0_f64..=200.0_f64,
        residue in -500.0_f64..=500.0_f64,
        y in -1024.0_f32..=1024.0_f32,
        multiplier in 0.1_f64..=10.0_f64,
    ) {
        let mut accum = residue;
        let rows = wheel_pixels_to_rows(
            WheelDelta::Lines(0.0, y),
            cell_h,
            multiplier,
            &mut accum,
        );
        #[allow(clippy::float_cmp)]
        {
            proptest::prop_assert_eq!(accum, 0.0, "a notch must discard trackpad residue");
        }
        let scaled = f64::from(y) * multiplier;
        proptest::prop_assert!(
            (f64::from(rows) - scaled).abs() <= 0.5,
            "{} rows is not {} lines rounded",
            rows,
            scaled,
        );
    }

    /// The pager and mouse-mode encodings must count one notch alike:
    /// `wheel_y_ticks` is the oracle for the vertical axis, and applying
    /// it to a transposed delta is the oracle for the horizontal one.
    #[test]
    fn wheel_buttons_counts_the_same_notches_as_wheel_y_ticks(
        x in -1024.0_f32..=1024.0_f32,
        y in -1024.0_f32..=1024.0_f32,
        pixel_delta in proptest::bool::ANY,
    ) {
        let (delta, transposed) = if pixel_delta {
            (
                WheelDelta::Pixels(f64::from(x), f64::from(y)),
                WheelDelta::Pixels(f64::from(y), f64::from(x)),
            )
        } else {
            (
                WheelDelta::Lines(x, y),
                WheelDelta::Lines(y, x),
            )
        };
        let y_ticks = wheel_y_ticks(delta);
        let x_ticks = wheel_y_ticks(transposed);
        let buttons = wheel_buttons(delta);

        let vertical = if y_ticks > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
        let horizontal = if x_ticks > 0 { MouseButton::WheelRight } else { MouseButton::WheelLeft };
        let mut expected = vec![vertical; y_ticks.unsigned_abs() as usize];
        expected.extend(std::iter::repeat_n(horizontal, x_ticks.unsigned_abs() as usize));
        proptest::prop_assert_eq!(buttons, expected);
    }

        }
}

#[test]
fn should_start_selection_xterm_modifier_table() {
    assert!(should_start_selection(false, false));
    assert!(should_start_selection(false, true));
    assert!(!should_start_selection(true, false));
    assert!(should_start_selection(true, true));
}

#[test]
fn held_button_release_reports_the_routing_its_press_took() {
    // A press forwarded to the program owes it a release; a press
    // grabbed for a selection owes it nothing.
    let mut held = HeldButtons::default();
    held.press(MouseButton::Left, PressRouting::Forwarded);
    held.press(MouseButton::Right, PressRouting::Grabbed);

    assert_eq!(
        held.release(MouseButton::Left),
        Some(PressRouting::Forwarded)
    );
    assert_eq!(
        held.release(MouseButton::Right),
        Some(PressRouting::Grabbed)
    );
    assert!(held.is_empty());
}

#[test]
fn held_button_release_without_a_press_is_unroutable() {
    // Presses the client swallows whole (Ctrl+Left hyperlink open,
    // Middle paste) are never recorded, so their release has no routing.
    let mut held = HeldButtons::default();
    assert_eq!(held.release(MouseButton::Middle), None);

    held.press(MouseButton::Left, PressRouting::Forwarded);
    assert!(held.release(MouseButton::Left).is_some());
    assert_eq!(held.release(MouseButton::Left), None);
}

#[test]
fn held_button_repeat_press_replaces_a_missed_release() {
    // A second press with no release means the release was missed (the
    // pointer left the window mid-hold); the stale routing must not
    // misroute the new press's release.
    let mut held = HeldButtons::default();
    held.press(MouseButton::Left, PressRouting::Grabbed);
    held.press(MouseButton::Left, PressRouting::Forwarded);
    assert_eq!(
        held.release(MouseButton::Left),
        Some(PressRouting::Forwarded)
    );
    assert!(held.is_empty());
}

#[test]
fn held_buttons_reports_the_newest_button_for_drag_attribution() {
    let mut held = HeldButtons::default();
    assert_eq!(held.last(), None);
    assert!(held.is_empty());

    held.press(MouseButton::Left, PressRouting::Forwarded);
    held.press(MouseButton::Right, PressRouting::Forwarded);
    assert_eq!(held.last(), Some(MouseButton::Right));
    assert!(held.is_held(MouseButton::Left));

    held.release(MouseButton::Right);
    assert_eq!(held.last(), Some(MouseButton::Left));
    assert!(!held.is_held(MouseButton::Right));

    held.press(MouseButton::Right, PressRouting::Forwarded);
    held.press(MouseButton::Left, PressRouting::Forwarded);
    assert_eq!(
        held.last(),
        Some(MouseButton::Left),
        "a repeat press becomes the newest"
    );
    held.release(MouseButton::Left);
    assert_eq!(held.last(), Some(MouseButton::Right));
}

const LIVE: (u32, Option<ViewportAnchor>) = (0, None);

const fn browsing(offset: u32, pushed: u64) -> (u32, Option<ViewportAnchor>) {
    (
        offset,
        Some(ViewportAnchor {
            pushed,
            generation: 0,
        }),
    )
}

fn state((offset, anchor): (u32, Option<ViewportAnchor>)) -> GridMsg {
    GridMsg::ViewportState {
        lines_from_bottom: offset,
        max: 1_000,
        anchor,
    }
}

#[test]
fn output_growing_a_browsed_offset_keeps_the_selection() {
    assert!(!viewport_message_enters_scrollback(
        &state(browsing(7, 13)),
        browsing(5, 11),
    ));
}

#[test]
fn a_browsed_view_that_moves_off_its_lines_clears_the_selection() {
    assert!(viewport_message_enters_scrollback(
        &state(browsing(6, 11)),
        browsing(5, 11),
    ));
    assert!(viewport_message_enters_scrollback(
        &state(browsing(5, 13)),
        browsing(5, 11),
    ));
    let resized = (
        7,
        Some(ViewportAnchor {
            pushed: 13,
            generation: 1,
        }),
    );
    assert!(viewport_message_enters_scrollback(
        &state(resized),
        browsing(5, 11),
    ));
}

#[test]
fn viewport_state_into_scrollback_clears_selection() {
    assert!(viewport_message_enters_scrollback(
        &GridMsg::ViewportState {
            lines_from_bottom: 1,
            max: 100,
            anchor: None,
        },
        LIVE,
    ));
    assert!(viewport_message_enters_scrollback(
        &GridMsg::ViewportState {
            lines_from_bottom: 9_999,
            max: 10_024,
            anchor: None,
        },
        LIVE,
    ));
}

#[test]
fn leaving_a_browsed_view_for_live_clears_the_selection() {
    assert!(viewport_message_enters_scrollback(
        &state(LIVE),
        browsing(5, 11),
    ));
}

#[test]
fn viewport_state_at_bottom_keeps_selection() {
    assert!(!viewport_message_enters_scrollback(
        &GridMsg::ViewportState {
            lines_from_bottom: 0,
            max: 24,
            anchor: None,
        },
        LIVE,
    ));
}

#[test]
fn unrelated_grid_messages_never_request_a_selection_clear() {
    assert!(!viewport_message_enters_scrollback(
        &GridMsg::Attention {
            source: felis_protocol::messages::AttentionSource::Bell,
        },
        LIVE,
    ));
    assert!(!viewport_message_enters_scrollback(
        &GridMsg::CursorState {
            row: 0,
            col: 0,
            visible: true,
            style: felis_protocol::messages::CursorStyle::default(),
            blink: true,
        },
        LIVE,
    ));
}

#[test]
fn a_press_the_program_consumes_still_dismisses_the_selection() {
    // A forwarded press still counts as click-elsewhere, or the
    // highlight has no gesture left that can clear it.
    assert!(forwarded_press_dismisses_selection(MouseButton::Left));
    assert!(forwarded_press_dismisses_selection(MouseButton::Right));
    // Middle is paste PRIMARY, independent of selection state (xterm).
    assert!(!forwarded_press_dismisses_selection(MouseButton::Middle));
    assert!(!forwarded_press_dismisses_selection(MouseButton::Button8));
}

#[test]
fn entering_or_leaving_the_alt_screen_clears_the_selection() {
    // A `?1049` swap replaces every visible cell, in both directions.
    let msg = mode_flags(false, true, MouseProtocol::Off);
    assert!(grid_change_invalidates_selection(&msg, false, true, LIVE));
    assert!(grid_change_invalidates_selection(&msg, true, false, LIVE));
}

#[test]
fn a_mode_flip_that_leaves_the_screen_alone_keeps_the_selection() {
    // `ModeFlags` carries every bit at once, so a TUI enabling mouse
    // reporting after taking the alt screen re-sends the same
    // `alt_screen`; only the transition may clear.
    assert!(!grid_change_invalidates_selection(
        &mode_flags(false, true, MouseProtocol::AnyMotion),
        true,
        true,
        LIVE,
    ));
    assert!(!grid_change_invalidates_selection(
        &mode_flags(false, false, MouseProtocol::ButtonEvents),
        false,
        false,
        LIVE,
    ));
}

#[test]
fn a_scroll_into_scrollback_clears_the_selection_on_either_screen() {
    let scrolled = GridMsg::ViewportState {
        lines_from_bottom: 3,
        max: 100,
        anchor: None,
    };
    assert!(grid_change_invalidates_selection(
        &scrolled, false, false, LIVE
    ));
    assert!(grid_change_invalidates_selection(
        &scrolled, true, true, LIVE
    ));
    let at_bottom = GridMsg::ViewportState {
        lines_from_bottom: 0,
        max: 100,
        anchor: None,
    };
    assert!(!grid_change_invalidates_selection(
        &at_bottom, false, false, LIVE
    ));
}
