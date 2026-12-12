//! The no-code movers of a running game: [`PathFollower`]s move along
//! [`Spline`]s and [`NavPatrol`]s walk nav agents from waypoint to waypoint
//! (see `ember_core::spline` for why they exist).
//!
//! **When.** Every fixed step, right after `on_fixed_update` and before the
//! nav agents and the physics step, the way a script moving a platform in
//! `on_fixed_update` would: a kinematic platform on a path carries whoever
//! stands on it, and a patrol's new destination is planned in the same
//! step. Arrivals reported by the navigation step advance the patrols.
//!
//! **How followers move.** Distance along the curve advances at the
//! follower's speed (eased near the ends of an open route). An entity with a
//! character controller walks towards that point through the controller, so
//! it collides, climbs steps and an animator's speed driver sees it walk; it
//! catches up at no more than twice its speed when it was held back. Every
//! other entity is placed on the curve. Facing turns round the vertical
//! (`upright`) or follows slopes too.
//!
//! **Caching.** A spline is baked into world space once and rebaked only when
//! its points or its entity's transform change. A path that is a descendant
//! of its own follower (it would move with it, forever) is baked once and
//! frozen where it was, with a console warning. Patrol routes are resolved
//! when the patrol starts, so markers parented to the guard stay put too.
//!
//! Everything iterates entities in ascending id order.

use std::collections::BTreeMap;

use ember_core::glam::{Affine3A, Mat3, Quat, Vec3};
use ember_core::spline::next_waypoint;
use ember_core::world::Uid;
use ember_core::{
    CharacterController, Collider, EntityId, NavAgent, NavPatrol, PathFollower, PathMode, Spline,
    SplinePath, Transform, World,
};

use crate::state::GameState;

/// Name of the hook called on a follower's entity when a `Once` route ends.
pub const PATH_END_HOOK: &str = "on_path_end";

/// Slowest fraction of its speed an easing follower moves at, so it never
/// stalls short of the end.
const MIN_EASE: f32 = 0.15;

/// Where a follower is along its path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FollowerState {
    /// The path entity it follows (a change restarts it).
    pub path: EntityId,
    /// Distance along the path (m).
    pub distance: f32,
    /// Travelling towards the end (`false`: back towards the start).
    pub forward: bool,
    /// Seconds left to wait at an end.
    pub wait: f32,
    /// Moving (not paused or finished).
    pub playing: bool,
    /// Reached the end of a `Once` route.
    pub finished: bool,
}

/// Where a patrol is along its waypoints.
#[derive(Clone, Debug, PartialEq)]
pub struct PatrolState {
    /// The route resolved when the patrol started (world space).
    pub points: Vec<Vec3>,
    /// The waypoint it walks to or waits at.
    pub index: usize,
    /// `+1` along the route, `-1` back (ping-pong).
    dir: i32,
    /// Seconds left to wait at the current waypoint.
    wait: f32,
    /// Walking towards `index` (a destination is set).
    moving: bool,
    /// Patrolling (not stopped or finished).
    pub playing: bool,
    /// The last waypoint of a `Once` route was reached.
    pub finished: bool,
}

#[derive(Debug)]
struct CachedPath {
    spline: Spline,
    matrix: Affine3A,
    path: SplinePath,
    frozen: bool,
}

/// State of every follower and patrol, and the baked paths.
#[derive(Debug, Default)]
pub struct Paths {
    followers: BTreeMap<EntityId, FollowerState>,
    patrols: BTreeMap<EntityId, PatrolState>,
    cache: BTreeMap<EntityId, CachedPath>,
    warned: std::collections::BTreeSet<EntityId>,
    /// Patrols a script started, picked up at the next step.
    pending_starts: Vec<EntityId>,
}

impl Paths {
    /// The state of a follower (`None` before its first step).
    pub fn follower(&self, id: EntityId) -> Option<&FollowerState> {
        self.followers.get(&id)
    }

    /// The state of a patrol (`None` before its first step).
    pub fn patrol(&self, id: EntityId) -> Option<&PatrolState> {
        self.patrols.get(&id)
    }

    /// The world-space path of the spline on `id`, baked if needed (`None`
    /// when it has no spline).
    pub fn path_of(&mut self, world: &World, id: EntityId) -> Option<&SplinePath> {
        self.bake(world, id, false)
    }

    fn bake(&mut self, world: &World, id: EntityId, freeze: bool) -> Option<&SplinePath> {
        let Some(spline) = world.get::<Spline>(id).map(|s| (*s).clone()) else {
            self.cache.remove(&id);
            return None;
        };
        let matrix = world.compute_global_transform(id).0;
        let stale = match self.cache.get(&id) {
            Some(c) if c.frozen => false,
            Some(c) => c.spline != spline || c.matrix != matrix,
            None => true,
        };
        if stale {
            let path = spline.bake_transformed(matrix);
            self.cache.insert(
                id,
                CachedPath {
                    spline,
                    matrix,
                    path,
                    frozen: freeze,
                },
            );
        }
        self.cache.get(&id).map(|c| &c.path)
    }

    /// Starts (or restarts) `id` following `path` from `distance`.
    pub fn follow(&mut self, id: EntityId, path: EntityId, distance: f32) {
        self.followers.insert(
            id,
            FollowerState {
                path,
                distance,
                forward: true,
                wait: 0.0,
                playing: true,
                finished: false,
            },
        );
    }

    /// Pauses or resumes a follower; resuming a finished one starts it over.
    /// Returns `false` when it has no state yet.
    pub fn set_following(&mut self, id: EntityId, playing: bool) -> bool {
        let Some(f) = self.followers.get_mut(&id) else {
            return false;
        };
        if playing && f.finished {
            f.finished = false;
            f.forward = !f.forward;
        }
        f.playing = playing;
        true
    }

    /// Moves a follower to `distance` along its path (taking effect at the
    /// next step). Returns `false` when it has no state yet.
    pub fn set_distance(&mut self, id: EntityId, distance: f32) -> bool {
        match self.followers.get_mut(&id) {
            Some(f) => {
                f.distance = distance;
                f.finished = false;
                true
            }
            None => false,
        }
    }
}

/// Clears every follower and patrol at play start.
pub fn start(state: &mut GameState) {
    state.paths = Paths::default();
}

/// Moves the followers and steps the patrols (see the module docs).
/// Returns the followers whose `Once` route ended this step.
pub fn fixed_update(state: &mut GameState, dt: f64) -> Vec<EntityId> {
    let dt = dt as f32;
    if !(dt.is_finite() && dt > 0.0) {
        return Vec::new();
    }
    let ended = step_followers(state, dt);
    step_patrols(state, dt);
    ended
}

fn step_followers(state: &mut GameState, dt: f32) -> Vec<EntityId> {
    let mut followers: Vec<(EntityId, PathFollower)> = state
        .world
        .ecs()
        .query::<(&Uid, &PathFollower)>()
        .iter()
        .map(|(u, f)| (u.0, *f))
        .collect();
    followers.sort_by_key(|(id, _)| *id);
    let live: Vec<EntityId> = followers.iter().map(|(id, _)| *id).collect();
    state
        .paths
        .followers
        .retain(|id, _| live.binary_search(id).is_ok());
    let mut ended = Vec::new();
    for (id, f) in followers {
        if !state.is_alive(id) || !state.world.is_active(id) {
            continue;
        }
        if let Some(e) = follow_step(state, id, &f, dt) {
            ended.push(e);
        }
    }
    ended
}

/// One follower's step; `Some(id)` when its `Once` route ended.
fn follow_step(state: &mut GameState, id: EntityId, f: &PathFollower, dt: f32) -> Option<EntityId> {
    let path_id = f.path;
    if !path_id.is_valid() || !state.world.contains(path_id) || !state.world.has::<Spline>(path_id)
    {
        if state.paths.warned.insert(id) {
            let name = state.world.name(id);
            state.log.warn(
                "paths",
                format!(
                    "{name} (entity {id}) has a path follower without a path: pick an entity with a spline in its Path field"
                ),
            );
        }
        return None;
    }
    let frozen = is_under(&state.world, path_id, id);
    if frozen
        && !state.paths.cache.get(&path_id).is_some_and(|c| c.frozen)
        && state.paths.warned.insert(id)
    {
        let name = state.world.name(id);
        state.log.warn(
            "paths",
            format!(
                "{name} (entity {id}) follows a path parented under itself; the path stays where it was when the game started (move it out from under the follower)"
            ),
        );
    }
    let path = state.paths.bake(&state.world, path_id, frozen)?.clone();
    if path.is_empty() {
        return None;
    }
    // First step (or a new path): start where the component says.
    let st = match state.paths.followers.get(&id) {
        Some(s) if s.path == path_id => *s,
        _ => FollowerState {
            path: path_id,
            distance: f.start_distance,
            forward: true,
            wait: 0.0,
            playing: f.play_on_start,
            finished: false,
        },
    };
    let len = path.length();
    let mut st = st;
    let mut ended = false;
    let mut jumped = false;
    if st.playing && len > 0.0 {
        if st.wait > 0.0 {
            st.wait -= dt;
        } else {
            let speed = if f.speed.is_finite() {
                f.speed.max(0.0)
            } else {
                0.0
            };
            let d = path.wrap(st.distance);
            let ease = if f.ease_distance.is_finite() && f.ease_distance > 0.0 && !path.is_closed()
            {
                let edge = if st.forward { len - d } else { d };
                let x = (edge / f.ease_distance).clamp(0.0, 1.0);
                (x * x * (3.0 - 2.0 * x)).max(MIN_EASE)
            } else {
                1.0
            };
            let step = speed * ease * dt;
            let mut next = if st.forward { d + step } else { d - step };
            let wait = if f.wait_at_ends.is_finite() {
                f.wait_at_ends.max(0.0)
            } else {
                0.0
            };
            if path.is_closed() {
                // Round and round; `Once` stops after one lap.
                let lap_done = if st.forward { next >= len } else { next <= 0.0 };
                if lap_done && f.mode == PathMode::Once {
                    next = if st.forward { len } else { 0.0 };
                    st.finished = true;
                    st.playing = false;
                    ended = true;
                } else if lap_done && f.mode == PathMode::PingPong {
                    next = if st.forward { len } else { 0.0 };
                    st.forward = !st.forward;
                    st.wait = wait;
                } else {
                    next = next.rem_euclid(len);
                }
            } else if next >= len || next <= 0.0 {
                let at_far_end = next >= len;
                next = next.clamp(0.0, len);
                match f.mode {
                    PathMode::Once => {
                        st.finished = true;
                        st.playing = false;
                        ended = true;
                    }
                    PathMode::Loop => {
                        // Back to where the route starts.
                        next = if st.forward { 0.0 } else { len };
                        jumped = true;
                        st.wait = wait;
                    }
                    PathMode::PingPong => {
                        st.forward = !at_far_end;
                        st.wait = wait;
                    }
                }
            }
            st.distance = next;
        }
    }
    state.paths.followers.insert(id, st);
    let target = path.point_at(st.distance);
    let mut dir = path.direction_at(st.distance);
    if !st.forward {
        dir = -dir;
    }
    place(state, id, f, target, dir, dt, jumped);
    ended.then_some(id)
}

/// Whether `id` is a descendant of `ancestor`.
fn is_under(world: &World, id: EntityId, ancestor: EntityId) -> bool {
    let mut cur = world.parent(id);
    let mut hops = 0;
    while let Some(p) = cur {
        if p == ancestor {
            return true;
        }
        hops += 1;
        if hops > 4096 {
            return false;
        }
        cur = world.parent(p);
    }
    false
}

/// Moves a follower's entity to `target` and turns it along `dir`.
fn place(
    state: &mut GameState,
    id: EntityId,
    f: &PathFollower,
    target: Vec3,
    dir: Vec3,
    dt: f32,
    jumped: bool,
) {
    let current = state.world.compute_global_transform(id).translation();
    let walker = state.world.has::<CharacterController>(id) && state.world.has::<Collider>(id);
    if walker && !jumped {
        // Walk there through the controller (horizontally: the controller
        // keeps it on the ground), catching up at most twice as fast.
        let mut v = (target - current) / dt;
        v.y = 0.0;
        let speed = if f.speed.is_finite() {
            f.speed.abs()
        } else {
            0.0
        };
        let cap = (speed * 2.0).max(0.5);
        if v.length() > cap {
            v = v.normalize_or_zero() * cap;
        }
        if state
            .physics
            .move_character(&mut state.world, id, v, dt)
            .is_err()
        {
            crate::navigation::set_world_position(&mut state.world, id, target);
        }
    } else {
        crate::navigation::set_world_position(&mut state.world, id, target);
    }
    if f.face_direction {
        face(&mut state.world, id, dir, f.upright, f.turn_speed, dt);
    }
}

/// Turns `id` so -Z points along `dir` (yaw only when `upright`), at most
/// `turn_speed` degrees/s (0: at once). Rotations are set in world space and
/// converted to the parent's.
fn face(world: &mut World, id: EntityId, dir: Vec3, upright: bool, turn_speed: f32, dt: f32) {
    let flat = Vec3::new(dir.x, 0.0, dir.z);
    let look = if upright { flat } else { dir };
    let Some(fwd) = look.try_normalize() else {
        return;
    };
    let want = if upright || flat.length_squared() < 1e-6 && fwd.y.abs() > 0.999 {
        Quat::from_rotation_y((-fwd.x).atan2(-fwd.z))
    } else {
        let right = fwd.cross(Vec3::Y).normalize_or_zero();
        let up = right.cross(fwd);
        Quat::from_mat3(&Mat3::from_cols(right, up, -fwd)).normalize()
    };
    let parent = world
        .parent(id)
        .map(|p| world.compute_global_transform(p).0)
        .unwrap_or(Affine3A::IDENTITY);
    let (_, parent_rot, _) = parent.to_scale_rotation_translation();
    let Some(mut t) = world.get_mut::<Transform>(id) else {
        return;
    };
    let current = parent_rot * t.rotation;
    let world_rot = if turn_speed.is_finite() && turn_speed > 0.0 {
        let max = turn_speed.to_radians() * dt;
        let angle = current.angle_between(want);
        if angle <= max || angle <= 1e-6 {
            want
        } else {
            current.slerp(want, max / angle)
        }
    } else {
        want
    };
    let local = (parent_rot.inverse() * world_rot).normalize();
    if local.is_finite() {
        t.rotation = local;
    }
}

/// The waypoints of a patrol: its route entity's spline knots or children,
/// else its own list (world space, finite only).
pub fn patrol_points(world: &World, p: &NavPatrol) -> Vec<Vec3> {
    let points: Vec<Vec3> = if p.route.is_valid() && world.contains(p.route) {
        if let Some(s) = world.get::<Spline>(p.route) {
            let m = world.compute_global_transform(p.route).0;
            s.points
                .iter()
                .map(|k| m.transform_point3(k.position))
                .collect()
        } else {
            world
                .children_ordered(p.route)
                .into_iter()
                .filter(|c| world.is_active(*c))
                .map(|c| world.compute_global_transform(c).translation())
                .collect()
        }
    } else {
        p.waypoints.clone()
    };
    points.into_iter().filter(|v| v.is_finite()).collect()
}

fn step_patrols(state: &mut GameState, dt: f32) {
    let mut patrols: Vec<(EntityId, NavPatrol)> = state
        .world
        .ecs()
        .query::<(&Uid, &NavPatrol)>()
        .iter()
        .map(|(u, p)| (u.0, p.clone()))
        .collect();
    patrols.sort_by_key(|(id, _)| *id);
    let live: Vec<EntityId> = patrols.iter().map(|(id, _)| *id).collect();
    state
        .paths
        .patrols
        .retain(|id, _| live.binary_search(id).is_ok());
    let starts = std::mem::take(&mut state.paths.pending_starts);
    for (id, p) in patrols {
        if !state.is_alive(id) || !state.world.is_active(id) {
            continue;
        }
        if !state.world.has::<NavAgent>(id) {
            if state.paths.warned.insert(id) {
                let name = state.world.name(id);
                state.log.warn(
                    "paths",
                    format!(
                        "{name} (entity {id}) has a patrol but no nav agent: add a Nav Agent component so it can walk"
                    ),
                );
            }
            continue;
        }
        let mut st = match state.paths.patrols.remove(&id) {
            Some(s) => s,
            None => {
                let points = patrol_points(&state.world, &p);
                if points.is_empty() && state.paths.warned.insert(id) {
                    let name = state.world.name(id);
                    state.log.warn(
                        "paths",
                        format!("{name} (entity {id}) has a patrol without waypoints"),
                    );
                }
                PatrolState {
                    points,
                    index: 0,
                    dir: 1,
                    wait: 0.0,
                    moving: false,
                    playing: p.play_on_start || starts.contains(&id),
                    finished: false,
                }
            }
        };
        if st.playing && !st.moving && !st.points.is_empty() {
            if st.wait > 0.0 {
                st.wait -= dt;
            }
            if st.wait <= 0.0 {
                let target = st.points[st.index.min(st.points.len() - 1)];
                if state.navigation.set_destination(id, target) {
                    st.moving = true;
                }
            }
        }
        state.paths.patrols.insert(id, st);
    }
}

/// Advances the patrols among `reached` (agents that arrived this step).
pub fn arrived(state: &mut GameState, reached: &[EntityId]) {
    for id in reached {
        let wait = state.world.get::<NavPatrol>(*id).map(|p| (p.wait, p.mode));
        let (Some((wait, mode)), Some(st)) = (wait, state.paths.patrols.get_mut(id)) else {
            continue;
        };
        if !st.moving {
            continue;
        }
        st.moving = false;
        match next_waypoint(st.index, st.dir, st.points.len(), mode) {
            Some((i, d)) => {
                st.index = i;
                st.dir = d;
                st.wait = if wait.is_finite() { wait.max(0.0) } else { 0.0 };
            }
            None => {
                st.finished = true;
                st.playing = false;
            }
        }
    }
}

/// Starts a patrol from its first waypoint (re-reading its route).
pub fn start_patrol(state: &mut GameState, id: EntityId) {
    state.paths.patrols.remove(&id);
    state.paths.pending_starts.push(id);
}

/// Stops a patrol where it is.
pub fn stop_patrol(state: &mut GameState, id: EntityId) {
    if let Some(st) = state.paths.patrols.get_mut(&id) {
        st.playing = false;
        st.moving = false;
    }
    state.navigation.stop(id);
}
