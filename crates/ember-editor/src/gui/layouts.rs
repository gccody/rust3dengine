//! Dock layout presets and the user's own saved layouts.
//!
//! The default layout is the one Unity, Godot and Unreal users expect:
//! the hierarchy in a full-height column on the left, the inspector in a
//! full-height column on the right, the scene view in the centre with the
//! assets and console below it. Its column widths are chosen for the
//! screen ([`default_layout_for`]): on a 1366×768 laptop the hierarchy and
//! inspector keep usable pixel widths (a stacked hierarchy over the
//! inspector showed only six to nine rows of a real scene), on a large
//! monitor they grow with it. A compact preset (scene view on three
//! quarters of the screen, every other panel stacked on the right) is
//! still one click away in View › Layout.
//!
//! The window manager maximizes the editor window a few frames after it
//! opens, so a layout chosen on the very first frame was sized for the
//! wrong screen. [`auto_choose`] lays the default out again whenever the
//! window size changes during the session's first moments, until the
//! user touches anything.
//!
//! Layouts the user arranges can be saved under a name (View › Layout ›
//! Save Layout As…) in the editor preferences, so they follow the user
//! from project to project like Unity's layouts do.

use std::collections::BTreeMap;

use egui::Vec2;
use egui_dock::{DockState, NodeIndex};

use super::state::{Tab, UiState};

/// Where a panel sat in the main dock area: the tabs it shared a leaf
/// with, and, when it had a leaf of its own, the side of the split it was
/// on and the panels on the other side. Showing a closed panel again
/// (View › Show …) puts it back from this, like Godot's docks and
/// Unity's windows return to their slot.
#[derive(Clone, Debug, PartialEq)]
pub struct PanelHome {
    /// Other tabs of its leaf, in order.
    pub siblings: Vec<Tab>,
    /// Its position among them.
    pub index: usize,
    /// When it was alone in its leaf: the side it was on, the share of
    /// the split's first (left or top) child, and the tabs on the other
    /// side of the split.
    pub split: Option<(egui_dock::Split, f32, Vec<Tab>)>,
}

/// Records where every open panel sits in the main dock area (called
/// each frame after the dock is drawn, so the place a panel had just
/// before it closed is kept). Documents (scripts, graphs) and panels in
/// floating windows are left out.
pub fn remember_homes(dock: &DockState<Tab>, homes: &mut Vec<(Tab, PanelHome)>) {
    let tree = dock.main_surface();
    for (i, node) in tree.iter().enumerate() {
        let Some(tabs) = node.tabs() else {
            continue;
        };
        let index = NodeIndex(i);
        for (pos, tab) in tabs.iter().enumerate() {
            if tab.is_document() {
                continue;
            }
            let siblings: Vec<Tab> = tabs.iter().filter(|t| *t != tab).cloned().collect();
            let split = if siblings.is_empty() {
                index.parent().and_then(|parent| {
                    let (horizontal, fraction) = match &tree[parent] {
                        egui_dock::Node::Horizontal(s) => (true, s.fraction),
                        egui_dock::Node::Vertical(s) => (false, s.fraction),
                        _ => return None,
                    };
                    let other = if index.is_left() {
                        parent.right()
                    } else {
                        parent.left()
                    };
                    let side = match (horizontal, index.is_left()) {
                        (true, true) => egui_dock::Split::Left,
                        (true, false) => egui_dock::Split::Right,
                        (false, true) => egui_dock::Split::Above,
                        (false, false) => egui_dock::Split::Below,
                    };
                    Some((side, fraction, subtree_tabs(tree, other)))
                })
            } else {
                None
            };
            let home = PanelHome {
                siblings,
                index: pos,
                split,
            };
            match homes.iter_mut().find(|(t, _)| t == tab) {
                Some((_, h)) => *h = home,
                None => homes.push((tab.clone(), home)),
            }
        }
    }
}

/// Every tab under `node`.
fn subtree_tabs(tree: &egui_dock::Tree<Tab>, node: NodeIndex) -> Vec<Tab> {
    let mut out = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.0 >= tree.len() {
            continue;
        }
        match &tree[n] {
            egui_dock::Node::Leaf(leaf) => out.extend(leaf.tabs.iter().cloned()),
            egui_dock::Node::Horizontal(_) | egui_dock::Node::Vertical(_) => {
                stack.push(n.left());
                stack.push(n.right());
            }
            egui_dock::Node::Empty => {}
        }
    }
    out
}

/// Puts `tab` back where [`remember_homes`] last saw it: into the leaf of
/// a panel it shared one with, else beside the panels it was split from,
/// on the same side and with the same share. `false` when none of them
/// is open any more (the caller then picks a usual place).
pub fn restore_home(dock: &mut DockState<Tab>, homes: &[(Tab, PanelHome)], tab: &Tab) -> bool {
    let Some((_, home)) = homes.iter().find(|(t, _)| t == tab) else {
        return false;
    };
    let tree = dock.main_surface_mut();
    // Shared a leaf: back into it, at its old position.
    for s in &home.siblings {
        if let Some((node, _)) = tree.find_tab(s)
            && let Ok(leaf) = tree.leaf_mut(node)
        {
            let at = home.index.min(leaf.tabs.len());
            leaf.tabs.insert(at, tab.clone());
            let _ = leaf.set_active_tab(egui_dock::TabIndex(at));
            return true;
        }
    }
    // Had its own leaf: split the smallest part of the layout that holds
    // the panels that were on the other side.
    let Some((side, fraction, others)) = &home.split else {
        return false;
    };
    let nodes: Vec<NodeIndex> = others
        .iter()
        .filter_map(|t| tree.find_tab(t).map(|(n, _)| n))
        .collect();
    let Some(&first) = nodes.first() else {
        return false;
    };
    let mut target = first;
    while !nodes.iter().all(|n| is_under(*n, target)) {
        match target.parent() {
            Some(p) => target = p,
            None => break,
        }
    }
    let fraction = fraction.clamp(0.05, 0.95);
    tree.split(
        target,
        *side,
        fraction,
        egui_dock::Node::leaf_with(vec![tab.clone()]),
    );
    true
}

/// Is `node` `ancestor` or below it?
fn is_under(node: NodeIndex, ancestor: NodeIndex) -> bool {
    let mut n = Some(node);
    while let Some(x) = n {
        if x == ancestor {
            return true;
        }
        n = x.parent();
    }
    false
}

/// A dock layout preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutPreset {
    /// Hierarchy column left, scene centre, inspector column right,
    /// assets and console below the scene.
    Default,
    /// Scene view on three quarters of the screen, every other panel in a
    /// narrow column on the right.
    Compact,
}

impl LayoutPreset {
    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            LayoutPreset::Default => "Default",
            LayoutPreset::Compact => "Compact (big scene view)",
        }
    }

    /// The preset's dock layout for a window of `screen` points.
    pub fn dock(self, screen: Vec2) -> DockState<Tab> {
        match self {
            LayoutPreset::Default => default_layout_for(screen),
            LayoutPreset::Compact => compact_layout(),
        }
    }
}

/// The screen the default layout is proportioned for when the window size
/// is not known yet.
pub const REFERENCE_SCREEN: Vec2 = Vec2::new(1600.0, 900.0);

/// Height of the menu bar, status bar and the scene's tab bar together
/// (what the dock's vertical split does not share out).
const CHROME_HEIGHT: f32 = 90.0;

/// Pixel widths of the default layout's columns and the height of its
/// bottom panel for a window of `screen` points: `(hierarchy, inspector,
/// bottom)`. The hierarchy keeps room for indented names, the inspector
/// for a label and three number fields, and the scene view at least half
/// of the width.
pub fn default_sizes(screen: Vec2) -> (f32, f32, f32) {
    let screen = sane_screen(screen);
    // On a 1366×768 laptop: about 190 / 300 / 160 points, leaving the scene
    // view about 875 points wide (the hierarchy still shows indented
    // names, the inspector a label and three number fields).
    let hierarchy = (screen.x * 0.14).clamp(180.0, 340.0);
    let inspector = (screen.x * 0.22).clamp(300.0, 460.0);
    let bottom = ((screen.y - CHROME_HEIGHT) * 0.24).clamp(140.0, 340.0);
    // Never squeeze the scene view below half the window.
    let side = hierarchy + inspector;
    let scale = if side > screen.x * 0.5 {
        screen.x * 0.5 / side
    } else {
        1.0
    };
    (hierarchy * scale, inspector * scale, bottom)
}

fn sane_screen(screen: Vec2) -> Vec2 {
    if screen.x.is_finite() && screen.y.is_finite() && screen.x >= 400.0 && screen.y >= 300.0 {
        screen
    } else {
        REFERENCE_SCREEN
    }
}

/// The default layout for a window of `screen` points: hierarchy left and
/// inspector (with scene settings) right, both full height; the scene
/// view in the centre with the assets and console below it.
pub fn default_layout_for(screen: Vec2) -> DockState<Tab> {
    let screen = sane_screen(screen);
    let (hierarchy, inspector, bottom) = default_sizes(screen);
    let mut dock = DockState::new(vec![Tab::Scene]);
    let tree = dock.main_surface_mut();
    // Each split's fraction is the share of its left (or top) side.
    let [centre, _right] = tree.split_right(
        NodeIndex::root(),
        1.0 - inspector / screen.x,
        vec![Tab::Inspector, Tab::World],
    );
    let [centre, _left] = tree.split_left(
        centre,
        hierarchy / (screen.x - inspector),
        vec![Tab::Hierarchy],
    );
    let dock_height = (screen.y - CHROME_HEIGHT).max(bottom * 2.0);
    let _ = tree.split_below(
        centre,
        1.0 - bottom / dock_height,
        vec![Tab::Assets, Tab::Library, Tab::Console],
    );
    dock
}

/// Share of the window width the compact layout gives the scene view.
pub const COMPACT_SCENE_SHARE: f32 = 0.75;

/// The compact layout: the scene view on the left three quarters with the
/// assets, starter content and console in a panel below it (collapsed to its
/// tabs when the preset is applied, see [`apply`]); on the right, the
/// hierarchy above the inspector (with scene settings), each with about half
/// the height.
pub fn compact_layout() -> DockState<Tab> {
    let mut dock = DockState::new(vec![Tab::Scene]);
    let tree = dock.main_surface_mut();
    let [scene, right] = tree.split_right(
        NodeIndex::root(),
        COMPACT_SCENE_SHARE,
        vec![Tab::Inspector, Tab::World],
    );
    let _ = tree.split_above(right, 0.45, vec![Tab::Hierarchy]);
    let _ = tree.split_below(scene, 0.75, vec![Tab::Assets, Tab::Library, Tab::Console]);
    dock
}

/// Is a window of `screen` points a laptop-sized one (a 1366×768 or
/// 1440×900 laptop, or a 1080p screen at 150 %)?
pub fn is_small_screen(screen: Vec2) -> bool {
    screen.x.is_finite() && screen.y.is_finite() && (screen.x < 1500.0 || screen.y < 880.0)
}

/// Replaces the layout with `dock`, keeping open script tabs and leaving
/// a maximized view first. The tabs that were in front stay in front (the
/// Scene view does not give way to the last script carried over), and the
/// panel that had the keyboard keeps it.
fn replace_dock(ui: &mut UiState, dock: DockState<Tab>) {
    if let Some(full) = ui.maximized.take() {
        ui.dock = full;
    }
    let scripts: Vec<Tab> = ui
        .dock
        .iter_all_tabs()
        .filter(|(_, t)| t.is_document())
        .map(|(_, t)| t.clone())
        .collect();
    let focused = ui.dock.find_active_focused().map(|(_, t)| t.clone());
    // The focused leaf's tab last: where leaves merge, it wins.
    let mut in_front: Vec<Tab> = ui
        .dock
        .iter_leaves()
        .filter_map(|(_, leaf)| leaf.tabs.get(leaf.active.0).cloned())
        .filter(|t| Some(t) != focused.as_ref())
        .collect();
    in_front.extend(focused.clone());
    let scope = ui.focus.scope.clone();
    ui.dock = dock;
    ui.collapsed_panels.clear();
    for s in scripts {
        if !ui.has_tab(&s) {
            ui.open_tab_now(s);
        }
    }
    for tab in &in_front {
        let found = ui
            .dock
            .iter_all_tabs()
            .find(|(_, t)| *t == tab)
            .map(|(p, _)| p);
        if let Some(path) = found {
            let _ = ui.dock.set_active_tab(path);
            if Some(tab) == focused.as_ref() {
                ui.dock.set_focused_node_and_surface(path.node_path());
            }
        }
    }
    ui.focus.scope = scope;
    super::focus::validate_scope(ui);
}

/// Switches to `preset`, keeping open script tabs and leaving a maximized
/// view first. Every preset shows the orientation widget: dragging it (and
/// its pan and zoom handles) is the mouse-only way to move the camera. The
/// compact preset collapses the bottom panel.
pub fn apply(ui: &mut UiState, preset: LayoutPreset) {
    let dock = preset.dock(ui.screen);
    replace_dock(ui, dock);
    ui.view.orientation = true;
    if preset == LayoutPreset::Compact {
        super::dock_fit::collapse(ui, &Tab::Assets);
    }
}

/// How long (in frames) the automatic layout follows the window size.
const AUTO_FRAMES: u32 = 180;

/// The automatic first layout of a project without a saved one.
#[derive(Clone, Copy, Debug, Default)]
pub struct AutoLayout {
    /// The window size the default layout was last laid out for.
    applied_for: Option<Vec2>,
    /// Frames since the automatic layout started.
    frames: u32,
}

/// On a project without a saved layout (`UiState::layout_auto`): lays the
/// default layout out for the window, and again whenever the window size
/// changes (the window manager maximizes the window after it opens) until
/// the user presses a mouse button or a few seconds pass. `touched` is
/// "the user pressed something this frame".
pub fn auto_choose(ui: &mut UiState, touched: bool) {
    if !ui.layout_auto {
        return;
    }
    let screen = ui.screen;
    let state = ui.layout_auto_state;
    if state.applied_for != Some(screen) {
        apply(ui, LayoutPreset::Default);
        ui.layout_auto_state.applied_for = Some(screen);
    }
    ui.layout_auto_state.frames += 1;
    if touched || ui.layout_auto_state.frames >= AUTO_FRAMES {
        ui.layout_auto = false;
        ui.layout_auto_state = AutoLayout::default();
    }
}

/// Most saved layouts kept.
pub const MAX_SAVED_LAYOUTS: usize = 24;
/// Longest layout name.
pub const MAX_LAYOUT_NAME: usize = 48;
/// Largest saved layout (RON text).
const MAX_LAYOUT_BYTES: usize = 64 * 1024;

/// Validates a layout name typed by the user: trimmed, not empty, not too
/// long, no control characters.
pub fn layout_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Type a name for the layout".into());
    }
    if name.chars().count() > MAX_LAYOUT_NAME {
        return Err(format!("Use at most {MAX_LAYOUT_NAME} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("The name cannot contain control characters".into());
    }
    if LayoutPreset::Default.label().eq_ignore_ascii_case(name) {
        return Err("`Default` is the built-in layout; choose another name".into());
    }
    Ok(name.to_string())
}

/// The current layout as saved text: script tabs (which belong to a
/// project) are left out, a maximized view is saved restored.
pub fn layout_text(ui: &UiState) -> Result<String, String> {
    let mut dock = ui.maximized.clone().unwrap_or_else(|| ui.dock.clone());
    dock.retain_tabs(|t| !t.is_document());
    if !dock.iter_all_tabs().any(|(_, t)| *t == Tab::Scene) {
        return Err("The layout has no scene view".into());
    }
    let text = ron::to_string(&dock).map_err(|e| e.to_string())?;
    if text.len() > MAX_LAYOUT_BYTES {
        return Err("The layout is too large to save".into());
    }
    Ok(text)
}

/// Reads a saved layout, refusing one without the scene view.
pub fn parse_layout(text: &str) -> Option<DockState<Tab>> {
    if text.len() > MAX_LAYOUT_BYTES {
        return None;
    }
    let dock: DockState<Tab> = ron::from_str(text).ok()?;
    let has_scene = dock.iter_all_tabs().any(|(_, t)| *t == Tab::Scene);
    has_scene.then_some(dock)
}

/// Saves the current layout under `name` in the preferences (replacing a
/// layout of the same name). Returns the name it was saved under.
pub fn save_named(ui: &mut UiState, name: &str) -> Result<String, String> {
    let name = layout_name(name)?;
    let text = layout_text(ui)?;
    let layouts = &mut ui.prefs.layouts;
    if !layouts.contains_key(&name) && layouts.len() >= MAX_SAVED_LAYOUTS {
        return Err(format!(
            "At most {MAX_SAVED_LAYOUTS} layouts can be saved; delete one first"
        ));
    }
    layouts.insert(name.clone(), text);
    ui.prefs_save_now = true;
    Ok(name)
}

/// Switches to the saved layout `name`.
pub fn load_named(ui: &mut UiState, name: &str) -> Result<(), String> {
    let dock = ui
        .prefs
        .layouts
        .get(name)
        .and_then(|t| parse_layout(t))
        .ok_or_else(|| format!("The layout `{name}` cannot be read"))?;
    replace_dock(ui, dock);
    ui.view.orientation = true;
    Ok(())
}

/// Deletes the saved layout `name`.
pub fn delete_named(ui: &mut UiState, name: &str) -> bool {
    let removed = ui.prefs.layouts.remove(name).is_some();
    if removed {
        ui.prefs_save_now = true;
    }
    removed
}

/// Drops saved layouts that cannot be read or are out of bounds (the
/// preferences file is user-editable).
pub fn sanitize_saved(layouts: &mut BTreeMap<String, String>) {
    layouts.retain(|name, text| layout_name(name).is_ok() && parse_layout(text).is_some());
    while layouts.len() > MAX_SAVED_LAYOUTS {
        let Some(last) = layouts.keys().next_back().cloned() else {
            break;
        };
        layouts.remove(&last);
    }
}

/// Scrolls each tab bar so its active tab is visible when it just became
/// active: a panel docked into a crowded tab bar (the Console dragged next
/// to the Inspector, Scene Settings and Debug) opened with its own tab
/// scrolled out of sight. `tab_rects` are this frame's tab button rects;
/// `was_active` the tabs that were active last frame.
pub fn reveal_active_tabs(
    dock: &mut DockState<Tab>,
    tab_rects: &[(Tab, egui::Rect)],
    was_active: &[Tab],
) -> Vec<Tab> {
    let mut active = Vec::new();
    for (_, node) in dock.iter_all_nodes_mut() {
        let egui_dock::Node::Leaf(leaf) = node else {
            continue;
        };
        let Some(tab) = leaf.tabs.get(leaf.active.0).cloned() else {
            continue;
        };
        if !was_active.contains(&tab)
            && let Some((_, r)) = tab_rects.iter().find(|(t, _)| *t == tab)
            && leaf.rect.is_finite()
        {
            let bar = leaf.rect;
            if r.right() > bar.right() - 4.0 {
                leaf.scroll -= r.right() - (bar.right() - 4.0);
            } else if r.left() < bar.left() {
                leaf.scroll += bar.left() - r.left();
            }
            leaf.scroll = leaf.scroll.min(0.0);
        }
        active.push(tab);
    }
    active
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where `tab` is: its leaf's tabs and, for a leaf of its own, the
    /// side and share of its split.
    fn place(dock: &DockState<Tab>, tab: &Tab) -> PanelHome {
        let mut homes = Vec::new();
        remember_homes(dock, &mut homes);
        homes.into_iter().find(|(t, _)| t == tab).unwrap().1
    }

    fn close(dock: &mut DockState<Tab>, tab: &Tab) {
        let path = dock.find_tab(tab).unwrap();
        dock.remove_tab(path);
    }

    #[test]
    fn a_closed_panel_comes_back_where_it_was() {
        // The Hierarchy moved to the right of the scene view (the usual
        // place would be a left column) and the Console into the
        // Inspector's panel.
        let mut dock = DockState::new(vec![Tab::Scene]);
        let tree = dock.main_surface_mut();
        let [scene, _] = tree.split_right(NodeIndex::root(), 0.8, vec![Tab::Hierarchy]);
        tree.split_left(scene, 0.25, vec![Tab::Inspector, Tab::Console, Tab::World]);
        let hierarchy = place(&dock, &Tab::Hierarchy);
        let console = place(&dock, &Tab::Console);
        let mut homes = Vec::new();
        remember_homes(&dock, &mut homes);

        close(&mut dock, &Tab::Hierarchy);
        close(&mut dock, &Tab::Console);
        assert!(dock.find_tab(&Tab::Hierarchy).is_none());
        // Homes are kept for closed panels while the open ones update.
        remember_homes(&dock, &mut homes);
        assert!(restore_home(&mut dock, &homes, &Tab::Console));
        assert_eq!(
            place(&dock, &Tab::Console),
            console,
            "same panel, same spot"
        );
        assert!(restore_home(&mut dock, &homes, &Tab::Hierarchy));
        assert_eq!(
            place(&dock, &Tab::Hierarchy),
            hierarchy,
            "same side and share"
        );
        // Nothing known, or nothing left to put it beside: the caller decides.
        assert!(!restore_home(&mut dock, &homes, &Tab::Profiler));
        let mut alone = DockState::new(vec![Tab::Scene]);
        assert!(!restore_home(&mut alone, &homes, &Tab::Console));
    }

    #[test]
    fn a_panel_split_from_a_group_goes_back_beside_the_whole_group() {
        // Scene over Assets, with the Inspector column to the right of both.
        let mut dock = DockState::new(vec![Tab::Scene]);
        let tree = dock.main_surface_mut();
        let [left, _] = tree.split_right(NodeIndex::root(), 0.7, vec![Tab::Inspector]);
        tree.split_below(left, 0.6, vec![Tab::Assets]);
        let inspector = place(&dock, &Tab::Inspector);
        let mut homes = Vec::new();
        remember_homes(&dock, &mut homes);
        close(&mut dock, &Tab::Inspector);
        assert!(restore_home(&mut dock, &homes, &Tab::Inspector));
        assert_eq!(place(&dock, &Tab::Inspector), inspector);
        let scene = dock.main_surface().find_tab(&Tab::Scene).unwrap().0;
        let inspector_node = dock.main_surface().find_tab(&Tab::Inspector).unwrap().0;
        assert_eq!(
            scene.parent().and_then(NodeIndex::parent),
            inspector_node.parent(),
            "a full-height column again"
        );
    }

    #[test]
    fn small_screens_are_recognised() {
        assert!(is_small_screen(Vec2::new(1366.0, 768.0)));
        assert!(is_small_screen(Vec2::new(1280.0, 720.0)));
        assert!(is_small_screen(Vec2::new(1440.0, 900.0)));
        assert!(!is_small_screen(Vec2::new(1920.0, 1080.0)));
        assert!(!is_small_screen(Vec2::new(f32::NAN, 500.0)));
    }

    #[test]
    fn default_columns_keep_usable_widths_on_every_screen() {
        for screen in [
            Vec2::new(1280.0, 720.0),
            Vec2::new(1366.0, 768.0),
            Vec2::new(1600.0, 900.0),
            Vec2::new(1920.0, 1080.0),
            Vec2::new(2560.0, 1440.0),
            Vec2::new(900.0, 600.0),
        ] {
            let (h, i, b) = default_sizes(screen);
            assert!(
                h + i <= screen.x * 0.5 + 0.5,
                "{screen:?}: scene view keeps half"
            );
            if screen.x >= 1280.0 {
                assert!(h >= 180.0 && i >= 300.0, "{screen:?}: {h} {i}");
            }
            if screen.x == 1366.0 {
                assert!(screen.x - h - i >= 870.0, "{screen:?}: a wide scene view");
            }
            assert!(
                b >= 140.0 && b <= (screen.y - CHROME_HEIGHT) * 0.4,
                "{screen:?}: {b}"
            );
        }
        // Nonsense sizes fall back to the reference screen.
        assert_eq!(
            default_sizes(Vec2::new(f32::NAN, 1.0)),
            default_sizes(REFERENCE_SCREEN)
        );
    }

    #[test]
    fn the_compact_layout_has_every_panel_and_keeps_scripts() {
        let dock = compact_layout();
        for t in [
            Tab::Scene,
            Tab::Hierarchy,
            Tab::Inspector,
            Tab::World,
            Tab::Assets,
            Tab::Library,
            Tab::Console,
        ] {
            assert!(dock.iter_all_tabs().any(|(_, x)| *x == t), "{t:?}");
        }
        let mut ui = UiState::default();
        ui.open_tab_now(Tab::Script("scripts/a.spk".into()));
        ui.toggle_maximize();
        apply(&mut ui, LayoutPreset::Compact);
        assert!(ui.maximized.is_none());
        assert!(ui.has_tab(&Tab::Script("scripts/a.spk".into())));
        assert!(ui.view.orientation, "the mouse-only camera controls stay");
        assert!(super::super::dock_fit::is_collapsed(&ui, &Tab::Assets));
        apply(&mut ui, LayoutPreset::Default);
        assert!(ui.view.orientation);
        assert!(ui.has_tab(&Tab::Script("scripts/a.spk".into())));
    }

    /// The default arrangement: the hierarchy in a column of its own beside
    /// the scene view (not stacked above another panel).
    fn columns(dock: &DockState<Tab>) -> bool {
        let Some((h, _)) = dock.find_main_surface_tab(&Tab::Hierarchy) else {
            return false;
        };
        let Some((i, _)) = dock.find_main_surface_tab(&Tab::Inspector) else {
            return false;
        };
        h != i
            && h.parent()
                .is_some_and(|p| dock.main_surface()[p].is_horizontal())
    }

    #[test]
    fn the_automatic_layout_follows_the_window_until_touched() {
        let mut ui = UiState {
            screen: Vec2::new(1229.0, 675.0),
            ..UiState::default()
        };
        assert!(columns(&default_layout_for(ui.screen)) && !columns(&compact_layout()));
        // Not asked to: nothing changes.
        apply(&mut ui, LayoutPreset::Compact);
        auto_choose(&mut ui, false);
        assert!(!columns(&ui.dock));
        // A project without a saved layout: the default, even on a laptop.
        ui.layout_auto = true;
        auto_choose(&mut ui, false);
        assert!(columns(&ui.dock));
        assert!(ui.layout_auto, "still following the window");
        // The window manager maximizes the window: laid out again.
        ui.screen = Vec2::new(1366.0, 744.0);
        apply(&mut ui, LayoutPreset::Compact);
        auto_choose(&mut ui, false);
        assert!(columns(&ui.dock), "re-laid out for the new size");
        // The user's first click ends it: their changes are never replaced.
        auto_choose(&mut ui, true);
        assert!(!ui.layout_auto);
        ui.screen = Vec2::new(1920.0, 1080.0);
        apply(&mut ui, LayoutPreset::Compact);
        auto_choose(&mut ui, false);
        assert!(!columns(&ui.dock));
    }

    #[test]
    fn switching_layouts_keeps_the_tabs_in_front() {
        let mut ui = UiState {
            screen: Vec2::new(1366.0, 768.0),
            ..Default::default()
        };
        ui.open_tab_now(Tab::Script("scripts/a.spk".into()));
        ui.open_tab_now(Tab::Script("scripts/b.spk".into()));
        ui.focus_tab_now_for_tests(Tab::Scene);
        for preset in [
            LayoutPreset::Compact,
            LayoutPreset::Default,
            LayoutPreset::Compact,
        ] {
            apply(&mut ui, preset);
            assert!(ui.has_tab(&Tab::Script("scripts/b.spk".into())));
            assert_eq!(
                ui.dock.find_active_focused().map(|(_, t)| t.clone()),
                Some(Tab::Scene),
                "{preset:?}: the Scene view stays the active centre tab"
            );
            assert_eq!(ui.focus.scope, Some(Tab::Scene));
        }
        // A script in front stays in front.
        ui.focus_tab_now_for_tests(Tab::Script("scripts/a.spk".into()));
        apply(&mut ui, LayoutPreset::Default);
        assert_eq!(
            ui.dock.find_active_focused().map(|(_, t)| t.clone()),
            Some(Tab::Script("scripts/a.spk".into()))
        );
    }

    #[test]
    fn named_layouts_save_load_and_delete() {
        let mut ui = UiState::default();
        ui.open_tab_now(Tab::Script("scripts/a.spk".into()));
        apply(&mut ui, LayoutPreset::Compact);
        assert_eq!(save_named(&mut ui, "  Wide  ").unwrap(), "Wide");
        assert!(ui.prefs_save_now);
        // Script tabs belong to a project: not saved with the layout.
        assert!(!ui.prefs.layouts["Wide"].contains("a.spk"));
        assert!(save_named(&mut ui, "").is_err());
        assert!(save_named(&mut ui, "default").is_err());
        assert!(save_named(&mut ui, &"x".repeat(MAX_LAYOUT_NAME + 1)).is_err());
        apply(&mut ui, LayoutPreset::Default);
        assert!(columns(&ui.dock));
        load_named(&mut ui, "Wide").unwrap();
        assert!(!columns(&ui.dock));
        assert!(
            ui.has_tab(&Tab::Script("scripts/a.spk".into())),
            "open scripts stay open"
        );
        assert!(load_named(&mut ui, "Missing").is_err());
        // Saved layouts survive the preferences round trip.
        let text = serde_json::to_string(&ui.prefs).unwrap();
        let (back, problems) = crate::gui::parse_prefs(&text);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(back.layouts.contains_key("Wide"));
        // Broken entries in a hand-edited file are dropped.
        let mut layouts = back.layouts.clone();
        layouts.insert("Bad".into(), "not a layout".into());
        layouts.insert("\u{7}".into(), ui.prefs.layouts["Wide"].clone());
        sanitize_saved(&mut layouts);
        assert_eq!(layouts.keys().collect::<Vec<_>>(), vec!["Wide"]);
        assert!(delete_named(&mut ui, "Wide"));
        assert!(!delete_named(&mut ui, "Wide"));
        // There is a limit.
        for i in 0..MAX_SAVED_LAYOUTS {
            save_named(&mut ui, &format!("L{i}")).unwrap();
        }
        assert!(save_named(&mut ui, "One more").is_err());
        assert!(save_named(&mut ui, "L3").is_ok(), "replacing is fine");
    }

    #[test]
    fn a_newly_active_tab_is_scrolled_into_view() {
        let mut dock = DockState::new(vec![Tab::Inspector, Tab::World, Tab::Debug, Tab::Console]);
        let bar = egui::Rect::from_min_size(egui::pos2(1200.0, 60.0), egui::vec2(400.0, 800.0));
        for (_, node) in dock.iter_all_nodes_mut() {
            if let egui_dock::Node::Leaf(leaf) = node {
                leaf.rect = bar;
                leaf.active = egui_dock::TabIndex(3);
            }
        }
        let rect = |x: f32| egui::Rect::from_min_size(egui::pos2(x, 60.0), egui::vec2(110.0, 30.0));
        let rects = vec![
            (Tab::Inspector, rect(1200.0)),
            (Tab::World, rect(1310.0)),
            (Tab::Debug, rect(1420.0)),
            (Tab::Console, rect(1530.0)),
        ];
        let active = reveal_active_tabs(&mut dock, &rects, &[Tab::Inspector]);
        assert_eq!(active, vec![Tab::Console]);
        let scroll = |dock: &mut DockState<Tab>| {
            dock.iter_all_nodes_mut()
                .find_map(|(_, n)| match n {
                    egui_dock::Node::Leaf(l) => Some(l.scroll),
                    _ => None,
                })
                .unwrap()
        };
        assert!(
            (scroll(&mut dock) + 44.0).abs() < 0.01,
            "{}",
            scroll(&mut dock)
        );
        // Once revealed, the user's own scrolling is left alone.
        reveal_active_tabs(&mut dock, &rects, &active);
        assert!((scroll(&mut dock) + 44.0).abs() < 0.01);
    }
}
