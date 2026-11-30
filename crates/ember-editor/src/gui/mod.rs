//! The windowed editor: winit event loop, egui integration and viewport
//! rendering. All editor logic lives in [`EditorCore`]; this module only
//! draws it and turns input into core operations.

pub mod inspector;
pub mod panels;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ember_runtime::core::glam::{Mat4, Vec3, Vec4};
use ember_runtime::core::{Collider, ColliderShape};
use ember_runtime::display::{display_configured, no_display_message};
use ember_runtime::render::{SceneRenderer, game_camera, instantiate_model, line, model_nodes};
use ember_runtime::renderer::{DebugLine, GpuContext, WindowSurface, wgpu};
use ember_runtime::window::create_window_gpu;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use crate::camera::screen_ray;
use crate::core::EditorCore;
use crate::host::{capture_with, pump_requests, remove_session, start_server};
use crate::rpc::RpcServer;
use crate::rpc::methods::{CameraChoice, FrameCapture};
use panels::{Action, UiState};

const VIEWPORT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

struct ViewportTarget {
    view: wgpu::TextureView,
    id: egui::TextureId,
    size: (u32, u32),
}

struct Gpu {
    window: Arc<Window>,
    ctx: GpuContext,
    surface: WindowSurface,
    egui_renderer: egui_wgpu::Renderer,
    egui_state: egui_winit::State,
    scene: SceneRenderer,
    viewport: Option<ViewportTarget>,
}

struct GuiCapture<'a> {
    ctx: &'a GpuContext,
    scene: &'a mut SceneRenderer,
}

impl FrameCapture for GuiCapture<'_> {
    fn capture(
        &mut self,
        core: &EditorCore,
        width: u32,
        height: u32,
        camera: CameraChoice,
    ) -> Result<Vec<u8>, String> {
        capture_with(self.ctx, self.scene, core, width, height, camera)
    }
}

struct App {
    core: EditorCore,
    server: RpcServer,
    egui_ctx: egui::Context,
    gpu: Option<Gpu>,
    ui: UiState,
    last_frame: Instant,
    last_reload_check: Instant,
    error: Option<String>,
    /// The window cursor is grabbed for a game's mouse-look.
    cursor_grabbed: bool,
}

fn create_viewport(gpu: &mut Gpu, size: (u32, u32)) {
    let texture = gpu.ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("editor viewport"),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: VIEWPORT_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let id = match &gpu.viewport {
        Some(v) => {
            gpu.egui_renderer.update_egui_texture_from_wgpu_texture(
                &gpu.ctx.device,
                &view,
                wgpu::FilterMode::Linear,
                v.id,
            );
            v.id
        }
        None => gpu.egui_renderer.register_native_texture(
            &gpu.ctx.device,
            &view,
            wgpu::FilterMode::Linear,
        ),
    };
    gpu.viewport = Some(ViewportTarget { view, id, size });
}

/// Builds the editor overlay lines (grid, selection box, collider).
fn overlay_lines(app: &mut App) -> Vec<DebugLine> {
    let mut lines = Vec::new();
    let playing = app.core.is_playing();
    if app.ui.show_grid && !(playing && app.ui.game_camera) {
        let n = 20;
        for i in -n..=n {
            let f = i as f32;
            let c = if i == 0 {
                Vec4::new(0.5, 0.5, 0.55, 0.8)
            } else {
                Vec4::new(0.35, 0.35, 0.38, 0.45)
            };
            lines.push(DebugLine {
                a: Vec3::new(f, 0.0, -n as f32),
                b: Vec3::new(f, 0.0, n as f32),
                color: c,
                depth_test: true,
            });
            lines.push(DebugLine {
                a: Vec3::new(-n as f32, 0.0, f),
                b: Vec3::new(n as f32, 0.0, f),
                color: c,
                depth_test: true,
            });
        }
    }
    let Some(id) = app.core.selection else {
        return lines;
    };
    let Some(gpu) = &mut app.gpu else {
        return lines;
    };
    let world = app.core.active_world();
    if !world.contains(id) {
        return lines;
    }
    let m = world.global_transform(id).matrix();
    let color = Vec4::new(1.0, 0.65, 0.1, 1.0);
    if let Some(b) = gpu
        .scene
        .local_bounds(&gpu.ctx, app.core.assets.as_ref(), world, id)
    {
        box_lines(&mut lines, m, b.min, b.max, color);
    }
    if app.ui.show_colliders
        && let Some(c) = world.get::<Collider>(id).map(|c| *c)
    {
        collider_lines(&mut lines, m, &c, Vec4::new(0.2, 1.0, 0.4, 1.0));
    }
    lines
}

fn box_lines(out: &mut Vec<DebugLine>, m: Mat4, min: Vec3, max: Vec3, color: Vec4) {
    let c = |x: bool, y: bool, z: bool| {
        m.transform_point3(Vec3::new(
            if x { max.x } else { min.x },
            if y { max.y } else { min.y },
            if z { max.z } else { min.z },
        ))
    };
    let edges = [
        ((false, false, false), (true, false, false)),
        ((false, true, false), (true, true, false)),
        ((false, false, true), (true, false, true)),
        ((false, true, true), (true, true, true)),
        ((false, false, false), (false, true, false)),
        ((true, false, false), (true, true, false)),
        ((false, false, true), (false, true, true)),
        ((true, false, true), (true, true, true)),
        ((false, false, false), (false, false, true)),
        ((true, false, false), (true, false, true)),
        ((false, true, false), (false, true, true)),
        ((true, true, false), (true, true, true)),
    ];
    for (a, b) in edges {
        out.push(line(c(a.0, a.1, a.2), c(b.0, b.1, b.2), color));
    }
}

fn circle_lines(
    out: &mut Vec<DebugLine>,
    m: Mat4,
    center: Vec3,
    u: Vec3,
    v: Vec3,
    r: f32,
    color: Vec4,
) {
    let n = 32;
    for i in 0..n {
        let a0 = i as f32 / n as f32 * std::f32::consts::TAU;
        let a1 = (i + 1) as f32 / n as f32 * std::f32::consts::TAU;
        let p0 = center + (u * a0.cos() + v * a0.sin()) * r;
        let p1 = center + (u * a1.cos() + v * a1.sin()) * r;
        out.push(line(m.transform_point3(p0), m.transform_point3(p1), color));
    }
}

fn collider_lines(out: &mut Vec<DebugLine>, m: Mat4, c: &Collider, color: Vec4) {
    let o = c.offset;
    match c.shape {
        ColliderShape::Box { half_extents } => {
            box_lines(out, m, o - half_extents, o + half_extents, color)
        }
        ColliderShape::Sphere { radius } => {
            circle_lines(out, m, o, Vec3::X, Vec3::Y, radius, color);
            circle_lines(out, m, o, Vec3::X, Vec3::Z, radius, color);
            circle_lines(out, m, o, Vec3::Y, Vec3::Z, radius, color);
        }
        ColliderShape::Capsule {
            half_height,
            radius,
        }
        | ColliderShape::Cylinder {
            half_height,
            radius,
        } => {
            for y in [-half_height, half_height] {
                circle_lines(out, m, o + Vec3::Y * y, Vec3::X, Vec3::Z, radius, color);
            }
            for d in [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z] {
                out.push(line(
                    m.transform_point3(o + d * radius - Vec3::Y * half_height),
                    m.transform_point3(o + d * radius + Vec3::Y * half_height),
                    color,
                ));
            }
            if matches!(c.shape, ColliderShape::Capsule { .. }) {
                circle_lines(
                    out,
                    m,
                    o + Vec3::Y * half_height,
                    Vec3::X,
                    Vec3::Y,
                    radius,
                    color,
                );
                circle_lines(
                    out,
                    m,
                    o - Vec3::Y * half_height,
                    Vec3::X,
                    Vec3::Y,
                    radius,
                    color,
                );
            }
        }
    }
}

impl App {
    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let attrs = Window::default_attributes()
            .with_title(format!("Ember Editor — {}", self.core.manifest.name))
            .with_inner_size(LogicalSize::new(1600.0, 960.0));
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
        let (ctx, surface) = create_window_gpu(event_loop, window.clone(), true, false)
            .map_err(|e| e.to_string())?;
        let egui_renderer = egui_wgpu::Renderer::new(
            &ctx.device,
            surface.format(),
            egui_wgpu::RendererOptions::default(),
        );
        let max_side = ctx.device.limits().max_texture_dimension_2d as usize;
        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(max_side),
        );
        let scene = SceneRenderer::new(&ctx, VIEWPORT_FORMAT).map_err(|e| e.to_string())?;
        self.gpu = Some(Gpu {
            window,
            ctx,
            surface,
            egui_renderer,
            egui_state,
            scene,
            viewport: None,
        });
        Ok(())
    }

    fn handle_actions(&mut self) {
        for action in std::mem::take(&mut self.ui.actions) {
            match action {
                // Handled before actions are processed.
                Action::Quit => {}
                Action::Pick(p) => {
                    let Some(gpu) = &mut self.gpu else { continue };
                    let rect = self.ui.viewport_rect;
                    let size = glam::Vec2::new(rect.width(), rect.height());
                    let cam = self.core.editor_camera.desc();
                    let (o, d) = screen_ray(&cam, p, size);
                    self.core.selection = gpu.scene.pick(
                        &gpu.ctx,
                        self.core.assets.as_ref(),
                        self.core.active_world(),
                        o,
                        d,
                    );
                }
                Action::FrameSelection => {
                    let Some(id) = self.core.selection else {
                        continue;
                    };
                    let world = self.core.active_world();
                    let g = world.global_transform(id);
                    let mut radius = 1.0;
                    if let Some(gpu) = &mut self.gpu
                        && let Some(b) =
                            gpu.scene
                                .local_bounds(&gpu.ctx, self.core.assets.as_ref(), world, id)
                    {
                        let s = g.to_transform().scale.abs().max_element();
                        radius = ((b.max - b.min).length() * 0.5 * s).max(0.25);
                    }
                    let center = g.translation();
                    self.core.editor_camera.frame(center, radius);
                }
                Action::ImportModel(path) => {
                    let Some(gpu) = &mut self.gpu else { continue };
                    let Some(model) = gpu.scene.model(&gpu.ctx, self.core.assets.as_ref(), &path)
                    else {
                        for e in gpu.scene.take_errors() {
                            self.ui.error(e);
                        }
                        continue;
                    };
                    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                    let focus = self.core.editor_camera.focus;
                    let r = self.core.edit(&format!("Import {name}"), |w, _| {
                        let root = instantiate_model(w, &model_nodes(&model), &path, &name);
                        let _ = w.insert(
                            root,
                            ember_runtime::core::Transform::from_translation(focus),
                        );
                        Ok(root)
                    });
                    if let Ok(root) = r {
                        self.core.selection = Some(root);
                        self.ui.status(format!("Imported {path}"));
                    }
                }
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f64();
        self.last_frame = now;

        // Simulation and automation.
        if let Some(play) = &mut self.core.play {
            let (w, h) = self.ui.viewport_pixels;
            play.sim.state.screen_size = glam::Vec2::new(w as f32, h as f32);
        }
        self.core.tick(dt);
        self.sync_cursor_grab();
        if self
            .core
            .play
            .as_ref()
            .is_some_and(|p| p.sim.state.quit_requested)
        {
            self.core.stop_play();
            self.ui.game_input = false;
            self.ui.status("Game requested quit; play mode stopped");
        }
        let effects = {
            let capture = self.gpu.as_mut().map(|g| GuiCapture {
                ctx: &g.ctx,
                scene: &mut g.scene,
            });
            let mut capture = capture;
            pump_requests(
                &mut self.core,
                &self.server,
                capture.as_mut().map(|c| c as &mut dyn FrameCapture),
            )
        };
        if effects.quit {
            event_loop.exit();
            return;
        }
        if now.duration_since(self.last_reload_check) > Duration::from_millis(500) {
            self.last_reload_check = now;
            for p in self.core.reload_changed_scripts() {
                self.ui.status(format!("Hot reloaded {p}"));
            }
        }

        // UI.
        let Some(gpu) = &mut self.gpu else { return };
        self.ui.viewport_texture = gpu.viewport.as_ref().map(|v| v.id);
        let raw = gpu.egui_state.take_egui_input(&gpu.window);
        let core = &mut self.core;
        let ui_state = &mut self.ui;
        let mut full = self
            .egui_ctx
            .run_ui(raw, |root| panels::draw(root, core, ui_state));
        let gpu = self.gpu.as_mut().expect("gpu initialized");
        gpu.egui_state
            .handle_platform_output(&gpu.window, std::mem::take(&mut full.platform_output));
        // Upload new egui textures right away so no early return below can
        // drop unapplied deltas; frees are applied after the frame.
        let textures = std::mem::take(&mut full.textures_delta);
        for (id, deltas) in &textures.set {
            for delta in deltas {
                gpu.egui_renderer
                    .update_texture(&gpu.ctx.device, &gpu.ctx.queue, *id, delta);
            }
        }
        let frees = textures.free.clone();
        let mut textures = textures;
        textures.clear();
        if self.ui.actions.contains(&Action::Quit) {
            event_loop.exit();
            return;
        }
        self.handle_actions();
        let overlay = overlay_lines(self);
        let gpu = self.gpu.as_mut().expect("gpu initialized");

        // Scene into the viewport texture.
        let wanted = self.ui.viewport_pixels;
        if gpu.viewport.as_ref().is_none_or(|v| v.size != wanted) {
            create_viewport(gpu, wanted);
        }
        if let Some(vp) = &gpu.viewport {
            let (world, settings, lines) = match &self.core.play {
                Some(p) => (
                    &p.sim.state.world,
                    &p.sim.state.settings,
                    p.sim.state.debug_lines.as_slice(),
                ),
                None => (&self.core.world, &self.core.settings, &[][..]),
            };
            let game_view = self.core.is_playing() && self.ui.game_camera;
            let camera = if game_view {
                game_camera(world)
            } else {
                self.core.editor_camera.desc()
            };
            let ui_cmds = match (&self.core.play, game_view) {
                (Some(p), true) => p.sim.state.ui.as_slice(),
                _ => &[][..],
            };
            gpu.scene.render(
                &gpu.ctx,
                world,
                settings,
                self.core.assets.as_ref(),
                camera,
                lines,
                &overlay,
                ui_cmds,
                &vp.view,
                vp.size.0,
                vp.size.1,
            );
            for e in gpu.scene.take_errors() {
                self.core.log.error("assets", e);
            }
        }

        // egui into the window.
        let frame = match gpu.surface.acquire(&gpu.ctx) {
            Ok(Some(f)) => f,
            Ok(None) => {
                gpu.window.request_redraw();
                return;
            }
            Err(e) => {
                log::error!("surface: {e}");
                gpu.window.request_redraw();
                return;
            }
        };
        let (w, h) = gpu.surface.size();
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [w, h],
            pixels_per_point: full.pixels_per_point,
        };
        let jobs = self
            .egui_ctx
            .tessellate(std::mem::take(&mut full.shapes), full.pixels_per_point);
        let mut encoder = gpu
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("egui"),
            });
        let extra = gpu.egui_renderer.update_buffers(
            &gpu.ctx.device,
            &gpu.ctx.queue,
            &mut encoder,
            &jobs,
            &screen,
        );
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: frame.view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.08,
                            g: 0.08,
                            b: 0.09,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut pass = pass.forget_lifetime();
            gpu.egui_renderer.render(&mut pass, &jobs, &screen);
        }
        gpu.ctx
            .queue
            .submit(extra.into_iter().chain([encoder.finish()]));
        gpu.surface.present(&gpu.ctx, frame);
        for id in &frees {
            gpu.egui_renderer.free_texture(id);
        }
        gpu.window.request_redraw();
    }
}

impl App {
    /// Grabs and hides the cursor while a running game asked for mouse-look
    /// and owns the input; releases it otherwise.
    fn sync_cursor_grab(&mut self) {
        let want = self.ui.game_input
            && self
                .core
                .play
                .as_ref()
                .is_some_and(|p| p.sim.state.cursor_locked);
        let Some(gpu) = &self.gpu else { return };
        if want == self.cursor_grabbed {
            return;
        }
        if want {
            let grabbed = gpu
                .window
                .set_cursor_grab(winit::window::CursorGrabMode::Locked)
                .or_else(|_| {
                    gpu.window
                        .set_cursor_grab(winit::window::CursorGrabMode::Confined)
                });
            if let Err(e) = grabbed {
                log::warn!("cannot lock the cursor: {e}");
            }
        } else {
            let _ = gpu
                .window
                .set_cursor_grab(winit::window::CursorGrabMode::None);
        }
        gpu.window.set_cursor_visible(!want);
        self.cursor_grabbed = want;
    }
}

impl ApplicationHandler for App {
    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        if let winit::event::DeviceEvent::MouseMotion { delta } = event
            && self.cursor_grabbed
            && let Some(play) = &mut self.core.play
        {
            play.sim
                .state
                .input
                .add_mouse_motion(glam::Vec2::new(delta.0 as f32, delta.1 as f32));
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_none()
            && let Err(e) = self.init(event_loop)
        {
            self.error = Some(e);
            event_loop.exit();
            return;
        }
        if let Some(g) = &self.gpu {
            g.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(gpu) = &mut self.gpu else { return };
        let _ = gpu.egui_state.on_window_event(&gpu.window, &event);
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => gpu.surface.resize(&gpu.ctx, size.width, size.height),
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }
}

/// Runs the windowed editor until it is closed.
pub fn run_gui(core: EditorCore, port: u16, auth: bool) -> Result<(), String> {
    // Open the event loop first: without a display there is nothing to
    // run, and no session file should be left behind.
    if !display_configured() {
        return Err(no_display_message());
    }
    let event_loop = EventLoop::new().map_err(|e| format!("cannot open a window: {e}"))?;
    let server = start_server(&core.project_dir, port, auth)
        .map_err(|e| format!("cannot start RPC server: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let egui_ctx = egui::Context::default();
    egui_ctx.set_visuals(egui::Visuals::dark());
    let project_dir = core.project_dir.clone();
    let mut app = App {
        core,
        server,
        egui_ctx,
        gpu: None,
        ui: UiState::default(),
        last_frame: Instant::now(),
        last_reload_check: Instant::now(),
        error: None,
        cursor_grabbed: false,
    };
    let result = event_loop.run_app(&mut app).map_err(|e| e.to_string());
    remove_session(&project_dir);
    if app.core.dirty {
        log::warn!("exiting with unsaved scene changes");
    }
    if let Some(e) = app.error {
        return Err(e);
    }
    result
}
