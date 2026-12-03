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
use crate::core::{EditorCore, orientation};
use crate::gizmo::{Axis, GizmoDrag, GizmoMode};
use crate::snapping::{
    self, MAX_ROTATE_STEP, MAX_SNAP_STEP, VERTEX_PICK_PIXELS, nearest_on_screen, surface_placement,
    turned_local_rotation,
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
    /// Other vertices of the selection near the cursor while V is held
    /// (drawn as small dots so it is clear which one the press grabs).
    pub candidates: Vec<Vec3>,
    /// S is held: a move of the centre handle drops the selection onto the
    /// surface under the cursor even with surface snapping off (set by the
    /// scene view every frame).
    pub surface_hold: bool,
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
            candidates: Vec::new(),
            surface_hold: false,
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

/// Starts a vertex-snap drag of `ids` (the primary first) pressed at
/// `press` (viewport pixels) with V held: grabs the selection's vertex
/// nearest the press, the one the hover marker showed, wherever on the
/// selection the press was (not only on a gizmo handle).
pub fn begin_vertex_drag(
    core: &mut EditorCore,
    ui: &mut UiState,
    ids: &[EntityId],
    cam: &CameraDesc,
    viewport: Vec2,
    press: Vec2,
) {
    begin_drag(core, ui, ids);
    if let Some(&primary) = ids.first() {
        ui.level.vertex_local = Some(grab_vertex(core, ids, primary, cam, viewport, press));
    }
}

/// Does a primary press start a vertex-snap drag instead of a gizmo
/// handle drag or a box selection? With V held, the move tool and a
/// selection to drag.
pub fn starts_vertex_drag(vertex_key: bool, mode: GizmoMode, has_selection: bool) -> bool {
    vertex_key && mode == GizmoMode::Translate && has_selection
}

/// Ends a drag (or V was released).
pub fn end_drag(ui: &mut UiState) {
    ui.level.vertex_local = None;
    ui.level.marker = None;
}

/// The local transform of an object that started at `start_local` under
/// `parent_world` (whose orientation is `parent_rot`, see
/// [`crate::core::orientation`]) once its origin is at world position `pos`
/// and it has turned by `turn` (world space). The rotation is turned on the
/// local rotation, never rebuilt from a decomposed world matrix, so
/// mirrored objects and children of non-uniformly scaled parents keep their
/// orientation; the scale is kept.
pub fn local_from_world(
    parent_world: &Affine3A,
    parent_rot: Quat,
    start_local: &Transform,
    pos: Vec3,
    turn: Quat,
) -> Transform {
    Transform {
        translation: parent_world.inverse().transform_point3(pos),
        rotation: turned_local_rotation(start_local.rotation, parent_rot, turn),
        scale: start_local.scale,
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
///   vertex under the cursor; without one the selection stays where it
///   started (following the gizmo would move it along a camera plane by
///   an amount nobody can predict).
/// * surface snapping (preference, or S held) on the centre handle: the selection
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
    let world = core.active_world();
    let parent_rot = orientation(world, world.parent(primary));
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
        let Some(target) = target else {
            return Some(first.start_local);
        };
        let pos = start.translation + (target - source_start);
        return Some(local_from_world(
            &first.parent_world,
            parent_rot,
            &first.start_local,
            pos,
            Quat::IDENTITY,
        ));
    }
    if (ui.prefs.surface_snap || ui.level.surface_hold) && first.axis == Axis::Center {
        let hit = core.raycast_surface(ray.0, ray.1, &ids, true)?;
        let start_rot = (parent_rot * first.start_local.rotation).normalize();
        let (pos, rot) = surface_placement(
            hit.point,
            hit.normal,
            start_rot,
            ui.prefs.surface_align,
            &ui.level.drag_points,
        );
        let turn = (rot * start_rot.inverse()).normalize();
        return Some(local_from_world(
            &first.parent_world,
            parent_rot,
            &first.start_local,
            pos,
            turn,
        ));
    }
    None
}

/// While V is held without a drag, shows which vertex of the selection a
/// vertex snap would grab, the selection's other vertices near the cursor,
/// and a scene vertex the cursor is already on.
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
    ui.level.candidates.clear();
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
    let grabbed = world.transform_point3(local);
    ui.level.candidates = nearby_vertices(core.subtree_vertices(&roots), cam, viewport, cursor);
    let target = core.vertex_under_cursor(cam, viewport, cursor, &roots, VERTEX_PICK_PIXELS);
    ui.level.marker = Some((grabbed, target));
}

/// Most vertex dots drawn around the cursor while V is held.
pub const MAX_CANDIDATES: usize = 48;

/// The vertices nearest to `cursor` on screen (at most [`MAX_CANDIDATES`],
/// within 160 pixels), nearest first, without duplicates.
pub fn nearby_vertices(
    verts: Vec<Vec3>,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
) -> Vec<Vec3> {
    let mut near: Vec<(f32, Vec3)> = verts
        .into_iter()
        .filter_map(|p| {
            let s = world_to_screen(cam, p, viewport)?;
            let d = s.distance(cursor);
            (d.is_finite() && d <= 160.0).then_some((d, p))
        })
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<Vec3> = Vec::new();
    for (_, p) in near {
        if out.len() >= MAX_CANDIDATES {
            break;
        }
        if !out.iter().any(|q| q.distance_squared(p) < 1e-8) {
            out.push(p);
        }
    }
    out
}

/// Draws the vertex-snap preview: the selection's vertices near the
/// cursor (small dots), the grabbed vertex (orange, labelled) and the
/// target vertex (green, labelled with the distance) joined by a line.
pub fn draw_marker(
    painter: &egui::Painter,
    ui: &UiState,
    cam: &CameraDesc,
    viewport: Vec2,
    rect: Rect,
) {
    let to_screen = |p: Vec3| {
        world_to_screen(cam, p, viewport).map(|s| Pos2::new(s.x + rect.min.x, s.y + rect.min.y))
    };
    let orange = Color32::from_rgb(255, 160, 50);
    let green = Color32::from_rgb(90, 230, 120);
    for c in ui.level.candidates.iter().filter_map(|p| to_screen(*p)) {
        painter.circle(
            c,
            2.5,
            Color32::from_black_alpha(160),
            Stroke::new(1.0, orange),
        );
    }
    let Some((source, target)) = ui.level.marker else {
        return;
    };
    let tag = |at: Pos2, text: &str, color: Color32| {
        let font = egui::FontId::proportional(11.5);
        let g = painter.layout_no_wrap(text.to_string(), font, Color32::WHITE);
        let r = Rect::from_min_size(
            at + egui::vec2(10.0, -22.0),
            g.size() + egui::vec2(8.0, 4.0),
        );
        painter.rect_filled(r, 3.0, Color32::from_black_alpha(190));
        painter.rect_stroke(r, 3.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
        painter.galley(r.min + egui::vec2(4.0, 2.0), g, Color32::WHITE);
    };
    let s = to_screen(source);
    if let Some(s) = s {
        painter.circle(s, 6.0, orange.gamma_multiply(0.5), Stroke::new(2.0, orange));
        if ui.drag.is_none() {
            tag(s, "grab (V + drag)", orange);
        }
    }
    if let Some((t, tp)) = target.and_then(|tp| to_screen(tp).map(|t| (t, tp))) {
        if let Some(s) = s {
            painter.line_segment([s, t], Stroke::new(1.5, green));
        }
        painter.circle_stroke(t, 9.0, Stroke::new(2.0, green));
        painter.circle_filled(t, 3.0, green);
        tag(t, &format!("snap to · {:.2} m", source.distance(tp)), green);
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
        let start = Transform {
            translation: Vec3::ZERO,
            rotation: Quat::from_rotation_y(0.6),
            scale: Vec3::new(1.0, -1.0, 1.0),
        };
        let t = local_from_world(
            &parent,
            Quat::from_rotation_y(1.0),
            &start,
            Vec3::new(5.0, 0.0, 0.0),
            Quat::IDENTITY,
        );
        let back = parent * t.to_affine();
        assert!(
            back.translation
                .abs_diff_eq(Vec3::new(5.0, 0.0, 0.0).into(), 1e-4)
        );
        // A move without a turn keeps the mirrored local rotation exactly.
        assert_eq!(t.rotation, start.rotation);
        assert_eq!(t.scale, start.scale);
        // Under a non-uniformly scaled parent too.
        let skewed = Affine3A::from_scale_rotation_translation(
            Vec3::new(3.0, 1.0, 1.0),
            Quat::IDENTITY,
            Vec3::ZERO,
        );
        let t = local_from_world(
            &skewed,
            Quat::IDENTITY,
            &start,
            Vec3::new(1.0, 2.0, 3.0),
            Quat::IDENTITY,
        );
        assert_eq!(t.rotation, start.rotation);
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
        // selection stays where it started (no unpredictable gizmo motion).
        let empty = world_to_screen(&cam, Vec3::new(-6.0, 0.0, -4.0), vp).unwrap();
        let ray = crate::camera::screen_ray(&cam, empty, vp);
        let stay = drag_override(&mut core, &mut ui, &drags, ray, empty, &cam, vp, true).unwrap();
        assert_eq!(stay.translation, Vec3::new(0.0, 0.5, 0.0));
        assert!(ui.level.marker.unwrap().1.is_none());
        // Releasing V forgets the grabbed vertex.
        assert!(drag_override(&mut core, &mut ui, &drags, ray, empty, &cam, vp, false).is_none());
        assert!(ui.level.marker.is_none());
        let _ = b;
    }

    #[test]
    fn a_v_press_grabs_the_hovered_vertex_not_the_one_nearest_the_gizmo() {
        let (_d, mut core) = project();
        let a = cube(&mut core, "A", Vec3::new(0.0, 0.5, 0.0));
        let _b = cube(&mut core, "B", Vec3::new(3.0, 0.5, 0.0));
        let cam = top_camera();
        let vp = Vec2::new(800.0, 600.0);
        let mut ui = UiState::default();
        assert!(starts_vertex_drag(true, GizmoMode::Translate, true));
        assert!(!starts_vertex_drag(false, GizmoMode::Translate, true));
        assert!(!starts_vertex_drag(true, GizmoMode::Rotate, true));
        assert!(!starts_vertex_drag(true, GizmoMode::Translate, false));
        // The hover marker shows A's -X-Z top corner under the cursor; the
        // press there (far from the gizmo at A's centre) grabs it.
        let corner = Vec3::new(-0.5, 1.0, -0.5);
        let press = world_to_screen(&cam, corner, vp).unwrap();
        core.selection.set(Some(a));
        hover_marker(&mut core, &mut ui, &cam, vp, Some(press), true);
        assert!(ui.level.marker.unwrap().0.abs_diff_eq(corner, 1e-4));
        let drag = centre_drag(&core, a, &cam, vp, press);
        let drags = vec![(drag, a)];
        begin_vertex_drag(&mut core, &mut ui, &[a], &cam, vp, press);
        // Dragged next to B's -X-Z top corner: that corner of A lands on it,
        // although the cursor is now nearer A's other corners.
        let target = Vec3::new(2.5, 1.0, -0.5);
        let t_s = world_to_screen(&cam, target, vp).unwrap();
        let c_s = world_to_screen(&cam, Vec3::new(3.0, 1.0, 0.0), vp).unwrap();
        let cursor = t_s + (c_s - t_s).normalize() * 3.0;
        let ray = crate::camera::screen_ray(&cam, cursor, vp);
        let t = drag_override(&mut core, &mut ui, &drags, ray, cursor, &cam, vp, true).unwrap();
        assert!(
            t.translation.abs_diff_eq(Vec3::new(3.0, 0.5, 0.0), 1e-4),
            "{}",
            t.translation
        );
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
