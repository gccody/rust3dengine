//! Scene-view handles and direction markers for parametric blockout
//! pieces (ramps and stairs): drag the far end to change the length, the
//! top to change the height and the side to change the width, brush
//! style, and see at a glance which end is up.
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
use crate::core::blockout::{MAX_STEPS, fit_opening, validate};

/// Screen radius within which a handle is grabbed (at handle size 1; see
/// `Prefs::handle_scale`).
pub const HANDLE_PIXELS: f32 = 13.0;

/// A resize handle of a piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// The high (+Z) end: length.
    Length,
    /// The +X side: width.
    Width,
    /// The top of the high end: height.
    Height,
}

impl Handle {
    /// Every handle.
    pub const ALL: [Handle; 3] = [Handle::Length, Handle::Width, Handle::Height];

    /// The local axis the handle moves along.
    pub fn axis(self) -> Vec3 {
        match self {
            Handle::Length => Vec3::Z,
            Handle::Width => Vec3::X,
            Handle::Height => Vec3::Y,
        }
    }

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            Handle::Length => "length",
            Handle::Width => "width",
            Handle::Height => "height",
        }
    }
}

/// A handle drag in progress.
#[derive(Clone, Copy, Debug)]
pub struct HandleDrag {
    /// The piece.
    pub id: EntityId,
    /// The handle.
    pub handle: Handle,
    /// The shape when the drag started.
    pub start_shape: BlockoutShape,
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
    match *shape {
        BlockoutShape::Stairs {
            steps,
            rise,
            run,
            width,
        } => Vec3::new(width, steps as f32 * rise, steps as f32 * run),
        BlockoutShape::Ramp {
            angle_degrees,
            length,
            width,
            ..
        } => Vec3::new(width, length * angle_degrees.to_radians().tan(), length),
        BlockoutShape::Wall {
            length,
            height,
            thickness,
            ..
        } => Vec3::new(length, height, thickness),
    }
}

/// Where a handle sits in the piece's local space.
pub fn handle_local(shape: &BlockoutShape, h: Handle) -> Vec3 {
    let e = extents(shape);
    match h {
        Handle::Length => Vec3::new(0.0, e.y * 0.5, e.z * 0.5),
        Handle::Width => Vec3::new(e.x * 0.5, e.y * 0.25, 0.0),
        Handle::Height => Vec3::new(0.0, e.y, e.z * 0.5),
    }
}

/// The shape with one extent changed to `value` (local units, clamped to
/// sane sizes): a stair's length changes its step count (keeping the run
/// and the height), its height the rise; a ramp's length keeps its rise
/// and its height changes the angle; a wall's opening shrinks or slides
/// to stay inside it. `None` when no valid shape results.
pub fn resized(shape: &BlockoutShape, h: Handle, value: f32) -> Option<BlockoutShape> {
    if !value.is_finite() {
        return None;
    }
    let e = extents(shape);
    let out = match (*shape, h) {
        (
            BlockoutShape::Stairs {
                steps, rise, run, ..
            },
            _,
        ) => {
            let mut s = (steps, rise, run, e.x);
            match h {
                Handle::Width => s.3 = value.clamp(0.05, 1000.0),
                Handle::Length => {
                    let n = (value.max(run) / run).round().clamp(1.0, MAX_STEPS as f32) as u32;
                    s.0 = n;
                    s.1 = (e.y / n as f32).clamp(0.01, 10.0);
                }
                Handle::Height => s.1 = (value.max(0.01) / steps as f32).clamp(0.01, 10.0),
            }
            BlockoutShape::Stairs {
                steps: s.0,
                rise: s.1,
                run: s.2,
                width: s.3,
            }
        }
        (
            BlockoutShape::Ramp {
                angle_degrees,
                length,
                width,
                thickness,
            },
            _,
        ) => {
            let (mut angle, mut len, mut w) = (angle_degrees, length, width);
            match h {
                Handle::Width => w = value.clamp(0.05, 1000.0),
                Handle::Length => {
                    len = value.clamp(0.1, 1000.0);
                    angle = (e.y / len).atan().to_degrees().clamp(1.0, 80.0);
                }
                Handle::Height => {
                    angle = (value.max(0.01) / len).atan().to_degrees().clamp(1.0, 80.0);
                }
            }
            BlockoutShape::Ramp {
                angle_degrees: angle,
                length: len,
                width: w,
                thickness,
            }
        }
        (mut wall @ BlockoutShape::Wall { .. }, _) => {
            if let BlockoutShape::Wall {
                length,
                height,
                thickness,
                ..
            } = &mut wall
            {
                match h {
                    Handle::Width => *length = value.clamp(0.1, 1000.0),
                    Handle::Height => *height = value.clamp(0.1, 100.0),
                    Handle::Length => *thickness = value.clamp(0.01, 10.0),
                }
            }
            fit_opening(wall)
        }
    };
    validate(&out).ok().map(|_| out)
}

/// How far (local units) the piece's origin moves so the face opposite a
/// handle stays put when its extent changes by `delta`: half the change
/// along the handle's axis (the piece is centred on X and Z and stands on
/// `y = 0`, so height changes need no move).
pub fn keep_opposite(h: Handle, delta: f32) -> Vec3 {
    match h {
        Handle::Height => Vec3::ZERO,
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
pub fn up_arrow(shape: &BlockoutShape) -> Option<(Vec3, Vec3)> {
    let e = extents(shape);
    let lift = 0.03;
    Some(match *shape {
        BlockoutShape::Stairs {
            steps, rise, run, ..
        } => {
            let first = Vec3::new(0.0, rise + lift, -e.z * 0.5 + run * 0.5);
            let last = Vec3::new(0.0, rise * steps as f32 + lift, e.z * 0.5 - run * 0.5);
            if steps <= 1 {
                (first - Vec3::Z * run * 0.4, first + Vec3::Z * run * 0.4)
            } else {
                (first, last)
            }
        }
        BlockoutShape::Ramp { .. } => {
            let margin = (e.z * 0.1).min(0.3);
            let at = |z: f32| Vec3::new(0.0, (z / e.z + 0.5) * e.y + lift, z);
            (at(-e.z * 0.5 + margin), at(e.z * 0.5 - margin))
        }
        BlockoutShape::Wall { .. } => return None,
    })
}

/// The selected piece the handles belong to: exactly one selected entity
/// with a [`Blockout`] component.
pub fn target(core: &EditorCore) -> Option<(EntityId, BlockoutShape)> {
    if core.is_playing() || core.selection.len() != 1 {
        return None;
    }
    let id = core.selection.primary()?;
    let world = core.active_world();
    if !world.contains(id) || !world.is_active(id) {
        return None;
    }
    world.get::<Blockout>(id).map(|b| (id, b.shape))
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
    let (id, shape) = target(core)?;
    let m = world_matrix(core, id);
    let view_dir = screen_ray(cam, cursor, viewport).1;
    let mut best: Option<(f32, Handle)> = None;
    for h in Handle::ALL {
        let axis = m.transform_vector3(h.axis()).normalize_or_zero();
        if axis.dot(view_dir).abs() > 0.97 {
            continue;
        }
        let p = m.transform_point3(handle_local(&shape, h));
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
                apply(core, ui, drag, t, snap);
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
            if core.is_editing() {
                core.end_edit();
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
        && let Some((id, shape)) = target(core)
    {
        let m = world_matrix(core, id);
        let origin = m.transform_point3(handle_local(&shape, h));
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
            let name = core.active_world().name(id);
            core.begin_edit(&format!("Resize {name} ({})", h.label()));
            let drag = HandleDrag {
                id,
                handle: h,
                start_shape: shape,
                start_local,
                origin,
                axis,
                axis_scale,
                t0,
            };
            ui.view_tools.handle_drag = Some(drag);
            follow(core, ui, &drag);
            return true;
        }
    }
    hover.is_some()
}

/// Applies a drag to axis parameter `t`.
fn apply(core: &mut EditorCore, ui: &mut UiState, drag: &HandleDrag, t: f32, snap: Option<f32>) {
    let start = extents(&drag.start_shape);
    let i = match drag.handle {
        Handle::Width => 0,
        Handle::Height => 1,
        Handle::Length => 2,
    };
    let mut value = start[i] + (t - drag.t0) / drag.axis_scale;
    if let Some(step) = snap.filter(|s| s.is_finite() && *s > 0.0) {
        value = ((value / step).round() * step).max(step);
    }
    let Some(shape) = resized(&drag.start_shape, drag.handle, value) else {
        return;
    };
    let delta = extents(&shape)[i] - start[i];
    let mut local = drag.start_local;
    local.translation +=
        drag.start_local.rotation * (drag.start_local.scale * keep_opposite(drag.handle, delta));
    let world = core.active_world_mut();
    if world.insert(drag.id, Blockout { shape }).is_err() || world.insert(drag.id, local).is_err() {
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
        let Some(shape) = world.get::<Blockout>(id).map(|b| b.shape) else {
            continue;
        };
        let m = world.global_transform(id).0;
        let Some((a, b)) = up_arrow(&shape) else {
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
    let Some((id, shape)) = target(core) else {
        return;
    };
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
        let color = match h {
            Handle::Width => PALETTE.axis_x,
            Handle::Height => PALETTE.axis_y,
            Handle::Length => PALETTE.axis_z,
        };
        let p = m.transform_point3(handle_local(&shape, h));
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
            let i = match h {
                Handle::Width => 0,
                Handle::Height => 1,
                Handle::Length => 2,
            };
            let text = match (shape, h) {
                (BlockoutShape::Stairs { steps, .. }, Handle::Length) => {
                    format!("{} {:.2} m · {steps} steps", h.label(), e[i])
                }
                (BlockoutShape::Ramp { angle_degrees, .. }, Handle::Height | Handle::Length) => {
                    format!("{} {:.2} m · {angle_degrees:.1}°", h.label(), e[i])
                }
                (BlockoutShape::Wall { .. }, Handle::Width) => format!("length {:.2} m", e[i]),
                (BlockoutShape::Wall { .. }, Handle::Length) => {
                    format!("thickness {:.2} m", e[i])
                }
                _ => format!("{} {:.2} m", h.label(), e[i]),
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
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAMP: BlockoutShape = BlockoutShape::Ramp {
        angle_degrees: 45.0,
        length: 4.0,
        width: 2.0,
        thickness: 0.2,
    };
    const STAIRS: BlockoutShape = BlockoutShape::Stairs {
        steps: 8,
        rise: 0.15,
        run: 0.3,
        width: 2.0,
    };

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
        assert!(handle_local(&STAIRS, Handle::Height).abs_diff_eq(Vec3::new(0.0, 1.2, 1.2), 1e-4));
        assert!(handle_local(&STAIRS, Handle::Width).abs_diff_eq(Vec3::new(1.0, 0.3, 0.0), 1e-4));
    }

    #[test]
    fn ramps_keep_their_rise_when_lengthened_and_tilt_when_raised() {
        let longer = resized(&RAMP, Handle::Length, 8.0).unwrap();
        let e = extents(&longer);
        assert!((e.z - 8.0).abs() < 1e-4 && (e.y - 4.0).abs() < 1e-3, "{e}");
        let lower = resized(&RAMP, Handle::Height, 1.0).unwrap();
        let e = extents(&lower);
        assert!((e.y - 1.0).abs() < 1e-3 && (e.z - 4.0).abs() < 1e-4, "{e}");
        // The angle stays within the allowed range.
        let flat = resized(&RAMP, Handle::Height, 0.0).unwrap();
        let BlockoutShape::Ramp { angle_degrees, .. } = flat else {
            unreachable!()
        };
        assert_eq!(angle_degrees, 1.0);
        let wide = resized(&RAMP, Handle::Width, 6.0).unwrap();
        assert_eq!(extents(&wide).x, 6.0);
        assert!(resized(&RAMP, Handle::Width, f32::NAN).is_none());
    }

    #[test]
    fn stairs_gain_steps_when_lengthened_and_keep_their_height() {
        let longer = resized(&STAIRS, Handle::Length, 4.8).unwrap();
        let BlockoutShape::Stairs {
            steps, rise, run, ..
        } = longer
        else {
            unreachable!()
        };
        assert_eq!((steps, run), (16, 0.3));
        assert!(
            (rise * steps as f32 - 1.2).abs() < 1e-4,
            "same total height"
        );
        let short = resized(&STAIRS, Handle::Length, 0.0).unwrap();
        let BlockoutShape::Stairs { steps, .. } = short else {
            unreachable!()
        };
        assert_eq!(steps, 1, "at least one step");
        let taller = resized(&STAIRS, Handle::Height, 2.4).unwrap();
        assert!((extents(&taller).y - 2.4).abs() < 1e-4);
        let huge = resized(&STAIRS, Handle::Height, 1.0e6).unwrap();
        let BlockoutShape::Stairs { rise, .. } = huge else {
            unreachable!()
        };
        assert_eq!(rise, 10.0, "rise clamped");
    }

    #[test]
    fn the_opposite_end_stays_put() {
        assert_eq!(keep_opposite(Handle::Length, 2.0), Vec3::new(0.0, 0.0, 1.0));
        assert_eq!(
            keep_opposite(Handle::Width, -1.0),
            Vec3::new(-0.5, 0.0, 0.0)
        );
        assert_eq!(keep_opposite(Handle::Height, 3.0), Vec3::ZERO);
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
            let (low, high) = up_arrow(&shape).unwrap();
            assert!(
                high.y > low.y && high.z > low.z,
                "{shape:?}: {low} → {high}"
            );
        }
        assert!(up_arrow(&BlockoutShape::DEFAULT_DOOR_WALL).is_none());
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
            opening_height: 2.1,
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
        let m = core.world.global_transform(id).0;
        let origin = m.transform_point3(handle_local(&STAIRS, Handle::Length));
        let drag = HandleDrag {
            id,
            handle: Handle::Length,
            start_shape: STAIRS,
            start_local: *core.world.get::<Transform>(id).unwrap(),
            origin,
            axis: Vec3::Z,
            axis_scale: 1.0,
            t0: 0.0,
        };
        core.begin_edit("Resize");
        // Dragged 1.3 m outwards, snapping to 0.5: 2.4 + 1.3 = 3.7 → 3.5 → 12 steps (3.6 m).
        apply(&mut core, &mut ui, &drag, 1.3, Some(0.5));
        core.end_edit();
        assert_eq!(core.history.undo_len(), before + 1);
        let shape = core.world.get::<Blockout>(id).unwrap().shape;
        let BlockoutShape::Stairs { steps, .. } = shape else {
            unreachable!()
        };
        assert_eq!(steps, 12);
        assert_eq!(crate::core::blockout::parts(&core.world, id).len(), 12);
        // The low (-Z) end stayed at z = -1.2.
        let t = core.world.get::<Transform>(id).unwrap().translation;
        assert!(
            (t.z - 0.6).abs() < 1e-4,
            "origin moved half the growth: {t}"
        );
        assert!((t.z - extents(&shape).z * 0.5 - (-1.2)).abs() < 1e-4);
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
        let handle = m.transform_point3(handle_local(&STAIRS, Handle::Length));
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
}
