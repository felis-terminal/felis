//! The wgpu side of the glyph atlas: a [`GlyphSheet`] wraps the
//! renderer-neutral [`GlyphIndex`] with the atlas textures, shared by
//! every renderer on one [`RenderContext`] whose glyph inputs are equal;
//! [`GlyphCache`] is one renderer's handle on its sheet, and drains the
//! index's pending uploads into that renderer's uploader.

use std::{
    collections::HashMap,
    num::NonZeroU32,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use felis_grid::ScreenBuffer;
use felis_render_core::glyphs::{GlyphIndex, GridWalker, ShapeFrame, SheetView, color_atlas_side};
use felis_shaping::{CellMetrics, FontStack, GlyphPixels, Shaper, SizingKey, StackId};
use wgpu::{
    BindGroup, BindGroupLayout, Device, Sampler, Texture, TextureFormat, TextureView,
    TextureViewDescriptor,
};

use crate::{
    RenderContext,
    buffer_ring::UploadMode,
    gpu_resources,
    texture_upload::{TexelLayout, Texels, TextureUploader},
};

/// Whether mask glyphs arrive as the four dilation lanes of macOS font
/// smoothing ([`GlyphPixels::Lanes`]), so the coverage sheet is RGBA.
pub(crate) const MONO_LANES: bool = cfg!(target_os = "macos");

const MONO_FORMAT: TextureFormat = if MONO_LANES {
    TextureFormat::Rgba8Unorm
} else {
    TextureFormat::R8Unorm
};

/// Every input that changes a rasterized bitmap, a slot's placement or a
/// shaped run's glyph ids.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SheetKey {
    stack: StackId,
    font_size_bits: u32,
    cell_scale_bits: [u32; 2],
    features: Vec<String>,
}

/// What a sheet is built from.
struct GlyphInputs {
    stack: FontStack,
    font_size_physical_px: f32,
    cell_scale: [f32; 2],
    features: Vec<String>,
}

impl GlyphInputs {
    fn key(&self) -> SheetKey {
        SheetKey {
            stack: self.stack.id(),
            font_size_bits: self.font_size_physical_px.to_bits(),
            cell_scale_bits: self.cell_scale.map(f32::to_bits),
            features: self.features.clone(),
        }
    }

    fn cell_metrics(&self) -> CellMetrics {
        GlyphIndex::cell_metrics_for(&self.stack, self.font_size_physical_px, self.cell_scale)
    }

    fn index(&self, atlas_side: NonZeroU32) -> GlyphIndex {
        GlyphIndex::new(self.stack.clone(), self.font_size_physical_px, atlas_side)
            .with_cell_scale(self.cell_scale)
    }
}

pub(crate) struct GlyphSheet {
    index: GlyphIndex,
    texture: Texture,
    /// Allocated eagerly so the fg bind group is valid from frame one; a
    /// lazy texture would force a bind-group rebuild on the first emoji.
    color_texture: Texture,
    view: TextureView,
    color_view: TextureView,
    ping_pong_logged: bool,
}

impl GlyphSheet {
    fn new(
        device: &Device,
        upload_mode: UploadMode,
        index: GlyphIndex,
        atlas_side: NonZeroU32,
    ) -> Self {
        let texture = gpu_resources::create_atlas_texture(
            device,
            upload_mode,
            atlas_side.get(),
            MONO_FORMAT,
            "felis glyph atlas",
        );
        // sRGB RGBA, like the image atlas, so the alpha blend stays
        // gamma-correct against the sRGB surface.
        let color_texture = gpu_resources::create_atlas_texture(
            device,
            upload_mode,
            color_atlas_side(atlas_side).get(),
            TextureFormat::Rgba8UnormSrgb,
            "felis glyph color atlas",
        );
        Self {
            index,
            view: texture.create_view(&TextureViewDescriptor::default()),
            color_view: color_texture.create_view(&TextureViewDescriptor::default()),
            texture,
            color_texture,
            ping_pong_logged: false,
        }
    }

    pub(crate) const fn atlas_resets(&self) -> u64 {
        self.index.atlas_resets()
    }

    /// A dropped write resets the sheet: the slot already published for
    /// it would otherwise be drawn, by any renderer sharing the sheet,
    /// with no pixels behind it.
    fn flush_pending_uploads(&mut self, uploader: &mut TextureUploader) {
        let mut written = true;
        for upload in self.index.drain_pending() {
            let [width, height] = [upload.alloc.width, upload.alloc.height];
            // A single coverage in a four-lane sheet reads the same in
            // every lane: nothing but CoreText dilates.
            let spread: Vec<u8>;
            let (texture, layout, bytes) = match &upload.pixels {
                GlyphPixels::Rgba(bytes) => (&self.color_texture, TexelLayout::Rgba8, bytes),
                // Only macOS rasterizes lanes, and only its sheet is RGBA.
                GlyphPixels::Lanes(bytes) => (&self.texture, TexelLayout::Rgba8, bytes),
                GlyphPixels::Coverage(bytes) if MONO_LANES => {
                    spread = bytes.iter().flat_map(|&v| [v; 4]).collect();
                    (&self.texture, TexelLayout::Rgba8, &spread)
                }
                GlyphPixels::Coverage(bytes) => (&self.texture, TexelLayout::R8, bytes),
            };
            written &= uploader.write(
                texture,
                layout,
                [upload.alloc.x, upload.alloc.y],
                [width, height],
                Texels::Packed {
                    bytes,
                    bytes_per_row: width * layout.bytes(),
                },
            );
        }
        if !written {
            self.index.reset_atlas_full();
        }
    }
}

/// The sheets of one [`RenderContext`] by key; an entry lives while a
/// renderer holds its sheet.
#[derive(Clone, Default)]
pub(crate) struct SheetRegistry(Arc<Mutex<HashMap<SheetKey, Weak<Mutex<GlyphSheet>>>>>);

#[cfg_attr(
    target_os = "macos",
    expect(
        clippy::arc_with_non_send_sync,
        reason = "CoreText fonts make the sheet !Send on macOS only; one Arc type serves every platform"
    )
)]
impl SheetRegistry {
    fn get_or_create(
        &self,
        key: &SheetKey,
        create: impl FnOnce() -> GlyphSheet,
    ) -> Arc<Mutex<GlyphSheet>> {
        let mut sheets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(sheet) = sheets.get(key).and_then(Weak::upgrade) {
            return sheet;
        }
        sheets.retain(|_, sheet| sheet.strong_count() > 0);
        let sheet = Arc::new(Mutex::new(create()));
        sheets.insert(key.clone(), Arc::downgrade(&sheet));
        sheet
    }

    /// Moves `held` to the sheet of `key`: the live one, else `held`
    /// itself rebuilt over its own textures when no other renderer holds
    /// it, else a new one.
    fn move_to(
        &self,
        key: &SheetKey,
        held: &mut Arc<Mutex<GlyphSheet>>,
        index: impl FnOnce() -> GlyphIndex,
        create: impl FnOnce(GlyphIndex) -> GlyphSheet,
    ) {
        let mut sheets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(sheet) = sheets.get(key).and_then(Weak::upgrade) {
            *held = sheet;
            return;
        }
        // Only an upgrade under this lock hands out another holder.
        if Arc::strong_count(held) == 1 {
            let mut sheet = lock_sheet(held);
            sheet.index = index();
            sheet.ping_pong_logged = false;
            drop(sheet);
            let ptr = Arc::as_ptr(held);
            sheets.retain(|_, sheet| sheet.strong_count() > 0 && sheet.as_ptr() != ptr);
        } else {
            sheets.retain(|_, sheet| sheet.strong_count() > 0);
            *held = Arc::new(Mutex::new(create(index())));
        }
        sheets.insert(key.clone(), Arc::downgrade(held));
    }

    #[cfg(all(test, not(windows)))]
    pub(crate) fn entries(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }
}

/// A renderer that panicked while holding the lock may have published
/// slots whose uploads never reached the queue, so the first locker
/// after it resets the sheet before anyone draws from it.
pub(crate) fn lock_sheet(sheet: &Mutex<GlyphSheet>) -> MutexGuard<'_, GlyphSheet> {
    sheet.lock().unwrap_or_else(|poisoned| {
        let mut guard = poisoned.into_inner();
        guard.index.reset_atlas_full();
        sheet.clear_poison();
        guard
    })
}

pub struct GlyphCache {
    registry: SheetRegistry,
    device: Device,
    upload_mode: UploadMode,
    layout: BindGroupLayout,
    sampler: Sampler,
    atlas_side: NonZeroU32,
    inputs: GlyphInputs,
    metrics: CellMetrics,
    sheet: Arc<Mutex<GlyphSheet>>,
    bind_group: BindGroup,
    walker: GridWalker,
    /// The sheet's generation when this renderer last released it;
    /// `None` before its first frame on the current sheet.
    released_at: Option<u64>,
}

impl GlyphCache {
    pub(crate) fn new(
        ctx: &RenderContext,
        layout: &BindGroupLayout,
        stack: FontStack,
        font_size_physical_px: f32,
        cell_scale: [f32; 2],
        features: Vec<String>,
        atlas_side: NonZeroU32,
    ) -> Self {
        let sampler = gpu_resources::create_atlas_sampler(&ctx.device, "felis atlas sampler");
        let inputs = GlyphInputs {
            stack,
            font_size_physical_px,
            cell_scale,
            features,
        };
        let sheet = ctx.sheets.get_or_create(&inputs.key(), || {
            GlyphSheet::new(
                &ctx.device,
                ctx.upload_mode,
                inputs.index(atlas_side),
                atlas_side,
            )
        });
        Self {
            registry: ctx.sheets.clone(),
            device: ctx.device.clone(),
            upload_mode: ctx.upload_mode,
            bind_group: bind_group(&ctx.device, layout, &sampler, &sheet),
            layout: layout.clone(),
            sampler,
            atlas_side,
            metrics: inputs.cell_metrics(),
            inputs,
            sheet,
            walker: GridWalker::default(),
            released_at: None,
        }
    }

    #[must_use]
    pub const fn cell_metrics(&self) -> CellMetrics {
        self.metrics
    }

    #[must_use]
    pub const fn font_size_physical_px(&self) -> f32 {
        self.inputs.font_size_physical_px
    }

    #[must_use]
    pub fn features(&self) -> &[String] {
        &self.inputs.features
    }

    /// Bind group for the fg pass, slot `@group(1)`.
    #[must_use]
    pub const fn bind_group(&self) -> &BindGroup {
        &self.bind_group
    }

    pub(crate) fn sheet(&self) -> Arc<Mutex<GlyphSheet>> {
        Arc::clone(&self.sheet)
    }

    pub fn reload_font(
        &mut self,
        stack: FontStack,
        font_size_physical_px: f32,
        features: &[String],
    ) {
        self.inputs.stack = stack;
        self.inputs.font_size_physical_px = font_size_physical_px;
        features.clone_into(&mut self.inputs.features);
        self.rekey();
    }

    /// Keeps the existing `FontStack`: zoom (Ctrl+= / Ctrl+- / wheel)
    /// would otherwise pay `load_system_fonts()` per keypress, which
    /// stutters on systems with many fonts.
    pub fn reload_font_size(&mut self, font_size_physical_px: f32) {
        self.inputs.font_size_physical_px = font_size_physical_px;
        self.rekey();
    }

    pub fn set_cell_scale(&mut self, cell_scale: [f32; 2]) {
        self.inputs.cell_scale = cell_scale;
        self.rekey();
    }

    pub fn set_features(&mut self, features: &[String]) {
        features.clone_into(&mut self.inputs.features);
        self.rekey();
    }

    /// Moves to the sheet of the current glyph inputs, which may be the
    /// one already held.
    fn rekey(&mut self) {
        let (device, upload_mode, side) = (&self.device, self.upload_mode, self.atlas_side);
        self.registry.move_to(
            &self.inputs.key(),
            &mut self.sheet,
            || self.inputs.index(side),
            |index| GlyphSheet::new(device, upload_mode, index, side),
        );
        self.bind_group = bind_group(&self.device, &self.layout, &self.sampler, &self.sheet);
        self.metrics = self.inputs.cell_metrics();
        self.walker.forget_index();
        self.released_at = None;
    }

    /// True when the sheet was reset since this renderer's last walk
    /// began.
    pub(crate) const fn atlas_was_reset(&self, sheet: &GlyphSheet) -> bool {
        self.walker.atlas_was_reset(&sheet.index)
    }

    pub(crate) const fn view<'a>(&'a self, sheet: &'a GlyphSheet) -> SheetView<'a> {
        SheetView {
            index: &sheet.index,
            walker: &self.walker,
        }
    }

    /// Ends this renderer's hold on `sheet` for a frame that locked it at
    /// generation `locked_at`. A frame that resets the sheet right after
    /// another renderer did means the renderers' glyphs fit only apart.
    pub(crate) fn release(&mut self, sheet: &mut GlyphSheet, locked_at: u64) {
        let now = sheet.atlas_resets();
        let reset_by_other = self.released_at.is_some_and(|g| g != locked_at);
        if reset_by_other && now != locked_at && !sheet.ping_pong_logged {
            sheet.ping_pong_logged = true;
            tracing::warn!(
                "renderers sharing a glyph sheet reset it in turn; every frame re-uploads their glyphs until each pane draws from its own font stack"
            );
        }
        self.released_at = Some(now);
    }

    /// Populates `frame` with shaped runs, clusters, and primed cells;
    /// [`GridWalker::walk`] decides which rows.
    pub(crate) fn populate_grid(
        &mut self,
        sheet: &mut GlyphSheet,
        screen: &ScreenBuffer,
        shaper: &mut Shaper,
        uploader: &mut TextureUploader,
        frame: &mut ShapeFrame,
    ) {
        self.walker.walk(
            &mut sheet.index,
            screen,
            shaper,
            &self.inputs.features,
            frame,
        );
        sheet.flush_pending_uploads(uploader);
    }

    /// For off-screen text (the IME pre-edit overlay). Pre-edit has no
    /// OSC 66 surface, so every char is resident at default sizing.
    pub(crate) fn populate_chars(
        sheet: &mut GlyphSheet,
        chars: impl IntoIterator<Item = char>,
        uploader: &mut TextureUploader,
    ) {
        let cell_height = sheet.index.cell_metrics().height;
        for c in chars {
            sheet.index.ensure(c, cell_height, SizingKey::default());
        }
        sheet.flush_pending_uploads(uploader);
    }

    pub(crate) fn trim_overlay_clusters(&mut self) {
        self.walker.trim_overlay_clusters();
    }

    /// For overlay text laid out by [`felis_grid::text_cells`]: a lone
    /// scalar is primed as a char, a cluster is shaped.
    pub(crate) fn populate_overlay_text(
        &mut self,
        sheet: &mut GlyphSheet,
        text: &str,
        shaper: &mut Shaper,
        uploader: &mut TextureUploader,
    ) {
        let cell_height = sheet.index.cell_metrics().height;
        for (range, _) in felis_grid::text_cells(text) {
            let cluster = &text[range];
            let mut chars = cluster.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    sheet.index.ensure(c, cell_height, SizingKey::default());
                }
                _ => self
                    .walker
                    .ensure_overlay_cluster(&mut sheet.index, shaper, cluster),
            }
        }
        sheet.flush_pending_uploads(uploader);
    }
}

fn bind_group(
    device: &Device,
    layout: &BindGroupLayout,
    sampler: &Sampler,
    sheet: &Mutex<GlyphSheet>,
) -> BindGroup {
    let sheet = lock_sheet(sheet);
    gpu_resources::create_atlas_bind_group(
        device,
        layout,
        &sheet.view,
        sampler,
        Some(&sheet.color_view),
        "felis atlas bind group",
    )
}
