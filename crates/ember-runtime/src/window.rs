//! Window + GPU initialization shared by the player and the editor, and
//! GPU health monitoring for graceful recovery from device loss.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ember_renderer::{GpuContext, RenderError, WindowSurface, wgpu};
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

/// Creates a GPU context compatible with `window` and its presentation
/// surface. `srgb` selects an sRGB surface format; `false` picks a
/// gamma-space format, which the player and editor use because egui (HUD
/// and editor UI) blends in gamma space; the renderer encodes sRGB itself
/// for such targets, so the 3D image is identical either way.
pub fn create_window_gpu(
    event_loop: &ActiveEventLoop,
    window: Arc<Window>,
    vsync: bool,
    srgb: bool,
) -> Result<(GpuContext, WindowSurface), RenderError> {
    let display = Box::new(event_loop.owned_display_handle());
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(
        display,
    ));
    let size = window.inner_size();
    let surface = instance
        .create_surface(window)
        .map_err(|e| RenderError::Surface(e.to_string()))?;
    let ctx = GpuContext::new_for_surface(instance, &surface)?;
    let surface =
        WindowSurface::with_srgb_preference(&ctx, surface, size.width, size.height, vsync, srgb)?;
    Ok((ctx, surface))
}

/// Replaces the presentation surface of `window` on an existing context
/// (recovery from a lost surface). The previous surface must have been
/// dropped first, since some platforms allow only one swapchain per window.
pub fn recreate_window_surface(
    ctx: &GpuContext,
    window: Arc<Window>,
    vsync: bool,
    srgb: bool,
) -> Result<WindowSurface, RenderError> {
    let size = window.inner_size();
    let surface = ctx
        .instance
        .create_surface(window)
        .map_err(|e| RenderError::Surface(e.to_string()))?;
    WindowSurface::with_srgb_preference(ctx, surface, size.width, size.height, vsync, srgb)
}

/// Errors logged individually before [`GpuHealth`] switches to sampling.
const LOGGED_ERRORS: u64 = 16;

/// Device-level failures reported asynchronously by wgpu (see
/// [`watch_device`]).
#[derive(Debug, Default)]
pub struct GpuHealth {
    lost: AtomicBool,
    reason: Mutex<Option<String>>,
    errors: AtomicU64,
}

impl GpuHealth {
    /// If the device was lost (or ran out of memory), why. Clears the flag.
    pub fn take_lost(&self) -> Option<String> {
        if !self.lost.swap(false, Ordering::AcqRel) {
            return None;
        }
        let reason = self.reason.lock().unwrap_or_else(|p| p.into_inner()).take();
        Some(reason.unwrap_or_else(|| "device lost".to_string()))
    }

    /// Uncaptured GPU errors seen so far.
    pub fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Records a device loss.
    pub fn mark_lost(&self, reason: String) {
        *self.reason.lock().unwrap_or_else(|p| p.into_inner()) = Some(reason);
        self.lost.store(true, Ordering::Release);
    }

    /// Records an uncaptured error; returns whether it should be logged
    /// (the first few, then one in a thousand).
    pub fn record_error(&self) -> bool {
        let n = self.errors.fetch_add(1, Ordering::Relaxed) + 1;
        n <= LOGGED_ERRORS || n.is_multiple_of(1000)
    }
}

/// Installs device-lost and uncaptured-error handlers on `ctx` and returns
/// the shared health flags. wgpu's default error handler panics, which
/// would turn a recoverable driver hiccup into a crash; instead errors are
/// logged (rate-limited) and out-of-memory or device loss is reported so
/// the host can recreate the device.
pub fn watch_device(ctx: &GpuContext) -> Arc<GpuHealth> {
    let health = Arc::new(GpuHealth::default());
    let lost = health.clone();
    ctx.device.set_device_lost_callback(move |reason, message| {
        lost.mark_lost(format!("{reason:?}: {message}"));
    });
    let errors = health.clone();
    ctx.device
        .on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            let fatal = matches!(error, wgpu::Error::OutOfMemory { .. });
            if errors.record_error() {
                log::error!("GPU error: {error}");
            }
            if fatal {
                errors.mark_lost(format!("out of GPU memory: {error}"));
            }
        }));
    health
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_flags() {
        let h = GpuHealth::default();
        assert_eq!(h.take_lost(), None);
        h.mark_lost("driver reset".into());
        assert_eq!(h.take_lost().as_deref(), Some("driver reset"));
        assert_eq!(h.take_lost(), None, "cleared after reading");
        let logged = (0..2000).filter(|_| h.record_error()).count();
        assert_eq!(logged, LOGGED_ERRORS as usize + 2);
        assert_eq!(h.error_count(), 2000);
    }

    #[test]
    fn watching_a_headless_device() {
        let Ok(ctx) = GpuContext::new_headless() else {
            log::warn!("no GPU adapter; skipping");
            return;
        };
        let health = watch_device(&ctx);
        assert_eq!(health.take_lost(), None);
        // An invalid buffer descriptor is reported to the handler instead
        // of panicking.
        let _ = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::MAP_WRITE,
            mapped_at_creation: false,
        });
        let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
        assert!(health.error_count() >= 1);
        assert_eq!(health.take_lost(), None, "validation errors are not fatal");
    }
}
