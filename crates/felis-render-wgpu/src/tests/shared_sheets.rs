//! Glyph sheets shared by the renderers of one context.

use std::{
    num::NonZeroU32,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, OnceLock},
};

use felis_grid::Grid;
use felis_render_core::glyphs::GlyphIndex;
use felis_shaping::{Font, SizingKey};
use felis_vt::Parser;

use super::*;

fn test_font() -> Arc<Font> {
    static FONT: OnceLock<Arc<Font>> = OnceLock::new();
    Arc::clone(FONT.get_or_init(|| Arc::new(Font::load_test_font())))
}

fn renderer_on(ctx: &RenderContext, stack: &FontStack, cfg: &RendererConfig) -> Renderer {
    Renderer::new(
        ctx,
        cfg,
        FontSource::Stack(stack.clone()),
        TextureFormat::Rgba8UnormSrgb,
    )
    .expect("renderer")
}

fn offscreen_with(
    ctx: &RenderContext,
    stack: &FontStack,
    cfg: &RendererConfig,
    size: (u32, u32),
) -> Offscreen {
    Offscreen {
        renderer: renderer_on(ctx, stack, cfg),
        target: TextureTarget::new_readback(ctx, size.0, size.1),
    }
}

fn same_sheet(a: &Renderer, b: &Renderer) -> bool {
    Arc::ptr_eq(&a.glyphs.sheet(), &b.glyphs.sheet())
}

fn generation(renderer: &Renderer) -> u64 {
    lock_sheet(&renderer.glyphs.sheet()).atlas_resets()
}

fn grid_with(rows: u16, cols: u16, text: &str) -> Grid {
    let mut grid = Grid::new(rows, cols);
    Parser::new().advance(&mut grid, b"\x1b[?25l");
    Parser::new().advance(&mut grid, text.as_bytes());
    grid
}

fn frame(renderer: &mut Offscreen, grid: &Grid) -> Vec<u8> {
    renderer
        .render(grid.screen(), &[], &NoImages, &ImageLayout::new(), 0, 0)
        .expect("an offscreen render has no surface to lose");
    let mut out = Vec::new();
    renderer.read_frame(&mut out).expect("readback");
    out
}

#[test]
fn renderers_on_one_stack_share_a_sheet_and_other_stacks_do_not() {
    let ctx = test_context(&noop_instance(), None);
    let cfg = RendererConfig::default();
    let stack = FontStack::new(test_font());
    let a = renderer_on(&ctx, &stack, &cfg);
    let b = renderer_on(&ctx, &stack, &cfg);
    assert!(same_sheet(&a, &b));
    assert_eq!(ctx.sheets.entries(), 1);

    let other = renderer_on(&ctx, &FontStack::new(test_font()), &cfg);
    assert!(!same_sheet(&a, &other), "an equal face on another stack");
    assert_eq!(ctx.sheets.entries(), 2);
}

#[test]
fn a_changed_glyph_input_moves_a_renderer_to_another_sheet_and_back() {
    let ctx = test_context(&noop_instance(), None);
    let stack = FontStack::new(test_font());
    let a = renderer_on(&ctx, &stack, &RendererConfig::default());
    let mut b = renderer_on(&ctx, &stack, &RendererConfig::default());
    let size = b.glyphs.font_size_physical_px();

    b.reload_font_size(size + 2.0);
    assert!(!same_sheet(&a, &b), "font size");
    b.reload_font_size(size);
    assert!(same_sheet(&a, &b));

    b.set_cell_scale([1.5, 1.0]);
    assert!(!same_sheet(&a, &b), "cell scale");
    b.set_cell_scale([1.0, 1.0]);
    assert!(same_sheet(&a, &b));

    let featured = RendererConfig {
        font_features: vec!["-liga".to_owned()],
        ..RendererConfig::default()
    };
    let c = renderer_on(&ctx, &stack, &featured);
    assert!(!same_sheet(&a, &c), "font features");
}

#[test]
fn a_renderer_alone_on_its_sheet_keeps_the_sheet_across_a_glyph_input_change() {
    let ctx = test_context(&noop_instance(), None);
    let stack = FontStack::new(test_font());
    let mut a = renderer_on(&ctx, &stack, &RendererConfig::default());
    let sheet = Arc::as_ptr(&a.glyphs.sheet());
    let size = a.glyphs.font_size_physical_px();
    a.reload_font_size(size + 2.0);
    assert_eq!(Arc::as_ptr(&a.glyphs.sheet()), sheet);
    assert_eq!(ctx.sheets.entries(), 1, "the old key's entry is gone");

    let b = renderer_on(&ctx, &stack, &RendererConfig::default());
    assert!(!same_sheet(&a, &b), "b asked for the old size");
}

/// A sheet rebuilt over its own textures draws what a fresh one draws.
#[test]
#[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
fn a_zoomed_renderer_draws_what_a_renderer_built_at_that_size_draws() {
    let ctx = test_context(&new_instance(), None);
    let stack = FontStack::new(test_font());
    let size = DEFAULT_FONT_SIZE_PHYSICAL_PX + 6.0;
    let m = GlyphIndex::cell_metrics_for(&stack, size, [1.0, 1.0]);
    let target = (8 * m.width, m.height);
    let grid = grid_with(1, 8, "felis@#&");
    let mut zoomed = offscreen_with(&ctx, &stack, &RendererConfig::default(), target);
    frame(&mut zoomed, &grid);
    zoomed.reload_font_size(size);
    let cfg = RendererConfig {
        font_size_physical_px: Some(size),
        ..RendererConfig::default()
    };
    let mut fresh = offscreen_with(&ctx, &FontStack::new(test_font()), &cfg, target);
    assert!(frame(&mut zoomed, &grid) == frame(&mut fresh, &grid));
}

#[test]
fn dropping_the_last_renderer_of_a_sheet_frees_it() {
    let ctx = test_context(&noop_instance(), None);
    let stack = FontStack::new(test_font());
    let a = renderer_on(&ctx, &stack, &RendererConfig::default());
    let b = renderer_on(&ctx, &stack, &RendererConfig::default());
    let sheet = Arc::downgrade(&a.glyphs.sheet());
    drop(a);
    assert!(sheet.upgrade().is_some(), "b still holds it");
    drop(b);
    assert!(sheet.upgrade().is_none());

    let _c = renderer_on(
        &ctx,
        &FontStack::new(test_font()),
        &RendererConfig::default(),
    );
    assert_eq!(ctx.sheets.entries(), 1, "the dead entry is pruned");
}

/// Panics inside the critical section, where the renderer reads the
/// dirty images.
struct PanickingImages;

impl ImageSource for PanickingImages {
    fn image_data(&self, _: ImageId) -> Option<ImageData<'_>> {
        panic!("image source failed mid-frame");
    }
}

#[test]
fn a_renderer_that_panicked_mid_frame_retires_and_the_next_one_resets_the_sheet_once() {
    let ctx = test_context(&noop_instance(), None);
    let stack = FontStack::new(test_font());
    let cfg = RendererConfig::default();
    let mut a = offscreen_with(&ctx, &stack, &cfg, (8, 8));
    let mut b = offscreen_with(&ctx, &stack, &cfg, (8, 8));
    let grid = grid_with(1, 4, "ab");
    frame(&mut b, &grid);
    let before = generation(&b);

    let panicked = catch_unwind(AssertUnwindSafe(|| {
        a.render(
            grid.screen(),
            &[ImageId(1)],
            &PanickingImages,
            &ImageLayout::new(),
            0,
            0,
        )
    }));
    assert!(panicked.is_err());
    assert!(matches!(
        a.render(grid.screen(), &[], &NoImages, &ImageLayout::new(), 0, 0),
        Err(RenderError::Poisoned)
    ));

    frame(&mut b, &grid);
    assert_eq!(
        generation(&b),
        before + 1,
        "the next locker resets the sheet"
    );
    frame(&mut b, &grid);
    assert_eq!(generation(&b), before + 1, "and clears the poison");
}

/// A sheet `side` pixels square: a device whose 2D limit is `side`.
fn small_sheet_context(side: u32) -> RenderContext {
    warmup::block_on(async {
        let adapter = request_adapter(&new_instance(), None)
            .await
            .expect("adapter");
        let (device, queue) = adapter
            .request_device(&DeviceDescriptor {
                label: Some("felis small-sheet test device"),
                required_features: UploadMode::for_adapter(&adapter).required_features(),
                required_limits: wgpu::Limits {
                    max_texture_dimension_2d: side,
                    ..adapter.limits()
                },
                default_queue: wgpu::QueueDescriptor::default(),
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                memory_hints: MemoryHints::MemoryUsage,
                trace: Trace::Off,
            })
            .await
            .expect("device");
        RenderContext::new(&adapter, device, queue)
    })
}

/// Whether `chars` fill a fresh sheet past a reset.
fn overflows(stack: &FontStack, size: f32, side: u32, chars: &[char]) -> bool {
    let side = NonZeroU32::new(side).expect("non-zero side");
    let mut index = GlyphIndex::new(stack.clone(), size, side);
    let h = index.cell_metrics().height;
    for &c in chars {
        index.ensure(c, h, SizingKey::default());
    }
    index.atlas_resets() > 0
}

#[test]
#[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
fn renderers_sharing_a_sheet_they_reset_in_turn_draw_what_private_sheets_draw() {
    const SIDE: u32 = 256;
    let ctx = small_sheet_context(SIDE);
    let cfg = RendererConfig {
        font_size_physical_px: Some(40.0),
        ..RendererConfig::default()
    };
    let stack = FontStack::new(test_font());
    let size = cfg.font_size_physical_px.unwrap_or_default();
    let m = GlyphIndex::cell_metrics_for(&stack, size, [1.0, 1.0]);
    let (cols, rows) = (SIDE / m.width, SIDE / m.height);
    let cells = (cols * rows) as usize;
    // Box-drawing glyphs fill their cell, so a screenful of them fills
    // about a sheet the size of the target.
    let pool: Vec<char> = ('\u{2500}'..='\u{257f}').collect();
    let n = (1..=cells.min(pool.len() / 2))
        .find(|&n| overflows(&stack, size, SIDE, &pool[..2 * n]))
        .expect("two screens of distinct box glyphs overflow the sheet");
    let (left, right) = (&pool[..n], &pool[n..2 * n]);
    assert!(!overflows(&stack, size, SIDE, left) && !overflows(&stack, size, SIDE, right));
    let screens = [left, right]
        .map(|chars| grid_with(rows as u16, cols as u16, &chars.iter().collect::<String>()));

    let target = (cols * m.width, rows * m.height);
    let mut shared = [0, 1].map(|_| offscreen_with(&ctx, &stack, &cfg, target));
    let mut private =
        [0, 1].map(|_| offscreen_with(&ctx, &FontStack::new(test_font()), &cfg, target));
    assert!(same_sheet(&shared[0], &shared[1]));
    let mut screens = screens;
    for round in 0..3 {
        for i in 0..2 {
            let before = generation(&shared[i]);
            let got = frame(&mut shared[i], &screens[i]);
            let want = frame(&mut private[i], &screens[i]);
            assert!(got == want, "round {round}: renderer {i} drew other pixels");
            if round > 0 {
                assert_ne!(
                    generation(&shared[i]),
                    before,
                    "round {round}: renderer {i} reset the sheet"
                );
            }
            screens[i].damage_mut().clear();
        }
    }
}

#[test]
#[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
fn a_dropped_glyph_write_leaves_no_slot_another_renderer_draws_without_pixels() {
    for mode in [None, Some(UploadMode::Staged)] {
        let ctx = test_context(&new_instance(), mode);
        let cfg = RendererConfig::default();
        let stack = FontStack::new(test_font());
        let m = GlyphIndex::cell_metrics_for(&stack, DEFAULT_FONT_SIZE_PHYSICAL_PX, [1.0, 1.0]);
        let target = (8 * m.width, m.height);
        let grid = grid_with(1, 8, "felis");
        let mut a = offscreen_with(&ctx, &stack, &cfg, target);
        let mut b = offscreen_with(&ctx, &stack, &cfg, target);
        let mut private = offscreen_with(&ctx, &FontStack::new(test_font()), &cfg, target);

        a.uploader.refuse_writes(0, usize::MAX);
        let outcome = a
            .renderer
            .render(
                &mut a.target,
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
            .expect("an offscreen render has no surface to lose");
        a.uploader.refuse_writes(0, 0);

        assert!(
            frame(&mut b, &grid) == frame(&mut private, &grid),
            "{mode:?}"
        );
        assert!(
            outcome.repaint,
            "{mode:?}: the frame painted its glyphs blank"
        );
        assert!(
            frame(&mut a, &grid) == frame(&mut private, &grid),
            "{mode:?}: the retry"
        );
    }
}

/// The walk's earlier copies stay in the encoder ahead of the retry's,
/// so the retry's must win wherever the reset sheet reuses their space.
#[test]
#[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
fn a_write_dropped_mid_walk_retries_and_draws_what_a_clean_walk_draws() {
    for mode in [None, Some(UploadMode::Staged)] {
        let ctx = test_context(&new_instance(), mode);
        let cfg = RendererConfig::default();
        let stack = FontStack::new(test_font());
        let m = GlyphIndex::cell_metrics_for(&stack, DEFAULT_FONT_SIZE_PHYSICAL_PX, [1.0, 1.0]);
        let target = (8 * m.width, m.height);
        let grid = grid_with(1, 8, "felis@#&");
        let mut a = offscreen_with(&ctx, &stack, &cfg, target);
        let mut private = offscreen_with(&ctx, &FontStack::new(test_font()), &cfg, target);

        let before = generation(&a);
        a.uploader.refuse_writes(3, 1);
        let got = frame(&mut a, &grid);
        assert!(got == frame(&mut private, &grid), "{mode:?}");
        assert_eq!(
            generation(&a),
            before + 1,
            "{mode:?}: the dropped write reset the sheet"
        );
    }
}
