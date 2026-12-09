//! Crowd simulation: many agents following paths on a [`NavMesh`] without running into
//! each other.
//!
//! Each update, in ascending [`AgentId`] order (so results are deterministic):
//!
//! 1. agents whose target changed or whose corridor became invalid (the mesh changed)
//!    re-plan, a bounded number per update;
//! 2. the corridor is string-pulled into the next corners and a desired velocity steers
//!    towards them, slowing down to stop at the stopping distance;
//! 3. separation pushes crowded agents apart, and ORCA (optimal reciprocal collision
//!    avoidance) picks the velocity closest to the desired one that avoids every
//!    neighbour and obstacle for a time horizon, sharing the avoidance effort by priority;
//! 4. velocities are integrated with the acceleration limit, overlaps are resolved and
//!    the motion is constrained to the mesh (agents slide along walls), updating the
//!    corridor.
//!
//! Velocities of all agents are computed from the previous state before any agent moves,
//! so the update does not depend on processing order either. Off-mesh links are traversed
//! as their [`LinkKind`] says: along the straight line, along a parabolic jump arc (the
//! agent's position follows the arc over time, at the agent's speed along it) or
//! instantly for teleporters.
//!
//! A crowd can span several navmeshes, one per agent type (agents of different sizes
//! walk on meshes baked for their size): each agent names its mesh by index
//! ([`AgentParams::mesh`]) into the slice given to [`Crowd::update_meshes`], and agents on
//! different meshes still avoid each other.

use std::collections::{BTreeMap, HashMap};

use glam::{Vec2, Vec3};

use crate::navmesh::{LinkKind, NavMesh, NodeRef, QueryFilter};
use crate::query::{
    NavQuery, PathPoint, PointKind, move_along_surface, points_length_on, straight_path,
};

/// Most neighbours considered by one agent.
pub const MAX_NEIGHBORS: usize = 10;

/// Stable identity of an agent (the runtime uses entity ids). Agents update in ascending
/// id order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentId(pub u64);

/// Per-agent settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgentParams {
    /// Radius (m).
    pub radius: f32,
    /// Height (m).
    pub height: f32,
    /// Top speed (m/s).
    pub max_speed: f32,
    /// Largest change of velocity per second (m/s²).
    pub max_acceleration: f32,
    /// The agent stops this far from its target (m).
    pub stopping_distance: f32,
    /// Areas and costs the agent's paths use.
    pub filter: QueryFilter,
    /// 0 is the most important; agents with a higher number yield to lower ones.
    pub avoidance_priority: f32,
    /// Strength of the push away from crowding neighbours (0 disables separation).
    pub separation_weight: f32,
    /// How far ahead (s) agents avoid each other.
    pub time_horizon: f32,
    /// Local avoidance on or off.
    pub avoidance: bool,
    /// Index of the agent's navmesh in the slice given to [`Crowd::update_meshes`] (0
    /// with a single mesh). An index without a mesh leaves the agent
    /// [`AgentState::Invalid`].
    pub mesh: usize,
}

impl Default for AgentParams {
    fn default() -> Self {
        Self {
            radius: 0.4,
            height: 1.8,
            max_speed: 3.5,
            max_acceleration: 8.0,
            stopping_distance: 0.1,
            filter: QueryFilter::default(),
            avoidance_priority: 50.0,
            separation_weight: 1.0,
            time_horizon: 1.5,
            avoidance: true,
            mesh: 0,
        }
    }
}

impl AgentParams {
    fn sanitized(mut self) -> Self {
        let fix =
            |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
        self.radius = fix(self.radius, 0.01, 50.0, 0.4);
        self.height = fix(self.height, 0.01, 100.0, 1.8);
        self.max_speed = fix(self.max_speed, 0.0, 1000.0, 3.5);
        self.max_acceleration = fix(self.max_acceleration, 0.01, 1.0e5, 8.0);
        self.stopping_distance = fix(self.stopping_distance, 0.0, 1.0e4, 0.1);
        self.avoidance_priority = fix(self.avoidance_priority, 0.0, 1000.0, 50.0);
        self.separation_weight = fix(self.separation_weight, 0.0, 100.0, 1.0);
        self.time_horizon = fix(self.time_horizon, 0.05, 30.0, 1.5);
        self
    }
}

/// What an agent is doing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AgentState {
    /// No target.
    Idle,
    /// Waiting for (or following) a path.
    Moving,
    /// Traversing an off-mesh link.
    OnLink {
        /// The link node.
        link: NodeRef,
        /// How the link is traversed (the position follows [`LinkKind::point`]).
        kind: LinkKind,
        /// Link entry.
        from: Vec3,
        /// Link exit.
        to: Vec3,
        /// Progress in `[0, 1]`.
        t: f32,
        /// Duration of the traversal (s).
        duration: f32,
    },
    /// Reached the end of its path (within the stopping distance).
    Arrived,
    /// Not on the mesh (cannot move).
    Invalid,
}

/// A steering request applied by the next update.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MoveRequest {
    /// Go to a point.
    Target(Vec3),
    /// Stop and forget the target.
    Stop,
}

/// Something that happened to an agent during an update.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CrowdEvent {
    /// The agent reached the end of its path.
    Arrived(AgentId),
    /// The agent started traversing an off-mesh link.
    LinkStarted(AgentId, NodeRef),
    /// The agent finished an off-mesh link.
    LinkFinished(AgentId),
    /// No path could be found (the agent or its target is off the mesh).
    PathFailed(AgentId),
}

/// A static or moving circular obstacle agents steer around (non-carving obstacles).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CrowdObstacle {
    /// Centre (its height selects which agents it affects).
    pub pos: Vec3,
    /// Footprint radius.
    pub radius: f32,
    /// Half height of the obstacle.
    pub half_height: f32,
    /// Velocity (m/s).
    pub vel: Vec3,
}

/// One agent of a [`Crowd`].
#[derive(Clone, Debug, PartialEq)]
pub struct CrowdAgent {
    /// Settings.
    pub params: AgentParams,
    /// Position on the mesh.
    pub pos: Vec3,
    /// Current velocity.
    pub vel: Vec3,
    /// Velocity the agent wants (before avoidance).
    pub desired_vel: Vec3,
    /// State.
    pub state: AgentState,
    target: Option<Vec3>,
    corridor: Vec<NodeRef>,
    corners: Vec<PathPoint>,
    partial: bool,
    needs_path: bool,
    mesh_version: u64,
    path_end: Vec3,
    stuck_time: f32,
    new_vel: Vec3,
    /// `Arrived` was reported for the current target.
    notified: bool,
    /// Length of `corners` as travelled (links at their traversal length), computed with
    /// them.
    path_len: f32,
    /// Traversal length of the link being crossed.
    link_len: f32,
    /// Length of the path after the exit of the link being crossed.
    rest_len: f32,
}

impl CrowdAgent {
    /// The target, if any.
    pub fn target(&self) -> Option<Vec3> {
        self.target
    }

    /// Does the agent have a usable path?
    pub fn has_path(&self) -> bool {
        self.target.is_some() && !self.needs_path && !self.corridor.is_empty()
    }

    /// Is the agent still waiting for a path?
    pub fn path_pending(&self) -> bool {
        self.target.is_some() && self.needs_path
    }

    /// The path ends at the closest reachable point, not at the target.
    pub fn is_partial(&self) -> bool {
        self.partial
    }

    /// Polygons from the agent's polygon to the end of its path.
    pub fn corridor(&self) -> &[NodeRef] {
        &self.corridor
    }

    /// The upcoming path points (start = agent position).
    pub fn corners(&self) -> &[PathPoint] {
        &self.corners
    }

    /// Where the path ends.
    pub fn path_end(&self) -> Option<Vec3> {
        self.has_path().then_some(self.path_end)
    }

    /// Distance left along the path (0 without a path).
    pub fn remaining_distance(&self) -> f32 {
        if !self.has_path() {
            return 0.0;
        }
        if let AgentState::OnLink { t, .. } = self.state {
            return (1.0 - t).max(0.0) * self.link_len + self.rest_len;
        }
        if self.corners.len() < 2 {
            return 0.0;
        }
        self.path_len
    }

    /// The link being traversed, its kind and progress in `[0, 1]`.
    pub fn link_progress(&self) -> Option<(NodeRef, LinkKind, f32)> {
        match self.state {
            AgentState::OnLink { link, kind, t, .. } => Some((link, kind, t)),
            _ => None,
        }
    }

    /// The polygon the agent stands on.
    pub fn poly(&self) -> NodeRef {
        self.corridor.first().copied().unwrap_or(NodeRef::NONE)
    }
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct Crowd {
    agents: BTreeMap<AgentId, CrowdAgent>,
    obstacles: Vec<CrowdObstacle>,
    query: NavQuery,
    events: Vec<CrowdEvent>,
    /// Most path searches per update (the rest wait for the next update).
    pub max_replans_per_update: usize,
}

impl Crowd {
    /// An empty crowd.
    pub fn new() -> Self {
        Self {
            max_replans_per_update: 64,
            ..Self::default()
        }
    }

    /// Number of agents.
    pub fn len(&self) -> usize {
        self.agents.len()
    }

    /// No agents?
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }

    /// Agent ids in update order.
    pub fn ids(&self) -> impl Iterator<Item = AgentId> + '_ {
        self.agents.keys().copied()
    }

    /// An agent.
    pub fn agent(&self, id: AgentId) -> Option<&CrowdAgent> {
        self.agents.get(&id)
    }

    /// Adds (or replaces) an agent at `pos`, snapped to the mesh.
    pub fn add_agent(&mut self, id: AgentId, params: AgentParams, pos: Vec3, mesh: &NavMesh) {
        let params = params.sanitized();
        let mut agent = CrowdAgent {
            params,
            pos,
            vel: Vec3::ZERO,
            desired_vel: Vec3::ZERO,
            state: AgentState::Idle,
            target: None,
            corridor: Vec::new(),
            corners: Vec::new(),
            partial: false,
            needs_path: false,
            mesh_version: mesh.version(),
            path_end: pos,
            stuck_time: 0.0,
            new_vel: Vec3::ZERO,
            notified: false,
            path_len: 0.0,
            link_len: 0.0,
            rest_len: 0.0,
        };
        snap(&mut agent, mesh, pos);
        self.agents.insert(id, agent);
    }

    /// Removes an agent.
    pub fn remove_agent(&mut self, id: AgentId) -> bool {
        self.agents.remove(&id).is_some()
    }

    /// Changes an agent's settings. Moving it to another mesh ([`AgentParams::mesh`])
    /// drops its corridor (and any link it was crossing): the next update puts it on the
    /// new mesh and re-plans.
    pub fn set_params(&mut self, id: AgentId, params: AgentParams) {
        if let Some(a) = self.agents.get_mut(&id) {
            let filter_changed = a.params.filter != params.filter;
            let mesh_changed = a.params.mesh != params.mesh;
            a.params = params.sanitized();
            if mesh_changed {
                a.corridor.clear();
                a.corners.clear();
                a.state = AgentState::Invalid;
                a.vel = Vec3::ZERO;
            }
            if (filter_changed || mesh_changed) && a.target.is_some() {
                a.needs_path = true;
            }
        }
    }

    /// Applies a steering request. Returns `false` for unknown agents or non-finite
    /// targets.
    pub fn request(&mut self, id: AgentId, req: MoveRequest) -> bool {
        let Some(a) = self.agents.get_mut(&id) else {
            return false;
        };
        match req {
            MoveRequest::Target(t) => {
                if !t.is_finite() {
                    return false;
                }
                a.target = Some(t);
                a.needs_path = true;
                a.notified = false;
                if !matches!(a.state, AgentState::OnLink { .. } | AgentState::Invalid) {
                    a.state = AgentState::Moving;
                }
            }
            MoveRequest::Stop => {
                a.target = None;
                a.needs_path = false;
                a.partial = false;
                a.corners.clear();
                if !matches!(a.state, AgentState::OnLink { .. } | AgentState::Invalid) {
                    a.state = AgentState::Idle;
                }
                a.corridor.truncate(1);
            }
        }
        true
    }

    /// Teleports an agent (snapped to the mesh); its path is re-planned.
    pub fn warp(&mut self, id: AgentId, pos: Vec3, mesh: &NavMesh) {
        if let Some(a) = self.agents.get_mut(&id) {
            if !pos.is_finite() {
                return;
            }
            a.vel = Vec3::ZERO;
            snap(a, mesh, pos);
            if a.target.is_some() {
                a.needs_path = true;
                if a.state != AgentState::Invalid {
                    a.state = AgentState::Moving;
                }
            }
        }
    }

    /// Tells the crowd where the agent really is (after physics moved it). Small
    /// differences are followed along the surface; large ones (teleports) re-snap.
    pub fn sync_position(&mut self, id: AgentId, pos: Vec3, mesh: &NavMesh) {
        let Some(a) = self.agents.get_mut(&id) else {
            return;
        };
        if !pos.is_finite() || matches!(a.state, AgentState::OnLink { .. }) {
            return;
        }
        let d = Vec2::new(pos.x - a.pos.x, pos.z - a.pos.z).length();
        let dy = (pos.y - a.pos.y).abs();
        if d < 1e-4 && dy < a.params.height * 0.5 {
            return;
        }
        if d > a.params.radius * 4.0 + 1.0 || dy > a.params.height || !mesh.is_valid(a.poly()) {
            let had_target = a.target.is_some();
            snap(a, mesh, pos);
            if had_target {
                a.needs_path = true;
            }
            return;
        }
        if let Some((p, visited)) =
            move_along_surface(mesh, a.poly(), a.pos, pos, &a.params.filter, 16)
        {
            a.pos = p;
            merge_corridor_start(&mut a.corridor, &visited);
        }
    }

    /// Replaces the circular obstacles.
    pub fn set_obstacles(&mut self, obstacles: Vec<CrowdObstacle>) {
        self.obstacles = obstacles
            .into_iter()
            .filter(|o| {
                o.pos.is_finite() && o.vel.is_finite() && o.radius.is_finite() && o.radius >= 0.0
            })
            .collect();
    }

    /// Advances every agent by `dt` seconds on a single mesh and returns what happened.
    pub fn update(&mut self, mesh: &NavMesh, dt: f32) -> Vec<CrowdEvent> {
        self.update_meshes(&[mesh], dt)
    }

    /// Advances every agent by `dt` seconds, each on its own mesh
    /// (`meshes[agent.params.mesh]`), and returns what happened. Agents on different
    /// meshes avoid each other like any others.
    pub fn update_meshes(&mut self, meshes: &[&NavMesh], dt: f32) -> Vec<CrowdEvent> {
        self.events.clear();
        if !(dt.is_finite() && dt > 0.0) {
            return Vec::new();
        }
        let dt = dt.min(0.25);
        self.plan(meshes);
        self.steer(meshes, dt);
        self.avoid(dt);
        self.integrate(meshes, dt);
        std::mem::take(&mut self.events)
    }

    fn plan(&mut self, meshes: &[&NavMesh]) {
        let mut budget = self.max_replans_per_update.max(1);
        for (&id, a) in self.agents.iter_mut() {
            let Some(&mesh) = meshes.get(a.params.mesh) else {
                a.state = AgentState::Invalid;
                a.corridor.clear();
                continue;
            };
            let version = mesh.version();
            if a.state == AgentState::Invalid {
                // Try to get back on the mesh.
                let p = a.pos;
                snap(a, mesh, p);
                if a.state == AgentState::Invalid {
                    continue;
                }
                if a.target.is_some() {
                    a.needs_path = true;
                    a.state = AgentState::Moving;
                }
            }
            if a.mesh_version != version {
                a.mesh_version = version;
                let valid = a.corridor.iter().all(|&r| mesh.is_valid(r));
                if !mesh.is_valid(a.poly()) {
                    let p = a.pos;
                    snap(a, mesh, p);
                }
                if a.target.is_some() && (!valid || a.partial) {
                    a.needs_path = true;
                }
            }
            if !a.needs_path || matches!(a.state, AgentState::OnLink { .. }) {
                continue;
            }
            if budget == 0 {
                continue;
            }
            budget -= 1;
            a.needs_path = false;
            let Some(target) = a.target else { continue };
            let start = a.poly();
            let ext = Vec3::new(
                (a.params.radius * 4.0).max(2.0),
                a.params.height.max(2.0),
                (a.params.radius * 4.0).max(2.0),
            );
            let end = mesh.find_nearest_poly(target, ext, &a.params.filter);
            let (end_ref, end_pos) = end.unwrap_or((NodeRef::NONE, target));
            match self
                .query
                .find_corridor(mesh, start, a.pos, end_ref, end_pos, &a.params.filter)
            {
                Some((corridor, partial)) => {
                    let last = corridor.last().copied().unwrap_or(start);
                    let partial = partial || end_ref == NodeRef::NONE;
                    a.path_end = if partial {
                        mesh.closest_point_on_poly(last, end_pos)
                            .map_or(a.pos, |(p, _)| p)
                    } else {
                        end_pos
                    };
                    a.corridor = corridor;
                    a.partial = partial;
                    a.state = AgentState::Moving;
                }
                None => {
                    a.corridor.truncate(1);
                    a.partial = false;
                    a.state = AgentState::Idle;
                    a.target = None;
                    self.events.push(CrowdEvent::PathFailed(id));
                }
            }
        }
    }

    fn steer(&mut self, meshes: &[&NavMesh], dt: f32) {
        for (&id, a) in self.agents.iter_mut() {
            a.desired_vel = Vec3::ZERO;
            if let AgentState::OnLink { .. } = a.state {
                continue;
            }
            let Some(&mesh) = meshes.get(a.params.mesh) else {
                continue;
            };
            // Pushed away after arriving (by other agents): walk back.
            if a.state == AgentState::Arrived
                && a.has_path()
                && Vec2::new(a.pos.x - a.path_end.x, a.pos.z - a.path_end.z).length()
                    > a.params.stopping_distance + a.params.radius.max(0.3)
            {
                a.state = AgentState::Moving;
                a.needs_path = true;
                continue;
            }
            if a.state == AgentState::Arrived && a.has_path() {
                // Hold the spot: drift back when nudged by neighbours.
                let to_end = Vec3::new(a.path_end.x - a.pos.x, 0.0, a.path_end.z - a.pos.z);
                let d = to_end.length();
                if d > a.params.stopping_distance.max(0.05) {
                    a.desired_vel = to_end / d * (d * 2.0).min(a.params.max_speed);
                }
                a.corners.clear();
                continue;
            }
            if a.state != AgentState::Moving || !a.has_path() {
                a.corners.clear();
                continue;
            }
            a.corners = straight_path(mesh, a.pos, a.path_end, &a.corridor);
            a.path_len = points_length_on(mesh, &a.corners);
            // Off-mesh link ahead and close: start traversing it.
            if let Some(next) = a.corners.get(1).copied()
                && next.kind == PointKind::LinkStart
                && Vec2::new(next.pos.x - a.pos.x, next.pos.z - a.pos.z).length()
                    <= (a.params.radius * 1.5).max(0.2)
                && let Some(k) = a.corridor.iter().position(|&r| r == next.node)
                && let Some((link, _entry, exit, _)) = mesh.link_node(next.node)
            {
                // From where the agent stands (within reach of the entry) to the exit.
                let len = link.kind.length(a.pos, exit);
                let duration = if link.kind == LinkKind::Teleport || a.params.max_speed <= 0.0 {
                    0.0
                } else {
                    len / a.params.max_speed.max(0.01)
                };
                a.corridor.drain(..k);
                a.link_len = len;
                a.rest_len = a
                    .corners
                    .iter()
                    .position(|c| c.kind == PointKind::LinkEnd)
                    .map_or(0.0, |e| points_length_on(mesh, &a.corners[e..]));
                a.state = AgentState::OnLink {
                    link: next.node,
                    kind: link.kind,
                    from: a.pos,
                    to: exit,
                    t: 0.0,
                    duration,
                };
                a.vel = Vec3::ZERO;
                self.events.push(CrowdEvent::LinkStarted(id, next.node));
                continue;
            }
            let remaining = a.remaining_distance();
            let stop = a.params.stopping_distance.max(0.01);
            let ends_here = a.corners.last().is_some_and(|c| c.kind == PointKind::End);
            // Arrived: within the stopping distance, or within a radius of it while
            // neighbours block the last bit of the way (a crowded goal).
            let blocked_close = remaining <= stop + a.params.radius && a.stuck_time > 0.5;
            if ends_here && (remaining <= stop || blocked_close) {
                a.state = AgentState::Arrived;
                a.stuck_time = 0.0;
                if !a.notified {
                    a.notified = true;
                    self.events.push(CrowdEvent::Arrived(id));
                }
                continue;
            }
            let Some(next) = a.corners.get(1) else {
                continue;
            };
            let mut dir = Vec3::new(next.pos.x - a.pos.x, 0.0, next.pos.z - a.pos.z);
            let len = dir.length();
            if len > 1e-6 {
                dir /= len;
            }
            let speed = a.params.max_speed;
            let slow =
                (speed * speed / (2.0 * a.params.max_acceleration)).max(a.params.radius * 2.0);
            let scale = if ends_here {
                ((remaining - stop) / slow).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let mut desired = dir * speed * scale.max(0.05);
            // Unstick: agents blocked head-on for a while lean to the right.
            let actual = Vec2::new(a.vel.x, a.vel.z).length();
            if actual < 0.1 * desired.length() {
                a.stuck_time += dt;
            } else {
                a.stuck_time = (a.stuck_time - dt).max(0.0);
            }
            if a.stuck_time > 0.5 {
                let right = Vec3::new(-desired.z, 0.0, desired.x);
                desired = (desired + right * 0.6).normalize_or_zero() * desired.length();
            }
            a.desired_vel = desired;
        }
    }

    fn avoid(&mut self, dt: f32) {
        // Spatial hash of agent positions.
        let ids: Vec<AgentId> = self.agents.keys().copied().collect();
        let snapshot: Vec<(Vec3, Vec3, AgentParams, bool)> = self
            .agents
            .values()
            .map(|a| {
                (
                    a.pos,
                    a.vel,
                    a.params,
                    matches!(a.state, AgentState::OnLink { .. } | AgentState::Invalid),
                )
            })
            .collect();
        let max_r = snapshot.iter().map(|s| s.2.radius).fold(0.1f32, f32::max);
        let cell = (max_r * 6.0).max(1.0);
        let key = |p: Vec3| ((p.x / cell).floor() as i32, (p.z / cell).floor() as i32);
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for (i, s) in snapshot.iter().enumerate() {
            if !s.3 {
                grid.entry(key(s.0)).or_default().push(i);
            }
        }
        let mut new_vels = vec![Vec3::ZERO; ids.len()];
        let mut lines: Vec<Line> = Vec::new();
        let mut neighbors: Vec<(f32, usize)> = Vec::new();
        for (i, (pos, vel, params, skip)) in snapshot.iter().copied().enumerate() {
            let a = &self.agents[&ids[i]];
            if skip {
                new_vels[i] = Vec3::ZERO;
                continue;
            }
            let mut desired = a.desired_vel;
            let range = params.radius + params.max_speed * params.time_horizon + max_r;
            neighbors.clear();
            let (cx, cz) = key(pos);
            let reach = (range / cell).ceil() as i32;
            for gz in cz - reach..=cz + reach {
                for gx in cx - reach..=cx + reach {
                    if let Some(list) = grid.get(&(gx, gz)) {
                        for &j in list {
                            if j == i {
                                continue;
                            }
                            let o = &snapshot[j];
                            if (o.0.y - pos.y).abs() > params.height.max(o.2.height) {
                                continue;
                            }
                            let d = Vec2::new(o.0.x - pos.x, o.0.z - pos.z).length_squared();
                            if d < range * range {
                                neighbors.push((d, j));
                            }
                        }
                    }
                }
            }
            neighbors.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
            neighbors.truncate(MAX_NEIGHBORS);
            // Separation.
            if params.separation_weight > 0.0 && desired.length_squared() > 0.0 {
                let mut push = Vec3::ZERO;
                for &(d2, j) in &neighbors {
                    let o = &snapshot[j];
                    let reach = params.radius + o.2.radius + params.radius;
                    let d = d2.sqrt();
                    if d < reach && d > 1e-4 {
                        let away = Vec3::new(pos.x - o.0.x, 0.0, pos.z - o.0.z) / d;
                        let w = 1.0 - d / reach;
                        push += away * w * w;
                    }
                }
                desired += push * params.separation_weight * params.max_speed;
                let len = desired.length();
                if len > params.max_speed {
                    desired *= params.max_speed / len;
                }
            }
            if !params.avoidance {
                new_vels[i] = desired;
                continue;
            }
            lines.clear();
            let p2 = Vec2::new(pos.x, pos.z);
            let v2 = Vec2::new(vel.x, vel.z);
            for o in &self.obstacles {
                if (o.pos.y - pos.y).abs() > params.height + o.half_height {
                    continue;
                }
                let rel = Vec2::new(o.pos.x, o.pos.z) - p2;
                if rel.length() > range + o.radius {
                    continue;
                }
                lines.push(orca_line(
                    rel,
                    v2 - Vec2::new(o.vel.x, o.vel.z),
                    params.radius + o.radius,
                    1.0,
                    params.time_horizon.min(1.0),
                    dt,
                    v2,
                ));
            }
            for &(_, j) in &neighbors {
                let o = &snapshot[j];
                let rel = Vec2::new(o.0.x, o.0.z) - p2;
                let share = if (params.avoidance_priority - o.2.avoidance_priority).abs() < 1e-3 {
                    0.5
                } else if params.avoidance_priority < o.2.avoidance_priority {
                    0.25
                } else {
                    0.75
                };
                let share = if o.2.avoidance { share } else { 1.0 };
                lines.push(orca_line(
                    rel,
                    v2 - Vec2::new(o.1.x, o.1.z),
                    params.radius + o.2.radius,
                    share,
                    params.time_horizon,
                    dt,
                    v2,
                ));
            }
            let pref = Vec2::new(desired.x, desired.z);
            let mut result = pref;
            let fail = linear_program2(&lines, params.max_speed, pref, false, &mut result);
            if fail < lines.len() {
                linear_program3(&lines, 0, fail, params.max_speed, &mut result);
            }
            if !result.is_finite() {
                result = Vec2::ZERO;
            }
            new_vels[i] = Vec3::new(result.x, 0.0, result.y);
        }
        for (i, id) in ids.iter().enumerate() {
            if let Some(a) = self.agents.get_mut(id) {
                a.new_vel = new_vels[i];
            }
        }
    }

    fn integrate(&mut self, meshes: &[&NavMesh], dt: f32) {
        let ids: Vec<AgentId> = self.agents.keys().copied().collect();
        // Velocity and tentative positions.
        let mut targets: Vec<Vec3> = Vec::with_capacity(ids.len());
        for id in &ids {
            let Some(a) = self.agents.get_mut(id) else {
                targets.push(Vec3::ZERO);
                continue;
            };
            match a.state {
                AgentState::OnLink { .. } | AgentState::Invalid => {
                    targets.push(a.pos);
                    continue;
                }
                _ => {}
            }
            let dv = a.new_vel - a.vel;
            let max_dv = a.params.max_acceleration * dt;
            let dv = if dv.length() > max_dv {
                dv * (max_dv / dv.length())
            } else {
                dv
            };
            a.vel += dv;
            a.vel.y = 0.0;
            if a.vel.length_squared() < 1e-8 {
                a.vel = Vec3::ZERO;
            }
            targets.push(a.pos + a.vel * dt);
        }
        // Resolve overlaps (a few Jacobi iterations).
        let snapshot: Vec<(f32, f32, bool)> = ids
            .iter()
            .map(|id| {
                let a = &self.agents[id];
                (
                    a.params.radius,
                    a.params.height,
                    matches!(a.state, AgentState::OnLink { .. } | AgentState::Invalid),
                )
            })
            .collect();
        let max_r = snapshot.iter().map(|s| s.0).fold(0.1f32, f32::max);
        let cell = (max_r * 4.0).max(0.5);
        let key = |p: Vec3| ((p.x / cell).floor() as i32, (p.z / cell).floor() as i32);
        for _ in 0..4 {
            let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
            for (i, p) in targets.iter().enumerate() {
                if !snapshot[i].2 {
                    grid.entry(key(*p)).or_default().push(i);
                }
            }
            let mut disp = vec![Vec3::ZERO; targets.len()];
            for i in 0..targets.len() {
                if snapshot[i].2 {
                    continue;
                }
                let p = targets[i];
                let (cx, cz) = key(p);
                let mut found: Vec<usize> = Vec::new();
                for gz in cz - 1..=cz + 1 {
                    for gx in cx - 1..=cx + 1 {
                        if let Some(list) = grid.get(&(gx, gz)) {
                            found.extend(list.iter().copied().filter(|&j| j != i));
                        }
                    }
                }
                found.sort_unstable();
                let mut w: f32 = 0.0;
                for j in found {
                    let q = targets[j];
                    if (q.y - p.y).abs() > snapshot[i].1.max(snapshot[j].1) {
                        continue;
                    }
                    let mut d = Vec3::new(p.x - q.x, 0.0, p.z - q.z);
                    let dist = d.length();
                    let r = snapshot[i].0 + snapshot[j].0;
                    if dist >= r {
                        continue;
                    }
                    if dist < 1e-4 {
                        // Coincident: separate along a direction fixed by the ids.
                        d = if i < j { Vec3::X } else { -Vec3::X };
                    } else {
                        d /= dist;
                    }
                    disp[i] += d * (r - dist) * 0.5;
                    w += 1.0;
                }
                for o in &self.obstacles {
                    if (o.pos.y - p.y).abs() > snapshot[i].1 + o.half_height {
                        continue;
                    }
                    let mut d = Vec3::new(p.x - o.pos.x, 0.0, p.z - o.pos.z);
                    let dist = d.length();
                    let r = snapshot[i].0 + o.radius;
                    if dist >= r || dist < 1e-6 {
                        continue;
                    }
                    d /= dist;
                    disp[i] += d * (r - dist);
                    w += 1.0;
                }
                if w > 0.0 {
                    disp[i] *= 0.7 / w.max(1.0).sqrt();
                }
            }
            for (t, d) in targets.iter_mut().zip(&disp) {
                *t += *d;
            }
        }
        // Constrain to the mesh and advance link traversals.
        for (i, id) in ids.iter().enumerate() {
            let Some(a) = self.agents.get_mut(id) else {
                continue;
            };
            let Some(&mesh) = meshes.get(a.params.mesh) else {
                continue;
            };
            if let AgentState::OnLink {
                link,
                kind,
                from,
                to,
                mut t,
                duration,
            } = a.state
            {
                t = if duration <= 1e-6 {
                    1.0
                } else {
                    (t + dt / duration).min(1.0)
                };
                let prev = a.pos;
                a.pos = kind.point(from, to, t);
                // The motion along the link (vertical too, for jump animations);
                // teleports do not move continuously.
                a.vel = if kind == LinkKind::Teleport {
                    Vec3::ZERO
                } else {
                    (a.pos - prev) / dt
                };
                if t >= 1.0 {
                    a.pos = to;
                    // The path after the exit, until the next steering update.
                    if let Some(e) = a.corners.iter().position(|c| c.kind == PointKind::LinkEnd) {
                        a.corners.drain(..e);
                        a.corners[0].pos = to;
                        a.corners[0].kind = PointKind::Start;
                        a.path_len = a.rest_len;
                    } else {
                        a.corners.clear();
                    }
                    // Leave the link walking: keep the horizontal motion, within the
                    // agent's speed.
                    a.vel.y = 0.0;
                    a.vel = a.vel.clamp_length_max(a.params.max_speed);
                    // Drop the link from the corridor.
                    if a.corridor.first() == Some(&link) {
                        a.corridor.remove(0);
                    }
                    if a.corridor.first().is_none_or(|&r| !mesh.is_valid(r)) {
                        snap(a, mesh, to);
                        if a.target.is_some() {
                            a.needs_path = true;
                        }
                    }
                    a.state = if a.target.is_some() {
                        AgentState::Moving
                    } else {
                        AgentState::Idle
                    };
                    self.events.push(CrowdEvent::LinkFinished(*id));
                } else {
                    a.state = AgentState::OnLink {
                        link,
                        kind,
                        from,
                        to,
                        t,
                        duration,
                    };
                }
                continue;
            }
            if a.state == AgentState::Invalid {
                continue;
            }
            let target = targets[i];
            if target.distance_squared(a.pos) < 1e-12 {
                continue;
            }
            match move_along_surface(mesh, a.poly(), a.pos, target, &a.params.filter, 16) {
                Some((p, visited)) => {
                    a.pos = p;
                    merge_corridor_start(&mut a.corridor, &visited);
                }
                None => {
                    let p = a.pos;
                    snap(a, mesh, p);
                }
            }
        }
    }
}

/// Puts an agent on the mesh near `pos` (or marks it invalid).
fn snap(a: &mut CrowdAgent, mesh: &NavMesh, pos: Vec3) {
    let ext = Vec3::new(
        a.params.radius * 2.0 + 0.5,
        a.params.height,
        a.params.radius * 2.0 + 0.5,
    );
    match mesh.find_nearest_poly(pos, ext, &a.params.filter) {
        Some((r, p)) => {
            a.pos = p;
            a.corridor = vec![r];
            if a.state == AgentState::Invalid {
                a.state = if a.target.is_some() {
                    AgentState::Moving
                } else {
                    AgentState::Idle
                };
            }
        }
        None => {
            a.pos = pos;
            a.corridor.clear();
            a.state = AgentState::Invalid;
        }
    }
}

/// After moving from the corridor's first polygon through `visited`, makes the corridor
/// start at the polygon the agent ended on.
fn merge_corridor_start(corridor: &mut Vec<NodeRef>, visited: &[NodeRef]) {
    if visited.is_empty() {
        return;
    }
    let mut common = None;
    'outer: for i in (0..corridor.len()).rev() {
        for j in (0..visited.len()).rev() {
            if corridor[i] == visited[j] {
                common = Some((i, j));
                break 'outer;
            }
        }
    }
    let Some((pi, vi)) = common else {
        *corridor = visited.iter().rev().copied().collect();
        return;
    };
    let mut out: Vec<NodeRef> = visited[vi..].iter().rev().copied().collect();
    out.extend_from_slice(&corridor[pi + 1..]);
    *corridor = out;
}

// ------------------------------------------------------------------ ORCA

#[derive(Clone, Copy, Debug)]
struct Line {
    point: Vec2,
    dir: Vec2,
}

fn det(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

/// The ORCA half-plane for a neighbour at relative position `rel` (other - self) with
/// relative velocity `rel_vel` (self - other); `share` is this agent's part of the
/// avoidance (0.5 = reciprocal).
fn orca_line(
    rel: Vec2,
    rel_vel: Vec2,
    radius: f32,
    share: f32,
    tau: f32,
    dt: f32,
    vel: Vec2,
) -> Line {
    let dist_sq = rel.length_squared();
    let r_sq = radius * radius;
    let (dir, u);
    if dist_sq > r_sq {
        let inv_tau = 1.0 / tau;
        let w = rel_vel - rel * inv_tau;
        let w_len_sq = w.length_squared();
        let dot1 = w.dot(rel);
        if dot1 < 0.0 && dot1 * dot1 > r_sq * w_len_sq {
            let w_len = w_len_sq.sqrt();
            let unit_w = if w_len > 1e-9 { w / w_len } else { Vec2::X };
            dir = Vec2::new(unit_w.y, -unit_w.x);
            u = unit_w * (radius * inv_tau - w_len);
        } else {
            let leg = (dist_sq - r_sq).max(0.0).sqrt();
            if det(rel, w) > 0.0 {
                dir =
                    Vec2::new(rel.x * leg - rel.y * radius, rel.x * radius + rel.y * leg) / dist_sq;
            } else {
                dir = -Vec2::new(rel.x * leg + rel.y * radius, -rel.x * radius + rel.y * leg)
                    / dist_sq;
            }
            let dot2 = rel_vel.dot(dir);
            u = dir * dot2 - rel_vel;
        }
    } else {
        // Already overlapping: resolve within one step.
        let inv_dt = 1.0 / dt;
        let w = rel_vel - rel * inv_dt;
        let w_len = w.length();
        let unit_w = if w_len > 1e-9 { w / w_len } else { Vec2::X };
        dir = Vec2::new(unit_w.y, -unit_w.x);
        u = unit_w * (radius * inv_dt - w_len);
    }
    Line {
        point: vel + u * share,
        dir,
    }
}

fn linear_program1(
    lines: &[Line],
    no: usize,
    radius: f32,
    opt: Vec2,
    dir_opt: bool,
    result: &mut Vec2,
) -> bool {
    let l = lines[no];
    let dot = l.point.dot(l.dir);
    let disc = dot * dot + radius * radius - l.point.length_squared();
    if disc < 0.0 {
        return false;
    }
    let sq = disc.sqrt();
    let mut t_left = -dot - sq;
    let mut t_right = -dot + sq;
    for o in &lines[..no] {
        let denom = det(l.dir, o.dir);
        let numer = det(o.dir, l.point - o.point);
        if denom.abs() <= 1e-6 {
            if numer < 0.0 {
                return false;
            }
            continue;
        }
        let t = numer / denom;
        if denom >= 0.0 {
            t_right = t_right.min(t);
        } else {
            t_left = t_left.max(t);
        }
        if t_left > t_right {
            return false;
        }
    }
    if dir_opt {
        *result = if opt.dot(l.dir) > 0.0 {
            l.point + l.dir * t_right
        } else {
            l.point + l.dir * t_left
        };
    } else {
        let t = l.dir.dot(opt - l.point);
        *result = l.point + l.dir * t.clamp(t_left, t_right);
    }
    true
}

fn linear_program2(
    lines: &[Line],
    radius: f32,
    opt: Vec2,
    dir_opt: bool,
    result: &mut Vec2,
) -> usize {
    *result = if dir_opt {
        opt * radius
    } else if opt.length_squared() > radius * radius {
        opt.normalize_or_zero() * radius
    } else {
        opt
    };
    for i in 0..lines.len() {
        if det(lines[i].dir, lines[i].point - *result) > 0.0 {
            let temp = *result;
            if !linear_program1(lines, i, radius, opt, dir_opt, result) {
                *result = temp;
                return i;
            }
        }
    }
    lines.len()
}

fn linear_program3(lines: &[Line], num_obst: usize, begin: usize, radius: f32, result: &mut Vec2) {
    let mut distance = 0.0f32;
    let mut proj: Vec<Line> = Vec::new();
    for i in begin..lines.len() {
        if det(lines[i].dir, lines[i].point - *result) > distance {
            proj.clear();
            proj.extend_from_slice(&lines[..num_obst]);
            for j in num_obst..i {
                let d = det(lines[i].dir, lines[j].dir);
                let point = if d.abs() <= 1e-6 {
                    if lines[i].dir.dot(lines[j].dir) > 0.0 {
                        continue;
                    }
                    (lines[i].point + lines[j].point) * 0.5
                } else {
                    lines[i].point
                        + lines[i].dir * (det(lines[j].dir, lines[i].point - lines[j].point) / d)
                };
                proj.push(Line {
                    point,
                    dir: (lines[j].dir - lines[i].dir).normalize_or_zero(),
                });
            }
            let temp = *result;
            let opt = Vec2::new(-lines[i].dir.y, lines[i].dir.x);
            if linear_program2(&proj, radius, opt, true, result) < proj.len() {
                *result = temp;
            }
            distance = det(lines[i].dir, lines[i].point - *result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_on_agents_pick_sides() {
        // Two agents approaching each other: ORCA must give them a lateral component.
        let line = orca_line(
            Vec2::new(2.0, 0.0),
            Vec2::new(2.0, 0.0),
            1.0,
            0.5,
            2.0,
            0.1,
            Vec2::new(1.0, 0.0),
        );
        let mut v = Vec2::ZERO;
        let fail = linear_program2(&[line], 1.0, Vec2::new(1.0, 0.0), false, &mut v);
        assert_eq!(fail, 1);
        assert!(v.y.abs() > 0.05 || v.x < 0.9, "{v}");
    }

    #[test]
    fn corridor_merge_follows_movement() {
        let r = |i| NodeRef::poly(1, 0, i);
        let mut c = vec![r(0), r(1), r(2), r(3)];
        merge_corridor_start(&mut c, &[r(0), r(1), r(2)]);
        assert_eq!(c, vec![r(2), r(3)]);
        // Moved off the corridor into a side polygon.
        let mut c = vec![r(0), r(1), r(2)];
        merge_corridor_start(&mut c, &[r(0), r(9)]);
        assert_eq!(c, vec![r(9), r(0), r(1), r(2)]);
    }
}
