//! Scene-view handles and direction markers for parametric blockout
//! pieces (ramps, stairs and walls): drag either end to change the length,
//! the top to change the height and either side to change the width,
//! brush style, type an exact size afterwards ([`set_extent`]), and see at
//! a glance which end is up.
//!
//! Testers could not tell a ramp's high end from its low end and had to
//! type lengths into the inspector. The handles edit the piece's
//! [`Blockout`] parameters (never its scale, which would stretch steps
//! and tilt slopes) and keep the opposite end where it was, the way a
//! brush editor resizes a box. The geometry rules (extents, how a length
//! maps to steps or angles) are plain functions tested below; a drag is
//! one undo step through [`EditorCore::begin_edit`].

use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke};
use ember_runtime::core::glam::{Affine3A, Vec2, Vec3};
use ember_runtime::core::{Blockout, BlockoutShape, EntityId, Transform};
use ember_runtime::renderer::CameraDesc;

use super::state::UiState;
use super::theme::PALETTE;
use crate::camera::{screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::core::blockout::{ExtrudeSide, fit_opening, validate};
use crate::snapping::{Aabb, OBJECT_SNAP_PIXELS, ledge_snap, world_per_pixel};

/// Screen radius within which a handle is grabbed (at handle size 1; see
/// `Prefs::handle_scale`).
pub const HANDLE_PIXELS: f32 = 13.0;

/// A resize handle of a piece. Width and length have one at each end, so
/// a piece lengthens from either side (the other side stays put).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// The high (+Z) end: length.
    Length,
    /// The +X side: width.
    Width,
    /// The top of the high end: height.
    Height,
    /// The low (-Z) end: length, growing backwards.
    LengthStart,
    /// The -X side: width, growing to the other side.
    WidthStart,
}

impl Handle {
    /// Every handle.
    pub const ALL: [Handle; 5] = [
        Handle::Length,
        Handle::Width,
        Handle::Height,
        Handle::LengthStart,
        Handle::WidthStart,
    ];

    /// The local direction the handle moves outwards along.
    pub fn axis(self) -> Vec3 {
        match self {
            Handle::Length => Vec3::Z,
            Handle::Width => Vec3::X,
            Handle::Height => Vec3::Y,
            Handle::LengthStart => Vec3::NEG_Z,
            Handle::WidthStart => Vec3::NEG_X,
        }
    }

    /// The extent the handle changes: [`Handle::Width`],
    /// [`Handle::Height`] or [`Handle::Length`].
    pub fn dimension(self) -> Handle {
        match self {
            Handle::LengthStart => Handle::Length,
            Handle::WidthStart => Handle::Width,
            h => h,
        }
    }

    /// The side of the piece a Shift+drag on this handle extrudes.
    pub fn extrude_side(self) -> ExtrudeSide {
        match self {
            Handle::Length => ExtrudeSide::PosZ,
            Handle::LengthStart => ExtrudeSide::NegZ,
            Handle::Width => ExtrudeSide::PosX,
            Handle::WidthStart => ExtrudeSide::NegX,
            Handle::Height => ExtrudeSide::Top,
        }
    }

    /// Index of its extent in [`extents`] (0 width, 1 height, 2 length).
    pub fn index(self) -> usize {
        match self.dimension() {
            Handle::Width => 0,
            Handle::Height => 1,
            _ => 2,
        }
    }

    /// Display name.
    pub fn label(self) -> &'static str {
        match self.dimension() {
            Handle::Width => "width",
            Handle::Height => "height",
            _ => "length",
        }
    }
}

/// A ledge a handle drag snapped to, for drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct LedgeView {
    /// Where the handle is (world).
    pub point: Vec3,
    /// The world direction the handle moves in (unit).
    pub axis: Vec3,
    /// The neighbour's bounds.
    pub other: Aabb,
    /// The neighbour's name (empty when unnamed).
    pub name: String,
}

/// A handle drag in progress.
#[derive(Clone, Copy, Debug)]
pub struct HandleDrag {
    /// The piece.
    pub id: EntityId,
    /// The handle.
    pub handle: Handle,
    /// The piece when the drag started.
    pub start_piece: Blockout,
    /// The piece's local transform when the drag started.
    pub start_local: Transform,
    /// The handle's world position when the drag started.
    pub origin: Vec3,
    /// The world direction of the handle's axis (unit).
    pub axis: Vec3,
    /// World units per local unit along the axis.
    pub axis_scale: f32,
    /// The axis parameter of the cursor when the drag started.
    pub t0: f32,
}

/// The piece's size in its local space: (width X, height Y, length Z). A
/// wall runs along X, so its length is the X extent and its thickness the
/// Z extent.
pub fn extents(shape: &BlockoutShape) -> Vec3 {
    crate::core::blockout::piece_extents(shape)
}

/// The piece's local bounding box (min, max): centred on X, standing on
/// `y = 0`, along Z from its pivot (stairs and ramps) or centred (walls).
pub fn local_box(piece: &Blockout) -> (Vec3, Vec3) {
    crate::core::blockout::piece_box(piece)
}

/// Where a handle sits in the piece's local space.
pub fn handle_local(piece: &Blockout, h: Handle) -> Vec3 {
    let (lo, hi) = local_box(piece);
    let e = hi - lo;
    let mid_z = (lo.z + hi.z) * 0.5;
    // The low end of a ramp or stair flight is at floor level.
    let low_end = if piece.shape.climbs() {
        (e.y * 0.1).min(0.15)
    } else {
        e.y * 0.5
    };
    match h {
        Handle::Length => Vec3::new(0.0, e.y * 0.5, hi.z),
        Handle::Width => Vec3::new(hi.x, e.y * 0.25, mid_z),
        Handle::Height => Vec3::new(0.0, e.y, hi.z),
        Handle::LengthStart => Vec3::new(0.0, low_end, lo.z),
        Handle::WidthStart => Vec3::new(lo.x, e.y * 0.25, mid_z),
    }
}

/// The shape with one extent changed to `value` (local units, clamped to
/// sane sizes): a stair or ramp's length and height are its run and climb
/// (automatic step counts follow the height), a ramp never gets steeper
/// than the steepest allowed, a wall's opening shrinks or slides to stay
/// inside it. `None` when no valid shape results.
pub fn resized(shape: &BlockoutShape, h: Handle, value: f32) -> Option<BlockoutShape> {
    if !value.is_finite() {
        return None;
    }
    let h = h.dimension();
    let out = match *shape {
        BlockoutShape::Stairs {
            height,
            length,
            width,
            steps,
        } => {
            let (mut height, mut length, mut width) = (height, length, width);
            match h {
                Handle::Width | Handle::WidthStart => width = value.clamp(0.05, 1000.0),
                Handle::Length | Handle::LengthStart => length = value.clamp(0.05, 1000.0),
                Handle::Height => height = value.clamp(0.01, 100.0),
            }
            // A fixed count never leaves steps without a tread.
            let steps = steps.min(((length / 0.005).floor() as u32).max(1));
            BlockoutShape::Stairs {
                height,
                length,
                width,
                steps,
            }
        }
        BlockoutShape::Ramp {
            height,
            length,
            width,
        } => {
            let (mut height, mut length, mut width) = (height, length, width);
            match h {
                Handle::Width | Handle::WidthStart => width = value.clamp(0.05, 1000.0),
                Handle::Length | Handle::LengthStart => length = value.clamp(0.1, 1000.0),
                Handle::Height => height = value.clamp(0.01, 100.0),
            }
            let steepest = length * crate::core::blockout::MAX_RAMP_DEGREES.to_radians().tan();
            BlockoutShape::Ramp {
                height: height.min(steepest),
                length,
                width,
            }
        }
        mut wall @ BlockoutShape::Wall { .. } => {
            if let BlockoutShape::Wall {
                length,
                height,
                thickness,
                ..
            } = &mut wall
            {
                match h {
                    Handle::Width | Handle::WidthStart => *length = value.clamp(0.1, 1000.0),
                    Handle::Height => *height = value.clamp(0.1, 100.0),
                    Handle::Length | Handle::LengthStart => *thickness = value.clamp(0.01, 10.0),
                }
            }
            fit_opening(wall)
        }
        BlockoutShape::Pillar {
            width,
            depth,
            height,
            round,
        } => {
            let (mut width, mut depth, mut height) = (width, depth, height);
            match h {
                Handle::Width | Handle::WidthStart => width = value.clamp(0.01, 100.0),
                Handle::Length | Handle::LengthStart => depth = value.clamp(0.01, 100.0),
                Handle::Height => height = value.clamp(0.01, 1000.0),
            }
            BlockoutShape::Pillar {
                width,
                depth,
                height,
                round,
            }
        }
        BlockoutShape::Platform {
            width,
            depth,
            height,
        } => {
            let (mut width, mut depth, mut height) = (width, depth, height);
            match h {
                Handle::Width | Handle::WidthStart => width = value.clamp(0.05, 1000.0),
                Handle::Height => height = value.clamp(0.01, 100.0),
                Handle::Length | Handle::LengthStart => depth = value.clamp(0.05, 1000.0),
            }
            BlockoutShape::Platform {
                width,
                depth,
                height,
            }
        }
    };
    validate(&out).ok().map(|_| out)
}

/// How far (local units) the piece's origin moves so the face opposite a
/// handle stays put when its extent changes by `delta`. Pieces are centred
/// on X (and walls on Z) and stand on `y = 0`: a width change moves the
/// origin half of it, a height change not at all. A stair or ramp grows
/// from its low edge, which stays put on its own with the low-edge pivot
/// and needs half the change when centred; pulled from the low end, the
/// low edge (and with it the origin) moves the whole change.
pub fn keep_opposite(piece: &Blockout, h: Handle, delta: f32) -> Vec3 {
    let low_edge_pivot =
        piece.shape.climbs() && piece.pivot == ember_runtime::core::BlockoutPivot::LowEdge;
    match h {
        Handle::Height => Vec3::ZERO,
        // The low edge is the origin: pulling the high end leaves it, pulling
        // the low end moves it all the way.
        Handle::Length if low_edge_pivot => Vec3::ZERO,
        Handle::LengthStart if low_edge_pivot => h.axis() * delta,
        _ => h.axis() * (delta * 0.5),
    }
}

/// The parameter along the line `p + axis * t` closest to the ray
/// (`None` when the ray runs along the line).
pub fn ray_axis_param(origin: Vec3, dir: Vec3, p: Vec3, axis: Vec3) -> Option<f32> {
    let w = origin - p;
    let a = axis.dot(axis);
    let b = axis.dot(dir);
    let c = dir.dot(dir);
    let d = axis.dot(w);
    let e = dir.dot(w);
    let den = a * c - b * b;
    if den.abs() < 1e-6 {
        return None;
    }
    let t = (c * d - b * e) / den;
    t.is_finite().then_some(t)
}

/// The uphill arrow along the middle of the walking surface, from the low
/// end to the high end (local space, slightly above the surface); `None`
/// for a piece without a way up (a wall).
pub fn up_arrow(piece: &Blockout) -> Option<(Vec3, Vec3)> {
    let (lo, hi) = local_box(piece);
    let e = hi - lo;
    let lift = 0.03;
    Some(match piece.shape {
        BlockoutShape::Stairs { .. } => {
            let (rise, run) = (piece.shape.step_rise(), piece.shape.step_run());
            let first = Vec3::new(0.0, rise + lift, lo.z + run * 0.5);
            let last = Vec3::new(0.0, e.y + lift, hi.z - run * 0.5);
            if piece.shape.step_count() <= 1 {
                (first - Vec3::Z * run * 0.4, first + Vec3::Z * run * 0.4)
            } else {
                (first, last)
            }
        }
        BlockoutShape::Ramp { .. } => {
            let margin = (e.z * 0.1).min(0.3);
            let at = |z: f32| Vec3::new(0.0, (z - lo.z) / e.z * e.y + lift, z);
            (at(lo.z + margin), at(hi.z - margin))
        }
        BlockoutShape::Wall { .. }
        | BlockoutShape::Platform { .. }
        | BlockoutShape::Pillar { .. } => return None,
    })
}

/// The selected piece the handles belong to: exactly one selected entity
/// with a [`Blockout`] component.
pub fn target(core: &EditorCore) -> Option<(EntityId, Blockout)> {
    if core.is_playing() || core.selection.len() != 1 {
        return None;
    }
    let id = core.selection.primary()?;
    let world = core.active_world();
    if !world.contains(id) || !world.is_active(id) {
        return None;
    }
    world.get::<Blockout>(id).map(|b| (id, *b))
}

fn world_matrix(core: &EditorCore, id: EntityId) -> Affine3A {
    core.active_world().global_transform(id).0
}

/// The handle under `cursor` (view pixels) within [`HANDLE_PIXELS`] times
/// `scale` (the handle size preference), skipping handles whose axis
/// points along the view (they cannot be dragged there).
pub fn hovered(
    core: &EditorCore,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
    scale: f32,
) -> Option<Handle> {
    let (id, piece) = target(core)?;
    let m = world_matrix(core, id);
    let view_dir = screen_ray(cam, cursor, viewport).1;
    let mut best: Option<(f32, Handle)> = None;
    for h in Handle::ALL {
        let axis = m.transform_vector3(h.axis()).normalize_or_zero();
        if axis.dot(view_dir).abs() > 0.97 {
            continue;
        }
        let p = m.transform_point3(handle_local(&piece, h));
        let Some(s) = world_to_screen(cam, p, viewport) else {
            continue;
        };
        let d = s.distance(cursor);
        if d <= HANDLE_PIXELS * scale && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, h));
        }
    }
    best.map(|(_, h)| h)
}

/// Scene-view input of the handles: a press on a handle starts a resize,
/// dragging changes the piece's parameters (rounded to `snap`), the
/// release ends the undo step. Returns `true` while a handle is hovered
/// or dragged (the gizmo, clicks and box selection must not react then).
#[allow(clippy::too_many_arguments)]
pub fn input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    viewport: Vec2,
    to_local: impl Fn(Pos2) -> Vec2,
    pointer: Option<Pos2>,
    snap: Option<f32>,
) -> bool {
    let primary_down = response.ctx.input(|i| i.pointer.primary_down());
    let follow = |core: &mut EditorCore, ui: &mut UiState, drag: &HandleDrag| {
        if let Some(p) = pointer {
            let (o, d) = screen_ray(cam, to_local(p), viewport);
            if let Some(t) = ray_axis_param(o, d, drag.origin, drag.axis) {
                // Ledges within a few pixels of the handle catch it.
                let at = drag.origin + drag.axis * (t - drag.t0);
                let reach = world_per_pixel(cam, at, viewport).map(|w| w * OBJECT_SNAP_PIXELS);
                apply(core, ui, drag, t, snap, reach);
            }
        }
    };
    if let Some(drag) = ui.view_tools.handle_drag {
        let alive = core.is_editing() && target(core).is_some_and(|(id, _)| id == drag.id);
        if !alive || !primary_down {
            // A quick flick can press, move and release between two
            // frames: take the release position so the drag still counts.
            if alive {
                follow(core, ui, &drag);
            }
            ui.view_tools.handle_drag = None;
            ui.view_tools.handle_ledges.clear();
            ui.view_tools.handle_snap = None;
            let alive = alive && finish_extrude(core, ui, &drag, pointer);
            if core.is_editing() {
                core.end_edit();
            }
            if alive {
                super::brush_tools::remember(
                    core,
                    ui,
                    drag.id,
                    super::brush_tools::ResizeSide::Blockout(drag.handle),
                );
            }
            return alive;
        }
        follow(core, ui, &drag);
        return true;
    }
    if ui.drag.is_some() {
        return false;
    }
    let press = response.ctx.input(|i| i.pointer.press_origin());
    let scale = ui.prefs.handle_scale;
    let hover = pointer.and_then(|p| hovered(core, cam, viewport, to_local(p), scale));
    let flick = super::viewport::flicked(&response.ctx, ui, pointer);
    if (response.drag_started_by(egui::PointerButton::Primary) || flick)
        && let Some(p) = press.or(ui.view_tools.press_pos).or(pointer)
        && let Some(h) = hovered(core, cam, viewport, to_local(p), scale)
        && let Some((id, piece)) = target(core)
    {
        // Shift+drag extrudes a new piece out of that side (ProBuilder,
        // Hammer) and the drag sizes it; the piece itself stays.
        let shift = response.ctx.input(|i| i.modifiers.shift);
        let (id, piece, extruding) = if shift {
            match begin_extrude(core, ui, id, h) {
                Some((copy, piece)) => {
                    // Where the drag began (a release there keeps nothing).
                    ui.view_tools.press_pos = Some(p);
                    (copy, piece, true)
                }
                None => return true,
            }
        } else {
            (id, piece, false)
        };
        let m = world_matrix(core, id);
        let origin = m.transform_point3(handle_local(&piece, h));
        let axis_w = m.transform_vector3(h.axis());
        let axis_scale = axis_w.length();
        let axis = axis_w.normalize_or_zero();
        let (o, d) = screen_ray(cam, to_local(p), viewport);
        let start_local = core.active_world().get::<Transform>(id).map(|t| *t);
        if let (Some(t0), Some(start_local), true) = (
            ray_axis_param(o, d, origin, axis),
            start_local,
            axis_scale > 1e-6,
        ) {
            if !extruding {
                let name = core.active_world().name(id);
                core.begin_edit(&format!("Resize {name} ({})", h.label()));
            }
            let drag = HandleDrag {
                id,
                handle: h,
                start_piece: piece,
                start_local,
                origin,
                axis,
                axis_scale,
                t0,
            };
            ui.view_tools.handle_drag = Some(drag);
            ui.view_tools.handle_snap = None;
            ui.view_tools.handle_ledges = if ui.prefs.snap_to_objects {
                // An extrusion never snaps back onto the piece it grows from.
                let original = ui.view_tools.extruding.map(|(_, from)| from);
                let skip: Vec<EntityId> = std::iter::once(id).chain(original).collect();
                ledge_candidates(core, &skip)
            } else {
                Vec::new()
            };
            follow(core, ui, &drag);
            return true;
        }
        if extruding {
            // The new piece's handle cannot be dragged from here (seen
            // edge-on): take it back.
            discard_extrusion(core, ui);
            core.end_edit();
            return true;
        }
    }
    hover.is_some()
}

/// The smallest piece an extrusion starts with (local units).
const EXTRUDE_START: f32 = 0.01;

/// Starts a Shift+drag extrusion of the side of piece `id` under handle
/// `h`: opens the drag's undo step, adds the new piece (see
/// [`crate::core::blockout::extruded_piece`]), selects it and returns it.
/// `None` (nothing changed, the reason in the status bar) when that side
/// does not extrude.
fn begin_extrude(
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    h: Handle,
) -> Option<(EntityId, Blockout)> {
    let name = core.active_world().name(id);
    core.begin_edit(&format!("Extrude {name}"));
    let made = crate::core::blockout::extrude_in_world(
        core.active_world_mut(),
        id,
        h.extrude_side(),
        EXTRUDE_START,
    );
    match made {
        Ok(copy) => {
            let world = core.active_world_mut();
            world.update_global_transforms();
            let Some(piece) = world.get::<Blockout>(copy).map(|b| *b) else {
                core.end_edit();
                return None;
            };
            core.selection.set(Some(copy));
            ui.view_tools.extruding = Some((copy, id));
            ui.status("Extruding — drag out the new piece; release to keep it");
            Some((copy, piece))
        }
        Err(e) => {
            core.end_edit();
            ui.status(format!("Shift+drag cannot extrude here: {e}"));
            None
        }
    }
}

/// Removes the piece an extrusion added and selects the original again.
fn discard_extrusion(core: &mut EditorCore, ui: &mut UiState) {
    if let Some((copy, original)) = ui.view_tools.extruding.take() {
        let _ = core.active_world_mut().despawn(copy);
        core.selection.set(Some(original));
    }
}

/// Ends an extrusion drag (before its undo step closes): a piece that was
/// not pulled out (a Shift+click) is removed again. Returns whether the
/// dragged piece is still there.
fn finish_extrude(
    core: &mut EditorCore,
    ui: &mut UiState,
    drag: &HandleDrag,
    pointer: Option<Pos2>,
) -> bool {
    let Some((copy, _)) = ui.view_tools.extruding else {
        return true;
    };
    if copy != drag.id {
        ui.view_tools.extruding = None;
        return true;
    }
    let moved = pointer
        .zip(ui.view_tools.press_pos)
        .is_some_and(|(a, b)| a.distance(b) > 3.0);
    if !moved {
        discard_extrusion(core, ui);
        ui.status("Nothing extruded — Shift+drag a handle outwards to grow a new piece");
        return false;
    }
    ui.view_tools.extruding = None;
    ui.status(format!(
        "Extruded {} — type an exact size at the bottom left of the view",
        core.active_world().name(copy)
    ));
    true
}

/// Sets one extent of the piece `id` to exactly `value` metres (local
/// units) from the side of `handle`, the opposite side staying where it
/// is, as one undo step: the typed counterpart of a handle drag.
pub fn set_extent(
    core: &mut EditorCore,
    id: EntityId,
    handle: Handle,
    value: f32,
) -> crate::core::EditorResult<()> {
    let world = core.active_world();
    let (Some(piece), Some(local)) = (
        world.get::<Blockout>(id).map(|b| *b),
        world.get::<Transform>(id).map(|t| *t),
    ) else {
        return Err(crate::core::EditorError::Invalid(format!(
            "entity {id} is not a blockout piece"
        )));
    };
    let shape = resized(&piece.shape, handle, value).ok_or_else(|| {
        crate::core::EditorError::Invalid(format!("{value} is not a valid {}", handle.label()))
    })?;
    let i = handle.index();
    let delta = extents(&shape)[i] - extents(&piece.shape)[i];
    let mut t = local;
    t.translation += local.rotation * (local.scale * keep_opposite(&piece, handle, delta));
    let name = core.active_world().name(id);
    core.edit(&format!("Resize {name} ({})", handle.label()), |w, _| {
        w.insert(id, Blockout { shape, ..piece })
            .and_then(|_| w.insert(id, t))
            .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
    })
}

/// Most neighbours a handle drag gathers to snap to (the nearest ones).
const MAX_LEDGES: usize = 1024;

/// The bounds of everything but `skip` (the dragged piece first, with
/// their parts) that a handle drag may snap to, nearest first.
fn ledge_candidates(core: &mut EditorCore, skip: &[EntityId]) -> Vec<(EntityId, Aabb)> {
    let Some(own) = core.subtree_bounds(&skip[..1.min(skip.len())]) else {
        return Vec::new();
    };
    core.neighbour_bounds(skip, own, f32::INFINITY, MAX_LEDGES)
}

/// Applies a drag to axis parameter `t`: the size follows the cursor,
/// rounded to the grid step `snap`, unless the handle comes within `reach`
/// (world units) of a neighbour's ledge or face, where it stops exactly
/// (recorded in `ui.view_tools.handle_snap` for drawing).
fn apply(
    core: &mut EditorCore,
    ui: &mut UiState,
    drag: &HandleDrag,
    t: f32,
    snap: Option<f32>,
    reach: Option<f32>,
) {
    let start = extents(&drag.start_piece.shape);
    let i = drag.handle.index();
    let mut value = start[i] + (t - drag.t0) / drag.axis_scale;
    let boxes: Vec<Aabb> = ui
        .view_tools
        .handle_ledges
        .iter()
        .map(|(_, b)| *b)
        .collect();
    // A line touching a neighbour's side still sees its top (a ramp's end
    // pushed against a deck).
    let slack = reach.map_or(0.0, |r| (r * 0.5).max(0.02));
    let ledge =
        reach.and_then(|r| ledge_snap(drag.origin, drag.axis, t - drag.t0, &boxes, slack, r));
    ui.view_tools.handle_snap = None;
    if let Some(l) = ledge {
        value = start[i] + l.along / drag.axis_scale;
        let (id, other) = ui.view_tools.handle_ledges[l.neighbour];
        ui.view_tools.handle_snap = Some(LedgeView {
            point: drag.origin + drag.axis * l.along,
            axis: drag.axis,
            other,
            name: core.active_world().name(id),
        });
    } else if let Some(step) = snap.filter(|s| s.is_finite() && *s > 0.0) {
        value = ((value / step).round() * step).max(step);
    }
    let Some(shape) = resized(&drag.start_piece.shape, drag.handle, value) else {
        ui.view_tools.handle_snap = None;
        return;
    };
    if (extents(&shape)[i] - value).abs() > 1e-3 {
        // Clamped (a ramp that would get too steep): it does not reach.
        ui.view_tools.handle_snap = None;
    }
    let delta = extents(&shape)[i] - start[i];
    let mut local = drag.start_local;
    local.translation += drag.start_local.rotation
        * (drag.start_local.scale * keep_opposite(&drag.start_piece, drag.handle, delta));
    let piece = Blockout {
        shape,
        ..drag.start_piece
    };
    let world = core.active_world_mut();
    if world.insert(drag.id, piece).is_err() || world.insert(drag.id, local).is_err() {
        return;
    }
    for e in core.regenerate_blockouts(&[drag.id]) {
        ui.error(e);
    }
    core.active_world_mut().update_global_transforms();
}

/// Draws the uphill arrow of every selected ramp or stair piece and the
/// handles of the single selected one.
pub fn draw(
    painter: &egui::Painter,
    core: &EditorCore,
    ui: &UiState,
    cam: &CameraDesc,
    rect: Rect,
    pointer: Option<Pos2>,
) {
    if core.is_playing() {
        return;
    }
    let size = Vec2::new(rect.width(), rect.height());
    let to_screen = |p: Vec3| {
        world_to_screen(cam, p, size).map(|s| Pos2::new(s.x + rect.min.x, s.y + rect.min.y))
    };
    let world = core.active_world();
    let arrow_color = Color32::from_rgb(255, 214, 90);
    for &id in core.selection.ids() {
        if !world.contains(id) {
            continue;
        }
        let Some(piece) = world.get::<Blockout>(id).map(|b| *b) else {
            continue;
        };
        let m = world.global_transform(id).0;
        let Some((a, b)) = up_arrow(&piece) else {
            continue;
        };
        let (Some(sa), Some(sb)) = (
            to_screen(m.transform_point3(a)),
            to_screen(m.transform_point3(b)),
        ) else {
            continue;
        };
        if sa.distance(sb) < 6.0 {
            continue;
        }
        let stroke = Stroke::new(2.5, arrow_color);
        painter.line_segment([sa, sb], stroke);
        let dir = (sb - sa).normalized();
        let side = egui::vec2(-dir.y, dir.x);
        let head = 11.0;
        painter.line_segment([sb, sb - dir * head + side * head * 0.6], stroke);
        painter.line_segment([sb, sb - dir * head - side * head * 0.6], stroke);
        painter.text(
            sb + dir * 8.0,
            Align2::CENTER_CENTER,
            "UP",
            FontId::proportional(11.0),
            arrow_color,
        );
    }
    let Some((id, piece)) = target(core) else {
        return;
    };
    let shape = piece.shape;
    if ui.drag.is_some() {
        return;
    }
    let m = world.global_transform(id).0;
    let local_cursor = pointer.map(|p| Vec2::new(p.x - rect.min.x, p.y - rect.min.y));
    let hover =
        ui.view_tools.handle_drag.map(|d| d.handle).or_else(|| {
            local_cursor.and_then(|c| hovered(core, cam, size, c, ui.prefs.handle_scale))
        });
    let e = extents(&shape);
    for h in Handle::ALL {
        let color = [PALETTE.axis_x, PALETTE.axis_y, PALETTE.axis_z][h.index()];
        let p = m.transform_point3(handle_local(&piece, h));
        let Some(s) = to_screen(p) else {
            continue;
        };
        // A short stub shows the direction the handle moves in.
        if let Some(tip) = to_screen(p + m.transform_vector3(h.axis()).normalize_or_zero() * 0.4) {
            painter.line_segment([s, tip], Stroke::new(1.5, color));
        }
        let on = hover == Some(h);
        let r = if on { 8.0 } else { 6.5 } * ui.prefs.handle_scale;
        painter.rect(
            Rect::from_center_size(s, egui::vec2(r * 2.0, r * 2.0)),
            2.0,
            if on { Color32::WHITE } else { color },
            Stroke::new(1.5, Color32::BLACK),
            egui::StrokeKind::Middle,
        );
        if on {
            let i = h.index();
            let text = match (shape, h.dimension()) {
                (BlockoutShape::Stairs { .. }, Handle::Length | Handle::Height) => format!(
                    "{} {:.2} m · {} steps of {:.3} m",
                    h.label(),
                    e[i],
                    shape.step_count(),
                    shape.step_rise()
                ),
                (BlockoutShape::Ramp { height, length, .. }, Handle::Height | Handle::Length) => {
                    format!(
                        "{} {:.2} m · {:.1}°",
                        h.label(),
                        e[i],
                        super::blockout_ui::slope_degrees(height, length)
                    )
                }
                (BlockoutShape::Wall { .. }, Handle::Width) => format!("length {:.2} m", e[i]),
                (BlockoutShape::Wall { .. }, Handle::Length) => {
                    format!("thickness {:.2} m", e[i])
                }
                _ => format!("{} {:.2} m", h.label(), e[i]),
            };
            let extrudes = ui.view_tools.handle_drag.is_none()
                && crate::core::blockout::extruded_piece(&piece, h.extrude_side(), 1.0).is_ok();
            let text = if extrudes {
                format!("{text}\nShift+drag: extrude a new piece")
            } else {
                text
            };
            let text = if ui.view_tools.handle_drag.is_none() && ui.prefs.snap_to_objects {
                format!("{text}\nStops at the ledges and sides of nearby objects")
            } else {
                text
            };
            painter.text(
                s + egui::vec2(12.0, -12.0),
                Align2::LEFT_BOTTOM,
                text,
                FontId::monospace(12.0),
                Color32::WHITE,
            );
        }
    }
    if let (Some(drag), Some(ledge)) = (ui.view_tools.handle_drag, &ui.view_tools.handle_snap) {
        let (lo, hi) = local_box(&piece);
        let corners = (0..8).map(|c| {
            m.transform_point3(Vec3::new(
                if c & 1 == 0 { lo.x } else { hi.x },
                if c & 2 == 0 { lo.y } else { hi.y },
                if c & 4 == 0 { lo.z } else { hi.z },
            ))
        });
        if let Some(own) = Aabb::from_points(corners) {
            draw_ledge(painter, ledge, own, drag.handle, &to_screen);
        }
    }
}

/// Draws the ledge a handle snapped to: the face it meets outlined (on a
/// world axis) or a dot, and what it met.
fn draw_ledge(
    painter: &egui::Painter,
    ledge: &LedgeView,
    own: Aabb,
    handle: Handle,
    to_screen: &dyn Fn(Vec3) -> Option<Pos2>,
) {
    let cyan = Color32::from_rgb(80, 220, 255);
    let a = ledge.axis.abs();
    let k = if a.x >= a.y && a.x >= a.z {
        0
    } else if a.y >= a.z {
        1
    } else {
        2
    };
    let mut at = to_screen(ledge.point);
    if a[k] > 0.9995 {
        let quad = super::level_tools::contact_rect(own, ledge.other, k, ledge.point[k]);
        let pts: Vec<Pos2> = quad.iter().filter_map(|p| to_screen(*p)).collect();
        if pts.len() == 4 {
            painter.add(egui::Shape::convex_polygon(
                pts.clone(),
                cyan.gamma_multiply(0.18),
                Stroke::new(2.0, cyan),
            ));
            at = Some(Pos2::new(
                pts.iter().map(|p| p.x).sum::<f32>() / 4.0,
                pts.iter().map(|p| p.y).fold(f32::INFINITY, f32::min),
            ));
        }
    }
    let Some(at) = at else {
        return;
    };
    painter.circle_filled(to_screen(ledge.point).unwrap_or(at), 4.0, cyan);
    let what = match k {
        1 if (ledge.point.y - ledge.other.max.y).abs() < 1e-3 => "the top of",
        1 => "the bottom of",
        _ => "the side of",
    };
    let name = if ledge.name.is_empty() {
        "an object".to_string()
    } else {
        ledge.name.clone()
    };
    let text = format!("{} meets {what} {name}", handle.label());
    let g = painter.layout_no_wrap(text, FontId::proportional(11.5), Color32::WHITE);
    let r = Rect::from_center_size(at - egui::vec2(0.0, 14.0), g.size() + egui::vec2(8.0, 4.0));
    painter.rect_filled(r, 3.0, Color32::from_black_alpha(190));
    painter.rect_stroke(r, 3.0, Stroke::new(1.0, cyan), egui::StrokeKind::Inside);
    painter.galley(r.min + egui::vec2(4.0, 2.0), g, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAMP: BlockoutShape = BlockoutShape::Ramp {
        height: 4.0,
        length: 4.0,
        width: 2.0,
    };
    const STAIRS: BlockoutShape = BlockoutShape::Stairs {
        height: 1.2,
        length: 2.4,
        width: 2.0,
        steps: 0,
    };

    fn piece(shape: BlockoutShape) -> Blockout {
        Blockout::new(shape)
    }

    #[test]
    fn extents_and_handles_follow_the_shape() {
        let e = extents(&RAMP);
        assert!(
            (e - Vec3::new(2.0, 4.0, 4.0)).abs().max_element() < 1e-4,
            "{e}"
        );
        let e = extents(&STAIRS);
        assert!(
            (e - Vec3::new(2.0, 1.2, 2.4)).abs().max_element() < 1e-4,
            "{e}"
        );
        // The low-edge pivot: the flight runs from z = 0 to its length.
        let p = piece(STAIRS);
        assert!(handle_local(&p, Handle::Height).abs_diff_eq(Vec3::new(0.0, 1.2, 2.4), 1e-4));
        assert!(handle_local(&p, Handle::Width).abs_diff_eq(Vec3::new(1.0, 0.3, 1.2), 1e-4));
        let centred = Blockout {
            pivot: ember_runtime::core::BlockoutPivot::Center,
            ..p
        };
        assert!(handle_local(&centred, Handle::Height).abs_diff_eq(Vec3::new(0.0, 1.2, 1.2), 1e-4));
        let (lo, hi) = local_box(&piece(BlockoutShape::DEFAULT_DOOR_WALL));
        assert!(lo.abs_diff_eq(Vec3::new(-2.0, 0.0, -0.1), 1e-5), "{lo}");
        assert!(hi.abs_diff_eq(Vec3::new(2.0, 3.0, 0.1), 1e-5), "{hi}");
    }

    #[test]
    fn ramps_keep_their_height_when_lengthened_and_never_get_too_steep() {
        let longer = resized(&RAMP, Handle::Length, 8.0).unwrap();
        let e = extents(&longer);
        assert!((e.z - 8.0).abs() < 1e-4 && (e.y - 4.0).abs() < 1e-3, "{e}");
        let lower = resized(&RAMP, Handle::Height, 1.0).unwrap();
        let e = extents(&lower);
        assert!((e.y - 1.0).abs() < 1e-3 && (e.z - 4.0).abs() < 1e-4, "{e}");
        let flat = resized(&RAMP, Handle::Height, 0.0).unwrap();
        assert!((extents(&flat).y - 0.01).abs() < 1e-6);
        // Shortening a ramp past the steepest angle lowers it.
        let short = resized(&RAMP, Handle::Length, 0.5).unwrap();
        let e = extents(&short);
        assert!(
            super::super::blockout_ui::slope_degrees(e.y, e.z)
                <= crate::core::blockout::MAX_RAMP_DEGREES + 1e-3,
            "{e}"
        );
        let wide = resized(&RAMP, Handle::Width, 6.0).unwrap();
        assert_eq!(extents(&wide).x, 6.0);
        assert!(resized(&RAMP, Handle::Width, f32::NAN).is_none());
    }

    #[test]
    fn stairs_keep_their_height_when_lengthened_and_derive_steps_from_it() {
        let longer = resized(&STAIRS, Handle::Length, 4.8).unwrap();
        assert_eq!(longer.step_count(), 8, "same height, same steps");
        assert!((longer.step_run() - 0.6).abs() < 1e-5);
        assert!((extents(&longer).y - 1.2).abs() < 1e-5);
        let taller = resized(&STAIRS, Handle::Height, 2.4).unwrap();
        assert!((extents(&taller).y - 2.4).abs() < 1e-4);
        assert_eq!(taller.step_count(), 16, "steps stay about 15 cm");
        let huge = resized(&STAIRS, Handle::Height, 1.0e6).unwrap();
        assert_eq!(extents(&huge).y, 100.0, "height clamped");
        // A fixed count is kept.
        let fixed = BlockoutShape::Stairs {
            height: 1.2,
            length: 2.4,
            width: 2.0,
            steps: 4,
        };
        assert_eq!(
            resized(&fixed, Handle::Height, 2.0).unwrap().step_count(),
            4
        );
    }

    #[test]
    fn the_opposite_end_stays_put() {
        let edge = piece(STAIRS);
        assert_eq!(keep_opposite(&edge, Handle::Length, 2.0), Vec3::ZERO);
        let centred = Blockout {
            pivot: ember_runtime::core::BlockoutPivot::Center,
            ..edge
        };
        assert_eq!(
            keep_opposite(&centred, Handle::Length, 2.0),
            Vec3::new(0.0, 0.0, 1.0)
        );
        assert_eq!(
            keep_opposite(&edge, Handle::Width, -1.0),
            Vec3::new(-0.5, 0.0, 0.0)
        );
        assert_eq!(keep_opposite(&edge, Handle::Height, 3.0), Vec3::ZERO);
        // A wall's thickness (its Z) grows on both sides.
        let wall = piece(BlockoutShape::DEFAULT_WALL);
        assert_eq!(
            keep_opposite(&wall, Handle::Length, 0.2),
            Vec3::new(0.0, 0.0, 0.1)
        );
    }

    #[test]
    fn rays_meet_the_handle_axis() {
        // A ray straight down onto the X axis at x = 3.
        let t =
            ray_axis_param(Vec3::new(3.0, 10.0, 0.0), Vec3::NEG_Y, Vec3::ZERO, Vec3::X).unwrap();
        assert!((t - 3.0).abs() < 1e-5);
        assert!(
            ray_axis_param(Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::X).is_none(),
            "parallel"
        );
    }

    #[test]
    fn the_up_arrow_points_uphill() {
        for shape in [RAMP, STAIRS] {
            let (low, high) = up_arrow(&piece(shape)).unwrap();
            assert!(
                high.y > low.y && high.z > low.z && low.z >= 0.0,
                "{shape:?}: {low} → {high}"
            );
        }
        assert!(up_arrow(&piece(BlockoutShape::DEFAULT_DOOR_WALL)).is_none());
    }

    #[test]
    fn walls_keep_their_opening_inside_when_resized() {
        let door = BlockoutShape::DEFAULT_DOOR_WALL;
        assert_eq!(extents(&door), Vec3::new(4.0, 3.0, 0.2));
        let BlockoutShape::Wall {
            opening_width,
            offset,
            ..
        } = resized(&door, Handle::Width, 0.6).unwrap()
        else {
            unreachable!()
        };
        assert_eq!((opening_width, offset), (0.6, 0.0), "the door narrows");
        let shifted = BlockoutShape::Wall {
            length: 4.0,
            height: 3.0,
            thickness: 0.2,
            opening_width: 1.0,
            opening_height: 2.3,
            sill: 0.0,
            offset: 1.4,
        };
        let BlockoutShape::Wall { offset, .. } = resized(&shifted, Handle::Width, 2.0).unwrap()
        else {
            unreachable!()
        };
        assert!((offset - 0.5).abs() < 1e-5, "slides back in: {offset}");
        let low = resized(&BlockoutShape::DEFAULT_WINDOW_WALL, Handle::Height, 1.5).unwrap();
        let BlockoutShape::Wall {
            height,
            opening_height,
            sill,
            ..
        } = low
        else {
            unreachable!()
        };
        assert_eq!(height, 1.5);
        assert!(sill + opening_height <= height + 1e-5);
        let thick = resized(&door, Handle::Length, 0.5).unwrap();
        assert_eq!(extents(&thick).z, 0.5);
    }

    #[test]
    fn dragging_the_length_handle_resizes_in_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core
            .create_blockout(
                STAIRS,
                None,
                Transform::from_translation(Vec3::new(1.0, 0.0, 0.0)),
            )
            .unwrap();
        core.selection.set(Some(id));
        let before = core.history.undo_len();
        let start_piece = *core.world.get::<Blockout>(id).unwrap();
        let m = core.world.global_transform(id).0;
        let origin = m.transform_point3(handle_local(&start_piece, Handle::Length));
        let drag = HandleDrag {
            id,
            handle: Handle::Length,
            start_piece,
            start_local: *core.world.get::<Transform>(id).unwrap(),
            origin,
            axis: Vec3::Z,
            axis_scale: 1.0,
            t0: 0.0,
        };
        core.begin_edit("Resize");
        // Dragged 1.3 m outwards, snapping to 0.5: 2.4 + 1.3 = 3.7 → 3.5 m.
        apply(&mut core, &mut ui, &drag, 1.3, Some(0.5), None);
        core.end_edit();
        assert_eq!(core.history.undo_len(), before + 1);
        let shape = core.world.get::<Blockout>(id).unwrap().shape;
        assert!((extents(&shape).z - 3.5).abs() < 1e-5, "{shape:?}");
        assert_eq!(crate::core::blockout::parts(&core.world, id).len(), 8);
        // The low end (the pivot) stayed where it was.
        let t = core.world.get::<Transform>(id).unwrap().translation;
        assert!(t.abs_diff_eq(Vec3::new(1.0, 0.0, 0.0), 1e-5), "{t}");
        core.undo().unwrap();
        assert_eq!(core.world.get::<Blockout>(id).unwrap().shape, STAIRS);
        // Not a blockout: no handles.
        let plain = core.create_entity("Plain", None, None).unwrap();
        core.selection.set(Some(plain));
        assert!(target(&core).is_none());
    }

    #[test]
    fn a_quick_flick_on_a_handle_still_resizes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core
            .create_blockout(STAIRS, None, Transform::default())
            .unwrap();
        core.selection.set(Some(id));
        let before = core.history.undo_len();
        let cam = core.editor_camera.desc();
        let viewport = Vec2::new(800.0, 600.0);
        let m = core.world.global_transform(id).0;
        let at = |p: Vec3| {
            let s = world_to_screen(&cam, p, viewport).unwrap();
            Pos2::new(s.x, s.y)
        };
        let handle = m.transform_point3(handle_local(&piece(STAIRS), Handle::Length));
        let press = at(handle);
        let pulled = at(handle + Vec3::Z * 1.5);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Hover the handle; press; move; release (each a separate frame,
        // as a fast drag arrives between slow frames).
        let frames = [
            vec![egui::Event::PointerMoved(press)],
            vec![button(press, true)],
            vec![egui::Event::PointerMoved(pulled)],
            vec![button(pulled, false)],
        ];
        let ctx = egui::Context::default();
        let mut lengths = Vec::new();
        for events in frames {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                let r = root.allocate_rect(
                    Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0)),
                    egui::Sense::click_and_drag(),
                );
                let pointer = r.hover_pos().or_else(|| r.interact_pointer_pos());
                input(
                    &mut core,
                    &mut ui,
                    &r,
                    &cam,
                    viewport,
                    |p| Vec2::new(p.x, p.y),
                    pointer,
                    None,
                );
            });
            out.textures_delta.clear();
            lengths.push(extents(&core.world.get::<Blockout>(id).unwrap().shape).z);
        }
        let start = extents(&STAIRS).z;
        assert_eq!(lengths[1], start, "a press alone changes nothing");
        assert!(
            lengths[2] > start + 1.0,
            "the drag applies as it starts: {lengths:?}"
        );
        assert!(ui.view_tools.handle_drag.is_none());
        assert_eq!(core.history.undo_len(), before + 1);
    }

    /// Drives `input` over an 800×600 view through `frames` of events
    /// (Shift held throughout when `shift`).
    fn drive(core: &mut EditorCore, ui: &mut UiState, frames: Vec<Vec<egui::Event>>, shift: bool) {
        let cam = core.editor_camera.desc();
        let viewport = Vec2::new(800.0, 600.0);
        let ctx = egui::Context::default();
        let mods = if shift {
            egui::Modifiers::SHIFT
        } else {
            egui::Modifiers::NONE
        };
        for events in frames {
            let mut events = events;
            events.insert(0, egui::Event::ModifiersChanged(mods));
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                let r = root.allocate_rect(
                    Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0)),
                    egui::Sense::click_and_drag(),
                );
                let pointer = r.hover_pos().or_else(|| r.interact_pointer_pos());
                input(
                    core,
                    ui,
                    &r,
                    &cam,
                    viewport,
                    |p| Vec2::new(p.x, p.y),
                    pointer,
                    None,
                );
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn shift_dragging_a_platform_handle_extrudes_a_new_platform() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let deck_shape = BlockoutShape::Platform {
            width: 4.0,
            depth: 3.0,
            height: 1.0,
        };
        let id = core
            .create_blockout(deck_shape, None, Transform::default())
            .unwrap();
        core.selection.set(Some(id));
        let before = core.history.undo_len();
        let count = core.world.len();
        let cam = core.editor_camera.desc();
        let at = |p: Vec3| {
            let s = world_to_screen(&cam, p, Vec2::new(800.0, 600.0)).unwrap();
            Pos2::new(s.x, s.y)
        };
        let handle = handle_local(&piece(deck_shape), Handle::Length);
        let (press, pulled) = (at(handle), at(handle + Vec3::Z * 2.0));
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::SHIFT,
        };
        let frames = |to: Pos2| {
            vec![
                vec![egui::Event::PointerMoved(press)],
                vec![button(press, true)],
                vec![egui::Event::PointerMoved(to)],
                vec![button(to, false)],
                vec![],
            ]
        };
        drive(&mut core, &mut ui, frames(pulled), true);
        // The deck is unchanged; a new platform touches its +Z side.
        assert_eq!(core.world.get::<Blockout>(id).unwrap().shape, deck_shape);
        let copy = core.selection.primary().unwrap();
        assert_ne!(copy, id);
        let shape = core.world.get::<Blockout>(copy).unwrap().shape;
        let e = extents(&shape);
        assert!((e.z - 2.0).abs() < 0.2, "dragged out 2 m: {shape:?}");
        assert_eq!((e.x, e.y), (4.0, 1.0), "as wide and thick as the deck");
        let z = core.world.get::<Transform>(copy).unwrap().translation.z;
        assert!(
            (z - e.z * 0.5 - 1.5).abs() < 1e-3,
            "starts at the deck's side: {z}"
        );
        assert_eq!(core.history.undo_len(), before + 1, "one undo step");
        assert!(ui.view_tools.extruding.is_none());
        core.undo().unwrap();
        assert_eq!(core.world.len(), count);
        // A Shift+click (no drag) adds nothing.
        core.selection.set(Some(id));
        let undo = core.history.undo_len();
        drive(&mut core, &mut ui, frames(press), true);
        assert_eq!(core.world.len(), count);
        assert_eq!(core.selection.primary(), Some(id));
        assert_eq!(core.history.undo_len(), undo, "no empty undo step");
    }

    #[test]
    fn pieces_lengthen_from_either_end_and_take_exact_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let id = core
            .create_blockout(RAMP, None, Transform::from_translation(Vec3::ZERO))
            .unwrap();
        let ends = |core: &EditorCore| {
            let piece = *core.world.get::<Blockout>(id).unwrap();
            let m = core.world.global_transform(id).0;
            let (lo, hi) = local_box(&piece);
            (m.transform_point3(lo), m.transform_point3(hi))
        };
        let (lo0, hi0) = ends(&core);
        // From the low end: the high end stays, the low edge moves back.
        let undo = core.history.undo_len();
        set_extent(&mut core, id, Handle::LengthStart, 6.0).unwrap();
        assert_eq!(core.history.undo_len(), undo + 1);
        let (lo, hi) = ends(&core);
        assert!((hi.z - hi0.z).abs() < 1e-4, "{hi} {hi0}");
        assert!((lo.z - (hi0.z - 6.0)).abs() < 1e-4, "{lo}");
        // From the -X side: the +X side stays.
        set_extent(&mut core, id, Handle::WidthStart, 3.0).unwrap();
        let (lo, hi) = ends(&core);
        assert!((hi.x - hi0.x).abs() < 1e-4 && (hi.x - lo.x - 3.0).abs() < 1e-4);
        // And from the high end the low edge stays.
        set_extent(&mut core, id, Handle::Length, 5.0).unwrap();
        let (lo2, hi2) = ends(&core);
        assert!((lo2.z - lo.z).abs() < 1e-4 && (hi2.z - lo2.z - 5.0).abs() < 1e-4);
        let _ = lo0;
        assert!(set_extent(&mut core, id, Handle::Width, f32::NAN).is_err());
        let empty = core.create_entity("E", None, None).unwrap();
        assert!(set_extent(&mut core, empty, Handle::Width, 1.0).is_err());
        // The new handles sit on the far sides.
        let p = piece(STAIRS);
        assert!(handle_local(&p, Handle::WidthStart).x < 0.0);
        assert_eq!(handle_local(&p, Handle::LengthStart).z, 0.0);
        assert_eq!(Handle::LengthStart.dimension(), Handle::Length);
        assert_eq!(Handle::WidthStart.index(), 0);
    }
}
