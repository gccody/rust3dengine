//! Splines and the no-code movers that use them: a [`Spline`] is a smooth
//! curve through points the level designer places in the scene view, a
//! [`PathFollower`] moves its entity along one (a platform, a camera, a
//! cart, a walking character), and a [`NavPatrol`] walks a nav agent from
//! waypoint to waypoint (a guard's patrol, or a single "Move To").
//!
//! Testers coming from Unity (Splines package, `SplineAnimate`), Godot
//! (`Path3D` + `PathFollow3D`) and Unreal (spline components, AI Move To)
//! expected to draw a route and have something follow it without writing a
//! script; before these components every moving thing needed hand-written
//! waypoint code.
//!
//! **Shape.** Points are cubic Bézier knots in the spline entity's local
//! space, each with an in and an out handle (offsets from the point). The
//! [`TangentMode`] decides the handles: `Auto` computes smooth ones from the
//! neighbours (what new points get, so a designer only clicks positions),
//! `Linear` makes sharp corners, `Mirrored` keeps the two handles opposite
//! and `Broken` lets them differ. Closed splines join the last point back to
//! the first.
//!
//! **Distance, not parameter.** Movers and scripts address a spline by
//! distance along it in metres: [`SplinePath`] is the curve baked into a
//! dense polyline with cumulative lengths, so a follower at 3 m/s moves at
//! 3 m/s whatever the spacing of the points. Baking is pure and bounded
//! ([`MAX_SPLINE_POINTS`] knots, at most [`MAX_SEGMENT_SAMPLES`] samples
//! each); non-finite points are skipped so a bad value never reaches the
//! simulation.
//!
//! **References.** [`PathFollower::path`] and [`NavPatrol::route`] are
//! entity references, remapped like joint targets when a prefab is
//! instantiated or entities are copied.

use glam::{Affine3A, Vec3};
use serde::{Deserialize, Serialize};

use crate::id::EntityId;

/// Most knots a spline uses (more are ignored when baking).
pub const MAX_SPLINE_POINTS: usize = 1024;

/// Most polyline samples one segment is baked into.
pub const MAX_SEGMENT_SAMPLES: usize = 64;

/// Fewest polyline samples one curved segment is baked into.
const MIN_SEGMENT_SAMPLES: usize = 8;

/// Target length of one baked sample (m): long segments get more samples.
const SAMPLE_SPACING: f32 = 0.25;

/// How a knot's handles are chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TangentMode {
    /// Smooth handles computed from the neighbouring points (the stored ones
    /// are ignored).
    #[default]
    Auto,
    /// No handles: the curve has a corner here and runs straight to the
    /// neighbours.
    Linear,
    /// The out handle as stored, the in handle its mirror image (a smooth
    /// curve with a hand-picked direction and tension).
    Mirrored,
    /// Both handles as stored (a deliberate kink).
    Broken,
}

impl TangentMode {
    /// Every mode, in menu order.
    pub const ALL: [TangentMode; 4] = [
        TangentMode::Auto,
        TangentMode::Linear,
        TangentMode::Mirrored,
        TangentMode::Broken,
    ];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            TangentMode::Auto => "Smooth (auto)",
            TangentMode::Linear => "Corner",
            TangentMode::Mirrored => "Mirrored handles",
            TangentMode::Broken => "Free handles",
        }
    }

    /// Whether the handles are edited by hand.
    pub fn has_handles(self) -> bool {
        matches!(self, TangentMode::Mirrored | TangentMode::Broken)
    }
}

/// One knot of a [`Spline`] (local space of the spline's entity).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplinePoint {
    /// Where the curve passes.
    pub position: Vec3,
    /// The handle the curve arrives along, as an offset from `position`
    /// (used by [`TangentMode::Broken`]).
    pub tangent_in: Vec3,
    /// The handle the curve leaves along, as an offset from `position`
    /// (used by [`TangentMode::Mirrored`] and [`TangentMode::Broken`]).
    pub tangent_out: Vec3,
    /// How the handles are chosen.
    pub mode: TangentMode,
}

impl Default for SplinePoint {
    fn default() -> Self {
        Self::new(Vec3::ZERO)
    }
}

impl SplinePoint {
    /// A smooth point at `position`.
    pub fn new(position: Vec3) -> Self {
        Self {
            position,
            tangent_in: Vec3::ZERO,
            tangent_out: Vec3::ZERO,
            mode: TangentMode::Auto,
        }
    }

    /// Whether every number is finite.
    pub fn is_finite(&self) -> bool {
        self.position.is_finite() && self.tangent_in.is_finite() && self.tangent_out.is_finite()
    }
}

/// A smooth curve through points placed in the scene (see the module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spline {
    /// The knots, in order, in the entity's local space.
    pub points: Vec<SplinePoint>,
    /// Join the last point back to the first.
    pub closed: bool,
}

impl Default for Spline {
    /// A gentle three-point curve a designer reshapes from there.
    fn default() -> Self {
        Self {
            points: vec![
                SplinePoint::new(Vec3::new(-4.0, 0.0, 0.0)),
                SplinePoint::new(Vec3::new(0.0, 0.0, -3.0)),
                SplinePoint::new(Vec3::new(4.0, 0.0, 0.0)),
            ],
            closed: false,
        }
    }
}

impl Spline {
    /// A spline through `positions` with smooth points.
    pub fn through(positions: impl IntoIterator<Item = Vec3>, closed: bool) -> Self {
        Self {
            points: positions.into_iter().map(SplinePoint::new).collect(),
            closed,
        }
    }

    /// The knots used for the curve: finite ones, at most
    /// [`MAX_SPLINE_POINTS`].
    fn knots(&self) -> Vec<SplinePoint> {
        self.points
            .iter()
            .filter(|p| p.is_finite())
            .take(MAX_SPLINE_POINTS)
            .copied()
            .collect()
    }

    /// Number of curve segments (between consecutive usable knots).
    pub fn segment_count(&self) -> usize {
        segment_count(self.knots().len(), self.closed)
    }

    /// The resolved `(in, out)` handle offsets of knot `i` (as the curve uses
    /// them), or `None` for an index out of range or a non-finite knot.
    pub fn handles(&self, i: usize) -> Option<(Vec3, Vec3)> {
        let p = self.points.get(i)?;
        if !p.is_finite() {
            return None;
        }
        let n = self.points.len();
        let neighbour = |j: Option<usize>| {
            j.and_then(|j| self.points.get(j))
                .filter(|q| q.is_finite())
                .map(|q| q.position)
        };
        let prev = if i > 0 {
            neighbour(Some(i - 1))
        } else if self.closed && n > 2 {
            neighbour(Some(n - 1))
        } else {
            None
        };
        let next = if i + 1 < n {
            neighbour(Some(i + 1))
        } else if self.closed && n > 2 {
            neighbour(Some(0))
        } else {
            None
        };
        Some(resolve_handles(p, prev, next))
    }

    /// Bakes the curve in the entity's local space.
    pub fn bake(&self) -> SplinePath {
        self.bake_transformed(Affine3A::IDENTITY)
    }

    /// Bakes the curve placed by `m` (the entity's world matrix): lengths are
    /// measured after the transform, so scaled splines have their real
    /// lengths.
    pub fn bake_transformed(&self, m: Affine3A) -> SplinePath {
        let knots = self.knots();
        let n = knots.len();
        let closed = self.closed && n > 2;
        let mut points = Vec::new();
        let mut knot_samples = Vec::with_capacity(n);
        if n == 0 {
            return SplinePath::from_points(points, Vec::new(), false);
        }
        let handles: Vec<(Vec3, Vec3)> = (0..n)
            .map(|i| {
                let prev = if i > 0 {
                    Some(knots[i - 1].position)
                } else if closed {
                    Some(knots[n - 1].position)
                } else {
                    None
                };
                let next = if i + 1 < n {
                    Some(knots[i + 1].position)
                } else if closed {
                    Some(knots[0].position)
                } else {
                    None
                };
                resolve_handles(&knots[i], prev, next)
            })
            .collect();
        points.push(m.transform_point3(knots[0].position));
        knot_samples.push(0);
        for s in 0..segment_count(n, closed) {
            let (a, b) = (s, (s + 1) % n);
            let p0 = knots[a].position;
            let p1 = p0 + handles[a].1;
            let p3 = knots[b].position;
            let p2 = p3 + handles[b].0;
            let straight = handles[a].1 == Vec3::ZERO && handles[b].0 == Vec3::ZERO;
            let samples = if straight {
                1
            } else {
                // The control polygon bounds the curve's length.
                let rough = m.transform_vector3(p1 - p0).length()
                    + m.transform_vector3(p2 - p1).length()
                    + m.transform_vector3(p3 - p2).length();
                ((rough / SAMPLE_SPACING).ceil() as usize)
                    .clamp(MIN_SEGMENT_SAMPLES, MAX_SEGMENT_SAMPLES)
            };
            for k in 1..=samples {
                let t = k as f32 / samples as f32;
                points.push(m.transform_point3(bezier(p0, p1, p2, p3, t)));
            }
            if b != 0 {
                knot_samples.push(points.len() - 1);
            }
        }
        SplinePath::from_points(points, knot_samples, closed)
    }

    /// Where a new point goes after knot `after` (the end of the spline when
    /// `None` or out of range): halfway along the next segment, or one
    /// segment's length past the last point (4 m along -Z on an empty or
    /// single-point spline). Returns the index the point should take.
    pub fn insertion(&self, after: Option<usize>) -> (usize, Vec3) {
        let n = self.points.len();
        let last = n.checked_sub(1);
        let i = after.filter(|&i| i < n).or(last);
        let Some(i) = i else {
            return (0, Vec3::ZERO);
        };
        let p = self.points[i].position;
        let has_next = i + 1 < n || (self.closed && n > 2);
        if has_next {
            // Halfway along the curve between this knot and the next.
            let path = self.bake();
            if let (Some(d0), Some(d1)) = (path.knot_distance(i), path.knot_distance(i + 1)) {
                let d1 = if d1 <= d0 { path.length() } else { d1 };
                return (i + 1, path.point_at((d0 + d1) * 0.5));
            }
            let q = self.points[(i + 1) % n].position;
            return (i + 1, (p + q) * 0.5);
        }
        let step = match i.checked_sub(1).map(|j| self.points[j].position) {
            Some(prev) if (p - prev).length_squared() > 1e-6 => p - prev,
            _ => Vec3::new(0.0, 0.0, -4.0),
        };
        (i + 1, p + step)
    }

    /// Adds a smooth point after knot `after` (see [`Spline::insertion`]) and
    /// returns its index.
    pub fn insert_after(&mut self, after: Option<usize>) -> usize {
        let (i, p) = self.insertion(after);
        self.points.insert(i, SplinePoint::new(p));
        i
    }
}

/// Segments of a spline with `n` knots.
fn segment_count(n: usize, closed: bool) -> usize {
    match n {
        0 | 1 => 0,
        2 => 1,
        _ if closed => n,
        _ => n - 1,
    }
}

/// The `(in, out)` handle offsets of a knot with the given neighbours.
fn resolve_handles(p: &SplinePoint, prev: Option<Vec3>, next: Option<Vec3>) -> (Vec3, Vec3) {
    match p.mode {
        TangentMode::Linear => (Vec3::ZERO, Vec3::ZERO),
        TangentMode::Mirrored => (-p.tangent_out, p.tangent_out),
        TangentMode::Broken => (p.tangent_in, p.tangent_out),
        TangentMode::Auto => {
            let pos = p.position;
            // Direction through the point; each handle a third of the way to
            // its neighbour, so uneven spacing never overshoots.
            let dir = match (prev, next) {
                (Some(a), Some(b)) => (b - a).normalize_or_zero(),
                (None, Some(b)) => (b - pos).normalize_or_zero(),
                (Some(a), None) => (pos - a).normalize_or_zero(),
                (None, None) => Vec3::ZERO,
            };
            let back = prev.map_or(0.0, |a| (pos - a).length() / 3.0);
            let fore = next.map_or(0.0, |b| (b - pos).length() / 3.0);
            (-dir * back, dir * fore)
        }
    }
}

/// A point of the cubic Bézier `p0..p3` at `t`.
fn bezier(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, t: f32) -> Vec3 {
    let u = 1.0 - t;
    p0 * (u * u * u) + p1 * (3.0 * u * u * t) + p2 * (3.0 * u * t * t) + p3 * (t * t * t)
}

/// A spline baked into a polyline with cumulative lengths, addressed by
/// distance along it (see the module docs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SplinePath {
    points: Vec<Vec3>,
    distances: Vec<f32>,
    knots: Vec<usize>,
    closed: bool,
}

impl SplinePath {
    /// A path through `points` (already ordered; a closed path repeats its
    /// first point at the end). `knots` are the sample indices of the knots.
    fn from_points(points: Vec<Vec3>, knots: Vec<usize>, closed: bool) -> Self {
        let mut distances = Vec::with_capacity(points.len());
        let mut total = 0.0f32;
        for (i, p) in points.iter().enumerate() {
            if i > 0 {
                total += (*p - points[i - 1]).length();
            }
            distances.push(total);
        }
        Self {
            points,
            distances,
            knots,
            closed,
        }
    }

    /// The baked samples (a closed path ends where it starts).
    pub fn points(&self) -> &[Vec3] {
        &self.points
    }

    /// Whether the path loops.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether there is nothing to follow (no points).
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Total length (m).
    pub fn length(&self) -> f32 {
        self.distances.last().copied().unwrap_or(0.0)
    }

    /// Distance along the path of knot `i` (`None` out of range).
    pub fn knot_distance(&self, i: usize) -> Option<f32> {
        if self.closed && i == self.knots.len() {
            return Some(self.length());
        }
        self.knots.get(i).map(|&s| self.distances[s])
    }

    /// `d` brought onto the path: wrapped round a closed one, clamped to
    /// `0..=length` on an open one.
    pub fn wrap(&self, d: f32) -> f32 {
        let len = self.length();
        if !d.is_finite() || len <= 0.0 {
            return 0.0;
        }
        if self.closed {
            d.rem_euclid(len)
        } else {
            d.clamp(0.0, len)
        }
    }

    /// The sample segment containing distance `d` and how far along it.
    fn locate(&self, d: f32) -> Option<(usize, f32)> {
        if self.points.len() < 2 {
            return None;
        }
        let d = self.wrap(d);
        let i = self
            .distances
            .partition_point(|&x| x <= d)
            .clamp(1, self.points.len() - 1);
        let (d0, d1) = (self.distances[i - 1], self.distances[i]);
        let t = if d1 > d0 { (d - d0) / (d1 - d0) } else { 0.0 };
        Some((i, t.clamp(0.0, 1.0)))
    }

    /// The point `d` metres along the path (see [`SplinePath::wrap`]); the
    /// origin for an empty path.
    pub fn point_at(&self, d: f32) -> Vec3 {
        match self.locate(d) {
            Some((i, t)) => self.points[i - 1].lerp(self.points[i], t),
            None => self.points.first().copied().unwrap_or(Vec3::ZERO),
        }
    }

    /// The unit direction of travel `d` metres along the path (zero when the
    /// path has no length).
    pub fn direction_at(&self, d: f32) -> Vec3 {
        let Some((i, _)) = self.locate(d) else {
            return Vec3::ZERO;
        };
        let dir = (self.points[i] - self.points[i - 1]).normalize_or_zero();
        if dir != Vec3::ZERO {
            return dir;
        }
        // A zero-length sample (two knots on one spot): the next real one.
        self.points[i..]
            .windows(2)
            .map(|w| (w[1] - w[0]).normalize_or_zero())
            .find(|v| *v != Vec3::ZERO)
            .unwrap_or(Vec3::ZERO)
    }

    /// The distance along the path of the point nearest to `p`, and that
    /// point (`(0, origin)` for an empty path).
    pub fn closest(&self, p: Vec3) -> (f32, Vec3) {
        let Some(&first) = self.points.first() else {
            return (0.0, Vec3::ZERO);
        };
        let mut best = (0.0, first, (p - first).length_squared());
        for i in 1..self.points.len() {
            let (a, b) = (self.points[i - 1], self.points[i]);
            let ab = b - a;
            let len2 = ab.length_squared();
            let t = if len2 > 0.0 {
                ((p - a).dot(ab) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let q = a + ab * t;
            let dist2 = (p - q).length_squared();
            if dist2 < best.2 {
                let d = self.distances[i - 1] + (self.distances[i] - self.distances[i - 1]) * t;
                best = (d, q, dist2);
            }
        }
        (best.0, best.1)
    }
}

/// What a mover does at the end of its route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathMode {
    /// Stop at the end (a lift that goes up once, a "Move To").
    Once,
    /// Start again from the beginning (round a closed route, or jump back to
    /// the start of an open one).
    #[default]
    Loop,
    /// Turn round and go back, forever (a platform between two ledges, a
    /// guard pacing a corridor).
    PingPong,
}

impl PathMode {
    /// Every mode, in menu order.
    pub const ALL: [PathMode; 3] = [PathMode::Once, PathMode::Loop, PathMode::PingPong];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            PathMode::Once => "Once",
            PathMode::Loop => "Loop",
            PathMode::PingPong => "Back and forth",
        }
    }
}

/// Moves its entity along a [`Spline`] while the game runs (see the module
/// docs). An entity with a character controller walks the route through it
/// (so it collides, and an animator's speed parameter sees it walk); others
/// are placed on the curve, which carries riders when the entity is a
/// kinematic body.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathFollower {
    /// The entity with the [`Spline`] to follow.
    pub path: EntityId,
    /// Speed along the path (m/s).
    pub speed: f32,
    /// What happens at the end.
    pub mode: PathMode,
    /// Where along the path it starts (m).
    pub start_distance: f32,
    /// Seconds to wait at each end before going on (`Loop` and `PingPong`).
    pub wait_at_ends: f32,
    /// Slow down this far from each end of an open route (m; 0 moves at full
    /// speed up to the end).
    pub ease_distance: f32,
    /// Turn to face the direction of travel (-Z forward).
    pub face_direction: bool,
    /// Keep upright while facing the direction (turn round the vertical axis
    /// only); off also pitches up and down slopes, like a roller-coaster car.
    pub upright: bool,
    /// Turning speed while facing the direction (degrees/s; 0 turns at once).
    pub turn_speed: f32,
    /// Start moving when the game starts; off waits for a script's
    /// `follow_path()`.
    pub play_on_start: bool,
}

impl Default for PathFollower {
    fn default() -> Self {
        Self {
            path: EntityId::INVALID,
            speed: 3.0,
            mode: PathMode::Loop,
            start_distance: 0.0,
            wait_at_ends: 0.0,
            ease_distance: 0.0,
            face_direction: true,
            upright: true,
            turn_speed: 0.0,
            play_on_start: true,
        }
    }
}

/// Walks a nav agent from waypoint to waypoint while the game runs, waiting
/// at each (see the module docs): a patrol with several points, or a "Move
/// To" with one and [`PathMode::Once`]. Needs a [`crate::NavAgent`] on the
/// same entity and a navmesh in the scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NavPatrol {
    /// The waypoints, in world space, in order.
    pub waypoints: Vec<Vec3>,
    /// Optional route entity used instead of `waypoints`: the knots of its
    /// [`Spline`], or else the positions of its children in hierarchy order
    /// (empty marker entities a designer moves around).
    pub route: EntityId,
    /// What happens after the last waypoint.
    pub mode: PathMode,
    /// Seconds to wait at each waypoint.
    pub wait: f32,
    /// Start walking when the game starts; off waits for a script's
    /// `start_patrol()`.
    pub play_on_start: bool,
}

impl Default for NavPatrol {
    fn default() -> Self {
        Self {
            waypoints: Vec::new(),
            route: EntityId::INVALID,
            mode: PathMode::Loop,
            wait: 1.0,
            play_on_start: true,
        }
    }
}

/// The index after `i` along a route of `n` points travelled in `dir`
/// (`+1` or `-1`), and the direction after it, or `None` when a
/// [`PathMode::Once`] route is finished. Shared by the patrol and anything
/// else stepping through waypoints.
pub fn next_waypoint(i: usize, dir: i32, n: usize, mode: PathMode) -> Option<(usize, i32)> {
    if n == 0 {
        return None;
    }
    if n == 1 {
        return (mode != PathMode::Once).then_some((0, 1));
    }
    let forward = dir >= 0;
    match (mode, forward) {
        (_, true) if i + 1 < n => Some((i + 1, 1)),
        (_, false) if i > 0 => Some((i - 1, -1)),
        (PathMode::Once, _) => None,
        (PathMode::Loop, _) => Some((0, 1)),
        (PathMode::PingPong, true) => Some((n - 2, -1)),
        (PathMode::PingPong, false) => Some((1, 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn a_straight_spline_is_measured_exactly() {
        let mut s = Spline::through([Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0)], false);
        s.points[0].mode = TangentMode::Linear;
        s.points[1].mode = TangentMode::Linear;
        let path = s.bake();
        assert!(close(path.length(), 10.0));
        assert!(
            path.point_at(2.5)
                .abs_diff_eq(Vec3::new(2.5, 0.0, 0.0), 1e-4)
        );
        assert!(path.direction_at(5.0).abs_diff_eq(Vec3::X, 1e-4));
        // Clamped at both ends of an open path.
        assert!(path.point_at(-3.0).abs_diff_eq(Vec3::ZERO, 1e-4));
        assert!(
            path.point_at(99.0)
                .abs_diff_eq(Vec3::new(10.0, 0.0, 0.0), 1e-4)
        );
    }

    #[test]
    fn smooth_points_pass_through_every_knot_without_overshooting() {
        let s = Spline::through(
            [
                Vec3::ZERO,
                Vec3::new(4.0, 0.0, 0.0),
                Vec3::new(4.5, 0.0, 4.0),
                Vec3::new(20.0, 0.0, 4.0),
            ],
            false,
        );
        let path = s.bake();
        for (i, k) in s.points.iter().enumerate() {
            let d = path.knot_distance(i).unwrap();
            assert!(path.point_at(d).abs_diff_eq(k.position, 1e-3), "knot {i}");
        }
        // Uneven spacing: the curve stays inside the points' bounds (plus a
        // little), unlike a plain Catmull-Rom.
        for p in path.points() {
            assert!(p.x > -0.6 && p.x < 20.1 && p.z > -0.6 && p.z < 4.6, "{p}");
        }
        // Longer than the straight chords, shorter than a detour.
        let chords = 4.0 + Vec3::new(0.5, 0.0, 4.0).length() + 15.5;
        assert!(path.length() > chords && path.length() < chords * 1.2);
    }

    #[test]
    fn closed_splines_wrap_round() {
        let s = Spline::through(
            [
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(4.0, 0.0, 0.0),
                Vec3::new(4.0, 0.0, 4.0),
                Vec3::new(0.0, 0.0, 4.0),
            ],
            true,
        );
        let path = s.bake();
        assert!(path.is_closed());
        let len = path.length();
        // A smooth loop through a square's corners bulges out like the
        // circle through them (17.8 m).
        assert!(len > 16.0 && len < 18.0, "{len}");
        assert!(
            path.point_at(len + 1.0)
                .abs_diff_eq(path.point_at(1.0), 1e-4)
        );
        assert!(
            path.point_at(-1.0)
                .abs_diff_eq(path.point_at(len - 1.0), 1e-4)
        );
        assert_eq!(path.points().first(), path.points().last());
        assert!(close(path.knot_distance(4).unwrap(), len));
    }

    #[test]
    fn handles_follow_their_mode() {
        let mut s = Spline::through([Vec3::ZERO, Vec3::X * 3.0, Vec3::new(3.0, 0.0, 3.0)], false);
        let (i, o) = s.handles(1).unwrap();
        assert!(close(i.length(), 1.0) && close(o.length(), 1.0));
        s.points[1].mode = TangentMode::Linear;
        assert_eq!(s.handles(1), Some((Vec3::ZERO, Vec3::ZERO)));
        s.points[1].mode = TangentMode::Mirrored;
        s.points[1].tangent_out = Vec3::Y;
        assert_eq!(s.handles(1), Some((-Vec3::Y, Vec3::Y)));
        s.points[1].mode = TangentMode::Broken;
        s.points[1].tangent_in = Vec3::Z;
        assert_eq!(s.handles(1), Some((Vec3::Z, Vec3::Y)));
        assert_eq!(s.handles(7), None);
    }

    #[test]
    fn scale_changes_the_measured_length() {
        let s = Spline::through([Vec3::ZERO, Vec3::X], false);
        let path = s.bake_transformed(Affine3A::from_scale(Vec3::splat(4.0)));
        assert!(close(path.length(), 4.0));
    }

    #[test]
    fn closest_point_finds_the_nearest_distance() {
        let s = Spline::through([Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0)], false);
        let path = s.bake();
        let (d, p) = path.closest(Vec3::new(6.0, 3.0, 0.0));
        assert!(close(d, 6.0));
        assert!(p.abs_diff_eq(Vec3::new(6.0, 0.0, 0.0), 1e-3));
    }

    #[test]
    fn garbage_points_are_skipped_and_empty_splines_are_safe() {
        let mut s = Spline::through([Vec3::ZERO, Vec3::X * 2.0], false);
        s.points.insert(1, SplinePoint::new(Vec3::splat(f32::NAN)));
        let path = s.bake();
        assert!(close(path.length(), 2.0));
        let empty = Spline::through([], false).bake();
        assert!(empty.is_empty());
        assert_eq!(empty.point_at(3.0), Vec3::ZERO);
        assert_eq!(empty.direction_at(3.0), Vec3::ZERO);
        assert_eq!(empty.length(), 0.0);
        let one = Spline::through([Vec3::ONE], false).bake();
        assert_eq!(one.point_at(1.0), Vec3::ONE);
        assert_eq!(one.length(), 0.0);
        assert_eq!(empty.wrap(f32::NAN), 0.0);
    }

    #[test]
    fn baking_is_bounded() {
        let s = Spline::through(
            (0..5000).map(|i| Vec3::new(i as f32 * 1000.0, 0.0, (i % 2) as f32 * 1000.0)),
            false,
        );
        let path = s.bake();
        assert!(path.points().len() <= MAX_SPLINE_POINTS * MAX_SEGMENT_SAMPLES + 1);
    }

    #[test]
    fn new_points_go_after_the_chosen_one() {
        let mut s = Spline::through([Vec3::ZERO, Vec3::new(4.0, 0.0, 0.0)], false);
        // At the end: one more step the same way.
        let i = s.insert_after(None);
        assert_eq!(i, 2);
        assert!(
            s.points[2]
                .position
                .abs_diff_eq(Vec3::new(8.0, 0.0, 0.0), 1e-4)
        );
        // In the middle: halfway along the segment.
        let i = s.insert_after(Some(0));
        assert_eq!(i, 1);
        assert!(
            s.points[1]
                .position
                .abs_diff_eq(Vec3::new(2.0, 0.0, 0.0), 1e-2)
        );
        let mut empty = Spline::through([], false);
        assert_eq!(empty.insert_after(None), 0);
        assert_eq!(empty.insert_after(None), 1);
        assert!(
            empty.points[1]
                .position
                .abs_diff_eq(Vec3::new(0.0, 0.0, -4.0), 1e-4)
        );
    }

    #[test]
    fn waypoints_step_by_mode() {
        assert_eq!(next_waypoint(0, 1, 3, PathMode::Once), Some((1, 1)));
        assert_eq!(next_waypoint(2, 1, 3, PathMode::Once), None);
        assert_eq!(next_waypoint(2, 1, 3, PathMode::Loop), Some((0, 1)));
        assert_eq!(next_waypoint(2, 1, 3, PathMode::PingPong), Some((1, -1)));
        assert_eq!(next_waypoint(1, -1, 3, PathMode::PingPong), Some((0, -1)));
        assert_eq!(next_waypoint(0, -1, 3, PathMode::PingPong), Some((1, 1)));
        assert_eq!(next_waypoint(0, 1, 1, PathMode::Once), None);
        assert_eq!(next_waypoint(0, 1, 1, PathMode::Loop), Some((0, 1)));
        assert_eq!(next_waypoint(0, 1, 0, PathMode::Loop), None);
    }

    #[test]
    fn components_round_trip_through_ron() {
        let mut s = Spline::default();
        s.points[1].mode = TangentMode::Broken;
        s.closed = true;
        let text = ron::to_string(&s).unwrap();
        assert_eq!(ron::from_str::<Spline>(&text).unwrap(), s);
        let f = PathFollower {
            mode: PathMode::PingPong,
            ..PathFollower::default()
        };
        let text = ron::to_string(&f).unwrap();
        assert_eq!(ron::from_str::<PathFollower>(&text).unwrap(), f);
        // Missing fields take their defaults.
        let p: NavPatrol = ron::from_str("(wait: 2.0)").unwrap();
        assert_eq!(p.wait, 2.0);
        assert!(p.play_on_start);
    }
}
