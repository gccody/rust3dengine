//! Blend spaces: clips arranged on a line or a plane and blended by a parameter.
//!
//! Locomotion needs more than crossfades between whole clips: a walk that speeds up into a
//! run, or a strafe in any direction, blends several clips at once by how far the input is
//! from each of them. A [`BlendSpace`] places clips at positions (1D when they lie on a line,
//! 2D otherwise) and turns a parameter into one weight per clip:
//!
//! * **1D**: the two neighbours of the parameter along the line, linearly; beyond the ends,
//!   the end clip alone.
//! * **2D**: the points are triangulated once (Delaunay, so no sliver triangles where a
//!   better split exists) and a parameter inside a triangle gets barycentric weights. A
//!   parameter outside the points' convex hull is moved to the nearest point of the hull and
//!   weighted along that edge, so it never extrapolates.
//!
//! The clips of a blend space play in step: they share one normalised phase, and the phase
//! advances by the time step divided by the weighted average of their durations (a 1 s walk
//! blended half-and-half with a 0.6 s run cycles every 0.8 s). Footfalls therefore stay
//! aligned however the weights move. See [`crate::AnimationPlayer`] for how blend spaces are
//! played on layers next to plain clips.

use glam::Vec2;

/// Maximum number of clips in one blend space.
pub const MAX_BLEND_POINTS: usize = 32;

/// Why a blend space could not be built.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BlendSpaceError {
    /// No points were given.
    #[error("a blend space needs at least one clip")]
    Empty,
    /// More than [`MAX_BLEND_POINTS`] points.
    #[error("a blend space holds at most {MAX_BLEND_POINTS} clips, got {0}")]
    TooMany(usize),
    /// A position is NaN or infinite.
    #[error("blend position {0} is not finite")]
    NotFinite(usize),
    /// Two points share a position.
    #[error("blend positions {0} and {1} are the same")]
    Duplicate(usize, usize),
}

/// One clip of a blend space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlendPoint {
    /// Clip index in the library the player is advanced with.
    pub clip: usize,
    /// Position in parameter space.
    pub position: Vec2,
}

/// Clips at positions, blended by a parameter (see the module documentation).
#[derive(Debug, Clone, PartialEq)]
pub struct BlendSpace {
    points: Vec<BlendPoint>,
    shape: Shape,
}

#[derive(Debug, Clone, PartialEq)]
enum Shape {
    /// One point.
    Single,
    /// Points on a line through `origin` along `axis` (unit), sorted by their coordinate
    /// along it: `(coordinate, point index)`.
    Line {
        origin: Vec2,
        axis: Vec2,
        order: Vec<(f32, usize)>,
    },
    /// Triangles of point indices (counter-clockwise).
    Plane { triangles: Vec<[usize; 3]> },
}

impl BlendSpace {
    /// Builds a blend space. Points that all lie on one line make a 1D space along it.
    pub fn new(points: Vec<BlendPoint>) -> Result<Self, BlendSpaceError> {
        if points.is_empty() {
            return Err(BlendSpaceError::Empty);
        }
        if points.len() > MAX_BLEND_POINTS {
            return Err(BlendSpaceError::TooMany(points.len()));
        }
        for (i, p) in points.iter().enumerate() {
            if !p.position.is_finite() {
                return Err(BlendSpaceError::NotFinite(i));
            }
            if let Some(j) = points[..i].iter().position(|q| q.position == p.position) {
                return Err(BlendSpaceError::Duplicate(j, i));
            }
        }
        let shape = if points.len() == 1 {
            Shape::Single
        } else if let Some((origin, axis)) = collinear(&points) {
            let mut order: Vec<(f32, usize)> = points
                .iter()
                .enumerate()
                .map(|(i, p)| ((p.position - origin).dot(axis), i))
                .collect();
            order.sort_by(|a, b| a.0.total_cmp(&b.0));
            Shape::Line {
                origin,
                axis,
                order,
            }
        } else {
            Shape::Plane {
                triangles: delaunay(&points),
            }
        };
        Ok(Self { points, shape })
    }

    /// The points, in the order they were given.
    #[must_use]
    pub fn points(&self) -> &[BlendPoint] {
        &self.points
    }

    /// Returns `true` for a 2D (triangulated) space, `false` for 1D and single-clip spaces.
    #[must_use]
    pub fn is_2d(&self) -> bool {
        matches!(self.shape, Shape::Plane { .. })
    }

    /// Writes the weight of every point for parameter `at` into `out` (resized to the point
    /// count). The weights are non-negative and sum to 1. A non-finite parameter counts as
    /// the origin.
    pub fn weights(&self, at: Vec2, out: &mut Vec<f32>) {
        out.clear();
        out.resize(self.points.len(), 0.0);
        let at = if at.is_finite() { at } else { Vec2::ZERO };
        match &self.shape {
            Shape::Single => out[0] = 1.0,
            Shape::Line {
                origin,
                axis,
                order,
            } => {
                let x = (at - *origin).dot(*axis);
                line_weights(order, x, out);
            }
            Shape::Plane { triangles } => self.plane_weights(triangles, at, out),
        }
    }

    fn plane_weights(&self, triangles: &[[usize; 3]], at: Vec2, out: &mut [f32]) {
        let pos = |i: usize| self.points[i].position;
        for t in triangles {
            if let Some(b) = barycentric(pos(t[0]), pos(t[1]), pos(t[2]), at)
                && b.iter().all(|w| *w >= -1e-5)
            {
                let sum: f32 = b.iter().map(|w| w.max(0.0)).sum();
                for k in 0..3 {
                    out[t[k]] = b[k].max(0.0) / sum;
                }
                return;
            }
        }
        // Outside the hull: the nearest point on any triangle edge (hull edges win, as
        // interior edges are never nearer to an outside point than the hull).
        let mut best = (f32::INFINITY, 0usize, 0usize, 0.0f32);
        for t in triangles {
            for k in 0..3 {
                let (a, b) = (t[k], t[(k + 1) % 3]);
                let (pa, pb) = (pos(a), pos(b));
                let ab = pb - pa;
                let s = ((at - pa).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
                let d = (pa + ab * s).distance_squared(at);
                if d < best.0 {
                    best = (d, a, b, s);
                }
            }
        }
        let (_, a, b, s) = best;
        out[a] += 1.0 - s;
        out[b] += s;
    }
}

/// Linear weights along a sorted line of points.
fn line_weights(order: &[(f32, usize)], x: f32, out: &mut [f32]) {
    let (first, last) = (order[0], order[order.len() - 1]);
    if x <= first.0 {
        out[first.1] = 1.0;
        return;
    }
    if x >= last.0 {
        out[last.1] = 1.0;
        return;
    }
    for pair in order.windows(2) {
        let ((x0, i0), (x1, i1)) = (pair[0], pair[1]);
        if x <= x1 {
            let s = ((x - x0) / (x1 - x0).max(1e-12)).clamp(0.0, 1.0);
            out[i0] = 1.0 - s;
            out[i1] = s;
            return;
        }
    }
    out[last.1] = 1.0;
}

/// `(origin, unit axis)` of the line through every point, or `None` when they span a plane.
fn collinear(points: &[BlendPoint]) -> Option<(Vec2, Vec2)> {
    let origin = points[0].position;
    let far = points.iter().map(|p| p.position).max_by(|a, b| {
        a.distance_squared(origin)
            .total_cmp(&b.distance_squared(origin))
    })?;
    let span = far - origin;
    let len = span.length();
    if len <= 0.0 {
        return None;
    }
    let axis = span / len;
    let flat = points
        .iter()
        .all(|p| axis.perp_dot(p.position - origin).abs() <= 1e-4 * len.max(1.0));
    flat.then_some((origin, axis))
}

/// Barycentric coordinates of `p` in triangle `abc`, or `None` for a degenerate triangle.
fn barycentric(a: Vec2, b: Vec2, c: Vec2, p: Vec2) -> Option<[f32; 3]> {
    let det = (b - a).perp_dot(c - a);
    if det.abs() < 1e-12 {
        return None;
    }
    let wb = (p - a).perp_dot(c - a) / det;
    let wc = (b - a).perp_dot(p - a) / det;
    Some([1.0 - wb - wc, wb, wc])
}

/// Delaunay triangulation (Bowyer-Watson) of points that do not all lie on one line.
fn delaunay(points: &[BlendPoint]) -> Vec<[usize; 3]> {
    let n = points.len();
    let (mut min, mut max) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
    for p in points {
        min = min.min(p.position);
        max = max.max(p.position);
    }
    let center = (min + max) * 0.5;
    let size = (max - min).max_element().max(1e-3) * 20.0;
    // Vertices n, n+1, n+2 form a super-triangle around every point.
    let mut verts: Vec<Vec2> = points.iter().map(|p| p.position).collect();
    verts.push(center + Vec2::new(-size, -size));
    verts.push(center + Vec2::new(size, -size));
    verts.push(center + Vec2::new(0.0, size));
    let mut tris: Vec<[usize; 3]> = vec![[n, n + 1, n + 2]];
    for i in 0..n {
        let p = verts[i];
        let (bad, keep): (Vec<[usize; 3]>, Vec<[usize; 3]>) = tris
            .into_iter()
            .partition(|t| in_circumcircle(verts[t[0]], verts[t[1]], verts[t[2]], p));
        // The boundary of the hole: edges of exactly one bad triangle.
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for t in &bad {
            for k in 0..3 {
                let e = (t[k], t[(k + 1) % 3]);
                if let Some(pos) = edges.iter().position(|&(a, b)| a == e.1 && b == e.0) {
                    edges.swap_remove(pos);
                } else {
                    edges.push(e);
                }
            }
        }
        tris = keep;
        for (a, b) in edges {
            tris.push([a, b, i]);
        }
    }
    tris.retain(|t| t.iter().all(|&v| v < n));
    for t in &mut tris {
        if (verts[t[1]] - verts[t[0]]).perp_dot(verts[t[2]] - verts[t[0]]) < 0.0 {
            t.swap(1, 2);
        }
    }
    tris.retain(|t| (verts[t[1]] - verts[t[0]]).perp_dot(verts[t[2]] - verts[t[0]]) > 1e-9);
    tris.sort_unstable();
    tris
}

/// Whether `p` lies strictly inside the circumcircle of triangle `abc` (any winding).
fn in_circumcircle(a: Vec2, b: Vec2, c: Vec2, p: Vec2) -> bool {
    let (ax, ay) = (f64::from(a.x - p.x), f64::from(a.y - p.y));
    let (bx, by) = (f64::from(b.x - p.x), f64::from(b.y - p.y));
    let (cx, cy) = (f64::from(c.x - p.x), f64::from(c.y - p.y));
    let det = (ax * ax + ay * ay) * (bx * cy - cx * by) - (bx * bx + by * by) * (ax * cy - cx * ay)
        + (cx * cx + cy * cy) * (ax * by - bx * ay);
    let orient = f64::from((b - a).perp_dot(c - a));
    if orient > 0.0 {
        det > 1e-12
    } else {
        det < -1e-12
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space(positions: &[(f32, f32)]) -> BlendSpace {
        BlendSpace::new(
            positions
                .iter()
                .enumerate()
                .map(|(clip, &(x, y))| BlendPoint {
                    clip,
                    position: Vec2::new(x, y),
                })
                .collect(),
        )
        .expect("valid blend space")
    }

    fn weights(s: &BlendSpace, x: f32, y: f32) -> Vec<f32> {
        let mut out = Vec::new();
        s.weights(Vec2::new(x, y), &mut out);
        out
    }

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn one_dimensional_spaces_interpolate_neighbours_and_clamp_at_the_ends() {
        // Unsorted on purpose: idle, run, walk.
        let s = space(&[(0.0, 0.0), (2.0, 0.0), (1.0, 0.0)]);
        assert!(!s.is_2d());
        assert!(close(&weights(&s, 0.5, 0.0), &[0.5, 0.0, 0.5]));
        assert!(close(&weights(&s, 1.5, 0.0), &[0.0, 0.5, 0.5]));
        assert!(close(&weights(&s, -3.0, 9.0), &[1.0, 0.0, 0.0]));
        assert!(close(&weights(&s, 5.0, 0.0), &[0.0, 1.0, 0.0]));
        assert!(close(&weights(&s, f32::NAN, 0.0), &[1.0, 0.0, 0.0]));
        // A line that is not the X axis.
        let d = space(&[(0.0, 0.0), (1.0, 1.0)]);
        assert!(close(&weights(&d, 0.5, 0.5), &[0.5, 0.5]));
        assert!(close(&weights(&d, 1.0, 0.0), &[0.5, 0.5]));
    }

    #[test]
    fn two_dimensional_spaces_use_barycentric_weights() {
        // Godot TPS demo strafe: left, right, back, front around an idle centre.
        let s = space(&[(1.0, 0.0), (-1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (0.0, 0.0)]);
        assert!(s.is_2d());
        assert!(close(&weights(&s, 0.0, 0.0), &[0.0, 0.0, 0.0, 0.0, 1.0]));
        assert!(close(&weights(&s, 1.0, 0.0), &[1.0, 0.0, 0.0, 0.0, 0.0]));
        assert!(close(&weights(&s, 0.5, 0.0), &[0.5, 0.0, 0.0, 0.0, 0.5]));
        assert!(close(
            &weights(&s, 0.25, 0.25),
            &[0.25, 0.0, 0.0, 0.25, 0.5]
        ));
        for (x, y) in [(0.3, -0.6), (-0.2, 0.1), (0.7, 0.2), (-0.45, -0.45)] {
            let w = weights(&s, x, y);
            assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-5, "{w:?}");
            assert!(w.iter().all(|v| *v >= 0.0), "{w:?}");
            // Weights reproduce the parameter (linear precision).
            let p = s
                .points()
                .iter()
                .zip(&w)
                .fold(Vec2::ZERO, |acc, (pt, w)| acc + pt.position * *w);
            assert!(p.distance(Vec2::new(x, y)) < 1e-4, "{p} vs {x},{y}");
        }
    }

    #[test]
    fn outside_the_hull_projects_onto_the_nearest_edge() {
        // Godot TPS demo walk: idle, run without gun, run with gun, idle combat.
        let s = space(&[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]);
        assert!(close(&weights(&s, 2.0, 0.5), &[0.0, 0.5, 0.5, 0.0]));
        assert!(close(&weights(&s, 0.5, -4.0), &[0.5, 0.5, 0.0, 0.0]));
        assert!(close(&weights(&s, -1.0, -1.0), &[1.0, 0.0, 0.0, 0.0]));
        assert!(close(&weights(&s, 0.5, 0.0), &[0.5, 0.5, 0.0, 0.0]));
    }

    #[test]
    fn triangulation_is_delaunay() {
        // A square split along either diagonal is valid; a thin quad must be split along
        // its short diagonal (no sliver triangles).
        let s = space(&[(0.0, 0.0), (2.0, 0.0), (2.2, 0.3), (0.2, 0.3)]);
        let Shape::Plane { triangles } = &s.shape else {
            panic!("2D");
        };
        assert_eq!(triangles.len(), 2);
        for t in triangles {
            for v in s.points() {
                let (a, b, c) = (
                    s.points[t[0]].position,
                    s.points[t[1]].position,
                    s.points[t[2]].position,
                );
                assert!(!in_circumcircle(a, b, c, v.position), "{t:?}");
            }
        }
        // A larger random-ish set stays a valid triangulation.
        let pts: Vec<(f32, f32)> = (0..20)
            .map(|i| {
                let a = i as f32 * 2.399_963;
                let r = (i as f32 + 0.5).sqrt();
                (r * a.cos(), r * a.sin())
            })
            .collect();
        let big = space(&pts);
        let Shape::Plane { triangles } = &big.shape else {
            panic!("2D");
        };
        // Euler: a triangulation of n points with h on the hull has 2n - 2 - h triangles.
        assert!(triangles.len() >= pts.len() - 2, "{}", triangles.len());
        for (x, y) in [(0.1, 0.2), (-1.0, 0.5), (2.0, -1.5)] {
            let w = weights(&big, x, y);
            assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn invalid_spaces_are_rejected() {
        assert_eq!(BlendSpace::new(Vec::new()), Err(BlendSpaceError::Empty));
        let p = |x: f32| BlendPoint {
            clip: 0,
            position: Vec2::new(x, 0.0),
        };
        assert_eq!(
            BlendSpace::new(vec![p(0.0), p(1.0), p(0.0)]),
            Err(BlendSpaceError::Duplicate(0, 2))
        );
        assert_eq!(
            BlendSpace::new(vec![p(f32::NAN)]),
            Err(BlendSpaceError::NotFinite(0))
        );
        assert_eq!(
            BlendSpace::new((0..33).map(|i| p(i as f32)).collect()),
            Err(BlendSpaceError::TooMany(33))
        );
        let single = BlendSpace::new(vec![p(3.0)]).expect("one clip");
        assert!(close(&weights(&single, 9.0, 9.0), &[1.0]));
    }
}
