//! SGR color to linear-RGBA conversion. The renderer wants linear sRGB
//! so the surface format (`Bgra8UnormSrgb`) does the gamma encoding.

use std::collections::BTreeMap;

use felis_grid::Color;
use felis_protocol::messages::ThemeChannel;
use tracing::warn;

use crate::contrast::MAX_CONTRAST_RATIO;

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// Default foreground (linear RGBA).
    pub fg: [f32; 4],
    /// Default background (linear RGBA).
    pub bg: [f32; 4],
    /// Sparse override of the xterm 256-color palette; `None` falls
    /// through to [`xterm_256`]. All 256 indices are overridable, not
    /// just the base 16: some color schemes address the low cube slots
    /// (`16..=21`) for accent colors that programs then color output
    /// with.
    pub palette: [Option<[u8; 3]>; 256],
    /// `None` means reverse video (the cursor cell's bg painted with
    /// its original fg).
    pub cursor: Option<[f32; 4]>,
    /// WCAG 2 ratio every cell's fg is raised to against its bg; `1.0`
    /// leaves colors as resolved.
    pub minimum_contrast: f32,
}

/// Single source for [`Theme::default`] and [`configured_theme_report`],
/// so an `OSC 10 ; ?` reply and the painted surface cannot drift.
pub const DEFAULT_FG_SRGB: [u8; 3] = [0xE5, 0xE5, 0xE5];

/// The default clear color; what `OSC 11 ; ?` reports, so a
/// background detector reads felis as dark.
pub const DEFAULT_BG_SRGB: [u8; 3] = [0x0D, 0x0D, 0x12];

impl Default for Theme {
    fn default() -> Self {
        Self {
            fg: srgb_to_linear_rgba(DEFAULT_FG_SRGB, 1.0),
            bg: srgb_to_linear_rgba(DEFAULT_BG_SRGB, 1.0),
            palette: [None; 256],
            cursor: None,
            minimum_contrast: 1.0,
        }
    }
}

/// `(fg, bg, cursor)` as `SessionToDaemonMsg::ConfigureTheme` takes them.
pub type ConfiguredThemeReport = (
    Option<(u8, u8, u8)>,
    Option<(u8, u8, u8)>,
    Option<(u8, u8, u8)>,
);

/// The sRGB triples the client reports so an `OSC 10/11/12 ; ?` query
/// answers with felis's real surface color. fg and bg always resolve,
/// mirroring [`Theme::with_overrides`]'s fallback so the reported
/// color is what gets painted; an unset or malformed cursor reports
/// `None` because reverse video has no fixed color.
#[must_use]
#[expect(
    clippy::tuple_array_conversions,
    reason = "parse_hex_color yields [u8; 3]; the wire message and grid both speak (u8, u8, u8)"
)]
pub fn configured_theme_report(
    fg: Option<&str>,
    bg: Option<&str>,
    cursor: Option<&str>,
) -> ConfiguredThemeReport {
    let resolve_or = |s: Option<&str>, default: [u8; 3]| -> (u8, u8, u8) {
        let [r, g, b] = s.and_then(parse_hex_color).unwrap_or(default);
        (r, g, b)
    };
    let cursor = cursor.and_then(parse_hex_color).map(|[r, g, b]| (r, g, b));
    (
        Some(resolve_or(fg, DEFAULT_FG_SRGB)),
        Some(resolve_or(bg, DEFAULT_BG_SRGB)),
        cursor,
    )
}

/// The palette slots the client reports so an `OSC 4 ; n ; ?` query
/// answers with the painted color: exactly the entries
/// [`Theme::with_palette`] applies, a malformed one left out as it is
/// left at the xterm default there.
#[must_use]
pub fn configured_palette_report(palette: &BTreeMap<u8, String>) -> BTreeMap<u8, (u8, u8, u8)> {
    palette
        .iter()
        .filter_map(|(&i, s)| parse_hex_color(s).map(|rgb| (i, rgb.into())))
        .collect()
}

impl Theme {
    #[must_use]
    pub fn with_overrides(fg: Option<&str>, bg: Option<&str>) -> Self {
        let mut theme = Self::default();
        if let Some(s) = fg {
            if let Some(rgb) = parse_hex_color(s) {
                theme.fg = srgb_to_linear_rgba(rgb, 1.0);
            } else {
                warn!(value = s, "theme.foreground is not #rrggbb; using default");
            }
        }
        if let Some(s) = bg {
            if let Some(rgb) = parse_hex_color(s) {
                theme.bg = srgb_to_linear_rgba(rgb, 1.0);
            } else {
                warn!(value = s, "theme.background is not #rrggbb; using default");
            }
        }
        theme
    }

    #[must_use]
    pub fn with_cursor(mut self, cursor: Option<&str>) -> Self {
        if let Some(s) = cursor {
            if let Some(rgb) = parse_hex_color(s) {
                self.cursor = Some(srgb_to_linear_rgba(rgb, 1.0));
            } else {
                warn!(
                    value = s,
                    "cursor.color is not #rrggbb; using reverse video"
                );
            }
        }
        self
    }

    #[must_use]
    pub fn with_palette(mut self, palette: &BTreeMap<u8, String>) -> Self {
        for (&i, s) in palette {
            if let Some(rgb) = parse_hex_color(s) {
                self.palette[usize::from(i)] = Some(rgb);
            } else if let Some(name) = PALETTE_NAMES.get(usize::from(i)) {
                warn!(value = %s, slot = name, "theme.palette.{name} is not #rrggbb; using default");
            } else {
                warn!(value = %s, slot = i, "theme.palette.indexed.{i} is not #rrggbb; using default");
            }
        }
        self
    }
}

/// `overrides` is indexed by [`ThemeChannel`]. `palette` is the OSC 4
/// layer and wins over the configured `theme.palette` entry.
#[must_use]
pub fn effective_theme(
    base: &Theme,
    overrides: &[Option<[u8; 3]>; 3],
    palette: &[Option<[u8; 3]>; 256],
) -> Theme {
    let mut t = *base;
    for (slot, over) in t.palette.iter_mut().zip(palette.iter()) {
        if over.is_some() {
            *slot = *over;
        }
    }
    if let Some(rgb) = overrides[ThemeChannel::Foreground as usize] {
        t.fg = srgb_to_linear_rgba(rgb, 1.0);
    }
    if let Some(rgb) = overrides[ThemeChannel::Background as usize] {
        // Keeps the base alpha (the configured `window.opacity`): an
        // `OSC 11` must not make a translucent terminal opaque.
        t.bg = srgb_to_linear_rgba(rgb, base.bg[3]);
    }
    if let Some(rgb) = overrides[ThemeChannel::Cursor as usize] {
        t.cursor = Some(srgb_to_linear_rgba(rgb, 1.0));
    }
    t
}

/// The renderer's theme inputs as unparsed config strings.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ThemeConfig {
    pub fg: Option<String>,
    pub bg: Option<String>,
    /// Sparse `[theme.palette]` overrides by index; absent indices keep
    /// the xterm baseline.
    pub palette: BTreeMap<u8, String>,
    /// `cursor.color`; `None` keeps the reverse-video cursor.
    pub cursor: Option<String>,
    /// `window.opacity`, `0.0..=1.0`; `None` and `Some(1.0)` keep the
    /// opaque surface.
    pub background_opacity: Option<f32>,
    /// `theme.minimum_contrast`; `None` leaves colors as resolved.
    pub minimum_contrast: Option<f32>,
}

impl Theme {
    #[must_use]
    pub fn from_config(cfg: &ThemeConfig) -> Self {
        let mut theme = Self::with_overrides(cfg.fg.as_deref(), cfg.bg.as_deref())
            .with_palette(&cfg.palette)
            .with_cursor(cfg.cursor.as_deref());
        // Only the default background (and the letterbox clear) carries
        // the opacity; a cell with an explicit bg stays at alpha 1.0,
        // kitty's `background_opacity` model.
        if let Some(a) = cfg.background_opacity {
            theme.bg[3] = a.clamp(0.0, 1.0);
        }
        if let Some(ratio) = cfg.minimum_contrast {
            theme.minimum_contrast = ratio.clamp(1.0, MAX_CONTRAST_RATIO);
        }
        theme
    }
}

/// The configured theme with the session's runtime color state layered
/// on top: `OSC 10` / `11` / `12` channels, `OSC 4` palette slots, and
/// DECSCNM.
#[derive(Debug, Clone)]
pub struct ThemeState {
    base: Theme,
    /// Indexed by `ThemeChannel as usize`; `None` keeps the configured
    /// value.
    channels: [Option<[u8; 3]>; 3],
    palette: Box<[Option<[u8; 3]>; 256]>,
    reverse_video: bool,
    output: BgAlpha,
    resolved: ResolvedTheme,
}

/// How the resolved default background carries its alpha into the
/// target the cell pass draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgAlpha {
    /// The target's alpha is ignored: the background resolves at alpha
    /// 1 whatever the configured opacity.
    Opaque,
    Straight,
    /// Premultiplied on the sRGB encoding, which is what an OS
    /// compositor blends.
    PremultipliedSrgb,
    /// Premultiplied in linear light, the representation a
    /// post-process chain works in.
    PremultipliedLinear,
}

impl ThemeState {
    #[must_use]
    pub fn new(theme: &Theme, output: BgAlpha) -> Self {
        let mut state = Self {
            base: *theme,
            channels: [None; 3],
            palette: Box::new([None; 256]),
            reverse_video: false,
            output,
            resolved: ResolvedTheme::new(theme),
        };
        state.refresh();
        state
    }

    /// Retargets the resolved default background. `false` when nothing
    /// changed, so a caller caching colors resolved from
    /// [`Self::resolved`] knows whether to drop them.
    pub fn set_output(&mut self, output: BgAlpha) -> bool {
        if self.output == output {
            return false;
        }
        self.output = output;
        self.refresh();
        true
    }

    /// A config reload: runtime overrides stay in force over the new base.
    pub fn set_theme(&mut self, theme: &Theme) {
        self.base = *theme;
        self.refresh();
    }

    pub fn apply_channel_override(&mut self, channel: ThemeChannel, rgb: Option<(u8, u8, u8)>) {
        self.channels[channel as usize] = rgb.map(<[u8; 3]>::from);
        self.refresh();
    }

    pub fn apply_palette_override(&mut self, index: u8, rgb: Option<(u8, u8, u8)>) {
        self.palette[usize::from(index)] = rgb.map(<[u8; 3]>::from);
        self.refresh();
    }

    /// Bare `OSC 104`. The `OSC 10` / `11` / `12` channels stay: xterm's
    /// `OSC 104` addresses the indexed palette alone, and their reset is
    /// `OSC 110` / `111` / `112`.
    pub fn reset_palette_overrides(&mut self) {
        *self.palette = [None; 256];
        self.refresh();
    }

    /// Called at the start of each rehydrate: the burst replays only the
    /// overrides in force, so it cannot unset the previous session's.
    pub fn reset_session_colors(&mut self) {
        self.channels = [None; 3];
        *self.palette = [None; 256];
        self.refresh();
    }

    /// Leaves [`Self::resolved`] untouched: reverse video is applied per
    /// cell at paint time.
    pub const fn set_reverse_video(&mut self, on: bool) {
        self.reverse_video = on;
    }

    #[must_use]
    pub const fn resolved(&self) -> &ResolvedTheme {
        &self.resolved
    }

    #[must_use]
    pub const fn reverse_video(&self) -> bool {
        self.reverse_video
    }

    #[must_use]
    pub const fn clear_rgba(&self) -> [f32; 4] {
        self.resolved.clear_color(self.reverse_video)
    }

    fn refresh(&mut self) {
        let mut theme = effective_theme(&self.base, &self.channels, &self.palette);
        if self.output == BgAlpha::Opaque {
            theme.bg[3] = 1.0;
        }
        self.resolved = resolve_for_surface(&theme, self.output);
    }
}

/// Only `bg` is touched: everything else is alpha 1.0. The sRGB product
/// is taken on the encoding the compositor blends in
/// (`docs/explanation/rendering/pipeline.md` "`window.opacity` is
/// background opacity").
#[must_use]
fn premultiplied_bg(mut theme: Theme, output: BgAlpha) -> Theme {
    let a = theme.bg[3];
    match output {
        BgAlpha::Opaque | BgAlpha::Straight => {}
        BgAlpha::PremultipliedSrgb => {
            for c in &mut theme.bg[..3] {
                *c = srgb_to_linear(linear_to_srgb(*c) * a);
            }
        }
        BgAlpha::PremultipliedLinear => {
            for c in &mut theme.bg[..3] {
                *c *= a;
            }
        }
    }
    theme
}

fn resolve_for_surface(theme: &Theme, output: BgAlpha) -> ResolvedTheme {
    ResolvedTheme::new(&premultiplied_bg(*theme, output)).with_straight_bg(theme.bg)
}

/// Painted on cells holding UAX #9 explicit-formatting characters so a
/// Trojan-Source attack (CVE-2021-42574) cannot hide. Hard-coded: a
/// security signal, not a theming choice.
pub const BIDI_MARKER_BG: [f32; 4] = [1.0, 1.0, 0.0, 1.0];

pub const BIDI_MARKER_FG: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Selection background. This and the chrome colors below are
/// precomputed because `powf` is not `const`; each is pinned to its
/// source hex by `precomputed_chrome_colors_match_srgb_to_linear_of_their_source_hex`.
/// Source `#335588`.
pub const SELECTION_BG: [f32; 4] = [0.033_104_762, 0.090_841_77, 0.246_201_36, 1.0];

/// IME pre-edit background; distinct from [`SELECTION_BG`] so an
/// adjacent selection and pre-edit do not blur together. Source
/// `#224477`.
pub const PREEDIT_BG: [f32; 4] = [0.015_996_292, 0.057_805_434, 0.184_474_99, 1.0];

/// OSC 8 hyperlink underline. Source `#6ca6ff`.
pub const LINK_UNDERLINE: [f32; 4] = [0.149_959_8, 0.381_326_1, 1.0, 1.0];

/// Scrollback indicator track, painted only while `viewport > 0`.
/// Source `#1d1d1d`.
pub const SCROLLBAR_TRACK: [f32; 4] = [0.012_286_488, 0.012_286_488, 0.012_286_488, 1.0];

/// Scrollback indicator thumb. Source `#5a5a5a`.
pub const SCROLLBAR_THUMB: [f32; 4] = [0.102_241_73, 0.102_241_73, 0.102_241_73, 1.0];

/// Search-match background, muted against [`SEARCH_CURRENT_BG`].
/// Source `#554422`.
pub const SEARCH_MATCH_BG: [f32; 4] = [0.090_841_77, 0.057_805_434, 0.015_996_292, 1.0];

/// The n/N-focused search match. Source `#cc7722`.
pub const SEARCH_CURRENT_BG: [f32; 4] = [0.603_827_4, 0.184_474_99, 0.015_996_292, 1.0];

/// Search bar; distinct from [`SCROLLBAR_TRACK`] so the two bands of
/// chrome stay separable. Source `#2a2a2a`.
pub const SEARCH_BAR_BG: [f32; 4] = [0.023_153_365, 0.023_153_365, 0.023_153_365, 1.0];

/// Confirmation bar; distinct from [`SEARCH_BAR_BG`] so the two bottom
/// bars cannot be mistaken for each other. Source `#552222`.
pub const CONFIRM_BAR_BG: [f32; 4] = [0.090_841_77, 0.015_996_292, 0.015_996_292, 1.0];

/// In SGR-index order.
pub const PALETTE_NAMES: [&str; 16] = [
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "bright_black",
    "bright_red",
    "bright_green",
    "bright_yellow",
    "bright_blue",
    "bright_magenta",
    "bright_cyan",
    "bright_white",
];

#[must_use]
pub fn parse_hex_color(s: &str) -> Option<[u8; 3]> {
    let bytes = s.as_bytes();
    if bytes.first().copied() != Some(b'#') {
        return None;
    }
    match bytes.len() {
        7 => {
            let r = hex_byte(bytes[1], bytes[2])?;
            let g = hex_byte(bytes[3], bytes[4])?;
            let b = hex_byte(bytes[5], bytes[6])?;
            Some([r, g, b])
        }
        _ => None,
    }
}

const fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let Some(h) = hex_nibble(hi) else { return None };
    let Some(l) = hex_nibble(lo) else { return None };
    Some((h << 4) | l)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub const XTERM_PALETTE: [[u8; 3]; 16] = {
    let mut table = [[0u8; 3]; 16];
    let mut i = 0usize;
    while i < table.len() {
        table[i] = xterm_256(i as u8);
        i += 1;
    }
    table
};

/// IEC 61966-2-1 sRGB → linear conversion for one component.
#[must_use]
pub fn srgb_byte_to_linear(component: u8) -> f32 {
    srgb_to_linear(f32::from(component) / 255.0)
}

/// The IEC 61966-2-1 decoding curve over `0.0..=1.0`.
#[must_use]
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The inverse of [`srgb_to_linear`] over `0.0..=1.0`.
#[must_use]
pub fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055f32.mul_add(c.powf(1.0 / 2.4), -0.055)
    }
}

#[must_use]
pub fn srgb_to_linear_rgba(srgb: [u8; 3], alpha: f32) -> [f32; 4] {
    [
        srgb_byte_to_linear(srgb[0]),
        srgb_byte_to_linear(srgb[1]),
        srgb_byte_to_linear(srgb[2]),
        alpha,
    ]
}

/// The inverse of [`srgb_byte_to_linear`], for a client that writes
/// colors into an sRGB-encoded surface itself (a DOM style).
#[must_use]
pub fn linear_to_srgb_byte(component: f32) -> u8 {
    (linear_to_srgb(component.clamp(0.0, 1.0)) * 255.0).round() as u8
}

/// Alpha is coverage, not light, so it scales without the transfer curve.
#[must_use]
pub fn linear_rgba_to_srgb8(linear: [f32; 4]) -> [u8; 4] {
    [
        linear_to_srgb_byte(linear[0]),
        linear_to_srgb_byte(linear[1]),
        linear_to_srgb_byte(linear[2]),
        (linear[3].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Every color a cell walk can ask for, linearized once per theme
/// change: resolving at cell time costs a `powf` per channel per cell
/// per frame.
#[derive(Debug, Clone)]
pub struct ResolvedTheme {
    pub fg: [f32; 4],
    pub bg: [f32; 4],
    pub cursor: Option<[f32; 4]>,
    pub palette: [[f32; 4]; 256],
    pub minimum_contrast: f32,
    straight_bg: [f32; 4],
    srgb_linear: [f32; 256],
}

impl ResolvedTheme {
    #[must_use]
    pub fn new(base: &Theme) -> Self {
        let mut srgb_linear = [0.0f32; 256];
        for (byte, slot) in srgb_linear.iter_mut().enumerate() {
            *slot = srgb_byte_to_linear(byte as u8);
        }
        let mut palette = [[0.0f32; 4]; 256];
        for (index, slot) in palette.iter_mut().enumerate() {
            let rgb = base.palette[index].unwrap_or_else(|| xterm_256(index as u8));
            *slot = [
                srgb_linear[usize::from(rgb[0])],
                srgb_linear[usize::from(rgb[1])],
                srgb_linear[usize::from(rgb[2])],
                1.0,
            ];
        }
        Self {
            fg: base.fg,
            bg: base.bg,
            cursor: base.cursor,
            palette,
            minimum_contrast: base.minimum_contrast,
            straight_bg: base.bg,
            srgb_linear,
        }
    }

    /// Names the straight-alpha color a premultiplied `bg` was made
    /// from: contrast is judged against the color the user configured,
    /// and a fully transparent `bg` premultiplies to black.
    #[must_use]
    pub const fn with_straight_bg(mut self, straight_bg: [f32; 4]) -> Self {
        self.straight_bg = straight_bg;
        self
    }

    /// What a frame starts as. Under DECSCNM the letterbox takes the
    /// theme foreground too, or a padding strip frames the reversed
    /// screen in a visible border. The alpha stays the background's:
    /// `window.opacity` is a window property, not part of the color `?5`
    /// swaps.
    #[must_use]
    pub const fn clear_color(&self, reverse_video: bool) -> [f32; 4] {
        let rgb = if reverse_video { self.fg } else { self.bg };
        [rgb[0], rgb[1], rgb[2], self.bg[3]]
    }

    /// The default background as configured, before any
    /// premultiplication for the target.
    #[must_use]
    pub const fn straight_bg(&self) -> [f32; 4] {
        self.straight_bg
    }

    /// The color `bg` is judged against for contrast: the straight
    /// default background where `bg` is the default background.
    #[must_use]
    #[allow(
        clippy::float_cmp,
        reason = "identity with the theme's own bg value, not a numeric closeness test"
    )]
    pub fn contrast_ground(&self, bg: [f32; 4]) -> [f32; 4] {
        if bg == self.bg { self.straight_bg } else { bg }
    }

    fn linear_rgb(&self, rgb: [u8; 3]) -> [f32; 4] {
        [
            self.srgb_linear[usize::from(rgb[0])],
            self.srgb_linear[usize::from(rgb[1])],
            self.srgb_linear[usize::from(rgb[2])],
            1.0,
        ]
    }
}

#[must_use]
pub fn resolve_fg(color: Color, theme: &ResolvedTheme) -> [f32; 4] {
    resolve(color, theme, theme.fg)
}

#[must_use]
pub fn resolve_bg(color: Color, theme: &ResolvedTheme) -> [f32; 4] {
    resolve(color, theme, theme.bg)
}

fn resolve(color: Color, theme: &ResolvedTheme, theme_default: [f32; 4]) -> [f32; 4] {
    match color {
        Color::Default => theme_default,
        Color::Indexed(i) => theme.palette[usize::from(i)],
        Color::Rgb(r, g, b) => theme.linear_rgb([r, g, b]),
    }
}

/// Array-shaped view of [`felis_grid::default_palette_color`], which
/// owns the table: the grid answers `OSC 4` queries from it, so a
/// second copy here would let a queried color and the painted one
/// disagree.
#[must_use]
// The lint's `.into()` is not const, and const is what lets
// `XTERM_PALETTE` project from this instead of being a second table.
#[allow(clippy::tuple_array_conversions)]
pub const fn xterm_256(index: u8) -> [u8; 3] {
    let (r, g, b) = felis_grid::default_palette_color(index);
    [r, g, b]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::float_cmp)]

    use super::*;

    const NO_PALETTE: [Option<[u8; 3]>; 256] = [None; 256];

    fn approx(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn srgb_zero_is_linear_zero() {
        assert!((srgb_byte_to_linear(0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn srgb_max_is_linear_one() {
        assert!((srgb_byte_to_linear(255) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn linear_to_srgb_byte_inverts_srgb_byte_to_linear_for_every_byte() {
        for byte in 0..=u8::MAX {
            assert_eq!(linear_to_srgb_byte(srgb_byte_to_linear(byte)), byte);
        }
    }

    #[test]
    fn linear_rgba_to_srgb8_encodes_color_and_scales_alpha() {
        let linear = srgb_to_linear_rgba([0x12, 0x80, 0xFE], 0.5);
        assert_eq!(linear_rgba_to_srgb8(linear), [0x12, 0x80, 0xFE, 128]);
    }

    #[test]
    fn srgb_low_uses_linear_segment() {
        let c8 = 4u8;
        let expected = (f32::from(c8) / 255.0) / 12.92;
        assert!((srgb_byte_to_linear(c8) - expected).abs() < 1e-6);
    }

    #[test]
    fn default_color_uses_theme() {
        let theme = ResolvedTheme::new(&Theme::default());
        assert_eq!(resolve_fg(Color::Default, &theme), theme.fg);
        assert_eq!(resolve_bg(Color::Default, &theme), theme.bg);
    }

    #[test]
    fn cube_index_uses_the_xterm_ramp() {
        assert_eq!(xterm_256(196), [255, 0, 0]);
        assert_eq!(xterm_256(21), [0, 0, 255]);
        assert_eq!(xterm_256(16), [0, 0, 0]);
        assert_eq!(xterm_256(231), [255, 255, 255]);
    }

    #[test]
    fn grayscale_index_steps_evenly() {
        assert_eq!(xterm_256(232), [8, 8, 8]);
        assert_eq!(xterm_256(255), [238, 238, 238]);
    }

    #[test]
    fn xterm_first_16_match_the_legacy_table() {
        // Literal pins too, so a changed table row fails, not just a
        // broken projection.
        for i in 0..16u8 {
            assert_eq!(xterm_256(i), XTERM_PALETTE[usize::from(i)]);
        }
        assert_eq!(xterm_256(0), [0, 0, 0]);
        assert_eq!(xterm_256(1), [205, 0, 0]);
        assert_eq!(xterm_256(7), [229, 229, 229]);
        assert_eq!(xterm_256(8), [127, 127, 127]);
        assert_eq!(xterm_256(12), [92, 92, 255]);
        assert_eq!(xterm_256(15), [255, 255, 255]);
    }

    #[test]
    fn resolved_theme_tables_match_the_per_call_transform_bit_for_bit() {
        let overrides = BTreeMap::from([(1u8, "#ff5555".to_owned())]);
        let theme = ResolvedTheme::new(&Theme::default().with_palette(&overrides));
        for index in 0..=255u8 {
            let srgb = if index == 1 {
                [0xFF, 0x55, 0x55]
            } else {
                xterm_256(index)
            };
            assert_eq!(
                resolve_fg(Color::Indexed(index), &theme),
                srgb_to_linear_rgba(srgb, 1.0),
            );
            assert_eq!(
                resolve_bg(Color::Indexed(index), &theme),
                srgb_to_linear_rgba(srgb, 1.0),
            );
            let rgb = [index, index / 2, !index];
            assert_eq!(
                resolve_fg(Color::Rgb(rgb[0], rgb[1], rgb[2]), &theme),
                srgb_to_linear_rgba(rgb, 1.0),
            );
        }
    }

    fn assert_const_matches_hex(label: &str, computed: [f32; 4], hex: [u8; 3]) {
        let from_bytes = srgb_to_linear_rgba(hex, 1.0);
        for (a, b) in computed.iter().zip(from_bytes.iter()) {
            assert!(
                (a - b).abs() < 1e-3,
                "{label}: drift: precomputed {computed:?} vs computed {from_bytes:?}",
            );
        }
    }

    #[test]
    fn precomputed_chrome_colors_match_srgb_to_linear_of_their_source_hex() {
        for (label, computed, hex) in [
            ("LINK_UNDERLINE", LINK_UNDERLINE, [0x6c, 0xa6, 0xff]),
            ("PREEDIT_BG", PREEDIT_BG, [0x22, 0x44, 0x77]),
            ("SELECTION_BG", SELECTION_BG, [0x33, 0x55, 0x88]),
            ("SCROLLBAR_TRACK", SCROLLBAR_TRACK, [0x1d, 0x1d, 0x1d]),
            ("SCROLLBAR_THUMB", SCROLLBAR_THUMB, [0x5a, 0x5a, 0x5a]),
            ("SEARCH_MATCH_BG", SEARCH_MATCH_BG, [0x55, 0x44, 0x22]),
            ("SEARCH_CURRENT_BG", SEARCH_CURRENT_BG, [0xcc, 0x77, 0x22]),
            ("SEARCH_BAR_BG", SEARCH_BAR_BG, [0x2a, 0x2a, 0x2a]),
            ("CONFIRM_BAR_BG", CONFIRM_BAR_BG, [0x55, 0x22, 0x22]),
        ] {
            assert_const_matches_hex(label, computed, hex);
        }
    }

    #[test]
    fn configured_report_falls_back_to_renderer_defaults_when_unset() {
        // fg / bg must report the painted defaults, not `None`: else the
        // daemon falls back to xterm white and a background detector
        // flips to a light scheme.
        let (fg, bg, cursor) = configured_theme_report(None, None, None);
        assert_eq!(fg, Some((0xE5, 0xE5, 0xE5)));
        assert_eq!(bg, Some((0x0D, 0x0D, 0x12)));
        assert_eq!(cursor, None);
    }

    #[test]
    fn configured_report_uses_each_configured_color() {
        let (fg, bg, cursor) =
            configured_theme_report(Some("#102030"), Some("#abcdef"), Some("#ffaa00"));
        assert_eq!(fg, Some((0x10, 0x20, 0x30)));
        assert_eq!(bg, Some((0xAB, 0xCD, 0xEF)));
        assert_eq!(cursor, Some((0xFF, 0xAA, 0x00)));
    }

    #[test]
    fn configured_report_malformed_fg_bg_fall_back_to_defaults() {
        let (fg, bg, cursor) =
            configured_theme_report(Some("not-a-color"), Some("xyz"), Some("nope"));
        assert_eq!(fg, Some((0xE5, 0xE5, 0xE5)));
        assert_eq!(bg, Some((0x0D, 0x0D, 0x12)));
        assert_eq!(cursor, None);
    }

    #[test]
    fn configured_palette_report_is_the_painted_palette() {
        let config = BTreeMap::from([
            (1, "#ff5555".to_owned()),
            (17, "#5e81ac".to_owned()),
            (18, "not-a-color".to_owned()),
        ]);
        let painted = Theme::default().with_palette(&config).palette;
        let reported = configured_palette_report(&config);
        for index in 0..=u8::MAX {
            assert_eq!(
                reported.get(&index).map(|&rgb| <[u8; 3]>::from(rgb)),
                painted[usize::from(index)],
                "slot {index}",
            );
        }
    }

    #[test]
    fn configured_report_defaults_match_theme_default_linear() {
        let t = Theme::default();
        assert_eq!(srgb_to_linear_rgba(DEFAULT_FG_SRGB, 1.0), t.fg);
        assert_eq!(srgb_to_linear_rgba(DEFAULT_BG_SRGB, 1.0), t.bg);
    }

    #[test]
    fn parse_hex_color_rejects_malformed() {
        assert_eq!(parse_hex_color(""), None);
        assert_eq!(parse_hex_color("abcdef"), None, "missing #");
        assert_eq!(parse_hex_color("#ab"), None, "too short");
        assert_eq!(parse_hex_color("#abc"), None, "CSS shorthand not accepted");
        assert_eq!(parse_hex_color("#abcd"), None, "4 digits not supported");
        assert_eq!(parse_hex_color("#abcde"), None, "5 digits not supported");
        assert_eq!(parse_hex_color("#abcdefab"), None, "alpha not supported");
        assert_eq!(parse_hex_color("#zzzzzz"), None, "non-hex digits");
        assert_eq!(parse_hex_color("#abcde "), None, "trailing space");
    }

    #[test]
    fn theme_with_overrides_overlays_only_provided_channels() {
        let theme = Theme::with_overrides(Some("#ff0000"), None);
        let expected_fg = srgb_to_linear_rgba([0xFF, 0, 0], 1.0);
        assert!(approx(theme.fg, expected_fg));
        assert!(approx(theme.bg, Theme::default().bg));
    }

    #[test]
    fn theme_with_overrides_falls_back_on_malformed_string() {
        let theme = Theme::with_overrides(Some("not-a-color"), Some("#101010"));
        assert!(approx(theme.fg, Theme::default().fg));
        assert!(approx(
            theme.bg,
            srgb_to_linear_rgba([0x10, 0x10, 0x10], 1.0)
        ));
    }

    #[test]
    fn with_cursor_some_valid_hex_stores_linear_rgba() {
        let theme = Theme::default().with_cursor(Some("#ffaa00"));
        let expected = srgb_to_linear_rgba([0xFF, 0xAA, 0x00], 1.0);
        assert_eq!(theme.cursor, Some(expected));
    }

    #[test]
    fn with_cursor_none_keeps_reverse_video_default() {
        let theme = Theme::default().with_cursor(None);
        assert_eq!(theme.cursor, None);
    }

    #[test]
    fn with_cursor_malformed_string_falls_back_to_none() {
        let theme = Theme::default().with_cursor(Some("not-a-color"));
        assert_eq!(theme.cursor, None);
    }

    #[test]
    fn with_cursor_overwrites_a_previously_set_cursor() {
        let theme = Theme::default()
            .with_cursor(Some("#ffaa00"))
            .with_cursor(Some("#00ff00"));
        let expected = srgb_to_linear_rgba([0x00, 0xFF, 0x00], 1.0);
        assert_eq!(theme.cursor, Some(expected));
    }

    #[test]
    fn theme_palette_default_is_all_none() {
        let theme = Theme::default();
        for slot in theme.palette {
            assert!(slot.is_none());
        }
    }

    #[test]
    fn with_palette_overrides_slot_one_for_resolve_indexed() {
        let overrides = BTreeMap::from([(1u8, "#ff5555".to_owned())]);
        let theme = ResolvedTheme::new(&Theme::default().with_palette(&overrides));
        let expected = srgb_to_linear_rgba([0xFF, 0x55, 0x55], 1.0);
        assert!(approx(resolve_fg(Color::Indexed(1), &theme), expected));
        let xterm_green = srgb_to_linear_rgba(XTERM_PALETTE[2], 1.0);
        assert!(approx(resolve_fg(Color::Indexed(2), &theme), xterm_green));
    }

    #[test]
    fn with_palette_overrides_extended_cube_index() {
        let overrides = BTreeMap::from([(16u8, "#d08770".to_owned())]);
        let theme = ResolvedTheme::new(&Theme::default().with_palette(&overrides));
        let expected = srgb_to_linear_rgba([0xD0, 0x87, 0x70], 1.0);
        assert!(approx(resolve_fg(Color::Indexed(16), &theme), expected));
        let xterm_200 = srgb_to_linear_rgba(xterm_256(200), 1.0);
        assert!(approx(resolve_fg(Color::Indexed(200), &theme), xterm_200));
    }

    #[test]
    fn malformed_palette_entry_keeps_xterm_default() {
        let overrides = BTreeMap::from([(1u8, "not-a-color".to_owned())]);
        let theme = ResolvedTheme::new(&Theme::default().with_palette(&overrides));
        let xterm_red = srgb_to_linear_rgba(XTERM_PALETTE[1], 1.0);
        assert!(approx(resolve_fg(Color::Indexed(1), &theme), xterm_red));
    }

    #[test]
    fn palette_names_match_sgr_order() {
        assert_eq!(PALETTE_NAMES[0], "black");
        assert_eq!(PALETTE_NAMES[7], "white");
        assert_eq!(PALETTE_NAMES[8], "bright_black");
        assert_eq!(PALETTE_NAMES[15], "bright_white");
    }

    #[test]
    fn effective_theme_with_no_overrides_equals_base() {
        let base = Theme::default();
        let eff = effective_theme(&base, &[None; 3], &NO_PALETTE);
        assert!(approx(eff.fg, base.fg));
        assert!(approx(eff.bg, base.bg));
        assert_eq!(eff.cursor, base.cursor);
    }

    #[test]
    fn effective_theme_lifts_each_channel_independently() {
        let base = Theme::default();
        let mut overrides = [None; 3];

        overrides[ThemeChannel::Foreground as usize] = Some([0xAB, 0x00, 0x00]);
        let eff = effective_theme(&base, &overrides, &NO_PALETTE);
        assert!(approx(eff.fg, srgb_to_linear_rgba([0xAB, 0x00, 0x00], 1.0)));
        assert!(approx(eff.bg, base.bg));
        assert_eq!(eff.cursor, None);

        overrides = [None; 3];
        overrides[ThemeChannel::Background as usize] = Some([0x00, 0xCD, 0x00]);
        let eff = effective_theme(&base, &overrides, &NO_PALETTE);
        assert!(approx(eff.fg, base.fg));
        assert!(approx(eff.bg, srgb_to_linear_rgba([0x00, 0xCD, 0x00], 1.0)));

        overrides = [None; 3];
        overrides[ThemeChannel::Cursor as usize] = Some([0x00, 0x00, 0xEF]);
        let eff = effective_theme(&base, &overrides, &NO_PALETTE);
        assert_eq!(
            eff.cursor,
            Some(srgb_to_linear_rgba([0x00, 0x00, 0xEF], 1.0))
        );
    }

    #[test]
    fn effective_theme_bg_override_keeps_configured_opacity() {
        let base = Theme {
            bg: srgb_to_linear_rgba(DEFAULT_BG_SRGB, 0.8),
            ..Theme::default()
        };
        let mut overrides = [None; 3];
        overrides[ThemeChannel::Background as usize] = Some([0x00, 0xCD, 0x00]);
        let eff = effective_theme(&base, &overrides, &NO_PALETTE);
        assert!(
            (eff.bg[3] - 0.8).abs() < 1e-6,
            "opacity must survive OSC 11"
        );
        let want = srgb_to_linear_rgba([0x00, 0xCD, 0x00], 0.8);
        assert!(approx(eff.bg, want));
    }

    #[test]
    fn effective_theme_runtime_cursor_overrides_configured_cursor() {
        let base = Theme {
            cursor: Some([0.1, 0.1, 0.1, 1.0]),
            ..Theme::default()
        };
        let mut overrides = [None; 3];
        overrides[ThemeChannel::Cursor as usize] = Some([0xFF, 0xAA, 0x00]);
        let eff = effective_theme(&base, &overrides, &NO_PALETTE);
        assert_eq!(
            eff.cursor,
            Some(srgb_to_linear_rgba([0xFF, 0xAA, 0x00], 1.0))
        );
    }

    /// The `OSC 4 ; idx ; ?` reply (daemon, from grid state) and the
    /// painted color (client, from the override layer) must agree.
    #[test]
    fn osc_4_query_reply_and_the_painted_color_agree() {
        use felis_grid::{Grid, PtyEffect};

        let mut grid = Grid::new(2, 4);
        felis_vt::Parser::new().advance(&mut grid, b"\x1b]4;3;#aabbcc\x1b\\\x1b]4;3;?\x1b\\");

        let reply = grid
            .take_pty_effects()
            .into_iter()
            .find_map(|e| match e {
                PtyEffect::Response(bytes) => Some(bytes),
                _ => None,
            })
            .expect("OSC 4 ? enqueues a reply");
        assert_eq!(
            std::str::from_utf8(&reply).unwrap(),
            "\x1b]4;3;rgb:aaaa/bbbb/cccc\x1b\\"
        );

        let mut runtime = NO_PALETTE;
        let deltas = grid.take_palette_dirty();
        assert!(!deltas.reset_all);
        for entry in deltas.entries {
            runtime[usize::from(entry.index)] = entry.rgb.map(<[u8; 3]>::from);
        }
        let theme = ResolvedTheme::new(&effective_theme(&Theme::default(), &[None; 3], &runtime));
        assert!(approx(
            resolve_fg(Color::Indexed(3), &theme),
            srgb_to_linear_rgba([0xAA, 0xBB, 0xCC], 1.0),
        ));
    }

    #[test]
    fn osc_4_layer_wins_over_config_and_falls_back_to_it_on_reset() {
        let mut base = Theme::default();
        base.palette[3] = Some([0x11, 0x22, 0x33]);

        let mut runtime = NO_PALETTE;
        runtime[3] = Some([0xAA, 0xBB, 0xCC]);
        let with_override = ResolvedTheme::new(&effective_theme(&base, &[None; 3], &runtime));
        assert!(approx(
            resolve_fg(Color::Indexed(3), &with_override),
            srgb_to_linear_rgba([0xAA, 0xBB, 0xCC], 1.0),
        ));

        let after_reset = ResolvedTheme::new(&effective_theme(&base, &[None; 3], &NO_PALETTE));
        assert!(approx(
            resolve_fg(Color::Indexed(3), &after_reset),
            srgb_to_linear_rgba([0x11, 0x22, 0x33], 1.0),
        ));
    }

    #[test]
    fn theme_from_config_default_config_is_default_theme() {
        let theme = Theme::from_config(&ThemeConfig::default());
        let default = Theme::default();
        assert_eq!(theme.fg, default.fg);
        assert_eq!(theme.bg, default.bg);
        assert_eq!(theme.cursor, default.cursor);
        for slot in theme.palette {
            assert!(slot.is_none(), "default config touches no palette slot");
        }
    }

    #[test]
    fn theme_from_config_threads_fg_bg_cursor_and_palette_through() {
        let palette = BTreeMap::from([(1u8, "#ff5555".to_owned()), (12u8, "#5555ff".to_owned())]);
        let cfg = ThemeConfig {
            fg: Some("#cdcdcd".into()),
            bg: Some("#101010".into()),
            cursor: Some("#ffaa00".into()),
            palette,
            ..Default::default()
        };
        let theme = Theme::from_config(&cfg);
        assert_eq!(theme.fg, srgb_to_linear_rgba([0xCD, 0xCD, 0xCD], 1.0));
        assert_eq!(theme.bg, srgb_to_linear_rgba([0x10, 0x10, 0x10], 1.0));
        assert_eq!(
            theme.cursor,
            Some(srgb_to_linear_rgba([0xFF, 0xAA, 0x00], 1.0))
        );
        assert_eq!(theme.palette[1], Some([0xFF, 0x55, 0x55]));
        assert_eq!(theme.palette[12], Some([0x55, 0x55, 0xFF]));
        assert!(theme.palette[0].is_none());
        assert!(theme.palette[15].is_none());
    }

    #[test]
    fn theme_from_config_carries_background_opacity_into_bg_alpha() {
        let cfg = ThemeConfig {
            bg: Some("#101010".into()),
            background_opacity: Some(0.8),
            ..Default::default()
        };
        let theme = Theme::from_config(&cfg);
        let opaque = srgb_to_linear_rgba([0x10, 0x10, 0x10], 1.0);
        assert_eq!(
            [theme.bg[0], theme.bg[1], theme.bg[2]],
            [opaque[0], opaque[1], opaque[2]]
        );
        assert!((theme.bg[3] - 0.8).abs() < 1e-6);
        let unset = Theme::from_config(&ThemeConfig::default());
        assert_eq!(unset.bg[3], 1.0, "no opacity configured is fully opaque");
    }

    #[test]
    fn theme_from_config_clamps_out_of_range_opacity() {
        // The clamp here is the last line behind the client's
        // `clamped_opacity`.
        let low = Theme::from_config(&ThemeConfig {
            background_opacity: Some(-1.0),
            ..Default::default()
        });
        assert_eq!(low.bg[3], 0.0);
        let high = Theme::from_config(&ThemeConfig {
            background_opacity: Some(2.0),
            ..Default::default()
        });
        assert_eq!(high.bg[3], 1.0);
    }

    #[test]
    fn theme_from_config_clamps_minimum_contrast_into_the_wcag_range() {
        let ratio = |r: Option<f32>| {
            Theme::from_config(&ThemeConfig {
                minimum_contrast: r,
                ..Default::default()
            })
            .minimum_contrast
        };
        assert_eq!(ratio(None), 1.0);
        assert_eq!(ratio(Some(4.5)), 4.5);
        assert_eq!(ratio(Some(0.5)), 1.0);
        assert_eq!(ratio(Some(40.0)), MAX_CONTRAST_RATIO);
    }

    #[test]
    fn clear_color_mirrors_the_resolved_theme_background_alpha_included() {
        // Dropping the alpha to 1.0 would punch an opaque hole through a
        // translucent window's margins.
        let theme = Theme {
            bg: [0.25, 0.5, 0.75, 0.5],
            ..Theme::default()
        };
        assert_eq!(
            ThemeState::new(&theme, BgAlpha::Straight).clear_rgba(),
            [0.25, 0.5, 0.75, 0.5]
        );
        assert_eq!(
            ThemeState::new(&theme, BgAlpha::PremultipliedSrgb).clear_rgba(),
            premultiplied_bg(theme, BgAlpha::PremultipliedSrgb).bg
        );
    }

    #[test]
    fn clear_color_under_decscnm_takes_the_foreground_and_keeps_bg_alpha() {
        let theme = Theme {
            fg: [0.75, 0.5, 0.25, 1.0],
            bg: [0.125, 0.25, 0.375, 0.5],
            ..Theme::default()
        };
        let mut state = ThemeState::new(&theme, BgAlpha::Straight);
        state.set_reverse_video(true);
        assert!(state.reverse_video());
        assert_eq!(state.clear_rgba(), [0.75, 0.5, 0.25, 0.5]);
        state.set_reverse_video(false);
        assert_eq!(state.clear_rgba(), theme.bg);
    }

    #[test]
    fn premultiplied_bg_leaves_the_theme_alone_when_the_surface_is_straight() {
        let theme = Theme {
            bg: [0.4, 0.6, 0.8, 0.5],
            ..Theme::default()
        };
        assert_eq!(
            premultiplied_bg(theme, BgAlpha::Straight).bg,
            [0.4, 0.6, 0.8, 0.5]
        );
    }

    #[test]
    fn a_linear_premultiplied_bg_scales_the_linear_color_by_its_alpha() {
        let theme = Theme {
            bg: [0.4, 0.6, 0.8, 0.5],
            ..Theme::default()
        };
        assert!(approx(
            premultiplied_bg(theme, BgAlpha::PremultipliedLinear).bg,
            [0.2, 0.3, 0.4, 0.5],
        ));
        let state = ThemeState::new(&theme, BgAlpha::PremultipliedLinear);
        assert!(approx(
            state.resolved().contrast_ground(state.resolved().bg),
            theme.bg
        ));
    }

    /// `#faf4ed` at 0.8 must store `0.8 × 250, 244, 237`, or the window
    /// composites about 25 levels lighter than its configured color.
    #[test]
    fn premultiplied_bg_stores_the_scaled_srgb_bytes_of_a_light_theme() {
        let theme = Theme {
            bg: srgb_to_linear_rgba([0xfa, 0xf4, 0xed], 0.8),
            ..Theme::default()
        };
        let bg = premultiplied_bg(theme, BgAlpha::PremultipliedSrgb).bg;
        let stored = [bg[0], bg[1], bg[2]].map(linear_to_srgb_byte);
        assert_eq!(stored, [200, 195, 190]);
        assert_eq!(bg[3], 0.8);
    }

    #[test]
    fn premultiplied_bg_is_black_when_transparent_and_the_color_when_opaque() {
        let rgb = [0.0, 0.5, 1.0];
        let with_alpha = |a| Theme {
            bg: [rgb[0], rgb[1], rgb[2], a],
            ..Theme::default()
        };
        assert_eq!(
            premultiplied_bg(with_alpha(0.0), BgAlpha::PremultipliedSrgb).bg,
            [0.0; 4]
        );
        assert!(approx(
            premultiplied_bg(with_alpha(1.0), BgAlpha::PremultipliedSrgb).bg,
            [rgb[0], rgb[1], rgb[2], 1.0],
        ));
    }

    proptest::proptest! {
        #[test]
        fn premultiplied_bg_scales_the_srgb_encoding_by_alpha(
            rgb in proptest::array::uniform3(0.0f32..=1.0),
            a in 0.0f32..=1.0,
        ) {
            let theme = Theme { bg: [rgb[0], rgb[1], rgb[2], a], ..Theme::default() };
            let bg = premultiplied_bg(theme, BgAlpha::PremultipliedSrgb).bg;
            for (stored, straight) in bg[..3].iter().zip(rgb) {
                let want = linear_to_srgb(straight) * a;
                proptest::prop_assert!(
                    (linear_to_srgb(*stored) - want).abs() < 1e-5,
                    "{stored} encodes to {} instead of {want}", linear_to_srgb(*stored),
                );
            }
            proptest::prop_assert_eq!(bg[3], a);
        }
    }

    fn translucent_state() -> ThemeState {
        let theme = Theme {
            bg: srgb_to_linear_rgba(DEFAULT_BG_SRGB, 0.8),
            ..Theme::default()
        };
        ThemeState::new(&theme, BgAlpha::Straight)
    }

    #[test]
    fn osc_11_on_theme_state_keeps_the_configured_bg_alpha() {
        let mut state = translucent_state();
        state.apply_channel_override(ThemeChannel::Background, Some((0x00, 0xCD, 0x00)));
        let want = srgb_to_linear_rgba([0x00, 0xCD, 0x00], 0.8);
        assert!(approx(state.resolved().bg, want));
        assert!(approx(state.clear_rgba(), want));
    }

    #[test]
    fn an_opaque_output_resolves_the_translucent_bg_at_full_alpha() {
        let mut state = translucent_state();
        assert!(state.set_output(BgAlpha::Opaque));
        assert_eq!(state.resolved().bg[3], 1.0);
        assert_eq!(state.clear_rgba()[3], 1.0);
        assert!(!state.set_output(BgAlpha::Opaque), "same output: no change");
        assert!(state.set_output(BgAlpha::Straight));
        assert!(approx(state.clear_rgba(), translucent_state().clear_rgba()));
    }

    #[test]
    fn a_premultiplied_output_matches_a_state_built_premultiplied() {
        let theme = Theme {
            bg: srgb_to_linear_rgba(DEFAULT_BG_SRGB, 0.8),
            ..Theme::default()
        };
        let mut state = ThemeState::new(&theme, BgAlpha::Straight);
        state.apply_channel_override(ThemeChannel::Background, Some((0x00, 0xCD, 0x00)));
        assert!(state.set_output(BgAlpha::PremultipliedSrgb));
        let mut built = ThemeState::new(&theme, BgAlpha::PremultipliedSrgb);
        built.apply_channel_override(ThemeChannel::Background, Some((0x00, 0xCD, 0x00)));
        assert!(approx(state.resolved().bg, built.resolved().bg));
    }

    #[test]
    fn bare_osc_104_clears_palette_overrides_but_keeps_the_channel_ones() {
        let mut state = ThemeState::new(&Theme::default(), BgAlpha::Straight);
        state.apply_channel_override(ThemeChannel::Foreground, Some((0xAB, 0x00, 0x00)));
        state.apply_palette_override(3, Some((0xAA, 0xBB, 0xCC)));
        state.reset_palette_overrides();
        assert!(approx(
            state.resolved().palette[3],
            srgb_to_linear_rgba(xterm_256(3), 1.0),
        ));
        assert!(approx(
            state.resolved().fg,
            srgb_to_linear_rgba([0xAB, 0x00, 0x00], 1.0),
        ));
    }

    #[test]
    fn reset_session_colors_clears_channel_and_palette_overrides() {
        let mut state = ThemeState::new(&Theme::default(), BgAlpha::Straight);
        state.apply_channel_override(ThemeChannel::Foreground, Some((0xAB, 0x00, 0x00)));
        state.apply_channel_override(ThemeChannel::Cursor, Some((0x00, 0x00, 0xEF)));
        state.apply_palette_override(3, Some((0xAA, 0xBB, 0xCC)));
        state.reset_session_colors();
        let base = ResolvedTheme::new(&Theme::default());
        assert_eq!(state.resolved().fg, base.fg);
        assert_eq!(state.resolved().cursor, None);
        assert_eq!(state.resolved().palette[3], base.palette[3]);
    }

    #[test]
    fn reverse_video_clears_to_the_runtime_fg_with_the_bg_alpha() {
        let mut state = translucent_state();
        state.apply_channel_override(ThemeChannel::Foreground, Some((0xAB, 0x00, 0x00)));
        state.set_reverse_video(true);
        let fg = srgb_to_linear_rgba([0xAB, 0x00, 0x00], 1.0);
        assert!(approx(state.clear_rgba(), [fg[0], fg[1], fg[2], 0.8]));
    }

    #[test]
    fn a_config_reload_keeps_runtime_overrides_in_force() {
        let mut state = ThemeState::new(&Theme::default(), BgAlpha::Straight);
        state.apply_channel_override(ThemeChannel::Background, Some((0x00, 0xCD, 0x00)));
        state.apply_palette_override(3, Some((0xAA, 0xBB, 0xCC)));
        let mut reloaded = Theme::with_overrides(Some("#101010"), Some("#202020"));
        reloaded.bg[3] = 0.5;
        reloaded.palette[3] = Some([0x11, 0x22, 0x33]);
        reloaded.palette[4] = Some([0x44, 0x55, 0x66]);
        state.set_theme(&reloaded);
        let resolved = state.resolved();
        assert!(approx(
            resolved.fg,
            srgb_to_linear_rgba([0x10, 0x10, 0x10], 1.0)
        ));
        assert!(approx(
            resolved.bg,
            srgb_to_linear_rgba([0x00, 0xCD, 0x00], 0.5)
        ));
        assert!(approx(
            resolved.palette[3],
            srgb_to_linear_rgba([0xAA, 0xBB, 0xCC], 1.0)
        ));
        assert!(approx(
            resolved.palette[4],
            srgb_to_linear_rgba([0x44, 0x55, 0x66], 1.0)
        ));
    }

    proptest::proptest! {
        #[test]
        fn parse_hex_round_trips_any_rgb(r: u8, g: u8, b: u8) {
            let s = format!("#{r:02x}{g:02x}{b:02x}");
            let parsed = parse_hex_color(&s);
            proptest::prop_assert_eq!(parsed, Some([r, g, b]));
        }

        #[test]
        fn parse_hex_uppercase_round_trips(r: u8, g: u8, b: u8) {
            let s = format!("#{r:02X}{g:02X}{b:02X}");
            proptest::prop_assert_eq!(parse_hex_color(&s), Some([r, g, b]));
        }

        #[test]
        fn parse_hex_rejects_wrong_lengths(prefix in "[#]?", n in 0usize..8) {
            let body: String = (0..n).map(|i| (b'0' + (i as u8 % 10)) as char).collect();
            let candidate = format!("{prefix}{body}");
            let len = candidate.len();
            let starts_with_hash = candidate.starts_with('#');
            if !(starts_with_hash && len == 7) {
                proptest::prop_assert_eq!(parse_hex_color(&candidate), None);
            }
        }

        #[test]
        fn palette_overrides_round_trip(rgbs in proptest::array::uniform16(proptest::array::uniform3(proptest::num::u8::ANY))) {
            let mut overrides: BTreeMap<u8, String> = BTreeMap::new();
            for (i, rgb) in rgbs.iter().enumerate() {
                let [r, g, b] = *rgb;
                #[allow(clippy::cast_possible_truncation)]
                overrides.insert(i as u8, format!("#{r:02x}{g:02x}{b:02x}"));
            }
            let theme = ResolvedTheme::new(&Theme::default().with_palette(&overrides));
            for (i, rgb) in rgbs.iter().enumerate() {
                let expected = srgb_to_linear_rgba(*rgb, 1.0);
                #[allow(clippy::cast_possible_truncation)]
                let got = resolve_fg(Color::Indexed(i as u8), &theme);
                proptest::prop_assert!(approx(got, expected),
                    "palette slot {i} did not round-trip: got {got:?}, want {expected:?}");
            }
        }
    }
}
