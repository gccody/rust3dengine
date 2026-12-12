//! Floating panels (a tab dragged out of the dock) that stay reachable.
//!
//! A material graph dragged out of the dock floated half off the bottom of the window,
//! its own tab bar the only way back, and nothing said that dragging that tab onto the
//! dock docks it again. Floating windows are now kept inside the editor's work area (below
//! the menu bar, above the status bar), shrunk if they are bigger than it, and carry a
//! **Dock** button in their corner (also on the tab's right-click menu, "Dock in main
//! window") that puts their tabs back next to the scene view, the way Unity and Unreal
//! offer "Dock" on floating tabs. Dragging a tab still docks it anywhere, with egui_dock's
//! drop targets.

use egui::{Pos2, Rect, Vec2};
use egui_dock::{DockState, Node, NodeIndex, Surface, SurfaceIndex};

use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;

/// Smallest size a floating window is shrunk to when the work area is tiny.
const MIN_SIZE: Vec2 = Vec2::new(240.0, 160.0);

/// `rect` moved (and shrunk if needed) to lie inside `bounds`; `None` when it already
/// does, or when either is degenerate (a window not shown yet has no rect).
pub fn fit_inside(rect: Rect, bounds: Rect) -> Option<Rect> {
    if !rect.is_finite() || !bounds.is_finite() || rect.width() <= 0.0 || bounds.width() <= 0.0 {
        return None;
    }
    if bounds.contains_rect(rect) {
        return None;
    }
    let size = rect
        .size()
        .min(bounds.size())
        .max(MIN_SIZE.min(bounds.size()));
    let min = Pos2::new(
        rect.min
            .x
            .clamp(bounds.min.x, (bounds.max.x - size.x).max(bounds.min.x)),
        rect.min
            .y
            .clamp(bounds.min.y, (bounds.max.y - size.y).max(bounds.min.y)),
    );
    let fitted = Rect::from_min_size(min, size);
    // Within a point: egui rounds window rects.
    ((fitted.min - rect.min).length() > 0.5 || (fitted.size() - rect.size()).length() > 0.5)
        .then_some(fitted)
}

/// The screen rect of floating window `surface` as egui last laid it out (egui_dock 0.22
/// does not track it: `WindowState::rect` stays empty), read from the window's area under
/// the id egui_dock gives it.
fn window_rect(ctx: &egui::Context, surface: SurfaceIndex) -> Option<Rect> {
    let id = egui::Id::unique(format!("window {surface:?}"));
    ctx.memory(|m| m.area_rect(id))
}

/// Moves every floating window of `dock` back inside `bounds`, shrinking it if it is
/// bigger (applied by egui_dock when it draws the window).
pub fn keep_on_screen(ctx: &egui::Context, dock: &mut DockState<Tab>, bounds: Rect) {
    for (i, rect) in windows(ctx, dock) {
        if let Some(fitted) = fit_inside(rect, bounds)
            && let Some(state) = dock.get_window_state_mut(i)
        {
            state.set_position(fitted.min).set_size(fitted.size());
        }
    }
}

/// The floating windows of `dock` with their rects (windows shown at least once).
pub fn windows(ctx: &egui::Context, dock: &DockState<Tab>) -> Vec<(SurfaceIndex, Rect)> {
    dock.iter_surfaces_indexed()
        .filter(|(_, s)| matches!(s, Surface::Window(..)))
        .filter_map(|(i, _)| Some((i, window_rect(ctx, i)?)))
        .filter(|(_, r)| r.is_finite() && r.width() > 0.0)
        .collect()
}

/// The floating window holding `tab`, if it floats.
pub fn window_of(dock: &DockState<Tab>, tab: &Tab) -> Option<SurfaceIndex> {
    let path = dock.find_tab(tab)?;
    (!path.surface.is_main()).then_some(path.surface)
}

/// Moves every tab of floating window `surface` into the main dock, into the leaf holding
/// the scene view (else the first leaf), keeping the active tab active. Returns whether
/// anything moved.
pub fn dock_window(dock: &mut DockState<Tab>, surface: SurfaceIndex) -> bool {
    if surface.is_main() {
        return false;
    }
    let Some(Surface::Window(tree, _)) = dock.remove_surface(surface) else {
        return false;
    };
    let mut tabs = Vec::new();
    let mut active = None;
    for node in tree.iter() {
        if let Node::Leaf(leaf) = node {
            for (i, t) in leaf.tabs.iter().enumerate() {
                if i == leaf.active.0 && active.is_none() {
                    active = Some(t.clone());
                }
                tabs.push(t.clone());
            }
        }
    }
    if tabs.is_empty() {
        return false;
    }
    let target = dock
        .main_surface()
        .iter()
        .enumerate()
        .find(|(_, n)| matches!(n, Node::Leaf(l) if l.tabs.contains(&Tab::Scene)))
        .map(|(i, _)| NodeIndex(i));
    for t in tabs {
        match target {
            Some(leaf) => {
                let main = dock.main_surface_mut();
                main.set_focused_node(leaf);
                main.push_to_focused_leaf(t);
            }
            None => dock.push_to_first_leaf(t),
        }
    }
    if let Some(t) = active
        && let Some(path) = dock.find_tab(&t)
    {
        let _ = dock.set_active_tab(path);
    }
    true
}

/// A **Dock** button in the top-right corner of every floating window. Call after the
/// dock is drawn; a click is queued in `ui.dock_window_requests`.
pub fn dock_buttons(ctx: &egui::Context, ui: &mut UiState) {
    for (surface, rect) in windows(ctx, &ui.dock) {
        let id = egui::Id::unique(("float_dock_button", surface.0));
        let pos = Pos2::new(rect.max.x - 8.0, rect.min.y + 6.0);
        egui::Area::new(id)
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(pos)
            .show(ctx, |a| {
                let button = egui::Button::new(
                    egui::RichText::new(format!("{}  Dock", icons::ARROW_SQUARE_IN))
                        .size(12.0)
                        .color(PALETTE.text),
                )
                .fill(PALETTE.bg_raised);
                if a.add(button)
                    .on_hover_text("Put this panel back in the main window, next to the scene view (or drag its tab onto the dock)")
                    .clicked()
                {
                    ui.dock_window_requests.push(surface);
                }
            });
    }
}

/// Docks the windows asked for by [`dock_buttons`] or the tab menu.
pub fn apply_requests(ui: &mut UiState) {
    let mut requests = std::mem::take(&mut ui.dock_window_requests);
    // Highest index first: removing a surface leaves the others' indices alone, but be safe.
    requests.sort_by_key(|s| std::cmp::Reverse(s.0));
    requests.dedup();
    for s in requests {
        if dock_window(&mut ui.dock, s) {
            ui.status("Panel docked next to the scene view");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h))
    }

    #[test]
    fn windows_off_the_edge_come_back_inside() {
        let bounds = r(0.0, 60.0, 1920.0, 990.0);
        assert_eq!(fit_inside(r(300.0, 200.0, 900.0, 450.0), bounds), None);
        // Hanging off the bottom (the tester's material graph): moved up.
        let fitted = fit_inside(r(340.0, 615.0, 980.0, 460.0), bounds).unwrap();
        assert_eq!(fitted.size(), Vec2::new(980.0, 460.0));
        assert!(bounds.contains_rect(fitted));
        assert_eq!(fitted.min.x, 340.0);
        // Above the menu bar and off the left: moved right and down.
        let fitted = fit_inside(r(-200.0, 10.0, 600.0, 300.0), bounds).unwrap();
        assert_eq!(fitted.min, Pos2::new(0.0, 60.0));
        // Bigger than the work area: shrunk to it.
        let fitted = fit_inside(r(0.0, 0.0, 3000.0, 2000.0), bounds).unwrap();
        assert_eq!(fitted, bounds);
        // Not shown yet, or a degenerate area: left alone.
        assert_eq!(fit_inside(Rect::NOTHING, bounds), None);
        assert_eq!(fit_inside(r(0.0, 0.0, 10.0, 10.0), Rect::NOTHING), None);
    }

    /// The smallest tab viewer, to draw a dock in a test.
    struct Names;

    impl egui_dock::TabViewer for Names {
        type Tab = Tab;
        fn id(&mut self, tab: &mut Tab) -> egui::Id {
            egui::Id::unique(format!("{tab:?}"))
        }
        fn title(&mut self, tab: &mut Tab) -> egui::WidgetText {
            format!("{tab:?}").into()
        }
        fn ui(&mut self, ui: &mut egui::Ui, _tab: &mut Tab) {
            ui.label("body");
        }
    }

    #[test]
    fn floating_windows_are_found_where_egui_dock_draws_them() {
        let ctx = egui::Context::default();
        let mut dock = DockState::new(vec![Tab::Scene]);
        let w = dock.add_window(vec![Tab::MaterialGraph("m.matgraph".into())]);
        if let Some(s) = dock.get_window_state_mut(w) {
            s.set_position(Pos2::new(300.0, 900.0))
                .set_size(Vec2::new(500.0, 400.0));
        }
        let input = || egui::RawInput {
            screen_rect: Some(r(0.0, 0.0, 1280.0, 1000.0)),
            ..Default::default()
        };
        let bounds = r(0.0, 40.0, 1280.0, 900.0);
        for _ in 0..3 {
            let mut out = ctx.run_ui(input(), |u| {
                keep_on_screen(u.ctx(), &mut dock, bounds);
                egui_dock::DockArea::new(&mut dock)
                    .window_bounds(bounds)
                    .show_inside(u, &mut Names);
            });
            out.textures_delta.clear();
        }
        let found = windows(&ctx, &dock);
        assert_eq!(
            found.len(),
            1,
            "the window's area is where egui_dock put it"
        );
        assert_eq!(found[0].0, w);
        assert!(
            bounds.expand(1.0).contains_rect(found[0].1),
            "{:?} inside {bounds:?}",
            found[0].1
        );
    }

    #[test]
    fn docking_a_window_puts_its_tabs_next_to_the_scene() {
        let mut dock = DockState::new(vec![Tab::Scene]);
        let graph = Tab::MaterialGraph("m.matgraph".into());
        let script = Tab::Script("a.spk".into());
        let w = dock.add_window(vec![graph.clone(), script.clone()]);
        assert_eq!(window_of(&dock, &graph), Some(w));
        assert!(dock_window(&mut dock, w));
        assert_eq!(dock.surfaces_count(), 1, "the window is gone");
        assert_eq!(window_of(&dock, &graph), None);
        let scene = dock.find_tab(&Tab::Scene).unwrap();
        for t in [&graph, &script] {
            let p = dock.find_tab(t).unwrap();
            assert_eq!(p.node_path(), scene.node_path(), "in the scene's panel");
        }
        assert!(!dock_window(&mut dock, SurfaceIndex::main()));
    }
}
