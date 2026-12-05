//! GPU device creation and window surface management.

use crate::error::RenderError;

/// The wgpu instance, adapter, device and queue shared by the renderer and (optionally) other
/// wgpu users such as `egui-wgpu`.
///
/// All fields are public so the editor can hand `device`/`queue` to its UI renderer. Cloning
/// is cheap (all wgpu handles are reference counted).
#[derive(Clone, Debug)]
pub struct GpuContext {
    /// wgpu instance.
    pub instance: wgpu::Instance,
    /// Selected adapter.
    pub adapter: wgpu::Adapter,
    /// Logical device.
    pub device: wgpu::Device,
    /// Submission queue.
    pub queue: wgpu::Queue,
}

impl GpuContext {
    /// Creates a wgpu instance with the engine's defaults (all native backends, overridable
    /// with the `WGPU_BACKEND` environment variable). Use it to create window surfaces before
    /// calling [`Self::new_for_surface`].
    #[must_use]
    pub fn create_instance() -> wgpu::Instance {
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env())
    }

    /// Creates a context without any surface (tests, tools, offscreen rendering).
    ///
    /// Respects the `WGPU_BACKEND` and `WGPU_POWER_PREF` environment variables. Returns
    /// [`RenderError::NoAdapter`] when no usable GPU exists, which headless callers (CI)
    /// should treat as "skip".
    pub fn new_headless() -> Result<Self, RenderError> {
        Self::from_instance(Self::create_instance(), None)
    }

    /// Creates a context whose adapter can present to `surface`. The surface must have been
    /// created from `instance`.
    pub fn new_for_surface(
        instance: wgpu::Instance,
        surface: &wgpu::Surface<'_>,
    ) -> Result<Self, RenderError> {
        Self::from_instance(instance, Some(surface))
    }

    /// Wraps an existing device (for hosts that create their own, e.g. an eframe-based editor).
    /// The device must satisfy [`Self::required_limits`].
    #[must_use]
    pub fn from_parts(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        Self {
            instance,
            adapter,
            device,
            queue,
        }
    }

    /// Limits the renderer requires (WebGPU defaults, raised to what the adapter offers for
    /// texture sizes).
    #[must_use]
    pub fn required_limits(adapter: &wgpu::Adapter) -> wgpu::Limits {
        let supported = adapter.limits();
        let mut limits = wgpu::Limits::default();
        limits.max_texture_dimension_2d = supported
            .max_texture_dimension_2d
            .max(limits.max_texture_dimension_2d);
        limits.max_storage_buffer_binding_size = supported
            .max_storage_buffer_binding_size
            .max(limits.max_storage_buffer_binding_size);
        limits.max_buffer_size = supported.max_buffer_size.max(limits.max_buffer_size);
        limits
    }

    fn from_instance(
        instance: wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<Self, RenderError> {
        let adapter =
            pollster::block_on(
                instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::from_env()
                        .unwrap_or(wgpu::PowerPreference::HighPerformance),
                    force_fallback_adapter: false,
                    compatible_surface: surface,
                    apply_limit_buckets: false,
                }),
            )
            .map_err(|e| RenderError::NoAdapter(e.to_string()))?;

        let info = adapter.get_info();
        let defaults = wgpu::Limits::default();
        let supported = adapter.limits();
        if supported.max_texture_dimension_2d < defaults.max_texture_dimension_2d
            || supported.max_storage_buffers_per_shader_stage < 2
            || supported.max_bind_groups < defaults.max_bind_groups
        {
            return Err(RenderError::NoAdapter(format!(
                "adapter '{}' ({:?}) does not meet the WebGPU default limits",
                info.name, info.backend
            )));
        }
        let required_limits = Self::required_limits(&adapter);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ember device"),
            // Adapter-specific format features unlock MSAA sample counts besides 4 (2x, 8x)
            // where the hardware supports them; timestamp queries (where available) time
            // the passes for the statistics overlay. Everything else stays WebGPU-portable.
            required_features: adapter.features()
                & (wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
                    | crate::renderer::TIMING_FEATURES),
            required_limits,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| RenderError::DeviceCreation(e.to_string()))?;
        log::info!(
            "ember-renderer using '{}' ({:?}, {:?})",
            info.name,
            info.backend,
            info.device_type
        );
        if let Some(warning) = software_adapter_warning(&info) {
            log::warn!("{warning}");
        }
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
        })
    }
}

/// Explains a software rasterizer (llvmpipe/lavapipe, WARP, SwiftShader), or `None` for real
/// hardware.
///
/// wgpu silently falls back to a CPU adapter when the GPU driver cannot be loaded, most often
/// because a driver update replaced the user-space libraries while the old kernel module is
/// still running. Every frame then costs one to two orders of magnitude more, and without
/// this warning the game just looks slow for no visible reason.
fn software_adapter_warning(info: &wgpu::AdapterInfo) -> Option<String> {
    if info.device_type != wgpu::DeviceType::Cpu {
        return None;
    }
    Some(format!(
        "rendering on the CPU with the software rasterizer '{}' ({}): no GPU driver could be \
         loaded, so frames will be very slow. If a GPU is installed, its driver is missing or \
         broken; after a driver update, reboot so the kernel module matches the libraries",
        info.name, info.driver
    ))
}

/// A configured window surface (swapchain).
#[derive(Debug)]
pub struct WindowSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    configured: bool,
}

/// One acquired swapchain image. Render into [`SurfaceFrame::view`], then call
/// [`WindowSurface::present`].
#[derive(Debug)]
pub struct SurfaceFrame {
    texture: wgpu::SurfaceTexture,
    view: wgpu::TextureView,
    suboptimal: bool,
}

impl SurfaceFrame {
    /// View of the swapchain image (format [`WindowSurface::format`]).
    #[must_use]
    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// The underlying swapchain texture.
    #[must_use]
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture.texture
    }

    /// Presents the frame through `queue` (any thread) after its commands were
    /// submitted. Returns `true` when the swapchain no longer matches the window
    /// exactly: call [`WindowSurface::reconfigure`] before the next acquire.
    /// [`WindowSurface::present`] does both.
    pub fn present_on(self, queue: &wgpu::Queue) -> bool {
        queue.present(self.texture);
        self.suboptimal
    }
}

impl WindowSurface {
    /// Configures `surface` for presentation. Prefers an sRGB format; `vsync` selects FIFO
    /// presentation, otherwise the lowest-latency mode available.
    pub fn new(
        ctx: &GpuContext,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
        vsync: bool,
    ) -> Result<Self, RenderError> {
        Self::with_srgb_preference(ctx, surface, width, height, vsync, true)
    }

    /// Like [`Self::new`], choosing an sRGB format when `prefer_srgb` and a
    /// non-sRGB (gamma-space) format otherwise — UI toolkits such as egui
    /// blend in gamma space and want the latter. The renderer handles both
    /// (it encodes sRGB in the shader for non-sRGB targets).
    pub fn with_srgb_preference(
        ctx: &GpuContext,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
        vsync: bool,
        prefer_srgb: bool,
    ) -> Result<Self, RenderError> {
        let caps = surface.get_capabilities(&ctx.adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb() == prefer_srgb)
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| {
                RenderError::Surface("surface is not supported by the adapter".into())
            })?;
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode: Self::present_mode(vsync),
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        let mut this = Self {
            surface,
            config,
            configured: false,
        };
        this.resize(ctx, width, height);
        Ok(this)
    }

    fn present_mode(vsync: bool) -> wgpu::PresentMode {
        if vsync {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::AutoNoVsync
        }
    }

    /// Swapchain texture format. Pass this to [`crate::Renderer::new`].
    #[must_use]
    pub fn format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    /// Current swapchain size.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Reconfigures for a new window size. A zero-sized window (minimized) suspends rendering
    /// until a non-zero size arrives.
    pub fn resize(&mut self, ctx: &GpuContext, width: u32, height: u32) {
        if width == 0 || height == 0 {
            self.configured = false;
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&ctx.device, &self.config);
        self.configured = true;
    }

    /// Switches vsync on or off.
    pub fn set_vsync(&mut self, ctx: &GpuContext, vsync: bool) {
        self.config.present_mode = Self::present_mode(vsync);
        if self.configured {
            self.surface.configure(&ctx.device, &self.config);
        }
    }

    /// Acquires the next swapchain image. Returns `Ok(None)` when the frame should be skipped
    /// (window minimized/occluded, acquisition timeout, or the surface had to be reconfigured).
    pub fn acquire(&mut self, ctx: &GpuContext) -> Result<Option<SurfaceFrame>, RenderError> {
        if !self.configured {
            return Ok(None);
        }
        let (texture, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => (t, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => (t, true),
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(None);
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&ctx.device, &self.config);
                return Ok(None);
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                return Err(RenderError::Surface(
                    "surface lost; it must be recreated".into(),
                ));
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err(RenderError::Surface(
                    "validation error while acquiring the surface texture".into(),
                ));
            }
        };
        let view = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        Ok(Some(SurfaceFrame {
            texture,
            view,
            suboptimal,
        }))
    }

    /// Presents a frame acquired with [`Self::acquire`] after its commands were submitted.
    pub fn present(&mut self, ctx: &GpuContext, frame: SurfaceFrame) {
        if frame.present_on(&ctx.queue) {
            self.reconfigure(ctx);
        }
    }

    /// Configures the swapchain again with the current settings (after a frame
    /// presented with [`SurfaceFrame::present_on`] reported it suboptimal).
    pub fn reconfigure(&mut self, ctx: &GpuContext) {
        if self.configured {
            self.surface.configure(&ctx.device, &self.config);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, device_type: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.into(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: "test driver".into(),
            driver_info: String::new(),
            backend: wgpu::Backend::Vulkan,
            subgroup_min_size: 8,
            subgroup_max_size: 8,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    #[test]
    fn a_software_rasterizer_is_reported_and_real_gpus_are_not() {
        let warning = software_adapter_warning(&adapter("llvmpipe", wgpu::DeviceType::Cpu))
            .expect("CPU adapters warn");
        assert!(warning.contains("llvmpipe"), "{warning}");
        assert!(warning.contains("reboot"), "{warning}");
        for kind in [
            wgpu::DeviceType::DiscreteGpu,
            wgpu::DeviceType::IntegratedGpu,
            wgpu::DeviceType::VirtualGpu,
            wgpu::DeviceType::Other,
        ] {
            assert_eq!(software_adapter_warning(&adapter("gpu", kind)), None);
        }
    }
}
