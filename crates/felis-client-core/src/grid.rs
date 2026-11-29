//! The screen model a client reads, and the helpers that turn its rows
//! into text or host-terminal output, so a client names them without
//! depending on `felis-grid`.

pub use felis_grid::ansi::{
    AnsiCaps, RowAnsiOptions, logical_line_spans, logical_lines, push_cell_text, row_ansi,
    row_ansi_with, row_text_trim, sgr_set,
};
pub mod bidi {
    pub use felis_grid::bidi::{is_override, iter_contains_override};
}
pub use felis_grid::image_layout::{ImageDraw, ImageLayout, LayoutImages, PlaceholderStats};
pub use felis_grid::images::{ClientPlacement, VirtualPlacement};
pub use felis_grid::{
    AltScreenRows, AttrFlags, Attributes, Cell, ClusterTable, ClusterText, Color, Cursor, Damage,
    DecodedRow, Grapheme, HyperlinkEntry, LinkTable, LinkText, PlaceholderCell, RowCodecError,
    RowEncode, ScreenBuffer, ScrollbackView, SizingHandle, StyleId, StyleTable, UnderlineStyle,
    ViewportRowView, char_cell_width, decode_row, encode_row,
};
