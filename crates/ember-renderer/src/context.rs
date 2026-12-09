//! GPU device creation and window surface management.
//!
//! The engine has to start on whatever machine it lands on, not just the one it was written
//! on, so the device is not simply "the first adapter wgpu offers". Every adapter of every
//! backend is checked against what the renderer really needs (limits and the downlevel
//! capabilities in [`REQUIRED_DOWNLEVEL_FLAGS`]), ranked (hardware before software, native
//! APIs before OpenGL, the user's `WGPU_ADAPTER_NAME`/`WGPU_POWER_PREF` first), and tried in
//! that order, so a driver that cannot run the engine (an OpenGL 3.3 context without compute
//! shaders, say) falls through to the next GPU or backend with its reason logged.
//!
//! # One device lifecycle at a time
//!
//! Creating and destroying several Vulkan devices at the same time in one process is not
//! safe on every driver: NVIDIA's (580.x, RTX 3080) deadlocked (threads parked in
//! `rt_mutex_schedule`) or segfaulted when one thread created a device while another tore
//! one down, which parallel GPU tests do all the time (`tests/device_lifecycle.rs` crashed
//! in 9 of 11 runs). Every instance creation, adapter enumeration and device creation, and
//! every teardown of a context, therefore runs under one process-wide lock
//! ([`LifecycleLock`]). Teardown has a single place to take it: a [`GpuContext`] is a cheap
//! handle to one shared [`GpuHandles`] owner, and the owner's `Drop` takes the lock and
//! releases it only after the instance, adapter, device and queue have been dropped. Using
//! the device never touches the lock.
//!
//! wgpu resources (buffers, textures, pipelines) also keep the device alive. Drop them
//! before the last context clone (the renderer and every engine object holding GPU
//! resources borrow the context instead of storing a device), or the device is destroyed
//! by whichever resource drops last, outside the lock.

use std::ops::Deref;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::ThreadId;

use crate::error::RenderError;

/// The wgpu instance, adapter, device and queue of one [`GpuContext`].
///
/// Reached through the context (`ctx.device`, `ctx.queue`, ...), which dereferences to it.
#[derive(Debug)]
pub struct GpuHandles {
    /// wgpu instance.
    pub instance: wgpu::Instance,
    /// Selected adapter.
    pub adapter: wgpu::Adapter,
    /// Logical device.
    pub device: wgpu::Device,
    /// Submission queue.
    pub queue: wgpu::Queue,
}

/// The wgpu instance, adapter, device and queue shared by the renderer and (optionally) other
/// wgpu users such as `egui-wgpu`.
///
/// The handles are reached through `Deref` ([`GpuHandles`]: `ctx.device`, `ctx.queue`), so
/// the editor can hand them to its UI renderer. Cloning is cheap (one reference count); the
/// device is torn down, under the process-wide lifecycle lock (see the module docs), when the
/// last clone drops.
#[derive(Clone, Debug)]
pub struct GpuContext {
    owner: Arc<DeviceOwner>,
}

impl Deref for GpuContext {
    type Target = GpuHandles;

    fn deref(&self) -> &GpuHandles {
        &self.owner.handles
    }
}

/// The single owner of a context's handles: its `Drop` takes the lifecycle lock, the handles
/// drop with it held, and `unlock` (declared after them, so dropped after them) releases it.
#[derive(Debug)]
struct DeviceOwner {
    handles: GpuHandles,
    unlock: Unlock,
}

impl Drop for DeviceOwner {
    fn drop(&mut self) {
        // Released by `self.unlock`'s drop, after the handles' drops (field order). Waits
        // for the queue (wgpu does on queue drop) before the device goes.
        LIFECYCLE.acquire();
        self.unlock.armed = true;
    }
}

/// Releases the lifecycle lock when dropped, if [`DeviceOwner::drop`] took it.
#[derive(Debug)]
struct Unlock {
    armed: bool,
}

impl Drop for Unlock {
    fn drop(&mut self) {
        if self.armed {
            LIFECYCLE.release();
        }
    }
}

/// The process-wide lock serialising GPU instance/device creation and teardown (see the
/// module docs).
///
/// Re-entrant on one thread (a wgpu callback fired during a teardown may drop another
/// context), and not a guard-based mutex because the context's teardown takes it in one
/// `Drop` and releases it in another.
#[derive(Debug)]
struct LifecycleLock {
    /// Thread holding the lock and how many times it took it.
    state: Mutex<Option<(ThreadId, u32)>>,
    released: Condvar,
}

static LIFECYCLE: LifecycleLock = LifecycleLock {
    state: Mutex::new(None),
    released: Condvar::new(),
};

impl LifecycleLock {
    fn acquire(&self) {
        let me = std::thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match &mut *state {
                None => {
                    *state = Some((me, 1));
                    return;
                }
                Some((owner, depth)) if *owner == me => {
                    *depth += 1;
                    return;
                }
                Some(_) => {
                    state = self
                        .released
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, depth)) = &mut *state {
            *depth -= 1;
            if *depth == 0 {
                *state = None;
                self.released.notify_one();
            }
        }
    }

    /// Holds the lock until the returned guard drops (creation paths).
    fn hold(&'static self) -> LifecycleGuard {
        self.acquire();
        LifecycleGuard(self)
    }

    /// Whether some thread holds the lock (tests).
    #[cfg(test)]
    fn is_held(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// A lock of its own (tests; the engine uses [`LIFECYCLE`]).
    #[cfg(test)]
    const fn new() -> Self {
        Self {
            state: Mutex::new(None),
            released: Condvar::new(),
        }
    }
}

/// [`LifecycleLock::hold`]'s guard.
struct LifecycleGuard(&'static LifecycleLock);

impl Drop for LifecycleGuard {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl GpuContext {
    /// Creates a wgpu instance with the engine's defaults (all native backends, overridable
    /// with the `WGPU_BACKEND` environment variable). Use it to create window surfaces before
    /// calling [`Self::new_for_surface`].
    ///
    /// The instance is created once per process and shared by every later call and every
    /// [`Self::new_headless`] context (see the module docs: instance churn in one thread
    /// crashed the Vulkan loader under other threads' object creation).
    #[must_use]
    pub fn create_instance() -> wgpu::Instance {
        static SHARED: OnceLock<wgpu::Instance> = OnceLock::new();
        SHARED
            .get_or_init(|| {
                let _lock = LIFECYCLE.hold();
                wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env())
            })
            .clone()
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
    /// The device must satisfy [`Self::required_limits`]. Its teardown (when the last clone
    /// of the returned context drops) runs under the lifecycle lock like any other.
    #[must_use]
    pub fn from_parts(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Self {
        Self {
            owner: Arc::new(DeviceOwner {
                handles: GpuHandles {
                    instance,
                    adapter,
                    device,
                    queue,
                },
                unlock: Unlock { armed: false },
            }),
        }
    }

    /// Limits the renderer requires (WebGPU defaults, raised to what the adapter offers for
    /// texture sizes and, up to [`crate::custom_shader::SHADER_TEXTURE_LIMIT`], sampled
    /// textures per shader stage: custom shaders' own textures need the extra slots and
    /// run without them on devices that lack them).
    #[must_use]
    pub fn required_limits(adapter: &wgpu::Adapter) -> wgpu::Limits {
        let supported = adapter.limits();
        let mut limits = wgpu::Limits::default();
        limits.max_sampled_textures_per_shader_stage = supported
            .max_sampled_textures_per_shader_stage
            .min(crate::custom_shader::SHADER_TEXTURE_LIMIT)
            .max(limits.max_sampled_textures_per_shader_stage);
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
        // Enumerating adapters creates (and the rejected ones destroy) driver contexts too.
        let _lock = LIFECYCLE.hold();
        // Rebound after the lock so that, on failure, it is destroyed while the lock is held.
        let instance = instance;
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        let preference = AdapterPreference::from_env();
        let infos: Vec<wgpu::AdapterInfo> = adapters.iter().map(wgpu::Adapter::get_info).collect();
        let mut rejected = Vec::new();
        for index in preference.order(&infos) {
            let adapter = &adapters[index];
            let info = &infos[index];
            let mut missing = missing_requirements(
                &Self::required_limits(adapter),
                &adapter.limits(),
                &adapter.get_downlevel_capabilities(),
            );
            if surface.is_some_and(|s| !adapter.is_surface_supported(s)) {
                missing.push("cannot present to the window".to_owned());
            }
            if !missing.is_empty() {
                rejected.push(format!("{}: {}", describe(info), missing.join(", ")));
                continue;
            }
            match Self::open_device(adapter) {
                Ok((device, queue)) => {
                    for reason in &rejected {
                        log::info!("ember-renderer skipped {reason}");
                    }
                    log::info!("ember-renderer using {}", describe(info));
                    if let Some(warning) = software_adapter_warning(info) {
                        log::warn!("{warning}");
                    }
                    return Ok(Self::from_parts(instance, adapter.clone(), device, queue));
                }
                Err(e) => rejected.push(format!("{}: device creation failed: {e}", describe(info))),
            }
        }
        Err(RenderError::NoAdapter(if rejected.is_empty() {
            "no graphics adapter found (WGPU_BACKEND may exclude every installed one)".to_owned()
        } else {
            format!(
                "no graphics adapter can run the renderer: {}",
                rejected.join("; ")
            )
        }))
    }

    fn open_device(
        adapter: &wgpu::Adapter,
    ) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("ember device"),
            // Adapter-specific format features unlock MSAA sample counts besides 4 (2x, 8x)
            // where the hardware supports them; timestamp queries (where available) time
            // the passes for the statistics overlay; BC texture compression (every desktop
            // GPU) stores textures in a quarter of the memory. Everything else stays
            // WebGPU-portable.
            required_features: adapter.features()
                & (wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
                    | wgpu::Features::TEXTURE_COMPRESSION_BC
                    | crate::renderer::TIMING_FEATURES),
            required_limits: Self::required_limits(adapter),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
    }
}

/// Capabilities below full WebGPU that the renderer relies on. Downlevel adapters (OpenGL,
/// older D3D/Metal hardware) report the ones they lack; an adapter missing any of these is
/// skipped instead of failing later with a black screen or a lost device.
///
/// * compute shaders: image-based lighting, exposure, linear depth, SH projection;
/// * storage buffers in vertex and fragment shaders: per-draw data, skinning, morph
///   targets, GI probes;
/// * cube-map arrays: reflection probes;
/// * comparison samplers: shadow filtering.
pub const REQUIRED_DOWNLEVEL_FLAGS: wgpu::DownlevelFlags = wgpu::DownlevelFlags::COMPUTE_SHADERS
    .union(wgpu::DownlevelFlags::VERTEX_STORAGE)
    .union(wgpu::DownlevelFlags::FRAGMENT_STORAGE)
    .union(wgpu::DownlevelFlags::CUBE_ARRAY_TEXTURES)
    .union(wgpu::DownlevelFlags::COMPARISON_SAMPLERS);

/// Why an adapter cannot run the renderer: every limit below `required` and every
/// [`REQUIRED_DOWNLEVEL_FLAGS`] capability it lacks. Empty when it can.
fn missing_requirements(
    required: &wgpu::Limits,
    supported: &wgpu::Limits,
    downlevel: &wgpu::DownlevelCapabilities,
) -> Vec<String> {
    let mut missing = Vec::new();
    required.check_limits_with_fail_fn(supported, false, |name, needed, offered| {
        missing.push(format!("{name} {offered} < {needed}"));
    });
    let lacking = REQUIRED_DOWNLEVEL_FLAGS - downlevel.flags;
    missing.extend(lacking.iter_names().map(|(name, _)| format!("no {name}")));
    missing
}

/// How to order the adapters wgpu finds, from the environment: `WGPU_POWER_PREF` (`high`,
/// the default, prefers discrete GPUs; `low` integrated ones) and `WGPU_ADAPTER_NAME` (a
/// case-insensitive part of the adapter name that goes first).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AdapterPreference {
    low_power: bool,
    name: Option<String>,
}

impl AdapterPreference {
    fn from_env() -> Self {
        Self {
            low_power: wgpu::PowerPreference::from_env() == Some(wgpu::PowerPreference::LowPower),
            name: std::env::var("WGPU_ADAPTER_NAME")
                .ok()
                .map(|n| n.trim().to_lowercase())
                .filter(|n| !n.is_empty()),
        }
    }

    /// Indices of `adapters` from most to least preferred: the named adapter, then real
    /// GPUs by power preference, then virtual/unknown ones, then software rasterizers; within
    /// each, native APIs (Vulkan, Metal, D3D12) before OpenGL. Ties keep wgpu's order.
    fn order(&self, adapters: &[wgpu::AdapterInfo]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..adapters.len()).collect();
        order.sort_by_key(|&i| {
            let info = &adapters[i];
            let named = self
                .name
                .as_ref()
                .is_some_and(|n| info.name.to_lowercase().contains(n));
            let kind = match (info.device_type, self.low_power) {
                (wgpu::DeviceType::DiscreteGpu, false)
                | (wgpu::DeviceType::IntegratedGpu, true) => 0,
                (wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu, _) => 1,
                (wgpu::DeviceType::VirtualGpu, _) => 2,
                (wgpu::DeviceType::Other, _) => 3,
                (wgpu::DeviceType::Cpu, _) => 4,
            };
            (!named, kind, info.backend == wgpu::Backend::Gl)
        });
        order
    }
}

/// `'name' (Backend, DeviceType)` for logs and errors.
fn describe(info: &wgpu::AdapterInfo) -> String {
    format!(
        "'{}' ({:?}, {:?})",
        info.name, info.backend, info.device_type
    )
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
    /// Shared with every acquired [`SurfaceFrame`], so the surface outlives
    /// the frames still to be presented (possibly on another thread).
    surface: Arc<wgpu::Surface<'static>>,
    config: wgpu::SurfaceConfiguration,
    configured: bool,
}

/// One acquired swapchain image. Render into [`SurfaceFrame::view`], then call
/// [`WindowSurface::present`].
///
/// The frame keeps its surface alive: presenting it after the
/// [`WindowSurface`] was dropped (a render thread finishing the last frame
/// while the window closes) presents to a still-valid surface instead of
/// failing inside wgpu.
#[derive(Debug)]
pub struct SurfaceFrame {
    texture: wgpu::SurfaceTexture,
    view: wgpu::TextureView,
    suboptimal: bool,
    // Declared last: dropped after the swapchain image.
    _surface: Arc<wgpu::Surface<'static>>,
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
            surface: Arc::new(surface),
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
            _surface: Arc::clone(&self.surface),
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

    fn kind(
        name: &str,
        device_type: wgpu::DeviceType,
        backend: wgpu::Backend,
    ) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            backend,
            ..adapter(name, device_type)
        }
    }

    fn names(preference: &AdapterPreference, adapters: &[wgpu::AdapterInfo]) -> Vec<String> {
        preference
            .order(adapters)
            .into_iter()
            .map(|i| adapters[i].name.clone())
            .collect()
    }

    #[test]
    fn hardware_and_native_apis_are_preferred() {
        use wgpu::{Backend, DeviceType};
        let adapters = [
            kind("llvmpipe", DeviceType::Cpu, Backend::Vulkan),
            kind("nvidia gl", DeviceType::DiscreteGpu, Backend::Gl),
            kind("intel", DeviceType::IntegratedGpu, Backend::Vulkan),
            kind("nvidia", DeviceType::DiscreteGpu, Backend::Vulkan),
            kind("virtio", DeviceType::VirtualGpu, Backend::Vulkan),
        ];
        let high = AdapterPreference::default();
        assert_eq!(
            names(&high, &adapters),
            ["nvidia", "nvidia gl", "intel", "virtio", "llvmpipe"]
        );
        let low = AdapterPreference {
            low_power: true,
            name: None,
        };
        assert_eq!(
            names(&low, &adapters),
            ["intel", "nvidia", "nvidia gl", "virtio", "llvmpipe"]
        );
        let named = AdapterPreference {
            low_power: false,
            name: Some("llvm".into()),
        };
        assert_eq!(names(&named, &adapters)[0], "llvmpipe");
        assert!(high.order(&[]).is_empty());
    }

    #[test]
    fn missing_capabilities_are_named() {
        let full = wgpu::DownlevelCapabilities::default();
        let limits = wgpu::Limits::default();
        assert!(missing_requirements(&limits, &limits, &full).is_empty());

        // An OpenGL 3.3 context: no compute shaders, no cube-map arrays, tiny textures.
        let downlevel = wgpu::DownlevelCapabilities {
            flags: wgpu::DownlevelFlags::all()
                - wgpu::DownlevelFlags::COMPUTE_SHADERS
                - wgpu::DownlevelFlags::CUBE_ARRAY_TEXTURES,
            ..full.clone()
        };
        let small = wgpu::Limits {
            max_texture_dimension_2d: 2048,
            ..limits.clone()
        };
        let missing = missing_requirements(&limits, &small, &downlevel);
        assert_eq!(
            missing,
            [
                "max_texture_dimension_2d 2048 < 8192",
                "no COMPUTE_SHADERS",
                "no CUBE_ARRAY_TEXTURES"
            ]
        );
        // Capabilities the renderer does not use never reject an adapter.
        let unused = wgpu::DownlevelCapabilities {
            flags: REQUIRED_DOWNLEVEL_FLAGS,
            ..full
        };
        assert!(missing_requirements(&limits, &limits, &unused).is_empty());
    }

    #[test]
    fn the_lifecycle_lock_is_reentrant_and_exclusive() {
        static LOCK: LifecycleLock = LifecycleLock::new();
        let outer = LOCK.hold();
        // A teardown callback dropping another context on the same thread must not deadlock.
        LOCK.acquire();
        LOCK.release();
        assert!(LOCK.is_held());
        // Another thread waits until the lock is free.
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _held = LOCK.hold();
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(50))
                .is_err(),
            "the lock is exclusive"
        );
        drop(outer);
        rx.recv().unwrap();
        waiter.join().unwrap();
        assert!(!LOCK.is_held());
        // A release without an acquire (never done) leaves it free rather than underflowing.
        LOCK.release();
        assert!(!LOCK.is_held());
    }

    #[test]
    fn a_clone_keeps_the_device_after_the_original_drops() {
        let ctx = match GpuContext::new_headless() {
            Ok(ctx) => ctx,
            Err(e) => {
                eprintln!("skipping GPU test: {e}");
                return;
            }
        };
        let clone = ctx.clone();
        drop(ctx);
        // The shared owner keeps the device usable through any remaining clone.
        let buffer = clone.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        drop(buffer);
        clone.queue.submit([]);
        drop(clone);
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
