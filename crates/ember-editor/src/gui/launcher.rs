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
use ember_runtime::core::project::PROJECT_FILE;
use ember_runtime::renderer::{GpuContext, WindowSurface, wgpu};
use ember_runtime::window::create_window_gpu;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use super::icons;
use super::state::Prefs;
use super::theme::{self, PALETTE};
use super::widgets;
use crate::templates::{ProjectTemplate, create_from_template, folder_name};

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
    template: ProjectTemplate,
    browse_dir: PathBuf,
    browse_entries: Vec<DirEntry>,
    browse_path_text: String,
    selected: Option<PathBuf>,
    /// The folder browser picks the new project's location (Browse… next
    /// to Location) instead of a project to open.
    picking_location: bool,
    error: Option<String>,
    /// Where changed preferences are saved (no path: kept in memory, as in
    /// tests).
    prefs_file: super::prefs_file::PrefsFile,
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
            template: ProjectTemplate::default(),
            browse_dir: start_dir.clone(),
            browse_entries: Vec::new(),
            browse_path_text: start_dir.display().to_string(),
            selected: None,
            picking_location: false,
            error: None,
            prefs_file: Default::default(),
            chosen: None,
        };
        l.browse(start_dir);
        l
    }

    /// Saves preference changes (a removed recent project) to `path`.
    pub fn with_prefs_path(mut self, path: Option<PathBuf>) -> Self {
        self.prefs_file = super::prefs_file::PrefsFile::new(path, &self.prefs);
        self
    }

    /// The launcher's preferences (the recent list as edited).
    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    /// Saves the recent list, merged into the file as it is on disk now
    /// (see [`super::prefs_file`]): the launcher changes only that list, and
    /// an editor that is running may have saved other changes meanwhile.
    fn save_prefs(&mut self) {
        if let Err(e) = self.prefs_file.save(&mut self.prefs) {
            self.error = Some(format!("Cannot save the recent list: {e}"));
        } else if self.prefs.save_blocked {
            self.error =
                Some("Cannot save the recent list: the preferences file could not be read".into());
        }
    }

    /// Applies a recent-list row action.
    fn recent_action(&mut self, action: super::recent_projects::RowAction) {
        use super::recent_projects::{RowAction, remove};
        match action {
            RowAction::Open(p) => self.chosen = Some(p),
            RowAction::Remove(p) => {
                if remove(&mut self.prefs, &p) {
                    self.error = None;
                    self.save_prefs();
                }
            }
            RowAction::OpenMissing(p) => {
                self.error = Some(format!(
                    "{} no longer contains an Ember project (moved or deleted). \
                     Use × or right-click to remove it from the list.",
                    p.display()
                ));
            }
        }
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
        let recent = super::recent_projects::entries(&self.prefs);
        if recent.is_empty() {
            widgets::hint(
                u,
                "No recent projects yet. Create one, or open an existing project folder.",
            );
        }
        let missing = recent.iter().filter(|e| !e.exists).count();
        let mut action = None;
        egui::ScrollArea::vertical().max_height(320.0).show(u, |u| {
            u.spacing_mut().item_spacing.y = 2.0;
            for entry in &recent {
                if let Some(a) = super::recent_projects::row(u, entry) {
                    action = Some(a);
                }
            }
        });
        if missing > 0
            && u.button(format!(
                "{}  Remove missing projects ({missing})",
                icons::TRASH
            ))
            .on_hover_text("Take every project whose folder is gone off the list")
            .clicked()
        {
            super::recent_projects::remove_missing(&mut self.prefs);
            self.error = None;
            self.save_prefs();
        }
        if let Some(a) = action {
            self.recent_action(a);
        }
    }

    fn new_page(&mut self, u: &mut Ui) {
        u.label(RichText::new("New project").heading());
        u.add_space(8.0);
        widgets::row(u, "Name", |u| {
            u.add(egui::TextEdit::singleline(&mut self.new_name).desired_width(f32::INFINITY));
        });
        let mut browse = false;
        widgets::row(u, "Location", |u| {
            browse = u
                .button(format!("{}  Browse…", icons::FOLDER_OPEN))
                .on_hover_text("Choose the folder the project goes in")
                .clicked();
            u.add(egui::TextEdit::singleline(&mut self.new_location).desired_width(f32::INFINITY));
        });
        if browse {
            self.browse_for_location();
        }
        let folder = PathBuf::from(self.new_location.trim()).join(folder_name(&self.new_name));
        widgets::row(u, "Folder", |u| {
            u.label(
                RichText::new(folder.display().to_string())
                    .small()
                    .color(PALETTE.text_dim),
            );
        });
        u.add_space(6.0);
        u.label(RichText::new("Template").color(PALETTE.text_dim));
        for t in ProjectTemplate::ALL {
            u.radio_value(&mut self.template, t, RichText::new(t.label()).strong());
            u.horizontal(|u| {
                u.add_space(24.0);
                u.add(
                    egui::Label::new(
                        RichText::new(t.description())
                            .small()
                            .color(PALETTE.text_faint),
                    )
                    .wrap(),
                );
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
                    Err(e) => self.error = Some(e.to_string()),
                }
            }
        });
    }

    /// Opens the folder browser to pick the new project's location,
    /// starting at the location typed so far (or its nearest existing
    /// parent).
    fn browse_for_location(&mut self) {
        let typed = PathBuf::from(self.new_location.trim());
        let start = typed
            .ancestors()
            .find(|p| p.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.browse_dir.clone());
        self.browse(start);
        self.picking_location = true;
        self.page = Page::Open;
        self.error = None;
    }

    /// Takes the browsed (or selected) folder as the new project's
    /// location and goes back to the New project page.
    fn use_location(&mut self, dir: PathBuf) {
        self.new_location = dir.display().to_string();
        self.picking_location = false;
        self.page = Page::New;
    }

    fn open_page(&mut self, u: &mut Ui) {
        if self.picking_location {
            u.label(RichText::new("Choose a location").heading());
            widgets::hint(
                u,
                "The new project gets its own folder inside the folder you choose.",
            );
        } else {
            u.label(RichText::new("Open project").heading());
            widgets::hint(
                u,
                "Choose a folder that contains an ember.project.ron file (marked with an icon).",
            );
        }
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
            if is_project(&p) && !self.picking_location {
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
        if self.picking_location {
            u.horizontal(|u| {
                if u.button("Back").clicked() {
                    self.picking_location = false;
                    self.page = Page::New;
                }
                if widgets::primary_button(u, "Use this folder")
                    .on_hover_text(target.display().to_string())
                    .clicked()
                {
                    self.use_location(target.clone());
                }
            });
            return;
        }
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
    let (prefs, file) = super::prefs_file::PrefsFile::load(super::prefs_path());
    let mut launcher = Launcher::new(prefs, start_dir);
    launcher.prefs_file = file;
    let mut app = LauncherApp {
        egui_ctx,
        gpu: None,
        launcher,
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
    use crate::core::EditorCore;
    use ember_runtime::core::project::create_project;

    #[test]
    fn removing_a_recent_project_writes_only_the_recent_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("editor_prefs.json");
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let launcher_prefs = Prefs {
            recent_projects: vec![a.clone(), b.clone()],
            ..Prefs::default()
        };
        let mut l = Launcher::new(launcher_prefs, dir.path().to_path_buf())
            .with_prefs_path(Some(path.clone()));
        // A running editor saved other changes after the launcher started.
        let editor = Prefs {
            ui_scale: 1.75,
            recent_projects: vec![a.clone(), b.clone()],
            ..Prefs::default()
        };
        super::super::store_prefs(&path, &editor).unwrap();
        l.recent_action(super::super::recent_projects::RowAction::Remove(a.clone()));
        let saved = super::super::load_prefs(Some(&path));
        assert_eq!(saved.recent_projects, vec![b]);
        assert_eq!(saved.ui_scale, 1.75, "the editor's change survived");
    }

    #[test]
    fn browse_picks_the_new_projects_location() {
        let dir = tempfile::tempdir().unwrap();
        let games = dir.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let mut l = Launcher::new(Prefs::default(), dir.path().to_path_buf());
        l.page = Page::New;
        // A location that does not exist yet starts the browser at its
        // nearest existing parent.
        l.new_location = games.join("not/yet").display().to_string();
        l.browse_for_location();
        assert_eq!(l.page, Page::Open);
        assert_eq!(l.browse_dir, games);
        l.use_location(games.clone());
        assert_eq!(l.page, Page::New);
        assert_eq!(PathBuf::from(&l.new_location), games);
        assert!(!l.picking_location);
    }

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
    fn starter_game_runs_without_errors() {
        let dir = tempfile::tempdir().unwrap();
        let p = create_from_template(dir.path(), "Play Test", ProjectTemplate::Starter).unwrap();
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
