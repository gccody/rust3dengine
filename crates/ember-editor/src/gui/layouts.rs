//! Dock layout presets: the default layout for a desktop monitor and a
//! compact one for laptop screens.
//!
//! At 1366×768 the default layout left the scene view about 817×430
//! points, under half of the screen, with the hierarchy, inspector and
//! asset panels around it. The compact layout gives the scene view three
//! quarters of the width and the full height, and stacks the other panels
//! as tabs in one narrow column on the right: the hierarchy (with assets
//! and console as neighbouring tabs) above the inspector. It is chosen
//! automatically the first time a project opens on a small screen and is
//! always available from View › Layout.

use egui::Vec2;
use egui_dock::{DockState, NodeIndex};

use super::state::{Tab, UiState, default_layout};

/// A dock layout preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutPreset {
    /// Hierarchy left, scene centre, inspector right, assets and console
    /// below.
    Default,
    /// Scene view on three quarters of the screen, every other panel in a
    /// narrow column on the right (laptops).
    Compact,
}

impl LayoutPreset {
    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            LayoutPreset::Default => "Default",
            LayoutPreset::Compact => "Compact (laptop)",
        }
    }

    /// The preset's dock layout.
    pub fn dock(self) -> DockState<Tab> {
        match self {
            LayoutPreset::Default => default_layout(),
            LayoutPreset::Compact => compact_layout(),
        }
    }
}

/// Share of the window width the compact layout gives the scene view.
pub const COMPACT_SCENE_SHARE: f32 = 0.75;

/// The compact layout: the scene view on the left three quarters; on the
/// right, the hierarchy (with assets and console as tabs) above the
/// inspector (with scene settings).
pub fn compact_layout() -> DockState<Tab> {
    let mut dock = DockState::new(vec![Tab::Scene]);
    let tree = dock.main_surface_mut();
    let [_scene, right] = tree.split_right(
        NodeIndex::root(),
        COMPACT_SCENE_SHARE,
        vec![Tab::Inspector, Tab::World],
    );
    let _ = tree.split_above(right, 0.38, vec![Tab::Hierarchy, Tab::Assets, Tab::Console]);
    dock
}

/// Is a window of `screen` points small enough for the compact layout (a
/// 1366×768 or 1440×900 laptop, or a 1080p screen at 150 %)?
pub fn is_small_screen(screen: Vec2) -> bool {
    screen.x.is_finite() && screen.y.is_finite() && (screen.x < 1500.0 || screen.y < 880.0)
}

/// Switches to `preset`, keeping open script tabs and leaving a maximized
/// view first. The compact preset also hides the orientation widget (the
/// toolbar's view menu has the same views) so nothing covers the image.
pub fn apply(ui: &mut UiState, preset: LayoutPreset) {
    if let Some(full) = ui.maximized.take() {
        ui.dock = full;
    }
    let scripts: Vec<Tab> = ui
        .dock
        .iter_all_tabs()
        .filter(|(_, t)| matches!(t, Tab::Script(_)))
        .map(|(_, t)| t.clone())
        .collect();
    ui.dock = preset.dock();
    for s in scripts {
        ui.open_tab_now(s);
    }
    ui.view.orientation = preset != LayoutPreset::Compact;
    super::focus::validate_scope(ui);
}

/// Once, on the first frame of a project without a saved layout
/// (`UiState::layout_auto`): small screens get the compact layout.
pub fn auto_choose(ui: &mut UiState) {
    if !std::mem::take(&mut ui.layout_auto) {
        return;
    }
    if is_small_screen(ui.screen) {
        apply(ui, LayoutPreset::Compact);
        ui.status("Small screen: using the compact layout (View › Layout › Default to change)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_screens_are_recognised() {
        assert!(is_small_screen(Vec2::new(1366.0, 768.0)));
        assert!(is_small_screen(Vec2::new(1280.0, 720.0)));
        assert!(is_small_screen(Vec2::new(1440.0, 900.0)));
        assert!(!is_small_screen(Vec2::new(1920.0, 1080.0)));
        assert!(!is_small_screen(Vec2::new(f32::NAN, 500.0)));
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
        assert!(!ui.view.orientation);
        apply(&mut ui, LayoutPreset::Default);
        assert!(ui.view.orientation);
    }

    /// The compact layout keeps the hierarchy and assets in one leaf.
    fn is_compact(dock: &DockState<Tab>) -> bool {
        let leaf = |t: Tab| {
            dock.iter_all_tabs()
                .find(|(_, x)| **x == t)
                .map(|(p, _)| p.node_path())
        };
        leaf(Tab::Hierarchy).is_some() && leaf(Tab::Hierarchy) == leaf(Tab::Assets)
    }

    #[test]
    fn only_the_first_frame_of_a_new_session_chooses() {
        let mut ui = UiState {
            screen: Vec2::new(1366.0, 768.0),
            ..UiState::default()
        };
        assert!(is_compact(&compact_layout()) && !is_compact(&default_layout()));
        auto_choose(&mut ui);
        assert!(!is_compact(&ui.dock), "not asked to");
        ui.layout_auto = true;
        auto_choose(&mut ui);
        assert!(is_compact(&ui.dock));
        assert!(!ui.layout_auto);
        // A big screen keeps the default.
        let mut big = UiState {
            screen: Vec2::new(1920.0, 1080.0),
            layout_auto: true,
            ..UiState::default()
        };
        auto_choose(&mut big);
        assert!(!is_compact(&big.dock));
    }
}
