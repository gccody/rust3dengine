//! The windowed editor: winit event loop, egui integration and viewport
//! rendering. All editor logic lives in [`EditorCore`]; this module draws it,
//! turns input into core operations and persists the user's layout and
//! preferences.

#[cfg(test)]
mod anim_graph_tests;
pub mod anim_graph_ui;
pub mod anim_graph_view;
pub mod anim_preview_ui;
pub mod asset_tools;
pub mod assets;
pub mod blockout_handles;
pub mod blockout_ui;
pub mod brush_tools;
pub mod code_input;
pub mod code_nav;
#[cfg(test)]
mod code_nav_tests;
pub mod color_field;
pub mod color_wheels;
pub mod commands;
pub mod completion;
pub mod connections_panel;
pub mod console;
pub mod curve_graph;
pub mod data_asset_ui;
pub mod data_safety;
pub mod debugger;
pub mod dialogs;
pub mod doc_images;
pub mod doc_viewer;
pub mod dock_fit;
pub mod draw_tool;
pub mod error_banner;
pub mod export_dialog;
pub mod external_editor;
pub mod field_docs;
pub mod field_hints;
pub mod find;
pub mod float_windows;
pub mod focus;
pub mod gradient_editor;
pub mod grading_ui;
pub mod graph_place;
pub mod handover_click;
#[cfg(test)]
mod harness;
pub mod hierarchy;
pub mod history_panel;
pub mod icons;
pub mod import_animations;
pub mod import_dialog;
pub mod input_actions_ui;
pub mod input_guard;
#[cfg(test)]
mod input_tests;
pub mod inspector;
pub mod inspector_decal;
pub mod inspector_drivers;
pub mod inspector_drop;
pub mod inspector_effect;
pub mod inspector_ik;
pub mod inspector_lights;
pub mod inspector_mesh_collider;
pub mod inspector_particles;
pub mod inspector_parts;
pub mod inspector_paths;
pub mod inspector_render;
pub mod inspector_script;
#[cfg(test)]
mod inspector_tests;
pub mod inspector_vfx;
pub mod jump_gizmos;
pub mod keymap;
pub mod keymap_ui;
#[cfg(test)]
mod laptop_tests;
pub mod launcher;
pub mod layout;
pub mod layouts;
pub mod level_tools;
pub mod library;
pub mod light_units;
pub mod lighting_ui;
pub mod lightmap_ui;
pub mod line_edits;
#[cfg(test)]
mod lookdev_tests;
pub mod lut_files;
#[cfg(test)]
mod material_graph_tests;
pub mod material_graph_ui;
pub mod material_graph_view;
pub mod material_params;
pub mod material_ui;
#[cfg(test)]
mod mesh_edit_tests;
pub mod mesh_edit_ui;
pub mod mini_inspector;
pub mod mixed;
pub mod modal_transform;
pub mod native_dialog;
pub mod nav_tools;
pub mod net_play_ui;
pub mod number_edit;
pub mod paint_tool;
pub mod palette;
#[cfg(test)]
mod particle_input_tests;
pub mod particle_stack_ui;
pub mod place_palette;
pub mod play_follow;
pub mod plugins_ui;
pub mod prefab_ui;
pub mod prefs_file;
pub mod previews;
pub mod probe_view;
pub mod profiler_panel;
pub mod project_settings_ui;
pub mod prop_rows;
pub mod quad_view;
#[cfg(test)]
mod quad_view_tests;
pub mod recent_projects;
pub mod reflect;
pub mod render_tools;
pub mod replace_files;
pub mod retarget_ui;
pub mod saves_panel;
pub mod scatter_tool;
pub mod scene_settings;
pub mod script_diagnostics;
pub mod script_editor;
#[cfg(test)]
mod script_typing_tests;
pub mod search_panel;
pub mod sequence_render;
#[cfg(test)]
mod sequence_tests;
pub mod sequence_ui;
pub mod sequence_view;
pub mod settings_search;
pub mod shader_ui;
pub mod simple_mode;
pub mod sound_status;
pub mod spline_edit;
#[cfg(test)]
mod spline_tests;
pub mod stable_ids;
pub mod state;
pub mod steam_settings_ui;
pub mod test_panel;
pub mod texture_ui;
pub mod theme;
pub mod tour;
pub mod trigger_note;
#[cfg(test)]
mod tutorial_tests;
pub mod ui_preview;
pub mod ui_tools;
pub mod view_menu;
pub mod view_tools;
pub mod viewport;
pub use crate::core::watcher;
#[cfg(test)]
mod script_list_tests;
pub mod widgets;
pub mod wm_drag;
#[cfg(test)]
mod workflow_tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::display::{display_configured, no_display_message};
use ember_runtime::render::{SceneRenderer, game_camera, ray_obb};
use ember_runtime::renderer::{GpuContext, WindowSurface, wgpu};
use ember_runtime::window::create_window_gpu;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use crate::camera::screen_ray;
use crate::core::EditorCore;
use crate::host::{capture_view_with, capture_with, pump_requests, remove_session, start_server};
use crate::rpc::RpcServer;
use crate::rpc::methods::{CameraChoice, FrameCapture};
use state::{Action, Dialog, PendingAction, Prefs, ProjectSession, UiState};

const VIEWPORT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

struct ViewportTarget {
    view: wgpu::TextureView,
    id: egui::TextureId,
    size: (u32, u32),
}

/// Takes the scene renderer once its worker finished (see [`start_scene_renderer`]); a
/// worker that failed is reported and the renderer is built in place instead.
fn poll_scene_start(gpu: &mut Gpu, core: &mut EditorCore) {
    if !gpu
        .scene_start
        .as_ref()
        .is_some_and(|s| s.thread.is_finished())
    {
        return;
    }
    let Some(start) = gpu.scene_start.take() else {
        return;
    };
    let built = match start.thread.join() {
        Ok(r) => r,
        Err(_) => Err("the renderer's start-up thread stopped".into()),
    };
    gpu.scene = match built {
        Ok(scene) => Some(scene),
        Err(e) => {
            core.log
                .warn("viewport", format!("{e}; starting the renderer again"));
            match SceneRenderer::new(&gpu.ctx, VIEWPORT_FORMAT) {
                Ok(scene) => Some(scene),
                Err(e) => {
                    core.log
                        .error("viewport", format!("the scene renderer cannot start: {e}"));
                    None
                }
            }
        }
    };
}

/// A scene renderer starting on a worker thread (see [`Gpu::scene_start`]).
struct SceneStart {
    thread: std::thread::JoinHandle<Result<SceneRenderer, String>>,
}

/// Starts building the scene renderer on a worker thread: created, its common pipelines
/// compiled and one frame drawn offscreen ([`SceneRenderer::warm_up`]) for `settings`,
/// then `wake` repaints the window to pick it up. `None` when the thread cannot start
/// (the caller builds it in place).
fn start_scene_renderer(
    ctx: &GpuContext,
    settings: &ember_runtime::core::scene::SceneSettings,
    wake: egui::Context,
) -> Option<SceneStart> {
    let ctx = ctx.clone();
    let settings = settings.clone();
    std::thread::Builder::new()
        .name("renderer-start".into())
        .spawn(move || {
            let mut scene = SceneRenderer::new(&ctx, VIEWPORT_FORMAT).map_err(|e| e.to_string())?;
            scene.warm_up(&ctx, &settings);
            wake.request_repaint();
            Ok(scene)
        })
        .map_err(|e| log::warn!("the scene renderer starts on the UI thread: {e}"))
        .ok()
        .map(|thread| SceneStart { thread })
}

struct Gpu {
    window: Arc<Window>,
    ctx: GpuContext,
    surface: WindowSurface,
    egui_renderer: egui_wgpu::Renderer,
    egui_state: egui_winit::State,
    /// The scene view's renderer, `None` while [`SceneStart`] builds it.
    scene: Option<SceneRenderer>,
    /// The scene renderer being built and warmed up on a worker thread at start-up, so
    /// the window and panels show at once and the viewport says the renderer is starting
    /// instead of staying black while its shaders compile.
    scene_start: Option<SceneStart>,
    viewport: Option<ViewportTarget>,
    /// Offscreen renderer of material and model previews (created on first use, see
    /// `previews`).
    previews: Option<SceneRenderer>,
    /// Offscreen renderer of HDRI previews: its own, so material and model previews (which
    /// use the procedural sky) never make it filter an HDRI's lighting again.
    hdri_previews: Option<SceneRenderer>,
    /// Renderer of the quad layout's inactive panes (created on first use):
    /// its own, so their eye adaptation and screen-space history never mix
    /// with the active view's (see `quad_view`).
    pane_scene: Option<SceneRenderer>,
    /// The inactive panes' images, by pane.
    pane_targets: [Option<ViewportTarget>; crate::core::view_panes::PANES],
    /// Renderers of the preview pictures (by [`PreviewSlot`]; created on first use): their
    /// own, so the previews' models and eye adaptation never touch the scene view's.
    preview_scenes: [Option<SceneRenderer>; 2],
    /// The preview pictures (by [`PreviewSlot`]).
    preview_targets: [Option<ViewportTarget>; 2],
}

/// A preview picture drawn by the app for a panel or window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewSlot {
    /// The animation graph panel's preview (`anim_preview_ui`).
    AnimGraph = 0,
    /// The Retarget Animations window (`retarget_ui`).
    Retarget = 1,
}

struct GuiCapture<'a> {
    ctx: &'a GpuContext,
    scene: &'a mut SceneRenderer,
    previews: &'a mut Option<SceneRenderer>,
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

    fn capture_view(
        &mut self,
        core: &EditorCore,
        width: u32,
        height: u32,
        camera: CameraChoice,
        view: ember_runtime::renderer::DebugView,
    ) -> Result<Vec<u8>, String> {
        capture_view_with(self.ctx, self.scene, core, width, height, camera, view)
    }

    fn preview(
        &mut self,
        core: &EditorCore,
        job: &crate::asset_preview::PreviewJob,
    ) -> Result<Vec<u8>, String> {
        crate::host::preview_with(self.ctx, self.previews, core, job)
    }

    fn exposure_reading(
        &mut self,
        core: &EditorCore,
        camera: CameraChoice,
    ) -> Result<ember_runtime::render::ExposureReading, String> {
        crate::host::exposure_reading_with(self.ctx, self.scene, core, camera)
    }

    fn frame_stats(&mut self, draws: bool) -> Option<ember_runtime::renderer::FrameStats> {
        if draws {
            self.scene.request_draw_timing();
        } else {
            self.scene.request_gpu_timing();
        }
        Some(self.scene.frame_stats())
    }
}

struct App {
    core: EditorCore,
    server: RpcServer,
    egui_ctx: egui::Context,
    gpu: Option<Gpu>,
    ui: UiState,
    thumbs: assets::Thumbnails,
    last_frame: Instant,
    last_reload_check: Instant,
    last_disk_check: Instant,
    last_session_save: Instant,
    /// The session text written last (unchanged sessions are not rewritten).
    last_session_text: String,
    /// Last periodic preferences save.
    last_prefs_save: Instant,
    /// Last copy of unsaved work to the recovery folder.
    last_autosave: Instant,
    /// The window title last set (setting it every frame costs a window
    /// manager round trip per frame on X11).
    last_title: String,
    error: Option<String>,
    /// The window cursor is grabbed for a game's mouse-look.
    cursor_grabbed: bool,
    /// Quitting was confirmed (or nothing needed saving).
    quit_confirmed: bool,
    /// The editor window has keyboard focus.
    focused: bool,
    /// Gamepads for play mode (opened on first play).
    gamepads: Option<ember_runtime::gamepad::GamepadBackend>,
    /// Files dropped onto the window since the last frame (see `import_dialog`).
    dropped: Vec<PathBuf>,
}

/// What a click in the scene view on the object `id` selects. By default
/// the model, prefab instance or group it is part of first, then the part
/// (the rule box selection uses too,
/// see [`crate::core::viewport::pick_target`]); with the "click selects
/// objects directly" preference (`direct`, as in Godot) the object itself.
pub fn click_target(
    world: &ember_runtime::core::World,
    id: EntityId,
    selected: &[EntityId],
    direct: bool,
) -> EntityId {
    if direct {
        id
    } else {
        crate::core::viewport::pick_target(world, id, selected)
    }
}

/// The status bar's note after a click selected the whole `picked` object
/// instead of the part under the cursor: what a second click selects
/// (`next`), named as a part of it ("Selected Wall (the whole object) —
/// click again to select the part Deck inside Wall").
pub fn part_click_hint(
    world: &ember_runtime::core::World,
    picked: EntityId,
    next: EntityId,
) -> String {
    let whole = inspector::entity_label(world, picked);
    if next == picked {
        return format!("Selected {whole}");
    }
    format!(
        "Selected {whole} (the whole object) — click again to select the part {} inside {whole}",
        inspector::entity_label(world, next)
    )
}

/// Selects what a viewport click hit and reveals it in the hierarchy: the
/// part of [`Action::Pick`] after the GPU ray test (`hit`, the nearest
/// object under the cursor). The model or group root is preferred over one
/// of its parts unless the root is already selected ([`click_target`]),
/// and the status bar says how to reach the part; with no object hit,
/// `fallback` (a game-UI element) is selected; `add` toggles.
pub(crate) fn apply_pick(
    core: &mut EditorCore,
    ui: &mut UiState,
    hit: Option<EntityId>,
    add: bool,
    fallback: Option<EntityId>,
) {
    let part = hit;
    let only = core.local_view_entities();
    let hit = hit
        .map(|id| {
            let target = click_target(
                core.active_world(),
                id,
                core.selection.ids(),
                ui.prefs.direct_pick,
            );
            // Never a group above what a local view shows.
            crate::core::viewport::pick_in_view(core.active_world(), id, target, only.as_ref())
        })
        .or(fallback);
    if let (Some(part), Some(picked)) = (part, hit)
        && part != picked
        && !add
    {
        let world = core.active_world();
        // What the next click on the same spot selects (one level down,
        // which may be a group inside the object rather than the mesh).
        let next = click_target(world, part, &[picked], ui.prefs.direct_pick);
        ui.status(part_click_hint(world, picked, next));
    }
    if hit.is_some() {
        ui.entity_clicked();
    }
    match (hit, add) {
        (Some(id), true) => core.selection.toggle(id),
        (Some(id), false) => core.selection.set(Some(id)),
        (None, false) => core.selection.clear(),
        (None, true) => {}
    }
    if let Some(id) = hit {
        hierarchy::reveal(core.active_world(), ui, id);
    }
}

// ---------------------------------------------------------------- persistence

/// Per-user configuration directory for the editor.
pub fn config_dir() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(windows) {
        env("APPDATA").map(|p| p.join("Ember"))
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|p| p.join("Library/Application Support/Ember"))
    } else {
        env("XDG_CONFIG_HOME")
            .or_else(|| env("HOME").map(|h| h.join(".config")))
            .map(|p| p.join("ember"))
    }
}

/// The editor preferences file (`None` without a config directory).
pub fn prefs_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("editor_prefs.json"))
}

/// Largest preferences file read.
pub(crate) const MAX_PREFS_BYTES: usize = 1024 * 1024;

/// Do two JSON values say the same thing? Numbers compare by value at the
/// precision preferences keep (`f32`): a hand-written `2` and the saved
/// `2.0` are equal, and so are `0.1` and its `f32` round trip.
pub(crate) fn same_json(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x.as_f64().map(|v| v as f32) == y.as_f64().map(|v| v as f32)
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same_json(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| same_json(v, w)))
        }
        _ => a == b,
    }
}

/// Reads preferences leniently, setting by setting: a value this version
/// cannot read falls back to its default and every other setting is kept
/// (one bad keymap entry must not reset the recent projects and the UI
/// scale). Returns the preferences and what could not be kept as written
/// (unreadable or unknown settings, values replaced or clamped): saving
/// would lose those, so the caller backs the file up first.
pub fn parse_prefs(text: &str) -> (Prefs, Vec<String>) {
    use serde_json::Value;
    let file = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => m,
        Ok(_) => {
            return (
                Prefs::default(),
                vec!["the file is not a JSON object".into()],
            );
        }
        Err(e) => {
            return (
                Prefs::default(),
                vec![format!("the file is not valid JSON ({e})")],
            );
        }
    };
    let mut problems = Vec::new();
    let mut merged = match serde_json::to_value(Prefs::default()) {
        Ok(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    for (key, value) in &file {
        if !merged.contains_key(key) {
            problems.push(format!("unknown setting `{key}`"));
            continue;
        }
        let mut trial = merged.clone();
        trial.insert(key.clone(), value.clone());
        match serde_json::from_value::<Prefs>(Value::Object(trial.clone())) {
            Ok(_) => merged = trial,
            Err(e) => problems.push(format!("`{key}` is unreadable ({e})")),
        }
    }
    let mut prefs: Prefs = serde_json::from_value(Value::Object(merged)).unwrap_or_default();
    prefs.sanitize();
    // Values the lenient readers or the sanitizer replaced (an unknown
    // keymap preset, a clamped scale) would also be lost on save.
    if let Ok(Value::Object(now)) = serde_json::to_value(&prefs) {
        for (key, value) in &file {
            let reported = problems.iter().any(|p| p.contains(&format!("`{key}`")));
            if !reported && now.get(key).is_some_and(|v| !same_json(v, value)) {
                problems.push(format!(
                    "`{key}` was replaced by a value this version accepts"
                ));
            }
        }
    }
    (prefs, problems)
}

/// Where a preferences file that could not be read as written is kept.
pub fn prefs_backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    path.with_file_name(name)
}

/// Loads preferences (defaults when the file is missing). A file that
/// cannot be read as written is copied to [`prefs_backup_path`] first, so
/// the next save never destroys settings this version did not understand;
/// when even that fails, the preferences are marked unsaveable.
pub fn load_prefs(path: Option<&Path>) -> Prefs {
    let Some(path) = path else {
        return Prefs::default();
    };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Prefs::default(),
        Err(e) => {
            log::warn!(
                "cannot read editor preferences {}: {e}; they will not be saved this session",
                path.display()
            );
            return Prefs {
                save_blocked: true,
                ..Prefs::default()
            };
        }
    };
    let (mut prefs, problems) = if bytes.len() > MAX_PREFS_BYTES {
        (Prefs::default(), vec!["the file is too large".to_string()])
    } else {
        match std::str::from_utf8(&bytes) {
            Ok(text) => parse_prefs(text),
            Err(_) => (Prefs::default(), vec!["the file is not UTF-8 text".into()]),
        }
    };
    if !problems.is_empty() {
        let backup = prefs_backup_path(path);
        match write_atomic(&backup, &bytes) {
            Ok(()) => log::warn!(
                "editor preferences {}: {}. The original file was kept as {}.",
                path.display(),
                problems.join("; "),
                backup.display()
            ),
            Err(e) => {
                log::warn!(
                    "editor preferences {}: {}. Cannot keep a copy ({e}), so they will not be saved this session.",
                    path.display(),
                    problems.join("; ")
                );
                prefs.save_blocked = true;
            }
        }
    }
    prefs
}

/// Writes a file atomically ([`ember_runtime::core::fsutil::atomic_write`]:
/// temp file, fsync, rename) after creating its folder, so a crash never
/// leaves a truncated settings file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    ember_runtime::core::fsutil::atomic_write(path, bytes)
}

/// Saves this editor's preference changes, merged into the file as it is
/// on disk now (see [`prefs_file`]).
fn save_prefs(ui: &mut UiState) {
    if let Err(e) = ui.prefs_file.save(&mut ui.prefs) {
        let path = ui.prefs_file.path().map(|p| p.display().to_string());
        log::warn!(
            "cannot save editor preferences to {}: {e}",
            path.unwrap_or_default()
        );
    }
}

/// Writes preferences to `path` atomically.
pub fn store_prefs(path: &Path, prefs: &Prefs) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(prefs).map_err(std::io::Error::other)?;
    write_atomic(path, text.as_bytes())
}

fn session_path(project: &Path) -> PathBuf {
    project.join(".ember").join("editor_ui.ron")
}

/// Loads the per-project session (layout, camera, view options).
pub fn load_session(project: &Path) -> ProjectSession {
    std::fs::read_to_string(session_path(project))
        .ok()
        .filter(|t| t.len() < 8 * 1024 * 1024)
        .and_then(|t| ron::from_str(&t).ok())
        .unwrap_or_default()
}

/// The session as saved text (see [`save_session`]).
fn session_text(core: &EditorCore, ui: &UiState) -> Option<String> {
    let s = ProjectSession {
        // While the scene view is maximized, remember the full layout.
        layout: Some(ui.maximized.clone().unwrap_or_else(|| ui.dock.clone())),
        // Outside a local view: it is not part of the session.
        camera: Some(core.camera_outside_local_view().to_array()),
        camera_ortho: core.camera_outside_local_view().ortho,
        view: ui.view,
        asset_dir: ui.assets.dir.clone(),
        docs_page: ui.doc_viewer.as_ref().map(|v| v.page.clone()),
        panes: core.pane_session(),
        game_resolution: core.game_resolution,
    };
    ron::to_string(&s).ok()
}

/// Saves the per-project session (layout, camera, view options) unless
/// it equals `last` (the text saved last). Returns the text saved.
fn save_session_if_changed(core: &EditorCore, ui: &UiState, last: &str) -> Option<String> {
    let text = session_text(core, ui)?;
    if text == last {
        return None;
    }
    if let Err(e) = write_atomic(&session_path(&core.project_dir), text.as_bytes()) {
        log::warn!("cannot save the editor layout: {e}");
        return None;
    }
    Some(text)
}

fn save_session(core: &EditorCore, ui: &UiState) {
    let _ = save_session_if_changed(core, ui, "");
}

// ---------------------------------------------------------------- GPU helpers

fn create_viewport(gpu: &mut Gpu, size: (u32, u32)) {
    let old = gpu.viewport.take();
    gpu.viewport = Some(new_view_target(gpu, size, old));
}

/// A render target shown by egui of `size` pixels, reusing the egui
/// texture id of `old`.
fn new_view_target(gpu: &mut Gpu, size: (u32, u32), old: Option<ViewportTarget>) -> ViewportTarget {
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
    let id = match &old {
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
    ViewportTarget { view, id, size }
}

/// The quad layout's inactive panes, each through its own camera, into
/// their own targets (shown by `quad_view` on the next frame). Lines and
/// selection outlines are drawn like in the active view; the game's HUD
/// and UI preview only in the active one.
fn render_panes(gpu: &mut Gpu, core: &mut EditorCore, ui: &mut UiState) {
    if !ui.quad.shown {
        // Back to one view: the panes' memory goes, the renderer stays.
        for t in gpu.pane_targets.iter_mut() {
            if let Some(t) = t.take() {
                gpu.egui_renderer.free_texture(&t.id);
            }
        }
        ui.quad.textures = Default::default();
        return;
    }
    if gpu.pane_scene.is_none() {
        match SceneRenderer::new(&gpu.ctx, VIEWPORT_FORMAT) {
            Ok(r) => gpu.pane_scene = Some(r),
            Err(e) => {
                core.log.error("viewport", format!("quad view: {e}"));
                return;
            }
        }
    }
    let mut errors = Vec::new();
    render_pane_images(gpu, core, ui, &mut errors);
    for e in errors {
        core.log.error("assets", e);
    }
}

/// [`render_panes`] once the renderer exists; asset errors go to `errors`.
fn render_pane_images(
    gpu: &mut Gpu,
    core: &EditorCore,
    ui: &mut UiState,
    errors: &mut Vec<String>,
) {
    let active = core.view_panes().active();
    let (world, settings, lines) = match &core.play {
        Some(p) => (
            &p.sim.state.world,
            &p.sim.state.settings,
            p.sim.debug_lines(),
        ),
        None => (&core.world, &core.settings, &[][..]),
    };
    let view = ember_runtime::renderer::DebugView::ALL
        .get(usize::from(ui.view.debug_view))
        .copied()
        .unwrap_or_default();
    // The panes show the scene as the main view does (see `core::show_flags`).
    let flags = core.show_flags();
    let view_settings = flags.apply_settings(settings);
    let isolation = core.local_view_entities();
    for pane in 0..crate::core::view_panes::PANES {
        let Some(cam) = core.pane_camera(pane).filter(|_| pane != active) else {
            continue;
        };
        let size = ui.quad.pixels[pane];
        if gpu.pane_targets[pane]
            .as_ref()
            .is_none_or(|t| t.size != size)
        {
            let old = gpu.pane_targets[pane].take();
            gpu.pane_targets[pane] = Some(new_view_target(gpu, size, old));
        }
        let Some(main_scene) = gpu.scene.as_mut() else {
            return;
        };
        let overlay = {
            let scene = std::cell::RefCell::new(main_scene);
            let ctx = &gpu.ctx;
            let bounds = |id: EntityId| {
                scene
                    .borrow_mut()
                    .local_bounds(ctx, core.assets.as_ref(), core.active_world(), id)
                    .map(|b| (b.min, b.max))
            };
            viewport::overlay_lines_from(core, ui, &cam, &bounds)
        };
        let (Some(scene), Some(target)) =
            (gpu.pane_scene.as_mut(), gpu.pane_targets[pane].as_ref())
        else {
            continue;
        };
        scene.set_debug_view(view);
        scene.set_baked_gi(flags.baked_gi);
        scene.set_lod_overrides(core.lod_previews());
        scene.set_isolation(isolation.as_ref());
        scene.sync_probe_bakes(core.probe_bake_generation());
        scene.set_background_loading(Some(
            core.assets.clone() as Arc<dyn ember_runtime::core::assets::AssetSource>
        ));
        scene.render(
            &gpu.ctx,
            world,
            &view_settings,
            core.assets.as_ref(),
            flags.apply_camera(cam.desc(), world, settings),
            lines,
            &overlay,
            &[],
            &target.view,
            size.0,
            size.1,
        );
        errors.extend(scene.take_errors());
        ui.quad.textures[pane] = Some(target.id);
    }
}

/// The preview pictures panels and windows asked for this frame (the animation graph
/// panel's, see `anim_preview_ui`; the Retarget Animations window's, see `retarget_ui`);
/// a picture's memory goes when nothing shows it.
fn render_previews(gpu: &mut Gpu, core: &mut EditorCore, ui: &mut UiState) {
    render_preview(gpu, core, ui, PreviewSlot::AnimGraph);
    render_preview(gpu, core, ui, PreviewSlot::Retarget);
}

/// Draws one preview picture (see [`render_previews`]).
fn render_preview(gpu: &mut Gpu, core: &mut EditorCore, ui: &mut UiState, slot: PreviewSlot) {
    let i = slot as usize;
    let frame = match slot {
        PreviewSlot::AnimGraph => &mut ui.anim_preview,
        PreviewSlot::Retarget => &mut ui.retarget_preview,
    };
    let Some(req) = frame.request.take() else {
        if let Some(t) = gpu.preview_targets[i].take() {
            gpu.egui_renderer.free_texture(&t.id);
        }
        gpu.preview_scenes[i] = None;
        frame.texture = None;
        return;
    };
    if gpu.preview_scenes[i].is_none() {
        match SceneRenderer::new(&gpu.ctx, VIEWPORT_FORMAT) {
            Ok(r) => gpu.preview_scenes[i] = Some(r),
            Err(e) => {
                core.log
                    .error("animation", format!("animation preview: {e}"));
                return;
            }
        }
    }
    if gpu.preview_targets[i]
        .as_ref()
        .is_none_or(|t| t.size != req.size)
    {
        let old = gpu.preview_targets[i].take();
        gpu.preview_targets[i] = Some(new_view_target(gpu, req.size, old));
    }
    let color = anim_preview_ui::SKELETON_COLOR;
    let (world, settings, lines) = match slot {
        PreviewSlot::AnimGraph => {
            let Some(p) = core.anim_preview(&req.graph) else {
                return;
            };
            let lines = if req.skeleton {
                p.skeleton_lines(color)
            } else {
                Vec::new()
            };
            (p.world(), p.settings(), lines)
        }
        PreviewSlot::Retarget => {
            let Some(p) = core.retarget_preview() else {
                return;
            };
            let lines = p.skeleton_lines(color, req.skeleton);
            (p.world(), p.settings(), lines)
        }
    };
    use ember_runtime::renderer::DebugLine as RDebugLine;
    let overlay: Vec<RDebugLine> = lines
        .into_iter()
        .map(|l| RDebugLine {
            a: l.a,
            b: l.b,
            color: l.color,
            depth_test: false,
        })
        .collect();
    let (Some(scene), Some(target)) = (
        gpu.preview_scenes[i].as_mut(),
        gpu.preview_targets[i].as_ref(),
    ) else {
        return;
    };
    scene.render(
        &gpu.ctx,
        world,
        settings,
        core.assets.as_ref(),
        req.camera,
        &[],
        &overlay,
        &[],
        &target.view,
        req.size.0,
        req.size.1,
    );
    let errors = scene.take_errors();
    let frame = match slot {
        PreviewSlot::AnimGraph => &mut ui.anim_preview,
        PreviewSlot::Retarget => &mut ui.retarget_preview,
    };
    frame.texture = Some((req.graph, target.id));
    for e in errors {
        core.log.error("assets", e);
    }
}

/// Nearest mesh hit along a ray: (entity, distance).
fn pick_hit(gpu: &mut Gpu, core: &EditorCore, origin: Vec3, dir: Vec3) -> Option<(EntityId, f32)> {
    let world = core.active_world();
    let mut best: Option<(EntityId, f32)> = None;
    // A local view hides the rest of the scene from picking too.
    let only = core.local_view_entities();
    let mut ids: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|&id| {
            world
                .get::<ember_runtime::core::MeshRenderer>(id)
                .is_some_and(|m| m.visible)
                && !world.is_pick_locked(id)
                && only.as_ref().is_none_or(|o| o.contains(&id))
        })
        .collect();
    ids.sort_unstable();
    for id in ids {
        let Some(b) = gpu
            .scene
            .as_mut()?
            .local_bounds(&gpu.ctx, core.assets.as_ref(), world, id)
        else {
            continue;
        };
        let m = world.global_transform(id).matrix();
        if let Some(t) = ray_obb(origin, dir, m, b)
            && best.is_none_or(|(_, bt)| t < bt)
        {
            best = Some((id, t));
        }
    }
    best
}

impl App {
    /// A mouse button is held (a splitter or panel may be mid-drag).
    fn ctx_pointer_down(&self) -> bool {
        self.egui_ctx.input(|i| i.pointer.any_down())
    }

    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        // Fit the window on the screen (laptops, small monitors).
        let mut size: LogicalSize<f64> = LogicalSize::new(1600.0, 960.0);
        if let Some(m) = event_loop
            .primary_monitor()
            .or_else(|| event_loop.available_monitors().next())
        {
            let s = m.size().to_logical::<f64>(m.scale_factor());
            if s.width > 100.0 && s.height > 100.0 {
                size.width = size.width.min(s.width * 0.92);
                size.height = size.height.min(s.height * 0.88);
            }
        }
        let attrs = Window::default_attributes()
            .with_title(self.title())
            .with_inner_size(size)
            .with_maximized(true)
            .with_min_inner_size(LogicalSize::new(720.0, 480.0));
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
        // Some window managers ignore the maximized state of a window that
        // is not mapped yet: ask again now that it exists.
        if !window.is_maximized() {
            window.set_maximized(true);
        }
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
        // The scene renderer compiles its shaders on a worker thread while the window
        // shows the editor; in place only when no thread can start.
        let scene_start = start_scene_renderer(&ctx, &self.core.settings, self.egui_ctx.clone());
        let scene = match scene_start {
            Some(_) => None,
            None => Some(SceneRenderer::new(&ctx, VIEWPORT_FORMAT).map_err(|e| e.to_string())?),
        };
        // Crash reports name the GPU and driver.
        ember_runtime::crash::set_gpu(Some(ember_runtime::crash::GpuInfo::from_adapter(
            &ctx.adapter.get_info(),
        )));
        // The previews' worker filters skies on this device (never the UI thread).
        self.ui.previews.set_gpu(ctx.clone());
        // The viewport draws the world every frame: emitters may simulate on the GPU.
        self.core.set_gpu_particles(true);
        self.gpu = Some(Gpu {
            window,
            ctx,
            surface,
            egui_renderer,
            egui_state,
            scene,
            scene_start,
            previews: None,
            hdri_previews: None,
            viewport: None,
            pane_scene: None,
            pane_targets: Default::default(),
            preview_scenes: [None, None],
            preview_targets: [None, None],
        });
        Ok(())
    }

    fn title(&self) -> String {
        let dirty = if self.core.has_unsaved_changes()
            || !script_editor::dirty_scripts(&self.ui).is_empty()
        {
            "● "
        } else {
            ""
        };
        let what = match self.core.prefab_mode() {
            Some(prefab) => format!("Prefab {prefab}"),
            None => self.core.scene_name.clone(),
        };
        format!("{dirty}{what} — {} — Ember Editor", self.core.manifest.name)
    }

    fn selection_bounds(&mut self, id: EntityId) -> Option<(Vec3, Vec3)> {
        let gpu = self.gpu.as_mut()?;
        let world = viewport::shown_world(&self.core);
        gpu.scene
            .as_mut()?
            .local_bounds(&gpu.ctx, self.core.assets.as_ref(), world, id)
            .map(|b| (b.min, b.max))
    }

    /// World bounds of the whole selection from the renderer's mesh
    /// bounds: each selected subtree's meshes, or its origin when it has
    /// none (the same rule as [`EditorCore::world_bounds`], without
    /// touching vertices).
    fn selection_world_bounds(&mut self) -> Option<(Vec3, Vec3)> {
        let roots = self.core.selection.roots(viewport::shown_world(&self.core));
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for root in roots {
            let (a, b) = match self.subtree_bounds(root) {
                Some(b) => b,
                None => {
                    let p = viewport::shown_world(&self.core)
                        .global_transform(root)
                        .translation();
                    (p, p)
                }
            };
            lo = lo.min(a);
            hi = hi.max(b);
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// World-space bounds of an entity subtree (active meshes only).
    fn subtree_bounds(&mut self, root: EntityId) -> Option<(Vec3, Vec3)> {
        let ids: Vec<EntityId> = {
            let w = viewport::shown_world(&self.core);
            std::iter::once(root)
                .chain(w.descendants(root))
                .filter(|id| w.is_active(*id))
                .collect()
        };
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for id in ids {
            let Some((a, b)) = self.selection_bounds(id) else {
                continue;
            };
            let m = viewport::shown_world(&self.core)
                .global_transform(id)
                .matrix();
            for i in 0..8 {
                let c = Vec3::new(
                    if i & 1 == 0 { a.x } else { b.x },
                    if i & 2 == 0 { a.y } else { b.y },
                    if i & 4 == 0 { a.z } else { b.z },
                );
                let w = m.transform_point3(c);
                min = min.min(w);
                max = max.max(w);
            }
        }
        (min.is_finite() && max.is_finite()).then_some((min, max))
    }

    /// Lifts a freshly placed object so its bottom rests at height `y`.
    fn rest_on(&mut self, root: EntityId, y: f32) {
        let Some((min, _)) = self.subtree_bounds(root) else {
            return;
        };
        let lift = y - min.y;
        if lift.abs() < 1e-4 || !lift.is_finite() {
            return;
        }
        if let Some(mut t) = self
            .core
            .active_world()
            .get::<ember_runtime::core::Transform>(root)
            .map(|t| *t)
        {
            t.translation.y += lift;
            let world = self.core.active_world_mut();
            let _ = world.insert(root, t);
            world.update_global_transforms();
        }
    }

    /// Settles a just-dropped object on the surface it was dropped on:
    /// resting on it, and with Align to surface normal tilted with it
    /// ([`EditorCore::settle_dropped`]); level ground keeps the GPU-measured
    /// rest of [`Self::rest_on`].
    fn settle(&mut self, root: EntityId, point: Vec3, normal: Vec3) {
        let align = self.ui.prefs.surface_align && normal.angle_between(Vec3::Y) > 1e-3;
        if !align {
            self.rest_on(root, point.y);
        } else if let Err(e) = self.core.settle_dropped(root, point, normal, true) {
            log::warn!("could not align the dropped object: {e}");
            self.rest_on(root, point.y);
        }
    }

    fn handle_actions(&mut self) {
        for action in std::mem::take(&mut self.ui.actions) {
            match action {
                Action::Quit => {}
                Action::Pick { pos, add, fallback } => {
                    let Some(gpu) = &mut self.gpu else { continue };
                    let rect = self.ui.viewport_rect;
                    let size = Vec2::new(rect.width(), rect.height());
                    let cam = self.core.editor_camera.desc();
                    let (o, d) = screen_ray(&cam, pos, size);
                    let hit = pick_hit(gpu, &self.core, o, d).map(|(id, _)| id);
                    apply_pick(&mut self.core, &mut self.ui, hit, add, fallback);
                }
                Action::PickForMenu { pos } => {
                    let Some(gpu) = &mut self.gpu else { continue };
                    let rect = self.ui.viewport_rect;
                    let size = Vec2::new(rect.width(), rect.height());
                    let cam = self.core.editor_camera.desc();
                    let (o, d) = screen_ray(&cam, pos, size);
                    self.ui.view_tools.menu_hit = pick_hit(gpu, &self.core, o, d)
                        .map(|(id, _)| self.prefab_root_for_pick(id));
                }
                Action::FrameSelection => {
                    // The whole of each selected subtree (a model instance's root has no
                    // mesh of its own), the same bounds `camera.frame` uses over RPC; with
                    // nothing selected, the whole scene (like Maya's F or Blender's Home).
                    if self.core.selection.is_empty() {
                        if let Some((min, max)) = self.core.scene_bounds() {
                            let r = self.ui.viewport_rect;
                            let aspect = if r.height() > 1.0 {
                                r.width() / r.height()
                            } else {
                                16.0 / 9.0
                            };
                            self.core.editor_camera.frame_box(min, max, aspect);
                        }
                    } else if let Some((min, max)) = self.selection_world_bounds() {
                        let center = (min + max) * 0.5;
                        let radius = ((max - min).length() * 0.5).max(0.25);
                        self.core.editor_camera.frame(center, radius);
                    }
                }
                Action::ImportModel(path, at) => {
                    // The node layout only (no geometry processing): the viewport loads the
                    // model itself in the background. The plan applies the import settings
                    // that act on placement (colliders, older settings' root scale).
                    let plan = match self.core.model_import_plan(&path) {
                        Ok(plan) => plan,
                        Err(e) => {
                            self.ui.error(e.to_string());
                            continue;
                        }
                    };
                    let name = crate::core::unique_instance_name(
                        self.core.active_world(),
                        &commands::display_title(&path),
                    );
                    let (pos, normal) = at.unwrap_or_else(|| {
                        (
                            commands::spawn_point_snapped(&self.core, self.ui.prefs.snap_translate),
                            Vec3::Y,
                        )
                    });
                    // Into the active (or selected) folder, like Create.
                    let nest = self.core.placement_nest();
                    let r = self.core.edit(&format!("Import {name}"), |w, _| {
                        let (root, _) = plan.instantiate_nodes(
                            w,
                            Some(ember_runtime::core::Transform::from_translation(pos)),
                        );
                        if let Some(mut n) = w.get_mut::<ember_runtime::core::Name>(root) {
                            n.0.clone_from(&name);
                        }
                        crate::core::placement::apply_nest(w, root, nest)
                            .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))?;
                        Ok(root)
                    });
                    if let Some(root) = self.ui.report(r, |_| format!("Placed {path}")) {
                        // Merge the lift into the placement's undo step.
                        self.settle(root, pos, normal);
                        self.core.selection.set(Some(root));
                        hierarchy::reveal(self.core.active_world(), &mut self.ui, root);
                    }
                }
                Action::DropAsset { path, pos, whole } => {
                    let Some(gpu) = &mut self.gpu else { continue };
                    let rect = self.ui.viewport_rect;
                    let size = Vec2::new(rect.width(), rect.height());
                    let cam = self.core.editor_camera.desc();
                    let (o, d) = screen_ray(&cam, pos, size);
                    let hit = pick_hit(gpu, &self.core, o, d);
                    let ground = if d.y < -1e-4 {
                        Some(o + d * (-o.y / d.y))
                    } else {
                        None
                    };
                    let point = match (hit, ground) {
                        (Some((_, t)), _) => o + d * t,
                        (None, Some(g)) if (g - o).length() < 500.0 => g,
                        _ => o + d * 10.0,
                    };
                    // The surface's normal (the exact cast near the picked point;
                    // the ground and open space face up).
                    let normal = hit
                        .and_then(|_| self.core.raycast_surface(o, d, &[], false))
                        .filter(|h| h.point.distance(point) < 0.05 * (1.0 + point.distance(o)))
                        .map_or(Vec3::Y, |h| h.normal);
                    let lower = path.to_lowercase();
                    // Models dropped onto a player character (or the model it wears)
                    // become its look; in play mode they are imported as usual.
                    let onto_character = (lower.ends_with(".glb") || lower.ends_with(".gltf"))
                        && !self.core.is_playing()
                        && hit.is_some_and(|(id, _)| {
                            crate::core::character_drop_target(self.core.active_world(), id)
                                .is_some()
                        });
                    // Scripts, sounds and materials go onto the mesh under
                    // the cursor (for a model, the part that was hit).
                    let onto = if onto_character || commands::drop_applies_to_hit(&path) {
                        hit.map(|(id, _)| id)
                    } else {
                        None
                    };
                    // A material goes onto the primitive under the cursor
                    // (the triangle-exact cast knows which); Shift, or a mesh
                    // the cast cannot see, takes the whole mesh.
                    if lower.ends_with(ember_runtime::core::lookdev::MATERIAL_EXTENSION) {
                        let cast = self.core.raycast_surface(o, d, &[], false);
                        // An editable mesh takes it on the face under the
                        // cursor (or the selected faces it belongs to).
                        if !whole
                            && !self.core.is_playing()
                            && let Some(id) = cast.as_ref().and_then(|h| h.entity)
                            && mesh_edit_ui::drop_material(
                                &mut self.core,
                                &mut self.ui,
                                id,
                                (o, d),
                                &path,
                            )
                        {
                            continue;
                        }
                        let (target, part) = match cast.and_then(|h| Some((h.entity?, h.primitive)))
                        {
                            Some((id, part)) => (Some(id), part.filter(|_| !whole)),
                            None => (onto, None),
                        };
                        match target {
                            Some(id) => commands::drop_material(
                                &mut self.core,
                                &mut self.ui,
                                id,
                                part,
                                &path,
                            ),
                            None => self.ui.error("Drop the material onto a mesh to use it"),
                        }
                        continue;
                    }
                    let before = self.core.selection.primary();
                    commands::drop_asset(
                        &mut self.core,
                        &mut self.ui,
                        &path,
                        Some((point, normal)),
                        onto,
                    );
                    if path.to_lowercase().ends_with(".prefab.ron")
                        && let Some(root) = self.core.selection.primary()
                        && Some(root) != before
                    {
                        self.settle(root, point, normal);
                    }
                }
            }
        }
    }

    /// What a click on `id` selects (see [`click_target`]).
    fn prefab_root_for_pick(&self, id: EntityId) -> EntityId {
        click_target(
            self.core.active_world(),
            id,
            self.core.selection.ids(),
            self.ui.prefs.direct_pick,
        )
    }

    fn check_disk(&mut self) {
        script_editor::sync_with_disk(&mut self.core, &mut self.ui);
        // Names and tags other programs added or removed: open scripts are
        // checked again on the next frame.
        if self.core.watch_project_names() {
            self.egui_ctx.request_repaint();
        }
        external_editor::report_external_saves(&mut self.core, &mut self.ui);
        data_safety::check_disk(&mut self.core, &mut self.ui);
        // Script buffers a `recovery.restore` call brought back.
        if self.core.has_restored_scripts() {
            data_safety::open_restored_scripts(&mut self.core, &mut self.ui);
        }
    }

    /// Renders one queued asset preview (thumbnails, material inspector) per frame.
    /// Hands queued previews to the decoding worker and draws at most one whose files
    /// are decoded (only the GPU upload and the render happen on this thread).
    fn render_preview(&mut self) {
        let Some(gpu) = &mut self.gpu else { return };
        // A change of the lighting (the scene's sky, the chosen preview sky) renders the
        // shown previews again, even when nothing else repaints.
        if self.ui.previews.sync_stage(&self.core) {
            self.egui_ctx.request_repaint();
        }
        self.ui.previews.dispatch(&self.core, &self.egui_ctx);
        let Some((task, prepared)) = self.ui.previews.take_prepared() else {
            return;
        };
        let slot = if task.job.kind == previews::PreviewKind::Hdri {
            &mut gpu.hdri_previews
        } else {
            &mut gpu.previews
        };
        let result = prepared.and_then(|p| {
            crate::host::render_prepared_with(&gpu.ctx, slot, &self.core, &task.job, p)
        });
        self.ui.previews.finish(&self.egui_ctx, task, result);
        // The new texture reaches the screen with the next frame; keep going while
        // previews are queued or decoding.
        self.egui_ctx.request_repaint();
    }

    /// Files other programs changed (the core's disk watcher woke this frame; when the
    /// system refused to watch the folder, changes show on the next periodic check): the
    /// asset list and the script checker's names are read again, image thumbnails of changed files are decoded again and rendered previews
    /// check their files now instead of within a second of the next repaint.
    fn apply_file_changes(&mut self) {
        let Some(changes) = self.core.take_disk_changes() else {
            return;
        };
        // Names and tags in changed scenes, prefabs and scripts: open scripts
        // are checked again on the next frame.
        if self.core.watch_project_names() {
            self.egui_ctx.request_repaint();
        }
        // A changed module: the scripts importing it are checked again.
        if changes.everything || changes.paths.iter().any(|p| p.ends_with(".spk")) {
            self.core.scripts_changed_on_disk();
            self.egui_ctx.request_repaint();
        }
        // Scripts other programs added or deleted are named in the console.
        self.core.note_script_files(&changes);
        assets::refresh(&self.core, &mut self.ui, true);
        self.thumbs.forget(&changes);
        self.ui.previews.recheck_all();
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        self.apply_file_changes();
        // Ages the cached scene-view UI layout (see `ui_tools::ViewLayout`).
        self.ui.ui_tools.frame += 1;
        let dt = now.duration_since(self.last_frame).as_secs_f64();
        self.last_frame = now;
        let ms = (dt * 1000.0) as f32;
        self.ui.frame_ms = if self.ui.frame_ms == 0.0 {
            ms
        } else {
            self.ui.frame_ms * 0.9 + ms * 0.1
        };

        if let Some(g) = &self.gpu {
            self.ui.game_scale = (g.window.scale_factor() as f32).clamp(0.25, 8.0);
        }
        // Game UI previews and layout queries use the window's scale factor (not egui's
        // pixels per point, which includes the editor's own zoom).
        self.core.ui_dpi_scale = self.ui.game_scale;
        let game_screen = self.core.game_screen;
        if let Some(play) = &mut self.core.play {
            // The game view's size (its letterboxed image, or a fixed
            // resolution; see `core::game_resolution`).
            let (screen, scale) = game_screen.unwrap_or_else(|| {
                let (w, h) = self.ui.viewport_pixels;
                let scale = self.ui.game_scale;
                (Vec2::new(w as f32, h as f32) / scale, scale)
            });
            play.sim.state.scale_factor = scale;
            play.sim.state.screen_size = screen;
            // Real gamepads reach the running game like in the player.
            let pads = self
                .gamepads
                .get_or_insert_with(ember_runtime::gamepad::GamepadBackend::new);
            pads.poll(&mut play.sim.state.input, self.focused);
        }
        // Input given to a paused game must not pile up until it resumes.
        self.core.absorb_paused_input();
        self.core.tick(dt);
        // The editor's own work shows in the Profiler next to the game's
        // (`core::profiling`): panels, painting, waiting for the display.
        let ui_scope = ember_runtime::core::profiler::scope("editor: ui");
        self.sync_cursor_grab();
        let (egui_now, primary_down) = self.egui_ctx.input(|i| (i.time, i.pointer.primary_down()));
        self.ui.handover_click.update(egui_now, primary_down);
        if self
            .core
            .play
            .as_ref()
            .is_some_and(|p| p.sim.state.quit_requested)
            && self.ui.handover_click.holds_back_quit(egui_now)
        {
            if let Some(play) = &mut self.core.play {
                play.sim.state.quit_requested = false;
            }
            self.ui.handover_click.clear();
            self.ui.status(handover_click::HELD_BACK);
        }
        if self
            .core
            .play
            .as_ref()
            .is_some_and(|p| p.sim.state.quit_requested)
        {
            self.ui.handover_click.clear();
            self.core.stop_play();
            self.ui.game_input = false;
            self.ui.status("The game requested quit; play mode stopped");
        }
        let effects = {
            let mut capture = self.gpu.as_mut().and_then(|g| {
                Some(GuiCapture {
                    ctx: &g.ctx,
                    scene: g.scene.as_mut()?,
                    previews: &mut g.previews,
                })
            });
            pump_requests(
                &mut self.core,
                &self.server,
                capture.as_mut().map(|c| c as &mut dyn FrameCapture),
            )
        };
        if !effects.prefs_changed.is_empty() {
            // `prefs.set` / `prefs.bind` wrote the file: show their values.
            self.ui
                .prefs_file
                .adopt(&mut self.ui.prefs, &effects.prefs_changed);
        }
        if effects.quit {
            self.quit_confirmed = true;
            event_loop.exit();
            return;
        }
        if now.duration_since(self.last_reload_check) > Duration::from_millis(500) {
            self.last_reload_check = now;
            for p in self.core.reload_changed_scripts() {
                let (msg, warn) = data_safety::reload_status(&self.core, &p);
                if warn {
                    self.ui.toast(ember_runtime::LogLevel::Warn, msg.clone());
                }
                self.ui.status(msg);
            }
        }
        if now.duration_since(self.last_disk_check) > script_editor::DISK_POLL {
            self.last_disk_check = now;
            self.check_disk();
        }
        if now.duration_since(self.last_autosave) > data_safety::AUTOSAVE_INTERVAL {
            self.last_autosave = now;
            data_safety::autosave(&mut self.core, &mut self.ui);
        }
        // A dragged splitter or moved panel is kept within seconds (not
        // only on a clean exit): the session is written when it changed.
        if now.duration_since(self.last_session_save) > Duration::from_secs(2) {
            self.last_session_save = now;
            if !self.ui.layout_auto
                && !self.ctx_pointer_down()
                && let Some(text) =
                    save_session_if_changed(&self.core, &self.ui, &self.last_session_text)
            {
                self.last_session_text = text;
            }
        }
        if now.duration_since(self.last_prefs_save) > Duration::from_secs(20) {
            self.last_prefs_save = now;
            if self.ui.prefs_dirty {
                self.ui.prefs_dirty = false;
                save_prefs(&mut self.ui);
            }
        }
        // Choices made on purpose (shortcuts, the external editor) are
        // written right away rather than with the periodic save.
        if self.ui.prefs_save_now {
            self.ui.prefs_save_now = false;
            self.ui.prefs_dirty = false;
            save_prefs(&mut self.ui);
        }
        // A system file dialog asked for in the last frame opens now, on this (main)
        // thread, over the editor window.
        self.ui
            .native_dialogs
            .launch(self.gpu.as_ref().map(|g| &*g.window));
        self.egui_ctx.set_zoom_factor(self.ui.prefs.ui_scale);

        // Bounds of the primary selection for the resize tool.
        self.ui.primary_bounds = self
            .core
            .selection
            .primary()
            .and_then(|id| self.selection_bounds(id));
        // World bounds of the whole selection (orbit pivot, dimensions,
        // grid to selection), and the hierarchy / inspector following
        // selection changes.
        // Only while something shows or uses them, from the renderer's
        // cached mesh bounds, and recomputed only when the selection, its
        // transforms or the history change.
        let wanted = !self.core.selection.is_empty()
            && !self.core.is_playing()
            && (self.ui.view.dimensions || self.ui.prefs.orbit_selection);
        self.ui.view_tools.selection_bounds = if wanted {
            let key = view_tools::selection_key(&self.core);
            let mut cache = self.ui.view_tools.bounds_cache;
            let bounds = cache.get(key, || self.selection_world_bounds());
            self.ui.view_tools.bounds_cache = cache;
            bounds
        } else {
            self.ui.view_tools.bounds_cache.clear();
            None
        };
        view_tools::sync_selection(&self.core, &mut self.ui);

        // UI.
        let Some(gpu) = &mut self.gpu else { return };
        self.ui.viewport_texture = gpu.viewport.as_ref().map(|v| v.id);
        let raw = gpu.egui_state.take_egui_input(&gpu.window);
        let core = &mut self.core;
        let ui_state = &mut self.ui;
        let thumbs = &mut self.thumbs;
        let mut full = self
            .egui_ctx
            .run_ui(raw, |root| layout::draw(root, core, ui_state, thumbs));
        let gpu = self.gpu.as_mut().expect("gpu initialized");
        gpu.egui_state
            .handle_platform_output(&gpu.window, std::mem::take(&mut full.platform_output));
        // A panel asked for the system clipboard (egui only sees it on a
        // paste key): read it now, bounded, for the next frame.
        if let Some(who) = self.ui.clipboard_wanted.take() {
            let text = gpu.egui_state.clipboard_text().unwrap_or_default();
            self.ui.clipboard_text = Some((who, text));
            self.egui_ctx.request_repaint();
        }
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
            self.quit_confirmed = true;
            event_loop.exit();
            return;
        }
        self.handle_actions();
        let dropped = std::mem::take(&mut self.dropped);
        import_dialog::import_dropped(&mut self.core, &mut self.ui, dropped);
        self.render_preview();
        let title = self.title();
        let gpu = self.gpu.as_mut().expect("gpu initialized");
        if title != self.last_title {
            gpu.window.set_title(&title);
            self.last_title = title;
        }
        drop(ui_scope);
        let scene_start = Instant::now();

        // Overlay lines need renderer bounds.
        let mut overlay = {
            let gpu = self.gpu.as_mut().expect("gpu initialized");
            let core = &self.core;
            let scene = std::cell::RefCell::new(gpu.scene.as_mut());
            let ctx = &gpu.ctx;
            let bounds = |id: EntityId| {
                scene
                    .borrow_mut()
                    .as_mut()?
                    .local_bounds(ctx, core.assets.as_ref(), core.active_world(), id)
                    .map(|b| (b.min, b.max))
            };
            viewport::overlay_lines(core, &self.ui, &bounds)
        };
        overlay.extend_from_slice(nav_tools::overlay_lines(&self.core, &self.ui));
        let probes_shown =
            self.ui.view.probes && !play_follow::through_game_camera(&self.core, &self.ui);
        if probes_shown {
            self.ui.probe_view.update(
                self.core.active_world(),
                self.core.assets.as_ref(),
                &self.core.editor_camera.desc(),
            );
            overlay.extend_from_slice(self.ui.probe_view.lines());
        } else {
            self.ui.probe_view.clear();
        }
        let gpu = self.gpu.as_mut().expect("gpu initialized");
        // The scene renderer started on a worker thread joins when it is ready.
        poll_scene_start(gpu, &mut self.core);
        self.ui.renderer_starting = gpu.scene_start.is_some();
        // Scene into the viewport texture (only when the Scene tab is visible).
        let wanted = self.ui.viewport_pixels;
        if gpu.viewport.as_ref().is_none_or(|v| v.size != wanted) {
            create_viewport(gpu, wanted);
        }
        if let (Some(vp), Some(scene)) = (&gpu.viewport, gpu.scene.as_mut()) {
            // The navmesh fill and the probe diamonds are depth-tested by the renderer
            // like the lines.
            let nav_fill = nav_tools::overlay_triangles(&self.core, &self.ui);
            if probes_shown && !self.ui.probe_view.triangles().is_empty() {
                let mut fill = nav_fill.to_vec();
                fill.extend_from_slice(self.ui.probe_view.triangles());
                scene.set_overlay_triangles(&fill);
            } else {
                scene.set_overlay_triangles(nav_fill);
            }
            // Assets decoded by an asynchronous scene load of the running game
            // reach the GPU within a per-frame budget.
            if let Some(play) = &mut self.core.play {
                let state = &mut play.sim.state;
                scene.upload_pending(
                    &gpu.ctx,
                    state.assets.as_ref(),
                    &mut state.asset_uploads,
                    ember_runtime::scene_manager::DEFAULT_UPLOAD_BUDGET,
                );
            }
            // Textures being painted show each dab before the stroke saves them.
            for (path, w, h, pixels) in self.core.take_texture_previews() {
                if let Err(e) =
                    scene.preview_texture(&gpu.ctx, self.core.assets.as_ref(), &path, w, h, &pixels)
                {
                    log::warn!("{e}");
                }
            }
            let (world, settings, lines) = match (&self.core.play, self.core.sequence_preview()) {
                (Some(p), _) => (
                    &p.sim.state.world,
                    &p.sim.state.settings,
                    p.sim.debug_lines(),
                ),
                // A timeline shows its sequence at the playhead (a posed copy of the scene).
                (None, Some(preview)) => (preview.world(), preview.settings(), &[][..]),
                (None, None) => (&self.core.world, &self.core.settings, &[][..]),
            };
            let game_view = play_follow::through_game_camera(&self.core, &self.ui);
            // The game's HUD is also drawn over the view that follows the player.
            let hud = play_follow::game_owns_view(&self.core, &self.ui);
            // The editor camera shows the scene as its show flags say (the game
            // camera's look by default, see `core::show_flags`); the game and a
            // sequence's cameras show the final image.
            let (camera, settings, baked_gi) = if game_view {
                (
                    game_camera(world),
                    std::borrow::Cow::Borrowed(settings),
                    true,
                )
            } else if let Some(shot) = self.ui.sequence_camera.filter(|_| self.core.play.is_none())
            {
                // Locked to the sequence's camera cuts: its lens, exposure and depth of field.
                (shot, std::borrow::Cow::Borrowed(settings), true)
            } else {
                let (camera, settings) = self.core.edit_view(world, settings);
                (camera, settings, self.core.show_flags().baked_gi)
            };
            scene.set_baked_gi(baked_gi);
            // HUD commands are in logical pixels; scale them to the view.
            let ui_cmds: std::borrow::Cow<'_, [ember_runtime::hud::UiCommand]> =
                match (&self.core.play, hud) {
                    (Some(p), true) => std::borrow::Cow::Owned(ember_runtime::hud::scale_commands(
                        p.sim.hud_commands(),
                        p.sim.state.screen_size,
                        Vec2::new(wanted.0 as f32, wanted.1 as f32),
                    )),
                    // Edit mode: the scene's retained UI as the game will lay it out at
                    // this view's logical size, world-space canvases seen through the
                    // editor camera (the same layout the UI handles use).
                    (None, _)
                        if ui_preview::preview_shown(
                            &self.core.world,
                            self.core.selection.primary(),
                            self.ui.view.game_ui_always,
                            self.ui.view.fade_game_ui,
                        )
                        .is_some() =>
                    {
                        let map = ui_tools::ViewMap::new(
                            self.ui.viewport_rect,
                            wanted,
                            self.ui.game_scale,
                        );
                        let view = Vec2::new(wanted.0 as f32, wanted.1 as f32);
                        let (layout, mut cmds) = self.core.ui_preview_with(
                            map.screen,
                            map.dpi,
                            &camera,
                            self.ui.view.text_placeholders,
                        );
                        let alpha = ui_preview::preview_alpha(
                            &self.core.world,
                            self.core.selection.primary(),
                            self.ui.view.fade_game_ui,
                        );
                        if alpha < 1.0 {
                            ember_runtime::hud::fade_commands(&mut cmds, alpha);
                        }
                        // The next frame's handles, picking and inspector reuse this layout.
                        self.ui.ui_tools.view = Some(ui_tools::ViewLayout {
                            layout,
                            map,
                            camera,
                            frame: self.ui.ui_tools.frame,
                        });
                        std::borrow::Cow::Owned(ember_runtime::hud::scale_commands(
                            &cmds, map.screen, view,
                        ))
                    }
                    _ => std::borrow::Cow::Borrowed(&[][..]),
                };
            // The game view always shows the final image.
            let view = if game_view {
                ember_runtime::renderer::DebugView::Lit
            } else {
                ember_runtime::renderer::DebugView::ALL
                    .get(usize::from(self.ui.view.debug_view))
                    .copied()
                    .unwrap_or_default()
            };
            scene.set_debug_view(view);
            // The exposure meter runs while the Exposure card or the false
            // colour view shows it.
            scene.set_exposure_metering(
                !game_view
                    && (scene_settings::exposure::metering_wanted(&self.egui_ctx)
                        || view == ember_runtime::renderer::DebugView::FalseColor),
            );
            // GPU timing costs queries and readbacks every frame: only
            // while the statistics overlay shows it (render.stats asks for
            // a while on its own).
            // ... and while the Profiler records (its GPU view lists the pass groups).
            scene.set_gpu_timing(viewport::stats_timing(
                self.ui.view.stats || self.core.profiler.is_recording(),
            ));
            scene.set_draw_timing(self.ui.view.stats && self.ui.view.draw_timing);
            scene.set_lod_overrides(self.core.lod_previews());
            // Local view (Shift+H): only the isolated objects are drawn.
            scene.set_isolation(self.core.local_view_entities().as_ref());
            // A material asset being dragged in the inspector shows before it is saved.
            let mut drafts: Vec<(String, ember_runtime::core::Material)> = self
                .ui
                .material_asset
                .as_ref()
                .and_then(material_ui::MaterialAssetEdit::draft)
                .into_iter()
                .collect();
            drafts.extend(material_ui::inline_drafts(&self.egui_ctx));
            scene.set_material_drafts(&drafts.into_iter().collect());
            scene.sync_probe_bakes(self.core.probe_bake_generation());
            // Models load on worker threads: a big import never freezes the editor.
            scene.set_background_loading(Some(
                self.core.assets.clone() as Arc<dyn ember_runtime::core::assets::AssetSource>
            ));
            scene.render(
                &gpu.ctx,
                world,
                &settings,
                self.core.assets.as_ref(),
                camera,
                lines,
                &overlay,
                &ui_cmds,
                &vp.view,
                vp.size.0,
                vp.size.1,
            );
            for e in scene.take_errors() {
                self.core.log.error("assets", e);
            }
            self.ui.model_loads = scene.model_loads();
            if !self.ui.model_loads.is_empty() {
                // Finished loads are picked up by the next frame, even while idle.
                self.egui_ctx
                    .request_repaint_after(Duration::from_millis(100));
            }
            if self.ui.view.stats {
                self.ui.render_stats = Some(scene.frame_stats());
            }
            if let Some(reading) = scene.exposure_reading() {
                self.egui_ctx.data_mut(|d| {
                    d.insert_temp(scene_settings::exposure::reading_id(), reading);
                });
            }
            // The inspector's LOD section shows what the viewport drew.
            if let Some(sel) = self.core.selection.primary() {
                let drawn = scene.lod_choice(sel);
                self.egui_ctx.data_mut(|d| {
                    d.insert_temp(inspector_vfx::lod_drawn_key(), (sel, drawn));
                });
            }
        }

        render_panes(gpu, &mut self.core, &mut self.ui);
        render_previews(gpu, &mut self.core, &mut self.ui);

        // A few probes of a running irradiance bake per frame (see `lighting_bake`).
        if let Some(scene) = gpu.scene.as_mut() {
            crate::lighting_bake::drive(
                &gpu.ctx,
                scene,
                &mut self.core,
                crate::lighting_bake::GUI_FRAME_BUDGET,
            );
        }
        // "Baking N irradiance volume(s)" gives way to the outcome when the queue ends.
        let baking = self.core.irradiance_bake_state().is_active()
            || !self.core.queued_irradiance_bakes().is_empty();
        if self.ui.lighting_bake_running && !baking {
            let (text, failed) =
                lighting_ui::bake_outcome_status(self.core.irradiance_bake_state());
            if failed {
                self.ui.error(text);
            } else {
                self.ui.status(text);
            }
        }
        self.ui.lighting_bake_running = baking;
        let baking = self.core.lightmap_bake_state().is_active();
        if self.ui.lightmap_bake_running && !baking {
            let (text, failed) =
                lightmap_ui::lightmap_outcome_status(self.core.lightmap_bake_state());
            if failed {
                self.ui.error(text);
            } else {
                self.ui.status(text);
            }
        }
        self.ui.lightmap_bake_running = baking;

        // egui into the window.
        let present_start = Instant::now();
        let wait_scope = ember_runtime::core::profiler::scope(crate::core::profiling::WAIT_SCOPE);
        let acquired = gpu.surface.acquire(&gpu.ctx);
        drop(wait_scope);
        let paint_scope = ember_runtime::core::profiler::scope("editor: paint");
        let frame = match acquired {
            Ok(Some(f)) => f,
            Ok(None) => {
                gpu.window.request_redraw();
                return;
            }
            Err(e) => {
                log::error!("surface: {e}");
                // Recover from a lost/outdated surface by reconfiguring it.
                let size = gpu.window.inner_size();
                gpu.surface.resize(&gpu.ctx, size.width, size.height);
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
                            r: 0.012,
                            g: 0.012,
                            b: 0.014,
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
        drop(paint_scope);
        let wait_scope = ember_runtime::core::profiler::scope(crate::core::profiling::WAIT_SCOPE);
        gpu.surface.present(&gpu.ctx, frame);
        drop(wait_scope);
        for id in &frees {
            gpu.egui_renderer.free_texture(id);
        }
        let done = Instant::now();
        self.ui.frame_parts = state::smooth_frame_parts(
            self.ui.frame_parts,
            [
                // From the start of the frame: selection bounds, panel
                // sync and the egui layout all count as editor UI work.
                scene_start.duration_since(now),
                present_start.duration_since(scene_start),
                done.duration_since(present_start),
            ],
        );
        gpu.window.request_redraw();
    }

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

    /// Asks before closing when there is unsaved work.
    fn request_close(&mut self, event_loop: &ActiveEventLoop) {
        if self.quit_confirmed {
            event_loop.exit();
            return;
        }
        let dirty_scripts = !script_editor::dirty_scripts(&self.ui).is_empty();
        if self.core.has_unsaved_changes() || dirty_scripts {
            self.ui.dialog = Some(Dialog::UnsavedChanges(PendingAction::Quit));
            if let Some(g) = &self.gpu {
                g.window.focus_window();
                g.window.request_redraw();
            }
        } else {
            self.quit_confirmed = true;
            event_loop.exit();
        }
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
                .add_mouse_motion(Vec2::new(delta.0 as f32, delta.1 as f32));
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
            WindowEvent::CloseRequested => self.request_close(event_loop),
            WindowEvent::Resized(size) => gpu.surface.resize(&gpu.ctx, size.width, size.height),
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            // Files dropped together arrive as one event each; they are imported together
            // on the next frame (one dialog for several models).
            WindowEvent::DroppedFile(path) => {
                if self.dropped.len() < crate::core::MAX_IMPORT_FILES {
                    self.dropped.push(path);
                }
                gpu.window.request_redraw();
            }
            WindowEvent::Focused(true) => {
                self.focused = true;
                commands::window_focus_changed(&mut self.core, &mut self.ui, true);
            }
            WindowEvent::Focused(false) => {
                self.focused = false;
                // Never leave game keys stuck when the window loses focus.
                if let Some(p) = &mut self.core.play {
                    p.sim.state.input.reset();
                }
                commands::window_focus_changed(&mut self.core, &mut self.ui, false);
            }
            _ => {}
        }
    }
}

/// Runs the windowed editor until it is closed.
pub fn run_gui(core: EditorCore, port: u16, auth: bool) -> Result<(), String> {
    if !display_configured() {
        return Err(no_display_message());
    }
    let event_loop = EventLoop::new().map_err(|e| format!("cannot open a window: {e}"))?;
    let server = start_server(&core.project_dir, port, auth)
        .map_err(|e| format!("cannot start RPC server: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let egui_ctx = egui::Context::default();
    theme::install(&egui_ctx);
    // Which modifier the window manager drags windows with (the automatic
    // orbit modifier avoids it).
    wm_drag::start_detection();
    let project_dir = core.project_dir.clone();
    let (prefs, prefs_file) = prefs_file::PrefsFile::load(core.prefs_path.clone());
    let mut ui = UiState {
        prefs,
        prefs_file,
        native_dialogs: native_dialog::NativeDialogs::detect(),
        ..Default::default()
    };
    ui.prefs.touch_recent(&project_dir);
    ui.prefs_dirty = true;
    // A first start greets the user with the interactive tutorial.
    tour::offer_on_start(&mut ui);
    let session = load_session(&project_dir);
    let mut core = core;
    if let Some(layout) = session.layout {
        // Only accept layouts that still contain the scene view.
        if layout.iter_all_tabs().any(|(_, t)| *t == state::Tab::Scene) {
            ui.dock = layout;
        } else {
            ui.layout_auto = true;
        }
    } else {
        // First time on this project: the first frame picks the layout
        // for the screen (compact on a laptop).
        ui.layout_auto = true;
    }
    if let Some(c) = session.camera {
        core.editor_camera.set_from_array(c);
        core.editor_camera.ortho = session.camera_ortho;
    }
    if let Some(panes) = &session.panes {
        core.restore_panes(panes);
    }
    ui.view = session.view;
    core.game_resolution = session.game_resolution.validate().unwrap_or_default();
    ui.assets.dir = session.asset_dir;
    doc_viewer::restore(&mut ui, session.docs_page.as_deref());
    assets::refresh(&core, &mut ui, true);
    // Work left by an editor that crashed on this project.
    data_safety::offer_recovery(&mut core, &mut ui);
    let mut app = App {
        core,
        server,
        egui_ctx,
        gpu: None,
        ui,
        thumbs: assets::Thumbnails::default(),
        last_frame: Instant::now(),
        last_reload_check: Instant::now(),
        last_disk_check: Instant::now(),
        last_session_save: Instant::now(),
        last_session_text: String::new(),
        last_prefs_save: Instant::now(),
        last_autosave: Instant::now(),
        last_title: String::new(),
        error: None,
        cursor_grabbed: false,
        quit_confirmed: false,
        focused: true,
        gamepads: None,
        dropped: Vec::new(),
    };
    let wake = app.egui_ctx.clone();
    if let Err(e) = app.core.watch_disk(move || wake.request_repaint()) {
        log::warn!("not watching the project for changes: {e}");
    }
    let result = event_loop.run_app(&mut app).map_err(|e| e.to_string());
    save_session(&app.core, &app.ui);
    save_prefs(&mut app.ui);
    remove_session(&project_dir);
    // Unsaved work the user did not discard (a quit over RPC, say) keeps a
    // recovery copy for the next start.
    data_safety::exit_recovery(&mut app.core, &mut app.ui);
    if let Some(e) = app.error {
        return Err(e);
    }
    result
}

/// An egui context that has run one (empty) frame, as the editor's always
/// has: before that it has no fonts, and formatting a shortcut on macOS
/// (which checks the font for the ⌘ symbols) panics.
#[cfg(test)]
pub(crate) fn ran_context() -> egui::Context {
    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    // No renderer takes the font atlas: dropping it unapplied panics.
    out.textures_delta.clear();
    ctx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_part_hint_names_what_the_next_click_selects() {
        let mut w = ember_runtime::core::World::new();
        let wall = w.spawn_named("Wall");
        let deck = w.spawn_named("Deck");
        w.set_parent(deck, Some(wall)).unwrap();
        assert_eq!(
            part_click_hint(&w, wall, deck),
            "Selected Wall (the whole object) — click again to select the part Deck inside Wall"
        );
        assert_eq!(part_click_hint(&w, wall, wall), "Selected Wall");
    }

    #[test]
    fn prefs_load_defaults_and_sanitize() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("prefs.json");
        assert_eq!(load_prefs(Some(&p)), Prefs::default());
        std::fs::write(&p, r#"{"ui_scale": 99, "camera_speed": 2.0}"#).unwrap();
        let prefs = load_prefs(Some(&p));
        assert_eq!(prefs.ui_scale, 2.5);
        assert_eq!(prefs.camera_speed, 2.0);
        std::fs::write(&p, "not json").unwrap();
        assert_eq!(load_prefs(Some(&p)), Prefs::default());
        // The unreadable file was kept.
        assert_eq!(
            std::fs::read_to_string(prefs_backup_path(&p)).unwrap(),
            "not json"
        );
    }

    #[test]
    fn one_bad_value_keeps_every_other_preference() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("editor_prefs.json");
        let text = r#"{
            "ui_scale": 1.5,
            "recent_projects": ["/a", "/b"],
            "invert_y": "yes please",
            "keymap": {"preset": "godot", "overrides": {"frame": "F6"}},
            "from_a_newer_editor": 1
        }"#;
        std::fs::write(&p, text).unwrap();
        let prefs = load_prefs(Some(&p));
        assert_eq!(prefs.ui_scale, 1.5);
        assert_eq!(prefs.recent_projects.len(), 2);
        assert!(!prefs.invert_y, "unreadable value: default");
        assert_eq!(prefs.keymap.preset, keymap::KeymapPreset::Godot);
        assert_eq!(prefs.keymap.overrides["frame"], vec!["F6".to_string()]);
        assert!(!prefs.save_blocked);
        // Saving would drop the unreadable and unknown values: the file
        // was copied before anything can overwrite it.
        assert_eq!(
            std::fs::read_to_string(prefs_backup_path(&p)).unwrap(),
            text
        );
        let (_, problems) = parse_prefs(text);
        assert!(
            problems.iter().any(|m| m.contains("invert_y")),
            "{problems:?}"
        );
        assert!(problems.iter().any(|m| m.contains("from_a_newer_editor")));
        // An unknown preset name is reported (saving would replace it).
        let (prefs, problems) = parse_prefs(r#"{"keymap":{"preset":"Blender"}}"#);
        assert_eq!(prefs.keymap.preset, keymap::KeymapPreset::Ember);
        assert!(
            problems.iter().any(|m| m.contains("keymap")),
            "{problems:?}"
        );
        // A file this version wrote itself loads without problems.
        let mut mine = Prefs {
            camera_speed: 2.0,
            ..Prefs::default()
        };
        mine.touch_recent(dir.path());
        let text = serde_json::to_string_pretty(&mine).unwrap();
        assert_eq!(parse_prefs(&text), (mine, Vec::new()));
        assert!(
            parse_prefs(r#"{"camera_speed": 2}"#).1.is_empty(),
            "2 == 2.0"
        );
    }

    #[test]
    fn atomic_write_replaces_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a/b/c.json");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        let names: Vec<_> = std::fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            vec![std::ffi::OsString::from("c.json")],
            "no temp left"
        );
    }

    #[test]
    fn session_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        ui.assets.dir = "scripts".into();
        ui.view.grid = false;
        save_session(&core, &ui);
        let s = load_session(dir.path());
        assert_eq!(s.asset_dir, "scripts");
        assert!(!s.view.grid);
        assert!(s.layout.is_some());
        assert!(s.camera.is_some());
    }

    #[test]
    fn config_dir_is_absolute_when_home_is_set() {
        if let Some(d) = config_dir() {
            assert!(d.is_absolute() || d.components().count() > 0);
        }
    }
}
