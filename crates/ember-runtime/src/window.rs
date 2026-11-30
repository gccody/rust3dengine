//! Window + GPU initialization shared by the player and the editor.

use std::path::Path;
use std::sync::Arc;

use ember_renderer::{GpuContext, RenderError, WindowSurface, wgpu};
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

/// Creates a GPU context compatible with `window` and its presentation
/// surface (`width`×`height` physical pixels).
pub fn create_window_gpu(
    event_loop: &ActiveEventLoop,
    window: Arc<Window>,
    vsync: bool,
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
    let surface = WindowSurface::new(&ctx, surface, size.width, size.height, vsync)?;
    Ok((ctx, surface))
}

/// Explains why no window can be opened (no display server in the
/// environment) and suggests display sockets found on this machine, e.g.
/// when the program runs in a terminal that did not inherit the desktop
/// session's variables. Returns `None` when a display is configured or on
/// platforms without this concept.
pub fn missing_display_hint() -> Option<String> {
    if !cfg!(all(unix, not(target_os = "macos"))) {
        return None;
    }
    let has = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if has("DISPLAY") || has("WAYLAND_DISPLAY") || has("WAYLAND_SOCKET") {
        return None;
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    let wayland = runtime.as_deref().map(Path::new);
    Some(display_hint_from(wayland, Path::new("/tmp/.X11-unix")))
}

fn display_hint_from(runtime_dir: Option<&Path>, x11_dir: &Path) -> String {
    let mut suggestions = Vec::new();
    if let Some(dir) = runtime_dir
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
            .collect();
        names.sort();
        suggestions.extend(names.into_iter().map(|n| format!("WAYLAND_DISPLAY={n}")));
    }
    if let Ok(entries) = std::fs::read_dir(x11_dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|n| n.strip_prefix('X').map(|d| format!("DISPLAY=:{d}")))
            .collect();
        names.sort();
        suggestions.extend(names);
    }
    let mut msg =
        String::from("no display server found (DISPLAY and WAYLAND_DISPLAY are not set).");
    if suggestions.is_empty() {
        msg.push_str(" Run inside a desktop session, or use the editor's --headless mode.");
    } else {
        msg.push_str(&format!(
            " A desktop session seems to be running; retry with one of: {} (or use --headless).",
            suggestions.join(", ")
        ));
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_lists_detected_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        let x11 = dir.path().join("x11");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&x11).unwrap();
        std::fs::write(run.join("wayland-0"), "").unwrap();
        std::fs::write(run.join("wayland-0.lock"), "").unwrap();
        std::fs::write(x11.join("X0"), "").unwrap();
        let hint = display_hint_from(Some(&run), &x11);
        assert!(hint.contains("WAYLAND_DISPLAY=wayland-0"), "{hint}");
        assert!(hint.contains("DISPLAY=:0"), "{hint}");
        assert!(!hint.contains(".lock"), "{hint}");
    }

    #[test]
    fn hint_without_sockets_suggests_headless() {
        let dir = tempfile::tempdir().unwrap();
        let hint = display_hint_from(None, dir.path());
        assert!(hint.contains("--headless"), "{hint}");
    }
}
