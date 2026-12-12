//! Which panel owns the keyboard.
//!
//! egui only tracks keyboard focus for widgets that take text. A click on
//! the inspector's empty space (a near miss of a field) leaves no widget
//! focused, so before this module every key went to the scene: Ctrl+A
//! selected the whole scene, the next letters ran viewport tools, and the
//! following edit landed on every entity. Users expect the panel they last
//! clicked to own the keyboard, like in every other editor.
//!
//! So the editor tracks a *keyboard scope*: the dock panel that received
//! the last mouse press (anywhere in it, widget or not, the tab bar
//! included). Commands that act on the scene selection or the viewport
//! ([`super::commands::CommandScope::Scene`]: Select All, Delete,
//! Duplicate, tools, Frame, …) only run from the keyboard while the Scene
//! view or the Hierarchy owns the keyboard, or while the pointer is over
//! one of them. Elsewhere their keys do nothing, so a stray key press in
//! the inspector can never change the scene. Global commands (Save, Undo,
//! Play, the palette) work from every panel.
//!
//! Presses are mapped by the layer they land on, recorded while each frame
//! draws: the dock area and every undocked panel window map to their
//! panels, the scene view's own overlays to the Scene view, and any other
//! floating window (the documentation, a dialog) owns the keyboard itself,
//! even where it floats over the scene.

use egui::{LayerId, Order, Pos2, RichText, Ui};
use egui_dock::{DockState, SurfaceIndex};
use ember_runtime::core::EntityId;

use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use crate::core::EditorCore;

/// Keyboard routing state.
#[derive(Debug)]
pub struct FocusState {
    /// The panel that owns the keyboard: the last one pressed in (`None`:
    /// a floating window, such as the documentation viewer).
    pub scope: Option<Tab>,
    /// The entities the last Select All selected (to say so while that
    /// selection lasts: an edit then changes every entity).
    pub select_all: Option<Vec<EntityId>>,
    /// Layers of the scene view's own floating overlays (tool bar, View
    /// menu button, UI anchor tools) in the last frame: a press on them
    /// belongs to the Scene view. Every other floating window is not the
    /// scene. (The statistics overlay takes no clicks.)
    scene_layers: Vec<LayerId>,
    /// Overlay layers recorded while the current frame draws.
    next_scene_layers: Vec<LayerId>,
    /// The layer each dock surface was drawn in during the last frame
    /// (the main dock area and every undocked window).
    surface_layers: Vec<(LayerId, SurfaceIndex)>,
    /// Panels drawn in the current frame, with their layer.
    drawn: Vec<(LayerId, Tab)>,
    /// The world's next entity id at the end of the last frame: a selected
    /// entity at or above it was created this frame (see
    /// [`follow_new_selection`]). `None` before the first frame.
    seen_next_id: Option<u64>,
}

impl Default for FocusState {
    fn default() -> Self {
        Self {
            // The scene view is the centre of a fresh editor.
            scope: Some(Tab::Scene),
            select_all: None,
            scene_layers: Vec::new(),
            next_scene_layers: Vec::new(),
            surface_layers: Vec::new(),
            drawn: Vec::new(),
            seen_next_id: None,
        }
    }
}

/// Records that a scene view overlay was drawn in `layer` this frame.
pub fn record_scene_overlay(ui: &mut UiState, layer: LayerId) {
    if !ui.focus.next_scene_layers.contains(&layer) {
        ui.focus.next_scene_layers.push(layer);
    }
}

/// Records that the dock drew `tab` in `layer` this frame.
pub fn record_panel(ui: &mut UiState, layer: LayerId, tab: &Tab) {
    ui.focus.drawn.push((layer, tab.clone()));
}

/// Maps the panels drawn this frame to their dock surfaces (call after the
/// dock is drawn and put back into `ui.dock`).
pub fn end_dock(ui: &mut UiState) {
    let drawn = std::mem::take(&mut ui.focus.drawn);
    let mut layers: Vec<(LayerId, SurfaceIndex)> = Vec::new();
    for (layer, tab) in drawn {
        if let Some(path) = ui.dock.find_tab(&tab)
            && !layers.iter().any(|(l, _)| *l == layer)
        {
            layers.push((layer, path.surface));
        }
    }
    ui.focus.surface_layers = layers;
}

/// Hands the keyboard to the Hierarchy when this frame selected an entity
/// it created (a Create menu item, a prefab or model dropped from Assets or
/// the Starter Content) while another panel owned the keyboard, so the
/// arrow keys walk the hierarchy from the new object at once (Unity and
/// Godot focus their hierarchy after creating). A creation in the scene
/// view keeps the keyboard there; the hierarchy's arrows work from it too.
/// A copy made with a shortcut (Ctrl+D, Ctrl+V) leaves the keyboard where
/// the user is typing. Call once per frame, after the panels.
pub fn follow_new_selection(ctx: &egui::Context, core: &EditorCore, ui: &mut UiState) {
    let world = core.active_world();
    let next = world.next_id().0;
    let seen = ui.focus.seen_next_id.replace(next);
    let Some(seen) = seen else {
        return;
    };
    let created = core
        .selection
        .primary()
        .is_some_and(|p| p.0 >= seen && world.contains(p));
    let elsewhere = !matches!(ui.focus.scope, Some(Tab::Scene | Tab::Hierarchy));
    // Shortcut events are consumed by now; the held modifier remains.
    let shortcut = ctx.input(|i| i.modifiers.command);
    if created
        && elsewhere
        && !shortcut
        && ui.dock.find_tab(&Tab::Hierarchy).is_some()
        && !core.is_playing()
    {
        ui.focus.scope = Some(Tab::Hierarchy);
    }
}

/// The dock panel shown at `pos` on `surface`.
pub fn panel_at(dock: &DockState<Tab>, surface: SurfaceIndex, pos: Pos2) -> Option<Tab> {
    dock.iter_leaves()
        .filter(|(path, _)| path.surface == surface)
        .find(|(_, leaf)| leaf.rect.contains(pos))
        .and_then(|(_, leaf)| leaf.tabs.get(leaf.active.0).cloned())
}

/// The panel an undocked window shows when a press misses its leaves (its
/// frame or title): the window's first leaf.
fn window_panel(dock: &DockState<Tab>, surface: SurfaceIndex) -> Option<Tab> {
    dock.iter_leaves()
        .filter(|(path, _)| path.surface == surface)
        .find_map(|(_, leaf)| leaf.tabs.get(leaf.active.0).cloned())
}

/// What a press at `pos` hands the keyboard to: `Some(Some(tab))` a dock
/// panel (docked or undocked), `Some(None)` a floating window that is not
/// a panel, `None` nothing new (menus, popups, dialogs and the menu or
/// status bar leave the scope alone).
fn target_at(ctx: &egui::Context, ui: &UiState, pos: Pos2) -> Option<Option<Tab>> {
    let layer = ctx.layer_id_at(pos)?;
    // Only the scene view's own overlays belong to it: a window floating
    // above the scene (the documentation, an undocked panel) does not.
    if ui.focus.scene_layers.contains(&layer) {
        return Some(Some(Tab::Scene));
    }
    if let Some(&(_, surface)) = ui.focus.surface_layers.iter().find(|(l, _)| *l == layer) {
        let tab = panel_at(&ui.dock, surface, pos);
        if surface == SurfaceIndex::main() {
            return tab.map(Some);
        }
        return Some(tab.or_else(|| window_panel(&ui.dock, surface)));
    }
    match layer.order {
        Order::Background => panel_at(&ui.dock, SurfaceIndex::main(), pos).map(Some),
        Order::Middle => Some(None),
        _ => None,
    }
}

/// Updates the keyboard scope from this frame's mouse presses. Runs before
/// the panels are drawn (it uses the previous frame's layout), so a panel
/// can ask [`has_keyboard`] in the very frame it is clicked.
pub fn begin_frame(ctx: &egui::Context, ui: &mut UiState) {
    ui.focus.scene_layers = std::mem::take(&mut ui.focus.next_scene_layers);
    ui.focus.drawn.clear();
    let press = ctx.input(|i| {
        i.pointer
            .any_pressed()
            .then(|| i.pointer.press_origin().or(i.pointer.interact_pos()))
            .flatten()
    });
    if let Some(pos) = press
        && let Some(target) = target_at(ctx, ui, pos)
    {
        ui.focus.scope = target;
    }
    validate_scope(ui);
}

/// Is `tab` shown (the active tab of its leaf)?
pub fn tab_visible(ui: &UiState, tab: &Tab) -> bool {
    let Some(path) = ui.dock.find_tab(tab) else {
        return false;
    };
    ui.dock
        .iter_leaves()
        .find(|(p, _)| p.surface == path.surface && p.node == path.node)
        .is_some_and(|(_, leaf)| leaf.tabs.get(leaf.active.0) == Some(tab))
}

/// May the running game keep the keyboard and mouse this frame? Only while
/// the Scene view is shown and nothing outside the game's picture was
/// pressed: a click into a script tab (or its title), the inspector or any
/// other panel takes the keyboard back for the editor before the panels
/// see the frame's keys, so Ctrl+S there saves the script instead of
/// reaching the game.
pub fn game_keeps_input(ctx: &egui::Context, ui: &UiState) -> bool {
    if !tab_visible(ui, &Tab::Scene) {
        return false;
    }
    let press = ctx.input(|i| {
        i.pointer
            .any_pressed()
            .then(|| i.pointer.press_origin().or(i.pointer.interact_pos()))
            .flatten()
    });
    press.is_none_or(|p| ui.viewport_rect.contains(p))
}

/// Keeps the keyboard on a visible panel: when the owning panel was closed
/// (Ctrl+W, its close button, a layout reset) or hidden behind another tab
/// of its leaf, the keyboard moves to the panel shown in its place, else
/// to the focused panel, else to the Scene view.
pub fn validate_scope(ui: &mut UiState) {
    let Some(tab) = ui.focus.scope.clone() else {
        return;
    };
    if let Some(path) = ui.dock.find_tab(&tab) {
        let leaf = ui
            .dock
            .iter_leaves()
            .find(|(p, _)| p.surface == path.surface && p.node == path.node)
            .map(|(_, leaf)| leaf.tabs.get(leaf.active.0).cloned());
        match leaf {
            Some(Some(active)) if active != tab => ui.focus.scope = Some(active),
            _ => {}
        }
        return;
    }
    let focused = ui.dock.find_active_focused().map(|(_, t)| t.clone());
    ui.focus.scope = focused
        .or_else(|| ui.dock.find_tab(&Tab::Scene).map(|_| Tab::Scene))
        .or_else(|| ui.dock.iter_all_tabs().next().map(|(_, t)| t.clone()));
}

/// Does `tab` own the keyboard?
pub fn has_keyboard(ui: &UiState, tab: &Tab) -> bool {
    ui.focus.scope.as_ref() == Some(tab)
}

/// What is under the pointer: `Some(Some(tab))` a panel, `Some(None)` a
/// floating window that is not a panel, `None` nothing that takes keys.
fn hovered(ctx: &egui::Context, ui: &UiState) -> Option<Option<Tab>> {
    let pos = ctx.pointer_hover_pos()?;
    target_at(ctx, ui, pos)
}

/// The panel under the pointer (not counting popups and windows above it).
pub fn hovered_panel(ctx: &egui::Context, ui: &UiState) -> Option<Tab> {
    hovered(ctx, ui).flatten()
}

/// May keyboard shortcuts act on the scene now? Yes while the Scene view or
/// the Hierarchy owns the keyboard or is under the pointer, unless the
/// pointer is over a floating window that is not a scene panel (the
/// documentation viewer, a dialog): keys typed there are meant for it.
pub fn scene_keys_active(ctx: &egui::Context, ui: &UiState) -> bool {
    let scene_panel = |t: &Option<Tab>| matches!(t, Some(Tab::Scene | Tab::Hierarchy));
    match hovered(ctx, ui) {
        Some(None) => false,
        Some(t) if scene_panel(&t) => true,
        _ => scene_panel(&ui.focus.scope),
    }
}

/// May the selection's edit commands (Duplicate, Delete, Copy, Cut,
/// Paste, Frame, Rename; see `Command::works_from_inspector`) run from the
/// keyboard? Wherever scene keys work, and also while the Inspector, which
/// shows that selection, owns the keyboard or is under the pointer: once a
/// typed value is committed, Ctrl+D duplicates the inspected object as in
/// Unity. (A focused text field still keeps its own keys.)
pub fn selection_keys_active(ctx: &egui::Context, ui: &UiState) -> bool {
    if scene_keys_active(ctx, ui) {
        return true;
    }
    match hovered(ctx, ui) {
        Some(None) => false,
        Some(Some(Tab::Inspector)) => true,
        _ => ui.focus.scope == Some(Tab::Inspector),
    }
}

/// A short name of the panel owning the keyboard, for hints.
pub fn scope_name(ui: &UiState) -> &'static str {
    match &ui.focus.scope {
        Some(Tab::Scene) => "Scene view",
        Some(Tab::Hierarchy) => "Hierarchy",
        Some(Tab::Inspector) => "Inspector",
        Some(Tab::World) => "Scene Settings",
        Some(Tab::Assets) => "Assets panel",
        Some(Tab::Console) => "Console",
        Some(Tab::Debug) => "Debug panel",
        Some(Tab::Search) => "Search panel",
        Some(Tab::Library) => "Starter Content",
        Some(Tab::Profiler) => "Profiler",
        Some(Tab::Connections) => "Connections panel",
        Some(Tab::Saves) => "Saves panel",
        Some(Tab::Tests) => "Test Runner",
        Some(Tab::History) => "Undo History",
        Some(Tab::Docs) => "Documentation",
        Some(Tab::Script(_)) => "script editor",
        Some(Tab::AnimGraph(_)) => "animation graph",
        Some(Tab::MaterialGraph(_)) => "material graph",
        Some(Tab::Sequence(_)) => "timeline",
        None => "window",
    }
}

/// Selects every entity of the edited world and remembers that the
/// selection came from Select All.
pub fn select_all(core: &mut EditorCore, ui: &mut UiState) {
    let ids = core.active_world().entities();
    let n = ids.len();
    core.selection.set_many(ids);
    ui.focus.select_all = Some(core.selection.ids().to_vec());
    if n > 1 {
        ui.status(format!(
            "Selected all {n} entities: edits now apply to every one of them (Esc deselects)"
        ));
    }
}

/// Is the current selection the one the last Select All made?
pub fn selection_is_select_all(core: &EditorCore, ui: &UiState) -> bool {
    core.selection.len() > 1
        && ui
            .focus
            .select_all
            .as_deref()
            .is_some_and(|ids| ids == core.selection.ids())
}

/// What the multi-selection banner asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerAction {
    /// Keep only the primary entity selected.
    KeepPrimary,
    /// Clear the selection.
    Deselect,
}

/// The inspector's multi-selection notice: a plain line for a hand-made
/// multi-selection, a warning with ways out when Select All made it (an
/// edit then changes every entity of the scene).
pub fn multi_edit_banner(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let n = core.selection.len();
    if n < 2 {
        return;
    }
    if !selection_is_select_all(core, ui) {
        u.label(
            RichText::new(format!(
                "{}  {n} entities selected — edits apply to all of them that have the component.",
                icons::STACK,
            ))
            .color(PALETTE.accent)
            .small(),
        );
        return;
    }
    let primary = core
        .selection
        .primary()
        .map(|id| core.active_world().name(id))
        .unwrap_or_default();
    let mut action = None;
    egui::Frame::new()
        .fill(PALETTE.warning.gamma_multiply(0.18))
        .stroke(egui::Stroke::new(1.0, PALETTE.warning))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(u, |u| {
            u.add(
                egui::Label::new(
                    RichText::new(format!(
                        "{}  All {n} entities are selected (Select All). Every change made here is applied to all of them.",
                        icons::WARNING
                    ))
                    .color(PALETTE.warning),
                )
                .wrap(),
            );
            u.horizontal_wrapped(|u| {
                let keep = if primary.is_empty() {
                    "Keep only the active entity".to_string()
                } else {
                    format!("Keep only {primary}")
                };
                if u.button(keep).clicked() {
                    action = Some(BannerAction::KeepPrimary);
                }
                if u.button("Deselect all").clicked() {
                    action = Some(BannerAction::Deselect);
                }
            });
        });
    if let Some(a) = action {
        apply_banner_action(core, ui, a);
    }
}

/// Applies a banner choice.
pub fn apply_banner_action(core: &mut EditorCore, ui: &mut UiState, action: BannerAction) {
    match action {
        BannerAction::KeepPrimary => {
            let p = core.selection.primary();
            core.selection.set(p);
        }
        BannerAction::Deselect => core.selection.clear(),
    }
    ui.focus.select_all = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_are_found_by_position() {
        let mut ui = UiState::default();
        // Give the leaves rectangles like a drawn dock would.
        let mut x = 0.0;
        for (_, leaf) in ui.dock.iter_leaves_mut() {
            leaf.rect = egui::Rect::from_min_size(egui::pos2(x, 0.0), egui::vec2(100.0, 100.0));
            x += 100.0;
        }
        let main = SurfaceIndex::main();
        let tabs: Vec<Option<Tab>> = (0..4)
            .map(|i| panel_at(&ui.dock, main, egui::pos2(i as f32 * 100.0 + 50.0, 50.0)))
            .collect();
        assert!(tabs.iter().all(Option::is_some));
        assert!(panel_at(&ui.dock, main, egui::pos2(-10.0, 50.0)).is_none());
        ui.focus.scope = tabs[0].clone();
        assert!(has_keyboard(&ui, tabs[0].as_ref().unwrap()));
    }

    #[test]
    fn select_all_is_remembered_until_the_selection_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        core.create_entity("A", None, None).unwrap();
        select_all(&mut core, &mut ui);
        assert!(core.selection.len() > 1);
        assert!(selection_is_select_all(&core, &ui));
        let first = core.selection.ids()[0];
        core.selection.toggle(first);
        assert!(!selection_is_select_all(&core, &ui));
        select_all(&mut core, &mut ui);
        apply_banner_action(&mut core, &mut ui, BannerAction::KeepPrimary);
        assert_eq!(core.selection.len(), 1);
        assert!(ui.focus.select_all.is_none());
        select_all(&mut core, &mut ui);
        apply_banner_action(&mut core, &mut ui, BannerAction::Deselect);
        assert!(core.selection.is_empty());
    }
}
