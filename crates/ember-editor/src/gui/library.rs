//! The **Starter Content** panel: browse the editor's built-in library of models,
//! materials, sounds and music ([`crate::starter_content`]) and use an item in one step.
//!
//! A beginner's first question after "how do I make a coin?" is "where do I get a coin
//! sound?". This panel answers it without leaving the editor, the way Roblox Studio's
//! Toolbox or Unity's starter assets do: every item has a picture (or plays when its
//! button is pressed) and a sentence saying what it is for, and using it is one gesture.
//!
//! * **Drag** a tile into the scene, onto an object in the hierarchy, or onto an asset
//!   field of the inspector: the item is copied into the project (`assets/starter/...`)
//!   when the drag starts, and from then on it is an ordinary project asset, so every
//!   existing drop target works with it unchanged. A drag dropped on nothing takes the
//!   copy back, so browsing leaves no files behind.
//! * **Double-click** does the obvious thing: a model is placed in front of the camera,
//!   a material goes onto the selected objects, a sound plays.
//! * The buttons under the search field do the same, plus **Add to project** (copy only).
//!
//! The decisions are in testable functions ([`add`], [`use_item`], [`begin_drag`],
//! [`end_drag`]); [`show`] only draws.

use egui::{Align2, Color32, CornerRadius, FontId, RichText, Sense, Stroke, Ui};

use super::state::UiState;
use super::theme::PALETTE;
use super::{commands, icons, widgets};
use crate::core::EditorCore;
use crate::starter_content::{self, Category, StarterItem};
use ember_runtime::core::assets::AssetSource;

/// Panel state: the search, the category shown and the selected item.
#[derive(Debug, Default)]
pub struct LibraryState {
    /// Search text (name, description or category).
    pub filter: String,
    /// The category shown (`None`: all).
    pub category: Option<Category>,
    /// The selected item's library id.
    pub selected: Option<&'static str>,
    /// The item being dragged out of the panel, with the files the drag wrote.
    pub drag: Option<StarterDrag>,
}

/// An item dragged out of the panel: what was copied into the project for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StarterDrag {
    /// The project path being dragged (also in `UiState::dragging_asset`).
    pub path: String,
    /// Files the drag wrote (removed again when it is dropped on nothing).
    pub written: Vec<String>,
}

/// What double-clicking (or the main button) does with an item, for its label.
pub fn use_label(item: &StarterItem) -> &'static str {
    match item.category {
        Category::Models => "Place in scene",
        Category::Materials => "Apply to selection",
        Category::Sounds | Category::Music => "Play",
    }
}

/// The icon of a category (for tiles without a picture and the filter chips).
pub fn category_icon(c: Category) -> &'static str {
    match c {
        Category::Models => icons::CUBE,
        Category::Materials => icons::PALETTE,
        Category::Sounds => icons::SPEAKER_HIGH,
        Category::Music => icons::MUSIC_NOTES,
    }
}

/// Copies `item` into the project (if it is not there yet) and says so in the status
/// bar. Returns the project path.
pub fn add(core: &mut EditorCore, ui: &mut UiState, item: &StarterItem) -> Option<String> {
    let r = core.add_starter_content(item.id);
    let added = ui.report(r, |a| {
        if a.written.is_empty() {
            format!("{} is already in your project: {}", item.name, a.path)
        } else {
            format!(
                "Added {} to your project: {} (exported with your game)",
                item.name, a.path
            )
        }
    })?;
    super::assets::refresh(core, ui, true);
    Some(added.path)
}

/// The item's main action: a model is placed in the scene, a material is applied to
/// the selected objects, a sound plays (or stops when it is playing).
pub fn use_item(core: &mut EditorCore, ui: &mut UiState, item: &StarterItem) {
    match item.category {
        Category::Models => {
            if let Some(path) = add(core, ui, item) {
                commands::drop_asset(core, ui, &path, None, None);
            }
        }
        Category::Materials => {
            let targets = core.selection.ids().to_vec();
            if targets.is_empty() {
                ui.status(format!(
                    "Select the objects that should look like {} first (or drag it onto one)",
                    item.name
                ));
                return;
            }
            if let Some(path) = add(core, ui, item) {
                for id in targets {
                    commands::assign_material(core, ui, id, &path);
                }
            }
        }
        Category::Sounds | Category::Music => toggle_sound(core, ui, item),
    }
}

/// The preview name of a library sound (what the sound preview reports as playing).
fn preview_name(item: &StarterItem) -> String {
    format!("starter:{}", item.id)
}

/// Is `item` the sound playing in the preview?
pub fn is_playing(core: &EditorCore, item: &StarterItem) -> bool {
    super::asset_tools::is_previewing(core, &preview_name(item))
}

/// Plays a library sound, or stops it when it is the one playing.
pub fn toggle_sound(core: &mut EditorCore, ui: &mut UiState, item: &StarterItem) {
    if is_playing(core, item) {
        core.stop_sound_preview();
        return;
    }
    let r = core.preview_starter_sound(item.id);
    ui.report(r, |d| format!("Playing {} ({d:.1} s)", item.name));
}

/// Starts dragging `item` out of the panel: it is copied into the project so every drop
/// target (scene, hierarchy, inspector fields, asset folders) takes it as a project asset.
pub fn begin_drag(core: &mut EditorCore, ui: &mut UiState, item: &StarterItem) {
    let r = core.add_starter_content(item.id);
    if let Some(a) = ui.report(r, |a| format!("Drop {} where you want it", a.path)) {
        if !a.written.is_empty() {
            super::assets::refresh(core, ui, true);
        }
        ui.dragging_asset = Some(a.path.clone());
        ui.library.drag = Some(StarterDrag {
            path: a.path,
            written: a.written,
        });
    }
}

/// Ends a drag that came from the panel, once per frame after the drop targets had their
/// turn. `cancelled`: the drag was released over nothing (or Escape was pressed) while
/// `UiState::dragging_asset` still held it; the files the drag copied are removed again.
pub fn end_drag(core: &mut EditorCore, ui: &mut UiState, cancelled: bool) {
    let Some(drag) = ui.library.drag.as_ref() else {
        return;
    };
    let still_dragging = ui.dragging_asset.as_deref() == Some(drag.path.as_str());
    if still_dragging && !cancelled {
        return;
    }
    let drag = ui.library.drag.take();
    if let Some(d) = drag.filter(|d| still_dragging && cancelled && !d.written.is_empty()) {
        let r = core.remove_starter_files(&d.written);
        ui.report(r, |_| format!("Not used, so {} was not added", d.path));
        super::assets::refresh(core, ui, true);
    }
}

/// The picture of an item (decoded once, kept in egui's memory).
fn thumbnail(ctx: &egui::Context, item: &StarterItem) -> Option<egui::TextureId> {
    let png = item.thumbnail?;
    let key = egui::Id::unique(("starter_thumb", item.id));
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        return Some(t.id());
    }
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    let tex = ctx.load_texture(
        format!("starter:{}", item.id),
        color,
        egui::TextureOptions::LINEAR,
    );
    let id = tex.id();
    ctx.data_mut(|d| d.insert_temp(key, tex));
    Some(id)
}

/// Draws the panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    // Search and category chips.
    u.horizontal(|u| {
        let w = (u.available_width() * 0.4).clamp(120.0, 260.0);
        u.allocate_ui(egui::vec2(w, 24.0), |u| {
            widgets::search_field(u, &mut ui.library.filter, "Search: coin, jump, tree…");
        });
        let mut pick = |u: &mut Ui, label: String, value: Option<Category>| {
            let on = ui.library.category == value;
            if u.selectable_label(on, label).clicked() {
                ui.library.category = value;
            }
        };
        pick(u, "All".into(), None);
        for c in Category::ALL {
            pick(u, format!("{}  {}", category_icon(c), c.label()), Some(c));
        }
    });
    let items = starter_content::search(&ui.library.filter, ui.library.category);
    if ui
        .library
        .selected
        .is_some_and(|s| !items.iter().any(|i| i.id == s))
    {
        ui.library.selected = None;
    }
    details(u, core, ui);
    u.separator();
    if items.is_empty() {
        widgets::empty_state(
            u,
            icons::MAGNIFYING_GLASS,
            "Nothing matches",
            "Try another word, or pick All.",
        );
        return;
    }
    let tile = 92.0;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(u, |u| {
            u.horizontal_wrapped(|u| {
                u.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for item in items {
                    tile_widget(u, core, ui, item, tile);
                }
            });
        });
}

/// The selected item's description and buttons (or a hint when nothing is selected).
fn details(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(item) = ui.library.selected.and_then(starter_content::item) else {
        widgets::hint(
            u,
            "Free models, materials, sounds and music for your game. Drag one into the \
             scene or onto an object, or double-click it. What you use is copied into your \
             project (assets/starter) and exported with your game.",
        );
        return;
    };
    u.horizontal_wrapped(|u| {
        u.label(RichText::new(item.name).strong());
        u.label(RichText::new(item.description).color(PALETTE.text_dim));
    });
    u.horizontal(|u| {
        let label = if matches!(item.category, Category::Sounds | Category::Music)
            && is_playing(core, item)
        {
            format!("{}  Stop", icons::STOP)
        } else {
            let icon = match item.category {
                Category::Models => icons::PLUS,
                Category::Materials => icons::PAINT_BRUSH,
                Category::Sounds | Category::Music => icons::PLAY,
            };
            format!("{icon}  {}", use_label(item))
        };
        if widgets::primary_button(u, label).clicked() {
            use_item(core, ui, item);
        }
        let in_project = core.assets.exists(&item.project_path());
        let add_label = if in_project {
            format!("{}  In your project", icons::CHECK)
        } else {
            format!("{}  Add to project", icons::DOWNLOAD_SIMPLE)
        };
        let resp = u.add_enabled(!in_project, egui::Button::new(add_label));
        if resp.clicked() {
            add(core, ui, item);
        }
        if in_project
            && u.button(format!("{}  Show in Assets", icons::FOLDER_OPEN))
                .clicked()
        {
            let path = item.project_path();
            ui.assets.dir = super::assets::parent_dir(&path).to_string();
            ui.assets.selected = Some(path);
            ui.focus_tab(super::state::Tab::Assets);
        }
    });
}

fn tile_widget(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, item: &StarterItem, tile: f32) {
    let size = egui::vec2(tile, tile + 26.0);
    let (rect, resp) = u.allocate_exact_size(size, Sense::click_and_drag());
    let selected = ui.library.selected == Some(item.id);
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
        rect.min + egui::vec2(5.0, 5.0),
        egui::vec2(tile - 10.0, tile - 10.0),
    );
    let color = match item.category {
        Category::Models => Color32::from_rgb(0x7a, 0xb8, 0xf0),
        Category::Materials => Color32::from_rgb(0xd0, 0x8c, 0xe8),
        Category::Sounds => Color32::from_rgb(0x6c, 0xd0, 0x9a),
        Category::Music => Color32::from_rgb(0xf0, 0xb8, 0x5a),
    };
    if let Some(tex) = thumbnail(u.ctx(), item) {
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        p.rect_filled(img_rect, CornerRadius::same(4), PALETTE.bg_deep);
        p.image(tex, img_rect.shrink(1.0), uv, Color32::WHITE);
    } else {
        p.rect_filled(img_rect, CornerRadius::same(6), color.gamma_multiply(0.14));
        p.text(
            img_rect.center() - egui::vec2(0.0, 6.0),
            Align2::CENTER_CENTER,
            category_icon(item.category),
            FontId::proportional(30.0),
            color,
        );
    }
    if core.assets.exists(&item.project_path()) {
        // Already in the project: a small check in the corner.
        let c = img_rect.left_top() + egui::vec2(10.0, 10.0);
        p.circle_filled(c, 8.0, PALETTE.accent);
        p.text(
            c,
            Align2::CENTER_CENTER,
            icons::CHECK,
            FontId::proportional(10.0),
            Color32::WHITE,
        );
    }
    let galley = widgets::clipped_galley(
        &p,
        item.name,
        FontId::proportional(11.5),
        PALETTE.text,
        tile - 4.0,
        1,
    );
    let text_pos = egui::pos2(
        rect.center().x - galley.size().x.min(tile - 4.0) / 2.0,
        img_rect.max.y + 5.0,
    );
    p.galley(text_pos, galley, PALETTE.text);
    let resp = resp.on_hover_text(format!(
        "{}\n{}\nDrag into the scene or onto an object · double-click: {}",
        item.name,
        item.description,
        use_label(item).to_lowercase()
    ));
    // Sounds: a play button over the tile.
    let mut played = false;
    if matches!(item.category, Category::Sounds | Category::Music) {
        let s = 26.0;
        let r = egui::Rect::from_min_size(
            img_rect.center_bottom() - egui::vec2(s / 2.0, s + 6.0),
            egui::vec2(s, s),
        );
        let playing = is_playing(core, item);
        let b = u
            .interact(
                r,
                egui::Id::unique(("starter_play", item.id)),
                Sense::click(),
            )
            .on_hover_text(if playing { "Stop" } else { "Play" });
        let bg = if b.hovered() {
            PALETTE.accent
        } else {
            Color32::from_black_alpha(150)
        };
        u.painter()
            .rect_filled(r, CornerRadius::same((s / 2.0) as u8), bg);
        u.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            if playing { icons::STOP } else { icons::PLAY },
            FontId::proportional(13.0),
            Color32::WHITE,
        );
        if b.clicked() {
            ui.library.selected = Some(item.id);
            toggle_sound(core, ui, item);
            played = true;
        }
    }
    if resp.double_clicked() && !played {
        use_item(core, ui, item);
    } else if resp.clicked() && !played {
        ui.library.selected = Some(item.id);
    }
    if resp.drag_started() {
        ui.library.selected = Some(item.id);
        begin_drag(core, ui, item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::state::UiState;

    fn project() -> (tempfile::TempDir, EditorCore, UiState) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core, UiState::default())
    }

    #[test]
    fn every_item_has_a_main_action_and_an_icon() {
        for item in starter_content::ITEMS {
            assert!(!use_label(item).is_empty());
            assert!(!category_icon(item.category).is_empty());
        }
    }

    #[test]
    fn placing_a_model_adds_it_and_places_it() {
        let (dir, mut core, mut ui) = project();
        let tree = starter_content::item("models/tree.glb").unwrap();
        use_item(&mut core, &mut ui, tree);
        assert!(dir.path().join("assets/starter/models/tree.glb").exists());
        assert!(
            ui.actions.iter().any(|a| matches!(
                a,
                crate::gui::state::Action::ImportModel(p, Some(_)) if p == "assets/starter/models/tree.glb"
            )),
            "the tree is placed in the scene"
        );
        let status = ui.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
        assert!(!status.is_empty());
        // A coin arrives as a collectible, selected, with its script.
        let coin = starter_content::item("models/coin.glb").unwrap();
        use_item(&mut core, &mut ui, coin);
        let id = core.selection.primary().unwrap();
        assert_eq!(core.world.name(id), "Coin");
        assert_eq!(
            core.world
                .get::<ember_runtime::core::Script>(id)
                .map(|s| s.path.clone()),
            Some("scripts/coin.spk".to_string())
        );
        let status = ui.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
        assert!(status.contains("ready to play"), "{status}");
    }

    #[test]
    fn a_material_needs_a_selection_then_goes_onto_it() {
        let (dir, mut core, mut ui) = project();
        let mat = starter_content::item("materials/wood.material.ron").unwrap();
        use_item(&mut core, &mut ui, mat);
        assert!(
            !dir.path().join(mat.project_path()).exists(),
            "nothing copied without a target"
        );
        assert!(ui.status.as_ref().unwrap().0.contains("Select"));
        let id = core.create_entity("Box", None, None).unwrap();
        core.world
            .insert(id, ember_runtime::core::MeshRenderer::default())
            .unwrap();
        core.selection.set(Some(id));
        use_item(&mut core, &mut ui, mat);
        assert!(dir.path().join(mat.project_path()).exists());
        let mr = core
            .world
            .get::<ember_runtime::core::MeshRenderer>(id)
            .unwrap();
        assert_eq!(
            mr.material_asset.as_deref(),
            Some("assets/starter/materials/wood.material.ron")
        );
    }

    #[test]
    fn a_drag_dropped_on_nothing_leaves_no_files_and_a_used_one_stays() {
        let (dir, mut core, mut ui) = project();
        let rock = starter_content::item("models/rock.glb").unwrap();
        begin_drag(&mut core, &mut ui, rock);
        let path = dir.path().join(rock.project_path());
        assert!(path.exists(), "copied when the drag starts");
        assert_eq!(
            ui.dragging_asset.as_deref(),
            Some("assets/starter/models/rock.glb")
        );
        // Still in the air: nothing changes.
        end_drag(&mut core, &mut ui, false);
        assert!(ui.library.drag.is_some() && path.exists());
        // Dropped on nothing.
        end_drag(&mut core, &mut ui, true);
        assert!(!path.exists() && ui.library.drag.is_none());

        // Dropped on a target (which takes `dragging_asset`): the copy stays.
        begin_drag(&mut core, &mut ui, rock);
        let taken = ui.dragging_asset.take().unwrap();
        commands::drop_asset(&mut core, &mut ui, &taken, None, None);
        end_drag(&mut core, &mut ui, true);
        assert!(path.exists() && ui.library.drag.is_none());

        // An item that was in the project before the drag is never removed.
        begin_drag(&mut core, &mut ui, rock);
        assert!(ui.library.drag.as_ref().unwrap().written.is_empty());
        end_drag(&mut core, &mut ui, true);
        assert!(path.exists());
    }

    #[test]
    fn sounds_play_and_stop() {
        let (_dir, mut core, mut ui) = project();
        let jump = starter_content::item("sounds/jump.wav").unwrap();
        toggle_sound(&mut core, &mut ui, jump);
        assert!(is_playing(&core, jump));
        toggle_sound(&mut core, &mut ui, jump);
        assert!(!is_playing(&core, jump));
    }
}
