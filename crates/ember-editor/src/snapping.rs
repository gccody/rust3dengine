//! Level-design snapping math: vertex snapping, surface placement, snapping
//! to neighbouring objects' bounds, rigid group moves and snap-step
//! stepping.
//!
//! Kept free of egui and of the editor state so every rule can be unit
//! tested. [`crate::core`] gathers the geometry (mesh vertices, ray hits)
//! and the viewport feeds the cursor in; the decisions — which vertex is
//! "under the cursor", where an object rests on a surface, how the rest of
//! a selection follows — are made here.

use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;

use crate::camera::world_to_screen;

/// Smallest snap step any tool accepts.
pub const MIN_SNAP_STEP: f32 = 0.001;
/// Largest translation / scale snap step.
pub const MAX_SNAP_STEP: f32 = 1000.0;
/// Largest rotation snap step (degrees).
pub const MAX_ROTATE_STEP: f32 = 180.0;
/// Default screen radius (pixels) within which a vertex counts as "under
/// the cursor".
pub const VERTEX_PICK_PIXELS: f32 = 18.0;

/// Intersects a ray with a triangle (both sides). Returns the ray
/// parameter `t >= 0` and the unit face normal oriented against the ray, so
/// it always points to the side the ray came from.
pub fn ray_triangle(o: Vec3, d: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<(f32, Vec3)> {
    let e1 = b - a;
    let e2 = c - a;
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - a;
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv;
    if t < 0.0 || !t.is_finite() {
        return None;
    }
    let mut n = e1.cross(e2).normalize_or_zero();
    if n == Vec3::ZERO {
        return None;
    }
    if n.dot(d) > 0.0 {
        n = -n;
    }
    Some((t, n))
}

/// The point among `points` whose projection lies closest to `cursor`
/// (viewport pixels), within `max_pixels`. Among points at (almost) the same
/// screen distance the one nearest the camera wins. Points behind the
/// camera are ignored. Returns the point and its screen distance.
pub fn nearest_on_screen(
    points: impl IntoIterator<Item = Vec3>,
    camera: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
    max_pixels: f32,
) -> Option<(Vec3, f32)> {
    let mut best: Option<(Vec3, f32, f32)> = None;
    for p in points {
        let Some(s) = world_to_screen(camera, p, viewport) else {
            continue;
        };
        let d = s.distance(cursor);
        if !d.is_finite() || d > max_pixels {
            continue;
        }
        let depth = (p - camera.position).length_squared();
        let better = match best {
            None => true,
            Some((_, bd, bdepth)) => d < bd - 0.5 || (d <= bd + 0.5 && depth < bdepth),
        };
        if better {
            best = Some((p, d, depth));
        }
    }
    best.map(|(p, d, _)| (p, d))
}

/// The point among `points` nearest to `target` in world space, if any lies
/// within `max_distance`.
pub fn nearest_point(
    points: impl IntoIterator<Item = Vec3>,
    target: Vec3,
    max_distance: f32,
) -> Option<Vec3> {
    let mut best: Option<(Vec3, f32)> = None;
    for p in points {
        let d = p.distance_squared(target);
        if d <= max_distance * max_distance && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((p, d));
        }
    }
    best.map(|(p, _)| p)
}

/// Turns `rotation` by the smallest rotation that makes its local up (+Y)
/// point along `normal`, keeping the heading as far as possible.
pub fn align_up_to(rotation: Quat, normal: Vec3) -> Quat {
    let n = normal.normalize_or_zero();
    if n == Vec3::ZERO {
        return rotation;
    }
    let up = rotation * Vec3::Y;
    (Quat::from_rotation_arc(up, n) * rotation).normalize()
}

/// Where an object goes when placed on a surface.
///
/// `points` are the object's vertices relative to its pivot at the start
/// of the move (world orientation, unrotated by the move). The object is
/// rotated (when `align`, so its up follows `normal`) and then pushed along
/// `normal` until its lowest point along the normal touches `hit`. Without
/// geometry the pivot itself lands on the surface. Returns the new pivot
/// position and world rotation.
pub fn surface_placement(
    hit: Vec3,
    normal: Vec3,
    start_rotation: Quat,
    align: bool,
    points: &[Vec3],
) -> (Vec3, Quat) {
    let n = normal.normalize_or_zero();
    let n = if n == Vec3::ZERO { Vec3::Y } else { n };
    let rotation = if align {
        align_up_to(start_rotation, n)
    } else {
        start_rotation
    };
    let delta = (rotation * start_rotation.inverse()).normalize();
    let lowest = points
        .iter()
        .map(|p| n.dot(delta * *p))
        .fold(f32::INFINITY, f32::min);
    let lift = if lowest.is_finite() { -lowest } else { 0.0 };
    (hit + n * lift, rotation)
}

/// Where a dropped or placed object goes on a surface: with `align` it
/// tilts with the surface as it stands on level ground (the turn from
/// world up to `normal` applied to its own rotation, Unreal's "rotate to
/// surface normal": level ground keeps its rotation, a slope tilts it, a
/// wall makes it stick out), then it is pushed along the normal until its
/// lowest point touches `hit`. Without, it keeps `start_rotation` and is
/// pushed along the normal only. `points` are its vertices relative to the
/// pivot in world orientation. Returns the pivot position and rotation.
pub fn drop_placement(
    hit: Vec3,
    normal: Vec3,
    start_rotation: Quat,
    align: bool,
    points: &[Vec3],
) -> (Vec3, Quat) {
    let n = normal.normalize_or_zero();
    let n = if n == Vec3::ZERO { Vec3::Y } else { n };
    if !align {
        return surface_placement(hit, n, start_rotation, false, points);
    }
    let turn = Quat::from_rotation_arc(Vec3::Y, n);
    let rotation = (turn * start_rotation).normalize();
    let turned: Vec<Vec3> = points.iter().map(|p| turn * *p).collect();
    let (pos, _) = surface_placement(hit, n, rotation, false, &turned);
    (pos, rotation)
}

/// A rigid move of a group: where a member that started at `position` /
/// `rotation` ends up when the group's pivot moves from `pivot_start` to
/// `pivot_end` while turning by `turn`.
pub fn rigid_follow(
    position: Vec3,
    rotation: Quat,
    pivot_start: Vec3,
    pivot_end: Vec3,
    turn: Quat,
) -> (Vec3, Quat) {
    (
        pivot_end + turn * (position - pivot_start),
        (turn * rotation).normalize(),
    )
}

/// Turns smaller than this (radians) count as no turn at all.
pub const NO_TURN: f32 = 1e-5;

/// The local rotation of an object after its world placement turns by
/// `turn`, given its current `local` rotation and its parent's world
/// rotation. Worked out on the local rotation instead of a decomposed world
/// matrix, so mirrored (negative) scales and non-uniformly scaled parents
/// keep their orientation; with no turn the rotation is returned unchanged.
pub fn turned_local_rotation(local: Quat, parent_rotation: Quat, turn: Quat) -> Quat {
    if turn.angle_between(Quat::IDENTITY) <= NO_TURN {
        return local;
    }
    (parent_rotation.inverse() * turn * parent_rotation * local).normalize()
}

/// Halves a snap step, staying within `MIN_SNAP_STEP..=max`.
pub fn halve_step(step: f32, max: f32) -> f32 {
    clamp_step(step * 0.5, max)
}

/// Doubles a snap step, staying within `MIN_SNAP_STEP..=max`.
pub fn double_step(step: f32, max: f32) -> f32 {
    clamp_step(step * 2.0, max)
}

/// Clamps a typed or computed snap step into `MIN_SNAP_STEP..=max`
/// (non-finite values become the minimum).
pub fn clamp_step(step: f32, max: f32) -> f32 {
    if step.is_finite() {
        step.clamp(MIN_SNAP_STEP, max.max(MIN_SNAP_STEP))
    } else {
        MIN_SNAP_STEP
    }
}

/// Moves `p` onto the grid of `step` within the surface whose normal is
/// `normal`: the two coordinates across the surface are rounded to the
/// step, the one along the surface's dominant axis (height on a floor,
/// depth on a wall) is kept so the point stays on the surface. Invalid
/// steps return `p` unchanged.
pub fn snap_on_surface(p: Vec3, normal: Vec3, step: f32) -> Vec3 {
    if !(step.is_finite() && step > 0.0) || !p.is_finite() {
        return p;
    }
    let n = normal.abs();
    let keep = if n.y >= n.x && n.y >= n.z {
        1
    } else if n.x >= n.z {
        0
    } else {
        2
    };
    let mut out = p;
    for a in 0..3 {
        if a != keep {
            out[a] = (p[a] / step).round() * step;
        }
    }
    out
}

/// Screen distance (pixels) within which a moved object's face snaps to a
/// neighbour's face, edge or centre ([`snap_bounds`]).
pub const OBJECT_SNAP_PIXELS: f32 = 12.0;

/// An axis-aligned box in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    /// Lowest corner.
    pub min: Vec3,
    /// Highest corner.
    pub max: Vec3,
}

impl Aabb {
    /// The box around `points` (`None` without any finite point).
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Option<Aabb> {
        let mut out: Option<Aabb> = None;
        for p in points.into_iter().filter(|p| p.is_finite()) {
            out = Some(match out {
                Some(b) => Aabb {
                    min: b.min.min(p),
                    max: b.max.max(p),
                },
                None => Aabb { min: p, max: p },
            });
        }
        out
    }

    /// The box moved by `d`.
    pub fn translated(self, d: Vec3) -> Aabb {
        Aabb {
            min: self.min + d,
            max: self.max + d,
        }
    }

    /// The centre.
    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// Do the two boxes overlap on world axis `a`, allowing a gap of `slack`?
    pub fn overlaps_on(self, other: Aabb, a: usize, slack: f32) -> bool {
        self.min[a] <= other.max[a] + slack && self.max[a] >= other.min[a] - slack
    }

    /// The smallest distance between the two boxes (0 when they touch or
    /// overlap).
    pub fn distance(self, other: Aabb) -> f32 {
        let gap = (other.min - self.max)
            .max(self.min - other.max)
            .max(Vec3::ZERO);
        gap.length()
    }
}

/// How a moved box met a neighbour on one axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundsSnapKind {
    /// Opposite faces meet: the boxes sit against each other (a ramp's top
    /// end against a platform's side).
    Touch,
    /// Same-side faces line up: the boxes are flush (two walls in a row,
    /// a ramp's top at a platform's height).
    Flush,
    /// The centres line up.
    Centre,
}

/// One axis a bounds snap locked: on world axis `axis` the moved box's
/// plane now lies at `value`, against neighbour `neighbour` (an index into
/// the boxes passed to [`snap_bounds`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoundsSnap {
    /// World axis (0 = X, 1 = Y, 2 = Z).
    pub axis: usize,
    /// The plane both boxes now share on that axis.
    pub value: f32,
    /// Which neighbour it snapped to.
    pub neighbour: usize,
    /// How they met.
    pub kind: BoundsSnapKind,
}

/// Snaps a moved box to its neighbours: on each world axis that `free`
/// allows, the box's faces (and centre) move onto a neighbour's faces (or
/// centre) when one lies within `threshold`, so pieces meet end to end,
/// sit flush or line up without overlapping or leaving slivers. Faces,
/// edges and corners follow: snapping two axes at once lines up an edge,
/// three a corner. Only neighbours the box is next to on the other axes
/// count (within `threshold`), so far-away objects do not pull.
///
/// Returns the correction to add to the box's motion and the axes that
/// snapped (at most one per axis, nearest first; meeting faces win ties
/// over flush faces, which win over centres).
pub fn snap_bounds(
    moving: Aabb,
    neighbours: &[Aabb],
    free: [bool; 3],
    threshold: f32,
) -> (Vec3, Vec<BoundsSnap>) {
    let mut correction = Vec3::ZERO;
    let mut snaps = Vec::new();
    if !(threshold.is_finite() && threshold > 0.0) || !moving.min.is_finite() {
        return (correction, snaps);
    }
    for a in (0..3).filter(|&a| free[a]) {
        let (b, c) = ((a + 1) % 3, (a + 2) % 3);
        // (score, shift, snap): ties prefer meeting faces, then flush.
        let mut best: Option<(f32, f32, BoundsSnap)> = None;
        for (i, n) in neighbours.iter().enumerate() {
            if !(n.min.is_finite() && n.max.is_finite())
                || !moving.overlaps_on(*n, b, threshold)
                || !moving.overlaps_on(*n, c, threshold)
            {
                continue;
            }
            let (mc, nc) = (moving.center()[a], n.center()[a]);
            let candidates = [
                (moving.min[a], n.max[a], BoundsSnapKind::Touch, 0.0),
                (moving.max[a], n.min[a], BoundsSnapKind::Touch, 0.0),
                (moving.min[a], n.min[a], BoundsSnapKind::Flush, 1e-4),
                (moving.max[a], n.max[a], BoundsSnapKind::Flush, 1e-4),
                (mc, nc, BoundsSnapKind::Centre, 2e-4),
            ];
            for (from, to, kind, bias) in candidates {
                let shift = to - from;
                let score = shift.abs() + bias * threshold;
                if shift.abs() <= threshold && best.is_none_or(|(s, _, _)| score < s) {
                    let snap = BoundsSnap {
                        axis: a,
                        value: to,
                        neighbour: i,
                        kind,
                    };
                    best = Some((score, shift, snap));
                }
            }
        }
        if let Some((_, shift, snap)) = best {
            correction[a] = shift;
            snaps.push(snap);
        }
    }
    (correction, snaps)
}

/// The gap along world axis `a` between `moving` and the nearest
/// neighbour beside it on that axis (one it overlaps on the other two
/// axes), with that neighbour's index: what a level designer reads while
/// sliding a piece towards another. `None` when nothing lies that way or
/// the boxes already overlap.
pub fn nearest_gap(moving: Aabb, neighbours: &[Aabb], a: usize) -> Option<(f32, usize)> {
    let (b, c) = ((a + 1) % 3, (a + 2) % 3);
    let mut best: Option<(f32, usize)> = None;
    for (i, n) in neighbours.iter().enumerate() {
        if !moving.overlaps_on(*n, b, 0.0) || !moving.overlaps_on(*n, c, 0.0) {
            continue;
        }
        let gap = (n.min[a] - moving.max[a]).max(moving.min[a] - n.max[a]);
        if gap.is_finite() && gap > 1e-5 && best.is_none_or(|(g, _)| gap < g) {
            best = Some((gap, i));
        }
    }
    best
}

/// A ledge a blockout size handle snapped to: where along the handle's
/// line it stopped and which neighbour it met.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LedgeSnap {
    /// Distance along the handle's axis from where the drag started.
    pub along: f32,
    /// Index of the neighbour box.
    pub neighbour: usize,
}

/// Snapping a blockout piece's size handle to the ledges and faces of
/// nearby objects: a ramp's top to a deck's height, its end against the
/// deck's side, stairs to a platform's edge (ProBuilder's and Hammer's
/// "snap to geometry" while sizing a brush).
///
/// The handle moves along the line `origin + axis * along` (`axis` unit,
/// world space) and is now at `along`. Neighbours whose box comes within
/// `slack` of that line offer the planes of their faces across it (the
/// projections of their corners: a top is a ledge for an upward handle,
/// a side for a sideways one). The nearest offer within `reach` of
/// `along` wins. `None` when nothing is that close.
pub fn ledge_snap(
    origin: Vec3,
    axis: Vec3,
    along: f32,
    neighbours: &[Aabb],
    slack: f32,
    reach: f32,
) -> Option<LedgeSnap> {
    if !(axis.is_finite() && along.is_finite() && reach > 0.0) {
        return None;
    }
    let mut best: Option<(f32, LedgeSnap)> = None;
    for (i, n) in neighbours.iter().enumerate() {
        let grown = Aabb {
            min: n.min - Vec3::splat(slack),
            max: n.max + Vec3::splat(slack),
        };
        if !line_meets_box(origin, axis, grown) {
            continue;
        }
        for c in 0..8 {
            let corner = Vec3::new(
                if c & 1 == 0 { n.min.x } else { n.max.x },
                if c & 2 == 0 { n.min.y } else { n.max.y },
                if c & 4 == 0 { n.min.z } else { n.max.z },
            );
            let at = (corner - origin).dot(axis);
            let d = (at - along).abs();
            if at.is_finite() && d <= reach && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((
                    d,
                    LedgeSnap {
                        along: at,
                        neighbour: i,
                    },
                ));
            }
        }
    }
    best.map(|(_, s)| s)
}

/// Does the infinite line `origin + axis * t` pass through `b`?
fn line_meets_box(origin: Vec3, axis: Vec3, b: Aabb) -> bool {
    let (mut lo, mut hi) = (f32::NEG_INFINITY, f32::INFINITY);
    for k in 0..3 {
        if axis[k].abs() < 1e-6 {
            if origin[k] < b.min[k] || origin[k] > b.max[k] {
                return false;
            }
            continue;
        }
        let (t0, t1) = (
            (b.min[k] - origin[k]) / axis[k],
            (b.max[k] - origin[k]) / axis[k],
        );
        lo = lo.max(t0.min(t1));
        hi = hi.min(t0.max(t1));
    }
    lo <= hi
}

/// World units one screen pixel spans at `point` (for turning pixel
/// thresholds into distances). `None` behind the camera or for a
/// degenerate viewport.
pub fn world_per_pixel(cam: &CameraDesc, point: Vec3, viewport: Vec2) -> Option<f32> {
    if viewport.y.is_nan() || viewport.y <= 0.0 {
        return None;
    }
    if let Some(h) = cam.ortho_half_height {
        return (h.is_finite() && h > 0.0).then(|| 2.0 * h / viewport.y);
    }
    let depth = -cam.view.transform_point3(point).z;
    let v = 2.0 * depth * (cam.fov_y_radians * 0.5).tan() / viewport.y;
    (depth > 0.0 && v.is_finite() && v > 0.0).then_some(v)
}

/// World offsets of the copies an array duplicate makes: `offset`,
/// `2 × offset`, ..., `count × offset`.
pub fn array_offsets(count: usize, offset: Vec3) -> Vec<Vec3> {
    (1..=count).map(|i| offset * i as f32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_objects_tilt_with_the_surface_only_when_aligned() {
        // A 1 m cube around its pivot.
        let cube: Vec<Vec3> = (0..8)
            .map(|i| {
                Vec3::new(
                    if i & 1 == 0 { -0.5 } else { 0.5 },
                    if i & 2 == 0 { -0.5 } else { 0.5 },
                    if i & 4 == 0 { -0.5 } else { 0.5 },
                )
            })
            .collect();
        let hit = Vec3::new(1.0, 2.0, 3.0);
        let yaw = Quat::from_rotation_y(0.7);
        // Level ground: aligned or not, the object keeps its rotation.
        let (pos, rot) = drop_placement(hit, Vec3::Y, yaw, true, &cube);
        assert!(rot.abs_diff_eq(yaw, 1e-5));
        assert!(pos.abs_diff_eq(hit + Vec3::Y * 0.5, 1e-4), "{pos}");
        // A wall facing +X: the object sticks out of it, heading kept as far
        // as the turn allows; its base touches the wall.
        let (pos, rot) = drop_placement(hit, Vec3::X, Quat::IDENTITY, true, &cube);
        assert!((rot * Vec3::Y).abs_diff_eq(Vec3::X, 1e-5));
        assert!(pos.abs_diff_eq(hit + Vec3::X * 0.5, 1e-4), "{pos}");
        // Not aligned: rotation kept, pushed out along the normal.
        let (_, rot) = drop_placement(hit, Vec3::X, yaw, false, &cube);
        assert_eq!(rot, yaw);
        // A degenerate normal counts as up.
        let (pos, _) = drop_placement(hit, Vec3::ZERO, Quat::IDENTITY, true, &cube);
        assert!(pos.abs_diff_eq(hit + Vec3::Y * 0.5, 1e-4));
    }
    use ember_runtime::core::glam::Affine3A;

    fn camera() -> CameraDesc {
        CameraDesc::look_at(
            Vec3::new(0.0, 0.0, 10.0),
            Vec3::ZERO,
            60f32.to_radians(),
            0.1,
            100.0,
        )
    }

    #[test]
    fn ray_hits_triangles_from_both_sides() {
        let (a, b, c) = (
            Vec3::new(-1.0, 0.0, -1.0),
            Vec3::new(1.0, 0.0, -1.0),
            Vec3::new(0.0, 0.0, 1.0),
        );
        let (t, n) = ray_triangle(Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, a, b, c).unwrap();
        assert!((t - 5.0).abs() < 1e-5);
        assert!(n.abs_diff_eq(Vec3::Y, 1e-5), "{n}");
        let (_, n) = ray_triangle(Vec3::new(0.0, -5.0, 0.0), Vec3::Y, a, b, c).unwrap();
        assert!(
            n.abs_diff_eq(Vec3::NEG_Y, 1e-5),
            "normal faces the ray: {n}"
        );
        // Misses: outside, parallel, behind the origin, degenerate.
        assert!(ray_triangle(Vec3::new(3.0, 5.0, 0.0), Vec3::NEG_Y, a, b, c).is_none());
        assert!(ray_triangle(Vec3::new(0.0, 5.0, 0.0), Vec3::X, a, b, c).is_none());
        assert!(ray_triangle(Vec3::new(0.0, 5.0, 0.0), Vec3::Y, a, b, c).is_none());
        assert!(ray_triangle(Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, a, a, a).is_none());
    }

    #[test]
    fn nearest_on_screen_prefers_closest_pixel_then_depth() {
        let cam = camera();
        let vp = Vec2::new(800.0, 600.0);
        let center = Vec2::new(400.0, 300.0);
        // The point straight ahead projects to the centre.
        let (p, d) = nearest_on_screen(
            [Vec3::new(2.0, 0.0, 0.0), Vec3::ZERO],
            &cam,
            vp,
            center,
            10.0,
        )
        .unwrap();
        assert_eq!(p, Vec3::ZERO);
        assert!(d < 0.01);
        // Two points on the same line of sight: the nearer one wins.
        let (p, _) = nearest_on_screen(
            [Vec3::new(0.0, 0.0, -5.0), Vec3::new(0.0, 0.0, 5.0)],
            &cam,
            vp,
            center,
            10.0,
        )
        .unwrap();
        assert_eq!(p, Vec3::new(0.0, 0.0, 5.0));
        // Out of reach, or behind the camera.
        assert!(nearest_on_screen([Vec3::new(3.0, 0.0, 0.0)], &cam, vp, center, 10.0).is_none());
        assert!(nearest_on_screen([Vec3::new(0.0, 0.0, 20.0)], &cam, vp, center, 10.0).is_none());
        assert!(nearest_on_screen(Vec::<Vec3>::new(), &cam, vp, center, 10.0).is_none());
    }

    #[test]
    fn nearest_point_respects_the_radius() {
        let pts = [Vec3::X, Vec3::new(5.0, 0.0, 0.0)];
        assert_eq!(
            nearest_point(pts, Vec3::new(4.0, 0.0, 0.0), 2.0),
            Some(pts[1])
        );
        assert_eq!(nearest_point(pts, Vec3::ZERO, 10.0), Some(Vec3::X));
        assert_eq!(nearest_point(pts, Vec3::new(3.0, 0.0, 0.0), 0.5), None);
    }

    #[test]
    fn aligning_keeps_heading() {
        let yaw = Quat::from_rotation_y(0.7);
        let q = align_up_to(yaw, Vec3::Y);
        assert!(q.abs_diff_eq(yaw, 1e-5));
        let n = Vec3::new(0.0, 1.0, 1.0).normalize();
        let q = align_up_to(Quat::IDENTITY, n);
        assert!((q * Vec3::Y).abs_diff_eq(n, 1e-5));
        // X stays horizontal for a tilt around X.
        assert!((q * Vec3::X).abs_diff_eq(Vec3::X, 1e-5));
        assert_eq!(align_up_to(yaw, Vec3::ZERO), yaw);
    }

    #[test]
    fn placement_rests_the_lowest_point_on_the_surface() {
        // A unit cube whose pivot is its centre.
        let cube: Vec<Vec3> = (0..8)
            .map(|i| {
                Vec3::new(
                    if i & 1 == 0 { -0.5 } else { 0.5 },
                    if i & 2 == 0 { -0.5 } else { 0.5 },
                    if i & 4 == 0 { -0.5 } else { 0.5 },
                )
            })
            .collect();
        let hit = Vec3::new(1.0, 2.0, 3.0);
        let (p, r) = surface_placement(hit, Vec3::Y, Quat::IDENTITY, false, &cube);
        assert!(p.abs_diff_eq(Vec3::new(1.0, 2.5, 3.0), 1e-5), "{p}");
        assert_eq!(r, Quat::IDENTITY);
        // On a wall facing +X, aligned: the cube lies against the wall.
        let (p, r) = surface_placement(hit, Vec3::X, Quat::IDENTITY, true, &cube);
        assert!(p.abs_diff_eq(Vec3::new(1.5, 2.0, 3.0), 1e-5), "{p}");
        assert!((r * Vec3::Y).abs_diff_eq(Vec3::X, 1e-5));
        // Not aligned: still pushed out of the wall by half its width.
        let (p, r) = surface_placement(hit, Vec3::X, Quat::IDENTITY, false, &cube);
        assert!(p.abs_diff_eq(Vec3::new(1.5, 2.0, 3.0), 1e-5));
        assert_eq!(r, Quat::IDENTITY);
        // Without geometry the pivot lands on the surface; a zero normal
        // means "up".
        let (p, _) = surface_placement(hit, Vec3::ZERO, Quat::IDENTITY, true, &[]);
        assert_eq!(p, hit);
        // A pivot at the bottom (e.g. stairs) needs no lift.
        let stairs = [Vec3::ZERO, Vec3::new(1.0, 1.2, 2.0)];
        let (p, _) = surface_placement(hit, Vec3::Y, Quat::IDENTITY, false, &stairs);
        assert!(p.abs_diff_eq(hit, 1e-6));
    }

    #[test]
    fn group_members_follow_rigidly() {
        let turn = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let (p, r) = rigid_follow(
            Vec3::new(2.0, 0.0, 0.0),
            Quat::IDENTITY,
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 0.0),
            turn,
        );
        assert!(p.abs_diff_eq(Vec3::new(0.0, 1.0, -2.0), 1e-5), "{p}");
        assert!(r.abs_diff_eq(turn, 1e-5));
        // Without a turn it is a plain translation.
        let (p, _) = rigid_follow(Vec3::X, Quat::IDENTITY, Vec3::ZERO, Vec3::Z, Quat::IDENTITY);
        assert_eq!(p, Vec3::new(1.0, 0.0, 1.0));
    }

    #[test]
    fn snap_steps_halve_and_double_within_bounds() {
        assert_eq!(halve_step(0.5, MAX_SNAP_STEP), 0.25);
        assert_eq!(double_step(0.5, MAX_SNAP_STEP), 1.0);
        assert_eq!(double_step(120.0, MAX_ROTATE_STEP), 180.0);
        assert_eq!(halve_step(0.0015, MAX_SNAP_STEP), MIN_SNAP_STEP);
        assert_eq!(double_step(800.0, MAX_SNAP_STEP), MAX_SNAP_STEP);
        assert_eq!(clamp_step(f32::NAN, MAX_SNAP_STEP), MIN_SNAP_STEP);
        assert_eq!(clamp_step(-3.0, MAX_SNAP_STEP), MIN_SNAP_STEP);
        assert_eq!(clamp_step(2.0, MAX_SNAP_STEP), 2.0);
    }

    #[test]
    fn surface_snapping_keeps_the_point_on_the_surface() {
        let p = Vec3::new(-0.039, 0.0, 0.010);
        assert_eq!(snap_on_surface(p, Vec3::Y, 0.5), Vec3::new(0.0, 0.0, 0.0));
        let p = Vec3::new(1.3, 2.37, 0.8);
        // On a floor the height stays, on a wall facing X the X stays.
        assert!(snap_on_surface(p, Vec3::Y, 0.5).abs_diff_eq(Vec3::new(1.5, 2.37, 1.0), 1e-6));
        assert!(snap_on_surface(p, Vec3::NEG_X, 0.5).abs_diff_eq(Vec3::new(1.3, 2.5, 1.0), 1e-6));
        assert!(snap_on_surface(p, Vec3::Z, 1.0).abs_diff_eq(Vec3::new(1.0, 2.0, 0.8), 1e-6));
        // A tilted ramp counts as a floor.
        let ramp = Vec3::new(0.0, 0.9, 0.4).normalize();
        assert_eq!(snap_on_surface(p, ramp, 0.5).y, 2.37);
        // Bad steps change nothing.
        assert_eq!(snap_on_surface(p, Vec3::Y, 0.0), p);
        assert_eq!(snap_on_surface(p, Vec3::Y, f32::NAN), p);
    }

    #[test]
    fn array_offsets_accumulate() {
        let o = array_offsets(3, Vec3::new(2.0, 0.0, 0.5));
        assert_eq!(
            o,
            vec![
                Vec3::new(2.0, 0.0, 0.5),
                Vec3::new(4.0, 0.0, 1.0),
                Vec3::new(6.0, 0.0, 1.5)
            ]
        );
        assert!(array_offsets(0, Vec3::X).is_empty());
    }

    #[test]
    fn turned_local_rotation_keeps_mirrors_and_skewed_parents() {
        let local = Quat::from_rotation_y(0.6);
        // No turn: the local rotation is kept bit for bit.
        assert_eq!(
            turned_local_rotation(local, Quat::from_rotation_x(0.3), Quat::IDENTITY),
            local
        );
        // A turn under a turned parent is applied in world space.
        let parent = Quat::from_rotation_z(0.4);
        let turn = Quat::from_rotation_y(0.5);
        let t = turned_local_rotation(local, parent, turn);
        assert!((parent * t).abs_diff_eq(turn * parent * local, 1e-5));
        // A mirrored object turned about Y keeps its mirror axis: the
        // world matrix is the turn applied to the original one.
        let mirrored = Affine3A::from_scale_rotation_translation(
            Vec3::new(1.0, -1.0, 1.0),
            Quat::IDENTITY,
            Vec3::ZERO,
        );
        let r = turned_local_rotation(Quat::IDENTITY, Quat::IDENTITY, turn);
        let after =
            Affine3A::from_scale_rotation_translation(Vec3::new(1.0, -1.0, 1.0), r, Vec3::ZERO);
        let expected = Affine3A::from_quat(turn) * mirrored;
        assert!(after.matrix3.abs_diff_eq(expected.matrix3, 1e-5));
    }

    fn cube(min: [f32; 3], max: [f32; 3]) -> Aabb {
        Aabb {
            min: Vec3::from(min),
            max: Vec3::from(max),
        }
    }

    #[test]
    fn a_ramp_end_snaps_against_a_platform_edge() {
        // A platform 2 m tall spanning z -10..-4; a ramp 2 m tall whose top
        // end stops 0.08 m short of it and sits 0.05 m too low.
        let platform = cube([-2.0, 0.0, -10.0], [2.0, 2.0, -4.0]);
        let ramp = cube([-1.0, -0.05, -3.92], [1.0, 1.95, 0.08]);
        let (fix, snaps) = snap_bounds(ramp, &[platform], [true, true, true], 0.1);
        assert!((fix.z - -0.08).abs() < 1e-5, "{fix}");
        assert!((fix.y - 0.05).abs() < 1e-5, "{fix}");
        assert_eq!(fix.x, 0.0, "nothing to line up across");
        let z = snaps.iter().find(|s| s.axis == 2).unwrap();
        assert_eq!(z.kind, BoundsSnapKind::Touch);
        assert_eq!(z.value, -4.0);
        let y = snaps.iter().find(|s| s.axis == 1).unwrap();
        assert_eq!(y.kind, BoundsSnapKind::Flush, "tops at one height");
        let moved = ramp.translated(fix);
        assert!(moved.distance(platform) < 1e-5);
        assert!(moved.min.z >= platform.max.z - 1e-5, "no overlap");
    }

    #[test]
    fn bounds_snapping_respects_the_free_axes_and_the_threshold() {
        let wall = cube([0.0, 0.0, 0.0], [4.0, 3.0, 0.2]);
        let next = cube([4.05, 0.0, 0.0], [8.05, 3.0, 0.2]);
        // Only along Z: the X gap stays.
        let (fix, snaps) = snap_bounds(next, &[wall], [false, false, true], 0.1);
        assert_eq!(fix, Vec3::ZERO, "already flush on Z");
        assert!(snaps.iter().all(|s| s.axis == 2));
        let (fix, _) = snap_bounds(next, &[wall], [true, false, false], 0.1);
        assert!((fix.x - -0.05).abs() < 1e-5, "end to end");
        // Out of reach.
        let (fix, snaps) = snap_bounds(next, &[wall], [true, false, false], 0.01);
        assert_eq!(fix, Vec3::ZERO);
        assert!(snaps.is_empty());
        // Far away on another axis: no pull.
        let far = cube([4.05, 0.0, 30.0], [8.05, 3.0, 30.2]);
        let (fix, _) = snap_bounds(far, &[wall], [true, false, false], 0.1);
        assert_eq!(fix, Vec3::ZERO);
        // Invalid thresholds do nothing.
        assert!(snap_bounds(next, &[wall], [true; 3], f32::NAN).1.is_empty());
    }

    #[test]
    fn meeting_faces_win_ties_over_flush_faces_and_centres() {
        // Every rule is 0.5 m away: meet (max to min), flush (min to min,
        // max to max) and centres.
        let a = cube([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let b = cube([-0.5, 0.0, 0.0], [0.5, 1.0, 1.0]);
        let (fix, snaps) = snap_bounds(b, &[a], [true, false, false], 0.6);
        assert_eq!(snaps[0].kind, BoundsSnapKind::Touch);
        assert_eq!(fix.x, -0.5);
    }

    #[test]
    fn the_gap_readout_measures_to_the_nearest_neighbour_beside_the_box() {
        let a = cube([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
        let b = cube([3.0, 0.0, 0.0], [4.0, 1.0, 1.0]);
        let off = cube([1.5, 5.0, 0.0], [2.0, 6.0, 1.0]);
        let moving = cube([1.25, 0.0, 0.0], [2.25, 1.0, 1.0]);
        assert_eq!(nearest_gap(moving, &[b, a, off], 0), Some((0.25, 1)));
        assert_eq!(
            nearest_gap(moving, &[b, off], 1),
            Some((4.0, 1)),
            "off is above"
        );
        assert_eq!(nearest_gap(moving, &[b], 1), None, "nothing above or below");
        assert_eq!(nearest_gap(a, &[a], 0), None, "overlapping");
    }

    #[test]
    fn pixel_size_grows_with_distance() {
        let cam = camera();
        let vp = Vec2::new(800.0, 600.0);
        let near = world_per_pixel(&cam, Vec3::new(0.0, 0.0, 5.0), vp).unwrap();
        let far = world_per_pixel(&cam, Vec3::new(0.0, 0.0, -10.0), vp).unwrap();
        assert!((far / near - 4.0).abs() < 1e-3, "{near} {far}");
        assert_eq!(world_per_pixel(&cam, Vec3::new(0.0, 0.0, 20.0), vp), None);
        assert_eq!(world_per_pixel(&cam, Vec3::ZERO, Vec2::ZERO), None);
    }

    #[test]
    fn size_handles_snap_to_ledges_and_faces_they_reach() {
        // A deck 4 m wide on X, 1.5 m high, from z = 4 to z = 8.
        let deck = Aabb {
            min: Vec3::new(-2.0, 0.0, 4.0),
            max: Vec3::new(2.0, 1.5, 8.0),
        };
        // A ramp's height handle at its high end, against the deck's side
        // at z = 4, pulled up to 1.4 m: the deck's top is a ledge 0.1 away.
        let up = ledge_snap(Vec3::new(0.0, 1.0, 4.0), Vec3::Y, 0.4, &[deck], 0.05, 0.2);
        assert_eq!(
            up,
            Some(LedgeSnap {
                along: 0.5,
                neighbour: 0
            })
        );
        // Out of reach: no snap.
        assert_eq!(
            ledge_snap(Vec3::new(0.0, 1.0, 4.0), Vec3::Y, 0.1, &[deck], 0.05, 0.2),
            None
        );
        // A length handle along +Z at mid height stops against the side.
        let end = ledge_snap(Vec3::new(0.0, 0.5, 2.0), Vec3::Z, 1.9, &[deck], 0.05, 0.2)
            .expect("the deck's side");
        assert!((end.along - 2.0).abs() < 1e-6);
        // A handle whose line passes beside the deck does not see it.
        assert_eq!(
            ledge_snap(Vec3::new(5.0, 0.5, 2.0), Vec3::Z, 1.9, &[deck], 0.05, 0.2),
            None
        );
        // The nearest offer wins when several neighbours line up.
        let high = Aabb {
            min: Vec3::new(-2.0, 0.0, 4.0),
            max: Vec3::new(2.0, 1.6, 8.0),
        };
        let s = ledge_snap(
            Vec3::new(0.0, 1.0, 4.0),
            Vec3::Y,
            0.57,
            &[deck, high],
            0.05,
            0.2,
        )
        .unwrap();
        assert_eq!(s.neighbour, 1);
        // Garbage in, nothing out.
        assert_eq!(
            ledge_snap(Vec3::ZERO, Vec3::NAN, 0.0, &[deck], 0.05, 0.2),
            None
        );
    }
}
