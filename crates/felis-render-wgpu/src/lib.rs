#![recursion_limit = "256"]
#![doc = include_str!("../README.md")]

use std::{
    num::NonZeroU32,
    path::PathBuf,
    time::{Duration, Instant},
};

use bytemuck::cast_slice;
use felis_grid::{
    ScreenBuffer,
    image_layout::{ImageDraw, ImageLayout},
};
use felis_protocol::{
    ImageId,
    messages::{ImageFormat, ThemeChannel},
};
use felis_render_core::{
    ImageSource, SelectionRange,
    glyphs::{GLYPH_ATLAS_SIDE, ShapeFrame},
    layout::letterbox_origin,
    overlay::{ConfirmOverlay, LinkPreviewOverlay, PreeditOverlay, SearchOverlay},
    painter::{BAR_ELLIPSIS, cursor_rect_px},
    palette::{BgAlpha, Theme, ThemeConfig, ThemeState},
};
pub use felis_shaping::{AxisSetting, FaceSpec, installed_families};
use felis_shaping::{CellMetrics, FontStack, ShapingError, StackDescription, StyleFaces};
use thiserror::Error;
use wgpu::{
    Adapter, Backends, BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor,
    BlendState, Buffer, Color, ColorTargetState, ColorWrites, CommandEncoder,
    CommandEncoderDescriptor, Device, DeviceDescriptor, FragmentState, FrontFace, Instance,
    InstanceDescriptor, LoadOp, MemoryHints, MultisampleState, Operations, PipelineLayout,
    PipelineLayoutDescriptor, PolygonMode, PowerPreference, PrimitiveState, PrimitiveTopology,
    Queue, RenderPassColorAttachment, RenderPassDescriptor, RenderPipeline,
    RenderPipelineDescriptor, RequestAdapterOptions, ShaderModuleDescriptor, ShaderSource, StoreOp,
    Surface, TextureFormat, TextureView, Trace, VertexBufferLayout, VertexState,
};

mod buffer_ring;
mod capture;
mod context;
#[doc(hidden)]
pub mod glyph_cache;
#[doc(hidden)]
pub mod gpu_instances;
mod gpu_resources;
#[doc(hidden)]
pub mod image_atlas;
#[doc(hidden)]
pub mod pipeline;
pub mod post;
mod post_chain;
pub mod probe;
#[doc(hidden)]
pub mod row_cache;
mod target;
mod texture_upload;
mod warmup;

pub use wgpu;

pub use crate::capture::{FrameCapture, ReadFrameError};
pub use crate::context::RenderContext;
pub use crate::post::{
    CONTRACT_VERSION, MouseState, PostParam, PostShaderError, PostStageSource, PostUniforms,
    TRAIL_SHADER_SOURCE, TrailState, validate_post_shader,
};
pub use crate::target::{AlphaOutput, RenderTarget, SurfaceTarget, TextureTarget};
pub use crate::warmup::Warmup;
use crate::{
    buffer_ring::{GrowingInstanceBuffer, UniformRing, UploadMode},
    glyph_cache::{GlyphCache, GlyphSheet, lock_sheet},
    gpu_instances::{BgInstance, DecorationInstance, FgInstance, ImgInstance, clip_img_quad_above},
    image_atlas::{ImageAtlas, ImageSlot, SlotWrite},
    pipeline::{
        ViewportUniform, atlas_bind_group_layout_entries, bg_instance_layout,
        decoration_instance_layout, fg_instance_layout, glyph_bind_group_layout_entries,
        img_instance_layout, viewport_bind_group_layout_entries,
    },
    post::{AnimationRun, PostClock, PostFrame, StageInputs},
    post_chain::{PostChain, Refused},
    row_cache::{CellFrame, RowCache},
    target::TargetSpec,
    texture_upload::TextureUploader,
};

/// Re-exported so the client can match on `Renderer::render`'s error
/// without a `wgpu` dependency.
#[derive(Debug, thiserror::Error)]
pub enum SurfaceError {
    #[error("surface lost")]
    Lost,
    #[error("surface outdated")]
    Outdated,
    #[error("surface timeout")]
    Timeout,
    #[error("out of memory")]
    OutOfMemory,
    #[error("surface error: {0}")]
    Other(String),
}

/// Opaque pixels hide whatever an image draws over, which is what lets
/// an occluded image skip its upload. Only `Rgb24` qualifies: proving an
/// `Rgba32` image opaque would cost a scan of every pixel.
fn opaque(images: &impl ImageSource, id: ImageId) -> bool {
    images
        .image_data(id)
        .is_some_and(|d| d.format == ImageFormat::Rgb24)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UploadOutcome {
    Uploaded,
    SheetFull,
    Missing,
    /// Stays pending for the next draw: nothing else would retry an
    /// image whose producer has no reason to send it again.
    WriteFailed,
}

#[derive(Debug, Error)]
pub enum RendererError {
    #[error("create surface: {0}")]
    CreateSurface(String),
    #[error("no adapter compatible with surface")]
    NoAdapter,
    #[error("request device: {0}")]
    RequestDevice(String),
    #[error("surface has no supported texture format")]
    NoFormat,
    #[error("font: {0}")]
    Font(#[from] ShapingError),
}

#[derive(Debug, Error)]
pub enum RenderError {
    #[error(transparent)]
    Surface(#[from] SurfaceError),
    /// Stage uniforms read the host clock, so a frame read back for
    /// conversion would depend on when it was rendered.
    /// A panic interrupted an earlier frame between its glyph uploads and
    /// their submission; the renderer never draws again, and the host
    /// builds another.
    #[error("an earlier frame of this renderer panicked")]
    Poisoned,
}

/// What [`Renderer::render`] reports besides success.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[must_use]
pub struct RenderOutcome {
    /// Cells painted blank because the glyph atlas was full. Rendering
    /// is damage-driven, so nothing else will repaint them.
    pub repaint: bool,
}

/// Where [`Renderer::new`] takes its font stack from.
#[expect(
    clippy::large_enum_variant,
    reason = "built once per renderer and consumed at once; boxing the stack would only cost the caller"
)]
pub enum FontSource<'a> {
    Discover,
    /// The stack the warmup discovered, when its font inputs match the
    /// config; discovered anew otherwise.
    Warm(&'a mut Warmup),
    /// A stack the host already holds, shared with other renderers.
    Stack(FontStack),
}

/// One frame's inputs to [`Renderer::render`].
pub struct FrameInput<'a, I: ImageSource> {
    pub screen: &'a ScreenBuffer,
    pub dirty_images: &'a [ImageId],
    /// Supplies pixels when a full atlas recycles and live images must
    /// re-upload, so it covers every live image, not just the dirty ones.
    pub images: &'a I,
    /// Must be built at the renderer's [`Renderer::cell_metrics`].
    pub layout: &'a ImageLayout,
    pub viewport: u32,
    pub viewport_max: u32,
    /// The time the frame shows: what a post stage's clock reads.
    pub now: Instant,
}

// By hand: a derive would demand `I: Copy`, and `images` is a reference.
impl<I: ImageSource> Clone for FrameInput<'_, I> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<I: ImageSource> Copy for FrameInput<'_, I> {}

/// In the logical pixels `font.size_px` is defined in.
pub const DEFAULT_FONT_SIZE_LOGICAL_PX: f32 = 14.0;

/// Equal to the logical default (scale 1 is all a caller with no window
/// can mean), but its own constant: this crate's sizes are physical
/// pixels, and using the `_LOGICAL_` name at a physical site is how a
/// scale-2 display rasterizes at half size.
const DEFAULT_FONT_SIZE_PHYSICAL_PX: f32 = DEFAULT_FONT_SIZE_LOGICAL_PX;

#[derive(Debug, Default, Clone)]
pub struct RendererConfig {
    /// `None` resolves to `Family::Monospace`.
    pub font_family: Option<String>,
    /// Physical pixels: the caller multiplies the logical `font.size_px` by
    /// the window scale factor. `None` rasterizes at the default logical
    /// size at scale 1.
    pub font_size_physical_px: Option<f32>,
    /// `[font.cell_width_scale, font.cell_height_scale]`; `None` keeps
    /// the cell the font's metrics give.
    pub cell_scale: Option<[f32; 2]>,
    /// `theme.background_opacity` below 1.0 also needs the caller to
    /// create the window with `with_transparent(true)`, or the OS ignores
    /// the alpha.
    pub theme: ThemeConfig,
    /// `font.fallback`, tried before auto-discovery.
    pub font_fallbacks: Vec<FaceSpec>,
    pub font_features: Vec<String>,
    /// `font.weight`; `None` draws the regular face as matched.
    pub font_weight: Option<u16>,
    pub font_axes: Vec<AxisSetting>,
    pub font_bold: FaceSpec,
    pub font_italic: FaceSpec,
    pub font_bold_italic: FaceSpec,
    /// The stages resolved from `shader.post` by the caller (this crate
    /// takes no paths), in chain order. Empty keeps the single-pass path.
    pub post_stages: Vec<PostStageSource>,
    /// Font files the face lookups (primary, styles, fallbacks) search as
    /// `font_files_mode` says; empty uses the system's. Both are fixed at
    /// construction: [`Renderer::reload_font`] keeps the renderer's own.
    pub font_files: Vec<PathBuf>,
    pub font_files_mode: FontFilesMode,
    /// Remaps glyph and decoration coverage so linear blending lands on
    /// the luminance of sRGB-space blending
    /// (`docs/explanation/rendering/pipeline.md` "Text weight under
    /// linear blending"). Honored only on an sRGB target, the one that
    /// blends in linear space.
    pub text_alpha_correction: bool,
    /// Where a post stage's `time_s` counts from; `None` is the
    /// renderer's construction. A caller that needs the same frames on
    /// every run pins it.
    pub clock_origin: Option<Instant>,
}

/// How [`RendererConfig::font_files`] relate to the system's fonts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FontFilesMode {
    /// The files alone, so the same inputs draw the same faces on every
    /// machine.
    #[default]
    Replace,
    /// A family the files carry resolves there, every style included;
    /// any other family, and every code point the named faces miss, goes
    /// to the system's fonts.
    BeforeSystem,
}

impl RendererConfig {
    #[must_use]
    pub fn style_faces(&self) -> StyleFaces<'_> {
        StyleFaces {
            regular_weight: self.font_weight,
            regular_axes: &self.font_axes,
            bold: &self.font_bold,
            italic: &self.font_italic,
            bold_italic: &self.font_bold_italic,
        }
    }

    /// Whether both draw with the same fonts, whatever their sizes. A
    /// caller deciding on a [`Renderer::reload_font`] compares the size it
    /// configured itself: the physical one also moves with the window's
    /// scale and the user's zoom.
    #[must_use]
    pub fn same_fonts(&self, other: &Self) -> bool {
        self.same_stack(other) && self.cell_scale == other.cell_scale
    }

    /// Whether one [`FontStack`] serves both. It holds the features each
    /// face is shaped with beside the faces.
    fn same_stack(&self, other: &Self) -> bool {
        self.font_family == other.font_family
            && self.font_features == other.font_features
            && self.font_fallbacks == other.font_fallbacks
            && self.font_weight == other.font_weight
            && self.font_axes == other.font_axes
            && self.font_bold == other.font_bold
            && self.font_italic == other.font_italic
            && self.font_bold_italic == other.font_bold_italic
    }

    fn font_size(&self) -> f32 {
        self.font_size_physical_px
            .unwrap_or(DEFAULT_FONT_SIZE_PHYSICAL_PX)
    }

    fn cell_scale(&self) -> [f32; 2] {
        self.cell_scale.unwrap_or([1.0, 1.0])
    }
}

/// Image-atlas side ceiling; the actual side is clamped to the adapter's
/// 2D limit. The 256 MiB `Rgba8` sheet is allocated on first image
/// upload, so an image-free session never pays for it.
pub const MAX_ATLAS_SIDE: u32 = 8192;

/// Floor for a downlevel adapter: below this no useful shelf fits, and
/// the packer's side must stay non-zero whatever the adapter claims.
const MIN_ATLAS_SIDE: NonZeroU32 = match NonZeroU32::new(256) {
    Some(side) => side,
    None => NonZeroU32::MIN,
};

const fn atlas_side(ceiling: u32, adapter_max_2d: u32) -> NonZeroU32 {
    let clamped = if ceiling < adapter_max_2d {
        ceiling
    } else {
        adapter_max_2d
    };
    if clamped <= MIN_ATLAS_SIDE.get() {
        return MIN_ATLAS_SIDE;
    }
    match NonZeroU32::new(clamped) {
        Some(side) => side,
        None => MIN_ATLAS_SIDE,
    }
}

fn new_instance() -> Instance {
    Instance::new(InstanceDescriptor {
        backends: Backends::PRIMARY,
        ..InstanceDescriptor::new_without_display_handle()
    })
}

async fn request_adapter(
    instance: &Instance,
    compatible_surface: Option<&Surface<'_>>,
) -> Result<Adapter, RendererError> {
    instance
        .request_adapter(&RequestAdapterOptions {
            power_preference: PowerPreference::HighPerformance,
            compatible_surface,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await
        .map_err(|_| RendererError::NoAdapter)
}

async fn request_device(adapter: &Adapter) -> Result<(Device, Queue), RendererError> {
    adapter
        .request_device(&DeviceDescriptor {
            label: Some("felis-render-wgpu device"),
            required_features: UploadMode::for_adapter(adapter).required_features(),
            required_limits: adapter.limits(),
            default_queue: wgpu::QueueDescriptor::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            // Not `Performance`: on NVIDIA/Vulkan its pre-mapped
            // allocator blocks add ~120 MB to RSS (142 MB vs 22 MB on
            // the /dev/nvidiactl mapping) for allocations that are
            // tiny and rare here.
            memory_hints: MemoryHints::MemoryUsage,
            trace: Trace::Off,
        })
        .await
        .map_err(|e| RendererError::RequestDevice(e.to_string()))
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches (focus, blink phase, a pending repaint, one-shot log latches), not disjoint states of one machine"
)]
pub struct Renderer {
    device: Device,
    queue: Queue,
    format: TextureFormat,
    width: u32,
    height: u32,
    theme: ThemeState,
    /// The alpha representation of the target the last frame drew.
    output: AlphaOutput,
    /// Set from the moment a frame locks its glyph sheet until it submits.
    broken: bool,
    glyph_repaint_pending: bool,
    glyph_atlas_thrash_logged: bool,
    image_atlas_overflow_logged: bool,
    /// Images whose current pixels are not in the atlas.
    image_pending: Vec<ImageId>,
    /// Defaults to `true`: winit creates the window focused on every
    /// target platform.
    window_focused: bool,
    cursor_blink_visible: bool,
    selection: Option<SelectionRange>,
    preedit: Option<PreeditOverlay>,
    search: Option<SearchOverlay>,
    confirm: Option<ConfirmOverlay>,
    link_preview: Option<LinkPreviewOverlay>,
    /// Bottom rows the last `build_cell_instances` handed to the client's
    /// own chrome; read by the image builders, which run after it.
    chrome_rows: u16,
    content_origin_px: [f32; 2],
    layouts: PipelineLayouts,
    pipelines: CellPipelines,
    text_alpha_correction: bool,
    upload_mode: UploadMode,
    uploader: TextureUploader,
    viewport_bgl: wgpu::BindGroupLayout,
    viewport: UniformRing,
    viewport_written: ViewportUniform,
    bg_buffer: GrowingInstanceBuffer<BgInstance>,
    fg_buffer: GrowingInstanceBuffer<FgInstance>,
    deco_buffer: GrowingInstanceBuffer<DecorationInstance>,
    image_under_bg_buffer: GrowingInstanceBuffer<ImgInstance>,
    image_under_text_buffer: GrowingInstanceBuffer<ImgInstance>,
    image_above_buffer: GrowingInstanceBuffer<ImgInstance>,
    glyphs: GlyphCache,
    images: ImageAtlas,
    shaper: felis_shaping::Shaper,
    font_files: Vec<PathBuf>,
    font_files_mode: FontFilesMode,
    shape_frame: ShapeFrame,
    cells: RowCache,
    image_scratch_under_bg: Vec<ImgInstance>,
    image_scratch_under_text: Vec<ImgInstance>,
    image_scratch_above: Vec<ImgInstance>,
    post: Option<PostChain>,
    /// Kept to rebuild the chain for a target of another format.
    post_sources: Vec<PostStageSource>,
    post_clock: PostClock,
    /// Kept even with no stage, so a shader enabled by a live reload
    /// starts from the current state rather than the origin.
    trail_state: TrailState,
    mouse_state: MouseState,
    last_counts: Option<DrawCounts>,
}

#[derive(Clone, Copy)]
struct DrawCounts {
    bg: u32,
    fg: u32,
    deco: u32,
    img_under_bg: u32,
    img_under_text: u32,
    img_above: u32,
}

#[cfg(test)]
pub(crate) mod test_gpu {
    use super::{Backends, Instance, InstanceDescriptor, PostStageSource};
    #[cfg(not(windows))]
    use super::{Device, Queue, UploadMode, warmup};

    /// `limits` overrides what the noop adapter reports.
    pub(crate) fn noop_instance(limits: Option<wgpu::Limits>) -> Instance {
        let mut desc = InstanceDescriptor {
            backends: Backends::NOOP,
            ..InstanceDescriptor::new_without_display_handle()
        };
        desc.backend_options.noop = wgpu::NoopBackendOptions {
            enable: true,
            limits,
            ..wgpu::NoopBackendOptions::default()
        };
        Instance::new(desc)
    }

    /// wgpu-core validates pipelines, bind groups and passes on the noop
    /// backend too, so a mismatch fails here without a GPU.
    #[cfg(not(windows))]
    pub(crate) fn noop_device() -> (Device, Queue, UploadMode) {
        let instance = noop_instance(None);
        warmup::block_on(async {
            let adapter = super::request_adapter(&instance, None)
                .await
                .expect("noop adapter");
            let (device, queue) = super::request_device(&adapter).await.expect("device");
            (device, queue, UploadMode::for_adapter(&adapter))
        })
    }

    pub(crate) fn stage_source(label: &str, wgsl: &str) -> PostStageSource {
        PostStageSource {
            label: label.to_owned(),
            wgsl: wgsl.to_owned(),
            params: Vec::new(),
        }
    }
}

fn log_refused_stage(refused: &Refused<'_>) {
    tracing::error!(
        stage = refused.source_index,
        label = refused.label,
        err = %refused.error,
        "post-process stage refused; the chain runs without it",
    );
}

fn resolve_font_stack(
    warmup: Option<&mut Warmup>,
    cfg: &RendererConfig,
) -> Result<FontStack, RendererError> {
    match warmup.and_then(|w| w.take_fonts(cfg)) {
        Some(stack) => Ok(stack?),
        None => Ok(discover_fonts(
            &cfg.font_files,
            cfg.font_files_mode,
            cfg.font_family.as_deref(),
            &cfg.font_features,
            &cfg.font_fallbacks,
            &cfg.style_faces(),
        )?),
    }
}

/// The stack [`Renderer::new_with_config`] would resolve from `cfg`,
/// described rather than kept.
pub fn describe_fonts(cfg: &RendererConfig) -> Result<StackDescription, ShapingError> {
    discover_fonts(
        &cfg.font_files,
        cfg.font_files_mode,
        cfg.font_family.as_deref(),
        &cfg.font_features,
        &cfg.font_fallbacks,
        &cfg.style_faces(),
    )
    .map(|stack| stack.describe())
}

fn discover_fonts(
    files: &[PathBuf],
    mode: FontFilesMode,
    family: Option<&str>,
    features: &[String],
    fallbacks: &[FaceSpec],
    styles: &StyleFaces<'_>,
) -> Result<FontStack, ShapingError> {
    if files.is_empty() {
        return FontStack::auto_discover(family, features, fallbacks, styles);
    }
    match mode {
        FontFilesMode::Replace => {
            FontStack::discover_in_files(files, family, features, fallbacks, styles)
        }
        FontFilesMode::BeforeSystem => {
            FontStack::discover_files_first(files, family, features, fallbacks, styles)
        }
    }
}

impl Renderer {
    /// Pipelines are built for `format`, the format of the target the
    /// renderer will mostly draw into; a target of another format
    /// rebuilds them on its first render.
    pub fn new(
        ctx: &RenderContext,
        cfg: &RendererConfig,
        fonts: FontSource<'_>,
        format: TextureFormat,
    ) -> Result<Self, RendererError> {
        let stack = match fonts {
            FontSource::Stack(stack) => stack,
            FontSource::Warm(warmup) => resolve_font_stack(Some(warmup), cfg)?,
            FontSource::Discover => resolve_font_stack(None, cfg)?,
        };
        Ok(Self::build(ctx, format, cfg, stack))
    }

    fn build(
        ctx: &RenderContext,
        format: TextureFormat,
        cfg: &RendererConfig,
        stack: FontStack,
    ) -> Self {
        let (device, queue, upload_mode) = (ctx.device.clone(), ctx.queue.clone(), ctx.upload_mode);
        let (width, height) = (1, 1);
        let adapter_max_2d = device.limits().max_texture_dimension_2d;

        let viewport_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("felis viewport bgl"),
            entries: &viewport_bind_group_layout_entries(),
        });
        let atlas_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("felis atlas bgl"),
            entries: &atlas_bind_group_layout_entries(),
        });
        let glyph_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("felis glyph bgl"),
            entries: &glyph_bind_group_layout_entries(),
        });

        let initial_viewport = ViewportUniform::new(width, height);
        let mut viewport = UniformRing::new("felis viewport uniform", upload_mode);
        viewport.write(&device, &queue, bytemuck::bytes_of(&initial_viewport));
        viewport.prepare_bind_group(|buf| viewport_bind_group(&device, &viewport_bgl, buf));

        let layouts = PipelineLayouts::new(&device, &viewport_bgl, &glyph_bgl, &atlas_bgl);
        let pipelines = CellPipelines::new(&device, &layouts, format, cfg.text_alpha_correction);

        let glyph_side = atlas_side(GLYPH_ATLAS_SIDE, adapter_max_2d);
        let image_side = atlas_side(MAX_ATLAS_SIDE, adapter_max_2d);
        let glyphs = GlyphCache::new(
            ctx,
            &glyph_bgl,
            stack,
            cfg.font_size(),
            cfg.cell_scale(),
            cfg.font_features.clone(),
            glyph_side,
        );
        let images = ImageAtlas::new(&device, upload_mode, &atlas_bgl, image_side);
        let uploader = TextureUploader::new(&device, upload_mode);

        // Logged on `felis::mem`, the target the client logs its RSS
        // milestones on.
        #[expect(
            clippy::items_after_statements,
            reason = "kept beside its only use in this footprint-trace block rather than hoisted away from context"
        )]
        const MIB: f64 = 1024.0 * 1024.0;
        let glyph_texels = u64::from(glyph_side.get()) * u64::from(glyph_side.get());
        let image_texels = u64::from(image_side.get()) * u64::from(image_side.get());
        tracing::info!(
            target: "felis::mem",
            glyph_side = glyph_side.get(),
            image_side = image_side.get(),
            glyph_atlas_mib = glyph_texels as f64 / MIB,
            image_atlas_mib_on_demand = (image_texels * 4) as f64 / MIB,
            ?upload_mode,
            "GPU atlas allocation budget",
        );

        // A refused shader is not a refused window: drop that stage, as a
        // live reload does.
        let output = AlphaOutput::Straight;
        let post = PostChain::new(
            &device,
            format,
            output,
            upload_mode,
            (width, height),
            &cfg.post_stages,
            &mut log_refused_stage,
        );

        let theme = ThemeState::new(
            &Theme::from_config(&cfg.theme),
            bg_alpha(output, post.is_some()),
        );

        let cells = RowCache::new(device.limits().max_buffer_size);
        Self {
            device,
            queue,
            format,
            width,
            height,
            theme,
            output,
            broken: false,
            glyph_repaint_pending: false,
            glyph_atlas_thrash_logged: false,
            image_atlas_overflow_logged: false,
            image_pending: Vec::new(),
            window_focused: true,
            cursor_blink_visible: true,
            selection: None,
            preedit: None,
            search: None,
            confirm: None,
            link_preview: None,
            chrome_rows: 0,
            content_origin_px: [0.0, 0.0],
            layouts,
            pipelines,
            text_alpha_correction: cfg.text_alpha_correction,
            upload_mode,
            uploader,
            viewport_bgl,
            viewport,
            viewport_written: initial_viewport,
            bg_buffer: GrowingInstanceBuffer::new("felis bg instances", upload_mode),
            fg_buffer: GrowingInstanceBuffer::new("felis fg instances", upload_mode),
            deco_buffer: GrowingInstanceBuffer::new("felis decoration instances", upload_mode),
            image_under_bg_buffer: GrowingInstanceBuffer::new(
                "felis image-under-bg instances",
                upload_mode,
            ),
            image_under_text_buffer: GrowingInstanceBuffer::new(
                "felis image-under-text instances",
                upload_mode,
            ),
            image_above_buffer: GrowingInstanceBuffer::new(
                "felis image-above instances",
                upload_mode,
            ),
            glyphs,
            images,
            shaper: felis_shaping::Shaper::new(),
            font_files: cfg.font_files.clone(),
            font_files_mode: cfg.font_files_mode,
            shape_frame: ShapeFrame::empty(),
            cells,
            image_scratch_under_bg: Vec::new(),
            image_scratch_under_text: Vec::new(),
            image_scratch_above: Vec::new(),
            post,
            post_sources: cfg.post_stages.clone(),
            post_clock: PostClock::new(cfg.clock_origin.unwrap_or_else(Instant::now)),
            trail_state: TrailState::default(),
            mouse_state: MouseState::default(),
            last_counts: None,
        }
    }

    #[must_use]
    pub const fn cell_metrics(&self) -> CellMetrics {
        self.glyphs.cell_metrics()
    }

    /// Rebuilds the whole chain. A stage that fails validation is logged
    /// and dropped while the rest still run, so the chain is the stages
    /// that loaded, in order.
    pub fn set_post_stages(&mut self, stages: &[PostStageSource]) {
        self.post_sources = stages.to_vec();
        self.rebuild_post_chain();
    }

    fn rebuild_post_chain(&mut self) {
        self.post = if self.post_sources.is_empty() {
            None
        } else {
            PostChain::new(
                &self.device,
                self.format,
                self.output,
                self.upload_mode,
                (self.width, self.height),
                &self.post_sources,
                &mut log_refused_stage,
            )
        };
        self.sync_theme_output();
    }

    fn sync_theme_output(&mut self) {
        if self
            .theme
            .set_output(bg_alpha(self.output, self.post.is_some()))
        {
            self.cells.invalidate();
        }
    }

    /// Follows the target: a format change rebuilds the pipelines and the
    /// post chain, as an alpha change does the chain, whose finishing pass
    /// converts to the target's alpha; a size change resizes the chain.
    /// An alpha change also re-resolves the theme, whose default
    /// background reaches cell instances, not just the clear color.
    fn adopt(&mut self, spec: TargetSpec) {
        let alpha_changed = spec.alpha != self.output;
        self.output = spec.alpha;
        if spec.format != self.format {
            self.format = spec.format;
            self.pipelines = CellPipelines::new(
                &self.device,
                &self.layouts,
                spec.format,
                self.text_alpha_correction,
            );
            (self.width, self.height) = spec.size;
            self.rebuild_post_chain();
        } else if alpha_changed && self.post.is_some() {
            (self.width, self.height) = spec.size;
            self.rebuild_post_chain();
        } else if spec.size != (self.width, self.height) {
            (self.width, self.height) = spec.size;
            if let Some(post) = self.post.as_mut() {
                post.resize(&self.device, self.width, self.height);
            }
        }
        self.sync_theme_output();
    }

    /// (Re)starts the animation of the stage at `stage` in the slice
    /// [`Self::set_post_stages`] was given, from `at`. `false` when that
    /// stage did not load, so nothing will draw the run.
    pub fn start_post_animation(&mut self, stage: usize, at: Instant, duration: Duration) -> bool {
        self.post.as_mut().is_some_and(|chain| {
            chain.start_animation(
                stage,
                AnimationRun {
                    start: at,
                    duration,
                },
            )
        })
    }

    /// Drops the run of the stage at `stage`, which then reads as idle.
    pub fn stop_post_animation(&mut self, stage: usize) {
        if let Some(chain) = self.post.as_mut() {
            chain.stop_animation(stage);
        }
    }

    #[must_use]
    pub const fn has_post_shader(&self) -> bool {
        self.post.is_some()
    }

    /// The client owns the easing clock: only it can arm and drop the
    /// frame timer the animation's end must stop.
    pub const fn set_trail_state(&mut self, state: TrailState) {
        self.trail_state = state;
    }

    pub const fn set_mouse_state(&mut self, state: MouseState) {
        self.mouse_state = state;
    }

    /// Cursor rectangle in UV space (origin top-left), the same rectangle
    /// the cell pass paints for `style`, so a bar or underline cursor
    /// trails its own thin shape.
    /// `target_size` is the size of the target the next frame renders
    /// into, which a resize changes before that frame adopts it.
    #[must_use]
    pub fn cursor_rect_uv(
        &self,
        screen: &ScreenBuffer,
        row: u16,
        col: u16,
        target_size: (u32, u32),
    ) -> [f32; 4] {
        let [x, y, w, h] = cursor_rect_px(
            self.glyphs.cell_metrics(),
            self.content_origin_px,
            row,
            screen.char_span(row, col),
            screen.cursor_style(),
        );
        let (vw, vh) = (target_size.0.max(1) as f32, target_size.1.max(1) as f32);
        [x / vw, y / vh, w / vw, h / vh]
    }

    pub fn apply_theme_override(&mut self, channel: ThemeChannel, rgb: Option<(u8, u8, u8)>) {
        self.theme.apply_channel_override(channel, rgb);
        self.cells.invalidate();
    }

    /// Resolved at paint time, so the recolor reaches cells already on
    /// screen: a cell stores the palette index, never a color.
    pub fn apply_palette_override(&mut self, index: u8, rgb: Option<(u8, u8, u8)>) {
        self.theme.apply_palette_override(index, rgb);
        self.cells.invalidate();
    }

    /// Bare `OSC 104`; see [`ThemeState::reset_palette_overrides`].
    pub fn reset_palette_overrides(&mut self) {
        self.theme.reset_palette_overrides();
        self.cells.invalidate();
    }

    /// See [`ThemeState::reset_session_colors`].
    pub fn reset_session_colors(&mut self) {
        self.theme.reset_session_colors();
        self.cells.invalidate();
    }

    /// Resolved at paint time, so the flip reaches scrollback rows with
    /// no re-transmission; image pixels and client chrome stay untouched.
    /// No invalidation: reverse video is part of the row-cache key.
    pub const fn set_reverse_video(&mut self, on: bool) {
        self.theme.set_reverse_video(on);
    }

    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme.set_theme(theme);
        self.cells.invalidate();
    }

    /// Draws with the fonts of `to`, its size included, given that `from`
    /// describes the ones in use. They are discovered again only when `to`
    /// needs another stack; if that fails, the one in use stays and takes
    /// the size and cell scale of `to`.
    pub fn reload_font(
        &mut self,
        from: &RendererConfig,
        to: &RendererConfig,
    ) -> Result<(), ShapingError> {
        let discovered = if from.same_stack(to) {
            Ok(())
        } else {
            discover_fonts(
                &self.font_files,
                self.font_files_mode,
                to.font_family.as_deref(),
                &to.font_features,
                &to.font_fallbacks,
                &to.style_faces(),
            )
            .map(|stack| self.glyphs.set_stack(stack, &to.font_features))
        };
        self.glyphs.set_size(to.font_size(), to.cell_scale());
        self.cells.invalidate();
        discovered
    }

    /// Size only, skipping the face discovery [`Self::reload_font`] pays:
    /// on a system with hundreds of faces it dominates the zoom frame
    /// budget and stutters while the chord is held.
    pub fn reload_font_size(&mut self, size_physical_px: f32) -> CellMetrics {
        self.glyphs.reload_font_size(size_physical_px);
        self.cells.invalidate();
        self.glyphs.cell_metrics()
    }

    pub fn set_cell_scale(&mut self, cell_scale: [f32; 2]) -> CellMetrics {
        self.glyphs.set_cell_scale(cell_scale);
        self.cells.invalidate();
        self.glyphs.cell_metrics()
    }

    /// `at` is the time of the focus change, on the clock frames' `now`
    /// reads.
    pub const fn set_window_focused(&mut self, focused: bool, at: Instant) {
        if self.window_focused != focused {
            self.post_clock.focus_changed(at);
        }
        self.window_focused = focused;
    }

    pub const fn set_cursor_blink_visible(&mut self, visible: bool) {
        self.cursor_blink_visible = visible;
    }

    /// Letterbox origin of the last frame, in physical pixels
    /// (docs/explanation/architecture/session-lifecycle.md "Same-user
    /// mirroring"). The client subtracts it when translating mouse
    /// pixels to cells, or clicks land a margin off on a letterboxed
    /// mirror.
    #[must_use]
    // The lint's `.into()` is not const; keep this getter const with the
    // other simple renderer accessors.
    #[allow(clippy::tuple_array_conversions)]
    pub const fn content_origin_px(&self) -> (f32, f32) {
        (self.content_origin_px[0], self.content_origin_px[1])
    }

    pub const fn set_selection(&mut self, range: Option<SelectionRange>) {
        self.selection = range;
    }

    pub fn set_preedit(&mut self, overlay: Option<PreeditOverlay>) {
        self.preedit = overlay.filter(|o| !o.text.is_empty());
    }

    /// Read by the client to resolve the bottom-row precedence at click
    /// time (`painter::bottom_bar_claim`): the composition lives here,
    /// while the search and confirmation states it competes with live on
    /// the client.
    #[must_use]
    pub const fn preedit_active(&self) -> bool {
        self.preedit.is_some()
    }

    pub fn set_search_overlay(&mut self, overlay: Option<SearchOverlay>) {
        self.search = overlay;
    }

    pub fn set_confirm_overlay(&mut self, overlay: Option<ConfirmOverlay>) {
        self.confirm = overlay;
    }

    pub fn set_link_preview_overlay(&mut self, overlay: Option<LinkPreviewOverlay>) {
        self.link_preview = overlay;
    }

    /// Prepares, encodes, submits and (on a surface) presents one frame,
    /// layered per `docs/reference/protocols/kitty-graphics.md`
    /// "Z-ordering". A frame that fails to present has still consumed the
    /// screen's damage; its repaint request is reported by the next frame
    /// that succeeds.
    pub fn render<'t, I: ImageSource>(
        &mut self,
        target: impl Into<RenderTarget<'t>>,
        input: FrameInput<'_, I>,
    ) -> Result<RenderOutcome, RenderError> {
        let mut target = target.into();
        let spec = target.spec();
        // Its uploader may hold writes for slots a reset has handed out
        // since; encoding them would overwrite another renderer's glyphs.
        if self.broken {
            return Err(RenderError::Poisoned);
        }
        self.adopt(spec);
        let FrameInput {
            screen,
            dirty_images,
            images,
            layout,
            viewport,
            viewport_max,
            now,
        } = input;
        let sheet = self.glyphs.sheet();
        let mut sheet = lock_sheet(&sheet);
        self.broken = true;
        let locked_at = sheet.atlas_resets();
        self.populate_glyphs(&mut sheet, screen);
        // After the grid walk, not at the `set_*_overlay` call: a walk
        // that filled the atlas recycles the whole sheet, dropping slots
        // handed out earlier, and its retry re-populates grid glyphs
        // only, which would leave a bar's label or truncation mark absent.
        self.populate_overlay_glyphs(&mut sheet);
        if self.glyphs.atlas_was_reset(&sheet) {
            // Overlay priming filled the sheet, invalidating earlier grid slots.
            // Walking again re-allocates without re-rasterizing before overlay re-priming.
            self.populate_glyphs(&mut sheet, screen);
            self.populate_overlay_glyphs(&mut sheet);
            if self.glyphs.atlas_was_reset(&sheet) {
                self.glyph_repaint_pending = true;
            }
        }
        self.glyphs.release(&mut sheet, locked_at);
        self.upload_dirty_images(dirty_images, images, layout);

        let metrics = self.glyphs.cell_metrics();
        self.build_cell_instances(&sheet, screen, metrics, viewport, viewport_max);
        if self.glyph_repaint_pending {
            // Rows painted around a missing glyph must not outlive the
            // repaint the client is about to request.
            self.cells.invalidate();
        }
        self.build_image_instances(layout);
        self.clip_images_out_of_chrome(screen.rows(), metrics);
        let counts = self.upload_frame_buffers(screen, metrics);
        self.last_counts = Some(counts);

        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("felis frame encoder"),
            });
        self.uploader.encode(&self.device, &mut encoder);
        let acquired = match target.acquire() {
            Ok(acquired) => acquired,
            Err(err) => {
                // The slots this frame published stay in the sheet for
                // every renderer, so their pixels must reach the queue.
                self.queue.submit(std::iter::once(encoder.finish()));
                drop(sheet);
                self.broken = false;
                return Err(err.into());
            }
        };
        let view = acquired.view();
        let cell_target = self.post.as_ref().map_or(view, PostChain::cell_target);
        self.encode_cell_pass(&mut encoder, cell_target, &counts);
        self.encode_post_pass(&mut encoder, view, screen, metrics, viewport, now);
        let submission = self.queue.submit(std::iter::once(encoder.finish()));
        drop(sheet);
        self.broken = false;
        self.mark_instances_submitted(submission.as_ref());
        target.finish(acquired, &self.queue);
        Ok(RenderOutcome {
            repaint: std::mem::replace(&mut self.glyph_repaint_pending, false),
        })
    }

    /// Retries once if a mid-walk reset dropped slots handed out earlier.
    ///
    /// The second pass re-allocates without re-rasterizing because the CPU bitmap cache
    /// survives. A second reset means distinct screen glyphs exceed the whole sheet.
    fn populate_glyphs(&mut self, sheet: &mut GlyphSheet, screen: &ScreenBuffer) {
        self.glyphs.populate_grid(
            sheet,
            screen,
            &mut self.shaper,
            &mut self.uploader,
            &mut self.shape_frame,
        );
        if !self.glyphs.atlas_was_reset(sheet) {
            return;
        }
        self.glyphs.populate_grid(
            sheet,
            screen,
            &mut self.shaper,
            &mut self.uploader,
            &mut self.shape_frame,
        );
        if self.glyphs.atlas_was_reset(sheet) {
            self.glyph_repaint_pending = true;
            if !self.glyph_atlas_thrash_logged {
                // Once per renderer; a per-frame warning at vsync would
                // bury the log.
                self.glyph_atlas_thrash_logged = true;
                tracing::warn!(
                    "glyph atlas filled twice in one frame; some cells paint blank until the screen holds fewer distinct glyphs"
                );
            }
        }
    }

    /// The glyphs the chrome bars and the preedit panel need this frame,
    /// including [`BAR_ELLIPSIS`], which the preview bar synthesizes at
    /// paint time and no overlay's own text carries.
    fn populate_overlay_glyphs(&mut self, sheet: &mut GlyphSheet) {
        let texts = [
            self.preedit.as_ref().map(|o| o.text.as_str()),
            self.search.as_ref().map(|o| o.label.as_str()),
            self.confirm.as_ref().map(|o| o.label.as_str()),
            self.link_preview.as_ref().map(|o| o.text.as_str()),
        ];
        self.glyphs.trim_overlay_clusters();
        for text in texts.into_iter().flatten().filter(|t| !t.is_empty()) {
            self.glyphs
                .populate_overlay_text(sheet, text, &mut self.shaper, &mut self.uploader);
        }
        if self
            .link_preview
            .as_ref()
            .is_some_and(|o| !o.text.is_empty())
        {
            GlyphCache::populate_chars(sheet, [BAR_ELLIPSIS], &mut self.uploader);
        }
    }

    /// Uploads only images a draw shows, and restores them when a full
    /// sheet is recycled; a hidden one waits in `image_pending` until a
    /// draw of it is uncovered (pipeline.md "Image atlas").
    fn upload_dirty_images(
        &mut self,
        dirty_images: &[ImageId],
        images: &impl ImageSource,
        layout: &ImageLayout,
    ) {
        self.queue_pending_images(dirty_images, images);
        if self.upload_visible_pending(images, layout, true).is_empty() {
            return;
        }
        self.images.reset();
        self.queue_pending_images(layout.live_images(), images);
        // At most one reset per frame: what misses an empty sheet would
        // miss it again next frame, so it is dropped rather than retried.
        let skipped = self.upload_visible_pending(images, layout, false);
        self.image_pending.retain(|id| !skipped.contains(id));
        if !skipped.is_empty() && !self.image_atlas_overflow_logged {
            // Once per renderer; a per-frame warning at vsync would bury
            // the log.
            self.image_atlas_overflow_logged = true;
            tracing::warn!(
                skipped = skipped.len(),
                side = self.images.atlas_side(),
                "images do not fit the atlas even when empty; their placements paint nothing"
            );
        }
    }

    /// Deduped in first-mention order: the atlas packs in upload order.
    fn queue_pending_images(&mut self, ids: &[ImageId], images: &impl ImageSource) {
        for &id in ids {
            if !self.image_pending.contains(&id) {
                self.image_pending.push(id);
            }
        }
        self.image_pending
            .retain(|id| images.image_data(*id).is_some());
    }

    /// Returns the visible images the sheet had no room for; they stay
    /// pending. With `stop_when_full`, the first miss ends the pass, since
    /// the caller resets and retries everything.
    fn upload_visible_pending(
        &mut self,
        images: &impl ImageSource,
        layout: &ImageLayout,
        stop_when_full: bool,
    ) -> Vec<ImageId> {
        let mut missed = Vec::new();
        for id in std::mem::take(&mut self.image_pending) {
            let visible = !layout.occluded(id, |over| opaque(images, over));
            if visible {
                let outcome = if missed.is_empty() || !stop_when_full {
                    self.try_upload_image(id, images)
                } else {
                    UploadOutcome::SheetFull
                };
                match outcome {
                    UploadOutcome::Uploaded | UploadOutcome::Missing => continue,
                    UploadOutcome::SheetFull => missed.push(id),
                    UploadOutcome::WriteFailed => {}
                }
            }
            self.image_pending.push(id);
        }
        missed
    }

    /// `Missing` is not an atlas condition and must not trigger the
    /// recovery path.
    fn try_upload_image(&mut self, id: ImageId, images: &impl ImageSource) -> UploadOutcome {
        let Some(data) = images.image_data(id) else {
            return UploadOutcome::Missing;
        };
        match self
            .images
            .upload(&self.device, &mut self.uploader, id, &data, images)
        {
            SlotWrite::Written => UploadOutcome::Uploaded,
            SlotWrite::SheetFull => UploadOutcome::SheetFull,
            SlotWrite::Dropped => UploadOutcome::WriteFailed,
        }
    }

    fn build_cell_instances(
        &mut self,
        sheet: &GlyphSheet,
        screen: &ScreenBuffer,
        metrics: CellMetrics,
        viewport: u32,
        viewport_max: u32,
    ) {
        let frame = CellFrame {
            viewport,
            viewport_max,
            cursor_visible: self.window_focused && self.cursor_blink_visible,
            selection: self.selection,
            reverse_video: self.theme.reverse_video(),
            font_features: self.glyphs.features(),
            atlas_generation: sheet.atlas_resets(),
            preedit: self.preedit.as_ref(),
            search: self.search.as_ref(),
            confirm: self.confirm.as_ref(),
            link_preview: self.link_preview.as_ref(),
        };
        let (_, reserved_bottom_rows) = self.cells.paint_frame(
            screen,
            metrics,
            self.theme.resolved(),
            &self.glyphs.view(sheet),
            &self.shape_frame,
            &frame,
        );
        self.chrome_rows = reserved_bottom_rows;
    }

    /// Trims images out of rows occupied by client chrome.
    ///
    /// Because `z >= 0` images draw after cells (`docs/reference/protocols/kitty-graphics.md`),
    /// bottom-row placements would otherwise cover chrome bars. Clipping quads rather than
    /// reordering passes preserves relative z-order against terminal content.
    fn clip_images_out_of_chrome(&mut self, screen_rows: u16, metrics: CellMetrics) {
        if self.chrome_rows == 0 {
            return;
        }
        let max_y = f32::from(screen_rows.saturating_sub(self.chrome_rows)) * metrics.height as f32;
        for quads in [
            &mut self.image_scratch_under_bg,
            &mut self.image_scratch_under_text,
            &mut self.image_scratch_above,
        ] {
            quads.retain_mut(|quad| {
                clip_img_quad_above(*quad, max_y).is_some_and(|clipped| {
                    *quad = clipped;
                    true
                })
            });
        }
    }

    fn build_image_instances(&mut self, layout: &ImageLayout) {
        let mut unpainted = 0u32;
        for (draws, quads) in [
            (layout.under_bg(), &mut self.image_scratch_under_bg),
            (layout.under_text(), &mut self.image_scratch_under_text),
            (layout.above_text(), &mut self.image_scratch_above),
        ] {
            quads.clear();
            for draw in draws {
                match self
                    .images
                    .slot(draw.image_id)
                    .and_then(|slot| instance_for_draw(draw, slot))
                {
                    Some(instance) => quads.push(instance),
                    None => unpainted += 1,
                }
            }
        }
        let stats = layout.placeholder_stats();
        if stats.virtual_placements > 0 {
            tracing::debug!(
                target: "felis::placeholder",
                vps = stats.virtual_placements,
                ph_cells = stats.cells,
                ph_tiles = stats.tiles,
                ph_no_image = stats.no_image,
                ph_no_vp = stats.no_placement,
                no_slot_draws = unpainted,
                "placeholder pass",
            );
        }
    }

    /// The letterbox origin rides the viewport uniform so every instance
    /// shifts as one block in the shader.
    fn upload_frame_buffers(&mut self, screen: &ScreenBuffer, metrics: CellMetrics) -> DrawCounts {
        self.content_origin_px = letterbox_origin(
            screen.rows(),
            screen.cols(),
            [metrics.width, metrics.height],
            [self.width, self.height],
        );
        let viewport_uniform =
            ViewportUniform::with_origin(self.width, self.height, self.content_origin_px);
        if viewport_uniform != self.viewport_written {
            self.viewport.write(
                &self.device,
                &self.queue,
                bytemuck::bytes_of(&viewport_uniform),
            );
            self.viewport_written = viewport_uniform;
        }
        let (device, bgl) = (&self.device, &self.viewport_bgl);
        self.viewport
            .prepare_bind_group(|buf| viewport_bind_group(device, bgl, buf));
        let cells = &self.cells.out;
        let counts = DrawCounts {
            bg: cells.bg.len() as u32,
            fg: cells.fg.len() as u32,
            deco: cells.deco.len() as u32,
            img_under_bg: self.image_scratch_under_bg.len() as u32,
            img_under_text: self.image_scratch_under_text.len() as u32,
            img_above: self.image_scratch_above.len() as u32,
        };
        self.bg_buffer.upload(
            &self.device,
            &self.queue,
            cast_slice(&cells.bg),
            Some(self.cells.updates(size_of::<BgInstance>(), 0)),
        );
        self.fg_buffer.upload(
            &self.device,
            &self.queue,
            cast_slice(&cells.fg),
            Some(self.cells.updates(size_of::<FgInstance>(), 1)),
        );
        self.deco_buffer.upload(
            &self.device,
            &self.queue,
            cast_slice(&cells.deco),
            Some(self.cells.updates(size_of::<DecorationInstance>(), 2)),
        );
        if !self.image_scratch_under_bg.is_empty() {
            self.image_under_bg_buffer.upload(
                &self.device,
                &self.queue,
                cast_slice(&self.image_scratch_under_bg),
                None,
            );
        }
        if !self.image_scratch_under_text.is_empty() {
            self.image_under_text_buffer.upload(
                &self.device,
                &self.queue,
                cast_slice(&self.image_scratch_under_text),
                None,
            );
        }
        if !self.image_scratch_above.is_empty() {
            self.image_above_buffer.upload(
                &self.device,
                &self.queue,
                cast_slice(&self.image_scratch_above),
                None,
            );
        }
        counts
    }

    fn mark_instances_submitted(&mut self, submission: Option<&wgpu::SubmissionIndex>) {
        self.bg_buffer.submitted(submission);
        self.fg_buffer.submitted(submission);
        self.deco_buffer.submitted(submission);
        self.image_under_bg_buffer.submitted(submission);
        self.image_under_text_buffer.submitted(submission);
        self.image_above_buffer.submitted(submission);
        self.viewport.submitted(submission);
        if let Some(post) = self.post.as_mut() {
            post.submitted(submission);
        }
    }

    fn encode_cell_pass(
        &self,
        encoder: &mut CommandEncoder,
        cell_target: &TextureView,
        counts: &DrawCounts,
    ) {
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            label: Some("felis cell pass"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: cell_target,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(wgpu_color(self.theme.clear_rgba())),
                    store: StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let Some(viewport_bg) = self.viewport.bind_group() else {
            return;
        };
        pass.set_bind_group(0, viewport_bg, &[]);
        // Images under the cell backgrounds. The image bind group is
        // `None` until the first upload, so the lazy atlas folds into
        // the draw guard.
        if let (Some(buf), Some(bg), true) = (
            self.image_under_bg_buffer.buffer(),
            self.images.bind_group(),
            counts.img_under_bg > 0,
        ) {
            pass.set_pipeline(&self.pipelines.image);
            pass.set_bind_group(1, bg, &[]);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, 0..counts.img_under_bg);
        }
        if let (Some(buf), true) = (self.bg_buffer.buffer(), counts.bg > 0) {
            pass.set_pipeline(&self.pipelines.bg);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, 0..counts.bg);
        }
        // Above the backgrounds, below text: the common `z=-1` tier
        // (yazi previews).
        if let (Some(buf), Some(bg), true) = (
            self.image_under_text_buffer.buffer(),
            self.images.bind_group(),
            counts.img_under_text > 0,
        ) {
            pass.set_pipeline(&self.pipelines.image);
            pass.set_bind_group(1, bg, &[]);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, 0..counts.img_under_text);
        }
        if let (Some(buf), true) = (self.fg_buffer.buffer(), counts.fg > 0) {
            pass.set_pipeline(&self.pipelines.fg);
            pass.set_bind_group(1, self.glyphs.bind_group(), &[]);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, 0..counts.fg);
        }
        // After the glyphs, so a strikethrough sits over the ink and an
        // underline crosses descenders.
        if let (Some(buf), true) = (self.deco_buffer.buffer(), counts.deco > 0) {
            pass.set_pipeline(&self.pipelines.deco);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, 0..counts.deco);
        }
        if let (Some(buf), Some(bg), true) = (
            self.image_above_buffer.buffer(),
            self.images.bind_group(),
            counts.img_above > 0,
        ) {
            pass.set_pipeline(&self.pipelines.image);
            pass.set_bind_group(1, bg, &[]);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..4, 0..counts.img_above);
        }
    }

    /// The cursor gate mirrors `CellPainter`'s, so a shader is told the
    /// cursor is visible exactly when one was painted.
    fn encode_post_pass(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        screen: &ScreenBuffer,
        metrics: CellMetrics,
        viewport: u32,
        now: Instant,
    ) {
        let theme = self.theme.resolved();
        let time = self.post_clock.tick(now);
        if let Some(post) = self.post.as_mut() {
            let cursor = screen.cursor();
            let cursor_visible = cursor.visible
                && self.window_focused
                && self.cursor_blink_visible
                && viewport == 0
                && cursor.row < screen.rows()
                && cursor.col < screen.cols();
            post.encode(
                encoder,
                &self.device,
                &self.queue,
                view,
                StageInputs {
                    time,
                    frame: PostFrame {
                        cell_size_px: [metrics.width as f32, metrics.height as f32],
                        theme,
                        // The cell pass resolves the cursor against the
                        // cell's fg under reverse video; the contract
                        // reports the theme-level color.
                        cursor_color: theme.cursor.unwrap_or(theme.fg),
                        cursor_style: screen.cursor_style(),
                        cursor_visible,
                        focused: self.window_focused,
                    },
                    trail: self.trail_state,
                    mouse: self.mouse_state,
                    stage_index: 0,
                },
            );
        }
    }
}

/// A post-process chain composites in linear premultiplied alpha and
/// converts at its end, so the cell pass under it draws that.
const fn bg_alpha(output: AlphaOutput, post_chain: bool) -> BgAlpha {
    match (output, post_chain) {
        (AlphaOutput::Opaque, _) => BgAlpha::Opaque,
        (_, true) => BgAlpha::PremultipliedLinear,
        (AlphaOutput::Straight, false) => BgAlpha::Straight,
        (AlphaOutput::Premultiplied, false) => BgAlpha::PremultipliedSrgb,
    }
}

fn viewport_bind_group(
    device: &Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &Buffer,
) -> BindGroup {
    device.create_bind_group(&BindGroupDescriptor {
        label: Some("felis viewport bg"),
        layout,
        entries: &[BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    })
}

/// `None` when the slot holds another size of the image than the layout
/// was computed against: the upload of a replacement lags the layout,
/// and a source rectangle for one size samples outside a slot of the
/// other.
fn instance_for_draw(draw: &ImageDraw, slot: ImageSlot) -> Option<ImgInstance> {
    if [slot.width, slot.height] != draw.image_size || slot.width == 0 || slot.height == 0 {
        return None;
    }
    let [sx, sy, sw, sh] = draw.src;
    let [dx, dy, dw, dh] = draw.dst;
    let du = slot.uv_max[0] - slot.uv_min[0];
    let dv = slot.uv_max[1] - slot.uv_min[1];
    let inv_w = 1.0 / slot.width as f32;
    let inv_h = 1.0 / slot.height as f32;
    Some(ImgInstance {
        origin_px: [dx, dy],
        size_px: [dw, dh],
        uv_min: [
            du.mul_add(sx * inv_w, slot.uv_min[0]),
            dv.mul_add(sy * inv_h, slot.uv_min[1]),
        ],
        uv_max: [
            du.mul_add((sx + sw) * inv_w, slot.uv_min[0]),
            dv.mul_add((sy + sh) * inv_h, slot.uv_min[1]),
        ],
        opacity: 1.0,
        _pad: [0.0; 3],
    })
}

fn wgpu_color([r, g, b, a]: [f32; 4]) -> Color {
    let [r, g, b, a] = [r, g, b, a].map(f64::from);
    Color { r, g, b, a }
}

/// Selects `(mode, premultiply)` for surface composition.
///
/// Translucent requests prefer `PostMultiplied`, then `PreMultiplied` or `Inherit`.
/// On macOS, `CoreAnimation` composites premultiplied unconditionally even when
/// `PostMultiplied` is selected, so macOS premultiplies in both modes.
#[must_use]
fn select_alpha_mode(
    available: &[wgpu::CompositeAlphaMode],
    opacity: f32,
) -> (wgpu::CompositeAlphaMode, bool) {
    use wgpu::CompositeAlphaMode::{Inherit, PostMultiplied, PreMultiplied};

    let opaque_default = available
        .first()
        .copied()
        .unwrap_or(wgpu::CompositeAlphaMode::Opaque);
    if opacity >= 1.0 {
        return (opaque_default, false);
    }

    let has = |m: wgpu::CompositeAlphaMode| available.contains(&m);
    if has(PostMultiplied) {
        (PostMultiplied, cfg!(target_os = "macos"))
    } else if has(PreMultiplied) {
        (PreMultiplied, true)
    } else if has(Inherit) {
        (Inherit, true)
    } else {
        tracing::warn!(
            ?available,
            "no transparent composite-alpha mode; rendering opaque despite opacity < 1.0"
        );
        (opaque_default, false)
    }
}

struct PipelineLayouts {
    module: wgpu::ShaderModule,
    bg: PipelineLayout,
    fg: PipelineLayout,
    image: PipelineLayout,
}

impl PipelineLayouts {
    fn new(
        device: &Device,
        viewport_bgl: &wgpu::BindGroupLayout,
        glyph_bgl: &wgpu::BindGroupLayout,
        atlas_bgl: &wgpu::BindGroupLayout,
    ) -> Self {
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("felis shader"),
            source: ShaderSource::Wgsl(pipeline::SHADER_SOURCE.into()),
        });
        let bg = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("felis bg pipeline layout"),
            bind_group_layouts: &[Some(viewport_bgl)],
            immediate_size: 0,
        });
        let fg = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("felis fg pipeline layout"),
            bind_group_layouts: &[Some(viewport_bgl), Some(glyph_bgl)],
            immediate_size: 0,
        });
        let image = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("felis image pipeline layout"),
            bind_group_layouts: &[Some(viewport_bgl), Some(atlas_bgl)],
            immediate_size: 0,
        });
        Self {
            module,
            bg,
            fg,
            image,
        }
    }
}

struct CellPipelines {
    bg: RenderPipeline,
    fg: RenderPipeline,
    deco: RenderPipeline,
    image: RenderPipeline,
}

impl CellPipelines {
    fn new(
        device: &Device,
        layouts: &PipelineLayouts,
        format: TextureFormat,
        text_alpha_correction: bool,
    ) -> Self {
        let module = &layouts.module;
        let linear_correction = [(
            "linear_correction",
            f64::from(u8::from(text_alpha_correction && format.has_srgb_suffix())),
        )];
        let [d1, d2, d3, d4] = felis_shaping::DILATION_THRESHOLDS.map(f64::from);
        let fg_constants = [
            linear_correction[0],
            ("mono_lanes", f64::from(u8::from(glyph_cache::MONO_LANES))),
            ("dilation_1", d1),
            ("dilation_2", d2),
            ("dilation_3", d3),
            ("dilation_4", d4),
        ];
        let spec = |layout, vs_entry, fs_entry, buffer_layout, blend, constants| PipelineSpec {
            layout,
            vs_entry,
            fs_entry,
            buffer_layout,
            blend,
            constants,
        };
        Self {
            bg: build_pipeline(
                device,
                module,
                format,
                spec(
                    &layouts.bg,
                    "bg_vs",
                    "bg_fs",
                    bg_instance_layout(),
                    None,
                    &[],
                ),
            ),
            fg: build_pipeline(
                device,
                module,
                format,
                spec(
                    &layouts.fg,
                    "fg_vs",
                    "fg_fs",
                    fg_instance_layout(),
                    Some(BlendState::ALPHA_BLENDING),
                    &fg_constants,
                ),
            ),
            deco: build_pipeline(
                device,
                module,
                format,
                spec(
                    &layouts.bg,
                    "deco_vs",
                    "deco_fs",
                    decoration_instance_layout(),
                    Some(BlendState::ALPHA_BLENDING),
                    &linear_correction,
                ),
            ),
            image: build_pipeline(
                device,
                module,
                format,
                spec(
                    &layouts.image,
                    "image_vs",
                    "image_fs",
                    img_instance_layout(),
                    Some(BlendState::ALPHA_BLENDING),
                    &[],
                ),
            ),
        }
    }
}

struct PipelineSpec<'a> {
    layout: &'a PipelineLayout,
    vs_entry: &'a str,
    fs_entry: &'a str,
    buffer_layout: VertexBufferLayout<'a>,
    blend: Option<BlendState>,
    /// The shader's `override` values for the fragment stage.
    constants: &'a [(&'a str, f64)],
}

fn build_pipeline(
    device: &Device,
    module: &wgpu::ShaderModule,
    format: TextureFormat,
    spec: PipelineSpec<'_>,
) -> RenderPipeline {
    device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("felis cell pipeline"),
        layout: Some(spec.layout),
        vertex: VertexState {
            module,
            entry_point: Some(spec.vs_entry),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: spec.constants,
                ..wgpu::PipelineCompilationOptions::default()
            },
            buffers: &[Some(spec.buffer_layout)],
        },
        fragment: Some(FragmentState {
            module,
            entry_point: Some(spec.fs_entry),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: spec.constants,
                ..wgpu::PipelineCompilationOptions::default()
            },
            targets: &[Some(ColorTargetState {
                format,
                blend: spec.blend,
                write_mask: ColorWrites::ALL,
            })],
        }),
        primitive: PrimitiveState {
            // `cull_mode: None` sidesteps the strip winding after the
            // flip-Y projection; 2D has no overdraw to save.
            topology: PrimitiveTopology::TriangleStrip,
            strip_index_format: None,
            front_face: FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::float_cmp)]
    #![cfg_attr(
        windows,
        allow(
            dead_code,
            reason = "the pinned-font tests are compiled out on Windows"
        )
    )]

    use felis_render_core::ImageData;

    use super::*;

    #[cfg(not(windows))]
    mod settings_state_machine;
    #[cfg(not(windows))]
    mod shared_sheets;

    /// One edit each, of the settings a font stack is built from.
    fn stack_edits(base: &RendererConfig) -> [RendererConfig; 8] {
        let edit = |change: fn(&mut RendererConfig)| {
            let mut cfg = base.clone();
            change(&mut cfg);
            cfg
        };
        [
            edit(|cfg| cfg.font_family = Some("Hack".to_owned())),
            edit(|cfg| cfg.font_fallbacks = vec![FaceSpec::named("Noto Sans CJK JP")]),
            edit(|cfg| cfg.font_features = vec!["calt".to_owned()]),
            edit(|cfg| cfg.font_weight = Some(500)),
            edit(|cfg| {
                cfg.font_axes = vec![AxisSetting {
                    tag: *b"wdth",
                    value: 90.0,
                }];
            }),
            edit(|cfg| cfg.font_bold.weight = Some(800)),
            edit(|cfg| cfg.font_italic = FaceSpec::named("Iosevka")),
            edit(|cfg| cfg.font_bold_italic = FaceSpec::named("Iosevka")),
        ]
    }

    /// Font files that cannot be read make every discovery fail, which
    /// shows whether a reload ran one.
    #[cfg(not(windows))]
    #[test]
    fn a_font_reload_runs_a_discovery_only_for_another_stack() {
        let ctx = test_context(&test_gpu::noop_instance(None), None);
        let old = RendererConfig {
            font_files: vec!["/nonexistent/face.otf".into()],
            ..RendererConfig::default()
        };
        let mut renderer = test_renderer(&ctx, &old, TextureFormat::Rgba8UnormSrgb);
        let resized = RendererConfig {
            font_size_physical_px: Some(28.0),
            cell_scale: Some([1.0, 1.2]),
            ..old.clone()
        };
        renderer
            .reload_font(&old, &resized)
            .expect("the same stack");
        let metrics = renderer.cell_metrics();

        renderer
            .reload_font(&resized, &old)
            .expect("the same stack");
        assert_ne!(renderer.cell_metrics(), metrics);
        for edited in stack_edits(&resized) {
            renderer
                .reload_font(&old, &edited)
                .expect_err("another stack");
            assert_eq!(
                renderer.cell_metrics(),
                metrics,
                "the size and cell scale apply to the faces kept",
            );
            renderer.reload_font(&old, &old).expect("the same stack");
        }
    }

    #[test]
    fn the_fonts_of_a_config_are_neither_its_colors_nor_its_size() {
        let base = RendererConfig::default();
        let other = RendererConfig {
            font_size_physical_px: Some(28.0),
            theme: ThemeConfig {
                fg: Some("#ffffff".to_owned()),
                ..ThemeConfig::default()
            },
            ..base.clone()
        };
        assert!(base.same_fonts(&other));
        for edited in stack_edits(&base) {
            assert!(!base.same_fonts(&edited), "{edited:?}");
        }
        assert!(!base.same_fonts(&RendererConfig {
            cell_scale: Some([1.0, 1.2]),
            ..base.clone()
        }));
    }

    /// REQ-705 / REQ-1005: sides are `min(ceiling, adapter max 2D)`; a
    /// downlevel (2048) adapter clamps the image sheet and leaves the
    /// glyph sheet alone.
    #[test]
    fn atlas_sides_clamp_to_the_adapter_limit() {
        assert_eq!(atlas_side(MAX_ATLAS_SIDE, 8192).get(), 8192);
        assert_eq!(atlas_side(GLYPH_ATLAS_SIDE, 8192).get(), 2048);

        assert_eq!(atlas_side(MAX_ATLAS_SIDE, 2048).get(), 2048);
        assert_eq!(atlas_side(GLYPH_ATLAS_SIDE, 2048).get(), 2048);

        assert_eq!(atlas_side(MAX_ATLAS_SIDE, 16384).get(), 8192);
    }

    /// REQ-1005 / REQ-1006: the device asks for the adapter's own limits,
    /// so a downlevel (2048) adapter gets one and the atlas clamp runs
    /// instead of `request_device` refusing the 8192 default.
    #[test]
    fn a_downlevel_adapter_gets_a_device_and_clamps_the_atlas() {
        let instance = test_gpu::noop_instance(Some(wgpu::Limits::downlevel_defaults()));
        warmup::block_on(async {
            let adapter = request_adapter(&instance, None)
                .await
                .expect("noop adapter");
            let (device, _queue) = request_device(&adapter)
                .await
                .expect("a device at the adapter's own limits");
            let max_2d = device.limits().max_texture_dimension_2d;
            assert_eq!(atlas_side(MAX_ATLAS_SIDE, max_2d).get(), 2048);
        });
    }

    /// A downlevel adapter claiming nothing useful still gets a sheet
    /// the packer can shelve into.
    #[test]
    fn atlas_sides_floor_below_the_minimum() {
        assert_eq!(atlas_side(MAX_ATLAS_SIDE, 0), MIN_ATLAS_SIDE);
        assert_eq!(atlas_side(GLYPH_ATLAS_SIDE, 64), MIN_ATLAS_SIDE);
        assert_eq!(
            atlas_side(GLYPH_ATLAS_SIDE, MIN_ATLAS_SIDE.get()),
            MIN_ATLAS_SIDE
        );
    }

    fn draw(src: [f32; 4], image_size: [u32; 2]) -> ImageDraw {
        ImageDraw {
            image_id: ImageId(1),
            image_size,
            src,
            dst: [5.0, 6.0, 7.0, 8.0],
        }
    }

    /// A 32 x 32 image packed at an offset inside a 256-px atlas.
    const OFFSET_SLOT: ImageSlot = ImageSlot {
        uv_min: [0.5, 0.25],
        uv_max: [0.625, 0.375],
        width: 32,
        height: 32,
    };

    #[test]
    fn a_draw_s_source_maps_into_its_atlas_slot() {
        let inst = instance_for_draw(&draw([8.0, 0.0, 16.0, 32.0], [32, 32]), OFFSET_SLOT)
            .expect("same size as the slot");
        assert_eq!(inst.origin_px, [5.0, 6.0]);
        assert_eq!(inst.size_px, [7.0, 8.0]);
        assert!((inst.uv_min[0] - 0.53125).abs() < 1e-6);
        assert!((inst.uv_min[1] - 0.25).abs() < 1e-6);
        assert!((inst.uv_max[0] - 0.59375).abs() < 1e-6);
        assert!((inst.uv_max[1] - 0.375).abs() < 1e-6);
    }

    /// The upload of a replacement lags the layout by a frame, so for
    /// that frame the slot and the draw disagree on the size.
    #[test]
    fn a_draw_against_another_size_than_the_slot_holds_is_skipped() {
        let full = [0.0, 0.0, 64.0, 32.0];
        assert!(instance_for_draw(&draw(full, [64, 32]), OFFSET_SLOT).is_none());
    }

    #[test]
    fn a_degenerate_slot_draws_nothing() {
        let degenerate = ImageSlot {
            uv_min: [0.0, 0.0],
            uv_max: [0.0, 0.0],
            width: 0,
            height: 0,
        };
        assert!(instance_for_draw(&draw([0.0; 4], [0, 0]), degenerate).is_none());
    }

    #[test]
    fn select_alpha_mode_keeps_opaque_path_byte_for_byte() {
        use wgpu::CompositeAlphaMode::{Opaque, PostMultiplied};
        let modes = [Opaque, PostMultiplied];
        assert_eq!(select_alpha_mode(&modes, 1.0), (Opaque, false));
    }

    #[test]
    fn select_alpha_mode_prefers_straight_then_premultiplied() {
        use wgpu::CompositeAlphaMode::{Inherit, Opaque, PostMultiplied, PreMultiplied};
        // On macOS the `PostMultiplied` advertisement is nominal (see
        // `select_alpha_mode`).
        assert_eq!(
            select_alpha_mode(&[Opaque, PostMultiplied], 0.85),
            (PostMultiplied, cfg!(target_os = "macos"))
        );
        assert_eq!(
            select_alpha_mode(&[Opaque, PreMultiplied, Inherit], 0.85),
            (PreMultiplied, true)
        );
        assert_eq!(select_alpha_mode(&[Opaque, Inherit], 0.85), (Inherit, true));
    }

    #[test]
    fn select_alpha_mode_falls_back_to_opaque_when_no_transparent_mode() {
        use wgpu::CompositeAlphaMode::Opaque;
        assert_eq!(select_alpha_mode(&[Opaque], 0.5), (Opaque, false));
    }

    struct NoImages;

    impl ImageSource for NoImages {
        fn image_data(&self, _: ImageId) -> Option<ImageData<'_>> {
            None
        }
    }

    fn noop_instance() -> Instance {
        test_gpu::noop_instance(None)
    }

    /// A renderer with the readback target it draws into, standing in
    /// for both where a test reads pixels back.
    struct Offscreen {
        renderer: Renderer,
        target: TextureTarget,
    }

    impl std::ops::Deref for Offscreen {
        type Target = Renderer;
        fn deref(&self) -> &Renderer {
            &self.renderer
        }
    }

    impl std::ops::DerefMut for Offscreen {
        fn deref_mut(&mut self) -> &mut Renderer {
            &mut self.renderer
        }
    }

    impl Offscreen {
        fn render(
            &mut self,
            screen: &ScreenBuffer,
            dirty_images: &[ImageId],
            images: &impl ImageSource,
            layout: &ImageLayout,
            viewport: u32,
            viewport_max: u32,
        ) -> Result<(), RenderError> {
            self.renderer
                .render(
                    &mut self.target,
                    FrameInput {
                        screen,
                        dirty_images,
                        images,
                        layout,
                        viewport,
                        viewport_max,
                        now: Instant::now(),
                    },
                )
                .map(|_| ())
        }

        fn read_frame(&mut self, out: &mut Vec<u8>) -> Result<(), ReadFrameError> {
            self.target.read_frame(out)
        }

        fn resize(&mut self, width: u32, height: u32) {
            self.target.resize(width, height);
        }

        fn size(&self) -> (u32, u32) {
            self.target.size()
        }
    }

    fn test_context(instance: &Instance, mode: Option<UploadMode>) -> RenderContext {
        warmup::block_on(async {
            let mut ctx = RenderContext::request(instance, None)
                .await
                .expect("device");
            if let Some(mode) = mode {
                ctx.upload_mode = mode;
            }
            ctx
        })
    }

    fn test_renderer(ctx: &RenderContext, cfg: &RendererConfig, format: TextureFormat) -> Renderer {
        let font = felis_shaping::Font::load_test_font();
        Renderer::new(
            ctx,
            cfg,
            FontSource::Stack(FontStack::new(std::sync::Arc::new(font))),
            format,
        )
        .expect("renderer")
    }

    fn offscreen_on(
        instance: &Instance,
        width: u32,
        height: u32,
        cfg: &RendererConfig,
    ) -> Offscreen {
        offscreen_in_mode(instance, None, width, height, cfg)
    }

    /// `mode` overrides the adapter's own choice, so a software adapter
    /// can exercise the discrete-GPU (`Staged`) upload path too.
    fn offscreen_in_mode(
        instance: &Instance,
        mode: Option<UploadMode>,
        width: u32,
        height: u32,
        cfg: &RendererConfig,
    ) -> Offscreen {
        let ctx = test_context(instance, mode);
        let target = TextureTarget::new_readback(&ctx, width, height);
        Offscreen {
            renderer: test_renderer(&ctx, cfg, TextureFormat::Rgba8UnormSrgb),
            target,
        }
    }

    /// Cursor hidden, so every pixel is the background.
    fn render_blank(renderer: &mut Offscreen, rows: u16, cols: u16) {
        let mut grid = felis_grid::Grid::new(rows, cols);
        felis_vt::Parser::new().advance(&mut grid, b"\x1b[?25l");
        renderer
            .render(grid.screen(), &[], &NoImages, &ImageLayout::new(), 0, 0)
            .expect("a texture target has no surface to lose");
    }

    #[cfg(not(windows))]
    #[test]
    fn an_interactive_texture_target_runs_post_stages() {
        let ctx = test_context(&noop_instance(), None);
        let cfg = RendererConfig {
            post_stages: vec![trail_stage()],
            ..RendererConfig::default()
        };
        let mut renderer = test_renderer(&ctx, &cfg, TextureFormat::Rgba8UnormSrgb);
        assert!(renderer.has_post_shader());
        let mut target = TextureTarget::new(&ctx, 8, 8, AlphaOutput::Premultiplied);
        let grid = felis_grid::Grid::new(1, 1);
        let input = FrameInput {
            screen: grid.screen(),
            dirty_images: &[],
            images: &NoImages,
            layout: &ImageLayout::new(),
            viewport: 0,
            viewport_max: 0,
            now: Instant::now(),
        };
        let outcome = renderer.render(&mut target, input).expect("rendered");
        assert!(!outcome.repaint);
    }

    /// A stage whose red channel is `time_s / 8`, so a readback shows
    /// which time the frame was given.
    fn clock_stage() -> PostStageSource {
        let contract = &TRAIL_SHADER_SOURCE[..TRAIL_SHADER_SOURCE
            .find("@fragment")
            .expect("the trail declares a fragment stage")];
        test_gpu::stage_source(
            "clock",
            &format!(
                "{contract}@fragment\nfn fs_post(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {{\n    \
                 let base = textureSample(backbuffer, backbuffer_sampler, uv);\n    \
                 return vec4<f32>(u.time_s / 8.0, base.g, base.b, 1.0);\n}}\n"
            ),
        )
    }

    fn read_at(
        renderer: &mut Renderer,
        ctx: &RenderContext,
        grid: &felis_grid::Grid,
        now: Instant,
    ) -> Vec<u8> {
        let mut target = TextureTarget::new_readback(ctx, 32, 32);
        let _ = renderer
            .render(
                &mut target,
                FrameInput {
                    screen: grid.screen(),
                    dirty_images: &[],
                    images: &NoImages,
                    layout: &ImageLayout::new(),
                    viewport: 0,
                    viewport_max: 0,
                    now,
                },
            )
            .expect("a texture target has no surface to lose");
        let mut out = Vec::new();
        target.read_frame(&mut out).expect("readback");
        out
    }

    /// Two renderers given one clock origin and one frame time draw the
    /// same bytes through a time-reading stage, and a later time draws
    /// another frame: nothing but the caller's clock reaches the stage.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn a_readback_through_a_stage_shows_the_time_the_caller_gave() {
        let ctx = test_context(&new_instance(), None);
        let origin = Instant::now();
        let cfg = RendererConfig {
            post_stages: vec![clock_stage()],
            clock_origin: Some(origin),
            ..RendererConfig::default()
        };
        let grid = felis_grid::Grid::new(1, 1);
        let at = origin + Duration::from_secs(2);
        let first = read_at(
            &mut test_renderer(&ctx, &cfg, TextureFormat::Rgba8UnormSrgb),
            &ctx,
            &grid,
            at,
        );
        std::thread::sleep(Duration::from_millis(20));
        let again = read_at(
            &mut test_renderer(&ctx, &cfg, TextureFormat::Rgba8UnormSrgb),
            &ctx,
            &grid,
            at,
        );
        assert_eq!(first, again);
        let later = read_at(
            &mut test_renderer(&ctx, &cfg, TextureFormat::Rgba8UnormSrgb),
            &ctx,
            &grid,
            origin + Duration::from_secs(6),
        );
        assert!(later[0] > first[0], "{} after {}", later[0], first[0]);
    }

    /// A trail mid-flight composites into a readback frame where the
    /// caller's trail state puts it, and nowhere else.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn a_readback_draws_the_trail_the_caller_eased() {
        let ctx = test_context(&new_instance(), None);
        let cfg = RendererConfig {
            theme: ThemeConfig {
                bg: Some("#000000".to_owned()),
                cursor: Some("#ff0000".to_owned()),
                ..ThemeConfig::default()
            },
            post_stages: vec![trail_stage()],
            clock_origin: Some(Instant::now()),
            ..RendererConfig::default()
        };
        let mut renderer = test_renderer(&ctx, &cfg, TextureFormat::Rgba8UnormSrgb);
        let grid = felis_grid::Grid::new(1, 1);
        let cursor_rect = renderer.cursor_rect_uv(grid.screen(), 0, 0, (32, 32));
        // A quad from the cursor's left edge to the frame's right edge,
        // across the cursor's rows.
        let (top, bottom) = (cursor_rect[1], cursor_rect[1] + cursor_rect[3]);
        renderer.set_trail_state(TrailState {
            cursor_rect,
            prev_cursor_rect: cursor_rect,
            corners_x: [0.0, 1.0, 1.0, 0.0],
            corners_y: [top, top, bottom, bottom],
            seconds_since_change: 0.0,
        });
        let frame = read_at(&mut renderer, &ctx, &grid, Instant::now());
        let at = |uv: [f32; 2]| {
            let (x, y) = ((uv[0] * 32.0) as usize, (uv[1] * 32.0) as usize);
            frame[(y * 32 + x) * 4..][..4].to_vec()
        };
        let mid_row = f32::midpoint(top, bottom);
        assert_eq!(
            at([0.95, mid_row]),
            vec![0xFF, 0, 0, 0xFF],
            "inside the trail, off the cursor"
        );
        assert_eq!(at([0.95, 0.95]), vec![0, 0, 0, 0xFF], "below the trail");
    }

    #[cfg(not(windows))]
    #[test]
    fn read_frame_refuses_a_target_nothing_was_rendered_into() {
        let mut renderer = offscreen_on(&noop_instance(), 8, 8, &RendererConfig::default());
        let mut out = vec![0xAA; 3];
        assert!(matches!(
            renderer.read_frame(&mut out),
            Err(ReadFrameError::NoFrame)
        ));
        assert_eq!(out, [0xAA; 3]);
    }

    #[cfg(not(windows))]
    #[test]
    fn an_interactive_texture_target_has_no_read_frame() {
        let ctx = test_context(&noop_instance(), None);
        let mut target = TextureTarget::new(&ctx, 8, 8, AlphaOutput::Opaque);
        assert!(matches!(
            target.read_frame(&mut Vec::new()),
            Err(ReadFrameError::NotReadback)
        ));
    }

    fn trail_stage() -> PostStageSource {
        test_gpu::stage_source("trail", TRAIL_SHADER_SOURCE)
    }

    #[cfg(not(windows))]
    #[test]
    fn set_cell_scale_resizes_the_cell_around_the_font_cell_and_back() {
        let mut renderer = offscreen_on(&noop_instance(), 8, 8, &RendererConfig::default());
        let base = renderer.cell_metrics();
        let scaled = renderer.set_cell_scale([2.0, 1.5]);
        assert_eq!(scaled, base.with_cell_scale([2.0, 1.5]));
        assert_eq!(renderer.cell_metrics(), scaled);
        assert_eq!(renderer.set_cell_scale([1.0, 1.0]), base);
    }

    #[cfg(not(windows))]
    #[test]
    fn start_post_animation_without_a_chain_reports_no_run() {
        let mut renderer = offscreen_on(&noop_instance(), 8, 8, &RendererConfig::default());
        assert!(!renderer.start_post_animation(0, Instant::now(), Duration::from_millis(300)));
    }

    #[cfg(not(windows))]
    #[test]
    fn only_a_focus_edge_restamps_the_focus_change_time() {
        let mut renderer = offscreen_on(&noop_instance(), 8, 8, &RendererConfig::default());
        let stamp = |r: &Renderer| {
            let mut clock = r.post_clock;
            clock.tick(Instant::now()).focus_change_time_s
        };
        let t0 = Instant::now();
        renderer.set_window_focused(true, t0 + Duration::from_secs(1));
        assert_eq!(stamp(&renderer), 0.0, "already focused: no edge");
        renderer.set_window_focused(false, t0 + Duration::from_secs(2));
        let blurred = stamp(&renderer);
        assert!(blurred > 0.0);
        renderer.set_window_focused(false, t0 + Duration::from_secs(3));
        assert_eq!(stamp(&renderer), blurred, "still blurred: no edge");
    }

    /// 37 px rows are 148 bytes, padded to 256 for the copy: the
    /// padding must not reach `out`, before or after a resize.
    #[cfg(not(windows))]
    #[test]
    fn read_frame_returns_unpadded_rows_at_the_current_size() {
        let mut renderer = offscreen_on(&noop_instance(), 37, 5, &RendererConfig::default());
        let mut out = vec![0xAA; 3];
        render_blank(&mut renderer, 1, 2);
        renderer.read_frame(&mut out).expect("readback");
        assert_eq!(out.len(), 37 * 5 * 4);

        renderer.resize(70, 3);
        assert!(matches!(
            renderer.read_frame(&mut out),
            Err(ReadFrameError::NoFrame)
        ));
        render_blank(&mut renderer, 1, 2);
        renderer
            .read_frame(&mut out)
            .expect("readback after resize");
        assert_eq!(out.len(), 70 * 3 * 4);
        assert_eq!(renderer.size(), (70, 3));
    }

    /// 300 rows of 256 padded bytes overflow a 64 KiB buffer limit: the
    /// readback must split into strips rather than trip wgpu validation.
    #[cfg(not(windows))]
    #[test]
    fn read_frame_splits_a_frame_past_the_buffer_limit_into_strips() {
        let limits = wgpu::Limits {
            max_buffer_size: 64 << 10,
            ..wgpu::Limits::default()
        };
        let instance = test_gpu::noop_instance(Some(limits));
        let mut renderer = offscreen_on(&instance, 37, 300, &RendererConfig::default());
        render_blank(&mut renderer, 1, 2);
        let mut out = Vec::new();
        renderer.read_frame(&mut out).expect("readback in strips");
        assert_eq!(out.len(), 37 * 300 * 4);
    }

    fn assert_every_pixel(frame: &[u8], want: [u8; 4]) {
        for px in frame.as_chunks::<4>().0 {
            let close = px.iter().zip(want).all(|(got, w)| got.abs_diff(w) <= 1);
            assert!(close, "pixel {px:?}, want {want:?}");
        }
    }

    /// A mask felis rasterizes itself (box drawing) is one coverage; in a
    /// four-lane sheet it lands in every lane, so whichever lane the
    /// foreground reads, a full block covers its cell, under both upload
    /// paths.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn a_single_coverage_mask_reads_the_same_in_every_lane() {
        let instance = new_instance();
        for mode in [UploadMode::Mapped, UploadMode::Staged] {
            for (fg, bg, want) in [
                ("#000000", "#ffffff", [0x00, 0x00, 0x00, 0xFF]),
                ("#808080", "#000000", [0x80, 0x80, 0x80, 0xFF]),
                ("#c0c0c0", "#000000", [0xC0, 0xC0, 0xC0, 0xFF]),
                ("#e0e0e0", "#000000", [0xE0, 0xE0, 0xE0, 0xFF]),
                ("#ffffff", "#000000", [0xFF, 0xFF, 0xFF, 0xFF]),
            ] {
                let cfg = RendererConfig {
                    theme: ThemeConfig {
                        fg: Some(fg.to_owned()),
                        bg: Some(bg.to_owned()),
                        ..ThemeConfig::default()
                    },
                    ..RendererConfig::default()
                };
                let mut renderer = offscreen_in_mode(&instance, Some(mode), 8, 8, &cfg);
                let mut grid = felis_grid::Grid::new(1, 1);
                felis_vt::Parser::new().advance(&mut grid, "\x1b[?25l\u{2588}".as_bytes());
                renderer
                    .render(grid.screen(), &[], &NoImages, &ImageLayout::new(), 0, 0)
                    .expect("a texture target has no surface to lose");
                let mut out = Vec::new();
                renderer.read_frame(&mut out).expect("readback");
                assert_every_pixel(&out, want);
            }
        }
    }

    /// Pixels need a real adapter; the noop backend never executes a
    /// pass. `background_opacity` must not reach the offscreen clear,
    /// and a reused staging buffer must carry the new frame, not the old.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn an_offscreen_frame_reads_back_the_opaque_theme_background() {
        let cfg = RendererConfig {
            theme: ThemeConfig {
                bg: Some("#336699".to_owned()),
                background_opacity: Some(0.25),
                ..ThemeConfig::default()
            },
            ..RendererConfig::default()
        };
        let mut renderer = offscreen_on(&new_instance(), 40, 20, &cfg);
        let mut out = Vec::new();
        render_blank(&mut renderer, 1, 1);
        renderer.read_frame(&mut out).expect("readback");
        assert_eq!(out.len(), 40 * 20 * 4);
        assert_every_pixel(&out, [0x33, 0x66, 0x99, 0xFF]);

        renderer.apply_theme_override(ThemeChannel::Background, Some((0xCC, 0x11, 0x44)));
        render_blank(&mut renderer, 1, 1);
        renderer
            .read_frame(&mut out)
            .expect("readback of a second frame");
        assert_every_pixel(&out, [0xCC, 0x11, 0x44, 0xFF]);

        renderer.resize(24, 30);
        render_blank(&mut renderer, 1, 1);
        renderer
            .read_frame(&mut out)
            .expect("readback after resize");
        assert_eq!(out.len(), 24 * 30 * 4);
        assert_every_pixel(&out, [0xCC, 0x11, 0x44, 0xFF]);
    }

    /// A renderer built for another format rebuilds its pipelines on the
    /// first frame into the readback target, and a frame drawn
    /// premultiplied in between must not leave premultiplied rows behind.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn a_renderer_follows_the_format_and_alpha_of_each_target() {
        let cfg = RendererConfig {
            theme: ThemeConfig {
                bg: Some("#336699".to_owned()),
                background_opacity: Some(0.25),
                ..ThemeConfig::default()
            },
            ..RendererConfig::default()
        };
        let ctx = test_context(&new_instance(), None);
        let mut offscreen = Offscreen {
            renderer: test_renderer(&ctx, &cfg, TextureFormat::Bgra8UnormSrgb),
            target: TextureTarget::new_readback(&ctx, 16, 8),
        };
        let mut out = Vec::new();
        render_blank(&mut offscreen, 1, 1);
        offscreen.read_frame(&mut out).expect("readback");
        assert_every_pixel(&out, [0x33, 0x66, 0x99, 0xFF]);

        let mut premultiplied = TextureTarget::new(&ctx, 16, 8, AlphaOutput::Premultiplied);
        let grid = felis_grid::Grid::new(1, 1);
        let _ = offscreen
            .renderer
            .render(
                &mut premultiplied,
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
            .expect("rendered");
        render_blank(&mut offscreen, 1, 1);
        offscreen.read_frame(&mut out).expect("readback");
        assert_every_pixel(&out, [0x33, 0x66, 0x99, 0xFF]);
    }

    struct OneImage {
        id: ImageId,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    }

    impl ImageSource for OneImage {
        fn image_data(&self, id: ImageId) -> Option<ImageData<'_>> {
            (id == self.id).then_some(ImageData {
                width: self.width,
                height: self.height,
                format: ImageFormat::Rgba32,
                pixels: &self.pixels,
                generation: 0,
            })
        }
    }

    impl felis_grid::image_layout::LayoutImages for OneImage {
        fn drawable_size(&self, id: ImageId) -> Option<(u32, u32)> {
            (id == self.id).then_some((self.width, self.height))
        }

        fn stack_rank(&self, _: ImageId) -> u64 {
            0
        }
    }

    /// A solid image placed through a 10 x 10 block of placeholder cells
    /// covers its whole fitted rectangle, cell-row seams included.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn a_placeholder_image_draws_without_a_band_between_cell_rows() {
        use felis_protocol::kitty_graphics::placeholder::{PLACEHOLDER, Rank, diacritic_for};
        let mut renderer = offscreen_on(&new_instance(), 8, 8, &RendererConfig::default());
        let cells = 10u16;
        let image = OneImage {
            id: ImageId(1),
            width: 200,
            height: 100,
            pixels: [0xFF, 0x00, 0x00, 0xFF].repeat(200 * 100),
        };
        let m = renderer.cell_metrics();
        let (w, h) = (
            u32::from(cells + 2) * m.width,
            u32::from(cells + 2) * m.height,
        );
        renderer.resize(w, h);
        let mut grid = felis_grid::Grid::new(cells + 2, cells + 2);
        let mut bytes = b"\x1b[?25l\x1b[38;2;0;0;1m".to_vec();
        for r in 0..u32::from(cells) {
            for c in 0..u32::from(cells) {
                let mut cell = String::from(PLACEHOLDER);
                cell.push(diacritic_for(Rank::new(r).expect("rank")));
                cell.push(diacritic_for(Rank::new(c).expect("rank")));
                bytes.extend_from_slice(cell.as_bytes());
            }
            bytes.extend_from_slice(b"\r\n");
        }
        felis_vt::Parser::new().advance(&mut grid, &bytes);
        let vp = felis_grid::images::VirtualPlacement {
            image_id: ImageId(1),
            placement_id: None,
            anonymous: false,
            cols: cells,
            rows: cells,
            z_index: 0,
            serial: 0,
        };
        let mut layout = ImageLayout::new();
        layout.rebuild(
            grid.screen(),
            &image,
            &[],
            &[vp],
            (m.width as f32, m.height as f32),
            0,
        );
        renderer
            .render(grid.screen(), &[ImageId(1)], &image, &layout, 0, 0)
            .expect("an offscreen render has no surface to lose");
        let mut out = Vec::new();
        renderer.read_frame(&mut out).expect("readback");
        let (bw, bh) = (u32::from(cells) * m.width, u32::from(cells) * m.height);
        let scale = (bw as f32 / 200.0).min(bh as f32 / 100.0);
        let (fw, fh) = ((200.0 * scale) as u32, (100.0 * scale) as u32);
        let (x0, y0) = ((bw - fw) / 2, (bh - fh) / 2);
        let mut bad = Vec::new();
        for y in y0 + 1..y0 + fh - 1 {
            for x in x0 + 1..x0 + fw - 1 {
                let i = ((y * w + x) * 4) as usize;
                let px = &out[i..i + 4];
                if px[0] < 0xF0 || px[1] > 0x10 || px[2] > 0x10 {
                    bad.push((x, y, px.to_vec()));
                }
            }
        }
        bad.truncate(20);
        assert!(bad.is_empty(), "cell {m:?}, off-red pixels: {bad:?}");
    }

    /// kitty draws `z < INT32_MIN / 2` under non-default backgrounds
    /// only: a default-bg cell shows the image, and an explicit bg covers
    /// it even when it names the theme background's color.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn an_image_under_the_backgrounds_shows_through_default_background_cells_only() {
        let cfg = RendererConfig {
            theme: ThemeConfig {
                bg: Some("#336699".to_owned()),
                ..ThemeConfig::default()
            },
            ..RendererConfig::default()
        };
        let mut renderer = offscreen_on(&new_instance(), 8, 8, &cfg);
        let m = renderer.cell_metrics();
        let (w, h) = (2 * m.width, 2 * m.height);
        renderer.resize(w, h);
        let image = OneImage {
            id: ImageId(1),
            width: w,
            height: h,
            pixels: [0xFF, 0x00, 0x00, 0xFF].repeat((w * h) as usize),
        };
        let mut grid = felis_grid::Grid::new(2, 2);
        felis_vt::Parser::new().advance(&mut grid, b"\x1b[?25l\x1b[2;1H\x1b[48;2;51;102;153m  ");
        let placement = felis_grid::images::ClientPlacement {
            z_index: i32::MIN,
            ..placed_at_origin(1)
        };
        let mut layout = ImageLayout::new();
        layout.rebuild(
            grid.screen(),
            &image,
            [&placement],
            &[],
            (m.width as f32, m.height as f32),
            0,
        );
        assert_eq!(layout.under_bg().len(), 1);
        renderer
            .render(grid.screen(), &[ImageId(1)], &image, &layout, 0, 0)
            .expect("an offscreen render has no surface to lose");
        let mut out = Vec::new();
        renderer.read_frame(&mut out).expect("readback");
        let at = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            out[i..i + 4].to_vec()
        };
        assert_eq!(at(m.width / 2, m.height / 2), [0xFF, 0x00, 0x00, 0xFF]);
        assert_eq!(at(m.width / 2, m.height * 3 / 2), [0x33, 0x66, 0x99, 0xFF]);
    }

    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn text_alpha_correction_thins_light_text_and_thickens_dark_text() {
        let frame = |correction: bool, text: &[u8]| {
            let cfg = RendererConfig {
                text_alpha_correction: correction,
                ..RendererConfig::default()
            };
            let mut renderer = offscreen_on(&new_instance(), 8, 8, &cfg);
            let m = renderer.cell_metrics();
            renderer.resize(4 * m.width, m.height);
            let mut grid = felis_grid::Grid::new(1, 4);
            felis_vt::Parser::new().advance(&mut grid, b"\x1b[?25l");
            felis_vt::Parser::new().advance(&mut grid, text);
            renderer
                .render(grid.screen(), &[], &NoImages, &ImageLayout::new(), 0, 0)
                .expect("an offscreen render has no surface to lose");
            let mut out = Vec::new();
            renderer.read_frame(&mut out).expect("readback");
            out.iter().map(|&b| u64::from(b)).sum::<u64>()
        };
        // Both directions darken the edges: light ink loses weight, dark
        // ink gains it.
        for text in [
            &b"\x1b[97;40mW@&e"[..],
            b"\x1b[30;107mW@&e",
            b"\x1b[97;40;4:3m    ",
            b"\x1b[30;107;4:3m    ",
        ] {
            assert!(frame(true, text) < frame(false, text), "{text:?}");
        }
    }

    const RGB_SIDE: u32 = 16;

    /// Solid `RGB_SIDE`-square RGB images, ranked by id.
    struct RgbImages(Vec<(ImageId, Vec<u8>)>);

    impl RgbImages {
        fn new(colors: &[(u32, [u8; 3])]) -> Self {
            let texels = (RGB_SIDE * RGB_SIDE) as usize;
            Self(
                colors
                    .iter()
                    .map(|&(id, rgb)| (ImageId(id), rgb.repeat(texels)))
                    .collect(),
            )
        }

        fn pixels(&self, id: ImageId) -> Option<&[u8]> {
            self.0.iter().find(|(i, _)| *i == id).map(|(_, p)| &p[..])
        }
    }

    impl ImageSource for RgbImages {
        fn image_data(&self, id: ImageId) -> Option<ImageData<'_>> {
            self.pixels(id).map(|pixels| ImageData {
                width: RGB_SIDE,
                height: RGB_SIDE,
                format: ImageFormat::Rgb24,
                pixels,
                generation: 0,
            })
        }
    }

    impl felis_grid::image_layout::LayoutImages for RgbImages {
        fn drawable_size(&self, id: ImageId) -> Option<(u32, u32)> {
            self.pixels(id).map(|_| (RGB_SIDE, RGB_SIDE))
        }

        fn stack_rank(&self, id: ImageId) -> u64 {
            u64::from(id.0)
        }
    }

    fn placed_at_origin(id: u32) -> felis_grid::images::ClientPlacement {
        felis_grid::images::ClientPlacement {
            image_id: ImageId(id),
            placement_id: None,
            anchor_row: 1,
            anchor_col: 1,
            cols: 0,
            rows: 0,
            source: None,
            z_index: 0,
            requested: None,
            serial: None,
        }
    }

    /// The pixel at the middle of the image placed at the grid origin.
    fn image_center(renderer: &mut Offscreen, frame_width: u32) -> [u8; 4] {
        let mut out = Vec::new();
        renderer.read_frame(&mut out).expect("readback");
        let mid = RGB_SIDE / 2;
        let i = ((mid * frame_width + mid) * 4) as usize;
        [out[i], out[i + 1], out[i + 2], out[i + 3]]
    }

    /// mpv's `--vo=kitty` stacks each frame over the last: the hidden one
    /// is not uploaded, yet paints once whatever covered it goes away.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn an_rgb_image_hidden_on_arrival_paints_once_uncovered() {
        for mode in [None, Some(UploadMode::Staged)] {
            let (cols, rows) = (8u16, 4u16);
            let mut renderer =
                offscreen_in_mode(&new_instance(), mode, 8, 8, &RendererConfig::default());
            let m = renderer.cell_metrics();
            let width = u32::from(cols) * m.width;
            renderer.resize(width, u32::from(rows) * m.height);
            let mut grid = felis_grid::Grid::new(rows, cols);
            felis_vt::Parser::new().advance(&mut grid, b"\x1b[?25l");
            let images = RgbImages::new(&[(1, [0, 0, 0xFF]), (2, [0xFF, 0, 0])]);
            let cell = (m.width as f32, m.height as f32);
            let mut layout = ImageLayout::new();

            let stacked = [placed_at_origin(1), placed_at_origin(2)];
            layout.rebuild(grid.screen(), &images, &stacked, &[], cell, 0);
            renderer
                .render(
                    grid.screen(),
                    &[ImageId(1), ImageId(2)],
                    &images,
                    &layout,
                    0,
                    0,
                )
                .expect("an offscreen render has no surface to lose");
            assert_eq!(
                image_center(&mut renderer, width),
                [0xFF, 0, 0, 0xFF],
                "{mode:?}"
            );

            layout.rebuild(grid.screen(), &images, &stacked[..1], &[], cell, 0);
            renderer
                .render(grid.screen(), &[], &images, &layout, 0, 0)
                .expect("an offscreen render has no surface to lose");
            assert_eq!(
                image_center(&mut renderer, width),
                [0, 0, 0xFF, 0xFF],
                "{mode:?}"
            );
        }
    }

    /// Blue at generation 1, red at every later one, though the edit log
    /// claims only `PATCH` changed: what lands outside it shows whether
    /// a patch upload stayed inside its rectangle.
    struct Repainted {
        format: ImageFormat,
        generation: u64,
        pixels: Vec<u8>,
        log: bool,
    }

    const PATCH: felis_protocol::messages::SourceRect = felis_protocol::messages::SourceRect {
        x: 4,
        y: 4,
        width: 4,
        height: 4,
    };

    impl Repainted {
        fn new(format: ImageFormat) -> Self {
            let mut image = Self {
                format,
                generation: 0,
                pixels: Vec::new(),
                log: true,
            };
            image.repaint([0, 0, 0xFF]);
            image
        }

        fn repaint(&mut self, rgb: [u8; 3]) {
            self.generation += 1;
            let texel: &[u8] = match self.format {
                ImageFormat::Rgb24 => &rgb,
                ImageFormat::Rgba32 => &[rgb[0], rgb[1], rgb[2], 0xFF],
            };
            self.pixels = texel.repeat((RGB_SIDE * RGB_SIDE) as usize);
        }
    }

    impl ImageSource for Repainted {
        fn image_data(&self, _: ImageId) -> Option<ImageData<'_>> {
            Some(ImageData {
                width: RGB_SIDE,
                height: RGB_SIDE,
                format: self.format,
                pixels: &self.pixels,
                generation: self.generation,
            })
        }

        fn edits_since(
            &self,
            _: ImageId,
            generation: u64,
            out: &mut Vec<felis_protocol::messages::SourceRect>,
        ) -> bool {
            out.push(PATCH);
            self.log && generation + 1 == self.generation
        }
    }

    impl felis_grid::image_layout::LayoutImages for Repainted {
        fn drawable_size(&self, _: ImageId) -> Option<(u32, u32)> {
            Some((RGB_SIDE, RGB_SIDE))
        }

        fn stack_rank(&self, _: ImageId) -> u64 {
            0
        }
    }

    fn pixel_at(renderer: &mut Offscreen, frame_width: u32, x: u32, y: u32) -> [u8; 4] {
        let mut out = Vec::new();
        renderer.read_frame(&mut out).expect("readback");
        let i = ((y * frame_width + x) * 4) as usize;
        [out[i], out[i + 1], out[i + 2], out[i + 3]]
    }

    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn a_patched_image_rewrites_only_its_rectangle_in_the_atlas() {
        const BLUE: [u8; 4] = [0, 0, 0xFF, 0xFF];
        const RED: [u8; 4] = [0xFF, 0, 0, 0xFF];
        for format in [ImageFormat::Rgb24, ImageFormat::Rgba32] {
            for mode in [None, Some(UploadMode::Staged)] {
                let (cols, rows) = (8u16, 4u16);
                let mut renderer =
                    offscreen_in_mode(&new_instance(), mode, 8, 8, &RendererConfig::default());
                let m = renderer.cell_metrics();
                let width = u32::from(cols) * m.width;
                renderer.resize(width, u32::from(rows) * m.height);
                let mut grid = felis_grid::Grid::new(rows, cols);
                felis_vt::Parser::new().advance(&mut grid, b"\x1b[?25l");
                let mut image = Repainted::new(format);
                let mut layout = ImageLayout::new();
                let cell = (m.width as f32, m.height as f32);
                let mut draw = |renderer: &mut Offscreen, image: &Repainted| {
                    layout.rebuild(grid.screen(), image, &[placed_at_origin(1)], &[], cell, 0);
                    renderer
                        .render(grid.screen(), &[ImageId(1)], image, &layout, 0, 0)
                        .expect("an offscreen render has no surface to lose");
                };
                draw(&mut renderer, &image);
                assert_eq!(pixel_at(&mut renderer, width, 1, 1), BLUE);

                image.repaint([0xFF, 0, 0]);
                draw(&mut renderer, &image);
                let label = format!("{format:?} {mode:?}");
                assert_eq!(pixel_at(&mut renderer, width, 5, 5), RED, "{label}");
                assert_eq!(pixel_at(&mut renderer, width, 7, 7), RED, "{label}");
                assert_eq!(pixel_at(&mut renderer, width, 3, 5), BLUE, "{label}");
                assert_eq!(pixel_at(&mut renderer, width, 8, 8), BLUE, "{label}");

                image.log = false;
                image.repaint([0xFF, 0, 0]);
                draw(&mut renderer, &image);
                assert_eq!(pixel_at(&mut renderer, width, 1, 1), RED, "{label}");
            }
        }
    }

    /// A write the uploader drops (here, one whose source is shorter than
    /// its extent) keeps the image pending, so a later draw with nothing
    /// dirty still paints it once the write succeeds.
    #[cfg(not(windows))]
    #[test]
    #[ignore = "needs a GPU adapter; `just test-gpu` runs it on lavapipe"]
    fn an_image_whose_write_failed_is_retried_on_the_next_draw() {
        for mode in [None, Some(UploadMode::Staged)] {
            let (cols, rows) = (8u16, 4u16);
            let mut renderer =
                offscreen_in_mode(&new_instance(), mode, 8, 8, &RendererConfig::default());
            let m = renderer.cell_metrics();
            let width = u32::from(cols) * m.width;
            renderer.resize(width, u32::from(rows) * m.height);
            let mut grid = felis_grid::Grid::new(rows, cols);
            felis_vt::Parser::new().advance(&mut grid, b"\x1b[?25l");
            let mut image = Repainted::new(ImageFormat::Rgba32);
            let full = std::mem::take(&mut image.pixels);
            image.pixels = full[..4].to_vec();
            let mut layout = ImageLayout::new();
            let cell = (m.width as f32, m.height as f32);
            layout.rebuild(grid.screen(), &image, &[placed_at_origin(1)], &[], cell, 0);
            renderer
                .render(grid.screen(), &[ImageId(1)], &image, &layout, 0, 0)
                .expect("an offscreen render has no surface to lose");

            image.pixels = full;
            renderer
                .render(grid.screen(), &[], &image, &layout, 0, 0)
                .expect("an offscreen render has no surface to lose");
            assert_eq!(
                pixel_at(&mut renderer, width, 1, 1),
                [0, 0, 0xFF, 0xFF],
                "{mode:?}"
            );
        }
    }
}
