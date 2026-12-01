//! Window + GPU initialization shared by the player and the editor.

use std::sync::Arc;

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
