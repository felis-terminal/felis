//! Property: whatever settings changes and frames a renderer has been
//! through, and into whichever targets, its next frame is byte for byte
//! the frame a renderer built with only the settings in force draws.
//! The bundled trail with no trail running copies its input, so frames
//! through a post chain compare too.

use std::collections::BTreeMap;

use felis_grid::Grid;
use felis_vt::Parser;
use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};

use super::*;

const ROWS: u16 = 4;
const COLS: u16 = 12;
const SIZES: [(u32, u32); 3] = [(96, 64), (130, 90), (64, 40)];
const FONT_SIZES: [f32; 3] = [14.0, 18.0, 11.0];
const CELL_SCALES: [[f32; 2]; 3] = [[1.0, 1.0], [1.25, 1.0], [1.0, 1.4]];
/// A renderer built for the second meets a target of the first.
const FORMATS: [TextureFormat; 2] = [TextureFormat::Rgba8UnormSrgb, TextureFormat::Bgra8UnormSrgb];
const ALPHAS: [AlphaOutput; 3] = [
    AlphaOutput::Opaque,
    AlphaOutput::Straight,
    AlphaOutput::Premultiplied,
];
const COLORS: [(u8, u8, u8); 3] = [(0xCC, 0x11, 0x44), (0x20, 0xA0, 0x60), (0xF0, 0xF0, 0x10)];
const CHANNELS: [ThemeChannel; 3] = [
    ThemeChannel::Foreground,
    ThemeChannel::Background,
    ThemeChannel::Cursor,
];
const FEATURES: [&[&str]; 2] = [&[], &["cv01 2"]];
const FEEDS: [&[u8]; 21] = [
    b"ab0",
    // A cluster, which is shaped apart from the runs around it.
    "0\u{301}".as_bytes(),
    b"\x1b[31mxy",
    b"\x1b[48;5;201mzw",
    "\u{e9}\u{65e5}\u{672c}".as_bytes(),
    b"\x1b[31m",
    b"\x1b[42m",
    b"\x1b[38;2;10;200;30m",
    b"\x1b[48;5;201m",
    b"\x1b[7m",
    b"\x1b[1m",
    b"\x1b[4m",
    b"\x1b[0m",
    b"\r\n",
    b"\x1b[H",
    b"\x1b[3;5H",
    b"\x1b[2J",
    b"\x1b[?25l",
    b"\x1b[?25h",
    b"\x1b[5 q",
    b"\x1b[3 q",
];

fn themes() -> [ThemeConfig; 4] {
    [
        ThemeConfig::default(),
        ThemeConfig {
            bg: Some("#336699".to_owned()),
            background_opacity: Some(0.6),
            ..ThemeConfig::default()
        },
        ThemeConfig {
            fg: Some("#eeeeee".to_owned()),
            bg: Some("#101010".to_owned()),
            palette: BTreeMap::from([(1, "#ff8800".to_owned())]),
            cursor: Some("#00ff00".to_owned()),
            minimum_contrast: Some(3.0),
            ..ThemeConfig::default()
        },
        ThemeConfig {
            background_opacity: Some(0.0),
            ..ThemeConfig::default()
        },
    ]
}

/// Each names faces the others do not, one of them for bold text alone.
fn faces() -> [RendererConfig; 3] {
    let neon = RendererConfig {
        font_family: Some("Monaspace Neon".to_owned()),
        font_files: ["Neon-Regular", "Neon-Bold", "Xenon-Regular", "Xenon-Bold"]
            .map(|face| {
                felis_shaping::test_font_dir().join(format!("opentype/Monaspace{face}.otf"))
            })
            .to_vec(),
        ..RendererConfig::default()
    };
    [
        neon.clone(),
        RendererConfig {
            font_family: Some("Monaspace Xenon".to_owned()),
            ..neon.clone()
        },
        RendererConfig {
            font_bold: FaceSpec::named("Monaspace Xenon"),
            ..neon
        },
    ]
}

fn post_stages(n: usize) -> Vec<PostStageSource> {
    vec![test_gpu::stage_source("trail", TRAIL_SHADER_SOURCE); n]
}

/// What a renderer built afresh is given: the settings in force after
/// every operation so far.
#[derive(Debug, Clone)]
struct Settings {
    format: usize,
    theme: usize,
    channels: [Option<(u8, u8, u8)>; 3],
    palette: BTreeMap<u8, (u8, u8, u8)>,
    reverse_video: bool,
    faces: usize,
    features: usize,
    font_size: usize,
    cell_scale: usize,
    focused: bool,
    blink_visible: bool,
    selection: Option<SelectionRange>,
    post: usize,
    alpha: usize,
    size: usize,
}

#[derive(Debug, Clone)]
enum Op {
    Theme(usize),
    Channel(usize, Option<usize>),
    Palette(u8, Option<usize>),
    ResetPalette,
    ResetSession,
    ReverseVideo(bool),
    /// Faces, features, size and cell scale, as a saved config names
    /// them at once.
    Reload(usize, usize, usize, usize),
    FontSize(usize),
    CellScale(usize),
    Focused(bool),
    BlinkVisible(bool),
    Selection(Option<SelectionRange>),
    Post(usize),
    /// Bytes written from the start of this row, so the rows the
    /// others wrote stay undamaged.
    Feed(u16, Vec<usize>),
    /// The target the following frames draw into. Rare, as a frame into
    /// a new size or alpha repaints every row and would hide a missing
    /// invalidation.
    Target(usize, usize),
}

struct Reference;

impl ReferenceStateMachine for Reference {
    type State = Settings;
    type Transition = Op;

    fn init_state() -> BoxedStrategy<Settings> {
        (
            0..FORMATS.len(),
            0..4usize,
            0..FONT_SIZES.len(),
            0..CELL_SCALES.len(),
            0..3usize,
            0..ALPHAS.len(),
            0..SIZES.len(),
        )
            .prop_map(
                |(format, theme, font_size, cell_scale, post, alpha, size)| Settings {
                    format,
                    theme,
                    channels: [None; 3],
                    palette: BTreeMap::new(),
                    reverse_video: false,
                    faces: 0,
                    features: 0,
                    font_size,
                    cell_scale,
                    focused: true,
                    blink_visible: true,
                    selection: None,
                    post,
                    alpha,
                    size,
                },
            )
            .boxed()
    }

    fn transitions(_: &Settings) -> BoxedStrategy<Op> {
        let color = proptest::option::of(0..COLORS.len());
        let selection = proptest::option::of(
            (0..ROWS, 0..COLS, 0..ROWS, 0..COLS, any::<bool>()).prop_map(
                |(r0, c0, r1, c1, rectangle)| SelectionRange {
                    start: (r0.min(r1), c0),
                    end: (r0.max(r1), c1),
                    rectangle,
                },
            ),
        );
        prop_oneof![
            2 => (0..4usize).prop_map(Op::Theme),
            2 => (0..CHANNELS.len(), color.clone()).prop_map(|(c, rgb)| Op::Channel(c, rgb)),
            3 => (prop_oneof![Just(1u8), Just(201)], color)
                .prop_map(|(i, rgb)| Op::Palette(i, rgb)),
            1 => Just(Op::ResetPalette),
            1 => Just(Op::ResetSession),
            1 => any::<bool>().prop_map(Op::ReverseVideo),
            3 => (0..3usize, 0..FEATURES.len(), 0..FONT_SIZES.len(), 0..CELL_SCALES.len())
                .prop_map(|(faces, features, size, scale)| {
                    Op::Reload(faces, features, size, scale)
                }),
            2 => (0..FONT_SIZES.len()).prop_map(Op::FontSize),
            2 => (0..CELL_SCALES.len()).prop_map(Op::CellScale),
            1 => any::<bool>().prop_map(Op::Focused),
            1 => any::<bool>().prop_map(Op::BlinkVisible),
            1 => selection.prop_map(Op::Selection),
            2 => (0..3usize).prop_map(Op::Post),
            3 => (0..ROWS, proptest::collection::vec(0..FEEDS.len(), 1..6))
                .prop_map(|(row, feeds)| Op::Feed(row, feeds)),
            1 => (0..ALPHAS.len(), 0..SIZES.len()).prop_map(|(a, s)| Op::Target(a, s)),
        ]
        .boxed()
    }

    fn apply(mut s: Settings, op: &Op) -> Settings {
        match *op {
            Op::Theme(i) => s.theme = i,
            Op::Channel(c, rgb) => s.channels[c] = rgb.map(|i| COLORS[i]),
            Op::Palette(i, Some(c)) => {
                s.palette.insert(i, COLORS[c]);
            }
            Op::Palette(i, None) => {
                s.palette.remove(&i);
            }
            Op::ResetPalette => s.palette.clear(),
            Op::ResetSession => {
                s.channels = [None; 3];
                s.palette.clear();
            }
            Op::ReverseVideo(on) => s.reverse_video = on,
            Op::Reload(faces, features, size, scale) => {
                (s.faces, s.features, s.font_size, s.cell_scale) = (faces, features, size, scale);
            }
            Op::FontSize(i) => s.font_size = i,
            Op::CellScale(i) => s.cell_scale = i,
            Op::Focused(on) => s.focused = on,
            Op::BlinkVisible(on) => s.blink_visible = on,
            Op::Selection(sel) => s.selection = sel,
            Op::Post(n) => s.post = n,
            Op::Target(alpha, size) => (s.alpha, s.size) = (alpha, size),
            Op::Feed(..) => {}
        }
        s
    }
}

fn context() -> &'static RenderContext {
    // A context holds glyph sheets, which are not `Send` on every
    // platform, so it cannot sit in a `static`.
    thread_local! {
        static CTX: &'static RenderContext =
            Box::leak(Box::new(test_context(&new_instance(), None)));
    }
    CTX.with(|ctx| *ctx)
}

fn config(s: &Settings) -> RendererConfig {
    RendererConfig {
        theme: themes()[s.theme].clone(),
        font_features: FEATURES[s.features].iter().map(|&f| f.to_owned()).collect(),
        font_size_physical_px: Some(FONT_SIZES[s.font_size]),
        cell_scale: Some(CELL_SCALES[s.cell_scale]),
        post_stages: post_stages(s.post),
        ..faces()[s.faces].clone()
    }
}

fn built(s: &Settings, format: TextureFormat) -> Renderer {
    let mut r =
        Renderer::new(context(), &config(s), FontSource::Discover, format).expect("renderer");
    for (channel, rgb) in CHANNELS.into_iter().zip(s.channels) {
        if rgb.is_some() {
            r.apply_theme_override(channel, rgb);
        }
    }
    for (&i, &rgb) in &s.palette {
        r.apply_palette_override(i, Some(rgb));
    }
    r.set_reverse_video(s.reverse_video);
    r.set_window_focused(s.focused, Instant::now());
    r.set_cursor_blink_visible(s.blink_visible);
    r.set_selection(s.selection);
    r
}

fn frame(r: &mut Renderer, grid: &Grid, alpha: AlphaOutput, (w, h): (u32, u32)) -> Vec<u8> {
    let mut target = TextureTarget::new_copyable(context(), w, h, alpha);
    let _ = r
        .render(
            &mut target,
            FrameInput {
                screen: grid.screen(),
                dirty_images: &[],
                images: &NoImages,
                layout: &ImageLayout::new(),
                viewport: 0,
                viewport_max: 0,
                now: Instant::now(),
            },
        )
        .expect("a texture target has no surface to lose");
    let mut out = Vec::new();
    target.copy_frame(&mut out).expect("copy");
    out
}

struct Driven {
    renderer: Renderer,
    /// The config the last reload gave.
    loaded: RendererConfig,
    grid: Grid,
    parser: Parser,
}

impl Driven {
    fn render_and_compare(&mut self, s: &Settings) {
        let (alpha, size) = (ALPHAS[s.alpha], SIZES[s.size]);
        let got = frame(&mut self.renderer, &self.grid, alpha, size);
        let want = frame(
            &mut built(s, TextureFormat::Rgba8UnormSrgb),
            &self.grid,
            alpha,
            size,
        );
        // As the client does after each frame: a row left dirty would be
        // repainted whether or not a setter invalidated it.
        self.grid.damage_mut().clear();
        if got == want {
            return;
        }
        let (texels, _) = got.as_chunks::<4>();
        let (wanted, _) = want.as_chunks::<4>();
        let differing: Vec<_> = texels
            .iter()
            .zip(wanted)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .collect();
        let (i, (a, b)) = differing[0];
        let i = u32::try_from(i).expect("a small frame");
        panic!(
            "{} of {} texels differ from a fresh renderer's; first at ({}, {}): {a:?}, fresh {b:?}",
            differing.len(),
            texels.len(),
            i % size.0,
            i / size.0,
        );
    }
}

struct RendererUnderTest;

impl StateMachineTest for RendererUnderTest {
    type SystemUnderTest = Driven;
    type Reference = Reference;

    fn init_test(s: &Settings) -> Driven {
        Driven {
            renderer: built(s, FORMATS[s.format]),
            loaded: config(s),
            grid: Grid::new(ROWS, COLS),
            parser: Parser::new(),
        }
    }

    fn apply(mut sut: Driven, s: &Settings, op: Op) -> Driven {
        let r = &mut sut.renderer;
        match op {
            Op::Theme(i) => r.set_theme(&Theme::from_config(&themes()[i])),
            Op::Channel(c, rgb) => r.apply_theme_override(CHANNELS[c], rgb.map(|i| COLORS[i])),
            Op::Palette(i, rgb) => r.apply_palette_override(i, rgb.map(|c| COLORS[c])),
            Op::ResetPalette => r.reset_palette_overrides(),
            Op::ResetSession => r.reset_session_colors(),
            Op::ReverseVideo(on) => r.set_reverse_video(on),
            Op::Reload(..) => {
                let to = config(s);
                r.reload_font(&sut.loaded, &to).expect("pinned faces");
                sut.loaded = to;
            }
            Op::FontSize(i) => {
                let _ = r.reload_font_size(FONT_SIZES[i]);
            }
            Op::CellScale(i) => {
                let _ = r.set_cell_scale(CELL_SCALES[i]);
            }
            Op::Focused(on) => r.set_window_focused(on, Instant::now()),
            Op::BlinkVisible(on) => r.set_cursor_blink_visible(on),
            Op::Selection(sel) => r.set_selection(sel),
            Op::Post(n) => r.set_post_stages(&post_stages(n)),
            Op::Feed(row, ref feeds) => {
                let home = format!("\x1b[{};1H", row + 1);
                sut.parser.advance(&mut sut.grid, home.as_bytes());
                let scrolls = sut.grid.scroll_seq();
                for &f in feeds {
                    sut.parser.advance(&mut sut.grid, FEEDS[f]);
                }
                // The grid moves its damage with a scroll; the client's
                // shadow marks the scrolled band, which the row cache
                // keys its rows on.
                if sut.grid.scroll_seq() != scrolls {
                    sut.grid.damage_mut().mark_all();
                }
            }
            Op::Target(..) => {}
        }
        // Every operation ends in a frame, as each wakes the client's
        // loop for one: a frame two operations later could repaint what
        // the first left stale.
        sut.render_and_compare(s);
        sut
    }
}

prop_state_machine! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn a_renderer_draws_what_a_fresh_one_with_its_settings_draws(
        sequential 1..24 => RendererUnderTest
    );
}
