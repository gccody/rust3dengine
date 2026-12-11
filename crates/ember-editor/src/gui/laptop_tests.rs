//! Whole-editor tests of level design on a small laptop screen (1366×768):
//! the default layout's columns, quick flicks on the gizmo, dock tabs and the
//! scene view's hints, driven through [`super::harness::Harness`].

use egui::{Event, Modifiers, PointerButton, Pos2, Vec2};
use ember_runtime::core::glam::{Vec2 as GVec2, Vec3};
use ember_runtime::render::world_to_screen;

use super::harness::Harness;
use super::state::Tab;

/// A laptop's screen.
const LAPTOP: Vec2 = Vec2::new(1366.0, 768.0);

/// Where the X arrow of the move gizmo on the selection at `at` is on
/// screen: `px` pixels from its centre along the arrow.
fn x_arrow(h: &Harness, at: Vec3, px: f32) -> (Pos2, Vec2) {
    let rect = h.ui.viewport_rect;
    let size = GVec2::new(rect.width(), rect.height());
    let cam = h.core.editor_camera.desc();
    let c = world_to_screen(&cam, at, size).unwrap();
    let e = world_to_screen(&cam, at + Vec3::X * 0.05, size).unwrap();
    let dir = (e - c).normalize();
    let p = c + dir * px;
    (
        Pos2::new(rect.min.x + p.x, rect.min.y + p.y),
        egui::vec2(dir.x, dir.y),
    )
}

#[test]
fn a_quick_flick_on_a_gizmo_handle_still_moves() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Wall", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let (p, dir) = x_arrow(&h, Vec3::ZERO, 70.0);
    h.hover(p);
    assert_eq!(
        h.ui.hovered_axis,
        Some(crate::gizmo::Axis::X),
        "on the arrow"
    );
    h.press_at(p, PointerButton::Primary);
    // The move and the release arrive in the same frame.
    let to = p + dir * 80.0;
    h.burst(vec![
        Event::PointerMoved(to),
        Event::PointerButton {
            pos: to,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
    ]);
    h.idle();
    let x = h.core.world.global_transform(id).translation().x;
    assert!(x > 0.1, "the flick moved the object: {x}");
    assert!(!h.core.is_editing());
}

#[test]
fn a_bigger_handle_size_grabs_from_further_away() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Wall", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let (p, dir) = x_arrow(&h, Vec3::ZERO, 70.0);
    let off = p + egui::vec2(-dir.y, dir.x) * 16.0;
    h.hover(off);
    assert_eq!(h.ui.hovered_axis, None, "16 px beside the arrow");
    h.ui.prefs.handle_scale = 2.0;
    h.hover(off);
    h.hover(off);
    assert!(h.ui.hovered_axis.is_some(), "the bigger gizmo reaches it");
}

/// The console's tab title (in the tab bar above its panel).
fn console_title(h: &Harness) -> egui::Rect {
    let panel = h.panel(&Tab::Console);
    let bar = egui::Rect::from_min_max(
        egui::pos2(panel.min.x, panel.min.y - 2.0),
        egui::pos2(panel.max.x, panel.min.y + 34.0),
    );
    let title = format!("{}  Console", super::icons::TERMINAL_WINDOW);
    h.find_in(&title, bar).expect("console tab title")
}

/// Double-clicks the console's tab title.
fn double_click_console_title(h: &mut Harness) {
    let title = console_title(h).center();
    h.hover(title);
    let ev = |pressed| Event::PointerButton {
        pos: title,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    for _ in 0..2 {
        h.frame(vec![ev(true)]);
        h.frame(vec![ev(false)]);
    }
    h.idle();
}

#[test]
fn double_clicking_a_tab_title_maximizes_its_panel() {
    let mut h = Harness::with_screen(LAPTOP);
    double_click_console_title(&mut h);
    assert!(h.ui.maximized.is_some(), "double-click maximizes");
    assert!(h.ui.has_tab(&Tab::Console) && !h.ui.has_tab(&Tab::Hierarchy));
    // (The harness clock does not run, so a second double-click here
    // would count as a triple click: restore in a fresh window.)
    let mut h = Harness::with_screen(LAPTOP);
    h.ui.toggle_maximize_tab(Tab::Console);
    h.idle();
    double_click_console_title(&mut h);
    assert!(h.ui.maximized.is_none(), "and again restores");
    assert!(h.ui.has_tab(&Tab::Hierarchy));
}

#[test]
fn the_surface_tip_shows_on_the_centre_handle_before_first_use() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Crate", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let (centre, _) = x_arrow(&h, Vec3::ZERO, 0.0);
    h.hover(centre);
    assert_eq!(h.ui.hovered_axis, Some(crate::gizmo::Axis::Center));
    assert!(
        h.find_containing("hold S to drop").is_some(),
        "the tip shows before the first drag"
    );
    assert!(h.ui.toasts.is_empty(), "never as a toast");
    h.ui.view_tools.surface_hint_shown = true;
    h.hover(centre);
    assert!(h.find_containing("hold S to drop").is_none());
}

#[test]
fn flying_is_slower_close_up() {
    use super::view_tools::fly_speed;
    assert_eq!(fly_speed(1.0, 14.0, false), 6.0);
    assert!(fly_speed(1.0, 2.0, false) < 1.0);
    assert_eq!(fly_speed(1.0, 2.0, true), 3.0 * fly_speed(1.0, 2.0, false));
    assert!(fly_speed(1.0, 1000.0, false) <= 18.0);
    assert_eq!(fly_speed(1.0, f32::NAN, false), 6.0);
}

/// A harness on a laptop screen whose first frame chose the layout, as a
/// project opened for the first time does.
fn laptop() -> Harness {
    let mut h = Harness::with_screen(LAPTOP);
    h.ui.layout_auto = true;
    h.idle();
    h.idle();
    h
}

#[test]
fn a_laptop_gets_full_height_hierarchy_and_inspector_columns() {
    let mut h = laptop();
    let view = h.ui.viewport_rect;
    let hierarchy = h.panel(&Tab::Hierarchy);
    let inspector = h.panel(&Tab::Inspector);
    let assets = h.panel(&Tab::Assets);
    // Unity/Godot arrangement: hierarchy | scene | inspector, assets below
    // the scene only.
    assert!(
        hierarchy.max.x <= view.min.x + 1.0,
        "{hierarchy:?} {view:?}"
    );
    assert!(
        inspector.min.x >= view.max.x - 1.0,
        "{inspector:?} {view:?}"
    );
    assert!(assets.min.y >= view.max.y - 1.0 && assets.min.x >= hierarchy.max.x - 1.0);
    // Both columns run (almost) the full height: a real scene shows
    // twenty rows or more, not six.
    for (name, r) in [("hierarchy", hierarchy), ("inspector", inspector)] {
        assert!(r.height() >= LAPTOP.y - 140.0, "{name} {r:?}");
    }
    assert!(hierarchy.width() >= 200.0, "{hierarchy:?}");
    assert!(inspector.width() >= 300.0, "{inspector:?}");
    // The scene view keeps most of the centre.
    assert!(view.width() >= LAPTOP.x * 0.55, "{view:?}");
    assert!(view.height() >= 360.0, "{view:?}");
    for t in [Tab::Console, Tab::World] {
        assert!(h.ui.has_tab(&t), "{t:?}");
    }
    // The placement strip has its own band below the image.
    h.ui.view_tools.palette_open = true;
    h.idle();
    h.idle();
    let band = h.ui.view_tools.place_band.expect("strip band");
    assert!(band.min.y >= h.ui.viewport_rect.max.y - 0.5, "{band:?}");
    // A big screen gets the same arrangement with wider columns.
    let mut big = Harness::with_screen(Vec2::new(1920.0, 1080.0));
    big.ui.layout_auto = true;
    big.idle();
    big.idle();
    assert!(big.ui.view.orientation);
    assert!(big.panel(&Tab::Hierarchy).max.x <= big.ui.viewport_rect.min.x + 1.0);
    assert!(big.panel(&Tab::Inspector).width() > inspector.width());
}

/// A drag on the splitter between the hierarchy and the scene view moves
/// it, and the new width is still there frames later.
#[test]
fn dragging_a_splitter_sticks() {
    let mut h = laptop();
    let before = h.panel(&Tab::Hierarchy);
    let x = (before.max.x + h.ui.viewport_rect.min.x) / 2.0;
    let y = before.center().y;
    h.drag(Pos2::new(x, y), Pos2::new(x + 80.0, y), 8);
    for _ in 0..5 {
        h.idle();
    }
    let after = h.panel(&Tab::Hierarchy);
    assert!(
        after.width() > before.width() + 40.0,
        "{before:?} -> {after:?}"
    );
}

#[test]
fn the_view_menu_fits_on_a_laptop_screen() {
    let mut h = laptop();
    let view = h.find_containing("  View").expect("View menu");
    h.click(view.center());
    h.idle();
    let grid = h.find("Grid").expect("menu open");
    assert!(grid.max.y < LAPTOP.y);
    for label in ["Render mode", "Camera and mouse", "Game UI and play"] {
        let r = h
            .find_containing(label)
            .unwrap_or_else(|| panic!("{label}"));
        assert!(r.max.y <= LAPTOP.y - 20.0, "{label} at {r:?}");
    }
}

#[test]
fn the_maximized_view_floats_a_mini_inspector() {
    let mut h = laptop();
    let id = h
        .core
        .create_blockout(
            ember_runtime::core::BlockoutShape::default(),
            None,
            ember_runtime::core::Transform::default(),
        )
        .unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    assert!(h.find("Steps").is_some(), "the inspector shows the stairs");
    let centre = h.ui.viewport_rect.center();
    h.hover(centre);
    h.key(egui::Key::Space, Modifiers::SHIFT);
    h.idle();
    assert!(h.ui.maximized.is_some());
    assert!(!h.ui.has_tab(&Tab::Inspector));
    let rise = h
        .find("Steps")
        .expect("the mini-inspector shows the parameters");
    assert!(h.ui.viewport_rect.contains(rise.center()));
    assert!(h.find("Position").is_some());
    h.key(egui::Key::Space, Modifiers::SHIFT);
    assert!(h.ui.maximized.is_none());
}

/// Types `text` (one capital letter) as Shift+`key`, as a keyboard does.
fn shift_letter(h: &mut Harness, key: egui::Key, text: &str) {
    h.burst(vec![
        Event::ModifiersChanged(Modifiers::SHIFT),
        Harness::key_event(key, Modifiers::SHIFT),
        Event::Text(text.into()),
    ]);
    h.frame(vec![
        Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::SHIFT,
        },
        Event::ModifiersChanged(Modifiers::NONE),
    ]);
}

#[test]
fn capital_letters_in_a_name_field_start_no_modal_transform() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Floor", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let row = h
        .find_in("Floor", h.panel(&Tab::Hierarchy))
        .expect("row drawn");
    h.click(row.center());
    h.key(egui::Key::F2, Modifiers::NONE);
    h.idle();
    assert!(h.ui.renaming.is_some(), "renaming");
    // " Eric", " Wes", " Rob": Shift+E, Shift+W and Shift+R are the
    // modal rotate, move and scale keys outside a text field.
    for (key, text) in [
        (egui::Key::E, "E"),
        (egui::Key::W, "W"),
        (egui::Key::R, "R"),
    ] {
        shift_letter(&mut h, key, text);
        h.idle();
        assert!(
            h.ui.view_tools.modal.is_none(),
            "typing {text} started a modal transform"
        );
    }
    let typed = h.ui.renaming.as_ref().map(|(_, t)| t.clone());
    // The old name starts selected (typing replaces it, as in every
    // editor's rename).
    assert_eq!(typed.as_deref(), Some("EWR"), "the letters were typed");
    assert!(!h.core.is_editing());
    // Outside the field the same chord still rotates.
    h.key(egui::Key::Escape, Modifiers::NONE);
    let view = h.ui.viewport_rect.center();
    h.click(view);
    h.ui.actions.clear();
    h.core.selection.set(Some(id));
    h.idle();
    h.key(egui::Key::E, Modifiers::SHIFT);
    assert!(
        h.ui.view_tools.modal.is_some(),
        "Shift+E rotates in the view"
    );
    h.key(egui::Key::Escape, Modifiers::NONE);
}

#[test]
fn the_scene_context_menu_keeps_its_labels_on_one_line() {
    let mut h = laptop();
    let id = h.core.create_entity("Crate", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    let spot = h.ui.viewport_rect.center() + egui::vec2(-200.0, 120.0);
    h.hover(spot);
    h.click_with(spot, PointerButton::Secondary);
    h.idle();
    // Keep the selection (the harness has no GPU picker to run).
    h.ui.actions.clear();
    h.core.selection.set(Some(id));
    h.idle();
    let paste = h
        .find_containing("Paste as child")
        .expect("the context menu lists Paste as child");
    let line = h.find_containing("Frame").expect("Frame item");
    assert!(
        paste.height() <= line.height() + 1.0,
        "Paste as Child wraps: {paste:?} vs {line:?}"
    );
}
