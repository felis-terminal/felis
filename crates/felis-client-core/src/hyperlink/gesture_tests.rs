use std::num::NonZeroU16;

use super::*;
use crate::grid::{Cell, RowEncode, StyleTable, encode_row};
use crate::protocol::{PaletteAction, RowPayload, ThemeAction, ThemeChannel};

const LINKED: GridPos = GridPos { row: 0, col: 0 };
const PLAIN: GridPos = GridPos { row: 0, col: 1 };

fn row_linked_to(id: u16) -> GridMsg {
    let mut cells = vec![Cell::default(); 5];
    cells[0].link = NonZeroU16::new(id);
    let row = encode_row(
        RowEncode {
            cells: &cells,
            pad_to: cells.len(),
            sized_cells: &[],
            soft_wrap_continued: false,
        },
        &StyleTable::new(),
    )
    .expect("encodes");
    GridMsg::RowDelta {
        rows: vec![(0, RowPayload(row))],
    }
}

fn link(id: u16, uri: &str) -> GridMsg {
    GridMsg::Hyperlink {
        id,
        anchor: None,
        uri: uri.to_owned(),
    }
}

/// One row of five cells, the first linked to `uri`.
fn linked_to(uri: &str) -> ShadowScreen {
    let mut shadow = ShadowScreen::new(1, 5);
    shadow.apply(&link(1, uri)).expect("apply");
    shadow.apply(&row_linked_to(1)).expect("apply");
    shadow
}

const fn ctrl_over(shadow: &ShadowScreen, cell: GridPos) -> LinkContext<'_> {
    LinkContext {
        shadow,
        cell: Some(cell),
        mods: Modifiers::CONTROL,
        preview_row_free: true,
    }
}

/// Hovers and paints one frame that reaches the screen.
fn paint(gesture: &mut LinkGesture, ctx: LinkContext<'_>) {
    gesture.hover(ctx);
    let previewed = gesture.begin_frame();
    gesture.presented(previewed);
}

#[test]
fn a_press_opens_the_link_the_last_frame_previewed() {
    let shadow = linked_to("https://example.com");
    let ctx = ctrl_over(&shadow, LINKED);
    let mut gesture = LinkGesture::default();
    paint(&mut gesture, ctx);
    assert_eq!(
        gesture.pressed(ctx).as_ref().map(ActivationTarget::as_str),
        Some("https://example.com")
    );
}

#[test]
fn a_press_before_the_preview_is_painted_opens_nothing() {
    let shadow = linked_to("https://example.com");
    let ctx = ctrl_over(&shadow, LINKED);
    let mut gesture = LinkGesture::default();
    assert!(gesture.hover(ctx));
    assert!(gesture.is_armed());
    assert_eq!(gesture.pressed(ctx), None);
}

#[test]
fn a_frame_that_never_reached_the_screen_disarms_the_one_before_it() {
    let shadow = linked_to("https://example.com");
    let ctx = ctrl_over(&shadow, LINKED);
    let mut gesture = LinkGesture::default();
    paint(&mut gesture, ctx);
    drop(gesture.begin_frame());
    assert_eq!(gesture.pressed(ctx), None);
}

#[test]
fn a_superseded_frame_arms_nothing() {
    let shadow = linked_to("https://example.com");
    let ctx = ctrl_over(&shadow, LINKED);
    let mut gesture = LinkGesture::default();
    gesture.hover(ctx);
    let stale = gesture.begin_frame();
    drop(gesture.begin_frame());
    gesture.presented(stale);
    assert_eq!(gesture.pressed(ctx), None);
}

#[test]
fn a_frame_another_window_drew_arms_nothing() {
    let shadow = linked_to("https://example.com");
    let ctx = ctrl_over(&shadow, LINKED);
    let (mut one, mut other) = (LinkGesture::default(), LinkGesture::default());
    one.hover(ctx);
    other.hover(ctx);
    let drawn_by_one = one.begin_frame();
    drop(other.begin_frame());
    other.presented(drawn_by_one);
    assert_eq!(other.pressed(ctx), None);
}

#[test]
fn a_press_never_opens_a_target_other_than_the_previewed_one() {
    let mut shadow = linked_to("https://example.com");
    let mut gesture = LinkGesture::default();
    paint(&mut gesture, ctrl_over(&shadow, LINKED));
    shadow
        .apply(&link(2, "https://example.org"))
        .expect("apply");
    shadow.apply(&row_linked_to(2)).expect("apply");
    let ctx = ctrl_over(&shadow, LINKED);
    assert_eq!(gesture.pressed(ctx), None);
    assert!(gesture.hover(ctx));
    assert_eq!(gesture.pressed(ctx), None);
}

#[test]
fn nothing_arms_without_ctrl_a_link_a_pointer_and_the_preview_row() {
    let shadow = linked_to("https://example.com");
    let armed = ctrl_over(&shadow, LINKED);
    for (why, ctx) in [
        (
            "no Ctrl",
            LinkContext {
                mods: Modifiers::empty(),
                ..armed
            },
        ),
        ("a plain cell", ctrl_over(&shadow, PLAIN)),
        (
            "the pointer outside the grid",
            LinkContext {
                cell: None,
                ..armed
            },
        ),
        (
            "another bar on the preview row",
            LinkContext {
                preview_row_free: false,
                ..armed
            },
        ),
    ] {
        let mut gesture = LinkGesture::default();
        paint(&mut gesture, armed);
        assert_eq!(gesture.pressed(ctx), None, "{why}");
        assert!(gesture.hover(ctx), "{why}");
        assert!(!gesture.is_armed(), "{why}");
    }
}

#[test]
fn a_uri_that_fails_activation_arms_nothing() {
    let shadow = linked_to("https://example.com/\u{202e}gpj.exe");
    let ctx = ctrl_over(&shadow, LINKED);
    let mut gesture = LinkGesture::default();
    paint(&mut gesture, ctx);
    assert!(!gesture.is_armed());
    assert_eq!(gesture.pressed(ctx), None);
}

#[test]
fn hovering_the_same_link_again_changes_nothing() {
    let shadow = linked_to("https://example.com");
    let ctx = ctrl_over(&shadow, LINKED);
    let mut gesture = LinkGesture::default();
    assert!(gesture.hover(ctx));
    assert!(!gesture.hover(ctx));
}

#[test]
fn a_row_naming_an_unknown_link_id_never_reaches_a_cell() {
    let mut shadow = ShadowScreen::new(1, 5);
    shadow
        .apply(&row_linked_to(99))
        .expect_err("an unresolved link handle ends the attachment");
    assert_eq!(url_at(&shadow, LINKED), None);
}

#[test]
fn only_messages_that_can_change_the_cell_or_its_link_move_the_hover() {
    for msg in [
        GridMsg::RowDelta { rows: Vec::new() },
        link(1, "https://example.com"),
        GridMsg::PointerShape { name: None },
    ] {
        assert!(moves_hover(&msg), "{msg:?}");
    }
    for msg in [
        GridMsg::Title {
            value: "x".to_owned(),
        },
        GridMsg::PaletteColor {
            index: 1,
            action: PaletteAction::Reset,
        },
        GridMsg::ThemeColor {
            channel: ThemeChannel::Foreground,
            action: ThemeAction::Reset,
        },
    ] {
        assert!(!moves_hover(&msg), "{msg:?}");
    }
}
