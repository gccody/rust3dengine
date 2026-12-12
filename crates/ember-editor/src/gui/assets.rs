//! The asset browser: a folder tree and a grid (or list) of project files
//! with thumbnails, search, drag-and-drop into the scene and onto inspector
//! fields, and file operations (new folder/script/scene, rename, delete).
//!
//! The file list is cached and refreshed on a timer instead of walking the
//! project directory every frame, and at once when the project watcher
//! ([`super::watcher`]) reports a change. The Sun menu chooses how material
//! and model thumbnails are lit ([`PreviewEnvironment`]).

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, FontId, RichText, Sense, Stroke, Ui};

use super::commands;
use super::icons;
use super::state::{Dialog, PendingAction, UiState};
use super::theme::PALETTE;
use super::widgets;
pub use crate::core::watcher::is_build_output;
use crate::core::{EditorCore, PreviewEnvironment};

const REFRESH: Duration = Duration::from_secs(2);

/// Thumbnail cache for image assets.
#[derive(Default)]
pub struct Thumbnails {
    map: HashMap<String, Option<egui::TextureHandle>>,
}

impl Thumbnails {
    /// Drops the thumbnails of changed files (decoded again when next shown).
    pub fn forget(&mut self, changes: &super::watcher::FileChanges) {
        if changes.everything {
            self.map.clear();
        } else {
            self.map.retain(|path, _| !changes.paths.contains(path));
        }
    }
}

impl std::fmt::Debug for Thumbnails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbnails")
            .field("count", &self.map.len())
            .finish()
    }
}

/// What kind of asset a path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
    /// Spark script.
    Script,
    /// Scene.
    Scene,
    /// Prefab.
    Prefab,
    /// glTF model.
    Model,
    /// Material asset (`.material.ron`).
    Material,
    /// Animation graph (`.animgraph.ron`).
    AnimGraph,
    /// Material graph (`.matgraph`).
    MaterialGraph,
    /// Sequence (`.sequence` cinematic).
    Sequence,
    /// Data asset (`.data.ron`: values of a script struct).
    Data,
    /// Shared particle effect (`.vfx.ron`).
    Effect,
    /// PNG/JPEG image.
    Image,
    /// HDR environment.
    Hdri,
    /// Colour LUT (`.cube`; PNG strips are images).
    Lut,
    /// Sound.
    Audio,
    /// Anything else.
    Other,
}

/// Classifies an asset by extension.
pub fn kind_of(path: &str) -> AssetKind {
    let p = path.to_lowercase();
    if p.ends_with(".spk") {
        AssetKind::Script
    } else if p.ends_with(".scene.ron") {
        AssetKind::Scene
    } else if p.ends_with(".prefab.ron") {
        AssetKind::Prefab
    } else if ember_runtime::core::data_asset::is_data_path(&p) {
        AssetKind::Data
    } else if p.ends_with(ember_runtime::core::lookdev::MATERIAL_EXTENSION) {
        AssetKind::Material
    } else if p.ends_with(ember_runtime::core::anim_graph::ANIM_GRAPH_EXTENSION) {
        AssetKind::AnimGraph
    } else if ember_runtime::core::material_graph::is_graph_path(&p)
        || ember_runtime::core::material_graph::is_function_path(&p)
    {
        AssetKind::MaterialGraph
    } else if ember_runtime::core::sequence::is_sequence_path(&p) {
        AssetKind::Sequence
    } else if ember_runtime::core::effect_asset::is_effect_path(&p) {
        AssetKind::Effect
    } else if p.ends_with(".glb") || p.ends_with(".gltf") {
        AssetKind::Model
    } else if p.ends_with(".png") || p.ends_with(".jpg") || p.ends_with(".jpeg") {
        AssetKind::Image
    } else if p.ends_with(".hdr") {
        AssetKind::Hdri
    } else if p.ends_with(".cube") {
        AssetKind::Lut
    } else if [".wav", ".ogg", ".mp3", ".flac"]
        .iter()
        .any(|e| p.ends_with(e))
    {
        AssetKind::Audio
    } else {
        AssetKind::Other
    }
}

/// Icon and accent colour for an asset kind.
pub fn kind_style(k: AssetKind) -> (&'static str, Color32, &'static str) {
    match k {
        AssetKind::Script => (
            icons::FILE_CODE,
            Color32::from_rgb(0x82, 0xaa, 0xf0),
            "Script",
        ),
        AssetKind::Scene => (
            icons::GLOBE_HEMISPHERE_WEST,
            Color32::from_rgb(0xf2, 0x8c, 0x28),
            "Scene",
        ),
        AssetKind::Prefab => (
            icons::PACKAGE,
            Color32::from_rgb(0x5f, 0xc4, 0xc0),
            "Prefab",
        ),
        AssetKind::Model => (
            icons::CUBE_TRANSPARENT,
            Color32::from_rgb(0x9c, 0xc8, 0xb4),
            "Model",
        ),
        AssetKind::Material => (
            icons::PALETTE,
            Color32::from_rgb(0xe0, 0x8a, 0xa8),
            "Material",
        ),
        AssetKind::AnimGraph => (
            icons::GRAPH,
            Color32::from_rgb(0x8c, 0xd2, 0xe8),
            "Animation graph",
        ),
        AssetKind::MaterialGraph => (
            icons::CIRCLE_HALF,
            Color32::from_rgb(0xf0, 0x9a, 0x6e),
            "Material graph",
        ),
        AssetKind::Sequence => (
            icons::FILM_STRIP,
            Color32::from_rgb(0xe8, 0xba, 0x52),
            "Sequence",
        ),
        AssetKind::Effect => (
            icons::FIRE,
            Color32::from_rgb(0xf0, 0x7a, 0x4a),
            "Particle effect",
        ),
        AssetKind::Image => (icons::IMAGE, Color32::from_rgb(0xe8, 0xb4, 0x6a), "Texture"),
        AssetKind::Hdri => (
            icons::SUN_HORIZON,
            Color32::from_rgb(0xf0, 0xcf, 0x6a),
            "Sky (HDRI)",
        ),
        AssetKind::Lut => (
            icons::CIRCLE_HALF,
            Color32::from_rgb(0xd8, 0x9c, 0x6a),
            "Colour LUT",
        ),
        AssetKind::Audio => (
            icons::MUSIC_NOTES,
            Color32::from_rgb(0xc9, 0x9c, 0xe8),
            "Audio",
        ),
        AssetKind::Data => (
            icons::LIST_BULLETS,
            Color32::from_rgb(0xb4, 0xd2, 0x78),
            "Data asset",
        ),
        AssetKind::Other => (icons::FILE, PALETTE.text_dim, "File"),
    }
}

/// What double-clicking an asset does, for tooltips.
fn open_hint(k: AssetKind) -> &'static str {
    match k {
        AssetKind::Script => "Double-click to edit · drag onto an entity to attach",
        AssetKind::Scene => "Double-click to open",
        AssetKind::Prefab => "Double-click to edit · drag into the scene to place it",
        AssetKind::Model => "Double-click or drag into the scene to place it",
        AssetKind::Hdri => "Double-click or drag into the scene to use as the sky",
        AssetKind::Audio => "Drag into the scene or onto an entity to add a sound",
        AssetKind::Image => {
            "Click for its import settings · drag onto a texture slot in the inspector"
        }
        AssetKind::Lut => "Click to preview · drag onto Color LUT in Scene Settings",
        AssetKind::Material => "Click to edit · drag onto a mesh or a material slot",
        AssetKind::AnimGraph => "Double-click to edit · drag onto an Animator's Graph field",
        AssetKind::MaterialGraph => {
            "Double-click to edit the nodes · right-click → Create Material to use it"
        }
        AssetKind::Sequence => {
            "Double-click to open in the timeline · drag onto a Sequence Player's Sequence field"
        }
        AssetKind::Data => {
            "Click to edit its values · scripts load it with data.load<Struct>(path)"
        }
        AssetKind::Effect => {
            "Double-click or drag into the scene to place it · drag onto an entity to give it this effect"
        }
        AssetKind::Other => "",
    }
}

/// Refreshes the cached file list when stale.
pub fn refresh(core: &EditorCore, ui: &mut UiState, force: bool) {
    use ember_runtime::core::assets::AssetSource;
    let stale = ui.assets.refreshed.is_none_or(|t| t.elapsed() > REFRESH);
    if force || stale {
        ui.assets.files = core
            .assets
            .list()
            .into_iter()
            .filter(|f| !f.split('/').any(|s| s.starts_with('.')))
            .filter(|f| !is_build_output(f))
            // Import settings are edited through their model or texture.
            .filter(|f| !crate::core::is_import_settings(f))
            .collect();
        ui.assets.dirs = core
            .asset_dirs()
            .into_iter()
            .filter(|d| !is_build_output(d))
            .collect();
        ui.assets.refreshed = Some(Instant::now());
    }
}

/// Shows a file in the Assets panel: opens the panel, browses to the
/// file's folder and selects it.
pub fn reveal(ui: &mut UiState, path: &str) {
    ui.assets.filter.clear();
    ui.assets.dir = path
        .rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_default();
    ui.assets.selected = Some(path.to_string());
    ui.open_tab(super::state::Tab::Assets);
}

/// Opens an asset the way double-clicking it does.
pub fn open_asset(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    match kind_of(path) {
        AssetKind::Script => super::external_editor::open_script(core, ui, path, None),
        AssetKind::Scene => commands::request(core, ui, PendingAction::OpenScene(path.to_string())),
        AssetKind::Prefab => super::prefab_ui::open(core, ui, path),
        AssetKind::Model | AssetKind::Hdri | AssetKind::Audio | AssetKind::Effect => {
            commands::drop_asset(core, ui, path, None, None)
        }
        AssetKind::Material => open_material(core, ui, path),
        AssetKind::AnimGraph => super::anim_graph_ui::open(ui, path),
        AssetKind::MaterialGraph => super::material_graph_ui::open(ui, path),
        AssetKind::Sequence => super::sequence_ui::open(ui, path),
        AssetKind::Image | AssetKind::Lut => open_image(core, ui, path),
        AssetKind::Data => open_data(core, ui, path),
        AssetKind::Other => ui.status(format!("{path}: drag it onto a field that uses it")),
    }
}

/// Shows an image, HDRI or LUT in the inspector (until the entity selection changes):
/// import settings, previews and sizes.
pub fn open_image(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    ui.data_asset = None;
    super::texture_ui::open(core, ui, path);
    ui.open_tab(super::state::Tab::Inspector);
}

/// Shows a data asset in the inspector (until the entity selection changes).
pub fn open_data(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    super::material_ui::close_asset(core, ui);
    super::data_asset_ui::open(core, ui, path);
    ui.open_tab(super::state::Tab::Inspector);
}

/// Shows a material asset in the inspector (until the entity selection changes), saving
/// pending edits of the material shown before.
pub fn open_material(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    ui.texture_asset = None;
    ui.data_asset = None;
    super::material_ui::open_asset(core, ui, path);
    ui.open_tab(super::state::Tab::Inspector);
}

/// The folder part of a project path ("" for the root).
pub fn parent_dir(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Draws the asset browser.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, thumbs: &mut Thumbnails) {
    refresh(core, ui, false);
    // Folder set (from the filesystem plus parents of files).
    let mut dirs: BTreeSet<String> = ui.assets.dirs.iter().cloned().collect();
    for f in &ui.assets.files {
        let mut d = parent_dir(f);
        while !d.is_empty() {
            dirs.insert(d.to_string());
            d = parent_dir(d);
        }
    }
    if !ui.assets.dir.is_empty() && !dirs.contains(&ui.assets.dir) {
        ui.assets.dir.clear();
    }

    // Toolbar.
    u.horizontal(|u| {
        u.menu_button(RichText::new(format!("{}  New", icons::PLUS)), |m| {
            let base = ui.assets.dir.clone();
            if m.button(format!("{}  Folder…", icons::FOLDER_PLUS))
                .clicked()
            {
                ui.dialog = Some(Dialog::NewFolder {
                    parent: base.clone(),
                    name: "New Folder".into(),
                });
                m.close();
            }
            if m.button(format!("{}  Script…", icons::FILE_CODE)).clicked() {
                ui.dialog = Some(Dialog::NewScript {
                    name: "new_script".into(),
                    dir: super::dialogs::default_script_dir(&base, true),
                    template: 0,
                    attach_to: None,
                });
                m.close();
            }
            if m.button(format!("{}  Scene…", icons::GLOBE_HEMISPHERE_WEST))
                .clicked()
            {
                commands::request(core, ui, PendingAction::NewScene);
                m.close();
            }
            if m.button(format!("{}  Material…", icons::PALETTE)).clicked() {
                ui.dialog = Some(Dialog::NewMaterial {
                    dir: super::dialogs::default_material_dir(&base),
                    name: "New Material".into(),
                });
                m.close();
            }
            if m.button(format!("{}  Material Graph…", icons::CIRCLE_HALF))
                .clicked()
            {
                ui.dialog = Some(Dialog::NewMaterialGraph {
                    dir: super::dialogs::default_material_dir(&base),
                    name: "New Material Graph".into(),
                });
                m.close();
            }
            if m.button(format!("{}  Material Function…", icons::CIRCLE_HALF))
                .on_hover_text("A reusable piece of material graphs, or a material layer")
                .clicked()
            {
                ui.dialog = Some(Dialog::NewMaterialFunction {
                    dir: super::dialogs::default_material_dir(&base),
                    name: "New Material Function".into(),
                    layer: false,
                });
                m.close();
            }
            if m.button(format!("{}  Sequence…", icons::FILM_STRIP))
                .clicked()
            {
                ui.dialog = Some(Dialog::NewSequence {
                    dir: super::dialogs::default_sequence_dir(&base),
                    name: "New Sequence".into(),
                });
                m.close();
            }
            if m.button(format!("{}  Data Asset…", icons::LIST_BULLETS))
                .on_hover_text("A file of values for a struct of your scripts (item definitions, enemy stats), edited in the inspector and loaded with data.load<Struct>(path)")
                .clicked()
            {
                ui.dialog = Some(super::dialogs::new_data_asset(&base));
                m.close();
            }
            if m.button(format!("{}  Animation Graph…", icons::GRAPH))
                .clicked()
            {
                ui.dialog = Some(super::dialogs::new_anim_graph(
                    &super::dialogs::default_anim_graph_dir(&base, &ui.assets.dirs),
                    "",
                    None,
                ));
                m.close();
            }
            m.separator();
            if m.button(format!("{}  Import files…", icons::DOWNLOAD_SIMPLE))
                .clicked()
            {
                let ctx = m.ctx().clone();
                commands::run(commands::Command::Import, &ctx, core, ui);
                m.close();
            }
            if m.button(format!("{}  From Starter Content…", icons::PACKAGE))
                .on_hover_text("Free models, materials, sounds and music that come with Ember")
                .clicked()
            {
                ui.focus_tab(super::state::Tab::Library);
                m.close();
            }
        });
        if widgets::icon_button(u, icons::ARROWS_CLOCKWISE, "Refresh").clicked() {
            refresh(core, ui, true);
        }
        u.separator();
        // Breadcrumb.
        if u.add(
            egui::Button::new(RichText::new(format!("{}  Project", icons::HOUSE))).frame(false),
        )
        .clicked()
        {
            ui.assets.dir.clear();
        }
        let dir = ui.assets.dir.clone();
        let mut acc = String::new();
        for seg in dir.split('/').filter(|s| !s.is_empty()) {
            u.label(
                RichText::new(icons::CARET_RIGHT)
                    .color(PALETTE.text_faint)
                    .small(),
            );
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            if u.add(egui::Button::new(seg).frame(false)).clicked() {
                ui.assets.dir = acc.clone();
            }
        }
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            u.menu_button(RichText::new(icons::SUN), |m| {
                preview_lighting_menu(m, core, ui);
            })
            .response
            .on_hover_text(format!(
                "Preview lighting: {}",
                preview_environment_label(core.preview_environment())
            ));
            if widgets::icon_toggle(u, ui.assets.list_view, icons::LIST, "List view").clicked() {
                ui.assets.list_view = true;
            }
            if widgets::icon_toggle(u, !ui.assets.list_view, icons::SQUARES_FOUR, "Grid view")
                .clicked()
            {
                ui.assets.list_view = false;
            }
            // A left-to-right box of its own: laid out right to left, the field's frame
            // covered the view and lighting buttons next to it.
            let width = u.available_width().min(220.0);
            u.allocate_ui_with_layout(
                egui::vec2(width, u.available_height()),
                egui::Layout::left_to_right(egui::Align::Center),
                |u| widgets::search_field(u, &mut ui.assets.filter, "Search project"),
            );
        });
    });
    u.separator();

    let avail = u.available_size();
    let tree_w = (avail.x * 0.22).clamp(130.0, 240.0);
    u.horizontal_top(|u| {
        // Folder tree.
        u.allocate_ui_with_layout(
            egui::vec2(tree_w, (avail.y - 4.0).max(0.0)),
            egui::Layout::top_down(egui::Align::Min),
            |u| {
                egui::ScrollArea::vertical()
                    .id_salt("asset_tree")
                    .auto_shrink([false, false])
                    .show(u, |u| {
                        folder_row(u, ui, core, "", "Project", 0, &dirs);
                        for d in dirs.iter().filter(|d| !d.contains('/')) {
                            folder_tree(u, ui, core, d, 1, &dirs);
                        }
                    });
            },
        );
        u.separator();
        // Files.
        u.vertical(|u| files_view(u, core, ui, thumbs, &dirs));
    });
}

fn folder_tree(
    u: &mut Ui,
    ui: &mut UiState,
    core: &mut EditorCore,
    dir: &str,
    depth: usize,
    dirs: &BTreeSet<String>,
) {
    let name = file_name(dir).to_string();
    folder_row(u, ui, core, dir, &name, depth, dirs);
    let open = ui.assets.dir == dir || ui.assets.dir.starts_with(&format!("{dir}/"));
    if open {
        let prefix = format!("{dir}/");
        let kids: Vec<String> = dirs
            .iter()
            .filter(|d| d.starts_with(&prefix) && !d[prefix.len()..].contains('/'))
            .cloned()
            .collect();
        for k in kids {
            folder_tree(u, ui, core, &k, depth + 1, dirs);
        }
    }
}

fn folder_row(
    u: &mut Ui,
    ui: &mut UiState,
    core: &mut EditorCore,
    dir: &str,
    label: &str,
    depth: usize,
    _dirs: &BTreeSet<String>,
) {
    let selected = ui.assets.dir == dir && ui.assets.filter.is_empty();
    let (rect, resp) = u.allocate_exact_size(egui::vec2(u.available_width(), 21.0), Sense::click());
    let dropping = ui.dragging_asset.is_some() && resp.contains_pointer();
    if selected {
        u.painter()
            .rect_filled(rect, CornerRadius::same(3), PALETTE.accent_bg);
    } else if resp.hovered() || dropping {
        u.painter()
            .rect_filled(rect, CornerRadius::same(3), PALETTE.bg_hover);
    }
    let icon = if dir.is_empty() {
        icons::HOUSE
    } else if selected {
        icons::FOLDER_OPEN
    } else {
        icons::FOLDER
    };
    u.painter().text(
        rect.left_center() + egui::vec2(6.0 + depth as f32 * 12.0, 0.0),
        Align2::LEFT_CENTER,
        format!("{icon}  {label}"),
        FontId::proportional(12.5),
        if selected {
            Color32::WHITE
        } else {
            PALETTE.text
        },
    );
    if resp.clicked() {
        ui.assets.dir = dir.to_string();
        ui.assets.filter.clear();
    }
    resp.context_menu(|m| new_in_folder_menu(m, ui, dir));
    // Drop a file onto a folder to move it there.
    if dropping
        && u.input(|i| i.pointer.any_released())
        && let Some(src) = ui.dragging_asset.take()
        && parent_dir(&src) != dir
    {
        let to = if dir.is_empty() {
            file_name(&src).to_string()
        } else {
            format!("{dir}/{}", file_name(&src))
        };
        let r = core.rename_asset(&src, &to);
        if let Some(p) = ui.report(r, |p| format!("Moved to {p}")) {
            // Open script tabs follow the file, so saving never recreates it
            // at the old path.
            super::dialogs::rename_open_documents(ui, &src, &p);
        }
        ui.assets.refreshed = None;
    }
}

fn files_view(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    thumbs: &mut Thumbnails,
    dirs: &BTreeSet<String>,
) {
    let filter = ui.assets.filter.trim().to_lowercase();
    // Entries: folders (only when browsing) then files.
    let mut folders: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    if filter.is_empty() {
        let prefix = if ui.assets.dir.is_empty() {
            String::new()
        } else {
            format!("{}/", ui.assets.dir)
        };
        for d in dirs {
            if d.starts_with(&prefix)
                && !d[prefix.len()..].contains('/')
                && !d[prefix.len()..].is_empty()
            {
                folders.push(d.clone());
            }
        }
        for f in &ui.assets.files {
            if parent_dir(f) == ui.assets.dir {
                files.push(f.clone());
            }
        }
    } else {
        files = ui
            .assets
            .files
            .iter()
            .filter(|f| f.to_lowercase().contains(&filter))
            .cloned()
            .collect();
    }
    if folders.is_empty() && files.is_empty() {
        widgets::empty_state(
            u,
            icons::FOLDER_OPEN,
            if filter.is_empty() {
                "This folder is empty"
            } else {
                "No files match"
            },
            "Drop files into the project folder or use New to create scripts and scenes.",
        );
        return;
    }
    let mut open: Option<String> = None;
    let mut enter: Option<String> = None;
    egui::ScrollArea::vertical()
        .id_salt("asset_files")
        .auto_shrink([false, false])
        .show(u, |u| {
            if ui.assets.list_view {
                for d in &folders {
                    if list_row(u, ui, core, d, true, thumbs).double_clicked() {
                        enter = Some(d.clone());
                    }
                }
                for f in &files {
                    if list_row(u, ui, core, f, false, thumbs).double_clicked() {
                        open = Some(f.clone());
                    }
                }
            } else {
                let tile = ui.assets.tile.clamp(56.0, 160.0);
                u.horizontal_wrapped(|u| {
                    u.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for d in &folders {
                        if tile_widget(u, ui, core, d, true, tile, thumbs).double_clicked() {
                            enter = Some(d.clone());
                        }
                    }
                    for f in &files {
                        if tile_widget(u, ui, core, f, false, tile, thumbs).double_clicked() {
                            open = Some(f.clone());
                        }
                    }
                });
            }
        });
    if let Some(d) = enter {
        ui.assets.dir = d;
        ui.assets.filter.clear();
    }
    if let Some(f) = open {
        open_asset(core, ui, &f);
    }
}

fn thumbnail(
    u: &Ui,
    core: &EditorCore,
    previews: &mut super::previews::Previews,
    thumbs: &mut Thumbnails,
    path: &str,
) -> Option<egui::TextureId> {
    use ember_runtime::core::assets::AssetSource;
    if super::previews::PreviewKind::of(path).is_some() {
        // Materials, models, prefabs and skies are rendered (see `previews`).
        return previews.request(core, path, super::previews::THUMBNAIL_SIZE);
    }
    let kind = kind_of(path);
    if kind != AssetKind::Image && kind != AssetKind::Lut {
        return None;
    }
    if let Some(t) = thumbs.map.get(path) {
        return t.as_ref().map(|t| t.id());
    }
    // Decode at most a couple of thumbnails per frame.
    let budget_id = egui::Id::unique("thumb_budget");
    let frame = u.ctx().cumulative_frame_nr();
    let (f, n) = u
        .data(|d| d.get_temp::<(u64, u32)>(budget_id))
        .unwrap_or((0, 0));
    let n = if f == frame { n } else { 0 };
    if n >= 2 {
        u.ctx().request_repaint();
        return None;
    }
    u.data_mut(|d| d.insert_temp(budget_id, (frame, n + 1)));
    let tex = core.assets.read(path).ok().and_then(|bytes| {
        if bytes.len() > 64 * 1024 * 1024 {
            return None;
        }
        if kind == AssetKind::Lut {
            // A LUT's thumbnail is the reference picture it grades.
            let lut = ember_runtime::renderer::ColorLut::from_file_bytes(path, &bytes).ok()?;
            let graded = super::texture_ui::grade(&lut, &super::texture_ui::lut_reference());
            let size = [graded.width as usize, graded.height as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, &graded.pixels);
            return Some(u.ctx().load_texture(
                format!("thumb:{path}"),
                color,
                egui::TextureOptions::LINEAR,
            ));
        }
        let img = image::load_from_memory(&bytes).ok()?;
        let small = img.thumbnail(128, 128).to_rgba8();
        let size = [small.width() as usize, small.height() as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, small.as_raw());
        Some(
            u.ctx()
                .load_texture(format!("thumb:{path}"), color, egui::TextureOptions::LINEAR),
        )
    });
    let id = tex.as_ref().map(|t| t.id());
    thumbs.map.insert(path.to_string(), tex);
    id
}

fn begin_drag(resp: &egui::Response, ui: &mut UiState, path: &str, is_dir: bool) {
    if resp.drag_started() && !is_dir {
        ui.dragging_asset = Some(path.to_string());
        ui.assets.selected = Some(path.to_string());
    }
}

/// "New" items of a folder's context menu: what is created goes into that
/// folder (right-click `scripts/lib` → Script… lands in `scripts/lib`).
fn new_in_folder_menu(m: &mut Ui, ui: &mut UiState, dir: &str) {
    m.menu_button(format!("{}  New", icons::PLUS), |m| {
        if m.button(format!("{}  Folder…", icons::FOLDER_PLUS))
            .clicked()
        {
            ui.dialog = Some(Dialog::NewFolder {
                parent: dir.to_string(),
                name: "New Folder".into(),
            });
            m.close();
        }
        if m.button(format!("{}  Script…", icons::FILE_CODE)).clicked() {
            ui.dialog = Some(Dialog::NewScript {
                name: "new_script".into(),
                dir: super::dialogs::default_script_dir(dir, true),
                template: 0,
                attach_to: None,
            });
            m.close();
        }
        if m.button(format!("{}  Material…", icons::PALETTE)).clicked() {
            ui.dialog = Some(Dialog::NewMaterial {
                dir: dir.to_string(),
                name: "New Material".into(),
            });
            m.close();
        }
        if m.button(format!("{}  Material Graph…", icons::CIRCLE_HALF))
            .clicked()
        {
            ui.dialog = Some(Dialog::NewMaterialGraph {
                dir: dir.to_string(),
                name: "New Material Graph".into(),
            });
            m.close();
        }
        if m.button(format!("{}  Material Function…", icons::CIRCLE_HALF))
            .on_hover_text("A reusable piece of material graphs, or a material layer")
            .clicked()
        {
            ui.dialog = Some(Dialog::NewMaterialFunction {
                dir: dir.to_string(),
                name: "New Material Function".into(),
                layer: false,
            });
            m.close();
        }
        if m.button(format!("{}  Sequence…", icons::FILM_STRIP))
            .clicked()
        {
            ui.dialog = Some(Dialog::NewSequence {
                dir: dir.to_string(),
                name: "New Sequence".into(),
            });
            m.close();
        }
        if m.button(format!("{}  Data Asset…", icons::LIST_BULLETS))
            .clicked()
        {
            ui.dialog = Some(super::dialogs::new_data_asset_in(dir));
            m.close();
        }
        if m.button(format!("{}  Animation Graph…", icons::GRAPH))
            .clicked()
        {
            ui.dialog = Some(super::dialogs::new_anim_graph(dir, "", None));
            m.close();
        }
    });
}

fn asset_context_menu(
    m: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    path: &str,
    is_dir: bool,
) {
    if is_dir {
        new_in_folder_menu(m, ui, path);
        m.separator();
    }
    if !is_dir {
        let k = kind_of(path);
        let open_label = match k {
            AssetKind::Script => Some("Edit"),
            AssetKind::Scene => Some("Open scene"),
            AssetKind::Prefab => Some("Edit prefab"),
            AssetKind::AnimGraph | AssetKind::MaterialGraph => Some("Edit graph"),
            AssetKind::Model => Some("Place in scene"),
            AssetKind::Hdri => Some("Use as sky"),
            AssetKind::Image | AssetKind::Lut => Some("Show in inspector"),
            AssetKind::Audio => Some("Add to scene"),
            _ => None,
        };
        if let Some(l) = open_label
            && m.button(format!("{}  {l}", icons::ARROW_SQUARE_IN))
                .clicked()
        {
            open_asset(core, ui, path);
            m.close();
        }
        // With an external code editor set, the built-in one stays a click
        // away (the debugger's breakpoints live there).
        if k == AssetKind::Script
            && ui.prefs.external_editor.enabled
            && m.button(format!(
                "{}  Edit in Ember's script editor",
                icons::FILE_CODE
            ))
            .clicked()
        {
            super::script_editor::open(core, ui, path);
            m.close();
        }
        if k == AssetKind::Prefab {
            if m.button(format!("{}  Place in scene", icons::ARROW_SQUARE_IN))
                .clicked()
            {
                commands::drop_asset(core, ui, path, None, None);
                m.close();
            }
            if m.button(format!("{}  Create variant", icons::PACKAGE))
                .on_hover_text("A new prefab that inherits everything from this one: change the variant freely, and later edits of this prefab still reach it and its instances")
                .clicked()
            {
                create_prefab_variant(core, ui, path);
                m.close();
            }
            if m.button(format!(
                "{}  Select instances in scene",
                icons::SELECTION_ALL
            ))
            .clicked()
            {
                match core.prefab_instances(path) {
                    Ok(list) => {
                        let ids: Vec<_> = list.into_iter().map(|(id, _)| id).collect();
                        let n = ids.len();
                        core.selection.set_many(ids);
                        ui.status(format!("{n} instance(s) of {path} selected"));
                    }
                    Err(e) => ui.error(e.to_string()),
                }
                m.close();
            }
        }
        if k == AssetKind::Model {
            model_context_items(m, core, ui, path);
        }
        if k == AssetKind::MaterialGraph
            && m.button(format!("{}  Create Material", icons::PALETTE))
                .on_hover_text("A material asset using this graph, with the graph's parameters exposed to material instances")
                .clicked()
        {
            match core.create_material_from_graph(path, None) {
                Ok(p) => {
                    ui.status(format!("Created {p}"));
                    refresh(core, ui, true);
                    open_material(core, ui, &p);
                }
                Err(e) => ui.error(e.to_string()),
            }
            m.close();
        }
        if k == AssetKind::Material
            && m.button(format!("{}  Create material instance", icons::LINK))
                .on_hover_text("A new material that inherits every value from this one until you change it on the instance: retune this material and every instance follows")
                .clicked()
        {
            create_material_instance(core, ui, path);
            m.close();
        }
        if k == AssetKind::Hdri
            && m.button(format!("{}  Light previews with this sky", icons::SUN))
                .on_hover_text("Material and model thumbnails and the material inspector use this sky (the Sun menu above the files switches back)")
                .clicked()
        {
            set_preview_environment(core, ui, PreviewEnvironment::Hdri(path.to_string()));
            m.close();
        }
        if k == AssetKind::Script
            && let Some(id) = core.selection.primary()
            && m.button(format!(
                "{}  Attach to {}",
                icons::LINK,
                core.active_world().name(id)
            ))
            .clicked()
        {
            commands::attach_script(core, ui, id, path);
            m.close();
        }
    }
    super::asset_tools::context_items(m, core, ui, path);
    if m.button(format!("{}  Rename…", icons::PENCIL_SIMPLE))
        .clicked()
    {
        ui.dialog = Some(Dialog::RenameAsset {
            from: path.to_string(),
            to: file_name(path).to_string(),
        });
        m.close();
    }
    if m.button(format!("{}  Copy path", icons::COPY)).clicked() {
        m.ctx().copy_text(path.to_string());
        m.close();
    }
    m.separator();
    if m.button(RichText::new(format!("{}  Delete…", icons::TRASH)).color(PALETTE.error))
        .clicked()
    {
        super::asset_tools::request_delete(core, ui, path);
        m.close();
    }
}

/// How a preview environment reads in menus.
pub fn preview_environment_label(env: &PreviewEnvironment) -> String {
    match env {
        PreviewEnvironment::Scene => "Scene lighting".into(),
        PreviewEnvironment::Studio => "Studio".into(),
        PreviewEnvironment::Sky(p) => format!("{} sky", p.label()),
        PreviewEnvironment::Hdri(path) => file_name(path).to_string(),
    }
}

/// The lightings previews can use: the studio, the scene, the built-in skies, then every
/// `.hdr` sky in `files`.
pub fn preview_environment_choices(files: &[String]) -> Vec<PreviewEnvironment> {
    let mut out = vec![PreviewEnvironment::Studio, PreviewEnvironment::Scene];
    out.extend(
        crate::core::viewport::PREVIEW_SKIES
            .into_iter()
            .map(PreviewEnvironment::Sky),
    );
    out.extend(
        files
            .iter()
            .filter(|f| kind_of(f) == AssetKind::Hdri)
            .map(|f| PreviewEnvironment::Hdri(f.clone())),
    );
    out
}

/// Lights material and model previews with `env` (they render again).
pub fn set_preview_environment(core: &mut EditorCore, ui: &mut UiState, env: PreviewEnvironment) {
    let label = preview_environment_label(&env);
    match core.set_preview_environment(env) {
        Ok(()) => ui.status(format!("Previews lit by: {label}")),
        Err(e) => ui.error(e.to_string()),
    }
}

/// The preview lighting menu (asset browser toolbar, material inspector and material
/// graph previews): one choice for every preview.
pub fn preview_lighting_menu(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    m.label(RichText::new("Light material and model previews with").color(PALETTE.text_dim));
    let current = core.preview_environment().clone();
    let mut last_group = 0;
    for env in preview_environment_choices(&ui.assets.files) {
        let group = match &env {
            PreviewEnvironment::Studio | PreviewEnvironment::Scene => 0,
            PreviewEnvironment::Sky(_) => 1,
            PreviewEnvironment::Hdri(_) => 2,
        };
        if group != last_group {
            m.separator();
            last_group = group;
        }
        let hint = match &env {
            PreviewEnvironment::Scene => {
                "The open scene's sky, ambient light, exposure and sun: what placing the asset shows"
            }
            PreviewEnvironment::Studio => {
                "A neutral grey sky and a white key light (the default): materials look the same whatever the scene's mood"
            }
            PreviewEnvironment::Sky(_) => "A built-in outdoor sky with its sun and exposure",
            PreviewEnvironment::Hdri(_) => "This sky with the studio key light",
        };
        if m.selectable_label(current == env, preview_environment_label(&env))
            .on_hover_text(hint)
            .clicked()
        {
            set_preview_environment(core, ui, env);
            m.close();
        }
    }
}

/// A compact "lit by" button under a material preview that opens [`preview_lighting_menu`]
/// (Unreal's material editor and Blender's material preview have the same switch).
pub fn preview_lighting_button(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let label = preview_environment_label(core.preview_environment());
    u.menu_button(
        RichText::new(format!("{}  {label}", icons::SUN)).small(),
        |m| preview_lighting_menu(m, core, ui),
    )
    .response
    .on_hover_text(
        "How previews are lit: a neutral studio by default, or the open scene, a built-in sky or one of the project's HDRIs",
    );
}

/// Creates a material instance of `parent` next to it and opens it in the inspector.
pub fn create_material_instance(core: &mut EditorCore, ui: &mut UiState, parent: &str) {
    match core.create_material_instance(parent, None) {
        Ok(path) => {
            refresh(core, ui, true);
            open_material(core, ui, &path);
            ui.status(format!("Created {path}, an instance of {parent}"));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// Creates a variant of the prefab at `base` next to it and selects the new
/// file (Assets context menu).
pub fn create_prefab_variant(core: &mut EditorCore, ui: &mut UiState, base: &str) {
    match core.create_prefab_variant(base, None) {
        Ok(path) => {
            refresh(core, ui, true);
            reveal(ui, &path);
            ui.status(format!(
                "Created {path}, a variant of {base}: edit it freely; changes to {base} still reach it"
            ));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// Material and import entries of a model's context menu.
fn model_context_items(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    if m.button(format!("{}  Create animation graph…", icons::GRAPH))
        .on_hover_text("A state machine for this model's clips, with a locomotion blend space when it has walk and run clips")
        .clicked()
    {
        ui.dialog = Some(super::dialogs::new_anim_graph(
            &super::dialogs::default_anim_graph_dir(parent_dir(path), &ui.assets.dirs),
            path,
            None,
        ));
        m.close();
    }
    if m.button(format!("{}  Extract materials", icons::PALETTE))
        .on_hover_text(
            "Write the model's materials as .material.ron assets (textures as PNG files next to the model) and make them the model's materials: every instance, in every scene, uses them",
        )
        .clicked()
    {
        super::material_ui::extract_materials(core, ui, path, None);
        m.close();
    }
    if m.button(format!("{}  Import settings…", icons::SLIDERS_HORIZONTAL))
        .on_hover_text("Scale, up axis and size check, the materials every instance uses, colliders, and geometry (normals, tangents, optimisation, levels of detail)")
        .clicked()
    {
        super::import_dialog::open_settings(core, ui, path);
        m.close();
    }
    if m.button(format!("{}  Split into separate models", icons::STACK))
        .on_hover_text("One prefab per top-level object of the file (a kit of vehicles or props authored at the origin), in a <model>_parts folder")
        .clicked()
    {
        super::import_dialog::split_model(core, ui, path);
        m.close();
    }
}

fn tile_widget(
    u: &mut Ui,
    ui: &mut UiState,
    core: &mut EditorCore,
    path: &str,
    is_dir: bool,
    tile: f32,
    thumbs: &mut Thumbnails,
) -> egui::Response {
    let size = egui::vec2(tile, tile + 30.0);
    let (rect, resp) = u.allocate_exact_size(size, Sense::click_and_drag());
    let selected = ui.assets.selected.as_deref() == Some(path);
    let p = u.painter_at(rect);
    if selected {
        p.rect(
            rect,
            CornerRadius::same(6),
            PALETTE.accent_bg,
            Stroke::new(1.0, PALETTE.accent),
            egui::StrokeKind::Inside,
        );
    } else if resp.hovered() {
        p.rect_filled(rect, CornerRadius::same(6), PALETTE.bg_hover);
    }
    let img_rect = egui::Rect::from_min_size(
        rect.min + egui::vec2(6.0, 6.0),
        egui::vec2(tile - 12.0, tile - 12.0),
    );
    let kind = if is_dir {
        AssetKind::Other
    } else {
        kind_of(path)
    };
    let (icon, color, label) = if is_dir {
        (icons::FOLDER, Color32::from_rgb(0xd8, 0xb4, 0x6a), "Folder")
    } else {
        kind_style(kind)
    };
    if let Some(tex) = (!is_dir)
        .then(|| thumbnail(u, core, &mut ui.previews, thumbs, path))
        .flatten()
    {
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        p.rect_filled(img_rect, CornerRadius::same(4), PALETTE.bg_deep);
        p.image(tex, img_rect.shrink(2.0), uv, Color32::WHITE);
    } else {
        p.rect_filled(img_rect, CornerRadius::same(6), color.gamma_multiply(0.14));
        p.text(
            img_rect.center(),
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional((tile * 0.38).clamp(18.0, 54.0)),
            color,
        );
    }
    let name = file_name(path);
    // Two rows at most; longer names end in "…" (the tooltip has the path).
    let galley = widgets::clipped_galley(
        &p,
        name,
        FontId::proportional(11.5),
        PALETTE.text,
        tile - 4.0,
        2,
    );
    let text_pos = egui::pos2(
        rect.center().x - galley.size().x.min(tile - 4.0) / 2.0,
        img_rect.max.y + 4.0,
    );
    p.with_clip_rect(egui::Rect::from_min_max(
        egui::pos2(rect.min.x, img_rect.max.y),
        rect.max,
    ))
    .galley(text_pos, galley, PALETTE.text);
    let resp = resp.on_hover_text(format!(
        "{path}\n{label}\n{}",
        if is_dir {
            "Double-click to open"
        } else {
            open_hint(kind)
        }
    ));
    let previewed = kind == AssetKind::Audio
        && !is_dir
        && (resp.contains_pointer() || super::asset_tools::is_previewing(core, path))
        && {
            let s = (tile * 0.3).clamp(18.0, 30.0);
            let r = egui::Rect::from_min_size(
                img_rect.right_bottom() - egui::vec2(s + 4.0, s + 4.0),
                egui::vec2(s, s),
            );
            super::asset_tools::preview_button(u, core, ui, r, path)
        };
    if resp.clicked() && !previewed {
        ui.assets.selected = Some(path.to_string());
        if !is_dir {
            match kind {
                AssetKind::Material => open_material(core, ui, path),
                AssetKind::Image | AssetKind::Hdri | AssetKind::Lut => open_image(core, ui, path),
                AssetKind::Data => open_data(core, ui, path),
                _ => {}
            }
        }
    }
    begin_drag(&resp, ui, path, is_dir);
    resp.context_menu(|m| asset_context_menu(m, core, ui, path, is_dir));
    resp
}

fn list_row(
    u: &mut Ui,
    ui: &mut UiState,
    core: &mut EditorCore,
    path: &str,
    is_dir: bool,
    _thumbs: &mut Thumbnails,
) -> egui::Response {
    let (rect, resp) = u.allocate_exact_size(
        egui::vec2(u.available_width(), 22.0),
        Sense::click_and_drag(),
    );
    let selected = ui.assets.selected.as_deref() == Some(path);
    if selected {
        u.painter()
            .rect_filled(rect, CornerRadius::same(3), PALETTE.accent_bg);
    } else if resp.hovered() {
        u.painter()
            .rect_filled(rect, CornerRadius::same(3), PALETTE.bg_hover);
    }
    let kind = kind_of(path);
    let (icon, color, label) = if is_dir {
        (icons::FOLDER, Color32::from_rgb(0xd8, 0xb4, 0x6a), "Folder")
    } else {
        kind_style(kind)
    };
    let shown = if ui.assets.filter.is_empty() {
        file_name(path).to_string()
    } else {
        path.to_string()
    };
    u.painter().text(
        rect.left_center() + egui::vec2(6.0, 0.0),
        Align2::LEFT_CENTER,
        icon,
        FontId::proportional(14.0),
        color,
    );
    u.painter().text(
        rect.left_center() + egui::vec2(28.0, 0.0),
        Align2::LEFT_CENTER,
        shown,
        FontId::proportional(12.5),
        PALETTE.text,
    );
    let label_x = u.painter().text(
        rect.right_center() - egui::vec2(8.0, 0.0),
        Align2::RIGHT_CENTER,
        label,
        FontId::proportional(11.0),
        PALETTE.text_faint,
    );
    let resp = resp.on_hover_text(if is_dir {
        "Double-click to open"
    } else {
        open_hint(kind)
    });
    let previewed = kind == AssetKind::Audio
        && !is_dir
        && (resp.contains_pointer() || super::asset_tools::is_previewing(core, path))
        && {
            let r = egui::Rect::from_center_size(
                egui::pos2(label_x.left() - 14.0, rect.center().y),
                egui::vec2(18.0, 18.0),
            );
            super::asset_tools::preview_button(u, core, ui, r, path)
        };
    if resp.clicked() && !previewed {
        ui.assets.selected = Some(path.to_string());
        if !is_dir {
            match kind {
                AssetKind::Material => open_material(core, ui, path),
                AssetKind::Image | AssetKind::Hdri | AssetKind::Lut => open_image(core, ui, path),
                AssetKind::Data => open_data(core, ui, path),
                _ => {}
            }
        }
    }
    begin_drag(&resp, ui, path, is_dir);
    resp.context_menu(|m| asset_context_menu(m, core, ui, path, is_dir));
    resp
}

/// Draws the floating preview of an asset being dragged.
pub fn drag_preview(ctx: &egui::Context, ui: &UiState) {
    let Some(path) = &ui.dragging_asset else {
        return;
    };
    let Some(p) = ctx.pointer_latest_pos() else {
        return;
    };
    let (icon, color, _) = kind_style(kind_of(path));
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("asset_drag"),
    ));
    let text = format!("{icon}  {}", file_name(path));
    let galley = painter.layout_no_wrap(text, FontId::proportional(12.5), Color32::WHITE);
    let rect = egui::Rect::from_min_size(
        p + egui::vec2(14.0, 8.0),
        galley.size() + egui::vec2(14.0, 8.0),
    );
    painter.rect(
        rect,
        CornerRadius::same(5),
        PALETTE.bg_raised,
        Stroke::new(1.0, color),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + egui::vec2(7.0, 4.0), galley, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind_of("scripts/a.spk"), AssetKind::Script);
        assert_eq!(kind_of("s/m.scene.ron"), AssetKind::Scene);
        assert_eq!(kind_of("p/c.prefab.ron"), AssetKind::Prefab);
        assert_eq!(kind_of("effects/fire.vfx.ron"), AssetKind::Effect);
        assert_eq!(kind_of("m/x.GLB"), AssetKind::Model);
        assert_eq!(kind_of("t/a.jpeg"), AssetKind::Image);
        assert_eq!(kind_of("sky.hdr"), AssetKind::Hdri);
        assert_eq!(kind_of("grading/Warm.CUBE"), AssetKind::Lut);
        assert_eq!(kind_of("a/b.ogg"), AssetKind::Audio);
        assert_eq!(kind_of("readme.txt"), AssetKind::Other);
        assert_eq!(kind_of("m/Rust.Material.RON"), AssetKind::Material);
    }

    #[test]
    fn path_helpers() {
        assert_eq!(parent_dir("a/b/c.png"), "a/b");
        assert_eq!(parent_dir("c.png"), "");
        assert_eq!(file_name("a/b/c.png"), "c.png");
    }

    #[test]
    fn refresh_lists_files_and_empty_folders() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.create_folder("art/empty").unwrap();
        std::fs::write(dir.path().join("art/m.glb.import.ron"), "(scale: 2.0)").unwrap();
        let mut ui = UiState::default();
        refresh(&core, &mut ui, true);
        assert!(ui.assets.files.iter().any(|f| f.ends_with(".scene.ron")));
        assert!(ui.assets.dirs.contains(&"art/empty".to_string()));
        assert!(!ui.assets.files.iter().any(|f| f.starts_with(".ember")));
        assert!(
            !ui.assets.files.iter().any(|f| f.ends_with(".import.ron")),
            "import settings are edited through their model"
        );
    }

    #[test]
    fn preview_lighting_choices_and_thumbnail_invalidation() {
        let files = ["a.png", "skies/noon.hdr", "m.material.ron"].map(String::from);
        let choices = preview_environment_choices(&files);
        assert_eq!(choices[0], PreviewEnvironment::Studio, "the default first");
        assert_eq!(choices[1], PreviewEnvironment::Scene);
        assert_eq!(
            choices[2..6],
            crate::core::viewport::PREVIEW_SKIES.map(PreviewEnvironment::Sky)
        );
        assert_eq!(
            choices[6..],
            [PreviewEnvironment::Hdri("skies/noon.hdr".into())]
        );
        assert_eq!(preview_environment_label(&choices[6]), "noon.hdr");
        assert_eq!(preview_environment_label(&choices[4]), "Sunset sky");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sky.hdr"), b"#?RADIANCE").unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        set_preview_environment(
            &mut core,
            &mut ui,
            PreviewEnvironment::Hdri("sky.hdr".into()),
        );
        assert_eq!(
            core.preview_environment(),
            &PreviewEnvironment::Hdri("sky.hdr".into())
        );
        set_preview_environment(
            &mut core,
            &mut ui,
            PreviewEnvironment::Hdri("gone.hdr".into()),
        );
        assert_eq!(
            core.preview_environment(),
            &PreviewEnvironment::Hdri("sky.hdr".into()),
            "a missing sky is refused"
        );

        // Changed images lose their thumbnail; everything clears all of them.
        let mut thumbs = Thumbnails::default();
        thumbs.map.insert("a.png".into(), None);
        thumbs.map.insert("b.png".into(), None);
        let mut changes = super::super::watcher::FileChanges::default();
        changes.paths.insert("a.png".into());
        thumbs.forget(&changes);
        assert!(!thumbs.map.contains_key("a.png") && thumbs.map.contains_key("b.png"));
        changes.everything = true;
        thumbs.forget(&changes);
        assert!(thumbs.map.is_empty());
    }
}
