//! The project launcher: shown when the editor starts without a project.
//!
//! Like Unity Hub or Godot's project manager it lists recent projects,
//! creates new ones from templates and opens existing folders through an
//! in-app folder browser (no native dialog dependency, so it works the same
//! on every platform and in automated tests). Choosing a project starts the
//! editor for it in a fresh process and closes the launcher.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{RichText, Ui};
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::project::{PROJECT_FILE, ProjectManifest, create_project};
use ember_runtime::core::{
    BodyType, Camera, Collider, ColliderShape, Material, MeshRenderer, Primitive, RigidBody,
    Script, Tags, Transform,
};
use ember_runtime::renderer::{GpuContext, WindowSurface, wgpu};
use ember_runtime::window::create_window_gpu;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use super::commands::file_stem;
use super::dialogs::SCRIPT_TEMPLATES;
use super::icons;
use super::state::Prefs;
use super::theme::{self, PALETTE};
use super::widgets;
use crate::core::EditorCore;

/// Project templates offered for new projects: (name, description).
pub const TEMPLATES: &[(&str, &str)] = &[
    ("Empty 3D", "A camera, a sun, a floor and a cube."),
    (
        "Starter game",
        "A player you can move with WASD, a follow camera and coins to collect — a working game to learn from.",
    ),
];

/// One entry of the folder browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// Folder name.
    pub name: String,
    /// Full path.
    pub path: PathBuf,
    /// Contains an Ember project.
    pub is_project: bool,
}

/// Is `dir` an Ember project?
pub fn is_project(dir: &Path) -> bool {
    dir.join(PROJECT_FILE).is_file()
}

/// Sub-folders of `dir` (hidden folders skipped), projects marked.
pub fn list_dirs(dir: &Path) -> Vec<DirEntry> {
    let mut out: Vec<DirEntry> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    if name.starts_with('.') {
                        return None;
                    }
                    let path = e.path();
                    Some(DirEntry {
                        is_project: is_project(&path),
                        name,
                        path,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| {
        b.is_project
            .cmp(&a.is_project)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// Creates a project named `name` in a new folder under `location` from a
/// template. Returns the project folder.
pub fn create_from_template(
    location: &Path,
    name: &str,
    template: usize,
) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("enter a project name".into());
    }
    if name.len() > 120 {
        return Err("the project name is too long".into());
    }
    let dir = location.join(file_stem(name));
    if dir.exists()
        && std::fs::read_dir(&dir)
            .map(|mut d| d.next().is_some())
            .unwrap_or(true)
    {
        return Err(format!("{} already exists and is not empty", dir.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    create_project(&dir, name).map_err(|e| e.to_string())?;
    if template == 1 {
        starter_game(&dir)?;
    }
    Ok(dir)
}

/// Turns a fresh project into a small working game.
fn starter_game(dir: &Path) -> Result<(), String> {
    let mut core = EditorCore::open(dir, false).map_err(|e| e.to_string())?;
    let script = |name: &str| {
        SCRIPT_TEMPLATES
            .iter()
            .find(|t| t.0 == name)
            .map(|t| t.2)
            .unwrap_or_default()
    };
    core.write_script("scripts/player.spk", script("Player controller"), false)
        .map_err(|e| e.to_string())?;
    core.write_script("scripts/follow_camera.spk", script("Follow camera"), false)
        .map_err(|e| e.to_string())?;
    core.write_script("scripts/coin.spk", script("Collectible"), false)
        .map_err(|e| e.to_string())?;
    let r = core.edit("Starter game", |w, _| {
        // The template's cube becomes the player.
        let player = w
            .find_by_name("Cube")
            .unwrap_or_else(|| w.spawn_named("Player"));
        let _ = w.insert(player, ember_runtime::core::Name("Player".into()));
        let _ = w.insert(
            player,
            Transform::from_translation(Vec3::new(0.0, 0.5, 0.0)),
        );
        let _ = w.insert(
            player,
            MeshRenderer::primitive(
                Primitive::Capsule,
                Material::color(Vec3::new(0.25, 0.55, 0.95)),
            ),
        );
        let _ = w.insert(
            player,
            RigidBody {
                lock_rotations: true,
                ..RigidBody::default()
            },
        );
        let _ = w.insert(
            player,
            Collider {
                shape: ColliderShape::Capsule {
                    half_height: 0.5,
                    radius: 0.5,
                },
                ..Collider::default()
            },
        );
        let _ = w.insert(player, Tags(vec!["player".into()]));
        let _ = w.insert(
            player,
            Script {
                path: "scripts/player.spk".into(),
                ..Script::default()
            },
        );
        if let Some(t) = w.get_mut::<Transform>(player).map(|t| *t) {
            let mut t = t;
            t.translation.y = 1.0;
            let _ = w.insert(player, t);
        }
        // Follow camera.
        let cams: Vec<_> = w
            .entities()
            .into_iter()
            .filter(|&e| w.has::<Camera>(e))
            .collect();
        if let Some(&cam) = cams.first() {
            let mut s = Script {
                path: "scripts/follow_camera.spk".into(),
                ..Script::default()
            };
            s.fields.insert(
                "target".into(),
                ember_runtime::core::FieldValue::Entity(player),
            );
            let _ = w.insert(cam, s);
        }
        // Coins in a ring.
        for i in 0..6 {
            let a = i as f32 / 6.0 * std::f32::consts::TAU;
            let coin = w.spawn_named(format!("Coin {}", i + 1));
            let mut t = Transform::from_translation(Vec3::new(a.cos() * 4.0, 0.8, a.sin() * 4.0));
            t.scale = Vec3::new(0.6, 0.12, 0.6);
            t.rotation = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
            let _ = w.insert(coin, t);
            let mut m = Material::color(Vec3::new(1.0, 0.8, 0.2));
            m.metallic = 1.0;
            m.roughness = 0.3;
            m.emissive = Vec3::new(1.0, 0.7, 0.1);
            m.emissive_strength = 0.6;
            let _ = w.insert(coin, MeshRenderer::primitive(Primitive::Cylinder, m));
            let _ = w.insert(
                coin,
                Collider {
                    shape: ColliderShape::Cylinder {
                        half_height: 0.5,
                        radius: 0.5,
                    },
                    is_sensor: true,
                    ..Collider::default()
                },
            );
            let _ = w.insert(
                coin,
                Script {
                    path: "scripts/coin.spk".into(),
                    ..Script::default()
                },
            );
        }
        // A few obstacles.
        for (i, (x, z)) in [(2.5, -2.0), (-3.0, 1.5), (0.5, 3.5)]
            .into_iter()
            .enumerate()
        {
            let b = w.spawn_named(format!("Crate {}", i + 1));
            let _ = w.insert(b, Transform::from_translation(Vec3::new(x, 0.5, z)));
            let _ = w.insert(
                b,
                MeshRenderer::primitive(
                    Primitive::Cube,
                    Material::color(Vec3::new(0.65, 0.45, 0.3)),
                ),
            );
            let _ = w.insert(
                b,
                RigidBody {
                    body_type: BodyType::Fixed,
                    ..RigidBody::default()
                },
            );
            let _ = w.insert(b, Collider::default());
        }
        Ok(())
    });
    r.map_err(|e| e.to_string())?;
    core.save_scene(None).map_err(|e| e.to_string())?;
    Ok(())
}

/// Default folder for new projects.
pub fn default_location() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .map(|h| h.join("EmberProjects"))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Debug, PartialEq)]
enum Page {
    Home,
    New,
    Open,
}

/// Launcher UI state.
#[derive(Debug)]
pub struct Launcher {
    page: Page,
    prefs: Prefs,
    new_name: String,
    new_location: String,
    template: usize,
    browse_dir: PathBuf,
    browse_entries: Vec<DirEntry>,
    browse_path_text: String,
    selected: Option<PathBuf>,
    error: Option<String>,
    /// The project the user chose.
    pub chosen: Option<PathBuf>,
}

impl Launcher {
    /// A launcher starting in `start_dir` (for the folder browser).
    pub fn new(prefs: Prefs, start_dir: PathBuf) -> Self {
        let mut l = Self {
            page: Page::Home,
            prefs,
            new_name: "My Game".into(),
            new_location: default_location().display().to_string(),
            template: 1,
            browse_dir: start_dir.clone(),
            browse_entries: Vec::new(),
            browse_path_text: start_dir.display().to_string(),
            selected: None,
            error: None,
            chosen: None,
        };
        l.browse(start_dir);
        l
    }

    fn browse(&mut self, dir: PathBuf) {
        self.browse_entries = list_dirs(&dir);
        self.browse_path_text = dir.display().to_string();
        self.browse_dir = dir;
        self.selected = None;
    }

    /// Draws the launcher.
    pub fn ui(&mut self, u: &mut Ui) {
        let avail = u.available_size();
        let width = avail.x.clamp(420.0, 760.0);
        u.vertical_centered(|u| {
            u.add_space((avail.y * 0.06).clamp(10.0, 60.0));
            u.label(RichText::new(icons::FIRE).size(40.0).color(PALETTE.accent));
            u.label(RichText::new("Ember").size(28.0).strong());
            u.label(RichText::new("3D game engine").color(PALETTE.text_dim));
            u.add_space(16.0);
            u.allocate_ui(egui::vec2(width, avail.y - 160.0), |u| {
                egui::Frame::new()
                    .fill(PALETTE.bg_raised)
                    .corner_radius(10)
                    .inner_margin(egui::Margin::same(18))
                    .show(u, |u| {
                        u.set_width(width - 36.0);
                        u.with_layout(egui::Layout::top_down(egui::Align::Min), |u| {
                            match self.page {
                                Page::Home => self.home(u),
                                Page::New => self.new_page(u),
                                Page::Open => self.open_page(u),
                            }
                            if let Some(e) = &self.error {
                                u.add_space(8.0);
                                u.label(
                                    RichText::new(format!("{}  {e}", icons::WARNING_CIRCLE))
                                        .color(PALETTE.error),
                                );
                            }
                        });
                    });
            });
        });
    }

    fn home(&mut self, u: &mut Ui) {
        u.horizontal(|u| {
            if widgets::primary_button(u, format!("{}  New Project", icons::FILE_PLUS)).clicked() {
                self.page = Page::New;
                self.error = None;
            }
            if u.add(
                egui::Button::new(format!("{}  Open Project…", icons::FOLDER_OPEN))
                    .min_size(egui::vec2(0.0, 26.0)),
            )
            .clicked()
            {
                self.page = Page::Open;
                self.error = None;
            }
        });
        u.add_space(12.0);
        u.label(RichText::new("Recent projects").color(PALETTE.text_dim));
        u.separator();
        let recent: Vec<PathBuf> = self.prefs.recent_projects.clone();
        if recent.is_empty() {
            widgets::hint(
                u,
                "No recent projects yet. Create one, or open an existing project folder.",
            );
        }
        egui::ScrollArea::vertical().max_height(320.0).show(u, |u| {
            for p in recent {
                let exists = is_project(&p);
                let name = ProjectManifest::load(&p)
                    .map(|m| m.name)
                    .unwrap_or_else(|_| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default()
                    });
                let resp = u
                    .add_enabled(
                        exists,
                        egui::Button::new(
                            RichText::new(format!(
                                "{}  {name}\n      {}",
                                icons::CUBE,
                                p.display()
                            ))
                            .color(if exists {
                                PALETTE.text
                            } else {
                                PALETTE.text_faint
                            }),
                        )
                        .frame(false)
                        .min_size(egui::vec2(u.available_width(), 40.0)),
                    )
                    .on_hover_text(if exists {
                        "Open this project"
                    } else {
                        "The folder no longer contains a project"
                    });
                if resp.clicked() {
                    self.chosen = Some(p.clone());
                }
            }
        });
    }

    fn new_page(&mut self, u: &mut Ui) {
        u.label(RichText::new("New project").heading());
        u.add_space(8.0);
        widgets::row(u, "Name", |u| {
            u.add(egui::TextEdit::singleline(&mut self.new_name).desired_width(f32::INFINITY));
        });
        widgets::row(u, "Location", |u| {
            u.add(egui::TextEdit::singleline(&mut self.new_location).desired_width(f32::INFINITY));
        });
        let folder = PathBuf::from(self.new_location.trim()).join(file_stem(&self.new_name));
        widgets::row(u, "Folder", |u| {
            u.label(
                RichText::new(folder.display().to_string())
                    .small()
                    .color(PALETTE.text_dim),
            );
        });
        u.add_space(6.0);
        u.label(RichText::new("Template").color(PALETTE.text_dim));
        for (i, (name, desc)) in TEMPLATES.iter().enumerate() {
            u.radio_value(&mut self.template, i, RichText::new(*name).strong());
            u.horizontal(|u| {
                u.add_space(24.0);
                u.label(RichText::new(*desc).small().color(PALETTE.text_faint));
            });
        }
        u.add_space(10.0);
        u.horizontal(|u| {
            if u.button("Back").clicked() {
                self.page = Page::Home;
                self.error = None;
            }
            if widgets::primary_button(u, "Create & Open").clicked() {
                match create_from_template(
                    Path::new(self.new_location.trim()),
                    &self.new_name,
                    self.template,
                ) {
                    Ok(dir) => self.chosen = Some(dir),
                    Err(e) => self.error = Some(e),
                }
            }
        });
    }

    fn open_page(&mut self, u: &mut Ui) {
        u.label(RichText::new("Open project").heading());
        widgets::hint(
            u,
            "Choose a folder that contains an ember.project.ron file (marked with an icon).",
        );
        u.add_space(6.0);
        u.horizontal(|u| {
            if widgets::icon_button(u, icons::ARROW_UP, "Parent folder").clicked()
                && let Some(p) = self.browse_dir.parent().map(Path::to_path_buf)
            {
                self.browse(p);
            }
            let r = u.add(
                egui::TextEdit::singleline(&mut self.browse_path_text).desired_width(f32::INFINITY),
            );
            if r.lost_focus() && u.input(|i| i.key_pressed(egui::Key::Enter)) {
                let p = PathBuf::from(self.browse_path_text.trim());
                if p.is_dir() {
                    self.browse(p);
                } else {
                    self.error = Some(format!("{} is not a folder", p.display()));
                }
            }
        });
        u.separator();
        let mut go: Option<PathBuf> = None;
        egui::ScrollArea::vertical().max_height(300.0).show(u, |u| {
            if self.browse_entries.is_empty() {
                widgets::hint(u, "No sub-folders here.");
            }
            for e in &self.browse_entries {
                let icon = if e.is_project {
                    icons::CUBE
                } else {
                    icons::FOLDER
                };
                let sel = self.selected.as_ref() == Some(&e.path);
                let text = if e.is_project {
                    RichText::new(format!("{icon}  {}   (project)", e.name)).color(PALETTE.accent)
                } else {
                    RichText::new(format!("{icon}  {}", e.name))
                };
                let r = u.selectable_label(sel, text);
                if r.clicked() {
                    self.selected = Some(e.path.clone());
                }
                if r.double_clicked() {
                    go = Some(e.path.clone());
                }
            }
        });
        if let Some(p) = go {
            if is_project(&p) {
                self.chosen = Some(p);
            } else {
                self.browse(p);
            }
        }
        u.add_space(8.0);
        let target = self
            .selected
            .clone()
            .unwrap_or_else(|| self.browse_dir.clone());
        u.horizontal(|u| {
            if u.button("Back").clicked() {
                self.page = Page::Home;
                self.error = None;
            }
            let ok = is_project(&target);
            if u.add_enabled(
                ok,
                egui::Button::new(RichText::new("Open").color(egui::Color32::WHITE))
                    .fill(PALETTE.accent.gamma_multiply(0.85)),
            )
            .on_disabled_hover_text("Select a folder that contains a project")
            .clicked()
            {
                self.chosen = Some(target.clone());
            }
        });
    }
}

struct LauncherGpu {
    window: Arc<Window>,
    ctx: GpuContext,
    surface: WindowSurface,
    renderer: egui_wgpu::Renderer,
    state: egui_winit::State,
}

struct LauncherApp {
    egui_ctx: egui::Context,
    gpu: Option<LauncherGpu>,
    launcher: Launcher,
    error: Option<String>,
}

impl ApplicationHandler for LauncherApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Ember — Projects")
            .with_inner_size(LogicalSize::new(900.0, 680.0));
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.error = Some(e.to_string());
                event_loop.exit();
                return;
            }
        };
        let (ctx, surface) = match create_window_gpu(event_loop, window.clone(), true, false) {
            Ok(v) => v,
            Err(e) => {
                self.error = Some(e.to_string());
                event_loop.exit();
                return;
            }
        };
        let renderer = egui_wgpu::Renderer::new(
            &ctx.device,
            surface.format(),
            egui_wgpu::RendererOptions::default(),
        );
        let state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        window.request_redraw();
        self.gpu = Some(LauncherGpu {
            window,
            ctx,
            surface,
            renderer,
            state,
        });
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(g) = &mut self.gpu else { return };
        let _ = g.state.on_window_event(&g.window, &event);
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(s) => g.surface.resize(&g.ctx, s.width, s.height),
            WindowEvent::RedrawRequested => {
                let raw = g.state.take_egui_input(&g.window);
                let launcher = &mut self.launcher;
                let mut full = self.egui_ctx.run_ui(raw, |root| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(PALETTE.bg_deep))
                        .show(root, |u| launcher.ui(u));
                });
                g.state
                    .handle_platform_output(&g.window, std::mem::take(&mut full.platform_output));
                let mut textures = std::mem::take(&mut full.textures_delta);
                for (id, deltas) in &textures.set {
                    for d in deltas {
                        g.renderer
                            .update_texture(&g.ctx.device, &g.ctx.queue, *id, d);
                    }
                }
                let frees = textures.free.clone();
                textures.clear();
                if self.launcher.chosen.is_some() {
                    event_loop.exit();
                    return;
                }
                match g.surface.acquire(&g.ctx) {
                    Ok(Some(frame)) => {
                        let (w, h) = g.surface.size();
                        let screen = egui_wgpu::ScreenDescriptor {
                            size_in_pixels: [w, h],
                            pixels_per_point: full.pixels_per_point,
                        };
                        let jobs = self
                            .egui_ctx
                            .tessellate(std::mem::take(&mut full.shapes), full.pixels_per_point);
                        let mut enc =
                            g.ctx
                                .device
                                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                                    label: Some("launcher"),
                                });
                        let extra = g.renderer.update_buffers(
                            &g.ctx.device,
                            &g.ctx.queue,
                            &mut enc,
                            &jobs,
                            &screen,
                        );
                        {
                            let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                                label: Some("launcher pass"),
                                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                    view: frame.view(),
                                    depth_slice: None,
                                    resolve_target: None,
                                    ops: wgpu::Operations {
                                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                        store: wgpu::StoreOp::Store,
                                    },
                                })],
                                depth_stencil_attachment: None,
                                timestamp_writes: None,
                                occlusion_query_set: None,
                                multiview_mask: None,
                            });
                            let mut pass = pass.forget_lifetime();
                            g.renderer.render(&mut pass, &jobs, &screen);
                        }
                        g.ctx.queue.submit(extra.into_iter().chain([enc.finish()]));
                        g.surface.present(&g.ctx, frame);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        let s = g.window.inner_size();
                        g.surface.resize(&g.ctx, s.width, s.height);
                    }
                }
                for id in &frees {
                    g.renderer.free_texture(id);
                }
                g.window.request_redraw();
            }
            _ => {}
        }
    }
}

/// Runs the launcher until the user picks (or creates) a project; returns
/// it, or `None` when the window was closed.
pub fn run_launcher(start_dir: PathBuf) -> Result<Option<PathBuf>, String> {
    if !ember_runtime::display::display_configured() {
        return Err(ember_runtime::display::no_display_message());
    }
    let event_loop = EventLoop::new().map_err(|e| format!("cannot open a window: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let egui_ctx = egui::Context::default();
    theme::install(&egui_ctx);
    let prefs = super::load_prefs(
        super::config_dir()
            .map(|d| d.join("editor_prefs.json"))
            .as_deref(),
    );
    let mut app = LauncherApp {
        egui_ctx,
        gpu: None,
        launcher: Launcher::new(prefs, start_dir),
        error: None,
    };
    event_loop.run_app(&mut app).map_err(|e| e.to_string())?;
    if let Some(e) = app.error {
        return Err(e);
    }
    Ok(app.launcher.chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_with_projects_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("zeta")).unwrap();
        std::fs::create_dir(dir.path().join(".hidden")).unwrap();
        create_project(&dir.path().join("game"), "Game").unwrap();
        let e = list_dirs(dir.path());
        assert_eq!(
            e.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["game", "zeta"]
        );
        assert!(e[0].is_project && !e[1].is_project);
        assert!(list_dirs(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn creates_projects_from_templates() {
        let dir = tempfile::tempdir().unwrap();
        let empty = create_from_template(dir.path(), "Empty One", 0).unwrap();
        assert!(is_project(&empty));
        assert_eq!(empty.file_name().unwrap(), "empty_one");
        let starter = create_from_template(dir.path(), "Starter", 1).unwrap();
        let core = EditorCore::open(&starter, false).unwrap();
        let player = core.world.find_by_name("Player").expect("player");
        assert!(core.world.has::<Script>(player));
        assert!(
            core.check_all_scripts().is_empty(),
            "starter scripts compile"
        );
        assert!(
            core.world
                .entities()
                .iter()
                .filter(|&&e| core.world.name(e).starts_with("Coin"))
                .count()
                == 6
        );
        // Refuses to overwrite and validates names.
        assert!(create_from_template(dir.path(), "Starter", 0).is_err());
        assert!(create_from_template(dir.path(), "   ", 0).is_err());
    }

    #[test]
    fn starter_game_runs_without_errors() {
        let dir = tempfile::tempdir().unwrap();
        let p = create_from_template(dir.path(), "Play Test", 1).unwrap();
        let mut core = EditorCore::open(&p, false).unwrap();
        core.set_audio_enabled(false);
        core.start_play().unwrap();
        core.step(30, 1.0 / 60.0).unwrap();
        let errors: Vec<String> = core
            .log
            .entries()
            .filter(|e| e.level == ember_runtime::LogLevel::Error)
            .map(|e| e.message.clone())
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    }
}
