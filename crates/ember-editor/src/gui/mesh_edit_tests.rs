//! Whole-editor tests of mesh edit mode on a laptop screen (1366×768):
//! entering it with Ctrl+E (converting a blockout piece), picking faces
//! with clicks, switching element modes with 1 / 2 / 3, the toolbar's
//! operations, gizmo drags of the selection, Shift+drag extrusion, Delete
//! and Esc, driven through [`super::harness::Harness`].

use egui::{Key, Modifiers, PointerButton, Pos2, Vec2};
use ember_runtime::core::glam::{Vec2 as GVec2, Vec3};
use ember_runtime::render::world_to_screen;

use super::harness::Harness;
use super::mesh_edit_ui;
use crate::core::mesh_edit::ElementMode;
use crate::gizmo::Axis;

const LAPTOP: Vec2 = Vec2::new(1366.0, 768.0);

/// Screen position of the world point `p`.
fn screen(h: &Harness, p: Vec3) -> Pos2 {
    let rect = h.ui.viewport_rect;
    let size = GVec2::new(rect.width(), rect.height());
    let s = world_to_screen(&h.core.editor_camera.desc(), p, size).unwrap();
    Pos2::new(rect.min.x + s.x, rect.min.y + s.y)
}

/// A 4×4×0.5 platform in view, edited as a mesh (Ctrl+E over the view).
fn editing_platform() -> (Harness, ember_runtime::core::EntityId) {
    let mut h = Harness::with_screen(LAPTOP);
    super::commands::create_preset(&mut h.core, &mut h.ui, "Platform", None);
    let id = h.core.selection.primary().unwrap();
    h.core.editor_camera.frame(
        h.core.world.global_transform(id).translation() + Vec3::Y * 0.25,
        3.0,
    );
    h.idle();
    h.hover(h.ui.viewport_rect.center());
    h.key(Key::E, Modifiers::COMMAND);
    h.idle();
    assert_eq!(
        mesh_edit_ui::editing(&h.ui),
        Some(id),
        "Ctrl+E edits the mesh"
    );
    (h, id)
}

fn top_center(h: &Harness, id: ember_runtime::core::EntityId) -> Vec3 {
    h.core.world.global_transform(id).translation() + Vec3::Y * 0.5
}

#[test]
fn ctrl_e_converts_a_platform_and_clicks_pick_faces() {
    let (mut h, id) = editing_platform();
    // Converted in one undo step, keeping its look (a closed box).
    let mesh = h.core.editable_mesh(id).expect("editable now");
    assert_eq!(mesh.faces.len(), 6);
    assert!(
        h.find_containing("Done").is_some(),
        "the mesh toolbar shows"
    );
    // Click the top face.
    let top = top_center(&h, id);
    h.click(screen(&h, top));
    let s = h.ui.mesh.session.as_ref().unwrap();
    assert_eq!(s.selection.faces.len(), 1);
    let f = s.selection.faces[0] as usize;
    assert!(mesh.face_normal(f).y > 0.9, "the top face");
    // 2: edges of that face; 3: back to the face.
    h.key(Key::Num2, Modifiers::NONE);
    let s = h.ui.mesh.session.as_ref().unwrap();
    assert_eq!(s.mode, ElementMode::Edge);
    assert_eq!(s.selection.edges.len(), 4);
    h.key(Key::Num3, Modifiers::NONE);
    let s = h.ui.mesh.session.as_ref().unwrap();
    assert_eq!(s.mode, ElementMode::Face);
    assert_eq!(s.selection.faces, vec![f as u32]);
    // A click on empty sky clears it.
    let sky = h.ui.viewport_rect.left_top() + egui::vec2(300.0, 20.0);
    h.click(sky);
    assert!(h.ui.mesh.session.as_ref().unwrap().selection.is_empty());
    // Esc leaves edit mode; the object stays selected.
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(mesh_edit_ui::editing(&h.ui), None);
    assert_eq!(h.core.selection.primary(), Some(id));
}

#[test]
fn toolbar_extrude_and_delete_are_one_undo_step_each() {
    let (mut h, id) = editing_platform();
    let top = top_center(&h, id);
    h.click(screen(&h, top));
    let undo_before = h.core.history.undo_len();
    let button = h.find("Extrude").expect("toolbar Extrude");
    h.click(button.center());
    let mesh = h.core.editable_mesh(id).unwrap();
    assert_eq!(mesh.faces.len(), 10, "four sides around the pulled face");
    assert_eq!(h.core.history.undo_len(), undo_before + 1);
    let (_, hi) = mesh.bounds().unwrap();
    assert!((hi.y - 1.0).abs() < 1e-4, "pulled 0.5 m up: {hi}");
    // Delete removes the selected face.
    h.hover(h.ui.viewport_rect.center());
    h.key(Key::Delete, Modifiers::NONE);
    assert_eq!(h.core.editable_mesh(id).unwrap().faces.len(), 9);
    assert!(
        h.core.world.contains(id),
        "Delete removed faces, not the object"
    );
    h.key(Key::Z, Modifiers::COMMAND);
    assert_eq!(h.core.editable_mesh(id).unwrap().faces.len(), 10);
}

#[test]
fn the_gizmo_moves_the_selection_and_shift_drag_extrudes() {
    let (mut h, id) = editing_platform();
    let top = top_center(&h, id);
    h.click(screen(&h, top));
    h.idle();
    // The Y arrow of the move gizmo over the face.
    let rect = h.ui.viewport_rect;
    let size = GVec2::new(rect.width(), rect.height());
    let cam = h.core.editor_camera.desc();
    let g = mesh_edit_ui::gizmo(&h.core, &h.ui, &cam, size).expect("gizmo over the face");
    let handle = g
        .handles(&cam, size)
        .into_iter()
        .find(|hd| hd.axis == Axis::Y)
        .unwrap();
    let tip = handle.points[handle.points.len() / 2];
    let from = Pos2::new(rect.min.x + tip.x, rect.min.y + tip.y);
    h.hover(from);
    assert_eq!(
        h.ui.mesh.session.as_ref().unwrap().hover_axis,
        Some(Axis::Y)
    );
    let up = screen(&h, top + Vec3::Y) - screen(&h, top);
    let undo_before = h.core.history.undo_len();
    h.drag(from, from + up, 6);
    h.idle();
    let mesh = h.core.editable_mesh(id).unwrap();
    assert_eq!(mesh.faces.len(), 6, "a move adds nothing");
    let (_, hi) = mesh.bounds().unwrap();
    assert!(hi.y > 0.8, "the top went up: {hi}");
    assert_eq!(h.core.history.undo_len(), undo_before + 1);
    assert!(!h.core.is_editing());
    // Shift+drag pulls new faces out of it.
    let g = mesh_edit_ui::gizmo(&h.core, &h.ui, &cam, size).unwrap();
    let handle = g
        .handles(&cam, size)
        .into_iter()
        .find(|hd| hd.axis == Axis::Y)
        .unwrap();
    let tip = handle.points[handle.points.len() / 2];
    let from = Pos2::new(rect.min.x + tip.x, rect.min.y + tip.y);
    h.hover(from);
    h.frame(vec![egui::Event::ModifiersChanged(Modifiers::SHIFT)]);
    h.press_at(from, PointerButton::Primary);
    for i in 1..=6 {
        let p = from + up * (i as f32 / 6.0);
        h.frame(vec![egui::Event::PointerMoved(p)]);
    }
    h.release_at(from + up, PointerButton::Primary);
    h.frame(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
    let mesh = h.core.editable_mesh(id).unwrap();
    assert_eq!(mesh.faces.len(), 10, "Shift+drag extruded the face");
    assert_eq!(h.core.history.undo_len(), undo_before + 2);
}

// ------------------------------------------------------------ draw tool

use super::draw_tool::{DrawShape, Phase};

fn drawing(shape_key: bool) -> Harness {
    let mut h = Harness::with_screen(LAPTOP);
    h.core.editor_camera.frame(Vec3::ZERO, 5.0);
    h.idle();
    h.hover(h.ui.viewport_rect.center());
    if shape_key {
        h.key(Key::D, Modifiers::SHIFT);
        assert_eq!(h.ui.draw.shape, Some(DrawShape::Box), "Shift+D draws boxes");
    }
    h
}

#[test]
fn a_drawn_box_is_its_footprint_and_pulled_height_in_one_undo_step() {
    let mut h = drawing(true);
    let entities = h.core.world.len();
    let undo = h.core.history.undo_len();
    let a = screen(&h, Vec3::new(-1.0, 0.0, -1.0));
    let b = screen(&h, Vec3::new(1.0, 0.0, 1.0));
    h.drag(a, b, 8);
    assert!(
        matches!(h.ui.draw.phase, Phase::Height { .. }),
        "{:?}",
        h.ui.draw.phase
    );
    let top = screen(&h, Vec3::new(1.0, 2.0, 1.0));
    h.hover(top);
    h.click(top);
    assert_eq!(h.core.world.len(), entities + 1);
    assert_eq!(h.core.history.undo_len(), undo + 1);
    let id = h.core.selection.primary().unwrap();
    let mesh = h.core.editable_mesh(id).expect("a box is an editable mesh");
    let (lo, hi) = mesh.bounds().unwrap();
    let size = hi - lo;
    assert!((size - Vec3::splat(2.0)).length() < 1e-3, "{size}");
    let p = h.core.world.global_transform(id).translation();
    assert!(
        p.x.abs() < 1e-3 && p.z.abs() < 1e-3 && p.y.abs() < 1e-3,
        "{p}"
    );
    // The tool stays on for the next one.
    assert_eq!(h.ui.draw.shape, Some(DrawShape::Box));
    assert_eq!(h.ui.draw.phase, Phase::Idle);
}

#[test]
fn typed_sizes_and_tab_make_an_exact_platform() {
    let mut h = drawing(false);
    super::draw_tool::toggle(&mut h.core, &mut h.ui, DrawShape::Platform);
    let a = screen(&h, Vec3::new(0.0, 0.0, 0.0));
    let b = screen(&h, Vec3::new(1.0, 0.0, 1.0));
    h.drag(a, b, 6);
    h.type_text("3");
    h.key(Key::Tab, Modifiers::NONE);
    h.type_text("4");
    h.key(Key::Tab, Modifiers::NONE);
    h.type_text("0.75");
    h.key(Key::Enter, Modifiers::NONE);
    let id = h.core.selection.primary().unwrap();
    let piece = *h
        .core
        .world
        .get::<ember_runtime::core::Blockout>(id)
        .expect("a platform piece");
    assert_eq!(
        piece.shape,
        ember_runtime::core::BlockoutShape::Platform {
            width: 3.0,
            depth: 4.0,
            height: 0.75
        }
    );
}

#[test]
fn a_diagonal_drag_draws_a_diagonal_wall() {
    let mut h = drawing(false);
    super::draw_tool::toggle(&mut h.core, &mut h.ui, DrawShape::Wall);
    // Snapped to the 1 m grid: (-1, -1) to (2, 3), a 5 m line.
    let a = screen(&h, Vec3::new(-1.0, 0.0, -1.0));
    let b = screen(&h, Vec3::new(2.0, 0.0, 3.0));
    h.drag(a, b, 8);
    h.key(Key::Enter, Modifiers::NONE);
    let id = h.core.selection.primary().expect("a wall was drawn");
    let piece = *h
        .core
        .world
        .get::<ember_runtime::core::Blockout>(id)
        .expect("a wall piece");
    let ember_runtime::core::BlockoutShape::Wall {
        length, thickness, ..
    } = piece.shape
    else {
        panic!("{:?}", piece.shape);
    };
    assert!((length - 5.0).abs() < 1e-3, "{length}");
    assert!((thickness - super::draw_tool::LINE_WALL_THICKNESS).abs() < 1e-4);
    // Its length runs along the drag, not along X or Z.
    let along = h.core.world.global_transform(id).to_transform().rotation * Vec3::X;
    let dir = Vec3::new(3.0, 0.0, 4.0) / 5.0;
    assert!(along.normalize().dot(dir).abs() > 0.999, "{along}");
}

fn wall_at(h: &Harness, id: ember_runtime::core::EntityId) -> (f32, f32, f32) {
    let piece = *h
        .core
        .world
        .get::<ember_runtime::core::Blockout>(id)
        .expect("a wall piece");
    let ember_runtime::core::BlockoutShape::Wall {
        length,
        thickness,
        height,
        ..
    } = piece.shape
    else {
        panic!("{:?}", piece.shape);
    };
    (length, thickness, height)
}

/// A wall's typed thickness and height are kept for the next wall (the
/// drag still decides its length), and come back after the tool was off;
/// a box keeps only its height.
#[test]
fn the_next_wall_keeps_the_typed_thickness_and_height() {
    let mut h = drawing(false);
    super::draw_tool::toggle(&mut h.core, &mut h.ui, DrawShape::Wall);
    let a = screen(&h, Vec3::new(-2.0, 0.0, -2.0));
    let b = screen(&h, Vec3::new(2.0, 0.0, -2.0));
    h.drag(a, b, 6);
    h.type_text("0.3");
    h.key(Key::Tab, Modifiers::NONE);
    h.key(Key::Tab, Modifiers::NONE);
    h.type_text("2.8");
    h.key(Key::Enter, Modifiers::NONE);
    let first = h.core.selection.primary().expect("a wall");
    let (l, t, ht) = wall_at(&h, first);
    assert!((l - 4.0).abs() < 1e-3 && (t - 0.3).abs() < 1e-4 && (ht - 2.8).abs() < 1e-4);
    // Off and on again: the fields come back filled.
    super::draw_tool::stop(&mut h.ui);
    super::draw_tool::toggle(&mut h.core, &mut h.ui, DrawShape::Wall);
    assert_eq!(
        h.ui.draw.fields,
        ["0.3".to_string(), String::new(), "2.8".to_string()]
    );
    h.idle();
    assert!(h.find_containing("Sizes kept from the last wall").is_some());
    let a = screen(&h, Vec3::new(-2.0, 0.0, 1.0));
    let b = screen(&h, Vec3::new(4.0, 0.0, 1.0));
    h.drag(a, b, 6);
    h.key(Key::Enter, Modifiers::NONE);
    let second = h.core.selection.primary().expect("a second wall");
    assert_ne!(first, second);
    let (l, t, ht) = wall_at(&h, second);
    assert!((l - 6.0).abs() < 1e-3, "the drag decides the length: {l}");
    assert!(
        (t - 0.3).abs() < 1e-4 && (ht - 2.8).abs() < 1e-4,
        "{t} {ht}"
    );
    // A box keeps its height only: its footprint is the drag.
    let mut tool = super::draw_tool::DrawTool::default();
    tool.remember(DrawShape::Box, [Some(2.0), Some(3.0), Some(1.5)], 1.5);
    assert_eq!(
        tool.remembered_fields(DrawShape::Box),
        [String::new(), String::new(), "1.5".to_string()]
    );
    assert_eq!(tool.enter_height(DrawShape::Box), 1.5);
    assert_eq!(tool.enter_height(DrawShape::Platform), 0.5);
}

#[test]
fn escape_cancels_the_drawing_then_turns_the_tool_off() {
    let mut h = drawing(true);
    let entities = h.core.world.len();
    let a = screen(&h, Vec3::new(-1.0, 0.0, -1.0));
    let b = screen(&h, Vec3::new(1.0, 0.0, 1.0));
    h.drag(a, b, 6);
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.ui.draw.phase, Phase::Idle);
    assert_eq!(h.ui.draw.shape, Some(DrawShape::Box));
    h.hover(h.ui.viewport_rect.center());
    h.key(Key::Escape, Modifiers::NONE);
    assert_eq!(h.ui.draw.shape, None);
    assert_eq!(h.core.world.len(), entities);
}

// ------------------------------------------------------- blockout ledges

#[test]
fn a_ramps_height_handle_stops_at_the_ledge_of_the_deck_it_meets() {
    use super::blockout_handles::{Handle, handle_local};
    use ember_runtime::core::{Blockout, BlockoutShape, Transform};
    let mut h = Harness::with_screen(LAPTOP);
    // Away from the default scene's cube.
    let base = Vec3::new(-40.0, 0.0, -40.0);
    let ramp = h
        .core
        .create_blockout(
            BlockoutShape::Ramp {
                height: 1.0,
                length: 4.0,
                width: 2.0,
            },
            None,
            Transform::from_translation(base),
        )
        .unwrap();
    let deck = h
        .core
        .create_blockout(
            BlockoutShape::Platform {
                width: 4.0,
                depth: 4.0,
                height: 1.37,
            },
            None,
            Transform::default(),
        )
        .unwrap();
    h.core.world.update_global_transforms();
    // The deck stands right where the ramp ends.
    let rb = h.core.subtree_bounds(&[ramp]).unwrap();
    let db = h.core.subtree_bounds(&[deck]).unwrap();
    let shift = Vec3::new(base.x - db.center().x, 0.0, rb.max.z - db.min.z);
    h.core
        .world
        .insert(deck, Transform::from_translation(shift))
        .unwrap();
    h.core.world.update_global_transforms();
    h.core.selection.set(Some(ramp));
    let top = |h: &Harness| {
        let piece = *h.core.world.get::<Blockout>(ramp).unwrap();
        let m = h.core.world.global_transform(ramp).0;
        m.transform_point3(handle_local(&piece, Handle::Height))
    };
    let height = |h: &Harness| match h.core.world.get::<Blockout>(ramp).unwrap().shape {
        BlockoutShape::Ramp { height, .. } => height,
        other => panic!("{other:?}"),
    };
    let start = top(&h);
    h.core.editor_camera.frame(start, 6.0);
    h.ui.prefs.snap_translate = 0.5;
    h.idle();
    // Pull the top up to 1.42 m: the grid would round to 1.5, the deck's
    // top at 1.37 catches it, and the view says so while dragging.
    let (a, b) = (screen(&h, start), screen(&h, start + Vec3::Y * 0.42));
    h.hover(a);
    h.press_at(a, PointerButton::Primary);
    for i in 1..=8 {
        h.hover(a + (b - a) * (i as f32 / 8.0));
    }
    assert!(
        h.find_containing("height meets the top of").is_some(),
        "{:?}",
        h.texts_containing("meets")
    );
    h.release_at(b, PointerButton::Primary);
    h.idle();
    assert!((height(&h) - 1.37).abs() < 1e-3, "{}", height(&h));
    // With snapping to objects off, the same drag follows the grid.
    h.core.undo().unwrap();
    assert!((height(&h) - 1.0).abs() < 1e-3);
    h.ui.prefs.snap_to_objects = false;
    h.drag(a, b, 8);
    assert!((height(&h) - 1.5).abs() < 1e-3, "{}", height(&h));
}

#[test]
fn moving_says_how_to_vertex_snap_until_it_was_used() {
    let mut h = Harness::with_screen(LAPTOP);
    h.core.editor_camera.frame(Vec3::ZERO, 5.0);
    let cube = h.core.world.find_by_name("Cube").expect("the default cube");
    h.core.selection.set(Some(cube));
    h.idle();
    let hint = super::viewport::move_drag_hint();
    let x = screen(&h, Vec3::new(1.0, 0.0, 0.0));
    let o = screen(&h, Vec3::ZERO);
    // The exact-size field of an earlier resize makes way for the hint.
    h.ui.view_tools.last_resize = Some(super::brush_tools::LastResize {
        id: cube,
        side: super::brush_tools::ResizeSide::Face(0),
        text: "1.000".into(),
    });
    // Drag the gizmo's X arrow a little.
    let grab = o + (x - o) * 0.8;
    h.hover(grab);
    h.press_at(grab, PointerButton::Primary);
    for i in 1..=4 {
        h.hover(grab + egui::vec2(6.0 * i as f32, 0.0));
    }
    assert!(h.ui.drag.is_some(), "the gizmo arrow was grabbed");
    let shown = h.find(&hint).expect("the hint shows while moving");
    for (text, r) in h.texts() {
        assert!(
            text == &hint || !r.intersects(shown) || !h.ui.viewport_rect.contains(r.center()),
            "{text:?} covers the hint"
        );
    }
    h.release_at(grab + egui::vec2(24.0, 0.0), PointerButton::Primary);
    h.idle();
    assert!(h.find(&hint).is_none(), "the hint is gone after the drag");
    // Once V or S was used, moves no longer show it.
    h.ui.view_tools.surface_hint_shown = true;
    h.hover(grab);
    h.press_at(grab, PointerButton::Primary);
    for i in 1..=4 {
        h.hover(grab + egui::vec2(6.0 * i as f32, 0.0));
    }
    assert!(h.find(&hint).is_none());
    h.release_at(grab + egui::vec2(24.0, 0.0), PointerButton::Primary);
}
