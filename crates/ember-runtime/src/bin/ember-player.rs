//! `ember-player`: runs an Ember game.
//!
//! * Exported games: the executable loads `<its file stem>.pak` (or
//!   `game.pak`) from its own directory.
//! * Development: `ember-player --project <dir>` runs a project folder.

// A command-line program legitimately prints its usage text to stdout.
#![allow(clippy::print_stdout)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use ember_renderer::{GpuContext, WindowSurface};
use ember_runtime::Simulation;
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::pak::PakAssetSource;
use ember_runtime::core::project::{PROJECT_FILE, ProjectManifest};
use ember_runtime::display;
use ember_runtime::export::bundle_for_executable;
use ember_runtime::input_map::{map_key, map_mouse_button};
use ember_runtime::render::{SceneRenderer, game_camera};
use ember_runtime::window::create_window_gpu;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{DeviceEvent, DeviceId, ElementState, Ime, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{CursorGrabMode, Fullscreen, Window, WindowId};

struct Gfx {
    window: Arc<Window>,
    ctx: GpuContext,
    surface: WindowSurface,
    renderer: SceneRenderer,
}

struct Player {
    /// Cursor lock currently applied to the window.
    cursor_applied: bool,
    /// IME (text composition) currently enabled on the window.
    ime_applied: bool,
    manifest: ProjectManifest,
    sim: Simulation,
    gfx: Option<Gfx>,
    last_frame: Instant,
    error: Option<anyhow::Error>,
}

impl Player {
    fn init_graphics(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let w = &self.manifest.window;
        let mut attrs = Window::default_attributes()
            .with_title(w.title.clone())
            .with_inner_size(LogicalSize::new(w.width.max(64), w.height.max(64)))
            .with_resizable(w.resizable);
        if w.fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let window = Arc::new(event_loop.create_window(attrs).context("creating window")?);
        let (ctx, surface) = create_window_gpu(event_loop, window.clone(), w.vsync, false)
            .context("initializing GPU")?;
        let renderer = SceneRenderer::new(&ctx, surface.format()).context("creating renderer")?;
        self.gfx = Some(Gfx {
            window,
            ctx,
            surface,
            renderer,
        });
        Ok(())
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f64();
        self.last_frame = now;
        if let Some(gfx) = &self.gfx {
            let (w, h) = gfx.surface.size();
            self.sim.state.screen_size = Vec2::new(w as f32, h as f32);
            // UI keeps its physical size and stays crisp on hi-DPI displays.
            self.sim
                .state
                .ui_system
                .set_dpi_scale(gfx.window.scale_factor() as f32);
        }
        // Script output and errors are forwarded to the `log` crate by the
        // engine log, so they appear on stderr via env_logger.
        self.sim.frame(dt);
        self.apply_cursor_lock();
        self.apply_ime();
        if self.sim.state.quit_requested {
            event_loop.exit();
            return;
        }
        let Some(gfx) = &mut self.gfx else { return };
        match gfx.surface.acquire(&gfx.ctx) {
            Ok(Some(frame)) => {
                let (width, height) = gfx.surface.size();
                let state = &self.sim.state;
                gfx.renderer.render(
                    &gfx.ctx,
                    &state.world,
                    &state.settings,
                    state.assets.as_ref(),
                    game_camera(&state.world),
                    &state.debug_lines,
                    &[],
                    &state.ui,
                    frame.view(),
                    width,
                    height,
                );
                gfx.surface.present(&gfx.ctx, frame);
                for err in gfx.renderer.take_errors() {
                    log::error!("asset error: {err}");
                }
            }
            Ok(None) => {}
            Err(e) => log::error!("surface error: {e}"),
        }
        gfx.window.request_redraw();
    }
}

impl Player {
    /// Enables text composition (IME) while a UI text field is being edited.
    fn apply_ime(&mut self) {
        let want = self.sim.state.ui_system.wants_text_input();
        if want == self.ime_applied {
            return;
        }
        if let Some(gfx) = &self.gfx {
            gfx.window.set_ime_allowed(want);
        }
        self.ime_applied = want;
    }

    /// Mirrors the script-requested cursor lock onto the window.
    fn apply_cursor_lock(&mut self) {
        let want = self.sim.state.cursor_locked;
        let Some(gfx) = &self.gfx else { return };
        if want == self.cursor_applied {
            return;
        }
        if want {
            let grabbed = gfx
                .window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| gfx.window.set_cursor_grab(CursorGrabMode::Confined));
            if let Err(e) = grabbed {
                log::warn!("cannot lock the cursor: {e}");
            }
        } else {
            let _ = gfx.window.set_cursor_grab(CursorGrabMode::None);
        }
        gfx.window.set_cursor_visible(!want);
        self.cursor_applied = want;
    }
}

impl ApplicationHandler for Player {
    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        // Raw motion drives mouse-look while the cursor is locked (the
        // cursor position no longer changes then).
        if let DeviceEvent::MouseMotion { delta } = event
            && self.cursor_applied
        {
            self.sim
                .state
                .input
                .add_mouse_motion(Vec2::new(delta.0 as f32, delta.1 as f32));
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_none()
            && let Err(e) = self.init_graphics(event_loop)
        {
            self.error = Some(e);
            event_loop.exit();
            return;
        }
        self.last_frame = Instant::now();
        if let Some(gfx) = &self.gfx {
            gfx.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let input = &mut self.sim.state.input;
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gfx) = &mut self.gfx {
                    gfx.surface.resize(&gfx.ctx, size.width, size.height);
                }
            }
            WindowEvent::Focused(false) => {
                input.reset();
                // Give the cursor back while unfocused; re-applied on focus.
                if let Some(gfx) = &self.gfx {
                    let _ = gfx.window.set_cursor_grab(CursorGrabMode::None);
                    gfx.window.set_cursor_visible(true);
                }
                self.cursor_applied = false;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key
                    && let Some(key) = map_key(code)
                {
                    match event.state {
                        ElementState::Pressed => input.press_key(key),
                        ElementState::Released => input.release_key(key),
                    }
                }
                // Typed characters (layout- and modifier-aware) for UI text fields.
                if event.state == ElementState::Pressed
                    && let Some(text) = &event.text
                {
                    self.sim.state.ui_system.push_text(text);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = Vec2::new(position.x as f32, position.y as f32);
                if self.cursor_applied {
                    input.set_mouse_position_only(p);
                } else {
                    input.set_mouse_position(p);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(b) = map_mouse_button(button) {
                    match state {
                        ElementState::Pressed => input.press_mouse(b),
                        ElementState::Released => input.release_mouse(b),
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let d = match delta {
                    MouseScrollDelta::LineDelta(x, y) => Vec2::new(x, y),
                    MouseScrollDelta::PixelDelta(p) => Vec2::new(p.x as f32, p.y as f32) / 40.0,
                };
                input.add_scroll(d);
            }
            WindowEvent::Ime(Ime::Commit(text)) => self.sim.state.ui_system.push_text(&text),
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }
}

fn open_assets() -> Result<Arc<dyn AssetSource>> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--project") {
        let dir = PathBuf::from(args.get(i + 1).context("--project needs a directory")?);
        if !dir.join(PROJECT_FILE).is_file() {
            bail!("{} does not contain {PROJECT_FILE}", dir.display());
        }
        return Ok(Arc::new(FsAssetSource::new(dir)));
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "usage: ember-player [--project <dir>]\n\nWithout arguments the game bundle next to the executable is loaded."
        );
        std::process::exit(0);
    }
    let exe = std::env::current_exe().context("locating executable")?;
    let bundle = bundle_for_executable(&exe).with_context(|| {
        format!(
            "no game bundle found next to {} (expected <name>.pak)",
            exe.display()
        )
    })?;
    Ok(Arc::new(PakAssetSource::open(&bundle).with_context(
        || format!("opening {}", bundle.display()),
    )?))
}

/// Fills in desktop-session variables missing from the environment (the
/// display, `XDG_RUNTIME_DIR` for audio, the D-Bus address) when launched
/// from e.g. an IDE terminal, so end users never configure anything.
/// Must be the first call in `main`, before any thread is spawned.
#[allow(unsafe_code)]
fn configure_session_env() -> Vec<(&'static str, String)> {
    let vars = display::detect_session_env();
    // SAFETY: only called as the first statement of `main`, while the
    // process is still single-threaded (no logger, audio, GPU or RPC
    // threads exist yet), which is `apply_env`'s requirement.
    unsafe { display::apply_env(&vars) };
    vars
}

fn main() -> Result<()> {
    let session_env = configure_session_env();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "info,wgpu_core=warn,wgpu_hal=warn,naga=warn,sctk_adwaita=error,arboard=error",
    ))
    .init();
    let assets = open_assets()?;
    let manifest = ProjectManifest::from_ron(&assets.read_string(PROJECT_FILE)?)
        .context("reading project manifest")?;
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::new(),
        &manifest.simulation,
    )
    .map_err(anyhow::Error::msg)
    .context("loading startup scene")?;
    sim.configure_audio(&manifest.audio);
    for (k, v) in &session_env {
        log::info!("{k} was not set; using the desktop session's {k}={v}");
    }
    if !display::display_configured() {
        bail!("{}", display::no_display_message());
    }
    let event_loop = EventLoop::new().context("creating event loop")?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut player = Player {
        cursor_applied: false,
        ime_applied: false,
        manifest,
        sim,
        gfx: None,
        last_frame: Instant::now(),
        error: None,
    };
    event_loop.run_app(&mut player).context("event loop")?;
    if let Some(e) = player.error {
        return Err(e);
    }
    Ok(())
}
