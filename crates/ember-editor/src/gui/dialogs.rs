//! Modal dialogs and the command palette.

use egui::{Align2, Color32, Key, RichText, Ui};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::{EntityId, Script, Transform};

use super::commands;
use super::icons;
use super::state::{Dialog, PendingAction, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;
use ember_runtime::core::assets::AssetSource;

pub use crate::script_templates::SCRIPT_TEMPLATES;

/// The index in [`SCRIPT_TEMPLATES`] of the template that fits the entity a
/// new script is attached to (see [`crate::script_templates::suggested`]).
pub fn suggested_template(world: &ember_runtime::core::World, id: EntityId) -> usize {
    crate::script_templates::suggested(world, id)
}

/// Draws a modal window with a title row; returns the body result and
/// whether it was dismissed (Escape or click outside).
pub(super) fn modal<R>(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    icon: &str,
    width: f32,
    body: impl FnOnce(&mut Ui) -> R,
) -> (R, bool) {
    modal_at(ctx, id, title, icon, width, false, body)
}

/// Top margin of a dialog shown with [`modal_top`].
pub(super) const MODAL_TOP: f32 = 40.0;

/// [`modal`] hanging from near the top of the window instead of centred: a dialog whose
/// height changes as it is used (the Import dialog growing with each file added) keeps its
/// controls where they were, so the next click lands on what the pointer is over.
pub(super) fn modal_top<R>(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    icon: &str,
    width: f32,
    body: impl FnOnce(&mut Ui) -> R,
) -> (R, bool) {
    modal_at(ctx, id, title, icon, width, true, body)
}

fn modal_at<R>(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    icon: &str,
    width: f32,
    top: bool,
    body: impl FnOnce(&mut Ui) -> R,
) -> (R, bool) {
    let uid = egui::Id::unique(id);
    let mut modal = egui::Modal::new(uid);
    if top {
        modal = modal.area(
            egui::Modal::default_area(uid).anchor(Align2::CENTER_TOP, egui::vec2(0.0, MODAL_TOP)),
        );
    }
    let resp = modal
        .backdrop_color(Color32::from_black_alpha(140))
        .frame(
            egui::Frame::popup(&ctx.global_style())
                .inner_margin(egui::Margin::same(16))
                .corner_radius(8),
        )
        .show(ctx, |u| {
            u.set_width(width);
            u.horizontal(|u| {
                u.label(RichText::new(icon).size(18.0).color(PALETTE.accent));
                u.label(RichText::new(title).heading());
            });
            u.add_space(8.0);
            body(u)
        });
    let escaped = resp.should_close();
    (resp.inner, escaped)
}

/// The tallest a dialog's scrolling body may be so the whole dialog (title, body and
/// `reserve` points of buttons and margins) fits the window: long dialogs scroll their body
/// and keep their buttons on screen, also on a 1366×768 laptop.
pub(super) fn body_max_height(ctx: &egui::Context, reserve: f32) -> f32 {
    (ctx.content_rect().height() - reserve).max(160.0)
}

/// Gives a dialog's first input the keyboard when the dialog opens, and
/// again whenever nothing inside the dialog has it (focus left behind on
/// a panel under the dialog), so typing, Ctrl+A and Enter work at once
/// without a click. For a text field, the characters in `select` are
/// selected when it takes the focus (the whole name, or the name without
/// its extension in Rename), so typing replaces them. Every dialog with an
/// input calls this for its first one.
pub(super) fn autofocus(u: &Ui, resp: &egui::Response, select: Option<std::ops::Range<usize>>) {
    let ctx = u.ctx();
    let inside = ctx
        .memory(|m| m.focused())
        .and_then(|f| ctx.read_response(f))
        .is_some_and(|r| r.layer_id == u.layer_id());
    if inside {
        return;
    }
    resp.request_focus();
    if let Some(range) = select {
        use egui::text::{CCursor, CCursorRange};
        let mut st = egui::TextEdit::load_state(ctx, resp.id).unwrap_or_default();
        st.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(range.start),
            CCursor::new(range.end),
        )));
        egui::TextEdit::store_state(ctx, resp.id, st);
    }
}

/// Characters of `text` to select so typing replaces the name: all of it,
/// or (with `keep_extension`) up to the first `.` of the file name, like a
/// file manager's rename.
pub fn name_selection(text: &str, keep_extension: bool) -> std::ops::Range<usize> {
    let total = text.chars().count();
    if !keep_extension {
        return 0..total;
    }
    let start = text.rfind('/').map_or(0, |i| text[..=i].chars().count());
    let name: String = text.chars().skip(start).collect();
    let stem = match name.find('.') {
        Some(0) | None => name.chars().count(),
        Some(i) => name[..i].chars().count(),
    };
    start..start + stem
}

/// A dialog's single-line name or path field, taking the keyboard on open
/// (see [`autofocus`]).
fn name_field(u: &mut Ui, text: &mut String, keep_extension: bool) -> egui::Response {
    let select = name_selection(text, keep_extension);
    let r = u.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY));
    autofocus(u, &r, Some(select));
    r
}

/// A full-width row of buttons laid out right to left, with a fixed
/// height: a right-to-left layout given the whole remaining height would
/// claim it, and a modal sized from its last frame would then never shrink
/// (it kept its tall size after its content got shorter). Every dialog's
/// button row goes through here.
pub(super) fn button_row<R>(u: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    let row = egui::vec2(u.available_width(), 28.0);
    u.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), add)
}

/// The OK / Cancel row (Enter confirms when OK is enabled); returns
/// (ok, cancel).
pub(super) fn buttons(u: &mut Ui, ok: &str, ok_enabled: bool) -> (bool, bool) {
    let mut out = (false, false);
    u.add_space(10.0);
    button_row(u, |u| {
        let okb = u.add_enabled(
            ok_enabled,
            egui::Button::new(RichText::new(ok).color(Color32::WHITE))
                .fill(PALETTE.accent.gamma_multiply(0.85))
                .min_size(egui::vec2(90.0, 28.0)),
        );
        if okb.clicked() {
            out.0 = true;
        }
        if u.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 28.0)))
            .clicked()
        {
            out.1 = true;
        }
    });
    if ok_enabled && u.input(|i| i.key_pressed(Key::Enter)) {
        out.0 = true;
    }
    out
}

/// Would Save As to `path` replace an existing file other than the open
/// scene's own?
pub(super) fn save_as_replaces(core: &EditorCore, path: &str) -> bool {
    ember_runtime::core::assets::normalize_path(path.trim())
        .is_ok_and(|p| p != core.scene_path && core.assets.exists(&p))
}

/// The folder a new script goes into by default: the folder the asset
/// browser shows when the script is created from there (`from_browser`,
/// its New menu or a folder's context menu), or when it is a scripts folder
/// (`scripts/lib`); else the project's `scripts` folder, where the
/// templates and the docs put scripts.
pub fn default_script_dir(browser_dir: &str, from_browser: bool) -> String {
    let d = browser_dir.trim_matches('/');
    let in_scripts = d == "scripts" || d.starts_with("scripts/");
    if (from_browser && !d.is_empty()) || in_scripts {
        d.to_string()
    } else {
        "scripts".to_string()
    }
}

/// The file of a new script named `name` in `dir`. The name may carry
/// sub-folders (`lib/combat` → `<dir>/lib/combat.spk`, the folders are
/// created); its last part becomes a file name the way entity names do
/// ("Enemy AI" → `enemy_ai`). Paths leaving the project are refused.
pub fn new_script_path(dir: &str, name: &str) -> Result<String, String> {
    let name = name.trim().replace('\\', "/");
    let name = name.strip_suffix(".spk").unwrap_or(&name);
    if name.starts_with('/') {
        return Err("Use a path inside the folder, not an absolute one".into());
    }
    let mut parts: Vec<&str> = name.split('/').map(str::trim).collect();
    let file = parts.pop().unwrap_or_default();
    if file.is_empty() {
        return Err("Enter a name".into());
    }
    let mut segments: Vec<String> = Vec::new();
    for d in dir
        .trim()
        .split('/')
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        segments.push(d.to_string());
    }
    for d in parts {
        if d.is_empty() {
            return Err("Folder names cannot be empty".into());
        }
        if d == "." || d == ".." || d.starts_with('.') {
            return Err("Folder names cannot be `..` or start with a dot".into());
        }
        segments.push(d.to_string());
    }
    segments.push(format!("{}.spk", commands::file_stem(file)));
    let path = segments.join("/");
    ember_runtime::core::assets::normalize_path(&path)
        .map_err(|_| "Use a project-relative path without `..`".to_string())
}

/// The folder a new material goes into by default: the folder the asset
/// browser shows when it is a materials folder, else the project's
/// materials folder (`assets/materials`), so materials do not end up among
/// models or textures just because that folder was open.
pub fn default_material_dir(browser_dir: &str) -> String {
    let last = browser_dir.rsplit('/').next().unwrap_or("").to_lowercase();
    if last.contains("material") {
        browser_dir.to_string()
    } else {
        crate::core::default_import_dir(ember_runtime::core::lookdev::MATERIAL_EXTENSION)
            .to_string()
    }
}

/// A project-folder row: a text field with a menu of the project's
/// folders. `dirs` lists them (called only when the menu opens). An empty
/// value means `empty_meaning` (shown as the field's hint).
pub fn folder_row(
    u: &mut Ui,
    label: &str,
    tip: &str,
    dir: &mut String,
    empty_meaning: &str,
    dirs: impl FnOnce() -> Vec<String>,
) -> bool {
    let mut changed = false;
    widgets::row_with_tip(u, label, Some(tip), |u| {
        let w = (u.available_width() - 30.0).max(40.0);
        changed |= u
            .add(
                egui::TextEdit::singleline(dir)
                    .hint_text(empty_meaning)
                    .desired_width(w),
            )
            .changed();
        u.menu_button(icons::FOLDER_OPEN, |m| {
            m.set_max_height(300.0);
            let mut all = dirs();
            all.sort();
            for d in all {
                if m.selectable_label(*dir == d, &d).clicked() {
                    *dir = d;
                    changed = true;
                    m.close();
                }
            }
        })
        .response
        .on_hover_text("Pick a project folder");
    });
    changed
}

/// The New Animation Graph dialog for `model` (`""` for an empty graph) in `dir`, named
/// after the model; `attach_to` gets the graph in its animator once created.
pub fn new_anim_graph(dir: &str, model: &str, attach_to: Option<EntityId>) -> Dialog {
    let stem = model
        .rsplit('/')
        .next()
        .and_then(|f| f.split('.').next())
        .filter(|s| !s.is_empty())
        .unwrap_or("New Graph");
    Dialog::NewAnimGraph {
        dir: dir.to_string(),
        name: stem.to_string(),
        model: model.to_string(),
        attach_to,
    }
}

/// Where new animation graphs go: the browsed folder when it is an animation folder, else
/// the project's existing animation folder (`assets/anim`, `animations`, …: the
/// shallowest folder whose name starts with "anim", one under `assets/` first), else
/// `assets/animation`.
pub fn default_anim_graph_dir(browser_dir: &str, dirs: &[String]) -> String {
    let is_anim = |d: &str| {
        d.rsplit('/')
            .next()
            .unwrap_or("")
            .to_lowercase()
            .starts_with("anim")
    };
    if is_anim(browser_dir) {
        return browser_dir.to_string();
    }
    dirs.iter()
        .filter(|d| is_anim(d))
        .min_by_key(|d| {
            (
                !d.starts_with("assets/"),
                d.matches('/').count(),
                (*d).clone(),
            )
        })
        .cloned()
        .unwrap_or_else(|| "assets/animation".to_string())
}

/// The file of a new animation graph named `name` in `dir` (spaces become underscores).
pub fn new_anim_graph_path(dir: &str, name: &str) -> Result<String, String> {
    use ember_runtime::core::anim_graph::{ANIM_GRAPH_EXTENSION, graph_path};
    let stem = name.trim().replace(' ', "_");
    if stem.is_empty() {
        return Err("Enter a name".into());
    }
    if stem.contains('/') || stem.contains('\\') || stem.starts_with('.') {
        return Err("The name cannot contain slashes or start with a dot".into());
    }
    let stem = stem.strip_suffix(ANIM_GRAPH_EXTENSION).unwrap_or(&stem);
    let file = format!("{stem}{ANIM_GRAPH_EXTENSION}");
    let dir = dir.trim().trim_end_matches('/');
    let path = if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    };
    graph_path(&path).map_err(|e| e.to_string())
}

/// The file of a new material named `name` in `dir` (spaces become underscores).
pub fn new_material_path(dir: &str, name: &str) -> Result<String, String> {
    let stem = name.trim().replace(' ', "_");
    if stem.is_empty() {
        return Err("Enter a name".into());
    }
    if stem.contains('/') || stem.contains('\\') || stem.starts_with('.') {
        return Err("The name cannot contain slashes or start with a dot".into());
    }
    let stem = stem
        .strip_suffix(ember_runtime::core::lookdev::MATERIAL_EXTENSION)
        .unwrap_or(&stem);
    let file = format!("{stem}{}", ember_runtime::core::lookdev::MATERIAL_EXTENSION);
    let dir = dir.trim().trim_end_matches('/');
    let path = if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    };
    ember_runtime::core::lookdev::material_path(&path).map_err(|e| e.to_string())
}

/// The New Data Asset dialog for the Assets browser's folder: the folder when it is
/// named for data (`data`, `items`, ...), else `assets/data`.
pub fn new_data_asset(browser_dir: &str) -> Dialog {
    let last = browser_dir.rsplit('/').next().unwrap_or("").to_lowercase();
    let dataish = ["data", "item", "stat", "config", "table", "def"]
        .iter()
        .any(|w| last.contains(w));
    new_data_asset_in(if dataish { browser_dir } else { "assets/data" })
}

/// The New Data Asset dialog creating in `dir`.
pub fn new_data_asset_in(dir: &str) -> Dialog {
    Dialog::NewDataAsset {
        dir: dir.to_string(),
        name: String::new(),
        schemas: None,
        pick: 0,
    }
}

/// The project path of a new data asset called `name` in `dir`.
///
/// # Errors
/// A message for an empty name, slashes, or an invalid path.
pub fn new_data_asset_path(dir: &str, name: &str) -> Result<String, String> {
    use ember_runtime::core::data_asset::{DATA_EXTENSION, data_path};
    let stem = name.trim().replace(' ', "_");
    if stem.is_empty() {
        return Err("Enter a name".into());
    }
    if stem.contains('/') || stem.contains('\\') || stem.starts_with('.') {
        return Err("The name cannot contain slashes or start with a dot".into());
    }
    let stem = stem.strip_suffix(DATA_EXTENSION).unwrap_or(&stem);
    let file = format!("{stem}{DATA_EXTENSION}");
    let dir = dir.trim().trim_end_matches('/');
    let path = if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    };
    data_path(&path).map_err(|e| e.to_string())
}

/// A file name for a new asset of struct `name`: `Item` → `new_item`.
pub fn data_asset_name(name: &str) -> String {
    let mut out = String::from("new_");
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// The folder new sequences go to: the browser's folder when it holds sequences (or is
/// named for them), else `assets/sequences`.
pub fn default_sequence_dir(browser_dir: &str) -> String {
    let last = browser_dir.rsplit('/').next().unwrap_or("").to_lowercase();
    if last.contains("sequence") || last.contains("cinematic") || last.contains("cutscene") {
        browser_dir.to_string()
    } else {
        "assets/sequences".to_string()
    }
}

/// The project path of a new sequence called `name` in `dir`.
///
/// # Errors
/// A message for an empty name, slashes, or an invalid path.
pub fn new_sequence_path(dir: &str, name: &str) -> Result<String, String> {
    use ember_runtime::core::sequence::{SEQUENCE_EXTENSION, sequence_path};
    let stem = name.trim().replace(' ', "_");
    if stem.is_empty() {
        return Err("Enter a name".into());
    }
    if stem.contains('/') || stem.contains('\\') || stem.starts_with('.') {
        return Err("The name cannot contain slashes or start with a dot".into());
    }
    let stem = stem.strip_suffix(SEQUENCE_EXTENSION).unwrap_or(&stem);
    let file = format!("{stem}{SEQUENCE_EXTENSION}");
    let dir = dir.trim().trim_end_matches('/');
    let path = if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    };
    sequence_path(&path).map_err(|e| e.to_string())
}

/// The project path of a new material graph called `name` in `dir`.
///
/// # Errors
/// A message for an empty name, slashes, or an invalid path.
pub fn new_material_graph_path(dir: &str, name: &str) -> Result<String, String> {
    use ember_runtime::core::material_graph::{MATERIAL_GRAPH_EXTENSION, graph_path};
    let stem = name.trim().replace(' ', "_");
    if stem.is_empty() {
        return Err("Enter a name".into());
    }
    if stem.contains('/') || stem.contains('\\') || stem.starts_with('.') {
        return Err("The name cannot contain slashes or start with a dot".into());
    }
    let stem = stem.strip_suffix(MATERIAL_GRAPH_EXTENSION).unwrap_or(&stem);
    let file = format!("{stem}{MATERIAL_GRAPH_EXTENSION}");
    let dir = dir.trim().trim_end_matches('/');
    let path = if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    };
    graph_path(&path).map_err(|e| e.to_string())
}

/// The project path of a new material function called `name` in `dir`.
///
/// # Errors
/// A message for an empty name, slashes, or an invalid path.
pub fn new_material_function_path(dir: &str, name: &str) -> Result<String, String> {
    use ember_runtime::core::material_graph::{MATERIAL_FUNCTION_EXTENSION, function_path};
    let stem = name.trim().replace(' ', "_");
    if stem.is_empty() {
        return Err("Enter a name".into());
    }
    if stem.contains('/') || stem.contains('\\') || stem.starts_with('.') {
        return Err("The name cannot contain slashes or start with a dot".into());
    }
    let stem = stem
        .strip_suffix(MATERIAL_FUNCTION_EXTENSION)
        .unwrap_or(&stem);
    let file = format!("{stem}{MATERIAL_FUNCTION_EXTENSION}");
    let dir = dir.trim().trim_end_matches('/');
    let path = if dir.is_empty() {
        file
    } else {
        format!("{dir}/{file}")
    };
    function_path(&path).map_err(|e| e.to_string())
}

fn path_error(path: &str, must_end: &str) -> Option<String> {
    let p = path.trim();
    if p.is_empty() {
        return Some("Enter a name".into());
    }
    if ember_runtime::core::assets::normalize_path(p).is_err() {
        return Some("Use a project-relative path without `..`".into());
    }
    if !must_end.is_empty() && !p.ends_with(must_end) {
        return Some(format!("The file name must end with {must_end}"));
    }
    None
}

/// Draws the open dialog, if any.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(dialog) = ui.dialog.clone() else {
        return;
    };
    match dialog {
        Dialog::UnsavedChanges(action) => {
            let scripts = super::script_editor::dirty_scripts(ui);
            let ((save, discard, cancel), esc) = modal(
                ctx,
                "unsaved",
                "Unsaved changes",
                icons::WARNING,
                420.0,
                |u| {
                    let docs = if matches!(action, PendingAction::ClosePrefab) {
                        core.prefab_mode().map(str::to_string).into_iter().collect()
                    } else {
                        core.unsaved_documents()
                    };
                    let mut what: Vec<String> = docs
                        .into_iter()
                        .map(|d| {
                            if d.ends_with(".prefab.ron") {
                                format!("the prefab {d}")
                            } else {
                                format!("the scene {d}")
                            }
                        })
                        .collect();
                    for s in &scripts {
                        what.push(s.clone());
                    }
                    u.label(format!("You have unsaved changes in {}.", what.join(", ")));
                    u.label(RichText::new("Save them before continuing?").color(PALETTE.text_dim));
                    u.add_space(12.0);
                    let mut r = (false, false, false);
                    button_row(u, |u| {
                        if widgets::primary_button(u, "Save").clicked() {
                            r.0 = true;
                        }
                        if u.add(
                            egui::Button::new(RichText::new("Don't save").color(PALETTE.error))
                                .min_size(egui::vec2(90.0, 26.0)),
                        )
                        .clicked()
                        {
                            r.1 = true;
                        }
                        if u.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 26.0)))
                            .clicked()
                        {
                            r.2 = true;
                        }
                    });
                    r
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if save {
                ui.dialog = None;
                for s in &scripts {
                    super::script_editor::save(core, ui, s);
                }
                // A script that could not be saved (changed on disk, a
                // write error) stops here: its tab says why and what to do.
                if let Some(s) = super::script_editor::dirty_scripts(ui).first() {
                    ui.focus_tab(super::state::Tab::Script(s.clone()));
                    return;
                }
                if matches!(action, PendingAction::ClosePrefab) {
                    super::prefab_ui::close(core, ui, true);
                    return;
                }
                if core.has_unsaved_changes() {
                    if core.is_playing() {
                        core.stop_play();
                    }
                    let r = core.save_all();
                    let saved =
                        super::data_safety::report_save(core, ui, r, Some(action.clone()), |p| {
                            format!("Saved {}", p.join(", "))
                        });
                    if saved.is_none() {
                        return;
                    }
                }
                commands::perform(core, ui, action);
            } else if discard {
                ui.dialog = None;
                if matches!(action, PendingAction::Quit | PendingAction::OpenProject(_)) {
                    // The user chose to lose the changes: the recovery
                    // copies go at exit, so nothing offers them again.
                    ui.safety.discarded = true;
                }
                // Discarding scripts: revert the buffers so nothing asks again.
                for s in &scripts {
                    if let Some(d) = ui.scripts.get_mut(s) {
                        d.text = d.saved.clone();
                    }
                }
                if !matches!(action, PendingAction::Quit) {
                    commands::discard_changes(core);
                }
                commands::perform(core, ui, action);
            }
        }
        Dialog::NewScene { mut name } => {
            let path = format!("scenes/{}.scene.ron", commands::file_stem(&name));
            let exists = core.project_dir.join(&path).exists();
            let ((ok, cancel), esc) =
                modal(ctx, "newscene", "New Scene", icons::FILE_PLUS, 380.0, |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    widgets::row(u, "File", |u| {
                        u.label(RichText::new(&path).monospace().color(PALETTE.text_dim))
                    });
                    if exists {
                        u.label(
                            RichText::new(format!(
                                "{}  A scene with this name exists; choose another name.",
                                icons::WARNING
                            ))
                            .color(PALETTE.warning),
                        );
                    }
                    widgets::hint(
                        u,
                        "The new scene starts with a camera, a light and a floor.",
                    );
                    buttons(u, "Create", !exists && !name.trim().is_empty())
                });
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.new_scene(&path, name.trim());
                if ui.report(r, |_| format!("Created {path}")).is_some() {
                    starter_content(core);
                    let r = core.save_scene(None);
                    ui.report(r, |_| String::new());
                }
            } else {
                ui.dialog = Some(Dialog::NewScene { name });
            }
        }
        Dialog::SaveAs(mut path) => {
            let err = path_error(&path, ".scene.ron");
            let replaces = err.is_none() && save_as_replaces(core, &path);
            let ((ok, cancel), esc) = modal(
                ctx,
                "saveas",
                "Save Scene As",
                icons::FLOPPY_DISK,
                420.0,
                |u| {
                    widgets::row(u, "Path", |u| name_field(u, &mut path, true));
                    if let Some(e) = &err {
                        u.label(RichText::new(e).color(PALETTE.error).small());
                    } else if replaces {
                        u.label(
                            RichText::new(format!(
                                "{}  A file with this name exists. Saving replaces it.",
                                icons::WARNING
                            ))
                            .color(PALETTE.warning),
                        );
                    }
                    buttons(u, if replaces { "Replace" } else { "Save" }, err.is_none())
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                // Replacing an existing file only after the dialog said so.
                let r = core.save_scene_with(Some(path.trim()), replaces);
                super::data_safety::report_save(core, ui, r, None, |p| format!("Saved {p}"));
            } else {
                ui.dialog = Some(Dialog::SaveAs(path));
            }
        }
        Dialog::NewScript {
            mut name,
            mut dir,
            mut template,
            attach_to,
        } => {
            let path = new_script_path(&dir, &name);
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).exists());
            let ((ok, cancel), esc) = modal(
                ctx,
                "newscript",
                "New Script",
                icons::FILE_CODE,
                460.0,
                |u| {
                    widgets::row_with_tip(
                        u,
                        "Name",
                        Some(
                            "A name, or a path inside the folder: lib/combat creates lib/combat.spk (folders are created)",
                        ),
                        |u| name_field(u, &mut name, false),
                    );
                    folder_row(
                        u,
                        "Folder",
                        "Project folder for the new script (created if missing).",
                        &mut dir,
                        "project root",
                        || core.asset_dirs(),
                    );
                    match &path {
                        Ok(p) => {
                            widgets::row(u, "File", |u| {
                                u.label(RichText::new(p).monospace().color(PALETTE.text_dim))
                            });
                        }
                        Err(e) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                    }
                    u.add_space(4.0);
                    u.label(RichText::new("Template").color(PALETTE.text_dim));
                    // A compact grid (fits small screens); the chosen
                    // template's description is shown below it.
                    egui::Grid::new("script_templates")
                        .num_columns(3)
                        .spacing(egui::vec2(12.0, 4.0))
                        .show(u, |u| {
                            for (i, t) in SCRIPT_TEMPLATES.iter().enumerate() {
                                u.radio_value(&mut template, i, RichText::new(t.name).strong())
                                    .on_hover_text(t.description);
                                if i % 3 == 2 {
                                    u.end_row();
                                }
                            }
                        });
                    if let Some(t) = SCRIPT_TEMPLATES.get(template) {
                        u.add_space(2.0);
                        u.label(
                            RichText::new(t.description)
                                .small()
                                .color(PALETTE.text_faint),
                        );
                    }
                    if let Some(id) = attach_to {
                        u.add_space(4.0);
                        u.label(
                            RichText::new(format!(
                                "{}  Will be attached to {}",
                                icons::LINK,
                                core.active_world().name(id)
                            ))
                            .color(PALETTE.accent),
                        );
                    }
                    if let (true, Ok(p)) = (exists, &path) {
                        u.label(
                            RichText::new(format!(
                                "{}  {p} already exists — it will be attached, not overwritten.",
                                icons::INFO
                            ))
                            .color(PALETTE.warning),
                        );
                    }
                    buttons(u, if exists { "Attach" } else { "Create" }, path.is_ok())
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(path)) = (ok, &path) {
                ui.dialog = None;
                let created = if exists {
                    true
                } else {
                    let src = SCRIPT_TEMPLATES
                        .get(template)
                        .map_or(SCRIPT_TEMPLATES[0].source, |t| t.source);
                    let r = core.write_script(path, src, true);
                    ui.report(r, |_| format!("Created {path}")).is_some()
                };
                if created {
                    super::assets::refresh(core, ui, true);
                    // The browser shows the new file where it was made.
                    ui.assets.filter.clear();
                    ui.assets.dir = super::assets::parent_dir(path).to_string();
                    ui.assets.selected = Some(path.clone());
                    if let Some(id) = attach_to {
                        commands::attach_script(core, ui, id, path);
                    }
                    super::external_editor::open_script(core, ui, path, None);
                }
            } else {
                ui.dialog = Some(Dialog::NewScript {
                    name,
                    dir,
                    template,
                    attach_to,
                });
            }
        }
        Dialog::Breakpoint(edit) => super::debugger::edit_dialog(ctx, core, ui, *edit),
        Dialog::Export(d) => super::export_dialog::show(ctx, core, ui, *d),
        Dialog::Import(d) => super::import_dialog::show(ctx, core, ui, *d),
        Dialog::ImportSettings(d) => super::import_dialog::show_settings(ctx, core, ui, *d),
        Dialog::NewMaterial { mut dir, mut name } => {
            let path = new_material_path(&dir, &name);
            let err = path.as_ref().err().cloned();
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).is_file());
            let ((ok, cancel), esc) = modal(
                ctx,
                "newmaterial",
                "New Material",
                icons::PALETTE,
                380.0,
                |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    folder_row(
                        u,
                        "Folder",
                        "Project folder for the new material (created if missing).",
                        &mut dir,
                        "project root",
                        || core.asset_dirs(),
                    );
                    match (&err, &path) {
                        (Some(e), _) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                        (None, Ok(p)) if exists => {
                            u.label(
                                RichText::new(format!("{p} already exists"))
                                    .color(PALETTE.error)
                                    .small(),
                            );
                        }
                        (None, Ok(p)) => widgets::hint(u, &format!("Creates {p}")),
                        _ => {}
                    }
                    buttons(u, "Create", err.is_none() && !exists)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(p)) = (ok, &path) {
                ui.dialog = None;
                let r = core.create_material(p, None, false);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    super::assets::refresh(core, ui, true);
                    super::assets::open_material(core, ui, &p);
                }
            } else {
                ui.dialog = Some(Dialog::NewMaterial { dir, name });
            }
        }
        Dialog::NewDataAsset {
            mut dir,
            mut name,
            schemas,
            mut pick,
        } => {
            let schemas = schemas.unwrap_or_else(|| {
                core.data_schemas()
                    .into_iter()
                    .map(|(script, s)| (script, s.name().to_string()))
                    .collect()
            });
            pick = pick.min(schemas.len().saturating_sub(1));
            if name.is_empty()
                && let Some((_, s)) = schemas.get(pick)
            {
                name = data_asset_name(s);
            }
            let path = new_data_asset_path(&dir, &name);
            let err = path.as_ref().err().cloned();
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).is_file());
            let ((ok, cancel), esc) = modal(
                ctx,
                "newdataasset",
                "New Data Asset",
                icons::LIST_BULLETS,
                420.0,
                |u| {
                    if schemas.is_empty() {
                        widgets::hint(
                            u,
                            "A data asset holds the values of a struct declared in one of your scripts. Declare one first, for example in scripts/items.spk:",
                        );
                        u.label(
                            RichText::new(
                                "struct Item {\n    name: str = \"Item\"\n    damage: int = 1\n}",
                            )
                            .monospace(),
                        );
                        return buttons(u, "Create", false);
                    }
                    let labels: Vec<String> = schemas
                        .iter()
                        .map(|(script, s)| format!("{s}  ({script})"))
                        .collect();
                    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                    let before = pick;
                    widgets::combo_row(u, "Struct", "newdata_struct", &mut pick, &refs);
                    if pick != before
                        && let (Some((_, old)), Some((_, new))) =
                            (schemas.get(before), schemas.get(pick))
                        && name == data_asset_name(old)
                    {
                        name = data_asset_name(new);
                    }
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    folder_row(
                        u,
                        "Folder",
                        "Project folder for the new data asset (created if missing).",
                        &mut dir,
                        "project root",
                        || core.asset_dirs(),
                    );
                    match (&err, &path) {
                        (Some(e), _) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                        (None, Ok(p)) if exists => {
                            u.label(
                                RichText::new(format!("{p} already exists"))
                                    .color(PALETTE.error)
                                    .small(),
                            );
                        }
                        (None, Ok(p)) => {
                            let s = schemas.get(pick).map_or("", |(_, s)| s.as_str());
                            widgets::hint(
                                u,
                                &format!(
                                    "Creates {p} with every field at its default; edit it in the inspector. Scripts load it with data.load<{s}>(\"{p}\")."
                                ),
                            );
                        }
                        _ => {}
                    }
                    buttons(u, "Create", err.is_none() && !exists)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(p), Some((script, s))) = (ok, &path, schemas.get(pick)) {
                ui.dialog = None;
                let r = core.create_data_asset(p, script, s);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    super::assets::refresh(core, ui, true);
                    super::assets::open_data(core, ui, &p);
                }
            } else {
                ui.dialog = Some(Dialog::NewDataAsset {
                    dir,
                    name,
                    schemas: Some(schemas),
                    pick,
                });
            }
        }
        Dialog::NewSequence { mut dir, mut name } => {
            let path = new_sequence_path(&dir, &name);
            let err = path.as_ref().err().cloned();
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).is_file());
            let ((ok, cancel), esc) = modal(
                ctx,
                "newsequence",
                "New Sequence",
                icons::FILM_STRIP,
                400.0,
                |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    folder_row(
                        u,
                        "Folder",
                        "Project folder for the new sequence (created if missing).",
                        &mut dir,
                        "project root",
                        || core.asset_dirs(),
                    );
                    match (&err, &path) {
                        (Some(e), _) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                        (None, Ok(p)) if exists => {
                            u.label(
                                RichText::new(format!("{p} already exists"))
                                    .color(PALETTE.error)
                                    .small(),
                            );
                        }
                        (None, Ok(p)) => widgets::hint(
                            u,
                            &format!(
                                "Creates {p}: a five-second cinematic (like Unreal's Sequencer) that opens in the timeline. Select an entity and press Key to animate it."
                            ),
                        ),
                        _ => {}
                    }
                    buttons(u, "Create", err.is_none() && !exists)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(p)) = (ok, &path) {
                ui.dialog = None;
                let r = core.create_sequence(p, None);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    super::assets::refresh(core, ui, true);
                    super::sequence_ui::open(ui, &p);
                }
            } else {
                ui.dialog = Some(Dialog::NewSequence { dir, name });
            }
        }
        Dialog::RenderSequence(mut d) => {
            let keep = super::sequence_render::dialog(ctx, core, ui, &mut d);
            ui.dialog = keep.then_some(Dialog::RenderSequence(d));
        }
        Dialog::NewMaterialGraph { mut dir, mut name } => {
            let path = new_material_graph_path(&dir, &name);
            let err = path.as_ref().err().cloned();
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).is_file());
            let ((ok, cancel), esc) = modal(
                ctx,
                "newmaterialgraph",
                "New Material Graph",
                icons::CIRCLE_HALF,
                400.0,
                |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    folder_row(
                        u,
                        "Folder",
                        "Project folder for the new graph (created if missing).",
                        &mut dir,
                        "project root",
                        || core.asset_dirs(),
                    );
                    match (&err, &path) {
                        (Some(e), _) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                        (None, Ok(p)) if exists => {
                            u.label(
                                RichText::new(format!("{p} already exists"))
                                    .color(PALETTE.error)
                                    .small(),
                            );
                        }
                        (None, Ok(p)) => widgets::hint(
                            u,
                            &format!(
                                "Creates {p}: a node material (like Unreal's Material Editor) that starts with a colour and a roughness parameter. Use it on meshes through Create Material."
                            ),
                        ),
                        _ => {}
                    }
                    buttons(u, "Create", err.is_none() && !exists)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(p)) = (ok, &path) {
                ui.dialog = None;
                let r = core.create_material_graph(p, None);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    super::assets::refresh(core, ui, true);
                    super::material_graph_ui::open(ui, &p);
                }
            } else {
                ui.dialog = Some(Dialog::NewMaterialGraph { dir, name });
            }
        }
        Dialog::NewMaterialFunction {
            mut dir,
            mut name,
            mut layer,
        } => {
            let path = new_material_function_path(&dir, &name);
            let err = path.as_ref().err().cloned();
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).is_file());
            let ((ok, cancel), esc) = modal(
                ctx,
                "newmaterialfunction",
                "New Material Function",
                icons::CIRCLE_HALF,
                400.0,
                |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    folder_row(
                        u,
                        "Folder",
                        "Project folder for the new function (created if missing).",
                        &mut dir,
                        "project root",
                        || core.asset_dirs(),
                    );
                    widgets::row(u, "Kind", |u| {
                        u.radio_value(&mut layer, false, "Function");
                        u.radio_value(&mut layer, true, "Material layer");
                    });
                    match (&err, &path) {
                        (Some(e), _) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                        (None, Ok(p)) if exists => {
                            u.label(
                                RichText::new(format!("{p} already exists"))
                                    .color(PALETTE.error)
                                    .small(),
                            );
                        }
                        (None, Ok(p)) => widgets::hint(
                            u,
                            &if layer {
                                format!(
                                    "Creates {p}: a material layer (a whole surface: colour, roughness, normal…). Blend layers with Layer Blend into a graph's Material Attributes."
                                )
                            } else {
                                format!(
                                    "Creates {p}: nodes you build once and use in any material graph (Add node → Functions), like Unreal's Material Functions."
                                )
                            },
                        ),
                        _ => {}
                    }
                    buttons(u, "Create", err.is_none() && !exists)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(p)) = (ok, &path) {
                ui.dialog = None;
                let r = core.create_material_function(p, layer);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    super::assets::refresh(core, ui, true);
                    super::material_graph_ui::open(ui, &p);
                }
            } else {
                ui.dialog = Some(Dialog::NewMaterialFunction { dir, name, layer });
            }
        }
        Dialog::NewAnimGraph {
            mut dir,
            mut name,
            mut model,
            attach_to,
        } => {
            let path = new_anim_graph_path(&dir, &name);
            let err = path.as_ref().err().cloned();
            let exists = path
                .as_ref()
                .is_ok_and(|p| core.project_dir.join(p).is_file());
            let models: Vec<String> = ui
                .assets
                .files
                .iter()
                .filter(|f| {
                    let l = f.to_lowercase();
                    l.ends_with(".glb") || l.ends_with(".gltf")
                })
                .cloned()
                .collect();
            let ((ok, cancel), esc) = modal(
                ctx,
                "newanimgraph",
                "New Animation Graph",
                icons::GRAPH,
                420.0,
                |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    folder_row(
                        u,
                        "Folder",
                        "Project folder for the new graph (created if missing).",
                        &mut dir,
                        "project root",
                        || core.asset_dirs(),
                    );
                    widgets::row_with_tip(
                        u,
                        "Model",
                        Some(
                            "The animated model the graph is for: it starts with one state per clip and, when the model has walk and run clips, a Locomotion blend space driven by a `speed` parameter.",
                        ),
                        |u| {
                            egui::ComboBox::from_id_salt("new_graph_model")
                                .selected_text(if model.is_empty() {
                                    "(none: empty graph)"
                                } else {
                                    model.as_str()
                                })
                                .width((u.available_width() - 8.0).max(80.0))
                                .height(300.0)
                                .show_ui(u, |u| {
                                    if u.selectable_label(model.is_empty(), "(none: empty graph)")
                                        .clicked()
                                    {
                                        model.clear();
                                    }
                                    for m in &models {
                                        if u.selectable_label(model == *m, m).clicked() {
                                            model = m.clone();
                                        }
                                    }
                                });
                        },
                    );
                    match (&err, &path) {
                        (Some(e), _) => {
                            u.label(RichText::new(e).color(PALETTE.error).small());
                        }
                        (None, Ok(p)) if exists => {
                            u.label(
                                RichText::new(format!("{p} already exists"))
                                    .color(PALETTE.error)
                                    .small(),
                            );
                        }
                        (None, Ok(p)) => widgets::hint(
                            u,
                            &match attach_to {
                                Some(id) => format!(
                                    "Creates {p} and makes {}'s animator use it",
                                    core.active_world().name(id)
                                ),
                                None => format!("Creates {p}"),
                            },
                        ),
                        _ => {}
                    }
                    buttons(u, "Create", err.is_none() && !exists)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if let (true, Ok(p)) = (ok, &path) {
                ui.dialog = None;
                let r = core.create_anim_graph(p, Some(model.as_str()));
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    if let Some(id) = attach_to {
                        let r = core.assign_anim_graph(id, &p);
                        if ui
                            .report(r, |_| format!("Created {p} and assigned it"))
                            .is_some()
                            && core.add_locomotion_driver(id, &p).unwrap_or(false)
                        {
                            ui.status(format!(
                                "Created {p}: its speed follows how the object moves (Animator → Drive parameters)"
                            ));
                        }
                    }
                    super::assets::refresh(core, ui, true);
                    super::anim_graph_ui::open(ui, &p);
                }
            } else {
                ui.dialog = Some(Dialog::NewAnimGraph {
                    dir,
                    name,
                    model,
                    attach_to,
                });
            }
        }
        Dialog::CreatePrefab(id, mut path) => {
            let err = path_error(&path, ".prefab.ron");
            let exists = err.is_none() && core.project_dir.join(path.trim()).is_file();
            // Saving an instance root makes a variant of its prefab.
            let base = core.prefab_info(id).filter(|m| m.is_root).map(|m| m.path);
            let ((ok, cancel), esc) = modal(
                ctx,
                "prefab",
                if base.is_some() {
                    "Save as Prefab Variant"
                } else {
                    "Save as Prefab"
                },
                icons::PACKAGE,
                420.0,
                |u| {
                    widgets::row(u, "Path", |u| name_field(u, &mut path, true));
                    if let Some(e) = &err {
                        u.label(RichText::new(e).color(PALETTE.error).small());
                    }
                    if exists {
                        u.label(
                            RichText::new(format!(
                                "{}  A prefab with this name already exists. Saving replaces it, and instances of it in other scenes may lose their overrides.",
                                icons::WARNING
                            ))
                            .color(PALETTE.warning)
                            .small(),
                        );
                    }
                    match &base {
                        Some(base) => widgets::hint(
                            u,
                            &format!(
                                "A variant of {base}: it keeps this instance's changes as its own, and later edits of {base} still reach it. This instance becomes an instance of the variant."
                            ),
                        ),
                        None => widgets::hint(
                            u,
                            "Saves this entity and its children so you can place copies from the Assets panel.",
                        ),
                    }
                    buttons(u, if exists { "Replace" } else { "Save" }, err.is_none())
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.create_prefab_with(id, path.trim(), exists);
                if let Some(p) = ui.report(r, |p| format!("Saved prefab {p}")) {
                    ui.toast(ember_runtime::LogLevel::Info, format!("Prefab saved: {p}"));
                    super::assets::refresh(core, ui, true);
                }
            } else {
                ui.dialog = Some(Dialog::CreatePrefab(id, path));
            }
        }
        Dialog::RenameAsset { from, mut to } => {
            let dir = from
                .rfind('/')
                .map_or(String::new(), |i| from[..i].to_string());
            let target = if dir.is_empty() {
                to.trim().to_string()
            } else {
                format!("{dir}/{}", to.trim())
            };
            let invalid = to.trim().is_empty()
                || to.contains('/')
                || to.contains('\\')
                || to.starts_with('.');
            let ((ok, cancel), esc) =
                modal(ctx, "rename", "Rename", icons::PENCIL_SIMPLE, 400.0, |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut to, true));
                    widgets::hint(u, "References in the open scene are updated automatically.");
                    buttons(u, "Rename", !invalid && target != from)
                });
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.rename_asset(&from, &target);
                if let Some(p) = ui.report(r, |p| format!("Renamed to {p}")) {
                    rename_open_documents(ui, &from, &p);
                    super::assets::refresh(core, ui, true);
                }
            } else {
                ui.dialog = Some(Dialog::RenameAsset { from, to });
            }
        }
        Dialog::DuplicateArray {
            mut count,
            mut offset,
        } => {
            let ((ok, cancel), esc) = modal(
                ctx,
                "duplicate_array",
                "Duplicate Array",
                icons::DOTS_THREE,
                380.0,
                |u| {
                    widgets::row(u, "Copies", |u| {
                        let r = u.add(
                            egui::DragValue::new(&mut count)
                                .range(1..=crate::core::MAX_ARRAY_COPIES),
                        );
                        autofocus(u, &r, None);
                        r
                    });
                    widgets::row(u, "Offset", |u| {
                        let mut v = Vec3::from_array(offset);
                        let changed = widgets::vec3_fields(u, &mut v, 0.05);
                        if v.is_finite() {
                            offset = v.to_array();
                        }
                        changed
                    });
                    widgets::hint(
                        u,
                        "Each copy is shifted by the offset (world metres) from the previous one; 1 copy duplicates with an offset. One undo step.",
                    );
                    buttons(u, "Duplicate", count >= 1)
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                super::level_tools::run_array_duplicate(core, ui, count, offset);
            } else {
                ui.dialog = Some(Dialog::DuplicateArray { count, offset });
            }
        }
        Dialog::DeleteObjects { ids, entities } => {
            let ((ok, cancel), esc) =
                modal(ctx, "delete_objects", "Delete", icons::TRASH, 420.0, |u| {
                    let names: Vec<String> = ids
                        .iter()
                        .take(4)
                        .map(|id| core.active_world().name(*id))
                        .collect();
                    let more = ids.len().saturating_sub(names.len());
                    let list = if more > 0 {
                        format!("{} and {more} more", names.join(", "))
                    } else {
                        names.join(", ")
                    };
                    u.label(
                        RichText::new(format!(
                            "Delete {} objects ({entities} entities)?",
                            ids.len()
                        ))
                        .strong(),
                    );
                    u.label(RichText::new(list).color(PALETTE.text_dim));
                    widgets::hint(u, "One undo step: Edit → Undo brings them all back.");
                    buttons(u, "Delete", true)
                });
            if cancel || esc {
                ui.dialog = None;
                ui.status("Nothing deleted");
            } else if ok {
                ui.dialog = None;
                commands::delete_roots(core, ui, ids);
            } else {
                ui.dialog = Some(Dialog::DeleteObjects { ids, entities });
            }
        }
        Dialog::DeleteAsset { path, usages } => {
            let mut show = false;
            let width = if usages.is_empty() { 400.0 } else { 520.0 };
            let ((ok, cancel), esc) = modal(ctx, "delete", "Delete", icons::TRASH, width, |u| {
                show = super::asset_tools::delete_dialog_body(u, &path, &usages);
                let label = if usages.is_empty() {
                    "Delete"
                } else {
                    "Delete anyway"
                };
                buttons(u, label, true)
            });
            if show {
                ui.dialog = None;
                super::search_panel::show_usages(core, ui, &path);
            } else if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = core.delete_asset(&path);
                if ui.report(r, |_| format!("Deleted {path}")).is_some() {
                    ui.scripts.remove(&path);
                    super::assets::refresh(core, ui, true);
                }
            }
        }
        Dialog::NewFolder { parent, mut name } => {
            let ((ok, cancel), esc) = modal(
                ctx,
                "newfolder",
                "New Folder",
                icons::FOLDER_PLUS,
                360.0,
                |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    buttons(u, "Create", !name.trim().is_empty() && !name.contains('/'))
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let p = if parent.is_empty() {
                    name.trim().to_string()
                } else {
                    format!("{parent}/{}", name.trim())
                };
                let r = core.create_folder(&p);
                if let Some(p) = ui.report(r, |p| format!("Created {p}")) {
                    ui.assets.dir = p;
                    super::assets::refresh(core, ui, true);
                }
            } else {
                ui.dialog = Some(Dialog::NewFolder { parent, name });
            }
        }
        Dialog::ProjectSettings(draft) => {
            super::project_settings_ui::show(ctx, core, ui, draft);
        }
        Dialog::SaveLayout { mut name } => {
            let check = super::layouts::layout_name(&name);
            let exists = check
                .as_ref()
                .is_ok_and(|n| ui.prefs.layouts.contains_key(n));
            let ((ok, cancel), esc) = modal(
                ctx,
                "savelayout",
                "Save Layout",
                icons::SQUARES_FOUR,
                360.0,
                |u| {
                    widgets::row(u, "Name", |u| name_field(u, &mut name, false));
                    if exists {
                        u.label(
                            RichText::new("A layout of this name is replaced")
                                .small()
                                .color(PALETTE.warning),
                        );
                    }
                    u.label(
                        RichText::new(
                            "Saved layouts are kept in your editor preferences and \
                             listed in View › Layout in every project.",
                        )
                        .small()
                        .color(PALETTE.text_faint),
                    );
                    buttons(u, if exists { "Replace" } else { "Save" }, check.is_ok())
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                let r = super::layouts::save_named(ui, &name);
                match r {
                    Ok(n) => ui.status(format!("Saved layout `{n}`")),
                    Err(e) => ui.error(e),
                }
            } else {
                ui.dialog = Some(Dialog::SaveLayout { name });
            }
        }
        Dialog::DiskConflict(then) => super::data_safety::conflict_dialog(ctx, core, ui, then),
        Dialog::Recover(sessions) => super::data_safety::recovery_dialog(ctx, core, ui, sessions),
        Dialog::RelinkPrefab(state) => super::data_safety::relink_dialog(ctx, core, ui, *state),
        Dialog::CloseScript(path) => {
            let ((save, discard, cancel), esc) = modal(
                ctx,
                "closescript",
                "Unsaved script",
                icons::WARNING,
                400.0,
                |u| {
                    u.label(format!("Save changes to {path} before closing?"));
                    u.add_space(12.0);
                    let mut r = (false, false, false);
                    button_row(u, |u| {
                        if widgets::primary_button(u, "Save").clicked() {
                            r.0 = true;
                        }
                        if u.add(
                            egui::Button::new(RichText::new("Don't save").color(PALETTE.error))
                                .min_size(egui::vec2(90.0, 26.0)),
                        )
                        .clicked()
                        {
                            r.1 = true;
                        }
                        if u.add(egui::Button::new("Cancel").min_size(egui::vec2(80.0, 26.0)))
                            .clicked()
                        {
                            r.2 = true;
                        }
                    });
                    r
                },
            );
            if cancel || esc {
                ui.dialog = None;
            } else if save || discard {
                ui.dialog = None;
                super::script_editor::close(core, ui, &path, save);
            }
        }
        Dialog::PlayWithErrors(problems) => {
            let mut open: Option<(String, usize, usize)> = None;
            let ((ok, cancel), esc) = modal(
                ctx,
                "playerrors",
                "Scripts have problems",
                icons::WARNING_CIRCLE,
                480.0,
                |u| {
                    u.label("These scripts used by the scene have problems and will not run:");
                    u.add_space(4.0);
                    egui::ScrollArea::vertical().max_height(220.0).show(u, |u| {
                        for (path, line, col, msg) in &problems {
                            let text = if *line > 0 {
                                format!("{}  {path}:{line}  {msg}", icons::WARNING_CIRCLE)
                            } else {
                                format!("{}  {path}  {msg}", icons::WARNING_CIRCLE)
                            };
                            if u.add(
                                egui::Label::new(
                                    RichText::new(text).color(PALETTE.error).monospace(),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_text("Open at this line")
                            .clicked()
                            {
                                open = Some((path.clone(), *line, *col));
                            }
                        }
                    });
                    buttons(u, "Play anyway", true)
                },
            );
            if let Some((p, l, c)) = open {
                ui.dialog = None;
                if l > 0 {
                    super::external_editor::open_script(core, ui, &p, Some((l, c)));
                }
            } else if cancel || esc {
                ui.dialog = None;
            } else if ok {
                ui.dialog = None;
                commands::start_play(core, ui);
            }
        }
        Dialog::Preferences => {
            let max_h = (ui.screen.y * 0.7).max(240.0);
            let (ok, esc) = modal(ctx, "prefs", "Preferences", icons::GEAR, 480.0, |u| {
                egui::ScrollArea::vertical().max_height(max_h).show(u, |u| {
                    preferences_body(u, ui);
                });
                u.add_space(10.0);
                button_row(u, |u| widgets::primary_button(u, "Done").clicked()).inner
            });
            if ok || esc {
                if ui.dialog == Some(Dialog::Preferences) {
                    ui.dialog = None;
                }
                ui.prefs_save_now |= ui.prefs_dirty;
            }
        }
        Dialog::Shortcuts => super::keymap_ui::dialog(ctx, ui, &super::plugins_ui::actions(core)),
        Dialog::InputActions => super::input_actions_ui::dialog(ctx, core, ui),
        Dialog::About => {
            let (done, esc) = modal(ctx, "about", "About Ember", icons::FIRE, 380.0, |u| {
                u.label(format!("Ember Editor {}", env!("CARGO_PKG_VERSION")));
                u.label(
                    RichText::new("A 3D game engine with the Spark scripting language.")
                        .color(PALETTE.text_dim),
                );
                u.add_space(6.0);
                u.label(
                    RichText::new("Fonts: Inter, JetBrains Mono (OFL) · Icons: Phosphor (MIT)")
                        .small()
                        .color(PALETTE.text_faint),
                );
                u.add_space(8.0);
                button_row(u, |u| widgets::primary_button(u, "Close").clicked()).inner
            });
            if done || esc {
                ui.dialog = None;
            }
        }
    }
}

/// The rows of the Preferences window (also drawn offscreen by
/// `settings_search` to index them for the command palette).
pub fn preferences_body(u: &mut Ui, ui: &mut UiState) {
    let scope = super::settings_search::SettingsPlace::Preferences.scope();
    super::settings_search::set_scope(u.ctx(), Some(scope));
    let mut c = false;
    u.label(RichText::new("Interface").color(PALETTE.text_dim));
    c |= widgets::row(u, "UI scale", |u| {
        u.add(egui::Slider::new(&mut ui.prefs.ui_scale, 0.6..=2.5).step_by(0.05))
            .changed()
    });
    c |= widgets::bool_row(
        u,
        "Clear console on play",
        &mut ui.prefs.console_clear_on_play,
    );
    c |= widgets::row_with_tip(
        u,
        "Pause when the editor loses focus",
        Some(
            "Pause the game while the editor window is in the background and resume it when you come back. Off by default (like Unity): the game keeps running. Also in the Play menu.",
        ),
        |u| widgets::checkbox(u, &mut ui.prefs.pause_on_focus_loss).changed(),
    );
    c |= widgets::row_with_tip(
        u,
        "Restart at Play From Here spot",
        Some(
            "A game started with Play From Here (Ctrl+Shift+F5, or right-click in the scene) starts on that spot again when it restarts its scene (R in the templates). Off: a restart puts the player where the scene does.",
        ),
        |u| widgets::checkbox(u, &mut ui.prefs.play_from_restarts_on_spot).changed(),
    );
    c |= widgets::row_with_tip(
        u,
        "Simple inspector",
        Some(
            "The beginner's view of the Inspector and Scene Settings: advanced settings left at their defaults are hidden and some rows have plainer names. Also in the Inspector's header and View ▸ Simple inspector.",
        ),
        |u| widgets::checkbox(u, &mut ui.prefs.inspector_simple).changed(),
    );
    u.add_space(6.0);
    u.label(RichText::new("Scene view camera").color(PALETTE.text_dim));
    c |= widgets::f32_row(
        u,
        "Fly speed",
        &mut ui.prefs.camera_speed,
        0.05,
        0.05..=50.0,
    );
    c |= widgets::f32_row(
        u,
        "Look sensitivity",
        &mut ui.prefs.look_sensitivity,
        0.05,
        0.1..=5.0,
    );
    c |= widgets::bool_row(u, "Invert Y", &mut ui.prefs.invert_y);
    c |= widgets::row_with_tip(
        u,
        "Middle drag",
        Some(
            "Pan: Shift+middle orbits. Orbit: Shift+middle pans. Ctrl+middle zooms in both. Neither needs Alt, which many window managers take for moving windows.",
        ),
        |u| {
            let mut changed = false;
            for (mode, name) in [
                (super::view_tools::MiddleDrag::Pan, "Pan"),
                (super::view_tools::MiddleDrag::Orbit, "Orbit"),
            ] {
                changed |= u
                    .radio_value(&mut ui.prefs.middle_drag, mode, name)
                    .on_hover_text(mode.label())
                    .changed();
            }
            changed
        },
    );
    c |= widgets::row_with_tip(
        u,
        "Orbit modifier",
        Some(
            "Held with a left drag to orbit, with a right drag to zoom (Alt in Unity and Unreal). Automatic uses Alt, or Ctrl+Alt where the window manager moves windows on Alt+drag (Xfce, Cinnamon, MATE, KDE Plasma 5…). Alt+middle drag and dragging the orientation widget orbit with any choice.",
        ),
        |u| {
            let mut changed = false;
            u.vertical(|u| {
                u.horizontal_wrapped(|u| {
                    for o in super::view_tools::OrbitModifier::ALL {
                        changed |= u
                            .radio_value(&mut ui.prefs.orbit_modifier, o, o.label())
                            .changed();
                    }
                });
                if ui.prefs.orbit_modifier == super::view_tools::OrbitModifier::Auto {
                    let here = super::view_tools::OrbitModifier::Auto.effective();
                    u.label(
                        RichText::new(if super::wm_drag::takes_alt() {
                            format!(
                                "Here: {} (the window manager moves windows on Alt+drag)",
                                here.label()
                            )
                        } else {
                            format!("Here: {}", here.label())
                        })
                        .small()
                        .color(PALETTE.text_dim),
                    );
                }
            });
            changed
        },
    );
    c |= widgets::bool_row(u, "Orbit around selection", &mut ui.prefs.orbit_selection);
    c |= widgets::bool_row(u, "Compact hierarchy rows", &mut ui.prefs.hierarchy_compact);
    c |= widgets::row_with_tip(
        u,
        "Click selects",
        Some(
            "Group first: a click on a part of an imported model, prefab instance, blockout piece or Ctrl+G group selects the whole; click again for the part (Unity). Parts of plain parents and folders are picked directly. Object: a click selects exactly the object under the cursor (Godot). Locked objects (hierarchy lock icon) are never picked.",
        ),
        |u| {
            let mut changed = false;
            for (direct, name) in [(false, "Group first"), (true, "Object")] {
                changed |= u
                    .radio_value(&mut ui.prefs.direct_pick, direct, name)
                    .changed();
            }
            changed
        },
    );
    c |= widgets::row_with_tip(
        u,
        "Handle size",
        Some(
            "Size of the move/rotate/scale gizmo and the resize and blockout handles, and how close the mouse must be to grab them. Raise it on a touchpad or a small high-DPI screen.",
        ),
        |u| {
            u.add(
                egui::Slider::new(&mut ui.prefs.handle_scale, crate::gizmo::HANDLE_SCALE_RANGE)
                    .step_by(0.05),
            )
            .changed()
        },
    );
    u.add_space(6.0);
    u.label(RichText::new("Snapping").color(PALETTE.text_dim));
    c |= widgets::f32_row(
        u,
        "Move step",
        &mut ui.prefs.snap_translate,
        0.01,
        0.001..=1000.0,
    );
    c |= widgets::f32_row(
        u,
        "Rotate step (°)",
        &mut ui.prefs.snap_rotate,
        0.5,
        0.1..=180.0,
    );
    c |= widgets::f32_row(
        u,
        "Scale step",
        &mut ui.prefs.snap_scale,
        0.01,
        0.001..=100.0,
    );
    u.add_space(6.0);
    if super::keymap_ui::prefs_section(u, ui) {
        ui.prefs_save_now = true;
        c = true;
    }
    u.add_space(6.0);
    u.label(RichText::new("Script editor").color(PALETTE.text_dim));
    c |= widgets::row_with_tip(
        u,
        "Soft wrap long lines",
        Some(
            "Wrap long lines at the editor's edge instead of scrolling sideways (Alt+Z, also in the editor's ⋮ menu).",
        ),
        |u| widgets::checkbox(u, &mut ui.prefs.code_soft_wrap).changed(),
    );
    c |= widgets::row_with_tip(
        u,
        "Font ligatures",
        Some(
            "Draw -> != >= … as joined symbols in code. Never inside strings or comments. Off by default: every character shows as typed.",
        ),
        |u| widgets::checkbox(u, &mut ui.prefs.code_ligatures).changed(),
    );
    u.add_space(6.0);
    // Not sanitized while typing (an emptied command field would
    // snap back); saved when the window closes.
    if super::external_editor::prefs_section(u, ui) {
        ui.prefs_dirty = true;
    }
    if c {
        ui.prefs.sanitize();
        ui.prefs_dirty = true;
    }
    super::settings_search::set_scope(u.ctx(), None);
}

/// Moves open script documents and their tabs after a file or folder rename.
pub fn rename_open_documents(ui: &mut UiState, from: &str, to: &str) {
    let remap = |p: &str| -> Option<String> {
        if p == from {
            Some(to.to_string())
        } else {
            p.strip_prefix(&format!("{from}/"))
                .map(|rest| format!("{to}/{rest}"))
        }
    };
    let keys: Vec<String> = ui.scripts.keys().cloned().collect();
    for k in keys {
        if let Some(n) = remap(&k)
            && let Some(doc) = ui.scripts.remove(&k)
        {
            ui.scripts.insert(n, doc);
        }
    }
    for (_, tab) in ui.dock.iter_all_tabs_mut() {
        if let super::state::Tab::Script(p) = tab
            && let Some(n) = remap(p)
        {
            *p = n;
        }
    }
}

/// Fills a new scene with a camera, a sun and a floor so it is not a void.
pub fn starter_content(core: &mut EditorCore) {
    use ember_runtime::core::{
        BodyType, Camera, Collider, DirectionalLight, Material, MeshRenderer, Primitive, RigidBody,
    };
    let _ = core.edit("Starter content", |w, _| {
        let cam = w.spawn_named("Main Camera");
        let _ = w.insert(
            cam,
            Transform::from_translation(Vec3::new(0.0, 4.0, 9.0)).looking_at(Vec3::ZERO, Vec3::Y),
        );
        let _ = w.insert(cam, Camera::default());
        let sun = w.spawn_named("Sun");
        let _ = w.insert(
            sun,
            Transform::from_translation(Vec3::new(4.0, 8.0, 4.0)).looking_at(Vec3::ZERO, Vec3::Y),
        );
        let _ = w.insert(sun, DirectionalLight::default());
        let floor = w.spawn_named("Floor");
        let mut t = Transform::from_translation(Vec3::new(0.0, -0.1, 0.0));
        t.scale = Vec3::new(20.0, 0.2, 20.0);
        let _ = w.insert(floor, t);
        let _ = w.insert(
            floor,
            MeshRenderer::primitive(Primitive::Cube, Material::color(Vec3::splat(0.55))),
        );
        let _ = w.insert(
            floor,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        );
        let _ = w.insert(floor, Collider::default());
        Ok(())
    });
    let _ = Script::default();
}

/// Draws the command palette (Ctrl+K): fuzzy search over commands, assets,
/// entities and components to add (see [`super::palette`]).
pub fn palette(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(mut st) = ui.palette.take() else {
        return;
    };
    let items = super::palette::entries(ctx, core, ui, &st.query);
    if st.index >= items.len() {
        st.index = items.len().saturating_sub(1);
    }
    let mut chosen: Option<super::palette::PaletteAction> = None;
    let mut close = false;
    let (up, down, enter, esc) = ctx.input(|i| {
        (
            i.key_pressed(Key::ArrowUp),
            i.key_pressed(Key::ArrowDown),
            i.key_pressed(Key::Enter),
            i.key_pressed(Key::Escape),
        )
    });
    if up {
        st.index = st.index.saturating_sub(1);
    }
    if down && st.index + 1 < items.len() {
        st.index += 1;
    }
    if enter && let Some(it) = items.get(st.index) {
        chosen = Some(it.action.clone());
    }
    if esc {
        close = true;
    }
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("palette"))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(screen.center().x, screen.min.y + 80.0))
        .show(ctx, |a| {
            egui::Frame::popup(&ctx.global_style())
                .inner_margin(10)
                .corner_radius(8)
                .show(a, |a| {
                    a.set_width(560.0);
                    let r = widgets::search_field(
                        a,
                        &mut st.query,
                        "Type a command, asset or object name, or ask (\"how do I make a coin\")…",
                    );
                    r.request_focus();
                    if r.changed() {
                        st.index = 0;
                    }
                    a.add_space(6.0);
                    // The area remembers last frame's size: ask for the
                    // rows' height so the list grows when results appear.
                    let rows_h = items.len() as f32 * (a.spacing().interact_size.y + 4.0);
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .min_scrolled_height(rows_h.min(360.0))
                        .show(a, |a| {
                            for (i, entry) in items.iter().enumerate() {
                                let (label, right, item) =
                                    (&entry.label, &entry.hint, &entry.action);
                                let sel = i == st.index;
                                let resp = a
                                    .horizontal(|a| {
                                        let r = a.selectable_label(sel, label.as_str());
                                        a.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |a| {
                                                a.label(
                                                    RichText::new(right)
                                                        .small()
                                                        .color(PALETTE.text_faint),
                                                );
                                            },
                                        );
                                        r
                                    })
                                    .inner;
                                if sel {
                                    resp.scroll_to_me(None);
                                }
                                if resp.clicked() {
                                    chosen = Some(item.clone());
                                }
                            }
                            if items.is_empty() {
                                a.label(RichText::new("No results").color(PALETTE.text_faint));
                            }
                        });
                });
        });
    if ctx.input(|i| i.pointer.any_pressed()) && !ctx.is_pointer_over_egui() {
        close = true;
    }
    if let Some(action) = chosen {
        ui.palette = None;
        super::palette::run(ctx, core, ui, action);
        return;
    }
    if !close {
        ui.palette = Some(st);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_graphs_land_in_the_projects_animation_folder() {
        let dirs = |d: &[&str]| d.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // The browsed folder wins when it is an animation folder.
        assert_eq!(
            default_anim_graph_dir("art/anims", &dirs(&["assets/anim"])),
            "art/anims"
        );
        // Else the project's own (a tester's graph went to a new assets/animation next to
        // the existing assets/anim).
        assert_eq!(
            default_anim_graph_dir(
                "scripts",
                &dirs(&["assets", "assets/anim", "assets/models/anim_x", "anim"])
            ),
            "assets/anim"
        );
        assert_eq!(
            default_anim_graph_dir("", &dirs(&["Animations", "scripts"])),
            "Animations"
        );
        assert_eq!(
            default_anim_graph_dir("scripts", &dirs(&["scripts"])),
            "assets/animation"
        );
    }

    /// The height of a modal with `lines` rows above the OK / Cancel row,
    /// after a few frames (egui sizes areas from the previous frame).
    fn modal_height(ctx: &egui::Context, lines: usize) -> f32 {
        modal_height_with(ctx, lines, &|u| {
            buttons(u, "OK", true);
        })
    }

    /// The height of a modal with `lines` labels and then `row`.
    fn modal_height_with(ctx: &egui::Context, lines: usize, row: &dyn Fn(&mut Ui)) -> f32 {
        let mut height = 0.0;
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 900.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let ctx = ui.ctx().clone();
                modal(&ctx, "height-test", "Test", icons::EXPORT, 400.0, |u| {
                    for i in 0..lines {
                        u.label(format!("line {i}"));
                    }
                    row(u);
                    height = u.min_rect().height();
                });
            });
            out.textures_delta.clear();
        }
        height
    }

    #[test]
    fn modals_shrink_when_their_content_does() {
        // Testers saw the Export dialog keep its tall size after switching
        // to a target with less text.
        let ctx = egui::Context::default();
        let short = modal_height(&ctx, 2);
        let tall = modal_height(&ctx, 20);
        assert!(tall > short + 100.0, "{tall} vs {short}");
        let again = modal_height(&ctx, 2);
        assert!((again - short).abs() < 1.0, "{again} vs {short}");
        // The other dialogs' rows (Preferences, Shortcuts, About, unsaved
        // changes) use the same fixed-height row.
        let ctx = egui::Context::default();
        let row = |u: &mut Ui| {
            button_row(u, |u| {
                let _ = widgets::primary_button(u, "Close");
                let _ = u.button("Don't save");
            });
        };
        let short = modal_height_with(&ctx, 2, &row);
        let tall = modal_height_with(&ctx, 20, &row);
        let again = modal_height_with(&ctx, 2, &row);
        assert!(short < 120.0, "{short}");
        assert!(tall > short + 100.0, "{tall} vs {short}");
        assert!((again - short).abs() < 1.0, "{again} vs {short}");
    }

    #[test]
    fn new_materials_default_to_the_materials_folder() {
        assert_eq!(default_material_dir("assets/models"), "assets/materials");
        assert_eq!(default_material_dir(""), "assets/materials");
        assert_eq!(default_material_dir("art/Materials"), "art/Materials");
        assert_eq!(
            new_material_path(" assets/materials/ ", "Moss").unwrap(),
            "assets/materials/Moss.material.ron"
        );
        assert!(new_material_path("../outside", "Moss").is_err());
    }

    #[test]
    fn new_script_paths_accept_sub_folders_and_stay_in_the_project() {
        assert_eq!(
            new_script_path("scripts", "Player").unwrap(),
            "scripts/player.spk"
        );
        assert_eq!(
            new_script_path("scripts", "lib/combat").unwrap(),
            "scripts/lib/combat.spk"
        );
        assert_eq!(
            new_script_path("scripts/lib", " Enemy AI.spk ").unwrap(),
            "scripts/lib/enemy_ai.spk"
        );
        assert_eq!(
            new_script_path("", "lib\\util").unwrap(),
            "lib/util.spk",
            "backslashes are folders too"
        );
        assert!(new_script_path("scripts", "  ").is_err());
        assert!(new_script_path("scripts", "lib/").is_err());
        assert!(new_script_path("scripts", "../x").is_err());
        assert!(new_script_path("scripts", "a//b").is_err());
        assert!(new_script_path("scripts", "/etc/x").is_err());
        assert!(new_script_path("..", "x").is_err());
        assert!(new_script_path("scripts", ".hidden/x").is_err());
        // Where a script goes by default.
        assert_eq!(default_script_dir("", false), "scripts");
        assert_eq!(default_script_dir("textures", false), "scripts");
        assert_eq!(default_script_dir("scripts/lib", false), "scripts/lib");
        assert_eq!(default_script_dir("textures", true), "textures");
        assert_eq!(default_script_dir("", true), "scripts");
    }

    #[test]
    fn new_data_asset_paths_and_names() {
        assert_eq!(
            new_data_asset_path("items", " Iron Sword ").unwrap(),
            "items/Iron_Sword.data.ron"
        );
        assert_eq!(new_data_asset_path("", "a.data.ron").unwrap(), "a.data.ron");
        assert!(new_data_asset_path("items", "").is_err());
        assert!(new_data_asset_path("items", "../x").is_err());
        assert_eq!(data_asset_name("EnemyStats"), "new_enemy_stats");
        assert!(matches!(
            new_data_asset("assets/items"),
            Dialog::NewDataAsset { dir, .. } if dir == "assets/items"
        ));
        assert!(matches!(
            new_data_asset("scripts"),
            Dialog::NewDataAsset { dir, .. } if dir == "assets/data"
        ));
    }

    #[test]
    fn new_material_paths() {
        assert_eq!(
            new_material_path("art", " Rusty Metal ").unwrap(),
            "art/Rusty_Metal.material.ron"
        );
        assert_eq!(
            new_material_path("", "red.material.ron").unwrap(),
            "red.material.ron"
        );
        assert!(new_material_path("art", "  ").is_err());
        assert!(new_material_path("art", "../x").is_err());
        assert!(new_material_path("art", ".hidden").is_err());
    }

    #[test]
    fn save_as_onto_another_existing_file_needs_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_asset_text("scenes/other.scene.ron", "(version: 1, entities: [])")
            .unwrap();
        assert!(save_as_replaces(&core, "scenes/other.scene.ron"));
        assert!(save_as_replaces(&core, " scenes/other.scene.ron "));
        assert!(!save_as_replaces(&core, "scenes/free.scene.ron"));
        let own = core.scene_path.clone();
        assert!(
            !save_as_replaces(&core, &own),
            "its own file is a plain save"
        );
    }

    #[test]
    fn renaming_moves_open_script_tabs() {
        let mut ui = UiState::default();
        ui.scripts
            .insert("scripts/a.spk".into(), Default::default());
        ui.open_tab(super::super::state::Tab::Script("scripts/a.spk".into()));
        ui.apply_tab_requests();
        rename_open_documents(&mut ui, "scripts", "code");
        assert!(ui.scripts.contains_key("code/a.spk"));
        assert!(ui.has_tab(&super::super::state::Tab::Script("code/a.spk".into())));
        assert!(!ui.has_tab(&super::super::state::Tab::Script("scripts/a.spk".into())));
    }

    #[test]
    fn path_validation() {
        assert!(path_error("", ".spk").is_some());
        assert!(path_error("../x.spk", ".spk").is_some());
        assert!(path_error("scripts/x.txt", ".spk").is_some());
        assert!(path_error("scripts/x.spk", ".spk").is_none());
    }

    #[test]
    fn starter_content_is_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/b.scene.ron", "B").unwrap();
        starter_content(&mut core);
        assert_eq!(core.world.len(), 3);
        assert!(core.world.find_by_name("Floor").is_some());
        core.undo().unwrap();
        assert_eq!(core.world.len(), 0);
    }
}
