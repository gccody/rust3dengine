//! Exact clipping of UI geometry by convex regions.
//!
//! The HUD clips with scissor rects ([`super::layout::UiNode::clip`]), which are exact only
//! for regions that are axis-aligned on screen. A clipping parent that is rotated, or that
//! lies on a tilted world-space canvas, covers a general convex quad, and its bounding box
//! would let children show past its edges. Such nodes also carry a [`ClipShape`]: the convex
//! screen polygon of their clipping ancestors, intersected. The HUD renderer cuts the
//! tessellated triangles of their meshes and text against it on the CPU (interpolating
//! position, texture coordinates and color along the cut edges), so the result is exact to
//! the pixel without a stencil buffer or a second shader, and the depth-tested world-canvas
//! pipeline draws the cut triangles like any others.
//!
//! The same triangle clipper cuts world-space canvas geometry at the camera's near plane
//! (a half-plane in canvas space, [`super::layout::WorldMap::visible_half_plane`]), so a
//! canvas partly behind the camera keeps its visible part instead of disappearing or being
//! misprojected through the eye.
//!
//! Everything here is plain `f32` arithmetic in a fixed order: deterministic.

use std::sync::Arc;

use ember_core::glam::Vec2;

use super::layout::Rect2;

/// Most vertices a clip shape keeps. Intersecting convex polygons adds at most the
/// vertices of the other one; when nested rotated clippers would exceed this, the larger
/// input is kept (clipping less, never hiding visible content).
pub const MAX_CLIP_VERTICES: usize = 32;

/// The points `p` with `normal · p + offset >= 0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HalfPlane {
    /// Unit normal pointing inside.
    pub normal: Vec2,
    /// Offset along the normal.
    pub offset: f32,
}

impl HalfPlane {
    /// The half-plane `a · p + b >= 0` (`a` need not be unit length); `None` when `a` is
    /// zero or not finite.
    pub fn new(a: Vec2, b: f32) -> Option<Self> {
        let len = a.length();
        (len > 1e-12 && len.is_finite() && b.is_finite()).then(|| Self {
            normal: a / len,
            offset: b / len,
        })
    }

    /// Signed distance of `p` (positive inside).
    pub fn distance(&self, p: Vec2) -> f32 {
        self.normal.dot(p) + self.offset
    }
}

/// A convex screen region (pixels). Cheap to clone. An empty shape hides everything.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipShape {
    /// Vertices in counter-clockwise order (positive signed area); empty when nothing is
    /// visible.
    points: Arc<[Vec2]>,
}

/// Twice the signed area of a polygon.
fn signed_area2(points: &[Vec2]) -> f32 {
    let n = points.len();
    (0..n)
        .map(|i| points[i].perp_dot(points[(i + 1) % n]))
        .sum()
}

impl ClipShape {
    /// The shape that hides everything.
    pub fn empty() -> Self {
        Self {
            points: Arc::from(Vec::new()),
        }
    }

    /// A convex polygon (either winding; collinear and repeated points are tolerated).
    /// `None` when it is not finite, has more than [`MAX_CLIP_VERTICES`] points or encloses
    /// no area.
    pub fn from_convex(points: &[Vec2]) -> Option<Self> {
        if points.len() < 3
            || points.len() > MAX_CLIP_VERTICES
            || points.iter().any(|p| !p.is_finite())
        {
            return None;
        }
        let area = signed_area2(points);
        if area.abs() < 1e-6 {
            return None;
        }
        let mut v = points.to_vec();
        if area < 0.0 {
            v.reverse();
        }
        Some(Self { points: v.into() })
    }

    /// The rect as a shape.
    pub fn from_rect(r: Rect2) -> Self {
        Self::from_convex(&r.corners()).unwrap_or_else(Self::empty)
    }

    /// The vertices (counter-clockwise; empty when nothing is visible).
    pub fn points(&self) -> &[Vec2] {
        &self.points
    }

    /// Nothing is visible.
    pub fn is_empty(&self) -> bool {
        self.points.len() < 3
    }

    /// Bounding rect (a zero rect at the origin when empty).
    pub fn bounds(&self) -> Rect2 {
        Rect2::bounding(&self.points)
    }

    /// The shape is (within 1/100 pixel) its own bounding rect, so a scissor rect clips it
    /// exactly.
    pub fn is_axis_aligned(&self) -> bool {
        if self.is_empty() {
            return true;
        }
        let b = self.bounds();
        let on_corner = |p: &Vec2| {
            ((p.x - b.min.x).abs() < 1e-2 || (p.x - b.max.x).abs() < 1e-2)
                && ((p.y - b.min.y).abs() < 1e-2 || (p.y - b.max.y).abs() < 1e-2)
        };
        let on_edge = |p: &Vec2| {
            (p.x - b.min.x).abs() < 1e-2
                || (p.x - b.max.x).abs() < 1e-2
                || (p.y - b.min.y).abs() < 1e-2
                || (p.y - b.max.y).abs() < 1e-2
        };
        // Every vertex on the rect's border, and all four corners present.
        self.points.iter().all(on_edge) && self.points.iter().filter(|p| on_corner(p)).count() >= 4
    }

    /// The inside half-planes of the edges.
    pub fn half_planes(&self) -> Vec<HalfPlane> {
        let n = self.points.len();
        (0..n)
            .filter_map(|i| {
                let (a, b) = (self.points[i], self.points[(i + 1) % n]);
                let e = b - a;
                // Inside is to the left of each edge of a counter-clockwise polygon.
                let normal = Vec2::new(-e.y, e.x);
                HalfPlane::new(normal, -normal.dot(a))
            })
            .collect()
    }

    /// Whether `p` is inside (edges included).
    pub fn contains(&self, p: Vec2) -> bool {
        !self.is_empty() && self.half_planes().iter().all(|h| h.distance(p) >= -1e-4)
    }

    /// The region inside both shapes (possibly empty).
    pub fn intersect(&self, other: &ClipShape) -> ClipShape {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        let mut poly: Vec<Vec2> = self.points.to_vec();
        let mut scratch = Vec::new();
        for h in other.half_planes() {
            clip_polygon(
                &poly,
                h,
                &|p: &Vec2| *p,
                &|a, b, t| a.lerp(*b, t),
                &mut scratch,
            );
            std::mem::swap(&mut poly, &mut scratch);
            if poly.len() < 3 {
                return Self::empty();
            }
        }
        if poly.len() > MAX_CLIP_VERTICES {
            // Clip less rather than more.
            return if self.points.len() >= other.points.len() {
                self.clone()
            } else {
                other.clone()
            };
        }
        Self::from_convex(&poly).unwrap_or_else(Self::empty)
    }

    /// The shape scaled about the origin by `k` per axis (pixel-size changes).
    pub fn scaled(&self, k: Vec2) -> Self {
        if self.is_empty() {
            return self.clone();
        }
        let points: Vec<Vec2> = self.points.iter().map(|p| *p * k).collect();
        Self::from_convex(&points).unwrap_or_else(Self::empty)
    }

    /// Cuts the triangles `indices` of `vertices` to the shape, in place: triangles inside
    /// are kept, triangles outside dropped, and triangles crossing an edge replaced by the
    /// visible part (new vertices appended, interpolated with `lerp`).
    pub fn clip_triangles<V: Copy>(
        &self,
        vertices: &mut Vec<V>,
        indices: &mut Vec<u32>,
        pos: impl Fn(&V) -> Vec2,
        lerp: impl Fn(&V, &V, f32) -> V,
    ) {
        if self.is_empty() {
            indices.clear();
            return;
        }
        clip_triangles(&self.half_planes(), vertices, indices, pos, lerp);
    }
}

/// Sutherland–Hodgman: the part of convex polygon `poly` inside `h`, into `out`.
fn clip_polygon<V: Copy>(
    poly: &[V],
    h: HalfPlane,
    pos: &impl Fn(&V) -> Vec2,
    lerp: &impl Fn(&V, &V, f32) -> V,
    out: &mut Vec<V>,
) {
    out.clear();
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (&poly[i], &poly[(i + 1) % n]);
        let (da, db) = (h.distance(pos(a)), h.distance(pos(b)));
        if da >= 0.0 {
            out.push(*a);
        }
        if (da >= 0.0) != (db >= 0.0) {
            let t = (da / (da - db)).clamp(0.0, 1.0);
            out.push(lerp(a, b, t));
        }
    }
}

/// Drops the vertices no triangle uses (after [`clip_triangles`] left the cut-off ones
/// behind), renumbering `indices`.
pub fn compact<V: Copy>(vertices: &mut Vec<V>, indices: &mut [u32]) {
    let mut map = vec![u32::MAX; vertices.len()];
    let mut kept = Vec::with_capacity(vertices.len());
    for k in indices.iter_mut() {
        let Some(slot) = map.get_mut(*k as usize) else {
            continue;
        };
        if *slot == u32::MAX {
            *slot = kept.len() as u32;
            kept.push(vertices[*k as usize]);
        }
        *k = *slot;
    }
    *vertices = kept;
}

/// The part of convex polygon `points` inside `h` (empty when none is).
pub fn cut_polygon(points: &[Vec2], h: HalfPlane) -> Vec<Vec2> {
    let mut out = Vec::with_capacity(points.len() + 1);
    clip_polygon(
        points,
        h,
        &|p: &Vec2| *p,
        &|a, b, t| a.lerp(*b, t),
        &mut out,
    );
    if out.len() < 3 {
        out.clear();
    }
    out
}

/// Cuts triangles to the intersection of `planes` (see [`ClipShape::clip_triangles`]).
/// Triangles that would need vertex indices past `u32::MAX` are dropped.
pub fn clip_triangles<V: Copy>(
    planes: &[HalfPlane],
    vertices: &mut Vec<V>,
    indices: &mut Vec<u32>,
    pos: impl Fn(&V) -> Vec2,
    lerp: impl Fn(&V, &V, f32) -> V,
) {
    if planes.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(indices.len());
    let (mut poly, mut scratch) = (Vec::new(), Vec::new());
    for tri in indices.as_chunks::<3>().0 {
        let (Some(a), Some(b), Some(c)) = (
            vertices.get(tri[0] as usize),
            vertices.get(tri[1] as usize),
            vertices.get(tri[2] as usize),
        ) else {
            continue;
        };
        let corners = [*a, *b, *c];
        let mut inside = true;
        let mut outside = false;
        for h in planes {
            let d = corners.iter().map(|v| h.distance(pos(v)));
            let (lo, hi) = d.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), x| {
                (lo.min(x), hi.max(x))
            });
            if hi < 0.0 || hi.is_nan() {
                outside = true;
                break;
            }
            if lo < 0.0 {
                inside = false;
            }
        }
        if outside {
            continue;
        }
        if inside {
            out.extend_from_slice(tri);
            continue;
        }
        poly.clear();
        poly.extend_from_slice(&corners);
        for h in planes {
            clip_polygon(&poly, *h, &pos, &lerp, &mut scratch);
            std::mem::swap(&mut poly, &mut scratch);
            if poly.len() < 3 {
                break;
            }
        }
        if poly.len() < 3 {
            continue;
        }
        let Ok(base) = u32::try_from(vertices.len()) else {
            continue;
        };
        if u32::try_from(vertices.len() + poly.len()).is_err() {
            continue;
        }
        vertices.extend_from_slice(&poly);
        for k in 1..poly.len() as u32 - 1 {
            out.extend_from_slice(&[base, base + k, base + k + 1]);
        }
    }
    *indices = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Total area of the triangles.
    fn area(vertices: &[Vec2], indices: &[u32]) -> f32 {
        indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| {
                let (a, b, c) = (
                    vertices[t[0] as usize],
                    vertices[t[1] as usize],
                    vertices[t[2] as usize],
                );
                ((b - a).perp_dot(c - a) * 0.5).abs()
            })
            .sum()
    }

    fn diamond() -> ClipShape {
        // A square of side √2·10 rotated by 45°, centred on (10, 10).
        ClipShape::from_convex(&[
            Vec2::new(10.0, 0.0),
            Vec2::new(20.0, 10.0),
            Vec2::new(10.0, 20.0),
            Vec2::new(0.0, 10.0),
        ])
        .unwrap()
    }

    #[test]
    fn shapes_normalize_winding_and_reject_degenerate_input() {
        let cw = ClipShape::from_convex(&[
            Vec2::new(0.0, 0.0),
            Vec2::new(0.0, 1.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(1.0, 0.0),
        ])
        .unwrap();
        assert!(signed_area2(cw.points()) > 0.0);
        assert!(cw.contains(Vec2::new(0.5, 0.5)) && !cw.contains(Vec2::new(1.5, 0.5)));
        assert!(cw.is_axis_aligned());
        assert!(!diamond().is_axis_aligned());
        assert!(ClipShape::from_convex(&[Vec2::ZERO, Vec2::X, Vec2::X * 2.0]).is_none());
        assert!(ClipShape::from_convex(&[Vec2::ZERO, Vec2::X, Vec2::NAN]).is_none());
        assert!(ClipShape::empty().is_empty() && !ClipShape::empty().contains(Vec2::ZERO));
    }

    #[test]
    fn intersections_are_convex_and_exact() {
        let square = ClipShape::from_rect(Rect2::from_min_size(Vec2::ZERO, Vec2::splat(10.0)));
        let cut = diamond().intersect(&square);
        // The diamond's part inside the square: the triangle (10,0) (10,10) (0,10).
        let pts = cut.points();
        let tri: Vec<u32> = (1..pts.len() as u32 - 1)
            .flat_map(|k| [0, k, k + 1])
            .collect();
        assert!((area(pts, &tri) - 50.0).abs() < 1e-3, "{pts:?}");
        assert!(cut.contains(Vec2::new(9.0, 9.0)) && !cut.contains(Vec2::new(1.0, 1.0)));
        let far = ClipShape::from_rect(Rect2::from_min_size(Vec2::splat(50.0), Vec2::ONE));
        assert!(diamond().intersect(&far).is_empty());
        assert_eq!(
            diamond().scaled(Vec2::splat(2.0)).bounds().max,
            Vec2::splat(40.0)
        );
    }

    #[test]
    fn triangles_are_cut_to_the_shape_with_interpolated_attributes() {
        // Two triangles covering the square (0,0)-(20,20), with u = x / 20.
        let mut v: Vec<(Vec2, f32)> = [
            Vec2::new(0.0, 0.0),
            Vec2::new(20.0, 0.0),
            Vec2::new(20.0, 20.0),
            Vec2::new(0.0, 20.0),
        ]
        .iter()
        .map(|p| (*p, p.x / 20.0))
        .collect();
        let mut idx = vec![0, 1, 2, 0, 2, 3];
        diamond().clip_triangles(
            &mut v,
            &mut idx,
            |v| v.0,
            |a, b, t| (a.0.lerp(b.0, t), a.1 + (b.1 - a.1) * t),
        );
        let pos: Vec<Vec2> = v.iter().map(|v| v.0).collect();
        assert!(
            (area(&pos, &idx) - 200.0).abs() < 1e-3,
            "the diamond's area"
        );
        for &k in &idx {
            let (p, u) = v[k as usize];
            assert!(diamond().contains(p), "{p}");
            assert!((u - p.x / 20.0).abs() < 1e-5, "attributes follow the cut");
        }
        // Inside: untouched; outside: dropped.
        let mut inner = vec![Vec2::splat(9.0), Vec2::new(11.0, 9.0), Vec2::splat(11.0)];
        let mut idx = vec![0, 1, 2];
        diamond().clip_triangles(&mut inner, &mut idx, |p| *p, |a, b, t| a.lerp(*b, t));
        assert_eq!((inner.len(), idx), (3, vec![0, 1, 2]));
        let mut outer = vec![Vec2::splat(30.0), Vec2::new(31.0, 30.0), Vec2::splat(31.0)];
        let mut idx = vec![0, 1, 2];
        diamond().clip_triangles(&mut outer, &mut idx, |p| *p, |a, b, t| a.lerp(*b, t));
        assert!(idx.is_empty());
        // Half-planes alone (the near-plane cut of world canvases).
        let mut quad = vec![Vec2::ZERO, Vec2::new(10.0, 0.0), Vec2::new(10.0, 10.0)];
        let mut idx = vec![0, 1, 2];
        let h = HalfPlane::new(Vec2::new(-1.0, 0.0), 5.0).unwrap();
        clip_triangles(&[h], &mut quad, &mut idx, |p| *p, |a, b, t| a.lerp(*b, t));
        assert!((area(&quad, &idx) - 12.5).abs() < 1e-4);
        assert!(idx.iter().all(|&k| quad[k as usize].x <= 5.0 + 1e-5));
        // The cut-off corner is dropped by compacting.
        let before = area(&quad, &idx);
        compact(&mut quad, &mut idx);
        assert!(quad.iter().all(|p| p.x <= 5.0 + 1e-5));
        assert_eq!(area(&quad, &idx), before);
    }
}
