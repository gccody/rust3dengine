//! `ember-player`: runs an Ember game.
//!
//! * Exported games: the executable loads `<its file stem>.pak` (or
//!   `game.pak`) from its own directory.
//! * Development: `ember-player --project <dir>` runs a project folder.
//!
//! Shipping hygiene: release builds on Windows use the GUI subsystem (no
//! console window); everything logged also goes to a rotating log file and
//! panics leave a crash report, both in the game's per-user data directory
//! (see `ember_core::userdata`); native crashes (a segfault in a driver, an
//! abort) leave a minidump and a report there too, written by a small
//! monitor process (the player re-executed with `--ember-crash-monitor`;
//! `ember_runtime::crash::monitor`). Save games and preferences live there too.
//! Lost surfaces and lost GPU devices are recovered step by step (see
//! `ember_runtime::surface_recovery`); the window stays open while no GPU
//! device can be created, and device creation is retried with backoff.
//!
//! Frames are paced instead of polled: the event loop sleeps until the next
//! frame is due (`ember_runtime::frame_pacing`: the game's frame cap, a
//! lower rate while unfocused, a trickle while minimized or without a GPU
//! device). While nothing is presented the frame runs directly from the
//! event loop, because some platforms stop delivering redraw requests to
//! hidden windows and the game must keep simulating.
//!
//! Rendering is pipelined: each frame the main thread extracts the scene the last
//! simulation step left, then simulates the next step while the long-lived
//! `ember-render` thread (`ember_runtime::worker`)
//! prepares and records the extracted frame and an `ember-submit` thread
//! submits and presents the one before (`ember_runtime::submit`). A frame costs
//! about the extraction plus the longer of the two halves and shows the game
//! one step old.
//!
//! Text input goes through the platform input method (IME) while a UI text
//! field is edited or a script asked for it (`ember_runtime::text_input`).
//!
//! The game's clock starts with the first frame on screen, after the
//! optional splash screen (`ember_runtime::splash`): opening the window and
//! compiling the first frame's shaders never count as game time, and
//! neither does a frame that switched scenes. The window starts as the
//! project asks (`window.mode`, size, vsync) with the game's icon
//! (`ember_runtime::game_icon`); without "run in background" the game
//! pauses while its window is not focused.
//!
//! Escape opens a small built-in pause menu (Resume / Quit) unless the game
//! uses Escape itself (`ember_runtime::pause_menu`); the game is paused
//! while it shows. `--version` prints what kind of build the player is
//! (`ember_runtime::build_info`).
//!
//! `EMBER_PROFILE=<trace.json>` records a frame profile of the run and
//! writes it when the game quits (`ember_runtime::profiling`).
//!
//! `--write-movie <dir>` records the game offscreen at a fixed frame rate
//! into numbered PNG files instead of opening a window
//! (`ember_runtime::movie`).
//!
//! Release builds for Windows use the GUI subsystem (no console window
//! pops up behind the game), and such programs start without standard
//! output: `--version`, `--help` and errors found before the game starts
//! attach to the terminal's console first (`ember_runtime::console`), so
//! they print there. The build is also in the first lines of the game's
//! log file (`player.log` in its data folder) and in the editor's Export
//! dialog, which reads the build marker from the file itself.

// Release builds of a game must not open a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// A command-line program legitimately prints its usage text to stdout.
#![allow(clippy::print_stdout)]

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ember_renderer::{GpuContext, WindowSurface};
use ember_runtime::Simulation;
use ember_runtime::audio::Audio;
use ember_runtime::build_info;
use ember_runtime::console;
use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::pak::PakAssetSource;
use ember_runtime::core::project::{PROJECT_FILE, ProjectManifest};
use ember_runtime::core::save::FsSaveBackend;
use ember_runtime::core::userdata;
use ember_runtime::crash::{self, CrashInfo};
use ember_runtime::display;
use ember_runtime::export::bundle_for_executable;
use ember_runtime::export_scripts;
use ember_runtime::frame_pacing::{PresentTracker, WindowSituation};
use ember_runtime::game_icon::{GameIcon, WINDOW_ICON_SIZE};
use ember_runtime::gamepad::GamepadBackend;
use ember_runtime::hud::{UiCommand, scale_commands};
use ember_runtime::input_map::{map_key, map_mouse_button};
use ember_runtime::logfile;
use ember_runtime::movie::{self, MovieSettings};
use ember_runtime::net;
use ember_runtime::pause_menu::{self, MenuInput, PauseMenu, Routing};
use ember_runtime::profiling::ProfileSession;
use ember_runtime::render::{ExtractedScene, SceneRenderer, game_camera};
use ember_runtime::scene_manager::DEFAULT_UPLOAD_BUDGET;
use ember_runtime::splash::{Advance, Splash, Startup};
use ember_runtime::submit::{FrameSubmitter, Submitted};
use ember_runtime::surface_recovery::{AcquireOutcome, RecoveryAction, SurfaceRecovery};
use ember_runtime::text_input::{ImeApplier, ImeTarget, ime_request};
use ember_runtime::window::{GpuHealth, create_window_gpu, recreate_window_surface, watch_device};
use ember_runtime::window_settings::{
    FullscreenMode, MAX_MONITORS, MonitorInfo, VideoMode, centered_on, choose_video_mode,
    distinct_refresh_rates, distinct_resolutions, exclusive_size, find_monitor,
};
use ember_runtime::worker::Worker;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{DeviceEvent, DeviceId, ElementState, Ime, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::monitor::MonitorHandle;
use winit::window::{CursorGrabMode, Fullscreen, Icon, Window, WindowAttributes, WindowId};

/// mimalloc: script structs, arrays and strings are many small,
/// short-lived allocations, several times cheaper than in the system
/// allocators (see "Memory" in `docs/architecture.md`).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const LOG_FILTER: &str =
    "info,wgpu_core=warn,wgpu_hal=warn,naga=warn,sctk_adwaita=error,arboard=error,gilrs=warn";

/// A redraw request not delivered within this time means the platform
/// stopped drawing the window (hidden, on another workspace): the frame then
/// runs from the event loop at the idle rate.
const REDRAW_TIMEOUT: Duration = Duration::from_millis(250);

/// The window's GPU device, surface and renderer.
///
/// Fields drop in declaration order, which is the safe teardown order: the
/// submit thread finishes (presenting the last frame) and exits first, then
/// the GPU resources go, the device (the last context clone) after them and
/// the window last.
struct Gfx {
    /// Submits and presents the last frame on a render thread while the next
    /// one is simulated.
    submitter: FrameSubmitter,
    renderer: SceneRenderer,
    surface: WindowSurface,
    health: Arc<GpuHealth>,
    ctx: GpuContext,
    window: Arc<Window>,
}

impl Gfx {
    /// Waits until the frame on the render thread is submitted and presented.
    /// Acquiring the next image and changing the surface call this first; queue
    /// writes wait through the renderer's queue gate. See `ember_runtime::submit`.
    fn settle(&mut self) {
        if let Some(done) = self.submitter.settle() {
            self.submitted(done);
        }
    }

    fn submitted(&mut self, done: Submitted) {
        if done.reconfigure {
            self.surface.reconfigure(&self.ctx);
        }
        self.renderer.submitted(done.start, done.submit);
    }
}

struct Player {
    /// Cursor lock and visibility currently applied to the window.
    cursor_applied: (bool, bool),
    focused: bool,
    /// Was the last frame presented (not minimized, failed or without a GPU
    /// device)?
    presenting: bool,
    /// Consecutive acquires without a frame (see `PresentTracker`).
    present_misses: PresentTracker,
    /// The window system reported the window as hidden.
    occluded: bool,
    /// When a redraw was requested and has not been delivered yet.
    redraw_requested: Option<Instant>,
    /// Input-method state applied to the window.
    ime: ImeApplier,
    manifest: ProjectManifest,
    sim: Simulation,
    /// The game window; kept while `gfx` is gone (the GPU device is being
    /// recreated).
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    /// Prepares and records frames while the main thread simulates (`None`
    /// if it could not be started: frames are then rendered on the main
    /// thread after the step).
    render_thread: Option<RenderThread>,
    gamepads: GamepadBackend,
    recovery: SurfaceRecovery,
    /// When the last frame started.
    last_frame: Instant,
    /// Last check for changed asset files (hot reload).
    last_asset_poll: Instant,
    /// The built-in pause menu (Escape), see `ember_runtime::pause_menu`.
    pause_menu: PauseMenu,
    /// The splash screen and when the game's clock starts.
    startup: Startup,
    /// Has a frame reached the screen yet?
    shown_any: bool,
    /// The game's icon for the window's title bar and task switcher.
    window_icon: Option<Icon>,
    error: Option<anyhow::Error>,
    /// The frame profile being recorded (`EMBER_PROFILE`).
    profile: Option<ProfileSession>,
}

/// The input method of a winit window.
struct WindowIme<'a>(&'a Window);

impl ImeTarget for WindowIme<'_> {
    fn set_ime_allowed(&self, allowed: bool) {
        self.0.set_ime_allowed(allowed);
    }

    fn set_ime_cursor_area(&self, position: Vec2, size: Vec2) {
        self.0.set_ime_cursor_area(
            PhysicalPosition::new(position.x.max(0.0) as u32, position.y.max(0.0) as u32),
            PhysicalSize::new(size.x.max(1.0) as u32, size.y.max(1.0) as u32),
        );
    }
}

/// A frame for the render thread, extracted from the game state (see
/// `Player::redraw_frame`).
struct RenderJob {
    extracted: ExtractedScene,
    /// The HUD and pause menu, in logical pixels.
    ui: Vec<UiCommand>,
    /// The logical screen size the HUD was laid out for.
    screen_size: Vec2,
    /// The game's render scale (`display.set_render_scale`).
    render_scale: f32,
}

/// What the render thread gets for a frame: the GPU state, moved there and
/// back every frame (see `ember_runtime::worker`), and the extracted frame.
type RenderInput = (Gfx, SurfaceRecovery, PresentTracker, RenderJob);

/// What comes back from the render thread: the GPU state and the outcome.
type RenderOutput = (Gfx, SurfaceRecovery, PresentTracker, Rendered);

/// The player's render thread, which lives as long as the player.
type RenderThread = Worker<RenderInput, RenderOutput>;

/// [`render`] on owned state (the render thread's job).
fn render_owned((mut gfx, mut recovery, mut present_misses, job): RenderInput) -> RenderOutput {
    let rendered = render(&mut gfx, &mut recovery, &mut present_misses, job);
    (gfx, recovery, present_misses, rendered)
}

/// What the render thread did with a frame.
enum Rendered {
    /// Submitted, or skipped as the surface recovery decided; whether the frame was
    /// presented.
    Presented(bool),
    /// Nothing was drawn: carry out this recovery step (on the main thread).
    Recover(bool, RecoveryAction, Option<String>),
}

/// Prepares, records and submits an extracted frame (on the render thread). The
/// frame is prepared before its swapchain image is acquired: culling, batching and
/// shadow planning overlap the previous frame's submission on the submit thread
/// (the renderer's uploads wait for it).
fn render(
    gfx: &mut Gfx,
    recovery: &mut SurfaceRecovery,
    present_misses: &mut PresentTracker,
    job: RenderJob,
) -> Rendered {
    let render = ember_runtime::core::profiler::scope("render");
    let (width, height) = gfx.surface.size();
    gfx.renderer.set_render_scale(job.render_scale);
    let mut prepared = gfx
        .renderer
        .prepare_extracted(&gfx.ctx, &job.extracted, width, height);
    drop(render);
    // The previous image must be presented before the next is acquired.
    gfx.settle();
    let acquire = ember_runtime::core::profiler::scope("acquire");
    let (outcome, frame) = match gfx.surface.acquire(&gfx.ctx) {
        Ok(Some(frame)) => (AcquireOutcome::Frame, Some(frame)),
        Ok(None) => (AcquireOutcome::Skipped, None),
        Err(e) => (AcquireOutcome::Failed(e.to_string()), None),
    };
    drop(acquire);
    // One outdated or timed-out acquire (after every resize) must not
    // drop to the idle frame rate; several in a row do.
    let presenting = present_misses.record(outcome == AcquireOutcome::Frame);
    let (action, msg) = recovery.on_acquire(&outcome, Instant::now());
    let frame = match (action, frame) {
        (RecoveryAction::Render, Some(frame)) => frame,
        (action, _) => return Rendered::Recover(presenting, action, msg),
    };
    if let Some(msg) = msg {
        log::info!("{msg}");
    }
    let (width, height) = gfx.surface.size();
    let render = ember_runtime::core::profiler::scope("render: record");
    if prepared.size() != (width, height) {
        // Acquiring reconfigured the surface to a new size.
        prepared = gfx
            .renderer
            .prepare_extracted(&gfx.ctx, &job.extracted, width, height);
    }
    // HUD commands are in logical pixels; scale them to the swapchain on HiDPI
    // displays.
    let physical = Vec2::new(width as f32, height as f32);
    let ui: Cow<'_, [UiCommand]> = if job.screen_size == physical {
        Cow::Borrowed(&job.ui)
    } else {
        Cow::Owned(scale_commands(&job.ui, job.screen_size, physical))
    };
    let encoder = gfx.renderer.record(&gfx.ctx, prepared, &ui, frame.view());
    drop(render);
    // Finished, submitted and presented on the submit thread.
    if let Some(done) = gfx.submitter.submit(encoder, Some(frame)) {
        gfx.submitted(done);
    }
    for err in gfx.renderer.take_errors() {
        log::error!("asset error: {err}");
    }
    Rendered::Presented(presenting)
}

fn fullscreen_mode(window: &Window) -> FullscreenMode {
    match window.fullscreen() {
        None => FullscreenMode::Windowed,
        Some(Fullscreen::Borderless(_)) => FullscreenMode::Borderless,
        Some(Fullscreen::Exclusive(_)) => FullscreenMode::Exclusive,
    }
}

/// The video modes of `monitor` (the window's current one when `None`);
/// empty when the platform reports none or its backend panics on what the
/// driver reports (see `crash::catch_platform_panic`).
fn monitor_modes(
    window: &Window,
    monitor: Option<MonitorHandle>,
) -> Vec<(VideoMode, winit::monitor::VideoModeHandle)> {
    crash::catch_platform_panic("listing the monitor's video modes", || {
        monitor
            .or_else(|| window.current_monitor())
            .map(|m| {
                m.video_modes()
                    .map(|h| {
                        let size = h.size();
                        (
                            VideoMode {
                                width: size.width,
                                height: size.height,
                                refresh_millihertz: h.refresh_rate_millihertz(),
                            },
                            h,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// What scripts see of a monitor.
fn monitor_info(m: &MonitorHandle) -> MonitorInfo {
    let size = m.size();
    let position = m.position();
    MonitorInfo {
        name: m.name().unwrap_or_default(),
        size: (size.width, size.height),
        position: (position.x, position.y),
    }
}

/// The connected monitors in the system's order (at most `MAX_MONITORS`).
fn monitors(window: &Window) -> Vec<MonitorHandle> {
    crash::catch_platform_panic("listing the monitors", || {
        window.available_monitors().take(MAX_MONITORS).collect()
    })
    .unwrap_or_default()
}

impl Player {
    fn init_graphics(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let w = &self.manifest.window;
        let mode = FullscreenMode::from(w.start_mode());
        let mut attrs = Window::default_attributes()
            .with_title(w.title.clone())
            .with_inner_size(LogicalSize::new(w.width.max(64), w.height.max(64)))
            .with_resizable(w.resizable)
            .with_window_icon(self.window_icon.clone());
        attrs = with_platform_identity(attrs, self.window_icon.as_ref());
        if mode == FullscreenMode::Borderless {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let (width, height) = (w.width, w.height);
        let window = Arc::new(event_loop.create_window(attrs).context("creating window")?);
        self.window = Some(window.clone());
        self.gfx = Some(self.build_gfx(event_loop, window)?);
        // The window draws the world every frame: emitters may simulate on the GPU.
        self.sim.state.particles.set_gpu(true);
        self.sync_window_state();
        if mode == FullscreenMode::Exclusive {
            // A video mode needs the monitor's list of modes, which the
            // window has now: switched like a script's request, after the
            // first frame.
            let state = &mut self.sim.state.window;
            state.request_fullscreen(FullscreenMode::Exclusive);
            if let Err(e) = state.request_size(i64::from(width), i64::from(height)) {
                log::warn!("window size {width}x{height}: {e}");
            }
        }
        Ok(())
    }

    /// Creates the GPU device, surface and renderer for `window`.
    fn build_gfx(&self, event_loop: &ActiveEventLoop, window: Arc<Window>) -> Result<Gfx> {
        let vsync = self.sim.state.window.vsync;
        let (ctx, surface) = create_window_gpu(event_loop, window.clone(), vsync, false)
            .context("initializing GPU")?;
        let health = watch_device(&ctx);
        // Crash reports name the GPU and driver (driver crashes are often version-specific).
        let gpu = crash::GpuInfo::from_adapter(&ctx.adapter.get_info());
        log::info!("GPU: {}", gpu.describe());
        crash::set_gpu(Some(gpu));
        let mut renderer =
            SceneRenderer::new(&ctx, surface.format()).context("creating renderer")?;
        let submitter = FrameSubmitter::new(ctx.queue.clone());
        // The renderer's uploads wait for the frame on the render thread to be submitted.
        renderer.set_queue_gate(Some(submitter.gate()));
        Ok(Gfx {
            window,
            ctx,
            surface,
            renderer,
            health,
            submitter,
        })
    }

    /// Reports the window's real state (mode, size, monitor resolutions and
    /// refresh rates, display scale) to the game.
    fn sync_window_state(&mut self) {
        let Some(window) = &self.window else { return };
        let size = window.inner_size();
        let state = &mut self.sim.state;
        let vsync = state.window.vsync;
        state
            .window
            .set_actual(fullscreen_mode(window), (size.width, size.height), vsync);
        let modes: Vec<VideoMode> = monitor_modes(window, None)
            .into_iter()
            .map(|(m, _)| m)
            .collect();
        state.window.resolutions = distinct_resolutions(&modes);
        state.window.refresh_rates = distinct_refresh_rates(&modes);
        state.window.monitors = monitors(window).iter().map(monitor_info).collect();
        state.window.monitor = window.current_monitor().and_then(|m| {
            let m = monitor_info(&m);
            find_monitor(&state.window.monitors, &m.name, Some(m.position))
        });
        state.scale_factor = (window.scale_factor() as f32).clamp(0.25, 8.0);
    }

    /// The window's situation for frame pacing.
    fn situation(&self) -> WindowSituation {
        WindowSituation {
            focused: self.focused,
            presenting: self.presenting && !self.occluded && self.gfx.is_some(),
        }
    }

    /// Paces frames (see the module docs): runs on every event-loop
    /// iteration and decides when the next frame happens.
    fn schedule(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let now = Instant::now();
        if self.gfx.is_none() {
            match self.recovery.poll_rebuild(now) {
                RecoveryAction::RecreateDevice => self.rebuild_device(event_loop),
                RecoveryAction::GiveUp(reason) => {
                    self.error = Some(anyhow::anyhow!(reason));
                    event_loop.exit();
                    return;
                }
                _ => {}
            }
        }
        if self
            .redraw_requested
            .is_some_and(|t| now.duration_since(t) >= REDRAW_TIMEOUT)
        {
            // The platform stopped drawing the window.
            self.presenting = false;
            self.redraw_requested = None;
        }
        let pacer = self.sim.state.window.pacing;
        let situation = self.situation();
        let mut due = pacer.next_frame(self.last_frame, situation).unwrap_or(now);
        if self.gfx.is_none()
            && let Some(step) = self.recovery.next_step_at()
        {
            due = due.min(step.max(now));
        }
        if now < due {
            event_loop.set_control_flow(ControlFlow::WaitUntil(due));
            return;
        }
        if situation.presenting {
            if self.redraw_requested.is_none() {
                self.redraw_requested = Some(now);
                window.request_redraw();
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(now + REDRAW_TIMEOUT));
        } else {
            self.redraw(event_loop);
            let next = pacer
                .next_frame(self.last_frame, self.situation())
                .unwrap_or(now);
            event_loop.set_control_flow(ControlFlow::WaitUntil(next));
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        self.redraw_frame(event_loop);
        ember_runtime::core::profiler::end_frame();
        if self.profile.as_ref().is_some_and(ProfileSession::is_full) {
            self.finish_profile();
        }
    }

    /// Writes the profile of this run, if one is being recorded.
    fn finish_profile(&mut self) {
        if let Some(session) = self.profile.take()
            && let Err(e) = session.finish()
        {
            log::error!("could not write the profile: {e}");
        }
    }

    fn redraw_frame(&mut self, event_loop: &ActiveEventLoop) {
        let housekeeping = ember_runtime::core::profiler::scope("player: input & assets");
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f64();
        self.last_frame = now;
        self.redraw_requested = None;
        self.gamepads.poll(&mut self.sim.state.input, self.focused);
        if let Some(gfx) = &self.gfx {
            let (w, h) = gfx.surface.size();
            let scale = (gfx.window.scale_factor() as f32).clamp(0.25, 8.0);
            let state = &mut self.sim.state;
            state.scale_factor = scale;
            // Scripts lay out the HUD in logical pixels so it keeps its
            // physical size on HiDPI displays.
            state.screen_size = Vec2::new(w as f32, h as f32) / scale;
        }
        // Hot reload: scripts, sounds and prefabs here, textures and models
        // in the renderer (which polls by itself while drawing).
        if now.duration_since(self.last_asset_poll) >= Duration::from_millis(500) {
            self.last_asset_poll = now;
            let changed = self.sim.poll_asset_changes();
            let input_actions = &self.manifest.simulation.input_actions;
            if changed
                .iter()
                .any(|p| p.ends_with(".spk") || p == input_actions)
            {
                self.recheck_escape();
            }
        }
        drop(housekeeping);
        if let Some(reason) = self.gfx.as_ref().and_then(|g| g.health.take_lost()) {
            let (action, msg) = self.recovery.on_device_lost(&reason, Instant::now());
            self.recover(event_loop, action, msg);
            return;
        }
        let minimized = self.window.as_ref().and_then(|w| w.is_minimized()) == Some(true);
        // The frame shown is the state the last simulation step left: it is extracted
        // here, then prepared, recorded and submitted on a second thread while this one
        // simulates the next step (one frame of latency, as with Bevy's pipelined
        // rendering). The two only meet again at the end of the frame.
        let job = if minimized { None } else { self.extract() };
        // The GPU state moves to the render thread for the frame and comes back
        // with the outcome.
        let input = match (job, self.gfx.is_some()) {
            (Some(job), true) => self.gfx.take().map(|gfx| {
                let recovery = std::mem::replace(&mut self.recovery, SurfaceRecovery::new());
                let present_misses = std::mem::take(&mut self.present_misses);
                (gfx, recovery, present_misses, job)
            }),
            _ => None,
        };
        let (started, inline) = match (input, self.render_thread.as_mut()) {
            (Some(input), Some(thread)) => match thread.start(input) {
                Ok(()) => (true, None),
                Err(input) => (false, Some(input)),
            },
            (input, _) => (false, input),
        };
        // Script output and errors are forwarded to the `log` crate by the
        // engine log, so they appear on stderr and in the log file.
        // The clock starts with the first frame on screen, after the splash
        // (a window that cannot show anything does not hold the game back).
        let can_show = self.gfx.is_some() && !minimized && !self.occluded;
        let switches = self.sim.scene_switches();
        match self.startup.advance(dt, self.shown_any || !can_show) {
            Advance::Hold => {
                self.sim.absorb_paused_input();
                self.sim.idle_audio(dt);
            }
            Advance::Prepare => {
                if !self.sim.is_paused() {
                    // `on_start` and a first HUD, no time passing.
                    self.sim.frame(0.0);
                }
            }
            // While the pause menu is open the game stands still, input given
            // to it meanwhile is dropped and unpausable audio keeps playing.
            Advance::Run(dt) => pause_menu::advance(&mut self.sim, dt),
        }
        if self.sim.scene_switches() != switches {
            // Loading the new scene is not game time: the next frame's clock
            // starts now.
            self.last_frame = Instant::now();
        }
        for request in std::mem::take(&mut self.sim.state.rumble_requests) {
            self.gamepads.rumble(&request);
        }
        let output = if started {
            match self.render_thread.as_mut().and_then(RenderThread::finish) {
                Some(Ok(output)) => Some(output),
                Some(Err(panic)) => std::panic::resume_unwind(panic),
                None => {
                    // The GPU state went with the thread (it cannot exit while
                    // frames are pending, so this is not expected).
                    self.error = Some(anyhow::anyhow!("the render thread is gone"));
                    event_loop.exit();
                    return;
                }
            }
        } else {
            inline.map(render_owned)
        };
        let rendered = output.map(|(gfx, recovery, present_misses, rendered)| {
            self.gfx = Some(gfx);
            self.recovery = recovery;
            self.present_misses = present_misses;
            rendered
        });
        match rendered {
            Some(Rendered::Presented(presenting)) => {
                self.presenting = presenting;
                self.shown_any |= presenting;
            }
            Some(Rendered::Recover(presenting, action, msg)) => {
                self.presenting = presenting;
                self.recover(event_loop, action, msg);
            }
            None => self.presenting = false,
        }
        // Assets decoded by an asynchronous scene load, a budget per frame. New
        // meshes and textures do not touch anything the frame on the render thread
        // uses, so this does not wait for it.
        if let Some(gfx) = &mut self.gfx {
            let state = &mut self.sim.state;
            gfx.renderer.upload_pending(
                &gfx.ctx,
                state.assets.as_ref(),
                &mut state.asset_uploads,
                DEFAULT_UPLOAD_BUDGET,
            );
        }
        self.apply_window_changes();
        self.apply_cursor();
        self.apply_ime();
        if self.sim.state.quit_requested {
            event_loop.exit();
        }
    }

    /// Extracts the frame to show (the scene and the HUD, with the pause menu) from the
    /// current state; `None` without a GPU.
    fn extract(&mut self) -> Option<RenderJob> {
        let gfx = self.gfx.as_mut()?;
        let state = &self.sim.state;
        let extracted = gfx.renderer.extract_frame(
            &gfx.ctx,
            &state.world,
            &state.settings,
            state.assets.as_ref(),
            game_camera(&state.world),
            &state.debug_lines,
            &[],
        );
        let mut ui = state.ui.clone();
        ui.extend(self.pause_menu.commands(state.screen_size));
        ui.extend(self.startup.overlay(state.screen_size));
        Some(RenderJob {
            extracted,
            ui,
            screen_size: state.screen_size,
            render_scale: state.window.render_scale,
        })
    }

    /// Carries out a recovery step chosen by [`SurfaceRecovery`].
    fn recover(
        &mut self,
        event_loop: &ActiveEventLoop,
        action: RecoveryAction,
        msg: Option<String>,
    ) {
        if let Some(msg) = &msg {
            log::warn!("{msg}");
        }
        if let Some(gfx) = &mut self.gfx {
            gfx.settle();
        }
        let vsync = self.sim.state.window.vsync;
        match action {
            RecoveryAction::Render | RecoveryAction::Skip => {}
            RecoveryAction::Reconfigure => {
                if let Some(gfx) = &mut self.gfx {
                    let size = gfx.window.inner_size();
                    gfx.surface.resize(&gfx.ctx, size.width, size.height);
                }
            }
            RecoveryAction::RecreateSurface => {
                let Some(old) = self.gfx.take() else { return };
                let Gfx {
                    window,
                    ctx,
                    surface,
                    renderer,
                    health,
                    submitter,
                } = old;
                // Only one swapchain may exist per window on some platforms.
                drop(surface);
                match recreate_window_surface(&ctx, window.clone(), vsync, false) {
                    Ok(surface) if surface.format() == renderer.output_format() => {
                        self.gfx = Some(Gfx {
                            window,
                            ctx,
                            surface,
                            renderer,
                            health,
                            submitter,
                        });
                    }
                    Ok(surface) => {
                        // The new swapchain format differs: rebuild the renderer.
                        drop(renderer);
                        match SceneRenderer::new(&ctx, surface.format()) {
                            Ok(renderer) => {
                                self.gfx = Some(Gfx {
                                    window,
                                    ctx,
                                    surface,
                                    renderer,
                                    health,
                                    submitter,
                                });
                            }
                            Err(e) => {
                                log::error!("cannot recreate the renderer: {e}");
                                drop(window);
                                self.rebuild_device(event_loop);
                            }
                        }
                    }
                    Err(e) => {
                        log::error!("cannot recreate the surface: {e}");
                        drop(renderer);
                        drop(ctx);
                        drop(window);
                        self.rebuild_device(event_loop);
                    }
                }
            }
            RecoveryAction::RecreateDevice => {
                // The old device goes away before a new one is created.
                self.gfx = None;
                self.rebuild_device(event_loop);
            }
            RecoveryAction::GiveUp(reason) => {
                self.error = Some(anyhow::anyhow!(reason));
                event_loop.exit();
            }
        }
    }

    /// Recreates the device, surface and renderer for the window. On
    /// failure the window stays open without graphics and
    /// [`Player::schedule`] retries with backoff until recovery gives up.
    fn rebuild_device(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.clone() else {
            return;
        };
        match self.build_gfx(event_loop, window) {
            Ok(gfx) => {
                self.gfx = Some(gfx);
                self.presenting = true;
                self.present_misses.reset();
                self.recovery.on_recreated();
                log::info!("GPU device recreated");
            }
            Err(e) => {
                let (action, msg) = self
                    .recovery
                    .on_recreate_failed(&format!("{e:#}"), Instant::now());
                if let RecoveryAction::GiveUp(reason) = action {
                    self.error = Some(e.context(reason));
                    event_loop.exit();
                } else if let Some(msg) = msg {
                    log::warn!("{msg}");
                }
            }
        }
    }

    /// Applies window changes requested by scripts this frame.
    fn apply_window_changes(&mut self) {
        let changes = self.sim.state.window.take_changes();
        if changes.is_empty() {
            return;
        }
        let Some(gfx) = &mut self.gfx else { return };
        gfx.settle();
        if let Some(vsync) = changes.vsync {
            gfx.surface.set_vsync(&gfx.ctx, vsync);
        }
        if changes.fullscreen.is_some() || changes.size.is_some() || changes.monitor.is_some() {
            let state = &self.sim.state.window;
            let mode = changes.fullscreen.unwrap_or(state.fullscreen);
            let size = changes.size.unwrap_or(state.size);
            // The chosen monitor; `None` keeps the one the window is on.
            let target = changes
                .monitor
                .and_then(|i| monitors(&gfx.window).into_iter().nth(i));
            match mode {
                FullscreenMode::Windowed => {
                    gfx.window.set_fullscreen(None);
                    if changes.size.is_some() {
                        let _ = gfx
                            .window
                            .request_inner_size(PhysicalSize::new(size.0, size.1));
                    }
                    if let Some(m) = &target {
                        // Centered on the new monitor (ignored where windows cannot
                        // place themselves, e.g. on Wayland).
                        let outer = gfx.window.outer_size();
                        let (x, y) = centered_on(&monitor_info(m), (outer.width, outer.height));
                        gfx.window.set_outer_position(PhysicalPosition::new(x, y));
                    }
                }
                FullscreenMode::Borderless => {
                    gfx.window
                        .set_fullscreen(Some(Fullscreen::Borderless(target)));
                }
                FullscreenMode::Exclusive => {
                    let monitor =
                        target
                            .clone()
                            .or_else(|| gfx.window.current_monitor())
                            .map(|m| {
                                let s = m.size();
                                (s.width, s.height)
                            });
                    let size = exclusive_size(changes.size, monitor, state.size);
                    let modes = monitor_modes(&gfx.window, target.clone());
                    let list: Vec<VideoMode> = modes.iter().map(|(m, _)| *m).collect();
                    let chosen = choose_video_mode(&list, size.0, size.1)
                        .and_then(|c| modes.into_iter().find(|(m, _)| *m == c).map(|(_, h)| h));
                    match chosen {
                        Some(handle) => gfx
                            .window
                            .set_fullscreen(Some(Fullscreen::Exclusive(handle))),
                        None => {
                            log::warn!(
                                "no {}x{} video mode on this monitor; using borderless fullscreen",
                                size.0,
                                size.1
                            );
                            gfx.window
                                .set_fullscreen(Some(Fullscreen::Borderless(target)));
                        }
                    }
                }
            }
        }
        self.sync_window_state();
    }

    /// Enables the input method (IME) while a UI text field is edited or a
    /// script requested text input, and places its candidate window.
    fn apply_ime(&mut self) {
        let Some(window) = &self.window else { return };
        let request = ime_request(&self.sim.state);
        let scale = self.sim.state.scale_factor;
        self.ime.apply(request, scale, &WindowIme(window));
    }

    /// Offers an input event to the built-in pause menu first
    /// (`pause_menu::route_input`, which also pauses and resumes the game);
    /// returns whether the game must not see it.
    fn pause_menu_event(&mut self, event_loop: &ActiveEventLoop, event: &WindowEvent) -> bool {
        let input = match event {
            WindowEvent::KeyboardInput { event, .. } => match event.state {
                ElementState::Pressed => MenuInput::KeyPressed {
                    key: match event.physical_key {
                        PhysicalKey::Code(code) => map_key(code),
                        PhysicalKey::Unidentified(_) => None,
                    },
                    repeat: event.repeat,
                },
                ElementState::Released => MenuInput::KeyReleased,
            },
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self.sim.state.scale_factor.max(0.25);
                MenuInput::PointerMoved(Vec2::new(position.x as f32, position.y as f32) / scale)
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            } => MenuInput::MousePressed,
            WindowEvent::MouseInput { .. } => MenuInput::MouseReleased,
            WindowEvent::MouseWheel { .. } | WindowEvent::Ime(_) => MenuInput::ScrollOrText,
            _ => MenuInput::Other,
        };
        match pause_menu::route_input(&mut self.pause_menu, &mut self.sim, input) {
            Routing::Forward => return false,
            Routing::Swallow => {}
            Routing::Pause => log::info!("paused (built-in pause menu)"),
            Routing::Resume => log::info!("resumed"),
            Routing::Quit => {
                log::info!("quit from the pause menu");
                event_loop.exit();
                return true;
            }
        }
        self.apply_cursor();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
        true
    }

    /// Decides again who handles Escape after hot reload changed a script
    /// or the input actions (`--project` mode; bundles do not change).
    fn recheck_escape(&mut self) {
        let choice = pause_menu::escape_choice(
            self.sim.state.assets.as_ref(),
            &self.manifest.simulation.input_actions,
            self.manifest.player.escape_menu,
        );
        if choice.menu != self.pause_menu.enabled() {
            self.pause_menu.set_enabled(choice.menu);
            log::info!("{}", choice.note);
        }
    }

    /// Mirrors the script-requested cursor lock and visibility onto the
    /// window (unlocked and visible while the pause menu shows).
    fn apply_cursor(&mut self) {
        // While unfocused the cursor belongs to the user: never locked or
        // hidden. The pause menu needs it too.
        let menu = self.pause_menu.is_open();
        let lock = self.sim.state.cursor_locked && self.focused && !menu;
        let visible = (self.sim.state.window.cursor_visible || !self.focused || menu) && !lock;
        let Some(gfx) = &self.gfx else { return };
        if (lock, visible) == self.cursor_applied {
            return;
        }
        if lock != self.cursor_applied.0 {
            if lock {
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
        }
        gfx.window.set_cursor_visible(visible);
        self.cursor_applied = (lock, visible);
    }

    /// Finishes background save commits and persists preferences the game
    /// changed but did not save.
    fn shutdown(&mut self) {
        let saves = &mut self.sim.state.saves;
        saves.flush_commits();
        for (slot, result) in saves.take_commit_results() {
            if let Err(e) = result {
                log::error!("could not save slot `{slot}`: {e}");
            }
        }
        if let Err(e) = saves.flush_prefs() {
            log::error!("could not save preferences: {e}");
        }
    }
}

impl ApplicationHandler for Player {
    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        // Raw motion drives mouse-look while the cursor is locked (the
        // cursor position no longer changes then).
        if let DeviceEvent::MouseMotion { delta } = event
            && self.cursor_applied.0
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
        self.presenting = true;
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.schedule(event_loop);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if self.startup.splash_showing() {
            // Input belongs to the splash: a key or click skips it.
            match &event {
                WindowEvent::KeyboardInput { event, .. } => {
                    if event.state == ElementState::Pressed && !event.repeat {
                        self.startup.skip();
                    }
                    return;
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                } => {
                    self.startup.skip();
                    return;
                }
                _ => {}
            }
        }
        if self.pause_menu_event(event_loop, &event) {
            return;
        }
        if let WindowEvent::Focused(focused) = event
            && !self.manifest.window.run_in_background
        {
            // The game stops while another window has the focus (the pause
            // menu keeps it stopped once the focus is back).
            self.sim.set_paused(!focused || self.pause_menu.is_open());
        }
        let scale = self.sim.state.scale_factor.max(0.25);
        let input = &mut self.sim.state.input;
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gfx) = &mut self.gfx {
                    gfx.settle();
                    gfx.surface.resize(&gfx.ctx, size.width, size.height);
                }
                self.sync_window_state();
            }
            WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Moved(_) => {
                self.sync_window_state();
            }
            WindowEvent::Occluded(occluded) => {
                // While hidden, frames run from the event loop at the idle
                // rate (see `Player::schedule`).
                self.occluded = occluded;
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if !focused {
                    input.reset();
                    // Give the cursor back while unfocused; re-applied on focus.
                    if let Some(gfx) = &self.gfx {
                        let _ = gfx.window.set_cursor_grab(CursorGrabMode::None);
                        gfx.window.set_cursor_visible(true);
                    }
                    self.cursor_applied = (false, true);
                }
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
                if event.state == ElementState::Pressed
                    && let Some(text) = &event.text
                {
                    input.push_text(text);
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                input.set_composition(&text, cursor.map(|(start, _)| start));
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                input.set_composition("", None);
                input.push_text(&text);
            }
            WindowEvent::Ime(Ime::Disabled) => input.set_composition("", None),
            WindowEvent::CursorMoved { position, .. } => {
                // Logical pixels, matching the HUD coordinates.
                let p = Vec2::new(position.x as f32, position.y as f32) / scale;
                if self.cursor_applied.0 {
                    input.set_mouse_position_only(p);
                } else {
                    input.set_mouse_position(p);
                }
            }
            // Re-entering elsewhere must not count as a jump of the cursor.
            WindowEvent::CursorLeft { .. } => input.forget_mouse_position(),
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
            WindowEvent::RedrawRequested => {
                self.presenting = true;
                self.redraw(event_loop);
            }
            _ => {}
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // GPU teardown in a fixed order while the event loop still runs: the
        // render thread exits first (it is idle between frames), then the GPU
        // state drops here (see `Gfx`), so no thread that used the driver exits
        // while the device is destroyed.
        if let Some(mut thread) = self.render_thread.take() {
            thread.stop();
        }
        self.gfx = None;
        self.shutdown();
        self.finish_profile();
    }
}

/// What the desktop shows for the game's window besides its title: on
/// Linux the window is named after the executable (`slime-quest`), the
/// class desktops match with the exported game's `.desktop` entry
/// (`StartupWMClass`) for its icon and name; on Windows the icon also goes
/// to the taskbar and Alt+Tab (the big icon; the title bar takes the small
/// one, set on every system). macOS takes the app's icon from its bundle.
fn with_platform_identity(attrs: WindowAttributes, icon: Option<&Icon>) -> WindowAttributes {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    {
        let _ = icon;
        let stem = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "ember-player".into());
        let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(
            attrs,
            stem.clone(),
            stem.clone(),
        );
        winit::platform::x11::WindowAttributesExtX11::with_name(attrs, stem.clone(), stem)
    }
    #[cfg(windows)]
    {
        winit::platform::windows::WindowAttributesExtWindows::with_taskbar_icon(
            attrs,
            icon.cloned(),
        )
    }
    #[cfg(not(any(
        windows,
        all(unix, not(target_os = "macos"), not(target_os = "android"))
    )))]
    {
        let _ = icon;
        attrs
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
        console::attach_parent_console();
        println!(
            "usage: ember-player [--project <dir>] [--version]\n       \
             ember-player [--project <dir>] --write-movie <dir> [--movie-fps 60] [--movie-frames 600]\n       \
             \x20            [--movie-size 1280x720] [--movie-scene <scene>] [--movie-input <events.ron>]\n       \
             \x20            [--movie-sequence <path.sequence>]\n       \
             ember-player [--project <dir>] [--host [port] | --join <host:port>]\n\n\
             Without arguments the game bundle next to the executable is loaded.\n\
             --write-movie renders the game offscreen at a fixed frame rate into numbered PNG files\n\
             (no window; input from the optional event script, audio silent). With --movie-sequence\n\
             a sequence plays from the first frame and the recording ends with it.\n\
             --host starts an online game on a UDP port (default 7777, 0 for any free port) before\n\
             the first frame; --join connects to one."
        );
        std::process::exit(0);
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        console::attach_parent_console();
        let build = build_info::this_build();
        println!("ember-player: {} for {}", build.describe(), build.target);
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

/// Loads the scripts' native code an export shipped next to the
/// executable (`ember_runtime::export_scripts`), before any script is
/// compiled. Without it, or if it belongs to another engine build, the
/// scripts run in the interpreter and the JIT.
fn load_native_scripts() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(lib) = export_scripts::scripts_library_for_executable(&exe) else {
        return;
    };
    match spark::aot::load(&lib) {
        Ok(s) => log::info!(
            "native script code: {} functions in {} modules ({})",
            s.functions,
            s.modules,
            lib.display()
        ),
        Err(e) => log::warn!("not using the native script code in {}: {e}", lib.display()),
    }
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
    let args: Vec<String> = std::env::args().collect();
    // The player re-executed as its own crash monitor (`crash::monitor`).
    if let Some(code) = crash::monitor::run_if_requested(&args) {
        std::process::exit(code);
    }
    let assets = open_assets().inspect_err(|_| {
        // `main` prints the error to stderr: make it visible in a terminal.
        console::attach_parent_console();
    })?;
    let manifest = ProjectManifest::from_ron(&assets.read_string(PROJECT_FILE)?)
        .context("reading project manifest")?;
    let game_dir = userdata::game_data_dir(&manifest.data_identity());
    let logs = game_dir.as_deref().map(userdata::logs_dir);
    let log_file = logfile::init(LOG_FILTER, logs.as_deref(), logfile::DEFAULT_KEEP_RUNS);
    let crash_dir = game_dir
        .as_deref()
        .map(userdata::crashes_dir)
        .unwrap_or_else(|| std::env::temp_dir().join("ember-crashes"));
    let crash_info = CrashInfo {
        game: manifest.name.clone(),
        game_version: manifest.version.clone(),
    };
    crash::install_panic_hook(crash_dir.clone(), crash_info.clone());
    log::info!("ember-player: {}", build_info::this_build().describe());
    match &log_file {
        Ok(path) => log::info!("logging to {}", path.display()),
        Err(reason) => log::warn!("not writing a log file: {reason}"),
    }
    // Native crashes (segfaults in drivers, aborts) leave minidumps.
    if let Err(e) = crash::monitor::start(&crash_dir, &crash_info) {
        log::warn!("no minidumps for native crashes in this run: {e}");
    }
    if let Some(test) = crash::monitor::TestCrash::from_args(&args) {
        match test {
            Ok(test) => {
                log::logger().flush();
                test.crash();
            }
            Err(e) => bail!(e),
        }
    }
    load_native_scripts();
    // From here on failures also reach the log file (release builds on
    // Windows have no console to print them to).
    let result = match MovieSettings::from_args(&args, &manifest) {
        Ok(Some(movie)) => record_movie(assets, &manifest, &movie),
        Ok(None) => net::launch_from_args(&args)
            .map_err(anyhow::Error::msg)
            .and_then(|online| run(assets, manifest, game_dir, &session_env, online)),
        Err(e) => Err(e.into()),
    };
    if let Err(e) = &result {
        log::error!("{e:#}");
    }
    log::logger().flush();
    result
}

/// Movie mode: records frames offscreen instead of opening a window.
fn record_movie(
    assets: Arc<dyn AssetSource>,
    manifest: &ProjectManifest,
    movie: &MovieSettings,
) -> Result<()> {
    log::info!(
        "recording up to {} frames at {} fps ({}x{}) into {}",
        movie.frames,
        movie.fps,
        movie.size.0,
        movie.size.1,
        movie.out_dir.display()
    );
    let report = movie::record(assets, manifest, movie)?;
    log::info!(
        "wrote {} frames{}",
        report.frames,
        if report.quit { " (the game quit)" } else { "" }
    );
    Ok(())
}

/// Builds the game and runs the event loop until the window closes.
fn run(
    assets: Arc<dyn AssetSource>,
    manifest: ProjectManifest,
    game_dir: Option<PathBuf>,
    session_env: &[(&'static str, String)],
    online: Option<net::NetLaunch>,
) -> Result<()> {
    // Who handles Escape is decided from what the game ships (again after
    // hot reload, see `Player::recheck_escape`).
    let escape = pause_menu::escape_choice(
        assets.as_ref(),
        &manifest.simulation.input_actions,
        manifest.player.escape_menu,
    );
    let pause_menu = PauseMenu::new(escape.menu);
    log::info!("{}", escape.note);
    // Steam first: started outside Steam, a game that must run through it
    // quits here and Steam starts it again.
    let steam = match ember_runtime::steam::Steam::start(&manifest.steam) {
        ember_runtime::steam::SteamStart::RestartThroughSteam => {
            log::info!("steam: restarting the game through the Steam client");
            return Ok(());
        }
        ember_runtime::steam::SteamStart::Run(steam) => steam,
    };
    if manifest.steam.enabled() {
        log::info!("steam: {}", steam.status());
    }
    let mut sim = Simulation::from_scene_path(
        &manifest.startup_scene,
        assets,
        Audio::new(),
        &manifest.simulation,
    )
    .map_err(anyhow::Error::msg)
    .context("loading startup scene")?;
    sim.configure_audio(&manifest.audio);
    match &game_dir {
        Some(dir) => {
            let local: Arc<dyn ember_runtime::core::save::SaveBackend> =
                Arc::new(FsSaveBackend::new(userdata::saves_root(dir)));
            // Steam Cloud mirrors the save files when the project asks.
            match steam.cloud_backend(&manifest.steam) {
                Some(cloud) => {
                    sim.set_save_backend(Arc::new(
                        ember_runtime::core::save::MirroredSaveBackend::new(local, cloud),
                    ));
                    log::info!("save data in {}, mirrored to Steam Cloud", dir.display());
                }
                None => {
                    sim.set_save_backend(local);
                    log::info!("save data in {}", dir.display());
                }
            }
        }
        None => log::warn!(
            "no per-user data directory (set {}); saves will not persist",
            userdata::DATA_DIR_ENV
        ),
    }
    sim.state.steam = steam;
    // Players of other games, or of another version of this one, are
    // turned away when they try to join.
    sim.state
        .net
        .set_game(&manifest.data_identity(), &manifest.version);
    if let Some(online) = &online {
        net::launch(&mut sim.state, online).map_err(anyhow::Error::msg)?;
    }
    let w = &manifest.window;
    sim.state
        .window
        .set_actual(w.start_mode().into(), (w.width, w.height), w.vsync);
    let icon =
        GameIcon::load(sim.state.assets.as_ref(), &manifest.player.icon).unwrap_or_else(|e| {
            log::warn!("{e}; using Ember's icon");
            GameIcon::Ember
        });
    let image = icon.image(WINDOW_ICON_SIZE);
    let window_icon = Icon::from_rgba(image.rgba, image.size, image.size)
        .inspect_err(|e| log::warn!("no window icon: {e}"))
        .ok();
    let splash =
        Splash::load(sim.state.assets.as_ref(), &manifest.player.splash).unwrap_or_else(|e| {
            log::warn!("no splash screen: {e}");
            None
        });
    for (k, v) in session_env {
        log::info!("{k} was not set; using the desktop session's {k}={v}");
    }
    if !display::display_configured() {
        bail!("{}", display::no_display_message());
    }
    let event_loop = EventLoop::new().context("creating event loop")?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut player = Player {
        cursor_applied: (false, true),
        focused: true,
        presenting: true,
        present_misses: PresentTracker::default(),
        occluded: false,
        redraw_requested: None,
        ime: ImeApplier::new(),
        manifest,
        sim,
        window: None,
        gfx: None,
        render_thread: Worker::spawn("ember-render", render_owned)
            .inspect_err(|e| {
                log::warn!("cannot start the render thread ({e}); rendering on the main thread");
            })
            .ok(),
        gamepads: GamepadBackend::new(),
        recovery: SurfaceRecovery::new(),
        last_frame: Instant::now(),
        last_asset_poll: Instant::now(),
        pause_menu,
        startup: Startup::new(splash),
        shown_any: false,
        window_icon,
        error: None,
        profile: ProfileSession::from_env(),
    };
    event_loop.run_app(&mut player).context("event loop")?;
    match player.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
