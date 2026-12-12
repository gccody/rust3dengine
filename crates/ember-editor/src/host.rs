//! Hosting the JSON-RPC server: request pumping, session files, GPU
//! screenshots and the headless editor loop.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ember_runtime::core::glam::Vec2;
use ember_runtime::hud::scale_commands;
use ember_runtime::render::{SceneRenderer, game_camera};
use ember_runtime::renderer::{DebugView, GpuContext, wgpu};

use crate::core::EditorCore;
use crate::rpc::methods::{CameraChoice, Effects, FrameCapture, dispatch};
use crate::rpc::server::{RpcServer, SessionInfo, generate_token};

/// Location of the session file for a project.
pub fn session_file(project_dir: &Path) -> PathBuf {
    project_dir.join(".ember").join("editor.json")
}

/// Writes the session file (port + token) for local clients.
pub fn write_session(project_dir: &Path, info: &SessionInfo) -> std::io::Result<PathBuf> {
    let path = session_file(project_dir);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(info).map_err(std::io::Error::other)?;
    // The token grants full control of the editor: make the file readable
    // by the current user only. Remove any stale file first so the
    // permissions of a newly created file apply.
    let _ = std::fs::remove_file(&path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    std::io::Write::write_all(&mut file, text.as_bytes())?;
    Ok(path)
}

/// Removes the session file if it still belongs to this process.
pub fn remove_session(project_dir: &Path) {
    let path = session_file(project_dir);
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(info) = serde_json::from_str::<SessionInfo>(&text)
        && info.pid == std::process::id()
    {
        let _ = std::fs::remove_file(path);
    }
}

/// Starts the RPC server for a project and writes its session file.
pub fn start_server(project_dir: &Path, port: u16, auth: bool) -> std::io::Result<RpcServer> {
    let token = auth.then(generate_token);
    let server = RpcServer::start(port, token)?;
    let path = write_session(project_dir, &server.session_info())?;
    log::info!(
        "JSON-RPC server listening on {} (session file {})",
        server.addr(),
        path.display()
    );
    Ok(server)
}

/// Handles every pending request. Returns the accumulated side effects.
pub fn pump_requests(
    core: &mut EditorCore,
    server: &RpcServer,
    mut capture: Option<&mut dyn FrameCapture>,
) -> Effects {
    let mut effects = Effects::default();
    for req in server.poll() {
        let cap: Option<&mut dyn FrameCapture> = match &mut capture {
            Some(c) => Some(&mut **c),
            None => None,
        };
        let result = dispatch(core, cap, &req.method, &req.params, &mut effects);
        req.respond(result);
    }
    effects
}

/// Off-screen renderer used for screenshots when no window is available.
pub struct HeadlessCapture {
    ctx: GpuContext,
    renderer: SceneRenderer,
    /// Asset previews draw with their own renderer (created on first use), so they never
    /// evict the scene's cached assets.
    previews: Option<SceneRenderer>,
}

/// The preview renderer in `slot`, created on first use.
fn preview_renderer<'a>(
    ctx: &GpuContext,
    slot: &'a mut Option<SceneRenderer>,
) -> Result<&'a mut SceneRenderer, String> {
    Ok(match slot {
        Some(r) => r,
        None => slot.insert(
            SceneRenderer::new(ctx, wgpu::TextureFormat::Rgba8UnormSrgb)
                .map_err(|e| format!("previews unavailable: {e}"))?,
        ),
    })
}

/// Renders an asset preview with the renderer in `slot`, creating it on first use. The
/// CPU work happens in this thread (see [`render_prepared_with`] for a worker's result).
pub fn preview_with(
    ctx: &GpuContext,
    slot: &mut Option<SceneRenderer>,
    core: &EditorCore,
    job: &crate::asset_preview::PreviewJob,
) -> Result<Vec<u8>, String> {
    let renderer = preview_renderer(ctx, slot)?;
    crate::asset_preview::render(ctx, renderer, core.assets.as_ref(), job)
}

/// Draws a preview whose CPU work a worker already did
/// ([`crate::asset_preview::prepare`]) with the renderer in `slot`.
pub fn render_prepared_with(
    ctx: &GpuContext,
    slot: &mut Option<SceneRenderer>,
    core: &EditorCore,
    job: &crate::asset_preview::PreviewJob,
    prepared: crate::asset_preview::Prepared,
) -> Result<Vec<u8>, String> {
    let renderer = preview_renderer(ctx, slot)?;
    crate::asset_preview::render_prepared(ctx, renderer, core.assets.as_ref(), job, prepared)
}

impl std::fmt::Debug for HeadlessCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessCapture").finish_non_exhaustive()
    }
}

impl HeadlessCapture {
    /// Advances the editor's irradiance bake on this renderer (see
    /// [`crate::lighting_bake::drive`]). Returns whether a bake is still active.
    pub fn drive_bake(&mut self, core: &mut EditorCore, budget: Duration) -> bool {
        let active = crate::lighting_bake::drive(&self.ctx, &mut self.renderer, core, budget);
        for e in self.renderer.take_errors() {
            log::warn!("asset error: {e}");
        }
        active
    }

    /// Creates a headless GPU context and renderer.
    pub fn new() -> Result<Self, String> {
        let ctx = GpuContext::new_headless().map_err(|e| e.to_string())?;
        // Crash reports name the GPU and driver.
        ember_runtime::crash::set_gpu(Some(ember_runtime::crash::GpuInfo::from_adapter(
            &ctx.adapter.get_info(),
        )));
        let renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            ctx,
            renderer,
            previews: None,
        })
    }
}

/// Renders the active world of `core` with a scene renderer.
pub fn capture_with(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    core: &EditorCore,
    width: u32,
    height: u32,
    camera: CameraChoice,
) -> Result<Vec<u8>, String> {
    capture_view_with(ctx, renderer, core, width, height, camera, DebugView::Lit)
}

/// Like [`capture_with`] in a debug view. The renderer's own debug view (e.g. the one the
/// editor viewport shows) is restored afterwards.
pub fn capture_view_with(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    core: &EditorCore,
    width: u32,
    height: u32,
    camera: CameraChoice,
    view: DebugView,
) -> Result<Vec<u8>, String> {
    let previous = renderer.debug_view();
    renderer.set_debug_view(view);
    let result = capture_lit(ctx, renderer, core, width, height, camera);
    renderer.set_debug_view(previous);
    result
}

/// Renders a small frame of the active world with the exposure meter on and returns
/// what it measured (`render.exposure_meter`). The renderer's own metering choice (the
/// viewport's) is restored afterwards.
pub fn exposure_reading_with(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    core: &EditorCore,
    camera: CameraChoice,
) -> Result<ember_runtime::render::ExposureReading, String> {
    let previous = renderer.exposure_metering();
    renderer.set_exposure_metering(true);
    let result = capture_lit(ctx, renderer, core, 160, 90, camera);
    let reading = renderer.read_exposure_reading(ctx);
    renderer.set_exposure_metering(previous);
    result?;
    reading.ok_or_else(|| "the exposure meter has no reading (a data debug view?)".to_string())
}

fn capture_lit(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    core: &EditorCore,
    width: u32,
    height: u32,
    camera: CameraChoice,
) -> Result<Vec<u8>, String> {
    let (world, settings, lines) = match &core.play {
        Some(p) => (
            &p.sim.state.world,
            &p.sim.state.settings,
            p.sim.debug_lines(),
        ),
        None => (&core.world, &core.settings, &[][..]),
    };
    // The game HUD belongs to the game camera view; rescale it from the
    // game view size to the screenshot size.
    let ui = match (&core.play, camera) {
        (Some(p), CameraChoice::Game) => scale_commands(
            p.sim.hud_commands(),
            p.sim.state.screen_size,
            Vec2::new(width as f32, height as f32),
        ),
        // Edit mode: the scene's UI as the game will lay it out and draw it at this size
        // (no editor placeholders).
        (None, CameraChoice::Game) => {
            core.ui_game_commands(Vec2::new(width as f32, height as f32), 1.0)
        }
        _ => Vec::new(),
    };
    // The editor camera sees the scene as the scene view's show flags say.
    let (cam, settings, baked_gi) = match camera {
        CameraChoice::Game => (
            game_camera(world),
            std::borrow::Cow::Borrowed(settings),
            true,
        ),
        CameraChoice::Editor => {
            let (cam, settings) = core.edit_view(world, settings);
            (cam, settings, core.show_flags().baked_gi)
        }
    };
    renderer.set_baked_gi(baked_gi);
    renderer.set_lod_overrides(core.lod_previews());
    // The editor camera sees what the scene view's local view shows.
    let isolation = match camera {
        CameraChoice::Game => None,
        CameraChoice::Editor => core.local_view_entities(),
    };
    renderer.set_isolation(isolation.as_ref());
    renderer.sync_probe_bakes(core.probe_bake_generation());
    let pixels = renderer
        .render_to_rgba(
            ctx,
            world,
            &settings,
            core.assets.as_ref(),
            cam,
            lines,
            &ui,
            width,
            height,
        )
        .map_err(|e| e.to_string())?;
    for e in renderer.take_errors() {
        log::warn!("asset error: {e}");
    }
    Ok(pixels)
}

impl FrameCapture for HeadlessCapture {
    fn capture(
        &mut self,
        core: &EditorCore,
        width: u32,
        height: u32,
        camera: CameraChoice,
    ) -> Result<Vec<u8>, String> {
        capture_with(&self.ctx, &mut self.renderer, core, width, height, camera)
    }

    fn capture_view(
        &mut self,
        core: &EditorCore,
        width: u32,
        height: u32,
        camera: CameraChoice,
        view: DebugView,
    ) -> Result<Vec<u8>, String> {
        capture_view_with(
            &self.ctx,
            &mut self.renderer,
            core,
            width,
            height,
            camera,
            view,
        )
    }

    fn preview(
        &mut self,
        core: &EditorCore,
        job: &crate::asset_preview::PreviewJob,
    ) -> Result<Vec<u8>, String> {
        preview_with(&self.ctx, &mut self.previews, core, job)
    }

    fn exposure_reading(
        &mut self,
        core: &EditorCore,
        camera: CameraChoice,
    ) -> Result<ember_runtime::render::ExposureReading, String> {
        exposure_reading_with(&self.ctx, &mut self.renderer, core, camera)
    }

    fn frame_stats(&mut self, draws: bool) -> Option<ember_runtime::renderer::FrameStats> {
        if draws {
            self.renderer.request_draw_timing();
        } else {
            self.renderer.request_gpu_timing();
        }
        Some(self.renderer.frame_stats())
    }
}

/// Runs the editor without a window until `editor.quit` is called (or the
/// process is terminated). Play mode advances in real time.
pub fn run_headless(mut core: EditorCore, port: u16, auth: bool, gpu: bool) -> std::io::Result<()> {
    let server = start_server(&core.project_dir, port, auth)?;
    let mut capture = if gpu {
        match HeadlessCapture::new() {
            Ok(c) => Some(c),
            Err(e) => {
                log::warn!("no GPU available; screenshots disabled ({e})");
                None
            }
        }
    } else {
        None
    };
    // Files other programs change reach the script checker's names at once.
    if let Err(e) = core.watch_disk(|| {}) {
        log::warn!("not watching the project for changes: {e}");
    }
    let mut last = Instant::now();
    let mut last_reload_check = Instant::now();
    let mut last_autosave = Instant::now();
    loop {
        if let Some(req) = server.wait(Duration::from_millis(8)) {
            let mut effects = Effects::default();
            let result = dispatch(
                &mut core,
                capture.as_mut().map(|c| c as &mut dyn FrameCapture),
                &req.method,
                &req.params,
                &mut effects,
            );
            req.respond(result);
            let more = pump_requests(
                &mut core,
                &server,
                capture.as_mut().map(|c| c as &mut dyn FrameCapture),
            );
            if effects.quit || more.quit {
                break;
            }
        }
        match capture.as_mut() {
            Some(c) => {
                c.drive_bake(&mut core, crate::lighting_bake::HEADLESS_STEP_BUDGET);
            }
            None => crate::lighting_bake::refuse_without_gpu(&mut core),
        }
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f64();
        last = now;
        core.tick(dt);
        if core
            .play
            .as_ref()
            .is_some_and(|p| p.sim.state.quit_requested)
        {
            core.stop_play();
        }
        if now.duration_since(last_reload_check) > Duration::from_millis(500) {
            last_reload_check = now;
            core.reload_changed_scripts();
            // The name index follows the watcher's count; the paths only
            // tell which scripts other programs added or deleted (logged).
            if let Some(changes) = core.take_disk_changes() {
                core.note_script_files(&changes);
            }
        }
        if now.duration_since(last_autosave) > crate::core::recovery::AUTOSAVE_INTERVAL {
            last_autosave = now;
            if let Err(e) = core.autosave(&[]) {
                log::warn!("autosave failed: {e}");
            }
        }
    }
    // Unsaved work at exit (restored script buffers nobody saved included)
    // keeps its recovery copy for the next start.
    if core.has_unsaved_changes() || core.has_restored_scripts() {
        if let Err(e) = core.autosave(&[]) {
            log::warn!("autosave failed: {e}");
        }
    } else {
        core.clear_recovery();
    }
    remove_session(&core.project_dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_file_round_trip_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let info = SessionInfo {
            port: 1234,
            token: "secret".into(),
            pid: std::process::id(),
        };
        let path = write_session(dir.path(), &info).unwrap();
        // Overwriting works.
        let path2 = write_session(dir.path(), &info).unwrap();
        assert_eq!(path, path2);
        let back: SessionInfo =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, info);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        remove_session(dir.path());
        assert!(!path.exists());
    }

    #[test]
    fn foreign_session_files_are_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let info = SessionInfo {
            port: 1,
            token: String::new(),
            pid: std::process::id().wrapping_add(1),
        };
        let path = write_session(dir.path(), &info).unwrap();
        remove_session(dir.path());
        assert!(path.exists());
    }
}
