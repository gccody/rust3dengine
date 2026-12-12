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
    assert!(hierarchy.width() >= 180.0, "{hierarchy:?}");
    assert!(inspector.width() >= 295.0, "{inspector:?}");
    // The scene view keeps most of the centre: about 870 points.
    assert!(view.width() >= 850.0, "{view:?}");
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
    // A laptop's View button is the eye alone (the toolbars fit side by side).
    let bar = egui::Rect::from_min_max(
        h.ui.viewport_rect.min - egui::vec2(0.0, 40.0),
        egui::pos2(h.ui.viewport_rect.max.x, h.ui.viewport_rect.min.y + 40.0),
    );
    let view = h.find_in(super::icons::EYE, bar).expect("View menu");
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
    h.run_picks();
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

/// Kenji right-clicks one block while another is selected: the selection
/// stays, the menu keeps its order (Create here, Play from here, Select …)
/// and offers to select the block under the cursor.
#[test]
fn a_scene_right_click_keeps_the_selection_and_offers_what_is_under_it() {
    use ember_runtime::core::{Material, MeshRenderer, Primitive, Transform};
    let mut h = laptop();
    let cube = |h: &mut Harness, name: &str, at: Vec3| {
        let id = h
            .core
            .create_entity(name, None, Some(Transform::from_translation(at)))
            .unwrap();
        h.core
            .edit("mesh", |w, _| {
                w.insert(
                    id,
                    MeshRenderer::primitive(Primitive::Cube, Material::default()),
                )
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
            })
            .unwrap();
        id
    };
    let kept = cube(&mut h, "Kept Block", Vec3::new(30.0, 0.5, 30.0));
    let at = Vec3::new(-40.0, 0.5, -40.0);
    let block = cube(&mut h, "Clicked Block", at);
    h.core.selection.set(Some(kept));
    h.core.editor_camera.frame(at, 2.0);
    h.idle();
    h.idle();
    let rect = h.ui.viewport_rect;
    let cam = h.core.editor_camera.desc();
    let size = GVec2::new(rect.width(), rect.height());
    let c = world_to_screen(&cam, at, size).unwrap();
    let spot = Pos2::new(rect.min.x + c.x, rect.min.y + c.y);
    h.hover(spot);
    h.click_with(spot, PointerButton::Secondary);
    h.run_picks();
    h.idle();
    assert_eq!(h.core.selection.ids(), &[kept], "the selection stays");
    let create = h.find_containing("Create here").expect("Create here");
    let play = h.find_containing("Play from here").expect("Play from here");
    let select = h
        .find_containing("Select Clicked Block")
        .expect("the menu offers the block under the cursor");
    assert!(create.min.y < play.min.y && play.min.y < select.min.y);
    // The object entries act on the selection.
    assert!(h.find_containing("Frame").is_some());
    h.click(select.center());
    h.idle();
    assert_eq!(h.core.selection.ids(), &[block]);
    // Right-clicked again, the menu says so.
    h.hover(spot);
    h.click_with(spot, PointerButton::Secondary);
    h.run_picks();
    h.idle();
    assert!(h.find_containing("Clicked Block is selected").is_some());
    // Esc closes the menu and only that.
    h.key(egui::Key::Escape, Modifiers::NONE);
    h.idle();
    assert!(!egui::Popup::is_any_open(&h.ctx));
    assert_eq!(h.core.selection.ids(), &[block], "Esc kept the selection");

    // On empty ground the selection stays too, and the entries keep
    // their places.
    let ground = rect.center() + egui::vec2(-250.0, 150.0);
    h.hover(ground);
    h.click_with(ground, PointerButton::Secondary);
    h.run_picks();
    h.idle();
    assert_eq!(h.core.selection.ids(), &[block]);
    let select2 = h
        .find_containing("Select (nothing under the cursor)")
        .expect("the Select entry keeps its place");
    let play2 = h.find_containing("Play from here").unwrap();
    assert!((select2.min.y - play2.min.y - (select.min.y - play.min.y)).abs() < 1.0);
}

/// An Alt-held primary drag from `from` to `to` (Alt down first, like a hand).
fn alt_drag(h: &mut Harness, from: Pos2, to: Pos2) {
    mod_drag(h, from, to, Modifiers::ALT);
}

/// A primary drag with `alt` (modifiers) held from before the press.
fn mod_drag(h: &mut Harness, from: Pos2, to: Pos2, alt: Modifiers) {
    h.frame(vec![
        Event::ModifiersChanged(alt),
        Event::PointerMoved(from),
    ]);
    h.frame(vec![Event::PointerButton {
        pos: from,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: alt,
    }]);
    for i in 1..=6 {
        let p = from + (to - from) * (i as f32 / 6.0);
        h.frame(vec![Event::PointerMoved(p)]);
    }
    h.frame(vec![Event::PointerButton {
        pos: to,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: alt,
    }]);
    h.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
}

#[test]
fn alt_drag_on_a_gizmo_handle_duplicates_and_elsewhere_orbits() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Wall", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let count = h.core.world.len();
    let (p, dir) = x_arrow(&h, Vec3::ZERO, 70.0);
    let undo = h.core.history.undo_len();
    alt_drag(&mut h, p, p + dir * 80.0);
    // A copy, selected and moved along X; the original stays put.
    assert_eq!(
        h.core.world.len(),
        count + 1,
        "Alt+drag on the arrow duplicated"
    );
    let copy = h.core.selection.primary().unwrap();
    assert_ne!(copy, id);
    assert!(h.core.world.name(copy).starts_with("Wall"));
    assert!(h.core.world.global_transform(copy).translation().x > 0.1);
    assert_eq!(h.core.world.global_transform(id).translation().x, 0.0);
    assert!(h.core.history.undo_len() > undo);
    assert!(!h.core.is_editing());
    // Alt+drag on empty space orbits the camera and copies nothing.
    let count = h.core.world.len();
    let eye = h.core.editor_camera.eye();
    let rect = h.ui.viewport_rect;
    let empty = Pos2::new(rect.min.x + 30.0, rect.max.y - 60.0);
    alt_drag(&mut h, empty, empty + egui::vec2(120.0, 0.0));
    assert_eq!(h.core.world.len(), count);
    assert_ne!(h.core.editor_camera.eye(), eye, "the camera orbited");
}

#[test]
fn where_alt_drag_is_taken_ctrl_alt_drag_on_a_handle_duplicates() {
    use super::view_tools::OrbitModifier;
    let mut h = Harness::with_screen(LAPTOP);
    // The gesture Automatic picks when the window manager takes Alt+drag.
    h.ui.prefs.orbit_modifier = OrbitModifier::CtrlAlt;
    let id = h.core.create_entity("Wall", None, None).unwrap();
    h.core.selection.set(Some(id));
    h.idle();
    h.idle();
    let count = h.core.world.len();
    let (p, dir) = x_arrow(&h, Vec3::ZERO, 70.0);
    mod_drag(
        &mut h,
        p,
        p + dir * 80.0,
        Modifiers::ALT | Modifiers::COMMAND,
    );
    assert_eq!(h.core.world.len(), count + 1, "Ctrl+Alt+drag duplicated");
    let copy = h.core.selection.primary().unwrap();
    assert_ne!(copy, id);
    assert!(h.core.world.global_transform(copy).translation().x > 0.1);
    assert_eq!(h.core.world.global_transform(id).translation().x, 0.0);
    // Ctrl+Alt+drag off the handles orbits, as Alt+drag does elsewhere.
    let eye = h.core.editor_camera.eye();
    let rect = h.ui.viewport_rect;
    let empty = Pos2::new(rect.min.x + 30.0, rect.max.y - 60.0);
    let count = h.core.world.len();
    mod_drag(
        &mut h,
        empty,
        empty + egui::vec2(120.0, 0.0),
        Modifiers::ALT | Modifiers::COMMAND,
    );
    assert_eq!(h.core.world.len(), count);
    assert_ne!(h.core.editor_camera.eye(), eye, "the camera orbited");
}

/// Kenji hovered the arrow (it lit up), then held Ctrl+Alt and dragged:
/// the keys and the press reached the editor in the same frame, and the
/// camera orbited. The handle under the cursor before the keys went down
/// counts, on a plain object and on a blockout piece.
#[test]
fn ctrl_alt_pressed_with_the_button_on_a_hovered_handle_duplicates() {
    use super::view_tools::OrbitModifier;
    for blockout in [false, true] {
        let mut h = Harness::with_screen(LAPTOP);
        h.ui.prefs.orbit_modifier = OrbitModifier::CtrlAlt;
        let id = if blockout {
            place_wall(&mut h)
        } else {
            h.core.create_entity("Wall", None, None).unwrap()
        };
        h.core.selection.set(Some(id));
        h.idle();
        h.idle();
        let at = h.core.world.global_transform(id).translation();
        let count = h.core.world.len();
        let eye = h.core.editor_camera.eye();
        let (p, dir) = x_arrow(&h, at, 70.0);
        let chord = Modifiers::ALT | Modifiers::COMMAND;
        h.hover(p);
        h.idle();
        assert!(h.ui.hovered_axis.is_some(), "the arrow lights up");
        h.frame(vec![
            Event::ModifiersChanged(chord),
            Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: chord,
            },
        ]);
        let to = p + dir * 80.0;
        for i in 1..=6 {
            h.frame(vec![Event::PointerMoved(p + (to - p) * (i as f32 / 6.0))]);
        }
        h.frame(vec![Event::PointerButton {
            pos: to,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: chord,
        }]);
        h.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        assert!(
            h.core.world.len() > count,
            "Ctrl+Alt+drag duplicated (blockout: {blockout})"
        );
        assert_eq!(h.core.editor_camera.eye(), eye, "the camera stayed");
        let copy = h.core.selection.primary().unwrap();
        assert_ne!(copy, id);
        assert!(h.core.world.global_transform(copy).translation().x > at.x + 0.1);
    }
}

/// Places a wall from the Place strip at the view's centre (armed, one
/// click) and returns it.
fn place_wall(h: &mut Harness) -> ember_runtime::core::EntityId {
    super::place_palette::arm(
        &mut h.ui,
        Some(super::place_palette::PaletteItem::Preset("Wall")),
    );
    let centre = h.ui.viewport_rect.center();
    h.click(centre);
    h.idle();
    let id = h
        .core
        .selection
        .primary()
        .expect("the placed wall is selected");
    assert!(h.core.world.name(id).starts_with("Wall"));
    id
}

#[test]
fn f2_renames_a_piece_right_after_placing_it() {
    let mut h = laptop();
    let id = place_wall(&mut h);
    // One click, one piece (Unreal): the new piece is selected and the
    // palette disarmed, so the next click or key is about this piece.
    assert!(h.ui.view_tools.placing.is_none(), "placement ends");
    let status =
        h.ui.status
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
    assert!(status.contains("· F2 renames"), "{status}");
    assert!(status.contains("Shift+click places several"), "{status}");
    h.key(egui::Key::F2, Modifiers::NONE);
    h.idle();
    assert_eq!(
        h.ui.renaming.as_ref().map(|r| r.0),
        Some(id),
        "F2 renames at once"
    );
    h.type_text("North Wall");
    h.key(egui::Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.world.name(id), "North Wall");
}

#[test]
fn in_the_maximized_view_f2_renames_in_the_mini_inspector() {
    let mut h = laptop();
    let centre = h.ui.viewport_rect.center();
    h.hover(centre);
    h.key(egui::Key::Space, Modifiers::SHIFT);
    h.idle();
    assert!(h.ui.maximized.is_some());
    let id = place_wall(&mut h);
    h.key(egui::Key::F2, Modifiers::NONE);
    h.idle();
    h.idle();
    // The name field is the mini inspector's (top left), not a window.
    let field = h.find("Wall").expect("the name in the mini inspector");
    let view = h.ui.viewport_rect;
    assert!(
        field.min.x < view.min.x + super::mini_inspector::WIDTH + 20.0,
        "{field:?}"
    );
    assert!(field.min.y < view.min.y + 60.0, "{field:?}");
    let window_title = format!("{}  Rename", super::icons::PENCIL_SIMPLE);
    assert!(h.find(&window_title).is_none(), "no rename window");
    h.type_text("Gate");
    h.key(egui::Key::Enter, Modifiers::NONE);
    h.idle();
    assert_eq!(h.core.world.name(id), "Gate");
    assert!(h.ui.renaming.is_none());
}

#[test]
fn shift_click_keeps_placing_and_a_plain_click_places_the_last_one() {
    let mut h = laptop();
    super::place_palette::arm(
        &mut h.ui,
        Some(super::place_palette::PaletteItem::Preset("Wall")),
    );
    let roots = |h: &Harness| {
        let w = &h.core.world;
        w.entities()
            .into_iter()
            .filter(|e| w.parent(*e).is_none())
            .count()
    };
    let count = roots(&h);
    let rect = h.ui.viewport_rect;
    let at = rect.center();
    let shift_click = |h: &mut Harness, pos: Pos2| {
        let ev = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::SHIFT,
        };
        h.frame(vec![
            Event::ModifiersChanged(Modifiers::SHIFT),
            Event::PointerMoved(pos),
        ]);
        h.frame(vec![ev(true)]);
        h.frame(vec![ev(false)]);
        h.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    };
    shift_click(&mut h, at);
    assert_eq!(roots(&h), count + 1);
    assert!(
        h.ui.view_tools.placing.is_some(),
        "Shift keeps the piece armed"
    );
    h.click(at + egui::vec2(120.0, 0.0));
    h.idle();
    assert_eq!(roots(&h), count + 2);
    assert!(
        h.ui.view_tools.placing.is_none(),
        "a plain click places one"
    );
}

#[test]
fn the_chevron_collapses_the_bottom_panel_and_a_tab_opens_it() {
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    h.idle();
    let tall = h.panel(&Tab::Assets).height();
    assert!(tall > 100.0, "{tall}");
    let bar = super::dock_fit::tab_bar_rect(&h.ui.dock, &Tab::Assets).unwrap();
    let chevron = egui::pos2(bar.max.x - bar.height() / 2.0, bar.center().y);
    h.click(chevron);
    h.idle();
    h.idle();
    assert!(super::dock_fit::is_collapsed(&h.ui, &Tab::Assets));
    let bar = super::dock_fit::tab_bar_rect(&h.ui.dock, &Tab::Assets).unwrap();
    assert!(bar.max.y > 700.0, "the tab bar sits at the bottom: {bar:?}");
    let console = h
        .texts()
        .iter()
        .find(|(t, r)| t.contains("Console") && bar.intersects(*r))
        .map(|(_, r)| *r)
        .unwrap_or_else(|| {
            panic!(
                "the Console tab in {bar:?}: {:?}",
                h.texts_containing("Console")
            )
        });
    h.click(console.center());
    h.idle();
    h.idle();
    assert!(!super::dock_fit::is_collapsed(&h.ui, &Tab::Assets));
    assert!(h.panel(&Tab::Console).height() > 100.0);
}

#[test]
fn every_bottom_panel_survives_being_dragged_very_short() {
    for tab in [Tab::Assets, Tab::Library, Tab::Console] {
        for height in [33.0, 45.0, 60.0, 80.0] {
            let mut h = Harness::with_screen(LAPTOP);
            h.ui.focus_tab(tab.clone());
            h.idle();
            let (leaf, _) = h.ui.dock.find_main_surface_tab(&tab).unwrap();
            let parent = leaf.parent().unwrap();
            if let egui_dock::Node::Vertical(s) = &mut h.ui.dock.main_surface_mut()[parent] {
                let total = s.rect().height();
                s.fraction = 1.0 - height / total;
            }
            h.idle();
            h.idle();
            assert!(h.panel(&tab).height() < height + 1.0, "{tab:?} at {height}");
        }
    }
}

/// Drags the X arrow of the move gizmo on the selection at the origin by
/// `px` pixels with `modifiers` held.
fn drag_x_arrow(h: &mut Harness, px: f32, modifiers: Modifiers) {
    let (p, dir) = x_arrow(h, Vec3::ZERO, 70.0);
    h.hover(p);
    h.frame(vec![Event::PointerButton {
        pos: p,
        button: PointerButton::Primary,
        pressed: true,
        modifiers,
    }]);
    let mut at = p;
    for _ in 0..6 {
        at += dir * (px / 6.0);
        h.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(at),
        ]);
    }
    h.frame(vec![Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed: false,
        modifiers,
    }]);
    h.idle();
}

#[test]
fn moves_snap_by_default_ctrl_moves_freely_and_shift_copies_snap_too() {
    let on_step = |x: f32| ((x / 0.5) - (x / 0.5).round()).abs() < 1e-3;
    let wall = || {
        let mut h = Harness::with_screen(LAPTOP);
        let id = h.core.create_entity("Wall", None, None).unwrap();
        h.core.selection.set(Some(id));
        h.idle();
        h.idle();
        (h, id)
    };
    let (mut h, id) = wall();
    assert!(h.ui.prefs.snap, "snapping is on by default");
    drag_x_arrow(&mut h, 77.0, Modifiers::NONE);
    let x = h.core.world.global_transform(id).translation().x;
    assert!(x > 0.2 && on_step(x), "snapped to 0.5 m: {x}");

    // Shift+drag duplicates; the copy snaps as well.
    let (mut h, id) = wall();
    drag_x_arrow(&mut h, 77.0, Modifiers::SHIFT);
    let copy = h.core.selection.primary().unwrap();
    assert_ne!(copy, id, "the copy is selected");
    let cx = h.core.world.global_transform(copy).translation().x;
    assert!(cx > 0.2 && on_step(cx), "the copy snapped: {cx}");
    assert_eq!(h.core.world.global_transform(id).translation().x, 0.0);

    // Ctrl inverts snapping for one drag.
    let (mut h, id) = wall();
    drag_x_arrow(&mut h, 77.0, Modifiers::COMMAND);
    let free = h.core.world.global_transform(id).translation().x;
    assert!(free > 0.2 && !on_step(free), "moved freely: {free}");
}

#[test]
fn the_toolbar_shows_every_snap_increment_when_there_is_room() {
    let mut h = Harness::with_screen(Vec2::new(1600.0, 900.0));
    h.idle();
    h.idle();
    let bar = h.ui.viewport_rect;
    let top = egui::Rect::from_min_max(
        bar.min - egui::vec2(0.0, 40.0),
        egui::pos2(bar.max.x, bar.min.y + 4.0),
    );
    for t in ["0.50", "15.0", "0.10"] {
        assert!(
            h.find_in(t, top).is_some(),
            "{t} in {:?}",
            h.texts()
                .iter()
                .filter(|(_, r)| top.intersects(*r))
                .map(|(t, _)| t.clone())
                .collect::<Vec<_>>()
        );
    }
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    h.idle();
    assert!(
        h.find("15.0").is_none(),
        "the active tool's only on a laptop"
    );
    assert!(h.find("0.50").is_some());
}

#[test]
fn the_orientation_widget_orbits_pans_and_zooms_with_the_left_button_alone() {
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    h.idle();
    let rect = h.ui.viewport_rect;
    let radius = super::viewport::orientation_radius(rect);
    let center = egui::pos2(rect.max.x - radius - 22.0, rect.min.y + radius + 22.0);
    let ids = h.core.world.len();
    let selected = h.core.selection.ids().to_vec();

    // A drag on the disc (between the axes) orbits.
    let yaw = h.core.editor_camera.yaw;
    let from = center + egui::vec2(radius * 0.5, radius * 0.5);
    h.drag(from, from + egui::vec2(60.0, 0.0), 6);
    h.idle();
    assert!((h.core.editor_camera.yaw - yaw).abs() > 0.1, "orbited");

    let [pan, zoom] = super::viewport::nav_handle_centers(center, radius);
    let focus = h.core.editor_camera.focus;
    h.drag(pan, pan + egui::vec2(-80.0, 0.0), 6);
    h.idle();
    assert!(
        (h.core.editor_camera.focus - focus).length() > 0.1,
        "panned"
    );

    let distance = h.core.editor_camera.distance;
    h.drag(zoom, zoom + egui::vec2(0.0, -60.0), 6);
    h.idle();
    assert!(h.core.editor_camera.distance < distance, "zoomed in");

    // None of it selected, moved or created anything.
    assert_eq!(h.core.world.len(), ids);
    assert_eq!(h.core.selection.ids(), &selected[..]);
    assert!(h.ui.marquee.is_none());
}

#[test]
fn after_creating_from_another_panel_the_arrow_keys_walk_the_hierarchy() {
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    // The Inspector owns the keyboard (the last panel clicked).
    let inspector = h.panel(&Tab::Inspector);
    h.click(inspector.center());
    h.idle();
    assert_eq!(h.ui.focus.scope, Some(Tab::Inspector));
    let made = super::commands::create_preset_at(&mut h.core, &mut h.ui, "Cube", None, None)
        .expect("created");
    h.idle();
    assert_eq!(
        h.ui.focus.scope,
        Some(Tab::Hierarchy),
        "the keyboard follows"
    );
    // The new cube is the last root: Up selects the one above it.
    h.key(egui::Key::ArrowUp, Modifiers::NONE);
    h.idle();
    let now = h.core.selection.primary().unwrap();
    assert_ne!(now, made, "the arrow moved the selection");

    // From the scene view (placing pieces) the arrows work too.
    let view = h.ui.viewport_rect;
    h.click(egui::pos2(view.min.x + 40.0, view.max.y - 40.0));
    h.idle();
    assert_eq!(h.ui.focus.scope, Some(Tab::Scene));
    h.core.selection.set(Some(made));
    h.idle();
    h.key(egui::Key::ArrowUp, Modifiers::NONE);
    h.idle();
    assert_ne!(h.core.selection.primary(), Some(made));
}

#[test]
fn hierarchy_tooltips_wait_sit_beside_the_row_and_go_on_a_move() {
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let row = h.find_in("Main Camera", panel).expect("a row");
    let tip = |h: &Harness| h.find_containing("double-click to frame");
    h.hover(row.center());
    for _ in 0..10 {
        h.idle();
    }
    assert!(tip(&h).is_none(), "not at once");
    for _ in 0..40 {
        h.idle();
    }
    let at = tip(&h).expect("after a rest");
    assert!(
        at.min.x >= panel.max.x - 8.0,
        "beside the row: {at:?} vs {panel:?}"
    );
    assert!(
        (at.min.y - row.min.y).abs() < 24.0,
        "level with it: {at:?} vs {row:?}"
    );
    // A move hides it.
    h.hover(row.center() + egui::vec2(6.0, 0.0));
    assert!(tip(&h).is_none(), "gone on a move");
    // The lock button's own tooltip shows on the first hover, the row's
    // stays away from its buttons.
    let lock = egui::pos2(panel.max.x - 40.0, row.center().y);
    for _ in 0..3 {
        h.hover(lock);
    }
    for _ in 0..30 {
        h.idle();
    }
    assert!(
        tip(&h).is_none(),
        "the row's tooltip stays away from its buttons"
    );
    assert!(
        h.find_containing("stops picking it").is_some(),
        "the lock's tooltip: {:?}",
        h.texts_containing("ock")
    );
}

#[test]
fn a_clicked_folder_receives_new_objects_until_cleared() {
    let mut h = Harness::with_screen(LAPTOP);
    let folder = h.core.create_scene_folder("Area 1", None, &[]).unwrap();
    // A prefab to drop, as Starter Content and Assets drops do.
    let src = h.core.create_entity("Barrel", None, None).unwrap();
    h.core
        .create_prefab(src, "prefabs/barrel.prefab.ron")
        .unwrap();
    h.core.delete_entity(src).unwrap();
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let row = h.find_in("Area 1", panel).expect("folder row");
    h.click(row.center());
    h.idle();
    assert_eq!(h.core.active_folder(), Some(folder), "a click activates");
    assert!(
        h.find_containing(super::hierarchy::ACTIVE_FOLDER_TAG)
            .is_some(),
        "the row says so"
    );
    let bar = h.find_containing("Adding to").expect("the hierarchy bar");
    // Selecting something else keeps it: Create and drops go in.
    let cam = h.find_in("Main Camera", panel).expect("camera row");
    h.click(cam.center());
    h.idle();
    assert_eq!(h.core.active_folder(), Some(folder));
    let cube = super::commands::create_preset_at(&mut h.core, &mut h.ui, "Cube", None, None)
        .expect("created");
    assert_eq!(h.core.active_world().parent(cube), Some(folder));
    super::commands::drop_asset(
        &mut h.core,
        &mut h.ui,
        "prefabs/barrel.prefab.ron",
        Some((Vec3::new(3.0, 0.0, 1.0), Vec3::Y)),
        None,
    );
    let barrel = h.core.selection.primary().unwrap();
    assert_eq!(h.core.active_world().parent(barrel), Some(folder));
    let at = h
        .core
        .active_world()
        .live_global_transform(barrel)
        .translation();
    assert!(at.abs_diff_eq(Vec3::new(3.0, 0.0, 1.0), 1e-4), "{at}");
    // The Create menu says where things go.
    h.idle();
    let plus = h.find_in(super::icons::PLUS, panel).expect("the + button");
    h.click(plus.center());
    h.idle();
    assert!(
        h.find_containing("Into Area 1").is_some(),
        "the Create menu says where"
    );
    h.key(egui::Key::Escape, Modifiers::NONE);
    h.idle();
    // The bar's ✕ clears it.
    h.click(egui::pos2(panel.max.x - 16.0, bar.center().y));
    h.idle();
    assert_eq!(h.core.active_folder(), None, "cleared");
    assert!(h.find_containing("Adding to").is_none());
    let cube2 = super::commands::create_preset_at(&mut h.core, &mut h.ui, "Cube", None, None)
        .expect("created");
    assert_eq!(h.core.active_world().parent(cube2), None, "the root again");
    // Right-click › Set as Active Folder.
    let row = h.find_in("Area 1", panel).expect("folder row");
    h.click_with(row.center(), PointerButton::Secondary);
    h.idle();
    let item = h
        .find_containing("Set as Active Folder")
        .expect("menu item");
    h.click(item.center());
    h.idle();
    assert_eq!(h.core.active_folder(), Some(folder));
}

#[test]
fn documentation_opens_as_a_panel_beside_the_scene_and_can_float() {
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    assert!(h.ui.prefs.docs_docked, "docked by default");
    super::doc_viewer::open(&mut h.ui, "getting-started.md");
    h.idle();
    h.idle();
    assert!(h.ui.has_tab(&Tab::Docs), "a Documentation panel");
    let docs = h.panel(&Tab::Docs);
    let scene = h.panel(&Tab::Scene);
    assert!(
        docs.min.x >= scene.max.x - 1.0,
        "beside the scene: {docs:?} {scene:?}"
    );
    assert!(
        !docs.intersects(scene.shrink(2.0)),
        "the scene is not covered"
    );
    assert!(scene.width() > 300.0, "the scene keeps room: {scene:?}");
    assert!(
        docs.width() <= 500.0 && docs.width() < scene.width(),
        "a reading column, narrower than the scene: {docs:?} {scene:?}"
    );
    // Float: the panel closes and the window shows the same page.
    let float = h
        .find_in(&format!("{}  Float", super::icons::ARROW_SQUARE_OUT), docs)
        .expect("the Float button");
    h.click(float.center());
    h.idle();
    h.idle();
    assert!(!h.ui.prefs.docs_docked, "remembered");
    assert!(h.ui.prefs_dirty);
    assert!(!h.ui.has_tab(&Tab::Docs));
    assert_eq!(
        h.ui.doc_viewer.as_ref().map(|v| v.page.as_str()),
        Some("getting-started.md")
    );
    assert!(
        h.find_containing("Documentation").is_some(),
        "the window is drawn"
    );
    // Dock again from the window.
    let dock = h
        .find(&format!("{}  Dock", super::icons::SQUARES_FOUR))
        .expect("the Dock button");
    h.click(dock.center());
    h.idle();
    h.idle();
    assert!(h.ui.prefs.docs_docked);
    assert!(h.ui.has_tab(&Tab::Docs));
    // Closing the panel closes the page.
    h.ui.tab_close_requests.push(Tab::Docs);
    h.idle();
    h.idle();
    assert!(h.ui.doc_viewer.is_none());
}

#[test]
fn play_and_stop_keys_work_from_every_panel() {
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let shift_f5 = |h: &mut Harness| h.key(egui::Key::F5, Modifiers::SHIFT);
    for place in [
        "hierarchy",
        "inspector",
        "game",
        "game then hierarchy",
        "assets",
    ] {
        h.key(egui::Key::F5, Modifiers::NONE);
        h.idle();
        assert!(h.core.is_playing(), "{place}: F5 plays");
        h.idle();
        match place {
            "hierarchy" => {
                let row = h.find_in("Main Camera", panel).expect("a row");
                h.click(row.center());
            }
            "inspector" => {
                let row = h.find_in("Main Camera", panel).expect("a row");
                h.click(row.center());
                h.idle();
                let inspector = h.panel(&Tab::Inspector);
                h.click(inspector.center());
            }
            "game" => {
                let view = h.ui.viewport_rect;
                h.click(view.center());
                h.idle();
                assert!(h.ui.game_input, "the game has the keyboard");
            }
            "game then hierarchy" => {
                let view = h.ui.viewport_rect;
                h.click(view.center());
                h.idle();
                let row = h.find_in("Main Camera", panel).expect("a row");
                h.click(row.center());
            }
            _ => {
                let assets = h.panel(&Tab::Assets);
                h.click(assets.center());
            }
        }
        h.idle();
        shift_f5(&mut h);
        h.idle();
        assert!(!h.core.is_playing(), "{place}: the first Shift+F5 stops");
    }
}

/// A selected hierarchy folder has no gizmo and G does not move it (or
/// its contents): folders only organise the hierarchy, as in Unreal.
#[test]
fn a_selected_folder_shows_no_gizmo_and_does_not_move() {
    let mut h = Harness::with_screen(LAPTOP);
    let id = h.core.create_entity("Crate", None, None).unwrap();
    let folder = h.core.create_scene_folder("Props", None, &[id]).unwrap();
    h.core.selection.set(Some(folder));
    h.idle();
    h.idle();
    let (p, _) = x_arrow(&h, Vec3::ZERO, 70.0);
    h.hover(p);
    assert_eq!(h.ui.hovered_axis, None, "no gizmo on a folder");
    h.key(egui::Key::G, Modifiers::NONE);
    assert!(h.ui.view_tools.modal.is_none(), "G does not grab a folder");
    assert!(!h.core.is_editing());
    // With an object outside it selected too, the gizmo is the object's.
    let other = h.core.create_entity("Barrel", None, None).unwrap();
    h.core.selection.set_many([other, folder]);
    h.idle();
    h.hover(p);
    assert_eq!(h.ui.hovered_axis, Some(crate::gizmo::Axis::X));
}

fn tab_rect(h: &Harness, tab: &Tab) -> egui::Rect {
    h.ui.dock_tab_rects
        .iter()
        .find(|(t, _)| t == tab)
        .map(|(_, r)| *r)
        .unwrap_or_else(|| panic!("no tab button for {tab:?}"))
}

/// Kenji's crowded inspector column: icon tabs are one click from their
/// names in the tab list, show no ✕ to hit by mistake, and tabs keep their
/// width when the pointer reveals a close button.
#[test]
fn a_crowded_tab_bar_lists_its_tabs_by_name_and_hides_stray_close_buttons() {
    let mut h = laptop();
    let (leaf, _) = h.ui.dock.find_main_surface_tab(&Tab::Inspector).unwrap();
    for t in [Tab::History, Tab::Connections, Tab::Search, Tab::Profiler] {
        if !h.ui.has_tab(&t)
            && let egui_dock::Node::Leaf(l) = &mut h.ui.dock.main_surface_mut()[leaf]
        {
            l.tabs.push(t);
        }
    }
    for _ in 0..4 {
        h.idle();
    }
    assert!(
        h.ui.compact_tabs.contains(&Tab::History),
        "{:?}",
        h.ui.compact_tabs
    );
    // Icon-only tabs have no close button; the active one does.
    assert!(h.ui.tab_bars.with_close.contains(&Tab::Inspector));
    for t in &h.ui.compact_tabs {
        assert!(!h.ui.tab_bars.with_close.contains(t), "{t:?}");
    }

    // The list button at the end of the bar names every tab.
    let bar = super::dock_fit::tab_bar_rect(&h.ui.dock, &Tab::Inspector).unwrap();
    let list = h.find_in(super::icons::LIST, bar).expect("tab list button");
    h.click(list.center());
    h.idle();
    let item = h
        .find_containing("Undo History")
        .expect("the list names the History tab");
    h.click(item.center());
    h.idle();
    h.idle();
    let egui_dock::Node::Leaf(l) = &h.ui.dock.main_surface()[leaf] else {
        panic!("leaf");
    };
    assert_eq!(l.tabs[l.active.0], Tab::History);

    // A middle click closes an icon-only tab.
    let compact =
        h.ui.compact_tabs
            .iter()
            .find(|t| **t == Tab::Connections || **t == Tab::Profiler)
            .cloned()
            .expect("an icon tab");
    h.click_with(tab_rect(&h, &compact).center(), PointerButton::Middle);
    h.idle();
    assert!(!h.ui.has_tab(&compact), "{compact:?} still open");

    // An inactive full-title tab shows its ✕ only under the pointer, and
    // keeps its width either way.
    let (leaf, _) = h.ui.dock.find_main_surface_tab(&Tab::Console).unwrap();
    if let egui_dock::Node::Leaf(l) = &mut h.ui.dock.main_surface_mut()[leaf] {
        let other = l.tabs.iter().position(|t| *t != Tab::Console).unwrap();
        l.active = egui_dock::TabIndex(other);
    }
    h.hover(Pos2::new(LAPTOP.x / 2.0, LAPTOP.y / 2.0));
    h.idle();
    h.idle();
    assert!(!h.ui.compact_tabs.contains(&Tab::Console));
    assert!(!h.ui.tab_bars.with_close.contains(&Tab::Console));
    let before = tab_rect(&h, &Tab::Console);
    h.hover(before.center());
    h.idle();
    h.idle();
    assert!(h.ui.tab_bars.with_close.contains(&Tab::Console));
    let after = tab_rect(&h, &Tab::Console);
    assert!(
        (after.width() - before.width()).abs() < 0.5 && (after.min.x - before.min.x).abs() < 0.5,
        "{before:?} -> {after:?}"
    );
}

/// Priya on a laptop with the move tool active: the rotate and scale snap
/// steps are one click away in the snapping popover.
#[test]
fn rotate_and_scale_snap_steps_are_reachable_on_a_laptop() {
    let mut h = laptop();
    assert!(h.ui.viewport_rect.width() < super::viewport::SNAP_FIELDS_WIDTH);
    let view = h.ui.viewport_rect;
    let bar = egui::Rect::from_min_max(
        egui::pos2(view.min.x, view.min.y - 40.0),
        egui::pos2(view.max.x, view.min.y + 40.0),
    );
    let caret = h
        .texts()
        .iter()
        .filter(|(t, r)| t == super::icons::CARET_DOWN && bar.contains(r.center()))
        .map(|(_, r)| *r)
        .min_by(|a, b| a.min.x.total_cmp(&b.min.x))
        .expect("the snapping popover's caret in the toolbar");
    h.click(caret.center());
    h.idle();
    assert!(
        h.find("Rotate (°)").is_some(),
        "the popover lists the rotate step"
    );
    let preset = h.find("15°").expect("a rotate preset");
    h.click(preset.center());
    h.idle();
    assert_eq!(h.ui.prefs.snap_rotate, 15.0);
    let scale = h.find("0.25×").expect("a scale preset");
    h.click(scale.center());
    h.idle();
    assert_eq!(h.ui.prefs.snap_scale, 0.25);
    assert!(h.ui.prefs.snap);
}

/// The scene view's two toolbars (tools on the left, view options on the
/// right) never overlap on a laptop, whatever the active tool.
#[test]
fn the_scene_toolbars_fit_side_by_side_on_a_laptop() {
    let mut h = laptop();
    for mode in [
        crate::gizmo::GizmoMode::Translate,
        crate::gizmo::GizmoMode::Rotate,
        crate::gizmo::GizmoMode::Scale,
    ] {
        h.ui.gizmo_mode = mode;
        h.idle();
        h.idle();
        let rect = |id: &str| {
            h.ctx
                .memory(|m| m.area_rect(egui::Id::unique(id)))
                .unwrap_or_else(|| panic!("{id}"))
        };
        let tools = rect("viewport_tools");
        let view = rect("viewport_view");
        assert!(
            tools.max.x <= view.min.x,
            "{mode:?}: tools {tools:?} run under the view options {view:?}"
        );
    }
}

/// Kenji's long level: compact rows fit more objects, and Collapse All /
/// Collapse Others in the hierarchy's ⋮ menu fold the tree.
#[test]
fn the_hierarchy_folds_and_packs_its_rows() {
    let mut h = laptop();
    let mut parents = Vec::new();
    for i in 0..6 {
        let p = h
            .core
            .create_entity(&format!("Room {i}"), None, None)
            .unwrap();
        for j in 0..4 {
            h.core
                .create_entity(&format!("Prop {i}.{j}"), Some(p), None)
                .unwrap();
        }
        parents.push(p);
    }
    h.idle();
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let visible = |h: &Harness| {
        h.texts()
            .iter()
            .filter(|(t, r)| t.starts_with("Prop ") && panel.contains(r.center()))
            .count()
    };
    let open = visible(&h);
    assert!(open > 0);
    let row = |h: &Harness, name: &str| h.find_in(name, panel).map(|r| r.center().y);
    let pitch = row(&h, "Prop 0.1").unwrap() - row(&h, "Prop 0.0").unwrap();

    // The ⋮ menu: compact rows.
    let menu = h
        .find_in(super::icons::DOTS_THREE_VERTICAL, panel)
        .expect("the hierarchy's options menu");
    h.click(menu.center());
    h.idle();
    h.click(h.find("Compact rows").expect("compact toggle").center());
    h.idle();
    h.idle();
    assert!(h.ui.prefs.hierarchy_compact);
    let compact = row(&h, "Prop 0.1").unwrap() - row(&h, "Prop 0.0").unwrap();
    assert!(compact < pitch - 2.0, "{compact} vs {pitch}");
    h.key(egui::Key::Escape, Modifiers::NONE);

    // Collapse Others keeps the way to the selection open.
    let target = h
        .core
        .active_world()
        .children(parents[3])
        .first()
        .copied()
        .unwrap();
    h.core.selection.set(Some(target));
    let ctx = h.ctx.clone();
    super::commands::run(
        super::commands::Command::CollapseOthers,
        &ctx,
        &mut h.core,
        &mut h.ui,
    );
    h.idle();
    h.idle();
    assert!(h.find_in("Prop 3.0", panel).is_some());
    assert!(h.find_in("Prop 0.0", panel).is_none());
    // Collapse All closes it too.
    let menu = h.find_in(super::icons::DOTS_THREE_VERTICAL, panel).unwrap();
    h.click(menu.center());
    h.idle();
    h.click(h.find_containing("Collapse All").unwrap().center());
    h.idle();
    h.idle();
    assert_eq!(visible(&h), 0);
}

#[test]
fn the_scatter_brush_shows_what_it_paints_and_where() {
    use super::commands::Command;
    let mut h = laptop();
    // Two prefabs in the project.
    for name in ["Crate", "Barrel"] {
        let id = h.core.create_entity(name, None, None).unwrap();
        h.core
            .create_prefab(id, &format!("prefabs/{}.prefab.ron", name.to_lowercase()))
            .unwrap();
    }
    super::assets::refresh(&h.core, &mut h.ui, true);
    let ctx = h.ctx.clone();
    super::commands::run(Command::ScatterTool, &ctx, &mut h.core, &mut h.ui);
    // The panel sizes itself on its first frame.
    h.idle();
    h.idle();
    assert!(h.ui.view_tools.scatter.on);
    // One prefab starts ticked; the list names both and says how many.
    assert_eq!(h.ui.view_tools.scatter.settings.prefabs.len(), 1);
    assert!(
        h.find_containing("1 of 2 painted").is_some(),
        "{:?}",
        h.texts().iter().map(|t| &t.0).collect::<Vec<_>>()
    );
    let barrel = h.find_containing("barrel").expect("the barrel row");
    let crate_row = h.find_containing("crate").expect("the crate row");
    assert!(barrel.height() > 0.0 && crate_row.height() > 0.0);
    // The level-design filters are on, and named.
    let s = &h.ui.view_tools.scatter.settings;
    assert_eq!(
        s.surfaces,
        crate::core::scatter::ScatterSurfaces::StrokeStart
    );
    assert!(s.avoid_overlaps && s.max_slope <= 45.0);
    assert!(h.find("Where the stroke starts").is_some());
    assert!(h.find("Avoid overlapping objects").is_some());
    assert!(h.find_containing("Max slope").is_some());
    // Clicking a row ticks it; the count follows.
    let untick = if h.ui.view_tools.scatter.settings.prefabs[0].contains("barrel") {
        crate_row
    } else {
        barrel
    };
    h.click(untick.center());
    h.idle();
    assert_eq!(h.ui.view_tools.scatter.settings.prefabs.len(), 2);
    assert!(h.find_containing("2 of 2 painted").is_some());
    // The panel fits in the view, above the Place strip (a short view
    // scrolls the settings).
    let view = h.ui.viewport_rect;
    let filters = h.find("Avoid overlapping objects").unwrap();
    assert!(view.contains(filters.center()), "{filters:?} {view:?}");
    let floor = h.ui.view_tools.place_band.map_or(view.max.y, |b| b.min.y);
    for (text, r, clip) in h.texts_with_clip() {
        let shown = r.intersect(clip);
        if text.starts_with("Drag to paint") && shown.height() > 0.0 {
            assert!(
                shown.max.y <= floor + 1.0,
                "{text:?} {shown:?} runs under {floor}"
            );
        }
    }
}

/// At 1366×768 with the default layout the Place strip still names its
/// pieces under the icons, in one row (a level designer could not tell the
/// wall-with-door from the window by icon alone).
#[test]
fn the_place_strip_shows_names_on_a_laptop() {
    let mut h = laptop();
    h.ui.view_tools.palette_open = true;
    for _ in 0..4 {
        h.idle();
    }
    let fit = h.ui.view_tools.strip_fit;
    assert!(fit.labels, "{fit:?}");
    assert_eq!(fit.rows, 1, "{fit:?}");
    let band = h.ui.view_tools.place_band.expect("strip band");
    for name in [
        "Wall", "Door", "Window", "Platform", "Stairs", "Pillar", "Spot",
    ] {
        let r = h
            .find_in(name, band)
            .unwrap_or_else(|| panic!("{name} is labelled"));
        assert!(band.contains_rect(r), "{name} {r:?} in {band:?}");
    }
}

/// In a long hierarchy on a laptop: making a folder active (by command,
/// not by clicking its row) scrolls to it; objects created into it while
/// it is far below are scrolled to, fully in view; the row's "adding
/// here" mark never runs off a narrow panel.
#[test]
fn the_active_folder_and_new_objects_scroll_into_view() {
    let mut h = Harness::with_screen(LAPTOP);
    for i in 0..60 {
        h.core
            .create_entity(&format!("Filler {i}"), None, None)
            .unwrap();
    }
    let folder = h
        .core
        .create_scene_folder("Kenji Blockout Area", None, &[])
        .unwrap();
    h.core.selection.clear();
    h.idle();
    let panel = h.panel(&Tab::Hierarchy);
    let to_top = |h: &mut Harness| {
        h.hover(panel.center());
        h.frame(vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, 5000.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        }]);
        // The wheel scrolls smoothly: let it settle.
        for _ in 0..60 {
            h.idle();
        }
    };
    to_top(&mut h);
    assert!(
        h.find_in("Kenji Blockout Area", panel).is_none(),
        "far below"
    );
    super::commands::set_active_folder(&mut h.core, &mut h.ui, Some(folder));
    for _ in 0..3 {
        h.idle();
    }
    // The folder's row in the list (not its name in the "Adding to" bar).
    let list_row = |h: &Harness, name: &str| {
        let bar = h
            .find_containing("Adding to")
            .map_or(0.0, |b| b.max.y + 4.0);
        h.texts()
            .iter()
            .find(|(t, r)| t == name && panel.contains(r.center()) && r.min.y > bar)
            .map(|(_, r)| *r)
    };
    let row = list_row(&h, "Kenji Blockout Area").expect("the active folder is scrolled to");
    assert!(panel.contains_rect(row), "{row:?} in {panel:?}");
    // Scroll back to the top, then create into the folder.
    to_top(&mut h);
    assert!(list_row(&h, "Kenji Blockout Area").is_none());
    for n in 0..3 {
        let id = super::commands::create_preset_at(&mut h.core, &mut h.ui, "Cube", None, None)
            .expect("created");
        assert_eq!(h.core.active_world().parent(id), Some(folder));
        for _ in 0..3 {
            h.idle();
        }
        let name = h.core.active_world().name(id);
        let row =
            list_row(&h, &name).unwrap_or_else(|| panic!("new object {n} ({name}) is scrolled to"));
        assert!(
            panel.contains_rect(row.expand2(egui::vec2(0.0, 2.0))),
            "{row:?} fully in {panel:?}"
        );
    }
    // The mark fits the row: whole, or the compact icon.
    let folder_row = list_row(&h, "Kenji Blockout Area");
    if let Some(r) = folder_row {
        for (t, rect) in h.texts() {
            if t.contains("adding") && (rect.center().y - r.center().y).abs() < 6.0 {
                assert!(rect.max.x <= panel.max.x, "{t} {rect:?} in {panel:?}");
            }
        }
    }
}

/// Maya's lost Hierarchy: a panel closed from its tab comes back from the
/// View menu where it was (not wherever a related panel sits), and the
/// status bar says how; Reset Layout to Default sits in the View menu.
#[test]
fn view_show_puts_a_closed_panel_back_where_it_was() {
    use super::commands::Command;
    let mut h = Harness::with_screen(LAPTOP);
    h.idle();
    h.idle();
    // Move the Console into the Hierarchy's column, like a user would.
    h.ui.close_tab_now(&Tab::Console);
    let (hier_leaf, _) = h.ui.dock.find_main_surface_tab(&Tab::Hierarchy).unwrap();
    if let egui_dock::Node::Leaf(l) = &mut h.ui.dock.main_surface_mut()[hier_leaf] {
        l.tabs.push(Tab::Console);
    }
    h.idle();
    h.idle();
    let hierarchy = h.panel(&Tab::Hierarchy);
    for tab in [Tab::Console, Tab::Hierarchy] {
        // Its tab must be the bar's open one for a full title; a middle
        // click closes it either way.
        h.click_with(tab_rect(&h, &tab).center(), PointerButton::Middle);
        h.idle();
        assert!(!h.ui.has_tab(&tab), "{tab:?} closed");
    }
    let status =
        h.ui.status
            .as_ref()
            .map(|s| s.0.clone())
            .unwrap_or_default();
    assert!(
        status.contains("Closed Hierarchy") && status.contains("View menu"),
        "{status}"
    );
    let ctx = h.ctx.clone();
    for (cmd, tab) in [
        (Command::ShowHierarchy, Tab::Hierarchy),
        (Command::ShowConsole, Tab::Console),
    ] {
        super::commands::run(cmd, &ctx, &mut h.core, &mut h.ui);
        h.idle();
        h.idle();
        assert!(h.ui.has_tab(&tab));
    }
    let back = h.panel(&Tab::Hierarchy);
    assert!(
        (back.left() - hierarchy.left()).abs() < 2.0
            && (back.width() - hierarchy.width()).abs() < 4.0,
        "{back:?} vs {hierarchy:?}"
    );
    let (c_leaf, _) = h.ui.dock.find_main_surface_tab(&Tab::Console).unwrap();
    let (h_leaf, _) = h.ui.dock.find_main_surface_tab(&Tab::Hierarchy).unwrap();
    assert_eq!(
        c_leaf, h_leaf,
        "the Console is back in the Hierarchy's panel"
    );

    // The View menu offers the reset right under the panels.
    let view = h.find("View").expect("View menu");
    h.click(view.center());
    h.idle();
    assert!(h.find_containing("Reset Layout to Default").is_some());
}

/// Sam opened the tutorial beside four scripts and the Scene: the scene
/// kept most of its room, and the script tabs kept (the start of) their
/// names instead of four identical icons.
#[test]
fn documentation_beside_open_scripts_keeps_their_names() {
    let mut h = Harness::with_screen(Vec2::new(1600.0, 900.0));
    let names = [
        "coin_spin",
        "enemy_patrol",
        "game_rules",
        "jump_pad",
        "moving_platform",
        "checkpoint_flag",
        "kill_zone",
    ];
    for n in names {
        let path = format!("scripts/{n}.spk");
        h.core.write_script(&path, "// x\n", false).unwrap();
        super::script_editor::open(&mut h.core, &mut h.ui, &path);
        h.idle();
    }
    h.ui.focus_tab(Tab::Scene);
    h.idle();
    let before = h.panel(&Tab::Scene).width();
    super::doc_viewer::open(&mut h.ui, "getting-started.md");
    for _ in 0..4 {
        h.idle();
    }
    let scene = h.panel(&Tab::Scene);
    let docs = h.panel(&Tab::Docs);
    assert!(
        scene.width() > before * 0.55 && scene.width() > docs.width(),
        "the scene keeps most of its room: {before} -> {scene:?}, docs {docs:?}"
    );
    assert!(
        h.texts().iter().any(|(t, _)| t.contains('…')),
        "the crowded bar shortens names: {:?}",
        h.texts_containing("  ")
    );
    for n in names {
        let start: String = n.chars().take(super::dock_fit::MIN_NAME_CHARS).collect();
        assert!(
            h.texts()
                .iter()
                .any(|(t, r)| t.contains(&start) && r.max.y < scene.min.y + 40.0),
            "the {n} tab shows its name: {:?}",
            h.texts_containing("  ")
        );
    }
}
