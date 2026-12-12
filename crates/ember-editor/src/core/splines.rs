//! Editing splines, path followers and patrols (see `ember_core::spline`):
//! creating a path, adding, moving and removing its points, dropping them
//! onto the ground, and giving an object a path to follow or waypoints to
//! patrol. The scene view's point handles, the inspector and the `spline.*`
//! / `path.*` / `patrol.*` RPC methods all call these, so every operation is
//! one undo step with the same rules everywhere.
//!
//! Positions cross this API in world space; the component stores spline
//! points in its entity's local space (so moving the path moves its points),
//! patrol waypoints in world space.

use ember_runtime::core::glam::{Affine3A, Vec3};
use ember_runtime::core::spline::{MAX_SPLINE_POINTS, SplinePath};
use ember_runtime::core::{
    EntityId, NavAgent, NavPatrol, PathFollower, Spline, SplinePoint, TangentMode, Transform, World,
};

use super::{EditorCore, EditorResult, invalid};

/// Most waypoints a patrol holds.
pub const MAX_WAYPOINTS: usize = 256;

/// How far above a point the ground search starts (m), so points just
/// under a floor still find it.
const GROUND_REACH: f32 = 2.0;

/// The world matrix of `id` (identity when it has no transform).
fn matrix(world: &World, id: EntityId) -> Affine3A {
    world.compute_global_transform(id).0
}

/// `p` (world) in the local space of `id`; an error for a degenerate
/// (zero-scale) transform.
fn local_point(world: &World, id: EntityId, p: Vec3) -> EditorResult<Vec3> {
    let local = matrix(world, id).inverse().transform_point3(p);
    if local.is_finite() && p.is_finite() {
        Ok(local)
    } else {
        Err(invalid(format!(
            "cannot place a point on {}: the position or its scale is not usable",
            world.name(id)
        )))
    }
}

fn spline_of(world: &World, id: EntityId) -> EditorResult<Spline> {
    if !world.contains(id) {
        return Err(invalid(format!("entity {id} does not exist")));
    }
    world
        .get::<Spline>(id)
        .map(|s| (*s).clone())
        .ok_or_else(|| invalid(format!("{} has no spline", world.name(id))))
}

/// The world-space positions of a spline's points.
pub fn world_points(world: &World, id: EntityId) -> Vec<Vec3> {
    let m = matrix(world, id);
    world
        .get::<Spline>(id)
        .map(|s| {
            s.points
                .iter()
                .map(|p| m.transform_point3(p.position))
                .collect()
        })
        .unwrap_or_default()
}

/// The world-space `(in, out)` handle tips of point `i` (absolute
/// positions), as the curve uses them.
pub fn world_handles(world: &World, id: EntityId, i: usize) -> Option<(Vec3, Vec3)> {
    let s = world.get::<Spline>(id)?;
    let (h_in, h_out) = s.handles(i)?;
    let p = s.points[i].position;
    let m = matrix(world, id);
    Some((m.transform_point3(p + h_in), m.transform_point3(p + h_out)))
}

/// The spline of `id` baked in world space (`None` without one).
pub fn world_path(world: &World, id: EntityId) -> Option<SplinePath> {
    let s = world.get::<Spline>(id)?;
    Some(s.bake_transformed(matrix(world, id)))
}

/// Which handle of a point a drag moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointPart {
    /// The point itself.
    Point,
    /// Its in handle.
    In,
    /// Its out handle.
    Out,
}

/// Sets point `i` (or one of its handles) of `id`'s spline to the world
/// position `p`, without recording undo (the caller wraps a drag in
/// [`EditorCore::begin_edit`]). Moving a handle of a smooth point turns it
/// into mirrored handles, the way dragging a Bézier handle in any drawing
/// tool does; a mirrored point keeps its handles opposite.
pub fn set_point_in(
    world: &mut World,
    id: EntityId,
    i: usize,
    part: PointPart,
    p: Vec3,
) -> EditorResult<()> {
    let local = local_point(world, id, p)?;
    let mut s = world
        .get_mut::<Spline>(id)
        .ok_or_else(|| invalid("the entity has no spline"))?;
    let n = s.points.len();
    let (h_in, h_out) = s
        .handles(i)
        .ok_or_else(|| invalid(format!("point {i} is out of range (the spline has {n})")))?;
    let point = &mut s.points[i];
    match part {
        PointPart::Point => point.position = local,
        PointPart::In | PointPart::Out => {
            let offset = local - point.position;
            if point.mode == TangentMode::Auto || point.mode == TangentMode::Linear {
                point.tangent_in = h_in;
                point.tangent_out = h_out;
                point.mode = TangentMode::Mirrored;
            }
            match (part, point.mode) {
                (PointPart::Out, TangentMode::Mirrored) => point.tangent_out = offset,
                (PointPart::In, TangentMode::Mirrored) => point.tangent_out = -offset,
                (PointPart::Out, _) => point.tangent_out = offset,
                _ => point.tangent_in = offset,
            }
        }
    }
    Ok(())
}

impl EditorCore {
    /// Creates a path (an entity with a spline) at `at`: `points` (world
    /// space) when given, else a gentle three-point curve. Selects nothing;
    /// one undo step. Returns the new entity.
    pub fn create_path(
        &mut self,
        name: &str,
        at: Vec3,
        points: Option<&[Vec3]>,
        closed: bool,
        parent: Option<EntityId>,
    ) -> EditorResult<EntityId> {
        if !at.is_finite() {
            return Err(invalid("the path's position must be finite"));
        }
        if let Some(pts) = points {
            if pts.len() > MAX_SPLINE_POINTS {
                return Err(invalid(format!(
                    "a spline holds at most {MAX_SPLINE_POINTS} points"
                )));
            }
            if pts.iter().any(|p| !p.is_finite()) {
                return Err(invalid("spline points must be finite"));
            }
        }
        let name = if name.trim().is_empty() { "Path" } else { name };
        self.edit(&format!("Create {name}"), |w, _| {
            if let Some(p) = parent
                && !w.contains(p)
            {
                return Err(invalid(format!("parent {p} does not exist")));
            }
            let e = w.spawn_named(name);
            // Placed at `at` in the world, whatever the parent.
            let local_at = match parent {
                Some(p) => matrix(w, p).inverse().transform_point3(at),
                None => at,
            };
            w.insert(e, Transform::from_translation(local_at))
                .map_err(|e| invalid(e.to_string()))?;
            if let Some(p) = parent {
                w.set_parent(e, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            w.update_global_transforms();
            let spline = match points {
                Some(pts) => {
                    let mut local = Vec::with_capacity(pts.len());
                    for p in pts {
                        local.push(local_point(w, e, *p)?);
                    }
                    Spline::through(local, closed)
                }
                None => Spline {
                    closed,
                    ..Spline::default()
                },
            };
            w.insert(e, spline).map_err(|e| invalid(e.to_string()))?;
            Ok(e)
        })
    }

    /// Adds a point to `id`'s spline after point `after` (the end when
    /// `None`): at the world position `at` when given, else halfway along
    /// the next segment or one step past the end. One undo step; returns the
    /// new point's index.
    pub fn spline_add_point(
        &mut self,
        id: EntityId,
        after: Option<usize>,
        at: Option<Vec3>,
    ) -> EditorResult<usize> {
        let s = spline_of(self.active_world(), id)?;
        if s.points.len() >= MAX_SPLINE_POINTS {
            return Err(invalid(format!(
                "a spline holds at most {MAX_SPLINE_POINTS} points"
            )));
        }
        let local = at
            .map(|p| local_point(self.active_world(), id, p))
            .transpose()?;
        let name = self.active_world().name(id);
        self.edit(&format!("Add point to {name}"), |w, _| {
            let mut s = w
                .get_mut::<Spline>(id)
                .ok_or_else(|| invalid("the entity has no spline"))?;
            let i = match local {
                Some(p) => {
                    let i = after.map_or(s.points.len(), |a| (a + 1).min(s.points.len()));
                    s.points.insert(i, SplinePoint::new(p));
                    i
                }
                None => s.insert_after(after),
            };
            Ok(i)
        })
    }

    /// Moves point `i` of `id`'s spline (or one of its handles) to the world
    /// position `p`. One undo step.
    pub fn spline_move_point(
        &mut self,
        id: EntityId,
        i: usize,
        part: PointPart,
        p: Vec3,
    ) -> EditorResult<()> {
        spline_of(self.active_world(), id)?;
        let name = self.active_world().name(id);
        self.edit(&format!("Move point of {name}"), |w, _| {
            set_point_in(w, id, i, part, p)
        })
    }

    /// Removes point `i` of `id`'s spline. One undo step.
    pub fn spline_remove_point(&mut self, id: EntityId, i: usize) -> EditorResult<()> {
        let s = spline_of(self.active_world(), id)?;
        if i >= s.points.len() {
            return Err(invalid(format!(
                "point {i} is out of range (the spline has {})",
                s.points.len()
            )));
        }
        let name = self.active_world().name(id);
        self.edit(&format!("Remove point of {name}"), |w, _| {
            if let Some(mut s) = w.get_mut::<Spline>(id) {
                s.points.remove(i);
            }
            Ok(())
        })
    }

    /// Drops every point of `id`'s spline onto the surface under it (meshes,
    /// else the ground plane), `height` metres above it, keeping points with
    /// nothing under them. One undo step; returns how many points moved.
    pub fn spline_snap_to_ground(&mut self, id: EntityId, height: f32) -> EditorResult<usize> {
        if !height.is_finite() {
            return Err(invalid("the height above the ground must be finite"));
        }
        spline_of(self.active_world(), id)?;
        let points = world_points(self.active_world(), id);
        let followers: Vec<EntityId> = followers_of(self.active_world(), id);
        let mut skip = vec![id];
        skip.extend(followers);
        let mut moved = Vec::new();
        for (i, p) in points.iter().enumerate() {
            let hit = self.raycast_surface(*p + Vec3::Y * GROUND_REACH, Vec3::NEG_Y, &skip, true);
            if let Some(h) = hit {
                let target = h.point + Vec3::Y * height;
                if (target - *p).length() > 1e-5 {
                    moved.push((i, target));
                }
            }
        }
        let name = self.active_world().name(id);
        let count = moved.len();
        self.edit(&format!("Drop points of {name} to the ground"), |w, _| {
            for (i, p) in &moved {
                set_point_in(w, id, *i, PointPart::Point, *p)?;
            }
            Ok(())
        })?;
        Ok(count)
    }

    /// Makes `id` follow `path`'s spline: adds a path follower (or points
    /// its existing one at `path`). One undo step.
    pub fn follow_path(&mut self, id: EntityId, path: EntityId) -> EditorResult<()> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        spline_of(world, path)?;
        if id == path {
            return Err(invalid(
                "an object cannot follow its own spline: put the spline on another entity",
            ));
        }
        let name = world.name(id);
        self.edit(&format!("{name} follows a path"), |w, _| {
            if let Some(mut f) = w.get_mut::<PathFollower>(id) {
                f.path = path;
                return Ok(());
            }
            w.insert(
                id,
                PathFollower {
                    path,
                    ..PathFollower::default()
                },
            )
            .map_err(|e| invalid(e.to_string()))
        })
    }

    /// Creates a path starting where `id` stands and makes `id` follow it:
    /// the inspector's "New path" on a follower without one. As one undo
    /// step; returns the path.
    pub fn new_path_for(&mut self, id: EntityId) -> EditorResult<EntityId> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let g = world.compute_global_transform(id).to_transform();
        let start = g.translation;
        // Ahead of the object (-Z), on its level.
        let mut fwd = g.rotation * Vec3::NEG_Z;
        fwd.y = 0.0;
        let fwd = fwd.try_normalize().unwrap_or(Vec3::NEG_Z);
        let side = fwd.cross(Vec3::Y);
        let points = [start, start + fwd * 4.0 + side * 2.0, start + fwd * 8.0];
        let name = format!("{} Path", world.name(id));
        let parent = world.parent(id);
        self.as_one_step(|core| {
            let path = core.create_path(&name, start, Some(&points), false, parent)?;
            core.follow_path(id, path)?;
            Ok(path)
        })
    }

    /// Adds a waypoint at `at` (world) to `id`'s patrol after waypoint
    /// `after` (the end when `None`), adding the patrol (and a nav agent)
    /// when it has none. One undo step; returns the waypoint's index.
    pub fn patrol_add_waypoint(
        &mut self,
        id: EntityId,
        after: Option<usize>,
        at: Vec3,
    ) -> EditorResult<usize> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        if !at.is_finite() {
            return Err(invalid("the waypoint must be finite"));
        }
        let count = world.get::<NavPatrol>(id).map_or(0, |p| p.waypoints.len());
        if count >= MAX_WAYPOINTS {
            return Err(invalid(format!(
                "a patrol holds at most {MAX_WAYPOINTS} waypoints"
            )));
        }
        let name = world.name(id);
        self.edit(&format!("Add waypoint to {name}"), |w, _| {
            if !w.has::<NavAgent>(id) {
                w.insert(id, NavAgent::default())
                    .map_err(|e| invalid(e.to_string()))?;
            }
            if !w.has::<NavPatrol>(id) {
                w.insert(id, NavPatrol::default())
                    .map_err(|e| invalid(e.to_string()))?;
            }
            let mut p = w
                .get_mut::<NavPatrol>(id)
                .ok_or_else(|| invalid("the patrol could not be added"))?;
            let i = after.map_or(p.waypoints.len(), |a| (a + 1).min(p.waypoints.len()));
            p.waypoints.insert(i, at);
            Ok(i)
        })
    }

    /// Moves waypoint `i` of `id`'s patrol to `at` (world). One undo step.
    pub fn patrol_move_waypoint(&mut self, id: EntityId, i: usize, at: Vec3) -> EditorResult<()> {
        if !at.is_finite() {
            return Err(invalid("the waypoint must be finite"));
        }
        let name = self.active_world().name(id);
        self.edit(&format!("Move waypoint of {name}"), |w, _| {
            let mut p = w
                .get_mut::<NavPatrol>(id)
                .ok_or_else(|| invalid(format!("entity {id} has no patrol")))?;
            let n = p.waypoints.len();
            let slot = p.waypoints.get_mut(i).ok_or_else(|| {
                invalid(format!("waypoint {i} is out of range (the patrol has {n})"))
            })?;
            *slot = at;
            Ok(())
        })
    }

    /// Removes waypoint `i` of `id`'s patrol. One undo step.
    pub fn patrol_remove_waypoint(&mut self, id: EntityId, i: usize) -> EditorResult<()> {
        let name = self.active_world().name(id);
        self.edit(&format!("Remove waypoint of {name}"), |w, _| {
            let mut p = w
                .get_mut::<NavPatrol>(id)
                .ok_or_else(|| invalid(format!("entity {id} has no patrol")))?;
            if i >= p.waypoints.len() {
                return Err(invalid(format!(
                    "waypoint {i} is out of range (the patrol has {})",
                    p.waypoints.len()
                )));
            }
            p.waypoints.remove(i);
            Ok(())
        })
    }
}

/// The entities whose path follower uses `path`, ascending.
pub fn followers_of(world: &World, path: EntityId) -> Vec<EntityId> {
    let mut out: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|e| {
            world
                .get::<PathFollower>(*e)
                .is_some_and(|f| f.path == path)
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    #[test]
    fn creating_a_path_and_editing_its_points_are_undo_steps() {
        let (_dir, mut c) = project();
        let pts = [Vec3::new(1.0, 0.0, 0.0), Vec3::new(5.0, 0.0, 0.0)];
        let path = c
            .create_path("Track", Vec3::new(1.0, 0.0, 0.0), Some(&pts), false, None)
            .unwrap();
        // Stored locally, read back in world space.
        assert_eq!(
            c.world.get::<Spline>(path).unwrap().points[1].position,
            Vec3::new(4.0, 0.0, 0.0)
        );
        assert_eq!(world_points(&c.world, path), pts.to_vec());
        let i = c
            .spline_add_point(path, None, Some(Vec3::new(9.0, 0.0, 2.0)))
            .unwrap();
        assert_eq!(i, 2);
        let i = c.spline_add_point(path, Some(0), None).unwrap();
        assert_eq!(i, 1);
        let mid = world_points(&c.world, path)[1];
        // Halfway along the (gently curving) first segment.
        assert!((mid - Vec3::new(3.0, 0.0, 0.0)).length() < 0.2, "{mid}");
        c.spline_move_point(path, 3, PointPart::Point, Vec3::new(9.0, 1.0, 4.0))
            .unwrap();
        assert_eq!(world_points(&c.world, path)[3], Vec3::new(9.0, 1.0, 4.0));
        c.spline_remove_point(path, 1).unwrap();
        assert_eq!(world_points(&c.world, path).len(), 3);
        for _ in 0..4 {
            c.undo().unwrap();
        }
        assert_eq!(world_points(&c.world, path), pts.to_vec());
        c.undo().unwrap();
        assert!(!c.world.contains(path));
    }

    #[test]
    fn dragging_a_smooth_handle_mirrors_it() {
        let (_dir, mut c) = project();
        let pts = [
            Vec3::ZERO,
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(8.0, 0.0, 0.0),
        ];
        let path = c
            .create_path("P", Vec3::ZERO, Some(&pts), false, None)
            .unwrap();
        c.spline_move_point(path, 1, PointPart::Out, Vec3::new(5.0, 0.0, 1.0))
            .unwrap();
        let s = c.world.get::<Spline>(path).unwrap().clone();
        assert_eq!(s.points[1].mode, TangentMode::Mirrored);
        assert_eq!(
            s.handles(1),
            Some((Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 0.0, 1.0)))
        );
        let (h_in, _) = world_handles(&c.world, path, 1).unwrap();
        assert!((h_in - Vec3::new(3.0, 0.0, -1.0)).length() < 1e-5);
    }

    #[test]
    fn bad_requests_are_errors() {
        let (_dir, mut c) = project();
        let path = c.create_path("P", Vec3::ZERO, None, false, None).unwrap();
        assert!(c.spline_remove_point(path, 9).is_err());
        assert!(
            c.spline_move_point(path, 9, PointPart::Point, Vec3::ZERO)
                .is_err()
        );
        assert!(
            c.spline_add_point(path, None, Some(Vec3::splat(f32::NAN)))
                .is_err()
        );
        assert!(c.follow_path(path, path).is_err());
        let plain = c.create_entity("Plain", None, None).unwrap();
        assert!(c.spline_add_point(plain, None, None).is_err());
        assert!(c.follow_path(plain, plain).is_err());
        assert!(
            c.create_path("P", Vec3::splat(f32::INFINITY), None, false, None)
                .is_err()
        );
        assert!(c.patrol_remove_waypoint(plain, 0).is_err());
    }

    #[test]
    fn points_drop_onto_the_ground() {
        let (_dir, mut c) = project();
        // Away from the new scene's objects: over the ground plane.
        let pts = [Vec3::new(40.0, 1.5, 40.0), Vec3::new(44.0, -0.5, 40.0)];
        let path = c
            .create_path("P", Vec3::ZERO, Some(&pts), false, None)
            .unwrap();
        let moved = c.spline_snap_to_ground(path, 0.25).unwrap();
        assert_eq!(moved, 2);
        let after = world_points(&c.world, path);
        assert!(after.iter().all(|p| (p.y - 0.25).abs() < 1e-4), "{after:?}");
        assert!(c.spline_snap_to_ground(path, f32::NAN).is_err());
    }

    #[test]
    fn a_new_path_for_an_object_is_followed_in_one_step() {
        let (_dir, mut c) = project();
        let cart = c.create_entity("Cart", None, None).unwrap();
        let steps = c.history.undo_len();
        let path = c.new_path_for(cart).unwrap();
        assert_eq!(c.history.undo_len(), steps + 1);
        assert_eq!(c.world.get::<PathFollower>(cart).unwrap().path, path);
        assert_eq!(followers_of(&c.world, path), vec![cart]);
        assert_eq!(c.world.name(path), "Cart Path");
        c.undo().unwrap();
        assert!(!c.world.contains(path));
        assert!(!c.world.has::<PathFollower>(cart));
    }

    #[test]
    fn waypoints_are_added_moved_and_removed() {
        let (_dir, mut c) = project();
        let guard = c.create_entity("Guard", None, None).unwrap();
        assert_eq!(c.patrol_add_waypoint(guard, None, Vec3::X).unwrap(), 0);
        // Adding the first waypoint gave it what it needs to walk.
        assert!(c.world.has::<NavAgent>(guard));
        assert_eq!(c.patrol_add_waypoint(guard, None, Vec3::Z).unwrap(), 1);
        assert_eq!(c.patrol_add_waypoint(guard, Some(0), Vec3::Y).unwrap(), 1);
        c.patrol_move_waypoint(guard, 2, Vec3::NEG_Z).unwrap();
        c.patrol_remove_waypoint(guard, 0).unwrap();
        assert_eq!(
            c.world.get::<NavPatrol>(guard).unwrap().waypoints,
            vec![Vec3::Y, Vec3::NEG_Z]
        );
        assert!(c.patrol_move_waypoint(guard, 5, Vec3::ZERO).is_err());
        assert!(
            c.patrol_add_waypoint(guard, None, Vec3::splat(f32::NAN))
                .is_err()
        );
    }
}
