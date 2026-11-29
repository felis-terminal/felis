use wgpu::{Adapter, Device, Features, Instance, Queue, Surface};

use crate::{
    RendererError, buffer_ring::UploadMode, glyph_cache::SheetRegistry, new_instance,
    request_adapter, request_device, warmup::Warmup,
};

/// The device every [`crate::Renderer`] and target built from it draws
/// on, and the glyph sheets its renderers share. Cloning shares both.
#[derive(Clone)]
pub struct RenderContext {
    pub(crate) adapter: Adapter,
    pub(crate) device: Device,
    pub(crate) queue: Queue,
    pub(crate) upload_mode: UploadMode,
    pub(crate) sheets: SheetRegistry,
}

impl RenderContext {
    /// A device the host built. felis installs no device-lost callback
    /// on it. Uploads take the mapped path only when `device` enables
    /// [`Self::preferred_features`].
    #[must_use]
    pub fn new(adapter: &Adapter, device: Device, queue: Queue) -> Self {
        let upload_mode = UploadMode::for_device(adapter, &device);
        Self {
            adapter: adapter.clone(),
            device,
            queue,
            upload_mode,
            sheets: SheetRegistry::default(),
        }
    }

    /// What felis enables on a device it requests on `adapter`; a host
    /// building its own device adds these to keep the mapped upload path.
    #[must_use]
    pub fn preferred_features(adapter: &Adapter) -> Features {
        UploadMode::for_adapter(adapter).required_features()
    }

    /// felis picks the adapter, one that can present to `compatible`
    /// when given, and requests the device.
    pub async fn request(
        instance: &Instance,
        compatible: Option<&Surface<'_>>,
    ) -> Result<Self, RendererError> {
        let adapter = request_adapter(instance, compatible).await?;
        let (device, queue) = request_device(&adapter).await?;
        Ok(Self::owned(&adapter, device, queue))
    }

    /// For a caller with no window, such as a readback
    /// [`crate::TextureTarget`]; takes the warm device when `warmup` has
    /// one.
    pub async fn headless(warmup: Option<&mut Warmup>) -> Result<Self, RendererError> {
        let (instance, warm_device) = match warmup.and_then(Warmup::take_gpu) {
            Some(gpu) => (gpu.instance, gpu.device),
            None => (new_instance(), None),
        };
        let (adapter, device, queue) = if let Some(warm) = warm_device {
            warm
        } else {
            let adapter = request_adapter(&instance, None).await?;
            let (device, queue) = request_device(&adapter).await?;
            (adapter, device, queue)
        };
        Ok(Self::owned(&adapter, device, queue))
    }

    /// Only on a device felis requested: wgpu keeps one device-lost
    /// callback, and replacing a host's would silence its recovery.
    pub(crate) fn owned(adapter: &Adapter, device: Device, queue: Queue) -> Self {
        device.set_device_lost_callback(|reason, message| {
            tracing::error!(?reason, message, "wgpu device lost");
        });
        Self::new(adapter, device, queue)
    }

    #[must_use]
    pub const fn adapter(&self) -> &Adapter {
        &self.adapter
    }

    #[must_use]
    pub const fn device(&self) -> &Device {
        &self.device
    }

    #[must_use]
    pub const fn queue(&self) -> &Queue {
        &self.queue
    }
}
