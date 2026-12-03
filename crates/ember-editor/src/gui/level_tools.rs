//! Level-design tools of the viewport: vertex snapping (hold V while
//! dragging the move gizmo), surface snapping (the move gizmo's centre
//! handle follows the surface under the cursor), the typed snap step with
//! its `[` / `]` hotkeys, and array duplication.
//!
//! The geometry queries live in [`EditorCore`] and the decisions in
//! [`crate::snapping`]; this module only turns the cursor and the drag
//! state into a target transform for the dragged object, and remembers
//! what to draw. Everything except the drawing is plain functions over
//! [`EditorCore`] and [`UiState`], so it is unit tested without a window.

use egui::{Color32, Pos2, Rect, Stroke};
use ember_runtime::core::glam::{Affine3A, Quat, Vec2, Vec3};
use ember_runtime::core::{EntityId, Transform};
use ember_runtime::renderer::CameraDesc;

use super::state::{Dialog, UiState};
use crate::camera::world_to_screen;
use crate::core::EditorCore;
use crate::gizmo::{Axis, GizmoDrag, GizmoMode};
use crate::snapping::{
    self, MAX_ROTATE_STEP, MAX_SNAP_STEP, VERTEX_PICK_PIXELS, nearest_on_screen, surface_placement,
};

/// Screen radius used to pick the selection's own vertex (any distance:
/// the vertex nearest to the cursor is grabbed).
const GRAB_PIXELS: f32 = 1.0e5;

/// Snapping state of the current drag and the array-duplicate defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct LevelToolState {
    /// The selection vertex a vertex snap moves, in the primary's local
    /// space (set while V is held).
    vertex_local: Option<Vec3>,
    /// Vertices of the dragged objects relative to the primary's origin at
    /// drag start (surface placement rests the lowest one on the surface).
    drag_points: Vec<Vec3>,
    /// What the viewport draws: the grabbed vertex and, when found, the
    /// vertex it snaps to (world space).
    pub marker: Option<(Vec3, Option<Vec3>)>,
    /// Last copy count used by the array-duplicate dialog.
    pub array_count: usize,
    /// Last offset used by the array-duplicate dialog.
    pub array_offset: [f32; 3],
}

impl Default for LevelToolState {
    fn default() -> Self {
        Self {
            vertex_local: None,
            drag_points: Vec::new(),
            marker: None,
            array_count: 3,
            array_offset: [2.0, 0.0, 0.0],
        }
    }
}

/// The snap step of the active tool: (value, largest allowed, unit).
pub fn active_step(ui: &UiState) -> (f32, f32, &'static str) {
    match ui.gizmo_mode {
        GizmoMode::Translate | GizmoMode::Resize => (ui.prefs.snap_translate, MAX_SNAP_STEP, "m"),
        GizmoMode::Rotate => (ui.prefs.snap_rotate, MAX_ROTATE_STEP, "°"),
        GizmoMode::Scale => (ui.prefs.snap_scale, MAX_SNAP_STEP, "×"),
    }
}

/// Sets the snap step of the active tool (clamped); marks preferences
/// dirty when it changed.
pub fn set_active_step(ui: &mut UiState, value: f32) {
    let (old, max, _) = active_step(ui);
    let v = snapping::clamp_step(value, max);
    let slot = match ui.gizmo_mode {
        GizmoMode::Translate | GizmoMode::Resize => &mut ui.prefs.snap_translate,
        GizmoMode::Rotate => &mut ui.prefs.snap_rotate,
        GizmoMode::Scale => &mut ui.prefs.snap_scale,
    };
    *slot = v;
    if v != old {
        ui.prefs_dirty = true;
    }
}

/// Halves (`double = false`) or doubles the active tool's snap step and
/// reports the new value in the status bar.
pub fn step_snap(ui: &mut UiState, double: bool) {
    let (v, max, unit) = active_step(ui);
    let next = if double {
        snapping::double_step(v, max)
    } else {
        snapping::halve_step(v, max)
    };
    set_active_step(ui, next);
    ui.status(format!("Snap step {} {unit}", format_step(next)));
}

/// A snap step as typed by a person (no trailing zeros).
pub fn format_step(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".into() } else { s.into() }
}

/// Starts a gizmo drag of `ids` (the primary first): remembers the dragged
/// geometry for surface placement.
pub fn begin_drag(core: &mut EditorCore, ui: &mut UiState, ids: &[EntityId]) {
    ui.level.vertex_local = None;
    ui.level.marker = None;
    ui.level.drag_points.clear();
    let Some(&primary) = ids.first() else {
        return;
    };
    let origin = core
        .active_world()
        .compute_global_transform(primary)
        .translation();
    ui.level.drag_points = core
        .subtree_vertices(ids)
        .into_iter()
        .map(|p| p - origin)
        .collect();
}

/// Ends a drag (or V was released).
pub fn end_drag(ui: &mut UiState) {
    ui.level.vertex_local = None;
    ui.level.marker = None;
}

/// The local transform for a world placement under `parent_world`,
/// keeping `scale`.
pub fn local_from_world(parent_world: &Affine3A, pos: Vec3, rot: Quat, scale: Vec3) -> Transform {
    let parent = Transform::from_affine(parent_world);
    Transform {
        translation: parent_world.inverse().transform_point3(pos),
        rotation: (parent.rotation.inverse() * rot).normalize(),
        scale,
    }
}

/// The vertex of the dragged objects nearest to `cursor` on screen, in the
/// primary's current local space (its origin when nothing has geometry).
fn grab_vertex(
    core: &mut EditorCore,
    ids: &[EntityId],
    primary: EntityId,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
) -> Vec3 {
    let current = core.active_world().compute_global_transform(primary).0;
    let verts = core.subtree_vertices(ids);
    nearest_on_screen(verts, cam, viewport, cursor, GRAB_PIXELS)
        .map(|(p, _)| current.inverse().transform_point3(p))
        .unwrap_or(Vec3::ZERO)
}

/// The primary's new local transform when vertex or surface snapping
/// overrides a translate drag, or `None` to use the gizmo's own result.
///
/// * `vertex` (V held): the grabbed selection vertex lands on the scene
///   vertex under the cursor; without one the gizmo moves normally.
/// * surface snapping (preference) on the centre handle: the selection
///   rests on the surface under the cursor, optionally aligned to it.
#[allow(clippy::too_many_arguments)]
pub fn drag_override(
    core: &mut EditorCore,
    ui: &mut UiState,
    drags: &[(GizmoDrag, EntityId)],
    ray: (Vec3, Vec3),
    cursor: Vec2,
    cam: &CameraDesc,
    viewport: Vec2,
    vertex: bool,
) -> Option<Transform> {
    let (first, primary) = drags.first().map(|(d, id)| (*d, *id))?;
    if first.gizmo.mode != GizmoMode::Translate {
        return None;
    }
    let ids: Vec<EntityId> = drags.iter().map(|(_, id)| *id).collect();
    let start = Transform::from_affine(&first.start_world);
    if !vertex {
        ui.level.vertex_local = None;
        ui.level.marker = None;
    }
    if vertex {
        let local = match ui.level.vertex_local {
            Some(v) => v,
            None => {
                let v = grab_vertex(core, &ids, primary, cam, viewport, cursor);
                ui.level.vertex_local = Some(v);
                v
            }
        };
        let source_start = first.start_world.transform_point3(local);
        let current = core.active_world().compute_global_transform(primary).0;
        let target = core.vertex_under_cursor(cam, viewport, cursor, &ids, VERTEX_PICK_PIXELS);
        ui.level.marker = Some((current.transform_point3(local), target));
        let target = target?;
        let pos = start.translation + (target - source_start);
        return Some(local_from_world(
            &first.parent_world,
            pos,
            start.rotation,
            first.start_local.scale,
        ));
    }
    if ui.prefs.surface_snap && first.axis == Axis::Center {
        let hit = core.raycast_surface(ray.0, ray.1, &ids, true)?;
        let (pos, rot) = surface_placement(
            hit.point,
            hit.normal,
            start.rotation,
            ui.prefs.surface_align,
            &ui.level.drag_points,
        );
        return Some(local_from_world(
            &first.parent_world,
            pos,
            rot,
            first.start_local.scale,
        ));
    }
    None
}

/// While V is held without a drag, shows which vertex of the selection a
/// vertex snap would grab.
pub fn hover_marker(
    core: &mut EditorCore,
    ui: &mut UiState,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Option<Vec2>,
    vertex: bool,
) {
    if ui.drag.is_some() {
        return;
    }
    ui.level.marker = None;
    let (Some(cursor), true, false) = (cursor, vertex, core.is_playing()) else {
        return;
    };
    if ui.gizmo_mode != GizmoMode::Translate {
        return;
    }
    let roots = core.selection.roots(&core.world);
    let Some(&primary) = roots.first() else {
        return;
    };
    let local = grab_vertex(core, &roots, primary, cam, viewport, cursor);
    let world = core.active_world().compute_global_transform(primary).0;
    ui.level.marker = Some((world.transform_point3(local), None));
}

/// Draws the vertex-snap marker: the grabbed vertex (orange) and the
/// target vertex (green) joined by a line.
pub fn draw_marker(
    painter: &egui::Painter,
    ui: &UiState,
    cam: &CameraDesc,
    viewport: Vec2,
    rect: Rect,
) {
    let Some((source, target)) = ui.level.marker else {
        return;
    };
    let to_screen = |p: Vec3| {
        world_to_screen(cam, p, viewport).map(|s| Pos2::new(s.x + rect.min.x, s.y + rect.min.y))
    };
    let orange = Color32::from_rgb(255, 160, 50);
    let green = Color32::from_rgb(90, 230, 120);
    let s = to_screen(source);
    if let Some(s) = s {
        painter.circle(s, 5.0, orange.gamma_multiply(0.5), Stroke::new(2.0, orange));
    }
    if let Some(t) = target.and_then(to_screen) {
        if let Some(s) = s {
            painter.line_segment([s, t], Stroke::new(1.5, green));
        }
        painter.circle_stroke(t, 8.0, Stroke::new(2.0, green));
        painter.circle_filled(t, 2.5, green);
    }
}

/// Opens the array-duplicate dialog with the last used values.
pub fn open_array_dialog(core: &EditorCore, ui: &mut UiState) {
    if core.selection.is_empty() {
        return;
    }
    ui.dialog = Some(Dialog::DuplicateArray {
        count: ui.level.array_count,
        offset: ui.level.array_offset,
    });
}

/// Runs an array duplicate of the selection, remembers the values for next
/// time and selects the copies. Returns `true` on success.
pub fn run_array_duplicate(
    core: &mut EditorCore,
    ui: &mut UiState,
    count: usize,
    offset: [f32; 3],
) -> bool {
    let roots = core.selection.roots(core.active_world());
    let r = core.duplicate_array(&roots, count, Vec3::from_array(offset));
    let n = roots.len();
    match ui.report(r, |c| format!("Made {} copies", c.len())) {
        Some(copies) => {
            ui.level.array_count = count;
            ui.level.array_offset = offset;
            // The last copy of each object becomes the selection, so the
            // next duplicate continues the row.
            let last: Vec<EntityId> = copies.iter().rev().take(n).rev().copied().collect();
            core.selection.set_many(last);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gizmo::{Gizmo, GizmoSpace};
    use ember_runtime::core::{MeshRenderer, Primitive};

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn cube(core: &mut EditorCore, name: &str, pos: Vec3) -> EntityId {
        let id = core
            .create_entity(name, None, Some(Transform::from_translation(pos)))
            .unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                id,
                MeshRenderer::primitive(Primitive::Cube, Default::default()),
            )
            .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        id
    }

    fn top_camera() -> CameraDesc {
        CameraDesc::look_at(
            Vec3::new(0.0, 20.0, 0.001),
            Vec3::ZERO,
            50f32.to_radians(),
            0.1,
            100.0,
        )
    }

    #[test]
    fn snap_step_follows_the_active_tool_and_hotkeys() {
        let mut ui = UiState::default();
        ui.prefs.snap_translate = 0.5;
        step_snap(&mut ui, false);
        assert_eq!(ui.prefs.snap_translate, 0.25);
        assert!(ui.prefs_dirty);
        ui.gizmo_mode = GizmoMode::Rotate;
        step_snap(&mut ui, true);
        assert_eq!(ui.prefs.snap_rotate, 30.0);
        assert_eq!(active_step(&ui).2, "°");
        set_active_step(&mut ui, 1e9);
        assert_eq!(ui.prefs.snap_rotate, MAX_ROTATE_STEP);
        ui.gizmo_mode = GizmoMode::Scale;
        set_active_step(&mut ui, f32::NAN);
        assert_eq!(ui.prefs.snap_scale, snapping::MIN_SNAP_STEP);
        assert_eq!(format_step(0.25), "0.25");
        assert_eq!(format_step(2.0), "2");
        assert_eq!(format_step(0.0005), "0.001");
    }

    #[test]
    fn local_from_world_undoes_the_parent() {
        let parent = Affine3A::from_scale_rotation_translation(
            Vec3::splat(2.0),
            Quat::from_rotation_y(1.0),
            Vec3::new(1.0, 2.0, 3.0),
        );
        let t = local_from_world(&parent, Vec3::new(5.0, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE);
        let back = parent * t.to_affine();
        assert!(
            back.translation
                .abs_diff_eq(Vec3::new(5.0, 0.0, 0.0).into(), 1e-4)
        );
    }

    /// A translate drag of `id` on the centre handle, started at `cursor`.
    fn centre_drag(
        core: &EditorCore,
        id: EntityId,
        cam: &CameraDesc,
        vp: Vec2,
        cursor: Vec2,
    ) -> GizmoDrag {
        let g = core.world.global_transform(id).to_transform();
        let gizmo = Gizmo::with_space(
            GizmoMode::Translate,
            GizmoSpace::World,
            g.translation,
            g.rotation,
            cam,
            vp,
        );
        let ray = crate::camera::screen_ray(cam, cursor, vp);
        GizmoDrag::begin(
            gizmo,
            Axis::Center,
            *core.world.get::<Transform>(id).unwrap(),
            core.world.global_transform(id).0,
            Affine3A::IDENTITY,
            ray,
            cursor,
        )
        .unwrap()
    }

    #[test]
    fn vertex_snap_lands_the_grabbed_corner_on_the_corner_under_the_cursor() {
        let (_d, mut core) = project();
        let a = cube(&mut core, "A", Vec3::new(0.0, 0.5, 0.0));
        let b = cube(&mut core, "B", Vec3::new(3.0, 0.5, 0.0));
        let cam = top_camera();
        let vp = Vec2::new(800.0, 600.0);
        let mut ui = UiState::default();
        // Grab A near its +X+Z top corner.
        let grab = world_to_screen(&cam, Vec3::new(0.5, 1.0, 0.5), vp).unwrap();
        let drag = centre_drag(&core, a, &cam, vp, grab);
        let drags = vec![(drag, a)];
        begin_drag(&mut core, &mut ui, &[a]);
        // Cursor over B's -X+Z top corner.
        let target_corner = Vec3::new(2.5, 1.0, 0.5);
        // A few pixels inside B's top face, next to the corner.
        let corner_s = world_to_screen(&cam, target_corner, vp).unwrap();
        let center_s = world_to_screen(&cam, Vec3::new(3.0, 1.0, 0.0), vp).unwrap();
        let cursor = corner_s + (center_s - corner_s).normalize() * 3.0;
        let ray = crate::camera::screen_ray(&cam, cursor, vp);
        // Grab with the cursor at the start position first.
        let _ = drag_override(&mut core, &mut ui, &drags, ray, grab, &cam, vp, true);
        let t = drag_override(&mut core, &mut ui, &drags, ray, cursor, &cam, vp, true).unwrap();
        // A's grabbed corner (0.5, 1, 0.5) moved onto (2.5, 1, 0.5).
        assert!(
            t.translation.abs_diff_eq(Vec3::new(2.0, 0.5, 0.0), 1e-4),
            "{}",
            t.translation
        );
        let (src, tgt) = ui.level.marker.unwrap();
        assert!(src.abs_diff_eq(Vec3::new(0.5, 1.0, 0.5), 1e-4));
        assert!(tgt.unwrap().abs_diff_eq(target_corner, 1e-4));
        // Its own vertices never count as targets; far from any vertex the
        // gizmo moves normally.
        let empty = world_to_screen(&cam, Vec3::new(-6.0, 0.0, -4.0), vp).unwrap();
        let ray = crate::camera::screen_ray(&cam, empty, vp);
        assert!(drag_override(&mut core, &mut ui, &drags, ray, empty, &cam, vp, true).is_none());
        // Releasing V forgets the grabbed vertex.
        assert!(drag_override(&mut core, &mut ui, &drags, ray, empty, &cam, vp, false).is_none());
        assert!(ui.level.marker.is_none());
        let _ = b;
    }

    #[test]
    fn surface_snap_rests_the_selection_on_what_is_under_the_cursor() {
        let (_d, mut core) = project();
        let floor = cube(&mut core, "Floor", Vec3::new(0.0, 0.5, 0.0));
        core.edit("big", |w, _| {
            let mut t = *w.get::<Transform>(floor).unwrap();
            t.scale = Vec3::new(10.0, 1.0, 10.0);
            w.insert(floor, t)
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        let a = cube(&mut core, "A", Vec3::new(8.0, 3.0, 8.0));
        let cam = top_camera();
        let vp = Vec2::new(800.0, 600.0);
        let mut ui = UiState::default();
        ui.prefs.surface_snap = true;
        let start = world_to_screen(&cam, Vec3::new(8.0, 3.0, 8.0), vp).unwrap();
        let drags = vec![(centre_drag(&core, a, &cam, vp, start), a)];
        begin_drag(&mut core, &mut ui, &[a]);
        let cursor = world_to_screen(&cam, Vec3::new(1.0, 1.0, 2.0), vp).unwrap();
        let ray = crate::camera::screen_ray(&cam, cursor, vp);
        let t = drag_override(&mut core, &mut ui, &drags, ray, cursor, &cam, vp, false).unwrap();
        // The unit cube rests on the floor's top (y = 1).
        assert!(
            t.translation.abs_diff_eq(Vec3::new(1.0, 1.5, 2.0), 1e-3),
            "{}",
            t.translation
        );
        // Off by default, and only for the centre handle.
        ui.prefs.surface_snap = false;
        assert!(drag_override(&mut core, &mut ui, &drags, ray, cursor, &cam, vp, false).is_none());
    }

    #[test]
    fn array_duplicate_selects_the_last_copies_and_remembers_values() {
        let (_d, mut core) = project();
        let a = cube(&mut core, "Post", Vec3::ZERO);
        core.selection.set(Some(a));
        let mut ui = UiState::default();
        open_array_dialog(&core, &mut ui);
        assert!(matches!(
            ui.dialog,
            Some(Dialog::DuplicateArray { count: 3, .. })
        ));
        let undo = core.history.undo_len();
        assert!(run_array_duplicate(&mut core, &mut ui, 4, [0.0, 0.0, 2.5]));
        assert_eq!(core.history.undo_len(), undo + 1, "one undo step");
        let sel = core.selection.primary().unwrap();
        assert_eq!(
            core.world.global_transform(sel).translation(),
            Vec3::new(0.0, 0.0, 10.0)
        );
        assert_eq!(ui.level.array_count, 4);
        assert_eq!(ui.level.array_offset, [0.0, 0.0, 2.5]);
        // Invalid input is reported, nothing changes.
        assert!(!run_array_duplicate(&mut core, &mut ui, 0, [1.0, 0.0, 0.0]));
        assert_eq!(core.history.undo_len(), undo + 1);
    }
}
