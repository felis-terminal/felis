use super::*;

#[test]
fn map_button_covers_left_right_middle_back_forward() {
    assert_eq!(map_button(WinitMouseButton::Left), Some(MouseButton::Left));
    assert_eq!(
        map_button(WinitMouseButton::Right),
        Some(MouseButton::Right)
    );
    assert_eq!(
        map_button(WinitMouseButton::Middle),
        Some(MouseButton::Middle)
    );
    assert_eq!(
        map_button(WinitMouseButton::Back),
        Some(MouseButton::Button8)
    );
    assert_eq!(
        map_button(WinitMouseButton::Forward),
        Some(MouseButton::Button9)
    );
}

#[test]
fn map_button_only_passes_extra_buttons_8_through_11() {
    // xterm encodes 8..=11 and nothing else.
    assert_eq!(
        map_button(WinitMouseButton::Other(8)),
        Some(MouseButton::Button8)
    );
    assert_eq!(
        map_button(WinitMouseButton::Other(11)),
        Some(MouseButton::Button11)
    );
    assert_eq!(map_button(WinitMouseButton::Other(0)), None);
    assert_eq!(map_button(WinitMouseButton::Other(12)), None);
}

mod mouse_position {
    use crate::app_methods::cell_for_position;

    use super::*;

    /// The winit adapter hands `x` to the column and `y` to the row, and
    /// the grid it clamps against is `dims`, not the cell size.
    #[test]
    fn cell_for_position_maps_x_to_col_and_y_to_row() {
        let dims = felis_client_core::protocol::GridDims {
            rows: 24,
            cols: 80,
            pixel_w: 0,
            pixel_h: 0,
        };
        let pointer = PhysicalPosition::new(135.0, 61.0);
        assert_eq!(
            cell_for_position(pointer, (100.0, 0.0), [10, 20], dims),
            at(3, 3)
        );
        assert_eq!(
            cell_for_position(PhysicalPosition::new(1e6, 1e6), (0.0, 0.0), [10, 20], dims),
            at(23, 79)
        );
    }
}
