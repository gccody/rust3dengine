//! Scene-view editing of paths and patrols: every spline is drawn as a
//! faint curve, the selected one (or the path of a selected follower)
//! brightly with its points; points are dragged over the ground plane at
//! their height (Shift: up and down, hold S: onto the surface under the
//! cursor), the handles of the selected point reshape the curve, and
//! Ctrl+click adds a point where the cursor is. A selected patrol shows its
//! waypoints the same way.
//!
//! Testers expected the Unity Splines / Godot Path3D workflow — click points
//! into the level — instead of typing coordinates. Positions are edited
//! through [`crate::core::splines`], so a drag is one undo step
//! ([`EditorCore::begin_edit`]) and a Ctrl+click another.
//!
//! The selected point is kept in egui's memory ([`selected_point`]) so the
//! inspector's point list and the scene view agree on it.

use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke};
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::{EntityId, NavPatrol, PathFollower, Spline, World};
use ember_runtime::renderer::CameraDesc;

use super::commands::Command;
use super::state::UiState;
use crate::camera::{screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::core::splines::{self, PointPart, followers_of, world_handles, world_points};

/// Screen radius within which a point is grabbed (at handle size 1).
pub const POINT_PIXELS: f32 = 10.0;

/// Colour of the selected path.
const PATH_COLOR: Color32 = Color32::from_rgb(255, 196, 64);
/// Colour of unselected paths.
const FAINT_COLOR: Color32 = Color32::from_rgba_premultiplied(150, 120, 50, 120);
/// Colour of a patrol route.
const PATROL_COLOR: Color32 = Color32::from_rgb(120, 220, 255);

/// What the scene view edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The points of the spline on this entity.
    Spline(EntityId),
    /// The waypoints of the patrol on this entity (its own list).
    Patrol(EntityId),
}

impl Target {
    /// The entity edited.
    pub fn id(self) -> EntityId {
        match self {
            Target::Spline(id) | Target::Patrol(id) => id,
        }
    }
}

/// A point drag in progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointDrag {
    target: Target,
    index: usize,
    part: PointPart,
    /// Where the point was when the drag started (world).
    start: Vec3,
    /// The cursor's offset from the point on the drag plane at the start.
    grab: Vec3,
}

/// Scene-view state of the path tools.
#[derive(Clone, Debug, Default)]
pub struct SplineEditState {
    /// The point being dragged.
    pub drag: Option<PointDrag>,
}

fn selection_key() -> egui::Id {
    egui::Id::unique("spline_edit_selected_point")
}

/// The selected point of `id`'s spline or patrol, if any.
pub fn selected_point(ctx: &egui::Context, id: EntityId) -> Option<usize> {
    ctx.data(|d| d.get_temp::<(EntityId, usize)>(selection_key()))
        .filter(|(e, _)| *e == id)
        .map(|(_, i)| i)
}

/// Selects point `index` of `id` (`None` clears the selection).
pub fn select_point(ctx: &egui::Context, id: EntityId, index: Option<usize>) {
    ctx.data_mut(|d| match index {
        Some(i) => {
            d.insert_temp(selection_key(), (id, i));
        }
        None => d.remove::<(EntityId, usize)>(selection_key()),
    });
}

/// What the single selected entity lets the scene view edit (edit mode
/// only): its spline, else its patrol's own waypoints.
pub fn target(core: &EditorCore) -> Option<Target> {
    if core.is_playing() || core.selection.len() != 1 {
        return None;
    }
    let id = core.selection.primary()?;
    let world = core.active_world();
    if !world.contains(id) {
        return None;
    }
    if world.has::<Spline>(id) {
        return Some(Target::Spline(id));
    }
    world
        .get::<NavPatrol>(id)
        .filter(|p| !p.route.is_valid())
        .map(|_| Target::Patrol(id))
}

/// The editable positions of a target (world space).
pub fn points(world: &World, t: Target) -> Vec<Vec3> {
    match t {
        Target::Spline(id) => world_points(world, id),
        Target::Patrol(id) => world
            .get::<NavPatrol>(id)
            .map(|p| p.waypoints.clone())
            .unwrap_or_default(),
    }
}

/// The grabbable spots of a target with their screen distance to `cursor`:
/// the points, and the handles of the selected spline point when it has
/// hand-edited (or editable) handles. Returns the nearest within reach.
fn hovered(
    world: &World,
    t: Target,
    selected: Option<usize>,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
    reach: f32,
) -> Option<(usize, PointPart, Vec3)> {
    let mut best: Option<(f32, usize, PointPart, Vec3)> = None;
    let mut consider = |i: usize, part: PointPart, p: Vec3| {
        if let Some(s) = world_to_screen(cam, p, viewport) {
            let d = s.distance(cursor);
            if d <= reach && best.is_none_or(|(bd, ..)| d < bd) {
                best = Some((d, i, part, p));
            }
        }
    };
    for (i, p) in points(world, t).into_iter().enumerate() {
        consider(i, PointPart::Point, p);
    }
    if let (Target::Spline(id), Some(i)) = (t, selected)
        && let Some((h_in, h_out)) = world_handles(world, id, i)
    {
        consider(i, PointPart::In, h_in);
        consider(i, PointPart::Out, h_out);
    }
    best.map(|(_, i, part, p)| (i, part, p))
}

/// Where the cursor ray meets the horizontal plane through `through`
/// (`None` when looking along it).
fn on_plane(origin: Vec3, dir: Vec3, through: Vec3) -> Option<Vec3> {
    if dir.y.abs() < 1e-4 {
        return None;
    }
    let t = (through.y - origin.y) / dir.y;
    (t > 0.0).then(|| origin + dir * t)
}

/// Where the cursor ray meets the vertical line through `through` (closest
/// point on it).
fn on_vertical(origin: Vec3, dir: Vec3, through: Vec3) -> Option<Vec3> {
    super::blockout_handles::ray_axis_param(origin, dir, through, Vec3::Y)
        .map(|t| through + Vec3::Y * t)
}

/// The world position a drag puts its point at for the cursor ray.
fn drag_position(
    core: &mut EditorCore,
    drag: &PointDrag,
    origin: Vec3,
    dir: Vec3,
    vertical: bool,
    surface: bool,
) -> Option<Vec3> {
    if surface && drag.part == PointPart::Point {
        let mut skip = vec![drag.target.id()];
        if let Target::Spline(id) = drag.target {
            skip.extend(followers_of(core.active_world(), id));
        }
        if let Some(hit) = core.raycast_surface(origin, dir, &skip, true) {
            return Some(hit.point);
        }
    }
    if vertical {
        return on_vertical(origin, dir, drag.start);
    }
    on_plane(origin, dir, drag.start).map(|p| p - drag.grab)
}

fn apply(core: &mut EditorCore, drag: &PointDrag, p: Vec3) {
    if !p.is_finite() {
        return;
    }
    let world = core.active_world_mut();
    let _ = match drag.target {
        Target::Spline(id) => splines::set_point_in(world, id, drag.index, drag.part, p),
        Target::Patrol(id) => {
            if let Some(mut pat) = world.get_mut::<NavPatrol>(id)
                && let Some(w) = pat.waypoints.get_mut(drag.index)
            {
                *w = p;
            }
            Ok(())
        }
    };
    world.update_global_transforms();
}

/// Scene-view input: a press on a point selects it and starts a drag (one
/// undo step until release); Ctrl+click elsewhere adds a point under the
/// cursor after the selected one. Returns `true` while a point is hovered
/// or dragged, or a click was used (the gizmo and picking must not react).
#[allow(clippy::too_many_arguments)]
pub fn input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    viewport: Vec2,
    to_local: impl Fn(Pos2) -> Vec2,
    pointer: Option<Pos2>,
) -> bool {
    let ctx = response.ctx.clone();
    let (primary_down, shift, command, clicked) = ctx.input(|i| {
        (
            i.pointer.primary_down(),
            i.modifiers.shift,
            i.modifiers.command,
            i.pointer.primary_clicked(),
        )
    });
    let surface = ui.level.surface_hold;
    if let Some(drag) = ui.spline.drag {
        let alive = core.is_editing() && target(core) == Some(drag.target);
        if alive && let Some(p) = pointer {
            let (o, d) = screen_ray(cam, to_local(p), viewport);
            if let Some(pos) = drag_position(core, &drag, o, d, shift, surface) {
                apply(core, &drag, pos);
            }
        }
        if !alive || !primary_down {
            ui.spline.drag = None;
            if core.is_editing() {
                core.end_edit();
            }
        }
        return true;
    }
    if ui.drag.is_some() {
        return false;
    }
    let Some(t) = target(core) else {
        return false;
    };
    let id = t.id();
    let selected = selected_point(&ctx, id);
    let reach = POINT_PIXELS * ui.prefs.handle_scale;
    let press = ctx.input(|i| i.pointer.press_origin());
    let hover = pointer.and_then(|p| {
        hovered(
            core.active_world(),
            t,
            selected,
            cam,
            viewport,
            to_local(p),
            reach,
        )
    });
    if (response.drag_started_by(egui::PointerButton::Primary)
        || super::viewport::flicked(&ctx, ui, pointer))
        && let Some(p) = press.or(ui.view_tools.press_pos).or(pointer)
        && let Some((i, part, at)) = hovered(
            core.active_world(),
            t,
            selected,
            cam,
            viewport,
            to_local(p),
            reach,
        )
    {
        let (o, d) = screen_ray(cam, to_local(p), viewport);
        let grab = on_plane(o, d, at).map_or(Vec3::ZERO, |q| q - at);
        let name = core.active_world().name(id);
        core.begin_edit(&format!("Move point of {name}"));
        select_point(&ctx, id, Some(i));
        let drag = PointDrag {
            target: t,
            index: i,
            part,
            start: at,
            grab,
        };
        ui.spline.drag = Some(drag);
        if let Some(q) = pointer {
            let (o, d) = screen_ray(cam, to_local(q), viewport);
            if let Some(pos) = drag_position(core, &drag, o, d, shift, surface) {
                apply(core, &drag, pos);
            }
        }
        return true;
    }
    if clicked && response.hovered() {
        if let Some((i, _, _)) = hover {
            select_point(&ctx, id, Some(i));
            return true;
        }
        if command && let Some(p) = pointer {
            let (o, d) = screen_ray(cam, to_local(p), viewport);
            let mut skip = vec![id];
            if let Target::Spline(s) = t {
                skip.extend(followers_of(core.active_world(), s));
            }
            let Some(hit) = core.raycast_surface(o, d, &skip, true) else {
                ui.status("Ctrl+click on the ground or an object to add a point there");
                return true;
            };
            let after = selected.or_else(|| points(core.active_world(), t).len().checked_sub(1));
            let r = match t {
                Target::Spline(s) => core.spline_add_point(s, after, Some(hit.point)),
                Target::Patrol(s) => core.patrol_add_waypoint(s, after, hit.point),
            };
            if let Some(i) = ui.report(r, |i| format!("Added point {}", i + 1)) {
                select_point(&ctx, id, Some(i));
            }
            return true;
        }
    }
    hover.is_some()
}

/// The spline the path commands act on: the single selected entity's, or
/// the path its follower follows.
pub fn selected_spline(core: &EditorCore) -> Option<EntityId> {
    if core.selection.len() != 1 {
        return None;
    }
    let id = core.selection.primary()?;
    let world = core.active_world();
    if !world.contains(id) {
        return None;
    }
    if world.has::<Spline>(id) {
        return Some(id);
    }
    world
        .get::<PathFollower>(id)
        .map(|f| f.path)
        .filter(|p| world.contains(*p) && world.has::<Spline>(*p))
}

/// Runs the path commands ([`Command::SplineAddPoint`] and friends) on the
/// selection.
pub fn run(cmd: Command, ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    match cmd {
        Command::SplineAddPoint => {
            let Some(id) = selected_spline(core) else {
                ui.status("Select a path (an object with a Spline) to add points to it");
                return;
            };
            let after = selected_point(ctx, id);
            if let Some(i) = ui.report(core.spline_add_point(id, after, None), |i| {
                format!("Added point {} — drag it in the scene view", i + 1)
            }) {
                select_point(ctx, id, Some(i));
            }
        }
        Command::SplineDropToGround => {
            let Some(id) = selected_spline(core) else {
                ui.status("Select a path (an object with a Spline) first");
                return;
            };
            ui.report(core.spline_snap_to_ground(id, 0.0), |n| {
                format!("Dropped {n} point(s) onto the surface under them")
            });
        }
        Command::NewPathForSelection => {
            let Some(id) = core.selection.primary() else {
                ui.status("Select the object that should follow a path");
                return;
            };
            if let Some(path) = ui.report(core.new_path_for(id), |_| {
                "Created a path for it — drag its points in the scene view".to_string()
            }) {
                core.selection.set(Some(path));
                super::hierarchy::reveal(core.active_world(), ui, path);
            }
        }
        Command::PatrolAddWaypoint => {
            let Some(id) = core.selection.primary() else {
                ui.status("Select the agent that should patrol");
                return;
            };
            let world = core.active_world();
            let existing = world
                .get::<NavPatrol>(id)
                .map(|p| p.waypoints.clone())
                .unwrap_or_default();
            let after = selected_point(ctx, id).filter(|i| *i < existing.len());
            // A step on from the chosen (or last) waypoint, else in front of
            // the agent.
            let at = match after.or_else(|| existing.len().checked_sub(1)) {
                Some(i) => existing[i] + Vec3::new(3.0, 0.0, 0.0),
                None => {
                    let g = world.compute_global_transform(id).to_transform();
                    let fwd = g.rotation * Vec3::NEG_Z;
                    g.translation + Vec3::new(fwd.x, 0.0, fwd.z).normalize_or_zero() * 3.0
                }
            };
            if let Some(i) = ui.report(core.patrol_add_waypoint(id, after, at), |i| {
                format!("Added waypoint {} — drag it in the scene view", i + 1)
            }) {
                select_point(ctx, id, Some(i));
            }
        }
        _ => {}
    }
}

/// The world-space polyline of a spline entity's curve.
fn curve(world: &World, id: EntityId) -> Vec<Vec3> {
    splines::world_path(world, id)
        .map(|p| p.points().to_vec())
        .unwrap_or_default()
}

/// Draws every path faintly, the edited (or followed) one brightly with its
/// points and the selected point's handles, and a selected patrol's route.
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
    let line = |pts: &[Vec3], stroke: Stroke| {
        for w in pts.windows(2) {
            if let (Some(a), Some(b)) = (to_screen(w[0]), to_screen(w[1])) {
                painter.line_segment([a, b], stroke);
            }
        }
    };
    // Paths highlighted: the selected spline, the paths of selected
    // followers.
    let mut bright: Vec<EntityId> = Vec::new();
    for &id in core.selection.ids() {
        if !world.contains(id) {
            continue;
        }
        if world.has::<Spline>(id) {
            bright.push(id);
        }
        if let Some(f) = world.get::<PathFollower>(id)
            && world.contains(f.path)
        {
            bright.push(f.path);
        }
    }
    let inactive = world.inactive_entities();
    for id in world.entities() {
        if !world.has::<Spline>(id) || bright.contains(&id) || inactive.contains(&id) {
            continue;
        }
        line(&curve(world, id), Stroke::new(1.5, FAINT_COLOR));
    }
    for &id in &bright {
        line(&curve(world, id), Stroke::new(3.0, PATH_COLOR));
    }
    let Some(t) = target(core) else {
        return;
    };
    let id = t.id();
    let selected = selected_point(painter.ctx(), id);
    let color = match t {
        Target::Spline(_) => PATH_COLOR,
        Target::Patrol(_) => PATROL_COLOR,
    };
    let pts = points(world, t);
    if let Target::Patrol(_) = t {
        let mut route = pts.clone();
        if world
            .get::<NavPatrol>(id)
            .is_some_and(|p| p.mode == ember_runtime::core::PathMode::Loop)
            && let Some(first) = pts.first()
        {
            route.push(*first);
        }
        line(&route, Stroke::new(2.5, PATROL_COLOR));
    }
    let local_cursor = pointer.map(|p| Vec2::new(p.x - rect.min.x, p.y - rect.min.y));
    let reach = POINT_PIXELS * ui.prefs.handle_scale;
    let hover = ui.spline.drag.map(|d| (d.index, d.part)).or_else(|| {
        local_cursor
            .and_then(|c| hovered(world, t, selected, cam, size, c, reach))
            .map(|(i, part, _)| (i, part))
    });
    // The selected point's handles.
    if let (Target::Spline(s), Some(i)) = (t, selected)
        && let (Some((h_in, h_out)), Some(p)) = (world_handles(world, s, i), pts.get(i))
        && let Some(sp) = to_screen(*p)
    {
        for (part, h) in [(PointPart::In, h_in), (PointPart::Out, h_out)] {
            if (h - *p).length() < 1e-4 {
                continue;
            }
            if let Some(sh) = to_screen(h) {
                painter.line_segment([sp, sh], Stroke::new(1.5, Color32::WHITE));
                let on = hover == Some((i, part));
                painter.circle(
                    sh,
                    if on { 6.0 } else { 4.5 },
                    if on {
                        Color32::WHITE
                    } else {
                        Color32::LIGHT_GRAY
                    },
                    Stroke::new(1.0, Color32::BLACK),
                );
            }
        }
    }
    for (i, p) in pts.iter().enumerate() {
        let Some(s) = to_screen(*p) else {
            continue;
        };
        let on = hover.is_some_and(|(h, part)| h == i && part == PointPart::Point);
        let sel = selected == Some(i);
        let r = if on || sel { 8.0 } else { 6.0 } * ui.prefs.handle_scale;
        painter.circle(
            s,
            r,
            if sel { Color32::WHITE } else { color },
            Stroke::new(1.5, Color32::BLACK),
        );
        painter.text(
            s + egui::vec2(10.0, -10.0),
            Align2::LEFT_BOTTOM,
            format!("{}", i + 1),
            FontId::monospace(11.0),
            Color32::WHITE,
        );
    }
    let tip = if ui.spline.drag.is_some() {
        "Shift: up and down · hold S: onto surfaces"
    } else {
        "Drag points · Ctrl+click adds a point · Delete in the inspector"
    };
    if let Some(c) = local_cursor
        && hover.is_some()
    {
        painter.text(
            Pos2::new(c.x + rect.min.x + 14.0, c.y + rect.min.y + 14.0),
            Align2::LEFT_TOP,
            tip,
            FontId::proportional(12.0),
            Color32::WHITE,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rays_meet_the_drag_planes() {
        let o = Vec3::new(0.0, 10.0, 0.0);
        let p = on_plane(
            o,
            Vec3::new(0.0, -1.0, 1.0).normalize(),
            Vec3::new(5.0, 2.0, 0.0),
        )
        .unwrap();
        assert!((p - Vec3::new(0.0, 2.0, 8.0)).length() < 1e-4);
        // Looking along the plane, or away from it: nothing.
        assert!(on_plane(o, Vec3::X, Vec3::ZERO).is_none());
        assert!(on_plane(o, Vec3::Y, Vec3::ZERO).is_none());
        let v = on_vertical(Vec3::new(-5.0, 3.0, 0.0), Vec3::X, Vec3::ZERO).unwrap();
        assert!((v - Vec3::new(0.0, 3.0, 0.0)).length() < 1e-4);
    }
}
