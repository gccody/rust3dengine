//! The hierarchy panel: the scene's entity tree.
//!
//! Rows are flattened every frame (respecting collapsed nodes and the search
//! filter) and drawn with a virtualised scroll area, so scenes with tens of
//! thousands of entities stay responsive. Interaction follows the
//! conventions of mainstream editors: click / Ctrl-click / Shift-click
//! selection, F2 to rename, arrow keys to navigate, drag to reparent or
//! reorder (the top and bottom quarter of a row insert before / after it,
//! the middle drops inside it; near the top or bottom edge the list
//! scrolls), and a context menu with every operation.
//!
//! Large scenes stay readable: hierarchy folders (editor-only organisation,
//! see `crate::core::folders`) group objects without moving them, the
//! insides of imported models and prefab instances start collapsed (they
//! are picked as one object too, see `crate::core::viewport::pick_target`),
//! and a lock per row keeps scenery from being picked in the scene view.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui};
use ember_runtime::core::{
    AudioListener, AudioSource, Camera, Collider, DirectionalLight, EntityId, MeshRenderer,
    MeshSource, ParticleEmitter, PointLight, PrefabInstance, Primitive, RigidBody, Script, World,
    prefab::{RemovedChild, locked_owner, removed_children},
};
use std::collections::BTreeMap;

use super::commands::{self, Command, create_menu};
use super::icons;
use super::inspector::entity_label;
use super::state::{Dialog, Tab, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

/// Row height, and the compact one (Preferences or the ⋮ menu).
const ROW_H_NORMAL: f32 = 22.0;
const ROW_H_COMPACT: f32 = 18.0;

/// The height of the hierarchy's rows with the user's density.
pub fn row_height(ui: &UiState) -> f32 {
    if ui.prefs.hierarchy_compact {
        ROW_H_COMPACT
    } else {
        ROW_H_NORMAL
    }
}
const INDENT: f32 = 14.0;
/// Hierarchy folders' icon colour.
const FOLDER_COLOR: Color32 = Color32::from_rgb(0xd9, 0xb8, 0x6c);
/// Within this distance of the list's top or bottom edge a drag scrolls.
const AUTOSCROLL_ZONE: f32 = 28.0;
/// Fastest drag scrolling, in points per frame.
const AUTOSCROLL_SPEED: f32 = 14.0;

/// One visible row.
#[derive(Clone, Debug)]
struct Row {
    id: EntityId,
    depth: usize,
    has_children: bool,
    expanded: bool,
    /// Parent path shown for search results.
    context: Option<String>,
}

/// Where dragged entities would land.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drop {
    /// Above this entity, as its sibling.
    Before(EntityId),
    /// Below this entity, as its sibling.
    After(EntityId),
    /// As the last children of this entity.
    Inside(EntityId),
    /// At the end of the scene roots.
    Root,
}

/// The icon representing an entity's most important component.
pub fn entity_icon(world: &World, id: EntityId) -> &'static str {
    if world.has::<Camera>(id) {
        icons::VIDEO_CAMERA
    } else if world.has::<DirectionalLight>(id) {
        icons::SUN
    } else if world.has::<PointLight>(id) {
        icons::LIGHTBULB
    } else if let Some((icon, _)) = lookdev_icon(world, id) {
        icon
    } else if world.has::<ParticleEmitter>(id) {
        icons::FIRE
    } else if let Some(m) = world.get::<MeshRenderer>(id) {
        match &m.mesh {
            MeshSource::Primitive(Primitive::Sphere) => icons::SPHERE,
            MeshSource::Primitive(Primitive::Cylinder | Primitive::Capsule) => icons::CYLINDER,
            MeshSource::Primitive(Primitive::Plane) => icons::SQUARE,
            MeshSource::Primitive(Primitive::Cone | Primitive::Wedge) => icons::TRIANGLE,
            MeshSource::Primitive(_) => icons::CUBE,
            _ => icons::CUBE_TRANSPARENT,
        }
    } else if world.has::<AudioSource>(id) {
        icons::SPEAKER_HIGH
    } else if world.has::<AudioListener>(id) {
        icons::EAR
    } else if world.has::<Collider>(id) || world.has::<RigidBody>(id) {
        icons::ATOM
    } else if world.has::<Script>(id) {
        icons::CODE
    } else if let Some(icon) =
        super::ui_tools::entity_icon(world, id).or_else(|| super::nav_tools::entity_icon(world, id))
    {
        icon
    } else {
        icons::CROSSHAIR
    }
}

/// Icons of the look-development entities (spot lights, reflection probes,
/// post-process volumes).
fn lookdev_icon(world: &World, id: EntityId) -> Option<(&'static str, Color32)> {
    super::inspector_lights::entity_icon(world, id)
        .or_else(|| super::inspector_render::entity_icon(world, id))
}

fn icon_color(world: &World, id: EntityId) -> Color32 {
    if world.has::<Camera>(id) {
        Color32::from_rgb(0x8f, 0xb8, 0xf0)
    } else if world.has::<DirectionalLight>(id) || world.has::<PointLight>(id) {
        Color32::from_rgb(0xf0, 0xcf, 0x6a)
    } else if let Some((_, color)) = lookdev_icon(world, id) {
        color
    } else if world.has::<ParticleEmitter>(id) {
        Color32::from_rgb(0xf0, 0x9a, 0x5a)
    } else if world.has::<MeshRenderer>(id) {
        Color32::from_rgb(0x9c, 0xc8, 0xb4)
    } else if world.has::<AudioSource>(id) || world.has::<AudioListener>(id) {
        Color32::from_rgb(0xc9, 0x9c, 0xe8)
    } else {
        PALETTE.text_dim
    }
}

/// Does an entity match the search filter (name, tag or component name)?
fn matches(world: &World, id: EntityId, filter: &str) -> bool {
    let f = filter.to_lowercase();
    if world.name(id).to_lowercase().contains(&f) {
        return true;
    }
    if let Some(t) = world.get::<ember_runtime::core::Tags>(id)
        && t.0.iter().any(|t| t.to_lowercase().contains(&f))
    {
        return true;
    }
    if let Some(stripped) = f.strip_prefix("t:") {
        return world
            .component_kinds(id)
            .map(|k| k.iter().any(|k| k.name().contains(stripped.trim())))
            .unwrap_or(false);
    }
    if f.starts_with('#') {
        return format!("#{}", id.0) == f;
    }
    false
}

/// Does `id` start collapsed? Selection roots (imported models, prefab
/// instances, animated characters, groups picked as one object): their
/// parts are details until the user opens them. So are UI canvases and
/// UI elements holding others: a title screen is one row (its ~20 panels,
/// buttons and labels show when it is opened or one of them is selected),
/// as a Unity prefab or a Godot scene instance would be.
pub fn starts_collapsed(world: &World, id: EntityId) -> bool {
    use ember_runtime::core::ui::{UiCanvas, UiRect};
    crate::core::viewport::is_selection_root(world, id)
        || ((world.has::<UiCanvas>(id) || world.has::<UiRect>(id))
            && !world.editor_flags(id).folder)
}

/// Is `id`'s row open (its children shown)?
pub fn is_open(world: &World, ui: &UiState, id: EntityId) -> bool {
    if ui.hierarchy.collapsed.contains(&id) {
        false
    } else if ui.hierarchy.expanded.contains(&id) {
        true
    } else {
        !starts_collapsed(world, id)
    }
}

/// Selects all of `text` in the text field `id`.
fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    use egui::text::{CCursor, CCursorRange};
    let mut st = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    st.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(0),
        CCursor::new(text.chars().count()),
    )));
    egui::TextEdit::store_state(ctx, id, st);
}

/// The hierarchy's ⋮ menu: folding the tree and the row density.
fn options_menu(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    commands::menu_item(m, Command::CollapseAll, core, ui);
    commands::menu_item(m, Command::CollapseOthers, core, ui);
    m.label(
        RichText::new("Alt+click an arrow to open or close a whole branch")
            .small()
            .color(PALETTE.text_faint),
    );
    m.separator();
    let mut compact = ui.prefs.hierarchy_compact;
    if m.checkbox(&mut compact, "Compact rows").changed() {
        let ctx = m.ctx().clone();
        commands::run(Command::ToggleCompactHierarchy, &ctx, core, ui);
    }
}

/// Closes every row with children (Collapse All).
pub fn collapse_all(world: &World, ui: &mut UiState) {
    for id in world.entities() {
        if !world.children(id).is_empty() {
            set_open(ui, id, false);
        }
    }
}

/// Closes every row but the ones leading to `keep` (Collapse Others: the
/// selection stays in view, everything around it folds away).
pub fn collapse_others(world: &World, ui: &mut UiState, keep: &[EntityId]) {
    collapse_all(world, ui);
    for &id in keep {
        let mut p = world.parent(id);
        while let Some(a) = p {
            set_open(ui, a, true);
            p = world.parent(a);
        }
    }
    if !keep.is_empty() {
        ui.hierarchy.reveal = true;
    }
}

/// Opens or closes `id`'s row.
pub fn set_open(ui: &mut UiState, id: EntityId, open: bool) {
    if open {
        ui.hierarchy.collapsed.remove(&id);
        ui.hierarchy.expanded.insert(id);
    } else {
        ui.hierarchy.collapsed.insert(id);
        ui.hierarchy.expanded.remove(&id);
    }
}

fn flatten(world: &World, ui: &UiState) -> Vec<Row> {
    let filter = ui.hierarchy.filter.trim();
    let mut rows = Vec::new();
    if !filter.is_empty() {
        let mut ids = world.entities();
        ids.sort();
        for id in ids {
            // Parts of an instance whose children are locked are not
            // listed (the instance is one piece).
            if matches(world, id, filter) && locked_owner(world, id).is_none() {
                let mut path = Vec::new();
                let mut p = world.parent(id);
                while let Some(pid) = p {
                    path.push(entity_label(world, pid));
                    p = world.parent(pid);
                    if path.len() > 6 {
                        break;
                    }
                }
                path.reverse();
                rows.push(Row {
                    id,
                    depth: 0,
                    has_children: false,
                    expanded: false,
                    context: (!path.is_empty()).then(|| path.join(" › ")),
                });
            }
        }
        return rows;
    }
    fn walk(world: &World, ui: &UiState, id: EntityId, depth: usize, out: &mut Vec<Row>) {
        // A prefab instance with locked children is one row (Godot's
        // Editable Children off).
        let kids = if children_locked(world, id) {
            Vec::new()
        } else {
            world.children_ordered(id)
        };
        let expanded = !kids.is_empty() && is_open(world, ui, id);
        out.push(Row {
            id,
            depth,
            has_children: !kids.is_empty(),
            expanded,
            context: None,
        });
        if expanded && depth < 64 {
            for k in kids {
                walk(world, ui, k, depth + 1, out);
            }
        }
    }
    for r in world.roots_ordered() {
        walk(world, ui, r, 0, &mut rows);
    }
    rows
}

/// Is `id` a prefab instance whose children are locked?
pub fn children_locked(world: &World, id: EntityId) -> bool {
    world
        .get::<PrefabInstance>(id)
        .is_some_and(|i| i.children_locked)
}

/// Opens the rows above `id` and scrolls the hierarchy to it on the next
/// frame without selecting it (the active folder when it changes).
pub fn reveal_row(world: &World, ui: &mut UiState, id: EntityId) {
    reveal(world, ui, id);
    ui.hierarchy.reveal_target = Some(id);
}

/// Expands every ancestor of `id` so it becomes visible (and scrolls the
/// hierarchy to the selection on the next frame).
pub fn reveal(world: &World, ui: &mut UiState, id: EntityId) {
    // The newest reveal wins over one still scrolling.
    ui.hierarchy.reveal_target = None;
    let mut p = world.parent(id);
    while let Some(pid) = p {
        if !is_open(world, ui, pid) {
            set_open(ui, pid, true);
        }
        p = world.parent(pid);
    }
    ui.hierarchy.reveal = true;
}

/// Starts renaming `id` (F2, the context menu, a new group) where the
/// user can see the name: in the hierarchy row, clearing a search that
/// hides it; in the inspector's name field when the inspector has the
/// keyboard; or in a small rename window over the scene view when the
/// hierarchy is not shown (a maximized scene view). Until the field
/// appears the keys typed are the new name, never scene shortcuts (see
/// `commands::handle_shortcuts`).
pub fn start_rename(core: &EditorCore, ui: &mut UiState, id: EntityId) {
    let world = core.active_world();
    if !world.contains(id) {
        return;
    }
    if super::focus::has_keyboard(ui, &Tab::Inspector) && ui.has_tab(&Tab::Inspector) {
        ui.inspector.focus_name = Some(id);
        return;
    }
    ui.renaming = Some((id, world.name(id)));
    ui.hierarchy.rename_missed = 0;
    ui.hierarchy.rename_drawn = false;
    ui.hierarchy.rename_popup = !ui.has_tab(&Tab::Hierarchy);
    if !ui.hierarchy.rename_popup {
        let filter = ui.hierarchy.filter.trim();
        if !filter.is_empty() && !matches(world, id, filter) {
            ui.hierarchy.filter.clear();
            ui.status(format!(
                "Cleared the hierarchy search to show {}",
                entity_label(world, id)
            ));
        }
        ui.focus_tab(Tab::Hierarchy);
        reveal(world, ui, id);
    }
}

/// After the panels are drawn: a rename whose hierarchy row did not
/// appear (the row is hidden, the hierarchy behind another tab that
/// could not be shown) moves to the rename window, and the rename window
/// is drawn.
pub fn rename_frame(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some((id, _)) = ui.renaming.as_ref().map(|(i, t)| (*i, t.clone())) else {
        ui.hierarchy.rename_popup = false;
        return;
    };
    if !core.active_world().contains(id) {
        ui.renaming = None;
        return;
    }
    if !ui.hierarchy.rename_popup {
        if std::mem::take(&mut ui.hierarchy.rename_drawn) {
            ui.hierarchy.rename_missed = 0;
        } else {
            ui.hierarchy.rename_missed += 1;
            if ui.hierarchy.rename_missed > 2 {
                ui.hierarchy.rename_popup = true;
            }
        }
        return;
    }
    // The maximized view's mini inspector shows the name: it takes the
    // field (see `mini_inspector::show`).
    if super::mini_inspector::hosts_rename(core, ui, id) {
        return;
    }
    let view = ui.viewport_rect;
    let anchor = if view.is_positive() {
        Pos2::new(view.center().x, view.min.y + 36.0)
    } else {
        ctx.content_rect().center()
    };
    let mut outcome = None;
    egui::Area::new(egui::Id::unique("rename_popup"))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(anchor)
        .show(ctx, |a| {
            egui::Frame::popup(&ctx.global_style())
                .inner_margin(egui::Margin::same(10))
                .show(a, |a| {
                    a.set_width(280.0);
                    a.label(
                        RichText::new(format!("{}  Rename", icons::PENCIL_SIMPLE))
                            .color(PALETTE.text_dim),
                    );
                    outcome = rename_field(a, ui, id);
                    a.label(
                        RichText::new("Enter renames · Esc cancels")
                            .small()
                            .color(PALETTE.text_faint),
                    );
                });
        });
    finish_rename(core, ui, id, outcome);
}

/// The outcome of a rename field this frame: `Some(Some(name))` commits,
/// `Some(None)` cancels.
pub type RenameOutcome = Option<Option<String>>;

/// The focused name field of the rename in progress (`ui.renaming`) for
/// `id`, all text selected when it appears.
pub fn rename_field(a: &mut Ui, ui: &mut UiState, id: EntityId) -> RenameOutcome {
    let (_, text) = ui.renaming.as_mut()?;
    let te = a.add(
        egui::TextEdit::singleline(text)
            .id(egui::Id::unique(("rename_popup_field", id.0)))
            .desired_width(f32::INFINITY),
    );
    if !te.has_focus() && !te.lost_focus() {
        let len = text.chars().count();
        super::dialogs::autofocus(a, &te, Some(0..len));
    }
    if te.lost_focus() {
        if a.input(|i| i.key_pressed(egui::Key::Escape)) {
            return Some(None);
        }
        return Some(Some(text.clone()));
    }
    None
}

/// Applies a rename field's outcome (one undo step when the name changed).
pub fn finish_rename(
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    outcome: RenameOutcome,
) {
    match outcome {
        None => {}
        Some(None) => ui.renaming = None,
        Some(Some(name)) => {
            ui.renaming = None;
            if !name.trim().is_empty() && name.trim() != core.active_world().name(id) {
                let r = core.rename_entity(id, &name);
                ui.report(r, |_| String::new());
            }
        }
    }
    if ui.renaming.is_none() {
        ui.hierarchy.rename_popup = false;
    }
}

/// Draws the hierarchy panel.
/// The tag drawn after the active folder's name.
pub const ACTIVE_FOLDER_TAG: &str = "adding here";

/// Distance from a row's right end to its deleted-prefab-parts chip (clear
/// of the eye and lock buttons).
const REMOVED_CHIP_RIGHT: f32 = 46.0;

/// The deleted-parts chip's tooltip.
pub fn removed_tip(names: &[&str]) -> String {
    let list = names.join(", ");
    format!(
        "Deleted from this prefab instance (an override): {list}.\nClick to restore; Prefab › Apply deletes it from the prefab too"
    )
}

/// Room kept at a row's right end for the visibility eye, which the active
/// folder's mark stays clear of.
const ACTIVE_FOLDER_EYE_ROOM: f32 = 26.0;

/// The bar under the hierarchy's search line while a folder is active:
/// where new objects go, the folder's name (a click selects and reveals
/// it) and a ✕ that sends new objects back to the scene root.
fn active_folder_bar(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(folder) = core.active_folder().filter(|_| !core.is_playing()) else {
        return;
    };
    let name = core.active_world().name(folder).to_string();
    egui::Frame::new()
        .fill(PALETTE.accent_bg.gamma_multiply(0.5))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(u, |u| {
            u.horizontal(|u| {
                u.label(
                    RichText::new(format!("{}  Adding to", icons::FOLDER_OPEN))
                        .color(PALETTE.accent)
                        .size(12.0),
                );
                let room = (u.available_width() - 26.0).max(20.0);
                let picked = u
                    .allocate_ui(egui::vec2(room, u.spacing().interact_size.y), |u| {
                        u.add(
                            egui::Label::new(RichText::new(&name).strong().size(12.0))
                                .truncate()
                                .sense(Sense::click()),
                        )
                        .on_hover_text(
                            "New objects go into this folder (click to select it). Click another folder to change it",
                        )
                        .clicked()
                    })
                    .inner;
                if picked {
                    core.selection.set(Some(folder));
                    reveal(core.active_world(), ui, folder);
                }
                let clear = u
                    .with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                        widgets::icon_button(
                            u,
                            icons::X,
                            "Clear Active Folder: new objects go to the scene root",
                        )
                    })
                    .inner
                    .clicked();
                if clear {
                    commands::set_active_folder(core, ui, None);
                }
            });
        });
}

pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    // Header: search + create.
    u.horizontal(|u| {
        u.menu_button(RichText::new(icons::PLUS).size(15.0), |m| {
            create_menu(m, core, ui, None);
        })
        .response
        .on_hover_text("Create an entity");
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            u.menu_button(RichText::new(icons::DOTS_THREE_VERTICAL).size(14.0), |m| {
                options_menu(m, core, ui);
            })
            .response
            .on_hover_text("Hierarchy options: collapse all, collapse others, compact rows");
            widgets::search_field(u, &mut ui.hierarchy.filter, "Search");
        });
    });
    if core.is_playing() {
        egui::Frame::new()
            .fill(PALETTE.accent_bg)
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(8, 4))
            .show(u, |u| {
                u.label(
                    RichText::new(format!(
                        "{}  Playing — live game objects. Changes are discarded on Stop.",
                        icons::PLAY
                    ))
                    .color(PALETTE.text)
                    .size(12.0),
                );
            });
    }
    active_folder_bar(u, core, ui);
    u.add_space(2.0);

    let rows = flatten(core.active_world(), ui);
    // Prefab parts the instances deleted, marked on the row they were under.
    let removed = if core.is_playing() {
        BTreeMap::new()
    } else {
        removed_children(core.active_world())
    };
    let edit_ids: std::collections::HashSet<EntityId> = if core.is_playing() {
        core.world.entities().into_iter().collect()
    } else {
        Default::default()
    };
    if rows.is_empty() {
        if ui.hierarchy.filter.trim().is_empty() {
            widgets::empty_state(
                u,
                icons::TREE_STRUCTURE,
                "The scene is empty",
                "Use + above or the Entity menu to add objects.",
            );
        } else {
            widgets::empty_state(
                u,
                icons::MAGNIFYING_GLASS,
                "No matches",
                "Try another name or tag.",
            );
        }
    }

    let mut drop_target: Option<Drop> = None;
    let dragging = ui.hierarchy.dragging.clone();
    let reveal_id = match ui.hierarchy.reveal_target.take() {
        Some(target) => {
            if ui.hierarchy.reveal {
                ui.hierarchy.reveal_tries = 0;
            }
            ui.hierarchy.reveal = false;
            Some(target)
        }
        None if ui.hierarchy.reveal => {
            ui.hierarchy.reveal = false;
            ui.hierarchy.reveal_tries = 0;
            core.selection.primary()
        }
        None => None,
    };
    let mut reveal_again: Option<EntityId> = None;
    let scroll = egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("hierarchy_scroll");
    let total = rows.len();
    let drag_active = dragging.is_some() || ui.dragging_asset.is_some();
    let row_h = row_height(ui);
    scroll.show_rows(u, row_h, total.max(1), |u, range| {
        // A drag near the top or bottom edge scrolls the list, so far
        // rows can be reached without dropping first.
        if drag_active && let Some(p) = u.ctx().pointer_latest_pos() {
            let view = u.clip_rect();
            let speed = autoscroll_speed(p.y, view.top(), view.bottom());
            if speed != 0.0 && (view.left()..=view.right()).contains(&p.x) {
                u.scroll_with_delta_animation(
                    egui::vec2(0.0, speed),
                    egui::style::ScrollAnimation::none(),
                );
            }
            u.ctx().request_repaint();
        }
        // Scrolled to unless the row is fully in view (the first and last
        // rows of the range may be cut by the edges).
        if let Some(rid) = reveal_id
            && let Some(i) = rows.iter().position(|r| r.id == rid)
        {
            // The rows ui starts at the first visible row, not at the
            // content top.
            let pitch = row_h + u.spacing().item_spacing.y;
            let top = u.min_rect().top() - range.start as f32 * pitch;
            let row_rect = Rect::from_min_size(
                Pos2::new(u.min_rect().left(), top + i as f32 * pitch),
                egui::vec2(1.0, row_h),
            );
            let clip = u.clip_rect();
            if row_rect.top() < clip.top() - 0.5 || row_rect.bottom() > clip.bottom() + 0.5 {
                // At once: the row is drawn (and can be clicked) where it
                // will stay, rather than sliding through the list.
                u.scroll_to_rect_animation(
                    row_rect,
                    Some(egui::Align::Center),
                    egui::style::ScrollAnimation::none(),
                );
                reveal_again = Some(rid);
            }
        }
        for i in range {
            let Some(row) = rows.get(i) else { break };
            let r = draw_row(
                u,
                core,
                ui,
                row,
                &rows,
                &edit_ids,
                dragging.as_deref(),
                removed.get(&row.id).map(Vec::as_slice).unwrap_or(&[]),
            );
            if r.drop.is_some() {
                drop_target = r.drop;
            }
        }
    });
    // Not fully in view yet (egui clamps a scroll to last frame's list
    // length, which a just-added row is past): again next frame.
    if let Some(rid) = reveal_again
        && ui.hierarchy.reveal_tries < 3
    {
        ui.hierarchy.reveal_tries += 1;
        ui.hierarchy.reveal_target = Some(rid);
        u.ctx().request_repaint();
    }
    // The empty area below the rows: drop to root, click to deselect.
    let rest = u.allocate_response(
        egui::vec2(u.available_width(), u.available_height().max(8.0)),
        Sense::click(),
    );
    if dragging.is_some() && rest.contains_pointer() {
        drop_target = Some(Drop::Root);
        u.painter().rect_stroke(
            rest.rect.shrink(2.0),
            CornerRadius::same(4),
            Stroke::new(1.0, PALETTE.accent),
            egui::StrokeKind::Inside,
        );
    }
    if rest.clicked() {
        core.selection.clear();
    }
    rest.context_menu(|m| create_menu(m, core, ui, None));

    // Finish drags.
    let released = u.input(|i| i.pointer.any_released());
    if let Some(ids) = &ui.hierarchy.dragging {
        if released {
            let ids = ids.clone();
            ui.hierarchy.dragging = None;
            if let Some(target) = drop_target {
                apply_drop(core, ui, &ids, target);
            }
        } else if let Some(p) = u.ctx().pointer_latest_pos() {
            // Drag preview next to the cursor.
            let label = match ids.as_slice() {
                [one] => entity_label(core.active_world(), *one),
                many => format!("{} entities", many.len()),
            };
            let painter = u.ctx().layer_painter(egui::LayerId::new(
                egui::Order::Tooltip,
                egui::Id::unique("hier_drag"),
            ));
            let galley = painter.layout_no_wrap(label, FontId::proportional(12.5), Color32::WHITE);
            let rect = Rect::from_min_size(
                p + egui::vec2(14.0, 6.0),
                galley.size() + egui::vec2(12.0, 6.0),
            );
            painter.rect_filled(rect, CornerRadius::same(4), PALETTE.accent_bg);
            painter.galley(rect.min + egui::vec2(6.0, 3.0), galley, Color32::WHITE);
        }
    }
    // Asset drops (prefabs, models) onto the hierarchy.
    if let Some(path) = ui.dragging_asset.clone()
        && released
        && u.rect_contains_pointer(u.max_rect())
    {
        let parent = match drop_target {
            Some(Drop::Inside(p)) => Some(p),
            _ => None,
        };
        commands::drop_asset(core, ui, &path, None, parent);
        ui.dragging_asset = None;
    }

    // Arrow keys work while the hierarchy owns the keyboard (it was the
    // last panel clicked, or it created the selection; see `focus`), and
    // from the scene view, which has no use for them: after placing a piece
    // or picking an object, Down selects the next one in the list.
    // (Not while playing: the game's arrow keys stay the game's.)
    if (super::focus::has_keyboard(ui, &Tab::Hierarchy)
        || (super::focus::has_keyboard(ui, &Tab::Scene) && !core.is_playing()))
        && u.ctx().memory(|m| m.focused().is_none())
        && ui.renaming.is_none()
    {
        keyboard(u, core, ui, &rows);
    }
}

/// How far a drag at height `y` scrolls a list showing `top..bottom` this
/// frame: towards the start (positive) within [`AUTOSCROLL_ZONE`] of the
/// top edge or just above it, towards the end (negative) near the bottom,
/// faster the closer to (or past) the edge; else 0.
pub fn autoscroll_speed(y: f32, top: f32, bottom: f32) -> f32 {
    if bottom - top < AUTOSCROLL_ZONE * 3.0 {
        return 0.0;
    }
    let reach = AUTOSCROLL_ZONE * 2.0;
    if y < top + AUTOSCROLL_ZONE && y > top - reach {
        AUTOSCROLL_SPEED * ((top + AUTOSCROLL_ZONE - y) / AUTOSCROLL_ZONE).clamp(0.2, 1.0)
    } else if y > bottom - AUTOSCROLL_ZONE && y < bottom + reach {
        -AUTOSCROLL_SPEED * ((y - (bottom - AUTOSCROLL_ZONE)) / AUTOSCROLL_ZONE).clamp(0.2, 1.0)
    } else {
        0.0
    }
}

struct RowResult {
    drop: Option<Drop>,
}

fn draw_row(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    row: &Row,
    rows: &[Row],
    edit_ids: &std::collections::HashSet<EntityId>,
    dragging: Option<&[EntityId]>,
    removed: &[RemovedChild],
) -> RowResult {
    let mut out = RowResult { drop: None };
    let row_h = row_height(ui);
    let id = row.id;
    // The row's interaction id belongs to its entity, not to its slot in
    // the visible range: with the slot's automatic id, a list that moved
    // between press and release (a row added above, the selection
    // revealed, the scroll reset) reported the click on whatever entity
    // then sat in that slot, so Ctrl+D right after a click duplicated an
    // entity the user never clicked.
    let (rect, _) = u.allocate_exact_size(egui::vec2(u.available_width(), row_h), Sense::hover());
    let resp = u.interact(
        rect,
        u.scope_id().with(("hierarchy_row", id.0)),
        Sense::click_and_drag(),
    );
    let world = core.active_world();
    let selected = core.selection.contains(id);
    let primary = core.selection.primary() == Some(id);
    // Over the row, its eye and lock buttons included: `hovered()` is false
    // over those buttons (they are on top), which made them vanish under
    // the pointer as it reached them.
    let hovered = resp.contains_pointer();
    let painter = u.painter_at(rect.expand(1.0));

    // Background.
    if selected {
        let fill = if primary {
            PALETTE.accent_bg
        } else {
            PALETTE.accent_bg.gamma_multiply(0.6)
        };
        painter.rect_filled(rect, CornerRadius::same(3), fill);
        if primary {
            painter.rect_filled(
                Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height())),
                CornerRadius::ZERO,
                PALETTE.accent,
            );
        }
    } else if hovered && dragging.is_none() {
        painter.rect_filled(rect, CornerRadius::same(3), PALETTE.bg_hover);
    }
    let active_folder = core.active_folder() == Some(id);
    if active_folder && !selected {
        painter.rect_filled(
            rect,
            CornerRadius::same(3),
            PALETTE.accent_bg.gamma_multiply(0.35),
        );
    }

    let x0 = rect.min.x + 4.0 + row.depth as f32 * INDENT;
    // Expand caret.
    let caret_rect = Rect::from_center_size(
        Pos2::new(x0 + 6.0, rect.center().y),
        egui::vec2(14.0, row_h),
    );
    let mut caret_clicked = false;
    if row.has_children {
        let caret = if row.expanded {
            icons::CARET_DOWN
        } else {
            icons::CARET_RIGHT
        };
        let c_resp = u.interact(
            caret_rect,
            u.scope_id().with(("caret", id.0)),
            Sense::click(),
        );
        painter.text(
            caret_rect.center(),
            Align2::CENTER_CENTER,
            caret,
            FontId::proportional(11.0),
            if c_resp.hovered() {
                PALETTE.text
            } else {
                PALETTE.text_faint
            },
        );
        if c_resp.clicked() {
            caret_clicked = true;
            let alt = u.input(|i| i.modifiers.alt);
            let collapse = row.expanded;
            let mut targets = vec![id];
            if alt {
                targets.extend(world.descendants(id));
            }
            for t in targets {
                set_open(ui, t, !collapse);
            }
        }
    }
    // Icon (linked prefab instances: the prefab icon on the root, the
    // prefab colour on every member).
    let prefab = ember_runtime::core::prefab::membership_of(world, id);
    let icon_x = x0 + 18.0;
    let (icon, mut icon_col) = match &prefab {
        // An instance whose prefab file is missing or broken.
        Some(m) if m.is_root && core.prefab_problem(id).is_some() => {
            (icons::WARNING, PALETTE.warning)
        }
        Some(m) if m.is_root => (icons::PACKAGE, PALETTE.prefab),
        Some(_) => (entity_icon(world, id), PALETTE.prefab),
        None if world.is_folder(id) => (
            if row.expanded && row.has_children {
                icons::FOLDER_OPEN
            } else {
                icons::FOLDER
            },
            if active_folder {
                PALETTE.accent
            } else {
                FOLDER_COLOR
            },
        ),
        None => (entity_icon(world, id), icon_color(world, id)),
    };
    if !world.is_active(id) {
        icon_col = icon_col.gamma_multiply(0.4);
    }
    painter.text(
        Pos2::new(icon_x, rect.center().y),
        Align2::LEFT_CENTER,
        icon,
        FontId::proportional(14.0),
        icon_col,
    );
    // Unity's marks: a part the prefab owns says so on hover; an object
    // added to an instance (an override) gets a "+" on its icon.
    let parent_prefab = if prefab.is_none() {
        world
            .parent(id)
            .and_then(|p| ember_runtime::core::prefab::membership_of(world, p))
    } else {
        None
    };
    if parent_prefab.is_some() && !core.is_playing() {
        painter.text(
            Pos2::new(icon_x + 13.0, rect.center().y + 5.0),
            Align2::CENTER_CENTER,
            icons::PLUS,
            FontId::proportional(9.0),
            PALETTE.success,
        );
    }
    let locked_children = children_locked(world, id);
    // Name (or inline rename field).
    let name_x = icon_x + 22.0;
    let runtime_only = core.is_playing() && !edit_ids.contains(&id);
    // Its eye covers its whole subtree's meshes (a folder, a group, a
    // model): `(showing, hidden)`.
    let meshes = commands::subtree_visibility(world, id);
    let hidden = meshes.is_some_and(|(shown, _)| shown == 0);
    let partly_hidden = meshes.is_some_and(|(shown, hid)| shown > 0 && hid > 0);
    let own_mesh = world.has::<MeshRenderer>(id);
    let mut text_color = if selected {
        Color32::WHITE
    } else {
        PALETTE.text
    };
    if prefab.is_some() && !selected {
        text_color = PALETTE.prefab;
    }
    let inactive = !world.is_active(id);
    if hidden || inactive {
        text_color = PALETTE.text_faint;
    }
    let renaming_this =
        !ui.hierarchy.rename_popup && matches!(&ui.renaming, Some((rid, _)) if *rid == id);
    if renaming_this {
        ui.hierarchy.rename_drawn = true;
        let edit_rect = Rect::from_min_max(
            Pos2::new(name_x - 3.0, rect.min.y + 1.0),
            Pos2::new(rect.max.x - 28.0, rect.max.y - 1.0),
        );
        let mut commit = None;
        let mut cancel = false;
        if let Some((_, text)) = &mut ui.renaming {
            let te = u.put(
                edit_rect,
                egui::TextEdit::singleline(text)
                    .id(egui::Id::unique(("rename", id.0)))
                    .desired_width(edit_rect.width()),
            );
            if !te.has_focus() && !te.lost_focus() {
                // The whole old name is selected: typing replaces it.
                te.request_focus();
                select_all(u.ctx(), te.id, text);
            }
            if te.lost_focus() {
                if u.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                } else {
                    commit = Some(text.clone());
                }
            }
        }
        if cancel {
            ui.renaming = None;
        } else if let Some(name) = commit {
            ui.renaming = None;
            if !name.trim().is_empty() && name.trim() != core.active_world().name(id) {
                let r = core.rename_entity(id, &name);
                ui.report(r, |_| String::new());
            }
        }
    } else {
        let label = entity_label(world, id);
        let font = FontId::proportional(13.0);
        let galley = painter.layout_no_wrap(label, font, text_color);
        let name_w = galley.size().x;
        painter.galley(
            Pos2::new(name_x, rect.center().y - galley.size().y / 2.0),
            galley,
            text_color,
        );
        let mut extra_x = name_x + name_w + 8.0;
        if let Some(ctx) = &row.context {
            let g =
                painter.layout_no_wrap(ctx.clone(), FontId::proportional(11.5), PALETTE.text_faint);
            painter.galley(
                Pos2::new(extra_x, rect.center().y - g.size().y / 2.0),
                g,
                PALETTE.text_faint,
            );
            extra_x += 4.0;
        }
        if runtime_only {
            painter.text(
                Pos2::new(extra_x, rect.center().y),
                Align2::LEFT_CENTER,
                "runtime",
                FontId::proportional(10.5),
                PALETTE.accent,
            );
        }
        if locked_children {
            let r = painter.text(
                Pos2::new(extra_x, rect.center().y),
                Align2::LEFT_CENTER,
                icons::LOCK,
                FontId::proportional(11.0),
                PALETTE.prefab.gamma_multiply(0.8),
            );
            extra_x = r.max.x + 6.0;
        }
        if active_folder {
            // The words when they fit before the eye column, else the
            // compact mark at the row's end (a long name in a narrow
            // panel); the "Adding to" bar names the folder either way.
            let tag = painter.layout_no_wrap(
                ACTIVE_FOLDER_TAG.to_string(),
                FontId::proportional(10.5),
                PALETTE.accent,
            );
            let room = rect.max.x - ACTIVE_FOLDER_EYE_ROOM - extra_x;
            if tag.size().x <= room {
                painter.galley(
                    Pos2::new(extra_x, rect.center().y - tag.size().y / 2.0),
                    tag,
                    PALETTE.accent,
                );
            } else {
                let at = Pos2::new(rect.max.x - ACTIVE_FOLDER_EYE_ROOM, rect.center().y);
                painter.text(
                    at,
                    Align2::RIGHT_CENTER,
                    icons::DOWNLOAD_SIMPLE,
                    FontId::proportional(12.0),
                    PALETTE.accent,
                );
            }
        }
    }
    // Visibility toggle (meshes, and every row with meshes under it):
    // shown on hover, on the selection and while anything is hidden.
    let mut eye_clicked = false;
    if let Some((shown, hid)) = meshes
        && (hovered || hidden || partly_hidden || selected)
    {
        let eye_rect = Rect::from_center_size(
            Pos2::new(rect.max.x - 14.0, rect.center().y),
            egui::vec2(20.0, row_h),
        );
        let whole = shown + hid > 1 || !own_mesh;
        let tip = match (hidden, partly_hidden, whole) {
            (true, _, false) => "Show (H)".to_string(),
            (true, _, true) => format!("Show everything inside ({} meshes, H)", shown + hid),
            (_, true, _) => format!(
                "{hid} of {} meshes inside are hidden: click to hide them all (H)",
                shown + hid
            ),
            (_, _, false) => "Hide (H)".to_string(),
            _ => format!("Hide everything inside ({} meshes, H)", shown + hid),
        };
        let e_resp = u
            .interact(eye_rect, u.scope_id().with(("eye", id.0)), Sense::click())
            .on_hover_text(tip);
        let color = if e_resp.hovered() {
            PALETTE.text
        } else if partly_hidden {
            PALETTE.text_faint.gamma_multiply(0.6)
        } else {
            PALETTE.text_faint
        };
        painter.text(
            eye_rect.center(),
            Align2::CENTER_CENTER,
            if hidden || partly_hidden {
                icons::EYE_SLASH
            } else {
                icons::EYE
            },
            FontId::proportional(13.0),
            color,
        );
        if e_resp.clicked() {
            eye_clicked = true;
            if selected {
                commands::toggle_visibility(core, ui);
            } else {
                let targets = commands::subtree_meshes(core.active_world(), id);
                commands::set_visible(core, ui, &targets, shown == 0);
            }
        }
    }

    // Pick lock: shown on hover, when locked, or dimmed when an ancestor
    // is locked (the row cannot be picked either).
    let own_lock = core.active_world().editor_flags(id).locked;
    let inherited_lock = !own_lock && core.active_world().is_pick_locked(id);
    if !core.is_playing() && (hovered || selected || own_lock || inherited_lock) {
        let lock_rect = Rect::from_center_size(
            Pos2::new(rect.max.x - 34.0, rect.center().y),
            egui::vec2(20.0, row_h),
        );
        let tip = if own_lock {
            "Locked: the scene view does not pick it. Click to unlock"
        } else if inherited_lock {
            "A parent is locked: the scene view does not pick it"
        } else {
            "Lock: the scene view stops picking it (scenery you build around)"
        };
        let l_resp = u
            .interact(lock_rect, u.scope_id().with(("lock", id.0)), Sense::click())
            .on_hover_text(tip);
        painter.text(
            lock_rect.center(),
            Align2::CENTER_CENTER,
            if own_lock || inherited_lock {
                icons::LOCK
            } else {
                icons::LOCK_OPEN
            },
            FontId::proportional(13.0),
            if l_resp.hovered() {
                PALETTE.text
            } else if own_lock {
                PALETTE.text_dim
            } else {
                PALETTE.text_faint.gamma_multiply(0.7)
            },
        );
        if l_resp.clicked() {
            eye_clicked = true;
            let targets = if selected {
                core.selection.ids().to_vec()
            } else {
                vec![id]
            };
            commands::set_flag(core, ui, &targets, commands::Flag::Locked, !own_lock);
        }
    }

    // Prefab parts this instance deleted from under the row (overrides):
    // a chip that names them and brings them back.
    if !removed.is_empty() && !core.is_playing() && !renaming_this {
        let text = format!("{} {}", icons::MINUS, removed.len());
        let galley = painter.layout_no_wrap(text, FontId::proportional(10.5), PALETTE.prefab);
        let size = galley.size() + egui::vec2(8.0, 2.0);
        let chip = Rect::from_min_size(
            Pos2::new(
                rect.max.x - REMOVED_CHIP_RIGHT - size.x,
                rect.center().y - size.y / 2.0,
            ),
            size,
        );
        let names: Vec<&str> = removed.iter().map(|r| r.label.as_str()).collect();
        let c_resp = u
            .interact(chip, u.scope_id().with(("removed", id.0)), Sense::click())
            .on_hover_text(removed_tip(&names));
        painter.rect_filled(
            chip,
            CornerRadius::same(3),
            if c_resp.hovered() {
                PALETTE.bg_hover
            } else {
                PALETTE.bg_raised
            },
        );
        painter.galley(chip.min + egui::vec2(4.0, 1.0), galley, PALETTE.prefab);
        if c_resp.clicked() {
            eye_clicked = true;
            commands::restore_removed_parts(core, ui, removed);
        }
    }

    // Selection.
    if resp.clicked() && !caret_clicked && !eye_clicked && !renaming_this {
        ui.entity_clicked();
        let (ctrl, shift) = u.input(|i| (i.modifiers.command, i.modifiers.shift));
        if shift {
            let anchor = ui
                .hierarchy
                .anchor
                .or(core.selection.primary())
                .unwrap_or(id);
            let a = rows.iter().position(|r| r.id == anchor);
            let b = rows.iter().position(|r| r.id == id);
            if let (Some(a), Some(b)) = (a, b) {
                let (lo, hi) = (a.min(b), a.max(b));
                let mut ids: Vec<EntityId> = rows[lo..=hi].iter().map(|r| r.id).collect();
                // Keep the clicked row primary.
                ids.retain(|&x| x != id);
                ids.push(id);
                if ctrl {
                    for x in ids {
                        core.selection.add(x);
                    }
                } else {
                    core.selection.set_many(ids);
                }
            }
        } else if ctrl {
            core.selection.toggle(id);
            ui.hierarchy.anchor = Some(id);
        } else {
            core.selection.set(Some(id));
            ui.hierarchy.anchor = Some(id);
            // A click on a folder makes it the active folder (Blender's
            // active collection): new objects go into it from now on.
            let world = core.active_world();
            if world.is_folder(id) && world.is_active(id) && !core.is_playing() {
                commands::set_active_folder(core, ui, Some(id));
            }
        }
    }
    if resp.double_clicked() && !caret_clicked && !eye_clicked {
        core.selection.set(Some(id));
        ui.actions.push(super::state::Action::FrameSelection);
    }
    let problem = core
        .prefab_problem(id)
        .map(|p| format!("\n{}: select it to relink or unpack", p.message))
        .unwrap_or_default();
    // Beside the row, after a rest, gone on a move; not over the eye and
    // lock buttons, whose own tooltips then show at once.
    let icons_left = if !removed.is_empty() {
        rect.max.x - REMOVED_CHIP_RIGHT - 34.0
    } else if hovered || selected || hidden || own_lock || inherited_lock {
        rect.max.x - 46.0
    } else {
        rect.max.x
    };
    let text_area = Rect::from_min_max(rect.min, Pos2::new(icons_left, rect.max.y));
    let ownership = match (&prefab, &parent_prefab) {
        (Some(m), _) if m.is_root && locked_children => format!(
            "\nInstance of {}: children locked, it is edited as one piece (Prefab › Editable Children)",
            super::prefab_ui::short_name(&m.path)
        ),
        (Some(m), _) if m.is_root => {
            format!("\nInstance of {}", super::prefab_ui::short_name(&m.path))
        }
        (Some(m), _) => format!(
            "\nPart of {} (owned by the prefab): changes here are overrides of this instance",
            super::prefab_ui::short_name(&m.path)
        ),
        (None, Some(m)) => format!(
            "\nAdded to this instance of {} (an override): Prefab › Apply adds it to the prefab",
            super::prefab_ui::short_name(&m.path)
        ),
        _ => String::new(),
    };
    widgets::row_tooltip(
        &resp,
        text_area,
        &format!(
            "#{}  ·  double-click to frame, F2 to rename, drag to move{ownership}{problem}",
            id.0
        ),
    );

    // Drag start.
    if resp.drag_started() && !renaming_this {
        ui.hierarchy.dragging = Some(drag_payload(core, id));
    }
    // Drop target under the pointer.
    if let Some(dragged) = dragging
        && let Some(p) = u.ctx().pointer_latest_pos()
        && rect.contains(p)
        && !dragged.contains(&id)
    {
        let t = (p.y - rect.min.y) / rect.height();
        let drop = if row.context.is_some() {
            Drop::Inside(id)
        } else if t < 0.25 {
            Drop::Before(id)
        } else if t > 0.75 && !(row.has_children && row.expanded) {
            Drop::After(id)
        } else {
            Drop::Inside(id)
        };
        if drop_allowed(core.active_world(), dragged, id) {
            out.drop = Some(drop);
            let line_x = name_x - 20.0;
            match drop {
                Drop::Before(_) => {
                    painter.hline(
                        line_x..=rect.max.x,
                        rect.min.y,
                        Stroke::new(2.0, PALETTE.accent),
                    );
                }
                Drop::After(_) => {
                    painter.hline(
                        line_x..=rect.max.x,
                        rect.max.y,
                        Stroke::new(2.0, PALETTE.accent),
                    );
                }
                _ => {
                    painter.rect_stroke(
                        rect.shrink(1.0),
                        CornerRadius::same(3),
                        Stroke::new(1.5, PALETTE.accent),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }
    }
    if ui.dragging_asset.is_some()
        && let Some(p) = u.ctx().pointer_latest_pos()
        && rect.contains(p)
    {
        out.drop = Some(Drop::Inside(id));
        painter.rect_stroke(
            rect.shrink(1.0),
            CornerRadius::same(3),
            Stroke::new(1.5, PALETTE.accent),
            egui::StrokeKind::Inside,
        );
    }

    resp.context_menu(|m| {
        if !core.selection.contains(id) {
            core.selection.set(Some(id));
        }
        context_menu(m, core, ui, id);
    });
    out
}

fn is_ancestor(world: &World, maybe_ancestor: EntityId, id: EntityId) -> bool {
    let mut p = Some(id);
    while let Some(x) = p {
        if x == maybe_ancestor {
            return true;
        }
        p = world.parent(x);
    }
    false
}

/// The entities a drag starting on `id` moves: the whole selection (its
/// roots, in hierarchy order) when `id` is selected, otherwise just `id`.
pub fn drag_payload(core: &EditorCore, id: EntityId) -> Vec<EntityId> {
    if !core.selection.contains(id) {
        return vec![id];
    }
    let world = core.active_world();
    let mut ids = core.selection.roots(world);
    let order = crate::core::organize::display_order(world);
    ids.sort_by_key(|e| order.get(e).copied().unwrap_or(usize::MAX));
    ids
}

/// Can `dragged` be dropped onto (next to or into) `target`? Not onto one
/// of themselves or their descendants.
pub fn drop_allowed(world: &World, dragged: &[EntityId], target: EntityId) -> bool {
    dragged.iter().all(|&d| !is_ancestor(world, d, target))
}

/// The new parent and sibling index (counting the siblings that stay) for
/// dropping `ids` at `target`.
pub fn drop_plan(
    world: &World,
    ids: &[EntityId],
    target: Drop,
) -> (Option<EntityId>, Option<usize>) {
    match target {
        Drop::Root => (None, None),
        Drop::Inside(p) => (Some(p), None),
        Drop::Before(t) | Drop::After(t) => {
            let parent = world.parent(t);
            let siblings: Vec<EntityId> = match parent {
                Some(p) => world.children_ordered(p),
                None => world.roots_ordered(),
            }
            .into_iter()
            .filter(|s| !ids.contains(s))
            .collect();
            let pos = siblings
                .iter()
                .position(|&s| s == t)
                .unwrap_or(siblings.len());
            let pos = if matches!(target, Drop::After(_)) {
                pos + 1
            } else {
                pos
            };
            (parent, Some(pos))
        }
    }
}

/// Moves `ids` to `target` as one undo step.
pub fn apply_drop(core: &mut EditorCore, ui: &mut UiState, ids: &[EntityId], target: Drop) {
    if let Drop::Before(t) | Drop::After(t) | Drop::Inside(t) = target
        && !drop_allowed(core.active_world(), ids, t)
    {
        ui.error("Cannot move entities into themselves");
        return;
    }
    let (parent, index) = drop_plan(core.active_world(), ids, target);
    if let Some(p) = parent {
        set_open(ui, p, true);
    }
    let r = core.move_entities(ids, parent, index);
    ui.report(r, |_| match ids.len() {
        1 => String::new(),
        n => format!("Moved {n} entities"),
    });
}

/// The entity context menu (also used by the viewport). Its entries keep
/// one order for every object, disabled rather than hidden when they do
/// not apply, so they stay where the hand expects them: rename and frame;
/// clipboard and delete; hierarchy; picking; scripts and prefabs; then the
/// entries for this kind of object (a prefab instance's Prefab menu).
pub fn context_menu(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState, id: EntityId) {
    let many = core.selection.len() > 1;
    let sel_roots = core.selection.roots(core.active_world());
    let ctx = m.ctx().clone();
    let playing = core.is_playing();
    if m.add_enabled(
        !many,
        Command::Rename.button(&ctx, format!("{}  Rename", icons::PENCIL_SIMPLE)),
    )
    .clicked()
    {
        start_rename(core, ui, id);
        m.close();
    }
    if m.add(Command::Frame.button(&ctx, format!("{}  Frame", icons::FRAME_CORNERS)))
        .clicked()
    {
        ui.actions.push(super::state::Action::FrameSelection);
        m.close();
    }
    let isolate = if core.local_view().is_some() {
        "Leave Local View"
    } else {
        "Local View (Isolate)"
    };
    if m.add_enabled(
        !playing,
        Command::LocalView.button(&ctx, format!("{}  {isolate}", icons::CROSSHAIR)),
    )
    .clicked()
    {
        commands::toggle_local_view(core, ui);
        m.close();
    }
    m.separator();
    if m.add(Command::Copy.button(&ctx, format!("{}  Copy", icons::COPY)))
        .clicked()
    {
        commands::copy_selection(core, ui, m.ctx());
        m.close();
    }
    if m.add(Command::PasteAsChild.button(&ctx, format!("{}  Paste as child", icons::CLIPBOARD)))
        .clicked()
    {
        commands::paste(core, ui, m.ctx(), Some(id));
        m.close();
    }
    if m.add(Command::Duplicate.button(&ctx, format!("{}  Duplicate", icons::COPY)))
        .clicked()
    {
        commands::duplicate_selection(core, ui);
        m.close();
    }
    let label = if many {
        format!("{}  Delete {} entities", icons::TRASH, sel_roots.len())
    } else {
        format!("{}  Delete", icons::TRASH)
    };
    if m.add(Command::Delete.button(&ctx, RichText::new(label).color(PALETTE.error)))
        .clicked()
    {
        commands::delete_selection(core, ui);
        m.close();
    }
    m.separator();
    m.menu_button(format!("{}  Create child", icons::PLUS), |m| {
        create_menu(m, core, ui, Some(id));
    });
    if m.add_enabled(
        !playing,
        Command::Group.button(&ctx, format!("{}  Group", icons::STACK)),
    )
    .on_hover_text("Put the selection under a new object, picked as one in the scene view")
    .clicked()
    {
        commands::group_selection(core, ui);
        m.close();
    }
    if m.add_enabled(
        !playing,
        Command::MoveToNewFolder.button(
            &ctx,
            format!("{}  Move to new folder", icons::FOLDER_SIMPLE),
        ),
    )
    .on_hover_text("Organise the selection in a hierarchy folder; nothing moves in the scene")
    .clicked()
    {
        commands::new_folder(core, ui, true);
        m.close();
    }
    let has_parent = sel_roots
        .iter()
        .any(|&r| core.active_world().parent(r).is_some());
    if m.add_enabled(
        has_parent && !playing,
        egui::Button::new(format!("{}  Unparent", icons::ARROW_SQUARE_OUT)),
    )
    .clicked()
    {
        let r = core.move_entities(&sel_roots, None, None);
        ui.report(r, |_| String::new());
        m.close();
    }
    // A folder: where new objects go (Blender's active collection).
    if core.active_world().is_folder(id) && !many {
        let (cmd, label, tip) = if core.active_folder() == Some(id) {
            (
                Command::ClearActiveFolder,
                format!("{}  Clear Active Folder", icons::FOLDER_SIMPLE),
                "New objects go to the scene root again",
            )
        } else {
            (
                Command::SetActiveFolder,
                format!("{}  Set as Active Folder", icons::FOLDER_OPEN),
                "New objects (Create, the Place bar, prefabs and models dropped into the scene) go into this folder until another is set",
            )
        };
        let hidden = !core.active_world().is_active(id);
        if m.add_enabled(!playing && !hidden, cmd.button(&ctx, label))
            .on_hover_text(tip)
            .on_disabled_hover_text("A hidden folder cannot receive new objects: show it first")
            .clicked()
        {
            let target = (cmd == Command::SetActiveFolder).then_some(id);
            commands::set_active_folder(core, ui, target);
            m.close();
        }
    }
    // Mesh editing of blockout pieces, built-in shapes and editable meshes.
    super::mesh_edit_ui::object_menu(m, core, ui);
    m.separator();
    {
        let world = core.active_world();
        let mut locked = world.editor_flags(id).locked;
        let flagged = world.editor_flags(id).select_as_group;
        let mut group = crate::core::viewport::is_selection_root(world, id);
        // Models, prefab instances, characters and blockout pieces are
        // picked whole by their kind, not by the flag.
        let by_kind = group && !flagged;
        let folder = world.is_folder(id);
        if m.add_enabled(!playing, egui::Checkbox::new(&mut locked, "Lock picking"))
            .on_hover_text("The scene view does not pick it (or anything inside it)")
            .changed()
        {
            let ids = core.selection.ids().to_vec();
            commands::set_flag(core, ui, &ids, commands::Flag::Locked, locked);
            m.close();
        }
        if m.add_enabled(
            !playing && !folder && !by_kind,
            egui::Checkbox::new(&mut group, "Select as group"),
        )
        .on_hover_text(
            "A click on a part in the scene view selects this object first; click again for the part",
        )
        .on_disabled_hover_text(if folder {
            "Folders are never picked: their contents are"
        } else {
            "Models, prefab instances, characters and blockout pieces are always picked whole first (File › Preferences › Click selects: Object picks parts at once)"
        })
        .changed()
        {
            let ids = core.selection.ids().to_vec();
            commands::set_flag(core, ui, &ids, commands::Flag::SelectAsGroup, group);
            m.close();
        }
    }
    m.separator();
    if m.add_enabled(
        !many,
        egui::Button::new(format!("{}  Attach new script…", icons::FILE_CODE)),
    )
    .clicked()
    {
        ui.dialog = Some(Dialog::NewScript {
            name: commands::script_name_for(&core.active_world().name(id)),
            dir: super::dialogs::default_script_dir(&ui.assets.dir, false),
            template: super::dialogs::suggested_template(core.active_world(), id),
            attach_to: Some(id),
        });
        m.close();
    }
    if m.add_enabled(
        !many,
        egui::Button::new(format!("{}  Save as prefab…", icons::PACKAGE)),
    )
    .clicked()
    {
        let name = core.active_world().name(id);
        ui.dialog = Some(Dialog::CreatePrefab(
            id,
            format!("prefabs/{}.prefab.ron", commands::file_stem(&name)),
        ));
        m.close();
    }
    if let Some(info) = core.prefab_info(id).filter(|_| !many && !core.is_playing()) {
        m.separator();
        m.menu_button(
            RichText::new(format!("{}  Prefab", icons::PACKAGE)).color(PALETTE.prefab),
            |pm| {
                use super::prefab_ui::PrefabAction;
                let mut action = None;
                // A missing prefab cannot be opened: offer to relink it.
                let problem = core.prefab_problem(info.root).cloned();
                if let Some(p) = &problem {
                    if pm.button(format!("{}  Relink…", icons::LINK)).clicked() {
                        super::data_safety::open_relink(core, ui, p);
                        pm.close();
                    }
                } else if pm
                    .button(format!("{}  Open prefab", icons::PENCIL_SIMPLE))
                    .clicked()
                {
                    action = Some(PrefabAction::Open(info.path.clone()));
                }
                if pm
                    .button(format!("{}  Show prefab file", icons::FOLDER_OPEN))
                    .clicked()
                {
                    action = Some(PrefabAction::Reveal(info.path.clone()));
                }
                if !info.is_root
                    && pm
                        .button(format!("{}  Select instance root", icons::ARROW_U_UP_LEFT))
                        .clicked()
                {
                    action = Some(PrefabAction::SelectRoot(info.root));
                }
                // Godot's Editable Children: off edits the instance as one
                // piece (parts hidden here, a click picks the root).
                let mut editable = !children_locked(core.active_world(), info.root);
                if pm
                    .checkbox(&mut editable, "Editable Children")
                    .on_hover_text(
                        "On: the instance's parts are listed and can be selected and changed (changes are overrides). Off: it is edited as one piece, so its parts cannot be changed or deleted by accident",
                    )
                    .clicked()
                {
                    commands::set_children_locked(core, ui, info.root, !editable);
                    pm.close();
                }
                pm.separator();
                if pm.button("Apply all overrides").clicked() {
                    action = Some(PrefabAction::Apply {
                        id,
                        key: None,
                        component: None,
                        field: None,
                    });
                }
                if pm.button("Revert all overrides").clicked() {
                    action = Some(PrefabAction::Revert {
                        id,
                        key: None,
                        component: None,
                        field: None,
                    });
                }
                pm.separator();
                if problem.is_none()
                    && pm
                        .button(format!("{}  Create variant…", icons::PACKAGE))
                        .on_hover_text(
                            "Save this instance as a new prefab that inherits from this one",
                        )
                        .clicked()
                {
                    action = Some(PrefabAction::CreateVariant(info.root));
                }
                if pm
                    .button(format!("{}  Unpack", icons::LINK_BREAK))
                    .clicked()
                {
                    action = Some(PrefabAction::Unpack {
                        id: info.root,
                        completely: false,
                    });
                }
                if pm
                    .button(format!("{}  Unpack completely", icons::LINK_BREAK))
                    .clicked()
                {
                    action = Some(PrefabAction::Unpack {
                        id: info.root,
                        completely: true,
                    });
                }
                if let Some(a) = action {
                    super::prefab_ui::perform(core, ui, a);
                    pm.close();
                }
            },
        );
    }
}

fn keyboard(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState, rows: &[Row]) {
    // F2 (Rename) and H (Hide / Show Selection) are keymap commands; the
    // arrows are fixed navigation keys (see `keymap::FIXED_KEYS`).
    let (up, down, left, right) = u.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::ArrowDown),
            i.key_pressed(egui::Key::ArrowLeft),
            i.key_pressed(egui::Key::ArrowRight),
        )
    });
    let current = core
        .selection
        .primary()
        .and_then(|p| rows.iter().position(|r| r.id == p));
    let shift = u.input(|i| i.modifiers.shift);
    let go = |idx: usize, core: &mut EditorCore, ui: &mut UiState| {
        if let Some(r) = rows.get(idx) {
            if shift {
                core.selection.add(r.id);
            } else {
                core.selection.set(Some(r.id));
                ui.hierarchy.anchor = Some(r.id);
            }
            ui.hierarchy.reveal = true;
        }
    };
    if up {
        match current {
            Some(i) if i > 0 => go(i - 1, core, ui),
            None if !rows.is_empty() => go(rows.len() - 1, core, ui),
            _ => {}
        }
    }
    if down {
        match current {
            Some(i) if i + 1 < rows.len() => go(i + 1, core, ui),
            None if !rows.is_empty() => go(0, core, ui),
            _ => {}
        }
    }
    if let Some(i) = current {
        let row = &rows[i];
        if left {
            if row.has_children && row.expanded {
                set_open(ui, row.id, false);
            } else if let Some(p) = core.active_world().parent(row.id) {
                core.selection.set(Some(p));
                ui.hierarchy.reveal = true;
            }
        }
        if right && row.has_children && !row.expanded {
            set_open(ui, row.id, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Vec3;
    use ember_runtime::core::{Name, Tags, Transform};

    /// A scene with roots A..E (in that order) and T, a target with one
    /// child K. Returns (core, [a, b, c, d, e], t, k).
    fn drop_scene() -> (
        tempfile::TempDir,
        EditorCore,
        Vec<EntityId>,
        EntityId,
        EntityId,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        // Start from an empty scene.
        let existing = core.world.entities();
        if !existing.is_empty() {
            core.delete_entities(&existing).unwrap();
        }
        let mut ids = Vec::new();
        for (i, n) in ["A", "B", "C", "D", "E"].iter().enumerate() {
            let t = Transform::from_translation(Vec3::new(i as f32, 1.0, 0.0));
            ids.push(core.create_entity(n, None, Some(t)).unwrap());
        }
        let t = core
            .create_entity(
                "T",
                None,
                Some(Transform::from_translation(Vec3::new(0.0, 5.0, 0.0))),
            )
            .unwrap();
        let k = core.create_entity("K", Some(t), None).unwrap();
        (dir, core, ids, t, k)
    }

    #[test]
    fn dropping_a_multi_selection_onto_an_entity_parents_all_of_it() {
        let (_d, mut core, ids, t, k) = drop_scene();
        let mut ui = UiState::default();
        // Select B, D and A (click order), drag from D.
        core.selection.set_many(vec![ids[1], ids[3], ids[0]]);
        let dragged = drag_payload(&core, ids[3]);
        assert_eq!(dragged, vec![ids[0], ids[1], ids[3]], "hierarchy order");
        assert!(drop_allowed(core.active_world(), &dragged, t));
        let before: Vec<Vec3> = dragged
            .iter()
            .map(|&e| core.world.live_global_transform(e).translation())
            .collect();
        apply_drop(&mut core, &mut ui, &dragged, Drop::Inside(t));
        let w = core.active_world();
        assert_eq!(w.children_ordered(t), vec![k, ids[0], ids[1], ids[3]]);
        for (e, p) in dragged.iter().zip(&before) {
            assert!((w.live_global_transform(*e).translation() - *p).length() < 1e-4);
        }
        assert_eq!(w.roots_ordered(), vec![ids[2], ids[4], t]);
        // One undo step restores everything.
        core.undo().unwrap();
        assert_eq!(
            core.world.roots_ordered(),
            vec![ids[0], ids[1], ids[2], ids[3], ids[4], t]
        );
    }

    #[test]
    fn multi_selection_drops_between_siblings_stay_together() {
        let (_d, mut core, ids, t, _k) = drop_scene();
        let mut ui = UiState::default();
        let [a, b, c, d, e] = [ids[0], ids[1], ids[2], ids[3], ids[4]];
        // A and B below D: C, D, A, B, E (the old one-by-one insert gave
        // C, A, D, B, E).
        core.selection.set_many(vec![a, b]);
        let dragged = drag_payload(&core, a);
        apply_drop(&mut core, &mut ui, &dragged, Drop::After(d));
        assert_eq!(core.world.roots_ordered(), vec![c, d, a, b, e, t]);
        // Back above C.
        apply_drop(&mut core, &mut ui, &dragged, Drop::Before(c));
        assert_eq!(core.world.roots_ordered(), vec![a, b, c, d, e, t]);
        // To the end of the roots.
        apply_drop(&mut core, &mut ui, &dragged, Drop::Root);
        assert_eq!(core.world.roots_ordered(), vec![c, d, e, t, a, b]);
    }

    #[test]
    fn drags_never_move_entities_into_themselves() {
        let (_d, mut core, ids, t, k) = drop_scene();
        let mut ui = UiState::default();
        // Dragging an unselected row moves only that row.
        core.selection.set_many(vec![ids[0], ids[1]]);
        assert_eq!(drag_payload(&core, ids[2]), vec![ids[2]]);
        // A selected parent and child: only the parent is dragged.
        core.selection.set_many(vec![t, k]);
        let dragged = drag_payload(&core, k);
        assert_eq!(dragged, vec![t]);
        assert!(!drop_allowed(core.active_world(), &dragged, k));
        let undo = core.history.undo_len();
        apply_drop(&mut core, &mut ui, &dragged, Drop::Inside(k));
        assert_eq!(core.world.parent(k), Some(t));
        assert_eq!(core.history.undo_len(), undo, "nothing recorded");
        assert!(ui.status.as_ref().is_some_and(|s| s.1));
    }

    fn world() -> (World, EntityId, EntityId, EntityId) {
        let mut w = World::new();
        let a = w.spawn_named("Player");
        let b = w.spawn_named("Gun");
        let c = w.spawn_named("Enemy");
        w.set_parent(b, Some(a)).unwrap();
        w.insert(c, Tags(vec!["hostile".into()])).unwrap();
        (w, a, b, c)
    }

    #[test]
    fn flatten_respects_collapse_and_order() {
        let (w, a, b, c) = world();
        let mut ui = UiState::default();
        let rows = flatten(&w, &ui);
        let ids: Vec<EntityId> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![a, b, c]);
        assert_eq!(rows[1].depth, 1);
        assert!(rows[0].has_children);
        ui.hierarchy.collapsed.insert(a);
        let rows = flatten(&w, &ui);
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![a, c]);
    }

    #[test]
    fn search_matches_name_tag_component_and_id() {
        let (mut w, _a, b, c) = world();
        w.insert(b, Name("Laser Gun".into())).unwrap();
        let mut ui = UiState::default();
        ui.hierarchy.filter = "laser".into();
        let rows = flatten(&w, &ui);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, b);
        assert_eq!(rows[0].context.as_deref(), Some("Player"));
        ui.hierarchy.filter = "HOSTILE".into();
        assert_eq!(flatten(&w, &ui)[0].id, c);
        ui.hierarchy.filter = "t:tags".into();
        assert_eq!(flatten(&w, &ui).len(), 1);
        ui.hierarchy.filter = format!("#{}", c.0);
        assert_eq!(flatten(&w, &ui)[0].id, c);
    }

    #[test]
    fn reveal_expands_ancestors() {
        let (w, a, b, _) = world();
        let mut ui = UiState::default();
        ui.hierarchy.collapsed.insert(a);
        reveal(&w, &mut ui, b);
        assert!(!ui.hierarchy.collapsed.contains(&a));
        assert!(ui.hierarchy.reveal);
    }

    #[test]
    fn ancestry_check_prevents_cycles() {
        let (w, a, b, c) = world();
        assert!(is_ancestor(&w, a, b));
        assert!(!is_ancestor(&w, b, a));
        assert!(!is_ancestor(&w, c, a));
    }

    #[test]
    fn icons_reflect_components() {
        let mut w = World::new();
        let cam = w.spawn_named("c");
        w.insert(cam, Camera::default()).unwrap();
        let empty = w.spawn_named("e");
        assert_eq!(entity_icon(&w, cam), icons::VIDEO_CAMERA);
        assert_eq!(entity_icon(&w, empty), icons::CROSSHAIR);
        let fire = w.spawn_named("f");
        w.insert(fire, ParticleEmitter::default()).unwrap();
        assert_eq!(entity_icon(&w, fire), icons::FIRE);
    }
}
