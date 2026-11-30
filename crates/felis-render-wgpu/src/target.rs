use std::sync::Arc;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use wgpu::{
    Buffer, Device, PresentMode, Queue, Surface, SurfaceConfiguration, SurfaceTexture, Texture,
    TextureFormat, TextureUsages, TextureView, TextureViewDescriptor,
};

use crate::{
    RenderContext, RendererError, SurfaceError, new_instance, request_adapter, request_device,
    select_alpha_mode, warmup::Warmup,
};

/// How a [`TextureTarget`]'s alpha reaches the host that samples it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaOutput {
    /// Composited without blending, as an opaque surface is: the alpha
    /// channel carries nothing the host may rely on. The default
    /// background is drawn at full opacity whatever the theme asks.
    Opaque,
    Straight,
    /// The default background premultiplied on its sRGB encoding, which
    /// is what an OS compositor blends. A host blending in linear light
    /// converts before compositing.
    Premultiplied,
}

/// Where [`crate::Renderer::render`] draws.
pub enum RenderTarget<'a> {
    Surface(&'a mut SurfaceTarget),
    Texture(&'a mut TextureTarget),
}

impl<'a> From<&'a mut SurfaceTarget> for RenderTarget<'a> {
    fn from(target: &'a mut SurfaceTarget) -> Self {
        Self::Surface(target)
    }
}

impl<'a> From<&'a mut TextureTarget> for RenderTarget<'a> {
    fn from(target: &'a mut TextureTarget) -> Self {
        Self::Texture(target)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TargetSpec {
    pub(crate) format: TextureFormat,
    pub(crate) size: (u32, u32),
    pub(crate) alpha: AlphaOutput,
    pub(crate) readback: bool,
}

pub(crate) enum Acquired {
    Surface(SurfaceTexture, TextureView),
    Texture(TextureView),
}

impl Acquired {
    pub(crate) const fn view(&self) -> &TextureView {
        match self {
            Self::Surface(_, view) | Self::Texture(view) => view,
        }
    }
}

impl RenderTarget<'_> {
    pub(crate) const fn spec(&self) -> TargetSpec {
        match self {
            Self::Surface(s) => TargetSpec {
                format: s.config.format,
                size: s.size(),
                alpha: s.alpha,
                readback: false,
            },
            Self::Texture(t) => TargetSpec {
                format: TEXTURE_FORMAT,
                size: t.size,
                alpha: t.alpha,
                readback: t.readback.is_some(),
            },
        }
    }

    pub(crate) fn acquire(&self) -> Result<Acquired, SurfaceError> {
        match self {
            Self::Surface(s) => {
                let frame = match s.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(t)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
                    wgpu::CurrentSurfaceTexture::Timeout
                    | wgpu::CurrentSurfaceTexture::Occluded => {
                        return Err(SurfaceError::Timeout);
                    }
                    wgpu::CurrentSurfaceTexture::Outdated => return Err(SurfaceError::Outdated),
                    wgpu::CurrentSurfaceTexture::Lost => return Err(SurfaceError::Lost),
                    wgpu::CurrentSurfaceTexture::Validation => {
                        return Err(SurfaceError::Other("validation".to_owned()));
                    }
                };
                let view = frame.texture.create_view(&TextureViewDescriptor::default());
                Ok(Acquired::Surface(frame, view))
            }
            Self::Texture(t) => Ok(Acquired::Texture(t.view_srgb.clone())),
        }
    }

    pub(crate) fn finish(&mut self, acquired: Acquired, queue: &Queue) {
        match (self, acquired) {
            (_, Acquired::Surface(frame, _)) => queue.present(frame),
            (Self::Texture(t), Acquired::Texture(_)) => t.rendered = true,
            (Self::Surface(_), Acquired::Texture(_)) => {}
        }
    }
}

/// A window surface felis configures and presents.
pub struct SurfaceTarget {
    surface: Surface<'static>,
    config: SurfaceConfiguration,
    device: Device,
    alpha: AlphaOutput,
}

impl SurfaceTarget {
    /// Picks the first sRGB format the surface offers (else its first)
    /// and the composite alpha mode `background_opacity` needs. `surface`
    /// must come from the instance of `ctx`'s adapter.
    pub fn new(
        ctx: &RenderContext,
        surface: Surface<'static>,
        width: u32,
        height: u32,
        background_opacity: Option<f32>,
    ) -> Result<Self, RendererError> {
        let caps = surface.get_capabilities(&ctx.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(TextureFormat::is_srgb)
            .or_else(|| caps.formats.first().copied())
            .ok_or(RendererError::NoFormat)?;
        let opacity = background_opacity.map_or(1.0, |a| a.clamp(0.0, 1.0));
        let (alpha_mode, premultiply) = select_alpha_mode(&caps.alpha_modes, opacity);
        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode: PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&ctx.device, &config);
        Ok(Self {
            surface,
            config,
            device: ctx.device.clone(),
            alpha: match (alpha_mode, premultiply) {
                (wgpu::CompositeAlphaMode::Opaque, _) => AlphaOutput::Opaque,
                (_, true) => AlphaOutput::Premultiplied,
                (_, false) => AlphaOutput::Straight,
            },
        })
    }

    /// felis owns the whole device for `window`: it creates the instance
    /// and surface and picks an adapter that can present to it, taking
    /// the warm device when `warmup` has a presentable one.
    pub async fn for_window<T>(
        window: Arc<T>,
        width: u32,
        height: u32,
        background_opacity: Option<f32>,
        warmup: Option<&mut Warmup>,
    ) -> Result<(RenderContext, Self), RendererError>
    where
        T: HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
    {
        let (instance, warm_device) = match warmup.and_then(Warmup::take_gpu) {
            Some(gpu) => (gpu.instance, gpu.device),
            None => (new_instance(), None),
        };
        let surface = instance
            .create_surface(window)
            .map_err(|e| RendererError::CreateSurface(e.to_string()))?;
        // The warm adapter was picked without the surface. Picking with it
        // only drops the adapters that cannot present to it and keeps the
        // order, so a warm adapter that can present is the one that
        // picking with the surface would have returned.
        let (adapter, device, queue) = match warm_device {
            Some((adapter, device, queue)) if adapter.is_surface_supported(&surface) => {
                (adapter, device, queue)
            }
            warm => {
                if warm.is_some() {
                    tracing::debug!(
                        "warm GPU adapter cannot present to this window; picking again"
                    );
                }
                let adapter = request_adapter(&instance, Some(&surface)).await?;
                let (device, queue) = request_device(&adapter).await?;
                (adapter, device, queue)
            }
        };
        let ctx = RenderContext::owned(&adapter, device, queue);
        let target = Self::new(&ctx, surface, width, height, background_opacity)?;
        Ok((ctx, target))
    }

    /// Zero dimensions clamp to 1; wgpu refuses zero-extent surfaces.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width.max(1);
        self.config.height = height.max(1);
        self.surface.configure(&self.device, &self.config);
    }

    /// After [`SurfaceError::Lost`] / [`SurfaceError::Outdated`], so the
    /// next render acquires a fresh swapchain texture.
    pub fn reconfigure(&self) {
        self.surface.configure(&self.device, &self.config);
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    #[must_use]
    pub const fn format(&self) -> TextureFormat {
        self.config.format
    }
}

pub(crate) struct Readback {
    /// Built on the first [`TextureTarget::read_frame`], dropped on resize.
    pub(crate) staging: Option<Buffer>,
}

/// Fixed so a host sampling the texture need not negotiate one.
const TEXTURE_FORMAT: TextureFormat = TextureFormat::Rgba8UnormSrgb;

/// A felis-owned `Rgba8UnormSrgb` texture holding the bytes a surface of
/// the same [`AlphaOutput`] would receive. Sample it only in a submission
/// made after the [`crate::Renderer::render`] that drew it returned.
pub struct TextureTarget {
    pub(crate) device: Device,
    pub(crate) queue: Queue,
    alpha: AlphaOutput,
    pub(crate) texture: Texture,
    view_srgb: TextureView,
    view_unorm: TextureView,
    pub(crate) size: (u32, u32),
    /// `Some` for [`Self::new_readback`].
    pub(crate) readback: Option<Readback>,
    /// A fresh texture holds no frame, and reading it back would hand
    /// the caller a blank image as if it had been drawn.
    pub(crate) rendered: bool,
}

impl TextureTarget {
    #[must_use]
    pub fn new(ctx: &RenderContext, width: u32, height: u32, alpha: AlphaOutput) -> Self {
        Self::build(ctx, width, height, alpha, false)
    }

    /// An opaque target [`Self::read_frame`] can copy out, for a consumer
    /// that converts frames rather than showing them. A renderer with a
    /// post-process stage refuses it: stage uniforms read the host clock,
    /// so a converted frame would depend on when it was rendered.
    #[must_use]
    pub fn new_readback(ctx: &RenderContext, width: u32, height: u32) -> Self {
        Self::build(ctx, width, height, AlphaOutput::Opaque, true)
    }

    fn build(
        ctx: &RenderContext,
        width: u32,
        height: u32,
        alpha: AlphaOutput,
        readback: bool,
    ) -> Self {
        let size = (width.max(1), height.max(1));
        let (texture, view_srgb, view_unorm) = create_texture(&ctx.device, size, readback);
        Self {
            device: ctx.device.clone(),
            queue: ctx.queue.clone(),
            alpha,
            texture,
            view_srgb,
            view_unorm,
            size,
            readback: readback.then_some(Readback { staging: None }),
            rendered: false,
        }
    }

    /// A new texture: views taken before the call keep showing the old
    /// one, so a host re-registers [`Self::view_unorm`] or
    /// [`Self::view_srgb`].
    pub fn resize(&mut self, width: u32, height: u32) {
        let size = (width.max(1), height.max(1));
        let (texture, view_srgb, view_unorm) =
            create_texture(&self.device, size, self.readback.is_some());
        self.texture = texture;
        self.view_srgb = view_srgb;
        self.view_unorm = view_unorm;
        self.size = size;
        if let Some(readback) = self.readback.as_mut() {
            readback.staging = None;
        }
        self.rendered = false;
    }

    /// The stored bytes as they are, for a host that blends encoded values
    /// (egui's native textures take this format).
    #[must_use]
    pub const fn view_unorm(&self) -> &TextureView {
        &self.view_unorm
    }

    /// Decodes to linear on sampling.
    #[must_use]
    pub const fn view_srgb(&self) -> &TextureView {
        &self.view_srgb
    }

    #[must_use]
    pub const fn texture(&self) -> &Texture {
        &self.texture
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        self.size
    }

    #[must_use]
    pub const fn alpha(&self) -> AlphaOutput {
        self.alpha
    }
}

/// For a test comparing frames drawn through a post chain or into a
/// translucent target, neither of which [`TextureTarget::new_readback`]
/// takes.
#[cfg(all(test, not(windows)))]
impl TextureTarget {
    pub(crate) fn new_copyable(
        ctx: &RenderContext,
        width: u32,
        height: u32,
        alpha: AlphaOutput,
    ) -> Self {
        let mut target = Self::build(ctx, width, height, alpha, true);
        target.readback = None;
        target
    }

    /// The bytes as stored, alpha included.
    pub(crate) fn copy_frame(&mut self, out: &mut Vec<u8>) -> Result<(), crate::ReadFrameError> {
        self.readback = Some(Readback { staging: None });
        let copied = self.read_frame(out);
        self.readback = None;
        copied
    }
}

fn create_texture(
    device: &Device,
    (width, height): (u32, u32),
    readback: bool,
) -> (Texture, TextureView, TextureView) {
    let mut usage = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING;
    if readback {
        usage |= TextureUsages::COPY_SRC;
    }
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("felis texture target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TEXTURE_FORMAT,
        usage,
        view_formats: &[TextureFormat::Rgba8Unorm],
    });
    let view_srgb = texture.create_view(&TextureViewDescriptor::default());
    let view_unorm = texture.create_view(&TextureViewDescriptor {
        format: Some(TextureFormat::Rgba8Unorm),
        ..TextureViewDescriptor::default()
    });
    (texture, view_srgb, view_unorm)
}
