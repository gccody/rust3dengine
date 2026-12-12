//! File → Import: copying files from outside the project into it, with the options a model
//! needs (scale, up axis, material extraction).
//!
//! Users had no way to bring a model in except copying it into the project folder by hand,
//! and nowhere to say that a file was authored in centimetres or Z-up. The dialog collects
//! files (the system file dialog, typed paths, an in-app file browser, or files dragged onto
//! the window), shows the model options only when a model is among them, and runs
//! [`EditorCore::import_files`], which stores the model options as import settings so every
//! later placement applies them. A folder (dropped, or added from either browser) lists
//! every file below it, each removable, and imports with its layout kept. The system dialog
//! ([`super::native_dialog`]) opens with the dialog when the desktop has one; the built-in
//! browser stays next to it, the only one on a bare X session without a portal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use egui::{RichText, Ui};

use super::dialogs::{buttons, modal, modal_top};
use super::field_hints::MATERIAL_EXT;
use super::icons;
use super::native_dialog::{NativeDialogs, PickKind};
use super::reflect::{self, FieldCtx};
use super::state::{Dialog, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::{
    CollisionImport, EditorCore, ImportFileOverride, ImportOptions, ImportReport, MAX_IMPORT_FILES,
    ModelDimensions, ModelImportSettings, ModelMaterials, NormalsImport, TEXTURE_SIZES,
    TangentsImport, TextureCompression, UpAxis, collect_folder, file_dimensions, format_metres,
    is_model_path,
};

/// Whether a file is a model the model options apply to (`.obj` files become `.glb`).
fn is_model_file(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|p| is_model_path(p) || ember_runtime::renderer::obj_import::is_obj_path(p))
}

/// Entries listed per folder at most by the browser.
const MAX_LISTED: usize = 2000;

/// One entry of the in-app file browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowseEntry {
    /// File or folder name.
    pub name: String,
    /// Full path.
    pub path: PathBuf,
    /// Whether it is a folder.
    pub is_dir: bool,
}

/// State of the Import dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportDialog {
    /// Files to import (outside the project).
    pub files: Vec<PathBuf>,
    /// Folders added whole: their files keep the folder's layout.
    pub folders: Vec<PathBuf>,
    /// Folder shown by the browser.
    pub browse_dir: PathBuf,
    /// Cached listing of `browse_dir`.
    pub entries: Vec<BrowseEntry>,
    /// A typed file or folder path.
    pub path_entry: String,
    /// Project folder to import into ("" = a folder per file type).
    pub dest_dir: String,
    /// Uniform scale for models.
    pub scale: f32,
    /// Up axis of the models.
    pub up_axis: UpAxis,
    /// Extract the models' materials into material assets.
    pub extract_materials: bool,
    /// Extracted materials use the project's existing ones of the same name.
    pub reuse_materials: bool,
    /// Problem with the last added path.
    pub error: Option<String>,
    /// The authored size of each model file added (read when it is added).
    pub dimensions: Vec<(PathBuf, Result<ModelDimensions, String>)>,
    /// Models with settings of their own (scale, up axis, materials) instead of the
    /// batch's: a file listed here shows its own settings row, even before one is set.
    pub per_file: BTreeMap<PathBuf, ImportFileOverride>,
}

/// The user's home folder (where the browser starts without files).
fn home_dir() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Folders and files in `dir` (folders first, then by name; hidden entries skipped).
pub fn list_entries(dir: &Path) -> Vec<BrowseEntry> {
    let mut out: Vec<BrowseEntry> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .take(MAX_LISTED * 4)
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    if name.starts_with('.') {
                        return None;
                    }
                    let is_dir = e.file_type().ok()?.is_dir();
                    Some(BrowseEntry {
                        name,
                        path: e.path(),
                        is_dir,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out.truncate(MAX_LISTED);
    out
}

impl ImportDialog {
    /// A dialog importing `files` into `dest_dir` (browsing next to the first file).
    pub fn new(files: Vec<PathBuf>, dest_dir: &str) -> Self {
        let browse_dir = files
            .first()
            .and_then(|f| f.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(home_dir);
        let mut d = Self {
            files: Vec::new(),
            folders: Vec::new(),
            entries: list_entries(&browse_dir),
            browse_dir,
            path_entry: String::new(),
            dest_dir: dest_dir.to_string(),
            scale: 1.0,
            up_axis: UpAxis::Y,
            extract_materials: false,
            reuse_materials: true,
            error: None,
            dimensions: Vec::new(),
            per_file: BTreeMap::new(),
        };
        for f in files {
            d.add(f);
        }
        d
    }

    /// Adds a file, or every file below a folder (imported with the folder's layout).
    /// Duplicates are ignored.
    pub fn add(&mut self, path: PathBuf) {
        self.error = None;
        if path.is_dir() {
            self.add_folder(path);
            return;
        }
        self.add_file(path);
    }

    /// Adds every file below `dir` (hidden files and symbolic links skipped); the folder is
    /// browsed too.
    pub fn add_folder(&mut self, dir: PathBuf) {
        self.error = None;
        let room = MAX_IMPORT_FILES.saturating_sub(self.files.len());
        let (found, more) = collect_folder(&dir, room);
        if more {
            self.error = Some(format!(
                "{} holds too many files (at most {MAX_IMPORT_FILES} at once)",
                dir.display()
            ));
            return;
        }
        if found.is_empty() {
            self.error = Some(format!("{} holds no files to import", dir.display()));
            return;
        }
        for f in found {
            self.add_file(f);
        }
        if !self.folders.contains(&dir) {
            self.folders.push(dir.clone());
        }
        self.browse(dir);
    }

    /// How a file is listed: below its folder (`kit/textures/a.png`) or by its full path.
    pub fn label(&self, file: &Path) -> String {
        self.folders
            .iter()
            .filter(|r| file.starts_with(r))
            .max_by_key(|r| r.components().count())
            .and_then(|root| {
                let rel = file.strip_prefix(root.parent()?).ok()?;
                Some(rel.to_string_lossy().replace('\\', "/"))
            })
            .unwrap_or_else(|| {
                file.file_name().map_or_else(
                    || file.display().to_string(),
                    |n| n.to_string_lossy().into(),
                )
            })
    }

    fn add_file(&mut self, path: PathBuf) {
        if !path.is_file() {
            self.error = Some(format!("{} is not a file", path.display()));
            return;
        }
        if self.files.contains(&path) {
            return;
        }
        if self.files.len() >= MAX_IMPORT_FILES {
            self.error = Some(format!("at most {MAX_IMPORT_FILES} files at once"));
            return;
        }
        if path.to_str().is_some_and(is_model_path)
            && !self.dimensions.iter().any(|(p, _)| *p == path)
        {
            self.dimensions.push((path.clone(), file_dimensions(&path)));
        }
        self.files.push(path);
    }

    /// The models among the files with their authored size (when it could be read).
    pub fn model_sizes(&self) -> Vec<(&Path, &ModelDimensions)> {
        self.dimensions
            .iter()
            .filter(|(p, _)| self.files.contains(p))
            .filter_map(|(p, d)| d.as_ref().ok().map(|d| (p.as_path(), d)))
            .collect()
    }

    /// The settings `file` is imported with (the batch's, with its own exceptions), as the
    /// size check sees them.
    pub fn settings_for(&self, file: &Path) -> ModelImportSettings {
        let o = self.options().for_file(file);
        ModelImportSettings {
            scale: o.scale,
            up_axis: o.up_axis,
            ..ModelImportSettings::default()
        }
    }

    /// The scale every model with a suggestion at its settings agrees on (`None` when none
    /// needs one or they disagree). Models with their own scale are left out: the batch's
    /// scale does not apply to them.
    pub fn suggested_scale(&self) -> Option<f32> {
        let mut found: Option<f32> = None;
        for (path, d) in self.model_sizes() {
            if self.own_scale(path).is_some() {
                continue;
            }
            if let Some(s) = d.suggestion(&self.settings_for(path)) {
                match found {
                    Some(f) if (f - s.scale).abs() > 1e-6 => return None,
                    _ => found = Some(s.scale),
                }
            }
        }
        found
    }

    /// The scale `file` has of its own, if any.
    fn own_scale(&self, file: &Path) -> Option<f32> {
        self.per_file.get(file).and_then(|o| o.scale)
    }

    /// Gives every model whose size looks wrong its suggested scale as its own setting
    /// (models disagreeing on a scale each get theirs). Returns how many changed.
    pub fn apply_suggestions(&mut self) -> usize {
        let mut changes = Vec::new();
        for (path, d) in self.model_sizes() {
            if let Some(s) = d.suggestion(&self.settings_for(path)) {
                changes.push((path.to_path_buf(), s.scale));
            }
        }
        for (path, scale) in &changes {
            self.per_file.entry(path.clone()).or_default().scale = Some(*scale);
        }
        changes.len()
    }

    /// Removes the file at `index` (and its own settings).
    pub fn remove(&mut self, index: usize) {
        if index < self.files.len() {
            let f = self.files.remove(index);
            self.per_file.remove(&f);
        }
    }

    /// Adds the typed path.
    pub fn add_typed(&mut self) {
        let typed = self.path_entry.trim();
        if typed.is_empty() {
            return;
        }
        let path = PathBuf::from(typed);
        self.path_entry.clear();
        // A typed folder is browsed (its files can then be picked, or all added).
        if path.is_dir() {
            self.error = None;
            self.browse(path);
        } else {
            self.add(path);
        }
    }

    /// Shows `dir` in the browser.
    pub fn browse(&mut self, dir: PathBuf) {
        self.entries = list_entries(&dir);
        self.browse_dir = dir;
    }

    /// Whether a model is among the files (the model options apply).
    pub fn has_models(&self) -> bool {
        self.files.iter().any(|f| is_model_file(f))
    }

    /// The import options chosen.
    pub fn options(&self) -> ImportOptions {
        let (lo, hi) = ModelImportSettings::SCALE_RANGE;
        ImportOptions {
            dest_dir: Some(self.dest_dir.trim().to_string()).filter(|d| !d.is_empty()),
            scale: if self.scale.is_finite() {
                self.scale.clamp(lo, hi)
            } else {
                1.0
            },
            up_axis: self.up_axis,
            extract_materials: self.extract_materials,
            reuse_materials: self.reuse_materials,
            folders: self
                .folders
                .iter()
                .filter(|r| self.files.iter().any(|f| f.starts_with(r)))
                .cloned()
                .collect(),
            per_file: self
                .per_file
                .iter()
                .filter(|(f, o)| !o.is_empty() && self.files.contains(f))
                .map(|(f, o)| (f.clone(), *o))
                .collect(),
        }
    }
}

/// Where File › Import starts browsing: the folder imported from last when it
/// still exists, otherwise the project folder (never the home folder's recent
/// files, where the system dialog lands without a start folder).
#[must_use]
pub fn start_dir(last: Option<&Path>, project_dir: &Path) -> PathBuf {
    match last {
        Some(dir) if dir.is_dir() => dir.to_path_buf(),
        _ => project_dir
            .canonicalize()
            .unwrap_or_else(|_| project_dir.to_path_buf()),
    }
}

/// Runs the import and reports it. Returns the imported files.
pub fn run_import(
    core: &mut EditorCore,
    ui: &mut UiState,
    files: &[PathBuf],
    options: &ImportOptions,
) -> Option<ImportReport> {
    let r = core.import_files(files, options);
    let report = ui.report(r, |rep| {
        let mut msg = format!("Imported {} file(s)", rep.imported.len());
        if !rep.materials.is_empty() {
            msg.push_str(&format!(", {} material(s)", rep.materials.len()));
        }
        if !rep.reused_materials.is_empty() {
            msg.push_str(&format!(
                ", {} existing material(s) reused",
                rep.reused_materials.len()
            ));
        }
        msg
    })?;
    for w in &report.warnings {
        ui.toast(ember_runtime::LogLevel::Warn, w.clone());
    }
    super::assets::refresh(core, ui, true);
    if let Some(first) = report.imported.first() {
        super::assets::reveal(ui, first);
    }
    Some(report)
}

/// Imports files dragged onto the window: straight away into the browsed folder, or through
/// the dialog when a model is among them (so its scale and axis can be set).
pub fn import_dropped(core: &mut EditorCore, ui: &mut UiState, files: Vec<PathBuf>) {
    if files.is_empty() {
        return;
    }
    if let Some(Dialog::Import(d)) = &mut ui.dialog {
        for f in files {
            d.add(f);
        }
        return;
    }
    let dest = ui.assets.dir.clone();
    let has_model = files.iter().any(|f| is_model_file(f));
    if has_model || files.iter().any(|f| f.is_dir()) {
        if ui.dialog.is_none() {
            ui.dialog = Some(Dialog::Import(Box::new(ImportDialog::new(files, &dest))));
        } else {
            ui.error("Close the open dialog before importing");
        }
        return;
    }
    let options = ImportOptions {
        dest_dir: Some(dest).filter(|d| !d.is_empty()),
        ..ImportOptions::default()
    };
    run_import(core, ui, &files, &options);
}

fn browser(u: &mut Ui, d: &mut ImportDialog) {
    let mut go: Option<PathBuf> = None;
    let mut pick: Option<PathBuf> = None;
    let mut add_all = false;
    u.horizontal(|u| {
        if widgets::icon_button(u, icons::ARROW_UP, "Parent folder").clicked()
            && let Some(p) = d.browse_dir.parent()
        {
            go = Some(p.to_path_buf());
        }
        if widgets::icon_button(u, icons::HOUSE, "Home folder").clicked() {
            go = Some(home_dir());
        }
        if widgets::icon_button(
            u,
            icons::FOLDER_PLUS,
            "Add every file in this folder (its layout is kept)",
        )
        .clicked()
        {
            add_all = true;
        }
        u.add(
            egui::Label::new(
                RichText::new(d.browse_dir.display().to_string())
                    .monospace()
                    .color(PALETTE.text_dim),
            )
            .truncate(),
        );
    });
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(4)
        .inner_margin(egui::Margin::same(4))
        .show(u, |u| {
            // Shorter once files are listed: the list and its settings need the room.
            egui::ScrollArea::vertical()
                .id_salt("import_browser")
                .max_height(if d.files.is_empty() { 200.0 } else { 120.0 })
                .auto_shrink([false, false])
                .show(u, |u| {
                    if d.entries.is_empty() {
                        widgets::hint(u, "Empty folder");
                    }
                    for e in &d.entries {
                        let added = d.files.contains(&e.path);
                        let (icon, color) = if e.is_dir {
                            (icons::FOLDER, PALETTE.text_dim)
                        } else {
                            let kind = super::assets::kind_of(&e.name);
                            let (icon, color, _) = super::assets::kind_style(kind);
                            (icon, color)
                        };
                        let text = RichText::new(format!("{icon}  {}", e.name)).color(if added {
                            PALETTE.accent
                        } else {
                            color
                        });
                        let resp = u.selectable_label(added, text);
                        if e.is_dir && resp.double_clicked() || e.is_dir && resp.clicked() {
                            go = Some(e.path.clone());
                        } else if !e.is_dir && resp.clicked() {
                            pick = Some(e.path.clone());
                        }
                    }
                });
        });
    if let Some(dir) = go {
        d.browse(dir);
    }
    if add_all {
        d.add_folder(d.browse_dir.clone());
    }
    if let Some(p) = pick {
        if let Some(i) = d.files.iter().position(|f| *f == p) {
            d.remove(i);
        } else {
            d.add(p);
        }
    }
}

/// Adds the paths a system file dialog picked (the browser moves next to them).
pub fn add_picked(d: &mut ImportDialog, paths: Vec<PathBuf>) {
    if let Some(dir) = paths.first().and_then(|p| p.parent()) {
        d.browse(dir.to_path_buf());
    }
    for p in paths {
        d.add(p);
    }
}

/// The row that opens the system file dialog (when the desktop has one).
fn system_dialog_row(u: &mut Ui, d: &ImportDialog, dialogs: &mut NativeDialogs) {
    if !dialogs.available() {
        return;
    }
    u.horizontal(|u| {
        if dialogs.busy() {
            u.spinner();
            u.label(RichText::new("Waiting for the system file dialog…").color(PALETTE.text_dim));
            return;
        }
        if u.button(format!("{}  Choose files…", icons::FILE))
            .on_hover_text("Open the system file dialog")
            .clicked()
        {
            dialogs.request(PickKind::Files, &d.browse_dir);
        }
        if u.button(format!("{}  Choose a folder…", icons::FOLDER))
            .on_hover_text("Import a whole folder (its layout is kept)")
            .clicked()
        {
            dialogs.request(PickKind::Folder, &d.browse_dir);
        }
    });
}

/// Draws the dialog and imports when confirmed.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, mut d: ImportDialog) {
    if let Some(paths) = ui.native_dialogs.take_result() {
        add_picked(&mut d, paths);
    }
    if ui.native_dialogs.busy() {
        // Nothing else wakes the editor up when the dialog closes.
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    let dialogs = &mut ui.native_dialogs;
    // Title, buttons, margins and the gap above and below the dialog.
    let body_height = super::dialogs::body_max_height(ctx, 150.0 + 2.0 * super::dialogs::MODAL_TOP);
    let ((ok, cancel), esc) = modal_top(
        ctx,
        "import",
        "Import Files",
        icons::DOWNLOAD_SIMPLE,
        640.0,
        |u| {
            // Everything but the buttons scrolls, so Import stays on screen however many
            // files are listed (and on small screens).
            egui::ScrollArea::vertical()
                .id_salt("import_body")
                .max_height(body_height)
                .auto_shrink([false, true])
                .show(u, |u| import_body(u, &mut d, dialogs, core));
            let label = match d.files.len() {
                0 | 1 => "Import".to_string(),
                n => format!("Import {n} files"),
            };
            buttons(u, &label, !d.files.is_empty())
        },
    );
    if cancel || esc {
        ui.dialog = None;
        return;
    }
    if !ok {
        ui.dialog = Some(Dialog::Import(Box::new(d)));
        return;
    }
    ui.dialog = None;
    let options = d.options();
    // The next import starts where this one browsed.
    if ui.prefs.last_import_dir.as_ref() != Some(&d.browse_dir) {
        ui.prefs.last_import_dir = Some(d.browse_dir.clone());
        ui.prefs_dirty = true;
    }
    if run_import(core, ui, &d.files, &options).is_none() {
        // Keep the dialog open so the choice can be corrected.
        ui.dialog = Some(Dialog::Import(Box::new(d)));
    }
}

/// The scrolling body of the Import dialog: where files come from, the settings for the
/// whole batch, and the list of files with each model's size and its own settings.
fn import_body(u: &mut Ui, d: &mut ImportDialog, dialogs: &mut NativeDialogs, core: &EditorCore) {
    widgets::hint(
        u,
        if dialogs.available() {
            "Copies files into the project. Choose files in the system dialog, click files below to add them (or add a whole folder), type a path, or drag files and folders onto the editor window. OBJ models are converted to glTF."
        } else {
            "Copies files into the project. Click files below to add them (or add a whole folder), type a path, or drag files and folders onto the editor window. OBJ models are converted to glTF."
        },
    );
    u.add_space(4.0);
    system_dialog_row(u, d, dialogs);
    browser(u, d);
    u.horizontal(|u| {
        let resp = u.add(
            egui::TextEdit::singleline(&mut d.path_entry)
                .hint_text("/path/to/model.glb")
                .desired_width(u.available_width() - 70.0),
        );
        // Enter adds the typed path; it must not also confirm the dialog.
        let enter = resp.lost_focus()
            && u.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        if u.button("Add").clicked() || enter {
            d.add_typed();
        }
    });
    if let Some(e) = &d.error {
        u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
    }
    u.separator();
    super::dialogs::folder_row(
        u,
        "Into folder",
        "Project folder to copy into. Empty: a folder per type (assets/models, assets/materials, assets/textures, …).",
        &mut d.dest_dir,
        "a folder per type",
        || core.asset_dirs(),
    );
    if d.has_models() {
        batch_model_rows(u, d);
    }
    u.add_space(4.0);
    file_rows(u, d);
}

/// The model settings for the whole batch, and the suggested-scale shortcuts.
fn batch_model_rows(u: &mut Ui, d: &mut ImportDialog) {
    let models = d.files.iter().filter(|f| is_model_file(f)).count();
    u.label(
        RichText::new(format!(
            "{}  Settings for all models ({models})",
            icons::CUBE_TRANSPARENT
        ))
        .color(PALETTE.text_dim),
    )
    .on_hover_text("Every model uses these unless it has settings of its own (the gear next to it in the list below).");
    widgets::row_with_tip(
        u,
        "Scale",
        Some(
            "Import scale of the models (part of the asset: every instance has this size): 0.01 for files in centimetres, 0.0254 for inches.",
        ),
        |u| widgets::drag_f32(u, &mut d.scale, 0.01, 0.0001..=10000.0),
    );
    let mut axis = usize::from(d.up_axis == UpAxis::Z);
    if widgets::combo_row(
        u,
        "Up axis",
        ("import_up", 0u64),
        &mut axis,
        &["Y up (glTF)", "Z up (CAD, some exporters)"],
    ) {
        d.up_axis = if axis == 1 { UpAxis::Z } else { UpAxis::Y };
    }
    widgets::row_with_tip(
        u,
        "Extract materials",
        Some(
            "Write the models' materials as .material.ron assets (textures as PNG files) so they can be edited; placed instances use them.",
        ),
        |u| u.checkbox(&mut d.extract_materials, ""),
    );
    let extracting = d.extract_materials
        || d.per_file
            .values()
            .any(|o| o.extract_materials == Some(true));
    widgets::row_with_tip(
        u,
        "Use existing materials",
        Some(
            "A model material named like one the project already has (Stone, M_Brick…) uses that material, with your edits, instead of a new copy: a kit of models sharing materials imports them once. Exporter defaults (Material.001, lambert1…) are shared only when identical. Untick to always write new copies.",
        ),
        |u| {
            u.add_enabled(
                extracting,
                egui::Checkbox::without_text(&mut d.reuse_materials),
            )
        },
    );
    let flagged = d
        .model_sizes()
        .iter()
        .filter(|(p, dims)| dims.suggestion(&d.settings_for(p)).is_some())
        .count();
    if flagged > 0 {
        u.horizontal_wrapped(|u| {
            u.label(
                RichText::new(format!(
                    "{}  {flagged} model(s) look the wrong size",
                    icons::WARNING
                ))
                .color(PALETTE.warning),
            );
            if let Some(scale) = d.suggested_scale()
                && u.button(format!("Use {} for all", trim_scale(scale)))
                    .on_hover_text("Set the batch's scale to the suggestion every flagged model agrees on")
                    .clicked()
            {
                d.scale = scale;
            }
            if u.button("Fix each model's scale")
                .on_hover_text("Give each flagged model its suggested scale as its own setting (they may differ)")
                .clicked()
            {
                d.apply_suggestions();
            }
        });
    }
    widgets::hint(
        u,
        "Change these later with Import settings… in the model's context menu.",
    );
}

/// The files being imported: removable, each model with its size at the settings it
/// imports with, its size check, and (behind the gear) settings of its own.
fn file_rows(u: &mut Ui, d: &mut ImportDialog) {
    let mut remove = None;
    let mut clear = false;
    u.horizontal(|u| {
        u.label(
            RichText::new(format!("{} file(s) to import", d.files.len())).color(PALETTE.text_dim),
        );
        if d.files.len() > 1
            && u.small_button("Clear")
                .on_hover_text("Remove every file from the list")
                .clicked()
        {
            clear = true;
        }
    });
    let files = d.files.clone();
    for (i, f) in files.iter().enumerate() {
        let model = is_model_file(f);
        let dims = d
            .dimensions
            .iter()
            .find(|(p, _)| p == f)
            .and_then(|(_, r)| r.as_ref().ok())
            .cloned();
        let settings = d.settings_for(f);
        u.horizontal(|u| {
            if widgets::icon_button(u, icons::X, "Remove").clicked() {
                remove = Some(i);
            }
            let name = d.label(f);
            let kind = super::assets::kind_of(&name);
            let (icon, color, _) = super::assets::kind_style(kind);
            u.label(RichText::new(icon).color(color));
            u.add(egui::Label::new(RichText::new(&name).color(PALETTE.text)).truncate())
                .on_hover_text(f.display().to_string());
            if let Some(dims) = &dims {
                let size = dims.size(&settings);
                u.label(
                    RichText::new(format!(
                        "{} × {} × {}",
                        format_metres(size.x),
                        format_metres(size.y),
                        format_metres(size.z)
                    ))
                    .color(PALETTE.text_faint),
                );
                if dims.stacked() {
                    u.label(RichText::new(icons::STACK).color(PALETTE.text_faint))
                        .on_hover_text(format!("{} separate parts at the origin: after importing, split it into one prefab per part with Import settings… → Split into separate models.", dims.parts.len()));
                }
            }
            if model {
                let own = d.per_file.contains_key(f);
                // A fixed height: a right-to-left layout would claim the rest of the body.
                let size = egui::vec2(u.available_width(), 20.0);
                u.allocate_ui_with_layout(size, egui::Layout::right_to_left(egui::Align::Center), |u| {
                    let tip = if own {
                        "Use the settings for all models again"
                    } else {
                        "Give this model its own scale, up axis or material extraction"
                    };
                    if u.selectable_label(own, RichText::new(icons::GEAR).color(if own { PALETTE.accent } else { PALETTE.text_dim }))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        if own {
                            d.per_file.remove(f);
                        } else {
                            d.per_file.insert(f.clone(), ImportFileOverride::default());
                        }
                    }
                });
            }
        });
        if let Some(dims) = &dims
            && let Some(s) = dims.suggestion(&settings)
        {
            u.horizontal_wrapped(|u| {
                u.add_space(24.0);
                u.label(
                    RichText::new(format!(
                        "{}  {}",
                        if s.severe {
                            icons::WARNING
                        } else {
                            icons::INFO
                        },
                        s.message
                    ))
                    .color(if s.severe {
                        PALETTE.warning
                    } else {
                        PALETTE.text_dim
                    }),
                );
                if u.button(format!("Use {}", trim_scale(s.scale)))
                    .on_hover_text("Give this model the suggested scale (the others keep theirs)")
                    .clicked()
                {
                    d.per_file.entry(f.clone()).or_default().scale = Some(s.scale);
                }
            });
        }
        if let Some(o) = d.per_file.get_mut(f) {
            own_settings_rows(u, i, o, d.scale, d.up_axis, d.extract_materials);
        }
    }
    if clear {
        d.files.clear();
        d.per_file.clear();
    }
    if let Some(i) = remove {
        d.remove(i);
    }
}

/// One model's own settings: each either the batch's (unticked, shown faintly) or its own.
fn own_settings_rows(
    u: &mut Ui,
    index: usize,
    o: &mut ImportFileOverride,
    scale: f32,
    up_axis: UpAxis,
    extract: bool,
) {
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(24, 4))
        .show(u, |u| {
            u.horizontal(|u| {
                let mut on = o.scale.is_some();
                if u.checkbox(&mut on, "Scale")
                    .on_hover_text("Untick: the batch's scale")
                    .changed()
                {
                    o.scale = on.then_some(scale);
                }
                match &mut o.scale {
                    Some(v) => {
                        widgets::drag_f32(u, v, 0.01, 0.0001..=10000.0);
                    }
                    None => {
                        u.label(RichText::new(trim_scale(scale)).color(PALETTE.text_faint));
                    }
                }
                u.add_space(8.0);
                let mut on = o.up_axis.is_some();
                if u.checkbox(&mut on, "Up")
                    .on_hover_text("Untick: the batch's up axis")
                    .changed()
                {
                    o.up_axis = on.then_some(up_axis);
                }
                let current = o.up_axis.unwrap_or(up_axis);
                u.add_enabled_ui(o.up_axis.is_some(), |u| {
                    egui::ComboBox::from_id_salt(("import_own_up", index))
                        .width(56.0)
                        .selected_text(if current == UpAxis::Z { "Z up" } else { "Y up" })
                        .show_ui(u, |u| {
                            if let Some(a) = &mut o.up_axis {
                                u.selectable_value(a, UpAxis::Y, "Y up");
                                u.selectable_value(a, UpAxis::Z, "Z up");
                            }
                        });
                });
                u.add_space(8.0);
                let mut on = o.extract_materials.is_some();
                if u.checkbox(&mut on, "Materials")
                    .on_hover_text("Untick: the batch's Extract materials")
                    .changed()
                {
                    o.extract_materials = on.then_some(extract);
                }
                if let Some(e) = &mut o.extract_materials {
                    u.checkbox(e, "extract");
                } else {
                    u.label(
                        RichText::new(if extract { "extract" } else { "keep" })
                            .color(PALETTE.text_faint),
                    );
                }
            });
        });
}

/// What generated levels of detail keep, e.g. "LOD1 50% · LOD2 25% of the triangles".
pub fn lod_summary(count: u32, reduction: f32) -> String {
    let (lo, hi) = ModelImportSettings::LOD_REDUCTION_RANGE;
    let r = if reduction.is_finite() {
        reduction.clamp(lo, hi)
    } else {
        0.5
    };
    let levels: Vec<String> = (1..=count.min(4))
        .map(|i| format!("LOD{i} {:.0}%", r.powi(i as i32) * 100.0))
        .collect();
    if levels.is_empty() {
        "No generated levels".to_string()
    } else {
        format!("{} of the triangles", levels.join(" · "))
    }
}

/// State of the Import settings dialog of one model.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportSettingsDialog {
    /// The model.
    pub model: String,
    /// The settings being edited.
    pub settings: ModelImportSettings,
    /// The model's size and parts as authored (`Err`: why they are unknown).
    pub dimensions: Result<ModelDimensions, String>,
    /// The model's materials (slot names and keys), when they can be read.
    pub materials: Option<std::sync::Arc<ModelMaterials>>,
    /// The material asset of each glTF material (the remap being edited), by index.
    pub remap: Vec<Option<String>>,
    /// How the model's bones match each model it borrows animations from.
    pub retarget: super::import_animations::Reports,
}

impl ImportSettingsDialog {
    /// The dialog for `model` with `settings`.
    pub fn new(core: &EditorCore, model: &str, settings: ModelImportSettings) -> Self {
        let materials = core.model_materials(model).ok();
        let remap = materials
            .as_ref()
            .map(|info| {
                let mut r = settings.extracted_materials(&info.keys);
                r.resize(info.keys.len(), None);
                r.truncate(info.keys.len());
                r
            })
            .unwrap_or_default();
        Self {
            model: model.to_string(),
            dimensions: core.model_dimensions(model).map_err(|e| e.to_string()),
            settings,
            materials,
            remap,
            retarget: Vec::new(),
        }
    }

    /// The settings to save: the edited ones with the material remap stored by key.
    pub fn settings_to_save(&self) -> ModelImportSettings {
        let mut s = self.settings.clone();
        if let Some(info) = &self.materials {
            if self.remap.iter().all(Option::is_none) {
                s.materials.clear();
                s.material_names.clear();
            } else {
                s.materials = self.remap.clone();
                s.material_names = info.keys.clone();
            }
        }
        s
    }
}

/// Opens the import settings of a model (reporting a broken settings file).
pub fn open_settings(core: &EditorCore, ui: &mut UiState, model: &str) {
    match core.model_import_settings(model) {
        Ok(settings) => {
            ui.dialog = Some(Dialog::ImportSettings(Box::new(ImportSettingsDialog::new(
                core, model, settings,
            ))));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// The size line of a model at `settings` and, when the size looks wrong, a button that
/// applies the suggested scale. Returns the scale to apply.
pub fn size_rows(
    u: &mut Ui,
    dims: &ModelDimensions,
    settings: &ModelImportSettings,
) -> Option<f32> {
    let size = dims.size(settings);
    widgets::row_with_tip(
        u,
        "Size",
        Some(
            "Width × height × depth in metres at this scale and up axis (glTF files are in metres; centimetre files come in 100 times too big).",
        ),
        |u| {
            u.label(
                RichText::new(format!(
                    "{} × {} × {}",
                    format_metres(size.x),
                    format_metres(size.y),
                    format_metres(size.z)
                ))
                .color(PALETTE.text),
            )
        },
    );
    let suggestion = dims.suggestion(settings)?;
    let mut apply = None;
    let color = if suggestion.severe {
        PALETTE.warning
    } else {
        PALETTE.text_dim
    };
    u.horizontal_wrapped(|u| {
        u.label(
            RichText::new(format!(
                "{}  {}",
                if suggestion.severe {
                    icons::WARNING
                } else {
                    icons::INFO
                },
                suggestion.message
            ))
            .color(color),
        );
        if u.button(format!("Use {}", trim_scale(suggestion.scale)))
            .on_hover_text("Set the import scale to the suggestion")
            .clicked()
        {
            apply = Some(suggestion.scale);
        }
    });
    apply
}

/// A scale without trailing zeros.
fn trim_scale(v: f32) -> String {
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Draws a model's import settings dialog and saves them when confirmed.
pub fn show_settings(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    mut d: ImportSettingsDialog,
) {
    super::import_animations::refresh(
        core,
        &d.model,
        &d.settings.animation_sources,
        &mut d.retarget,
    );
    let files = ui.assets.files.clone();
    let dragging = &mut ui.dragging_asset;
    let mut split = false;
    let ((ok, cancel), esc) = modal(
        ctx,
        "import_settings",
        "Import Settings",
        icons::CUBE_TRANSPARENT,
        480.0,
        |u| {
            u.label(RichText::new(&d.model).monospace().color(PALETTE.text));
            u.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("import_settings_scroll")
                .max_height((u.ctx().content_rect().height() - 220.0).max(200.0))
                .show(u, |u| {
                    settings_body(u, &mut d, &files, dragging, &mut split)
                });
            buttons(u, "Save", true)
        },
    );
    if split {
        split_model(core, ui, &d.model);
        ui.dialog = Some(Dialog::ImportSettings(Box::new(d)));
        return;
    }
    if cancel || esc {
        ui.dialog = None;
        return;
    }
    if !ok {
        ui.dialog = Some(Dialog::ImportSettings(Box::new(d)));
        return;
    }
    ui.dialog = None;
    let r = core.set_model_import_settings(&d.model, d.settings_to_save());
    ui.report(r, |_| format!("Saved the import settings of {}", d.model));
}

/// Splits a model into one prefab per top-level part and reveals them.
pub fn split_model(core: &mut EditorCore, ui: &mut UiState, model: &str) {
    let r = core.split_model(model, None);
    if let Some(prefabs) = ui.report(r, |p| {
        format!(
            "Split {} into {} prefab(s): drag them into the scene",
            model.rsplit('/').next().unwrap_or(model),
            p.len()
        )
    }) {
        super::assets::refresh(core, ui, true);
        if let Some(first) = prefabs.first() {
            super::assets::reveal(ui, first);
        }
    }
}

/// The scrolling body of the import settings dialog.
fn settings_body(
    u: &mut Ui,
    d: &mut ImportSettingsDialog,
    files: &[String],
    dragging: &mut Option<String>,
    split: &mut bool,
) {
    u.label(RichText::new("Placement").strong());
    widgets::row_with_tip(
        u,
        "Scale",
        Some(
            "Import scale of the model: part of the asset, so every instance (placed before or after) is this size with a scale of 1. 0.01 for files in centimetres, 0.0254 for inches.",
        ),
        |u| widgets::drag_f32(u, &mut d.settings.scale, 0.01, 0.0001..=10000.0),
    );
    let mut axis = usize::from(d.settings.up_axis == UpAxis::Z);
    if widgets::combo_row(
        u,
        "Up axis",
        ("settings_up", 0u64),
        &mut axis,
        &["Y up (glTF)", "Z up (CAD, some exporters)"],
    ) {
        d.settings.up_axis = if axis == 1 { UpAxis::Z } else { UpAxis::Y };
    }
    match &d.dimensions {
        Ok(dims) => {
            if let Some(scale) = size_rows(u, dims, &d.settings) {
                d.settings.scale = scale;
            }
            if dims.parts.len() > 1 {
                let names: Vec<&str> = dims.parts.iter().map(|p| p.name.as_str()).collect();
                let stacked = dims.stacked();
                widgets::row_with_tip(
                    u,
                    "Parts",
                    Some(
                        "Top-level objects of the file. A file holding separate models (a kit) can be split into one prefab per part.",
                    ),
                    |u| {
                        u.label(
                            RichText::new(format!("{}: {}", names.len(), names.join(", ")))
                                .color(PALETTE.text_faint),
                        )
                    },
                );
                if stacked {
                    u.label(
                                RichText::new(format!(
                                    "{}  These parts overlap at the origin: the file looks like a kit of separate models, which placed as one shows them stacked.",
                                    icons::INFO
                                ))
                                .color(PALETTE.warning),
                            );
                }
                if u.button(format!("{}  Split into separate models", icons::STACK))
                            .on_hover_text("Write one prefab per part into a <model>_parts folder next to the model; each can be placed on its own and keeps these import settings.")
                            .clicked()
                        {
                            *split = true;
                        }
            }
        }
        Err(e) => {
            widgets::hint(u, &format!("Size unknown: {e}"));
        }
    }
    widgets::hint(
        u,
        "Scale and up axis apply to every instance: saving resizes the ones already placed, in every scene.",
    );
    if let Some(info) = d.materials.clone()
        && !info.keys.is_empty()
    {
        u.add_space(6.0);
        u.label(RichText::new("Materials").strong());
        let mut ctx = FieldCtx {
            files,
            dragging_asset: dragging,
            dragging_entities: &mut None,
            entities: &[],
        };
        for (i, name) in info.names.iter().enumerate() {
            let Some(slot) = d.remap.get_mut(i) else {
                continue;
            };
            widgets::row_with_tip(
                u,
                name,
                Some(
                    "The material every instance of the model uses for this slot. Empty: the model's own material. An instance can still pick its own in its Material slots.",
                ),
                |u| {
                    reflect::asset_field(u, ("import_material", i), slot, &[MATERIAL_EXT], &mut ctx)
                },
            );
        }
        if d.remap.iter().any(Option::is_some)
            && u.small_button("Use the model's own materials")
                .on_hover_text("Clear every slot (the material files stay)")
                .clicked()
        {
            d.remap.iter_mut().for_each(|m| *m = None);
        }
        widgets::hint(
            u,
            "Applies to every instance in every scene, unless an instance overrides a slot.",
        );
    }
    u.add_space(6.0);
    let mut collision = CollisionImport::ALL
        .iter()
        .position(|c| *c == d.settings.collision)
        .unwrap_or(0);
    let names: Vec<&str> = CollisionImport::ALL.iter().map(|c| c.label()).collect();
    if widgets::combo_row(
        u,
        "Collision",
        ("settings_collision", 0u64),
        &mut collision,
        &names,
    ) {
        d.settings.collision = CollisionImport::ALL[collision];
    }
    widgets::hint(u, "Collision: added to instances placed from now on.");
    u.add_space(6.0);
    u.label(RichText::new("Geometry").strong());
    let mut normals = NormalsImport::ALL
        .iter()
        .position(|n| *n == d.settings.normals)
        .unwrap_or(0);
    let names: Vec<&str> = NormalsImport::ALL.iter().map(|n| n.label()).collect();
    if widgets::combo_row(
        u,
        "Normals",
        ("settings_normals", 0u64),
        &mut normals,
        &names,
    ) {
        d.settings.normals = NormalsImport::ALL[normals];
    }
    if d.settings.normals == NormalsImport::Smooth {
        widgets::row_with_tip(
            u,
            "Smoothing angle",
            Some("Faces meeting at a sharper angle keep a hard edge (degrees)."),
            |u| u.add(widgets::slider(&mut d.settings.smoothing_angle, 0.0..=180.0).suffix("°")),
        );
    }
    let mut generate = d.settings.tangents == TangentsImport::Generate;
    if widgets::bool_row(u, "Generate tangents", &mut generate) {
        d.settings.tangents = if generate {
            TangentsImport::Generate
        } else {
            TangentsImport::Import
        };
    }
    widgets::row_with_tip(
        u,
        "Optimize meshes",
        Some(
            "Merge duplicate vertices, drop degenerate triangles and reorder for the GPU's vertex cache.",
        ),
        |u| u.checkbox(&mut d.settings.optimize, ""),
    );
    let mut lods = d.settings.lod_count as usize;
    let lod_names = ["None", "1 level", "2 levels", "3 levels", "4 levels"];
    if widgets::combo_row(
        u,
        "Generate LODs",
        ("settings_lods", 0u64),
        &mut lods,
        &lod_names,
    ) {
        d.settings.lod_count = lods as u32;
    }
    if d.settings.lod_count > 0 {
        let (lo, hi) = ModelImportSettings::LOD_REDUCTION_RANGE;
        widgets::row_with_tip(
            u,
            "Triangles per level",
            Some("Each level keeps this share of the previous level's triangles."),
            |u| {
                let mut pct = d.settings.lod_reduction * 100.0;
                let r = u.add(widgets::slider(&mut pct, lo * 100.0..=hi * 100.0).suffix("%"));
                d.settings.lod_reduction = pct / 100.0;
                r
            },
        );
        widgets::hint(
            u,
            &lod_summary(d.settings.lod_count, d.settings.lod_reduction),
        );
    }
    widgets::hint(
        u,
        "Geometry: applies every time the model loads, so placed instances update too. Saving rewrites the levels of detail of its instances in the open scene and in the project's other scenes and prefabs. A big model is processed in the background (progress in the status bar).",
    );
    u.add_space(6.0);
    u.label(RichText::new("Textures").strong());
    let sizes: Vec<Option<u32>> = std::iter::once(None)
        .chain(TEXTURE_SIZES.iter().rev().copied().map(Some))
        .collect();
    let size_names: Vec<String> = sizes
        .iter()
        .map(|s| s.map_or("Original".to_string(), |s| format!("{s} px")))
        .collect();
    let size_refs: Vec<&str> = size_names.iter().map(String::as_str).collect();
    let mut size = sizes
        .iter()
        .position(|s| *s == d.settings.texture_max_size)
        .unwrap_or(0);
    if widgets::combo_row(
        u,
        "Max size",
        ("settings_texture_size", 0u64),
        &mut size,
        &size_refs,
    ) {
        d.settings.texture_max_size = sizes[size];
    }
    let mut comp = TextureCompression::ALL
        .iter()
        .position(|c| *c == d.settings.texture_compression)
        .unwrap_or(0);
    let comp_names: Vec<&str> = TextureCompression::ALL.iter().map(|c| c.label()).collect();
    if widgets::combo_row(
        u,
        "Compression",
        ("settings_texture_compression", 0u64),
        &mut comp,
        &comp_names,
    ) {
        d.settings.texture_compression = TextureCompression::ALL[comp];
    }
    widgets::hint(
        u,
        "Textures: the images embedded in the model (and images of a .gltf without import settings of their own). Their colour space follows the material slot; BC7 for colour and data, BC5 for normal maps.",
    );
    u.add_space(6.0);
    let mut ctx = FieldCtx {
        files,
        dragging_asset: dragging,
        dragging_entities: &mut None,
        entities: &[],
    };
    super::import_animations::rows(
        u,
        &d.model,
        &mut d.settings.animation_sources,
        &d.retarget,
        &mut ctx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// File → Import opens the system dialog (when there is one) and the files picked in
    /// it land in the Import dialog, whose browser moves next to them.
    #[test]
    fn import_takes_the_files_of_the_system_dialog() {
        use crate::gui::commands::{Command, run};
        use crate::gui::native_dialog::{NativeDialogs, PickKind};
        let dir = tempfile::tempdir().unwrap();
        let picked = vec![dir.path().join("a.glb"), dir.path().join("b.png")];
        for p in &picked {
            std::fs::write(p, b"x").unwrap();
        }
        let answer = picked.clone();
        let project = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(project.path(), true).unwrap();
        let mut ui = UiState {
            native_dialogs: NativeDialogs::with_opener(Box::new(move |kind, _dir, _parent| {
                assert_eq!(kind, PickKind::Files);
                let answer = answer.clone();
                Box::new(move || Some(answer))
            })),
            ..UiState::default()
        };
        let ctx = egui::Context::default();
        run(Command::Import, &ctx, &mut core, &mut ui);
        assert!(ui.native_dialogs.busy(), "the system dialog is requested");
        ui.native_dialogs.launch(None);
        ui.native_dialogs.wait();
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            let c = root.ctx().clone();
            let Some(Dialog::Import(d)) = ui.dialog.take() else {
                panic!("the Import dialog is open")
            };
            show(&c, &mut core, &mut ui, *d);
        });
        out.textures_delta.clear();
        let Some(Dialog::Import(d)) = &ui.dialog else {
            panic!("the Import dialog stays open")
        };
        assert_eq!(d.files, picked);
        assert_eq!(d.browse_dir, dir.path());
        assert!(d.has_models());
    }

    /// File › Import starts in the project folder, then where the last import
    /// browsed (the system dialog is asked for the same folder).
    #[test]
    fn import_starts_in_the_project_then_the_last_used_folder() {
        use crate::gui::commands::{Command, run};
        use crate::gui::native_dialog::NativeDialogs;
        use std::sync::{Arc, Mutex};
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let kit = outside.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        std::fs::write(kit.join("a.png"), b"png").unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let mut core = EditorCore::open(project.path(), true).unwrap();
        let mut ui = UiState {
            native_dialogs: NativeDialogs::with_opener(Box::new(move |_kind, dir, _parent| {
                seen.lock().unwrap().push(dir.to_path_buf());
                Box::new(|| None)
            })),
            ..UiState::default()
        };
        let ctx = egui::Context::default();
        let open = |core: &mut EditorCore, ui: &mut UiState| {
            run(Command::Import, &ctx, core, ui);
            ui.native_dialogs.launch(None);
            ui.native_dialogs.wait();
            ui.native_dialogs.take_result();
            match ui.dialog.take() {
                Some(Dialog::Import(d)) => *d,
                _ => panic!("the Import dialog opens"),
            }
        };
        let home = project.path().canonicalize().unwrap();
        let mut d = open(&mut core, &mut ui);
        assert_eq!(d.browse_dir, home, "the first import starts in the project");
        assert_eq!(asked.lock().unwrap().last(), Some(&home));

        // Browse elsewhere, pick a file and confirm: that folder is remembered.
        d.browse(kit.clone());
        d.add(kit.join("a.png"));
        let mut pending = Some(d);
        let mut out = ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |root| {
                if let Some(d) = pending.take() {
                    show(&root.ctx().clone(), &mut core, &mut ui, d);
                }
            },
        );
        out.textures_delta.clear();
        assert!(ui.dialog.is_none(), "Enter imports and closes the dialog");
        assert_eq!(ui.prefs.last_import_dir.as_deref(), Some(kit.as_path()));
        assert!(ui.prefs_dirty, "the choice is saved with the preferences");

        let d = open(&mut core, &mut ui);
        assert_eq!(d.browse_dir, kit, "the next import starts there");
        assert_eq!(asked.lock().unwrap().last(), Some(&kit));

        // A remembered folder that is gone falls back to the project.
        std::fs::remove_dir_all(&kit).unwrap();
        assert_eq!(open(&mut core, &mut ui).browse_dir, home);
    }

    #[test]
    fn files_are_added_once_and_folders_are_browsed() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("Crate.GLB");
        let tex = dir.path().join("wood.png");
        std::fs::write(&model, b"x").unwrap();
        std::fs::write(&tex, b"x").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join(".hidden"), b"x").unwrap();

        let mut d = ImportDialog::new(vec![tex.clone()], "art");
        assert_eq!(d.browse_dir, dir.path());
        assert!(!d.has_models());
        let names: Vec<&str> = d.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["sub", "Crate.GLB", "wood.png"],
            "folders first, hidden skipped"
        );
        d.add(model.clone());
        d.add(model.clone());
        assert_eq!(d.files, [tex, model]);
        assert!(d.has_models());
        d.path_entry = dir.path().join("sub").display().to_string();
        d.add_typed();
        assert_eq!(d.browse_dir, dir.path().join("sub"));
        assert_eq!(d.files.len(), 2);
        d.path_entry = dir.path().join("missing.glb").display().to_string();
        d.add_typed();
        assert!(d.error.is_some());
        assert_eq!(d.files.len(), 2);
    }

    #[test]
    fn options_are_sanitized() {
        let mut d = ImportDialog::new(Vec::new(), "  ");
        assert_eq!(d.options().dest_dir, None);
        d.dest_dir = "art/props".into();
        d.scale = f32::NAN;
        assert_eq!(d.options().scale, 1.0);
        d.scale = 1e9;
        assert_eq!(d.options().scale, ModelImportSettings::SCALE_RANGE.1);
        d.up_axis = UpAxis::Z;
        d.extract_materials = true;
        let o = d.options();
        assert_eq!(o.dest_dir.as_deref(), Some("art/props"));
        assert_eq!(o.up_axis, UpAxis::Z);
        assert!(o.extract_materials);
    }

    #[test]
    fn lod_summaries_list_each_level() {
        assert_eq!(lod_summary(0, 0.5), "No generated levels");
        assert_eq!(lod_summary(2, 0.5), "LOD1 50% · LOD2 25% of the triangles");
        assert_eq!(
            lod_summary(9, f32::NAN),
            "LOD1 50% · LOD2 25% · LOD3 12% · LOD4 6% of the triangles"
        );
        assert!(lod_summary(1, 5.0).starts_with("LOD1 90%"));
    }

    #[test]
    fn dropped_folders_list_every_file_and_keep_their_layout() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let kit = outside.path().join("kit");
        std::fs::create_dir_all(kit.join("tex")).unwrap();
        std::fs::write(
            kit.join("rock.obj"),
            "o Rock\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        )
        .unwrap();
        std::fs::write(kit.join("tex/rock.png"), b"png").unwrap();
        std::fs::write(kit.join("notes.txt"), b"notes").unwrap();
        std::fs::write(kit.join(".hidden"), b"x").unwrap();
        let mut core = EditorCore::open(project.path(), true).unwrap();
        let mut ui = UiState::default();
        import_dropped(&mut core, &mut ui, vec![kit.clone()]);
        let Some(Dialog::Import(d)) = &mut ui.dialog else {
            panic!("a folder opens the dialog");
        };
        assert_eq!(
            d.files.len(),
            3,
            "every visible file below it: {:?}",
            d.files
        );
        assert!(d.has_models(), "an OBJ counts as a model");
        assert_eq!(d.browse_dir, kit);
        let labels: Vec<String> = d.files.iter().map(|f| d.label(f)).collect();
        assert_eq!(
            labels,
            ["kit/notes.txt", "kit/rock.obj", "kit/tex/rock.png"]
        );
        // One is taken off the list; the rest keep their places.
        d.files.retain(|f| !f.ends_with("notes.txt"));
        let (files, options) = (d.files.clone(), d.options());
        assert_eq!(options.folders, std::slice::from_ref(&kit));
        let report = run_import(&mut core, &mut ui, &files, &options).unwrap();
        assert_eq!(
            report.imported,
            ["assets/kit/rock.glb", "assets/kit/tex/rock.png"]
        );
        assert!(!project.path().join("assets/kit/notes.txt").exists());

        // The browser's "add this folder" does the same; a typed folder is only browsed.
        let mut d = ImportDialog::new(Vec::new(), "");
        d.path_entry = kit.display().to_string();
        d.add_typed();
        assert!(d.files.is_empty() && d.browse_dir == kit);
        d.add_folder(kit.clone());
        assert_eq!(d.files.len(), 3);
        d.add_folder(outside.path().join("missing"));
        assert!(d.error.is_some());
    }

    #[test]
    fn dropped_files_import_directly_unless_a_model_needs_options() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(project.path(), true).unwrap();
        let mut ui = UiState::default();
        let png = outside.path().join("logo.png");
        std::fs::write(&png, b"png").unwrap();
        ui.assets.dir = "art".into();
        import_dropped(&mut core, &mut ui, vec![png.clone()]);
        assert!(project.path().join("art/logo.png").is_file());
        assert!(ui.dialog.is_none());
        // Again: a free name instead of overwriting.
        import_dropped(&mut core, &mut ui, vec![png]);
        assert!(project.path().join("art/logo (2).png").is_file());

        let glb = outside.path().join("crate.glb");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../projects/sandbox/assets/models/textured_crate.glb"),
            &glb,
        )
        .unwrap();
        import_dropped(&mut core, &mut ui, vec![glb.clone()]);
        let Some(Dialog::Import(d)) = &ui.dialog else {
            panic!("a model opens the dialog");
        };
        assert_eq!(d.files, [glb]);
        assert_eq!(d.dest_dir, "art");
        // More files dropped while it is open join it.
        let wav = outside.path().join("hit.wav");
        std::fs::write(&wav, b"RIFF").unwrap();
        import_dropped(&mut core, &mut ui, vec![wav]);
        let Some(Dialog::Import(d)) = &mut ui.dialog else {
            panic!()
        };
        assert_eq!(d.files.len(), 2);
        d.scale = 0.01;
        let (files, options) = (d.files.clone(), d.options());
        let report = run_import(&mut core, &mut ui, &files, &options).unwrap();
        assert_eq!(report.imported, ["art/crate.glb", "art/hit.wav"]);
        assert_eq!(
            core.model_import_settings("art/crate.glb").unwrap().scale,
            0.01
        );
        assert_eq!(ui.assets.selected.as_deref(), Some("art/crate.glb"));
    }

    fn crate_model() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb")
    }

    /// A model can import with its own scale and axis next to the batch's, and the size
    /// check's suggestions apply per model.
    #[test]
    fn models_take_settings_of_their_own() {
        let outside = tempfile::tempdir().unwrap();
        let a = outside.path().join("a.glb");
        let b = outside.path().join("b.glb");
        std::fs::copy(crate_model(), &a).unwrap();
        std::fs::copy(crate_model(), &b).unwrap();
        let mut d = ImportDialog::new(vec![a.clone(), b.clone()], "");
        assert_eq!(d.label(&a), "a.glb", "loose files are listed by name");
        // Own settings that set nothing are not passed on.
        d.per_file.insert(a.clone(), ImportFileOverride::default());
        assert!(d.options().per_file.is_empty());
        d.per_file.get_mut(&a).unwrap().scale = Some(0.5);
        d.per_file.get_mut(&a).unwrap().up_axis = Some(UpAxis::Z);
        let o = d.options();
        assert_eq!(o.for_file(&a).scale, 0.5);
        assert_eq!(o.for_file(&a).up_axis, UpAxis::Z);
        assert_eq!(o.for_file(&b).scale, 1.0);
        assert_eq!(d.settings_for(&a).scale, 0.5);
        // 200x too big at the batch scale: each model gets its suggestion.
        d.scale = 200.0;
        d.per_file.clear();
        assert!(d.suggested_scale().is_some(), "both agree");
        assert_eq!(d.apply_suggestions(), 2);
        assert!(d.per_file.values().all(|o| o.scale.is_some()));
        assert_eq!(d.apply_suggestions(), 0, "nothing looks wrong any more");
        // Removing a file drops its settings.
        d.remove(0);
        assert_eq!(d.files, vec![b.clone()]);
        assert!(!d.per_file.contains_key(&a));
        assert_eq!(d.options().per_file.len(), 1);
    }

    /// Regression (round-2 test): with nine models the dialog was taller than a 1600×900
    /// screen and Import could not be reached. The body scrolls; the buttons stay visible,
    /// also on a laptop screen with a long list.
    #[test]
    fn a_long_batch_keeps_the_import_button_on_screen() {
        use crate::gui::harness::Harness;
        let outside = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (0..24)
            .map(|i| {
                let f = outside.path().join(format!("model_{i}.glb"));
                std::fs::copy(crate_model(), &f).unwrap();
                f
            })
            .collect();
        for screen in [egui::vec2(1600.0, 900.0), egui::vec2(1366.0, 768.0)] {
            let mut h = Harness::with_screen(screen);
            let mut d = ImportDialog::new(files.clone(), "art");
            d.scale = 200.0;
            h.ui.dialog = Some(Dialog::Import(Box::new(d)));
            for _ in 0..4 {
                h.idle();
            }
            let button = h
                .find("Import 24 files")
                .expect("the Import button is drawn");
            assert!(
                button.bottom() <= screen.y && button.top() >= 0.0,
                "Import at {button:?} on a {screen:?} screen"
            );
            assert!(h.find_containing("Settings for all models (24)").is_some());
            // Let the dialog grow to its final size.
            let mut last = None;
            for _ in 0..80 {
                h.idle();
                let now = h.find("Import 24 files");
                if now == last {
                    break;
                }
                last = now;
            }
            let button = last.expect("the Import button is drawn");
            assert!(
                button.bottom() <= screen.y && button.top() >= 0.0,
                "settled at {button:?} on a {screen:?} screen"
            );
            h.click(button.center());
            h.idle();
            assert!(h.ui.dialog.is_none(), "imported: {:?}", h.ui.status);
            assert!(h.core.project_dir.join("art/model_23.glb").exists());
        }
    }
}
