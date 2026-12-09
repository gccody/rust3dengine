//! Exact geometry behind the trigger checks ([`super::trigger_check`]).
//!
//! The checks used to judge every collider by its world-space bounding box, which is the
//! collider itself only for upright boxes: a rotated slab, a ball or a capsule was measured
//! by a box around it. Here every primitive collider is the convex shape the physics builds
//! ([`Shape::of`]: an oriented box, sphere, capsule or cylinder, sized by the entity's world
//! scale as `ember-physics` sizes it), described by its support function, its top seen from
//! above along any vertical line, and its cross-sections by vertical planes.
//!
//! A floor is a set of flat, convex, upward-facing [`Piece`]s: the upward faces of a box (any
//! rotation), every upward triangle of a mesh collider (triangle mesh, convex hull,
//! heightfield) under the trigger, and the upward facets of a round collider, inscribed and
//! fine enough to stay within [`ROUND_TOLERANCE`] of its surface (never above it; a
//! cylinder's flat ends are one polygon each). What the checks need is how far a trigger
//! sticks out of a floor: the largest height of the trigger's top above the piece's plane
//! over the part of the trigger's footprint the piece lies under ([`piece_reach`]). That is
//! a linear function maximised over the convex intersection of the trigger and the piece's
//! vertical prism, so its maximum is (1) the trigger's support point along the piece's
//! normal, if that lies over the piece, else (2) the maximum over a cross-section by the
//! vertical plane of one of the piece's edges, if that lies within the edge, else (3) the
//! trigger's top over one of the piece's corners. All three are closed-form for every shape
//! (cross-sections of balls, capsules and cylinders reduce to maximising
//! `a + b·s + c·√(R² − (u + v·s)²)`), so no narrow dip of a mesh can be missed between
//! samples: every triangle under the trigger is measured exactly.
//!
//! The pieces of every collider under the trigger form one floor. Whether it covers the
//! trigger's whole footprint is decided by its outline ([`covers`]): edges another piece
//! runs along the other way are inside, and every other edge across the footprint is
//! followed just outside its piece to see whether other pieces (tiles of other sizes,
//! overlapping ones) continue the floor there. Where pieces overlap in plan view, the part
//! of the lower one under the higher one is cut away ([`top_parts`]), so the floor directly
//! under each point is its top.
//!
//! Buried triggers are found by containment ([`Shape::contains`]): the largest distance
//! of the trigger from a ball's centre, a capsule's core segment or a cylinder's axis
//! ([`Shape::farthest`]) is closed-form at the extreme points of boxes, balls and capsules,
//! and searched along the rims of cylinders.

use std::collections::HashSet;

use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::core::{Collider, ColliderShape, World};

/// Geometric tolerance (m).
const EPS: f32 = 1e-5;

/// Pieces flatter than this (the `y` of their unit normal) are walls, not floors.
pub(crate) const UP_MIN: f32 = 0.05;

/// How far the inscribed facets of a round floor may lie inside its true surface (m).
const ROUND_TOLERANCE: f32 = 2.5e-4;

/// Fewest segments around a round floor.
const MIN_ROUND_SEGMENTS: usize = 32;

/// Most segments around a round floor: [`ROUND_TOLERANCE`] holds up to a radius of 26 m
/// (beyond, the facets lie up to `r · π² / 1024²` inside: 1 mm at 100 m).
const MAX_ROUND_SEGMENTS: usize = 1024;

/// Gaps narrower than this between the pieces of a floor (in plan view) are closed (m):
/// tiles placed side by side by hand are one floor.
pub(crate) const SEAM_GAP: f32 = 1e-3;

/// Most fragments [`top_parts`] cuts the pieces into before it gives up (and keeps every
/// piece whole: the lower of two overlapping pieces then counts, which only ever makes a
/// trigger reach further).
const MAX_FRAGMENTS: usize = 1 << 14;

/// Pieces of one self-overlapping mesh beyond which [`top_parts`] does not look for
/// overlaps among them (a kill zone under a whole level).
const MAX_SELF_OVERLAP_PIECES: usize = 1 << 14;

/// Segments around a round floor of `radius` for facets within [`ROUND_TOLERANCE`] of it:
/// a facet spanning an angle `Δ = 2π / n` around and along lies at most `r · Δ² / 4` inside
/// a ball (its circumradius is `r · Δ / √2`), `r · Δ² / 8` inside a cylinder. Rounded up
/// to `m · 2^k` with `m` in 4..8 (at most a quarter more), so a ball's rings include the
/// equator and smaller rings can halve it down to a few segments.
fn round_segments(radius: f32) -> usize {
    let n = (std::f32::consts::PI * (radius.max(0.0) / ROUND_TOLERANCE).sqrt()).ceil();
    let n = if n.is_finite() {
        n as usize
    } else {
        MAX_ROUND_SEGMENTS
    };
    let n = n.clamp(MIN_ROUND_SEGMENTS, MAX_ROUND_SEGMENTS);
    let shift = n.ilog2().saturating_sub(2);
    n.div_ceil(1 << shift) << shift
}

/// Where floor pieces are gathered: a plan-view box (`x` and `z` of `min` and `max`) and
/// a range of heights; pieces are clipped to the heights.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Window {
    /// Plan-view corner with the smallest `x` and `z` (`y` unused).
    pub min: Vec3,
    /// Plan-view corner with the largest `x` and `z` (`y` unused).
    pub max: Vec3,
    /// Lowest height kept.
    pub lo: f32,
    /// Highest height kept.
    pub hi: f32,
}

impl Window {
    /// The window around `shape`'s plan view (grown by `margin`) between the heights.
    pub(crate) fn around(shape: &Shape, margin: f32, lo: f32, hi: f32) -> Self {
        Self {
            min: Vec3::new(
                -shape.support(Vec3::NEG_X) - margin,
                0.0,
                -shape.support(Vec3::NEG_Z) - margin,
            ),
            max: Vec3::new(
                shape.support(Vec3::X) + margin,
                0.0,
                shape.support(Vec3::Z) + margin,
            ),
            lo,
            hi,
        }
    }

    /// Everything (tests).
    #[cfg(test)]
    pub(crate) fn everywhere() -> Self {
        Self {
            min: Vec3::splat(f32::NEG_INFINITY),
            max: Vec3::splat(f32::INFINITY),
            lo: f32::NEG_INFINITY,
            hi: f32::INFINITY,
        }
    }

    /// Whether the box `lo..hi` (world) reaches into the window.
    pub(crate) fn overlaps(&self, lo: Vec3, hi: Vec3) -> bool {
        lo.x <= self.max.x
            && hi.x >= self.min.x
            && lo.z <= self.max.z
            && hi.z >= self.min.z
            && lo.y <= self.hi
            && hi.y >= self.lo
    }

    /// Adds the polygon `pts` (outward counter-clockwise) as a piece, clipped to the
    /// heights, when it faces up and reaches into the window.
    fn push(&self, pts: Vec<Vec3>, out: &mut Vec<Piece>) {
        let (lo, hi) = pts.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), p| (lo.min(*p), hi.max(*p)),
        );
        if !self.overlaps(lo, hi) {
            return;
        }
        if let Some(p) = Piece::new(pts).and_then(|p| p.clipped(self.lo, self.hi)) {
            out.push(p);
        }
    }
}

/// A primitive collider in world space, as the physics builds it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shape {
    /// Centre (the collider's offset applied).
    pub center: Vec3,
    /// Unit world axes of the collider's frame (its local X, Y, Z).
    pub axes: [Vec3; 3],
    /// What it is, in world units.
    pub kind: Kind,
}

/// The kind and world size of a [`Shape`]; capsules and cylinders run along `axes[1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    /// A box with these half extents along the axes.
    Box {
        /// Half extents.
        half: Vec3,
    },
    /// A ball.
    Sphere {
        /// Radius.
        radius: f32,
    },
    /// A capsule: a segment of `2 * half_height` grown by `radius`.
    Capsule {
        /// Half the length of the core segment.
        half_height: f32,
        /// Radius.
        radius: f32,
    },
    /// A capped cylinder.
    Cylinder {
        /// Half its height.
        half_height: f32,
        /// Radius.
        radius: f32,
    },
}

/// The maximum of `alpha + beta·s + mu·√(r2 − (u0 + u1·s)²)` over `s ∈ [lo, hi]` where the
/// root is real, and where it is reached (`None` when nowhere). The function is concave, so
/// the unconstrained maximum clamped into the feasible interval is the answer.
#[allow(clippy::too_many_arguments)]
fn max_root_form(
    alpha: f32,
    beta: f32,
    mu: f32,
    r2: f32,
    u0: f32,
    u1: f32,
    lo: f32,
    hi: f32,
) -> Option<(f32, f32)> {
    if r2 < 0.0 || lo > hi {
        return None;
    }
    let r = r2.sqrt();
    let value = |s: f32| {
        let u = u0 + u1 * s;
        alpha + beta * s + mu * (r2 - u * u).max(0.0).sqrt()
    };
    if u1.abs() < 1e-9 {
        if u0.abs() > r + EPS {
            return None;
        }
        let s = if beta > 0.0 { hi } else { lo };
        return Some((s, value(s)));
    }
    // Feasible s: |u0 + u1·s| <= r.
    let (a, b) = ((-r - u0) / u1, (r - u0) / u1);
    let (flo, fhi) = (lo.max(a.min(b)), hi.min(a.max(b)));
    if flo > fhi + EPS {
        return None;
    }
    let fhi = fhi.max(flo);
    // In terms of u the function is k·u + mu·√(r² − u²) (+ const), maximal at u*.
    let k = beta / u1;
    let u_star = if mu.abs() < 1e-9 {
        k.signum() * r
    } else {
        k * r / (k * k + mu * mu).sqrt()
    };
    let s = ((u_star - u0) / u1).clamp(flo, fhi);
    Some((s, value(s)))
}

/// What [`Shape::farthest`] measures distances from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Core {
    /// A point.
    Point(Vec3),
    /// The segment between two points.
    Segment(Vec3, Vec3),
    /// The line through a point along a unit direction.
    Line(Vec3, Vec3),
}

impl Core {
    /// The distance from `p`.
    fn distance(&self, p: Vec3) -> f32 {
        match *self {
            Core::Point(c) => (p - c).length(),
            Core::Segment(a, b) => {
                let ab = b - a;
                let len2 = ab.length_squared();
                let t = if len2 > 1e-12 {
                    ((p - a).dot(ab) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                (p - (a + ab * t)).length()
            }
            Core::Line(c, d) => {
                let w = p - c;
                (w - d * w.dot(d)).length()
            }
        }
    }
}

/// The largest value of `f` on the circle around `center` with unit `axis` and `radius`.
/// `f` is smooth with few maxima around the circle (a distance), so every local maximum of
/// 64 samples is refined by golden-section search between its neighbours, to the float
/// precision of the angle.
fn max_on_circle(center: Vec3, axis: Vec3, radius: f32, f: impl Fn(Vec3) -> f32) -> f32 {
    const SAMPLES: usize = 64;
    let u = axis.any_orthonormal_vector();
    let v = axis.cross(u);
    let at = |theta: f32| f(center + (u * theta.cos() + v * theta.sin()) * radius);
    let step = std::f32::consts::TAU / SAMPLES as f32;
    let values: Vec<f32> = (0..SAMPLES).map(|i| at(i as f32 * step)).collect();
    let mut best = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    for i in 0..SAMPLES {
        let (prev, next) = (
            values[(i + SAMPLES - 1) % SAMPLES],
            values[(i + 1) % SAMPLES],
        );
        if values[i] < prev || values[i] < next {
            continue;
        }
        let (mut lo, mut hi) = ((i as f32 - 1.0) * step, (i as f32 + 1.0) * step);
        let golden = 0.618_034f32;
        let (mut x1, mut x2) = (hi - golden * (hi - lo), lo + golden * (hi - lo));
        let (mut f1, mut f2) = (at(x1), at(x2));
        for _ in 0..40 {
            if f1 < f2 {
                lo = x1;
                x1 = x2;
                f1 = f2;
                x2 = lo + golden * (hi - lo);
                f2 = at(x2);
            } else {
                hi = x2;
                x2 = x1;
                f2 = f1;
                x1 = hi - golden * (hi - lo);
                f1 = at(x1);
            }
        }
        best = best.max(f1).max(f2);
    }
    best
}

/// Unit horizontal vector of `v` (`None` when `v` is vertical).
fn horizontal(v: Vec3) -> Option<Vec3> {
    let h = Vec3::new(v.x, 0.0, v.z);
    let len = h.length();
    (len > EPS).then(|| h / len)
}

impl Shape {
    /// The trigger or solid collider on `id` as the physics builds it: scaled by the
    /// entity's absolute world scale (boxes per axis, balls by the largest component,
    /// capsules and cylinders by Y and the largest horizontal one), then turned by the
    /// collider's rotation around its scaled offset. `None` without a collider, for mesh
    /// colliders (their shape is the mesh) and for non-finite transforms.
    pub(crate) fn of(world: &World, id: ember_runtime::core::EntityId) -> Option<Self> {
        if world.has::<ember_runtime::core::MeshCollider>(id) {
            return None;
        }
        let col = world.get::<Collider>(id).map(|c| *c)?;
        let (scale, rotation, translation) = world
            .live_global_transform(id)
            .matrix()
            .to_scale_rotation_translation();
        Self::from_parts(&col, scale, rotation, translation)
    }

    /// [`Shape::of`] for a collider with its entity's decomposed world transform.
    pub(crate) fn from_parts(
        col: &Collider,
        scale: Vec3,
        rotation: Quat,
        translation: Vec3,
    ) -> Option<Self> {
        if !(scale.is_finite() && translation.is_finite()) {
            return None;
        }
        // A transform scaled to nothing has no rotation to recover; the shape is flat
        // whichever way it turns.
        let rotation = if rotation.is_finite() {
            rotation
        } else {
            Quat::IDENTITY
        };
        let s = scale.abs();
        let extra = if col.rotation.is_finite() && col.rotation.length() > 0.5 {
            col.rotation.normalize()
        } else {
            Quat::IDENTITY
        };
        let offset = if col.offset.is_finite() {
            col.offset
        } else {
            Vec3::ZERO
        };
        let rot = (rotation * extra).normalize();
        let finite = |v: f32| if v.is_finite() { v.abs() } else { 0.0 };
        let kind = match col.shape {
            ColliderShape::Box { half_extents } => Kind::Box {
                half: Vec3::new(
                    finite(half_extents.x),
                    finite(half_extents.y),
                    finite(half_extents.z),
                ) * s,
            },
            ColliderShape::Sphere { radius } => Kind::Sphere {
                radius: finite(radius) * s.max_element(),
            },
            ColliderShape::Capsule {
                half_height,
                radius,
            } => Kind::Capsule {
                half_height: finite(half_height) * s.y,
                radius: finite(radius) * s.x.max(s.z),
            },
            ColliderShape::Cylinder {
                half_height,
                radius,
            } => Kind::Cylinder {
                half_height: finite(half_height) * s.y,
                radius: finite(radius) * s.x.max(s.z),
            },
        };
        let shape = Self {
            center: translation + rotation * (s * offset),
            axes: [rot * Vec3::X, rot * Vec3::Y, rot * Vec3::Z],
            kind,
        };
        shape.center.is_finite().then_some(shape)
    }

    /// The smallest world size of the shape along any of its own directions (m).
    pub(crate) fn min_size(&self) -> f32 {
        match self.kind {
            Kind::Box { half } => 2.0 * half.min_element(),
            Kind::Sphere { radius } | Kind::Capsule { radius, .. } => 2.0 * radius,
            Kind::Cylinder {
                half_height,
                radius,
            } => 2.0 * half_height.min(radius),
        }
    }

    /// The same shape made smaller by `by` on every side (sizes stop at zero).
    pub(crate) fn shrunk(&self, by: f32) -> Self {
        let less = |v: f32| (v - by).max(0.0);
        let kind = match self.kind {
            Kind::Box { half } => Kind::Box {
                half: Vec3::new(less(half.x), less(half.y), less(half.z)),
            },
            Kind::Sphere { radius } => Kind::Sphere {
                radius: less(radius),
            },
            Kind::Capsule {
                half_height,
                radius,
            } => Kind::Capsule {
                half_height,
                radius: less(radius),
            },
            Kind::Cylinder {
                half_height,
                radius,
            } => Kind::Cylinder {
                half_height: less(half_height),
                radius: less(radius),
            },
        };
        Self { kind, ..*self }
    }

    /// The core segment of a capsule or cylinder (its two end centres).
    fn segment(&self, half_height: f32) -> (Vec3, Vec3) {
        let a = self.axes[1] * half_height;
        (self.center - a, self.center + a)
    }

    /// The box's corners.
    fn corners(&self, half: Vec3) -> [Vec3; 8] {
        std::array::from_fn(|i| {
            let sx = if i & 1 == 0 { -1.0 } else { 1.0 };
            let sy = if i & 2 == 0 { -1.0 } else { 1.0 };
            let sz = if i & 4 == 0 { -1.0 } else { 1.0 };
            self.center
                + self.axes[0] * (sx * half.x)
                + self.axes[1] * (sy * half.y)
                + self.axes[2] * (sz * half.z)
        })
    }

    /// The support function: the largest `n·p` over the shape.
    pub(crate) fn support(&self, n: Vec3) -> f32 {
        self.support_point(n).dot(n)
    }

    /// A point of the shape where `n·p` is largest.
    pub(crate) fn support_point(&self, n: Vec3) -> Vec3 {
        let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
        match self.kind {
            Kind::Box { half } => {
                self.center
                    + self.axes[0] * (sign(self.axes[0].dot(n)) * half.x)
                    + self.axes[1] * (sign(self.axes[1].dot(n)) * half.y)
                    + self.axes[2] * (sign(self.axes[2].dot(n)) * half.z)
            }
            Kind::Sphere { radius } => self.center + n.normalize_or_zero() * radius,
            Kind::Capsule {
                half_height,
                radius,
            } => {
                let a = self.axes[1];
                self.center + a * (sign(a.dot(n)) * half_height) + n.normalize_or_zero() * radius
            }
            Kind::Cylinder {
                half_height,
                radius,
            } => {
                let a = self.axes[1];
                let radial = (n - a * a.dot(n)).normalize_or_zero();
                self.center + a * (sign(a.dot(n)) * half_height) + radial * radius
            }
        }
    }

    /// Points among which the maximum of `n·p` over the shape and any convex prism is
    /// found when it lies inside the prism (every corner of a box, whose maximum may be a
    /// whole face; the support point otherwise).
    fn support_candidates(&self, n: Vec3, out: &mut Vec<Vec3>) {
        match self.kind {
            Kind::Box { half } => out.extend(self.corners(half)),
            _ => out.push(self.support_point(n)),
        }
    }

    /// The highest point of the shape (m).
    pub(crate) fn top(&self) -> f32 {
        self.support(Vec3::Y)
    }

    /// The lowest point of the shape (m).
    pub(crate) fn bottom(&self) -> f32 {
        -self.support(Vec3::NEG_Y)
    }

    /// The height of the shape's top on the vertical line through `(x, z)`, if the line
    /// meets the shape.
    pub(crate) fn top_at(&self, x: f32, z: f32) -> Option<f32> {
        let w = Vec3::new(x - self.center.x, 0.0, z - self.center.z);
        match self.kind {
            Kind::Box { half } => {
                // The vertical line c + w + t·Y through the box's slabs.
                let (mut lo, mut hi) = (f32::NEG_INFINITY, f32::INFINITY);
                for k in 0..3 {
                    let (o, d) = (self.axes[k].dot(w), self.axes[k].y);
                    if d.abs() < 1e-9 {
                        if o.abs() > half[k] + EPS {
                            return None;
                        }
                    } else {
                        let (t1, t2) = ((-half[k] - o) / d, (half[k] - o) / d);
                        lo = lo.max(t1.min(t2));
                        hi = hi.min(t1.max(t2));
                    }
                }
                (lo <= hi + EPS && hi.is_finite()).then_some(self.center.y + hi)
            }
            Kind::Sphere { radius } => {
                let d2 = w.length_squared();
                (d2 <= radius * radius).then(|| self.center.y + (radius * radius - d2).sqrt())
            }
            Kind::Capsule {
                half_height,
                radius,
            } => {
                // A capsule is a cylinder with a ball on each end.
                let (a, b) = self.segment(half_height);
                let ball = |c: Vec3| Shape {
                    center: c,
                    kind: Kind::Sphere { radius },
                    ..*self
                };
                let cylinder = Shape {
                    kind: Kind::Cylinder {
                        half_height,
                        radius,
                    },
                    ..*self
                };
                [ball(a), ball(b), cylinder]
                    .iter()
                    .filter_map(|s| s.top_at(x, z))
                    .reduce(f32::max)
            }
            Kind::Cylinder {
                half_height,
                radius,
            } => {
                // Points c + w + t·Y with |a·q| <= h and |q − (a·q)a| <= r.
                let a = self.axes[1];
                let (mut lo, mut hi) = (f32::NEG_INFINITY, f32::INFINITY);
                let (o, d) = (a.dot(w), a.y);
                if d.abs() < 1e-9 {
                    if o.abs() > half_height + EPS {
                        return None;
                    }
                } else {
                    let (t1, t2) = ((-half_height - o) / d, (half_height - o) / d);
                    lo = t1.min(t2);
                    hi = t1.max(t2);
                }
                let p = w - a * o;
                let q = Vec3::Y - a * d;
                let (qa, qb, qc) = (q.length_squared(), 2.0 * p.dot(q), p.length_squared());
                let qc = qc - radius * radius;
                if qa < 1e-9 {
                    if qc > EPS {
                        return None;
                    }
                } else {
                    let disc = qb * qb - 4.0 * qa * qc;
                    if disc < 0.0 {
                        return None;
                    }
                    let root = disc.sqrt();
                    lo = lo.max((-qb - root) / (2.0 * qa));
                    hi = hi.min((-qb + root) / (2.0 * qa));
                }
                (lo <= hi + EPS && hi.is_finite()).then_some(self.center.y + hi)
            }
        }
    }

    /// The point of the shape's cross-section by the vertical plane `nu·p = kappa` (`nu`
    /// unit and horizontal) where `m·p` is largest (`m` lies in the plane). `None` when the
    /// plane misses the shape.
    pub(crate) fn section_max(&self, nu: Vec3, kappa: f32, m: Vec3) -> Option<Vec3> {
        match self.kind {
            Kind::Box { half } => {
                let c = self.corners(half);
                let side = |p: Vec3| nu.dot(p) - kappa;
                let mut best: Option<(f32, Vec3)> = None;
                let mut take = |p: Vec3| {
                    let v = m.dot(p);
                    if best.is_none_or(|(b, _)| v > b) {
                        best = Some((v, p));
                    }
                };
                // The section's corners: where the box's edges cross the plane.
                for i in 0..8usize {
                    for bit in [1usize, 2, 4] {
                        let j = i | bit;
                        if j == i {
                            continue;
                        }
                        let (p, q) = (c[i], c[j]);
                        let (sp, sq) = (side(p), side(q));
                        if sp.abs() <= EPS {
                            take(p);
                        }
                        if sq.abs() <= EPS {
                            take(q);
                        }
                        if (sp < -EPS && sq > EPS) || (sp > EPS && sq < -EPS) {
                            take(p + (q - p) * (sp / (sp - sq)));
                        }
                    }
                }
                best.map(|(_, p)| p)
            }
            Kind::Sphere { radius } => {
                let d = nu.dot(self.center) - kappa;
                if d.abs() > radius + EPS {
                    return None;
                }
                let rho = (radius * radius - d * d).max(0.0).sqrt();
                Some(self.center - nu * d + m.normalize_or_zero() * rho)
            }
            Kind::Capsule {
                half_height,
                radius,
            } => {
                // Union of discs around the core segment's points q(s).
                let a = self.axes[1];
                let delta0 = nu.dot(self.center) - kappa;
                let delta1 = nu.dot(a);
                let (s, _) = max_root_form(
                    m.dot(self.center),
                    m.dot(a),
                    m.length(),
                    radius * radius,
                    delta0,
                    delta1,
                    -half_height,
                    half_height,
                )?;
                let q = self.center + a * s;
                let d = nu.dot(q) - kappa;
                let rho = (radius * radius - d * d).max(0.0).sqrt();
                Some(q - nu * d + m.normalize_or_zero() * rho)
            }
            Kind::Cylinder {
                half_height,
                radius,
            } => {
                let a = self.axes[1];
                let nu_p = nu - a * nu.dot(a);
                let along = nu.dot(a);
                if nu_p.length_squared() < 1e-12 {
                    // The plane is parallel to the end discs: one disc lies in it.
                    let s = (kappa - nu.dot(self.center)) / along;
                    if s.abs() > half_height + EPS {
                        return None;
                    }
                    let m_p = m - a * m.dot(a);
                    return Some(self.center + a * s + m_p.normalize_or_zero() * radius);
                }
                // On the disc at q(s), the plane cuts a chord: w = γ·ν⊥/|ν⊥|² + τ·e.
                let e = a.cross(nu_p).normalize_or_zero();
                let len = nu_p.length();
                let g0 = kappa - nu.dot(self.center);
                let g1 = -along;
                let mn = m.dot(nu_p) / (len * len);
                let (s, _) = max_root_form(
                    m.dot(self.center) + g0 * mn,
                    m.dot(a) + g1 * mn,
                    m.dot(e).abs(),
                    radius * radius,
                    g0 / len,
                    g1 / len,
                    -half_height,
                    half_height,
                )?;
                let gamma = g0 + g1 * s;
                let tau2 = radius * radius - (gamma / len) * (gamma / len);
                let tau = tau2.max(0.0).sqrt() * if m.dot(e) >= 0.0 { 1.0 } else { -1.0 };
                Some(self.center + a * s + nu_p * (gamma / (len * len)) + e * tau)
            }
        }
    }

    /// Whether the plan view of the segment `a`–`b` crosses the inside of the shape's plan
    /// view (touching its outline does not count).
    pub(crate) fn crossed_by(&self, a: Vec3, b: Vec3) -> bool {
        let Some(t) = horizontal(b - a) else {
            return false;
        };
        let nu = Vec3::new(-t.z, 0.0, t.x);
        let kappa = nu.dot(a);
        let (Some(hi), Some(lo)) = (
            self.section_max(nu, kappa, t),
            self.section_max(nu, kappa, -t),
        ) else {
            return false;
        };
        let (e0, e1) = (t.dot(a), t.dot(b));
        let (s0, s1) = (t.dot(lo), t.dot(hi));
        // An overlap of the open intervals, and a section with some width across; the
        // plane must cut the plan view inside, not graze its outline.
        s1 - s0 > EPS
            && e0.max(s0) < e1.min(s1) - EPS
            && self.section_max(nu, kappa + EPS, t).is_some()
            && self.section_max(nu, kappa - EPS, t).is_some()
    }

    /// The extent of the shape's plan view along the line through `a` in the horizontal
    /// unit direction `t`: the smallest and largest `t · p` of its points in that vertical
    /// plane. `None` when the line misses it.
    pub(crate) fn chord(&self, a: Vec3, t: Vec3) -> Option<(f32, f32)> {
        let nu = Vec3::new(-t.z, 0.0, t.x);
        let kappa = nu.dot(a);
        let hi = self.section_max(nu, kappa, t)?;
        let lo = self.section_max(nu, kappa, -t)?;
        Some((t.dot(lo), t.dot(hi)))
    }

    /// Whether `inner` lies inside the shape without touching its surface: within every
    /// face of a box, the radius of a ball's centre or a capsule's core segment, and a
    /// cylinder's end planes and the radius of its axis. Exact for every pair of shapes
    /// (see [`Shape::farthest`]).
    pub(crate) fn contains(&self, inner: &Shape) -> bool {
        match self.kind {
            Kind::Box { half } => (0..3).all(|k| {
                [1.0f32, -1.0].iter().all(|sign| {
                    let n = self.axes[k] * *sign;
                    inner.support(n) < n.dot(self.center) + half[k]
                })
            }),
            Kind::Sphere { radius } => inner.farthest(Core::Point(self.center)) < radius,
            Kind::Capsule {
                half_height,
                radius,
            } => {
                let (a, b) = self.segment(half_height);
                inner.farthest(Core::Segment(a, b)) < radius
            }
            Kind::Cylinder {
                half_height,
                radius,
            } => {
                let a = self.axes[1];
                let c = a.dot(self.center);
                inner.support(a) < c + half_height
                    && inner.support(-a) < -c + half_height
                    && inner.farthest(Core::Line(self.center, a)) < radius
            }
        }
    }

    /// The largest distance from `core` to a point of the shape. Distance from a point, a
    /// segment or a line is convex, so its maximum over a convex shape lies at one of the
    /// shape's extreme points: a box's corners, a ball's point straight away from the core
    /// (its centre's distance plus the radius), a capsule's core ends plus the radius, and
    /// somewhere on a cylinder's two rims, which are searched along their angle.
    pub(crate) fn farthest(&self, core: Core) -> f32 {
        match self.kind {
            Kind::Box { half } => self
                .corners(half)
                .iter()
                .map(|p| core.distance(*p))
                .fold(0.0, f32::max),
            Kind::Sphere { radius } => core.distance(self.center) + radius,
            Kind::Capsule {
                half_height,
                radius,
            } => {
                let (a, b) = self.segment(half_height);
                core.distance(a).max(core.distance(b)) + radius
            }
            Kind::Cylinder {
                half_height,
                radius,
            } => {
                let (a, b) = self.segment(half_height);
                let axis = self.axes[1];
                let rim = |q: Vec3| max_on_circle(q, axis, radius, |p| core.distance(p));
                rim(a).max(rim(b))
            }
        }
    }

    /// The upward facets of the shape in `win` as floor pieces, clipped to its heights:
    /// a box's faces exactly; round shapes inscribed, with enough segments around
    /// ([`round_segments`]) to stay within [`ROUND_TOLERANCE`] of the true surface (never
    /// above it), and a cylinder's flat ends as one polygon each.
    pub(crate) fn floor_pieces(&self, win: &Window, out: &mut Vec<Piece>) {
        match self.kind {
            Kind::Box { half } => {
                let c = self.corners(half);
                // Faces as corner indices in outward counter-clockwise order.
                const FACES: [[usize; 4]; 6] = [
                    [0, 4, 6, 2],
                    [1, 3, 7, 5],
                    [0, 1, 5, 4],
                    [2, 6, 7, 3],
                    [0, 2, 3, 1],
                    [4, 5, 7, 6],
                ];
                for f in FACES {
                    win.push(f.iter().map(|&i| c[i]).collect(), out);
                }
            }
            Kind::Sphere { radius } => self.round_pieces(0.0, radius, true, win, out),
            Kind::Capsule {
                half_height,
                radius,
            } => self.round_pieces(half_height, radius, true, win, out),
            Kind::Cylinder {
                half_height,
                radius,
            } => self.round_pieces(half_height, radius, false, win, out),
        }
    }

    /// Inscribed facets of a capsule (`caps`; a ball when `half_height` is 0) or cylinder
    /// in `win`. Rings of a rounded end have fewer segments the smaller they are (halved
    /// while a segment stays no longer than one on the widest ring), so facets keep about
    /// the same size up to the poles instead of thinning into slivers; rings of different
    /// counts are joined by triangles. Bands between two rings that miss the window are
    /// skipped whole, so a trigger on top of a large ball measures only the facets near it.
    fn round_pieces(
        &self,
        half_height: f32,
        radius: f32,
        caps: bool,
        win: &Window,
        out: &mut Vec<Piece>,
    ) {
        let n = round_segments(radius);
        let [x, y, z] = self.axes;
        let around: Vec<(f32, f32)> = (0..n)
            .map(|k| {
                let theta = std::f32::consts::TAU * k as f32 / n as f32;
                (theta.cos(), theta.sin())
            })
            .collect();
        // Segments of a ring of radius `r` (0 for a pole, a point).
        let count = |r: f32| {
            if r <= 0.0 {
                return 0;
            }
            let mut c = n;
            while c.is_multiple_of(2) && c >= 8 && 2.0 * r * (n / c) as f32 <= radius {
                c /= 2;
            }
            c
        };
        // Rings from the bottom to the top: (axial position, ring radius, segments).
        let mut rings: Vec<(f32, f32, usize)> = Vec::new();
        if caps {
            let lat = n / 2;
            for i in 0..=lat {
                let phi =
                    std::f32::consts::PI * (i as f32 / lat as f32) - std::f32::consts::FRAC_PI_2;
                let hh = if i <= lat / 2 {
                    -half_height
                } else {
                    half_height
                };
                // The poles are points.
                let r = if i == 0 || i == lat {
                    0.0
                } else {
                    radius * phi.cos()
                };
                rings.push((hh + radius * phi.sin(), r, count(r)));
                if i == lat / 2 && half_height > 0.0 {
                    rings.push((half_height, radius, n));
                }
            }
        } else {
            rings = vec![(-half_height, radius, n), (half_height, radius, n)];
        }
        // Point `j` of a ring of `c` segments (`c` divides `n`; a pole has one point).
        let point = |(h, r, c): (f32, f32, usize), j: usize| {
            let (cs, sn) = if c == 0 {
                (0.0, 0.0)
            } else {
                around[(j % c) * (n / c)]
            };
            self.center + y * h + (x * cs + z * sn) * r
        };
        // The world box of a ring: its extent along a world axis `e` is `r · √(1 − (y·e)²)`.
        let ring_box = |(h, r, _): (f32, f32, usize)| {
            let q = self.center + y * h;
            let ext = Vec3::new(
                (1.0 - y.x * y.x).max(0.0).sqrt(),
                (1.0 - y.y * y.y).max(0.0).sqrt(),
                (1.0 - y.z * y.z).max(0.0).sqrt(),
            ) * r;
            (q - ext, q + ext)
        };
        for w in rings.windows(2) {
            let ((a0, a1), (b0, b1)) = (ring_box(w[0]), ring_box(w[1]));
            if !win.overlaps(a0.min(b0), a1.max(b1)) {
                continue;
            }
            // Zip the two rings together around the axis, outward counter-clockwise: a
            // quad where both step at once, else a triangle stepping the ring whose next
            // point comes first (a pole never steps).
            let (lower, upper) = (w[0], w[1]);
            let (cl, cu) = (lower.2, upper.2);
            let (mut j, mut k) = (0usize, 0usize);
            while (cl > 0 && j < cl) || (cu > 0 && k < cu) {
                // Compare the next angles (j + 1) / cl and (k + 1) / cu.
                let step_lower = cl > 0 && j < cl && (cu == 0 || (j + 1) * cu <= (k + 1) * cl);
                let step_upper = cu > 0 && k < cu && (cl == 0 || (k + 1) * cl <= (j + 1) * cu);
                let pts = match (step_lower, step_upper) {
                    (true, true) => vec![
                        point(lower, j),
                        point(upper, k),
                        point(upper, k + 1),
                        point(lower, j + 1),
                    ],
                    (true, false) => vec![point(lower, j), point(upper, k), point(lower, j + 1)],
                    (false, true) => vec![point(lower, j), point(upper, k), point(upper, k + 1)],
                    (false, false) => break,
                };
                j += usize::from(step_lower);
                k += usize::from(step_upper);
                win.push(pts, out);
            }
        }
        if !caps {
            // The flat ends: the top winds against the angle, the bottom with it.
            for (h, top) in [(-half_height, false), (half_height, true)] {
                let (lo, hi) = ring_box((h, radius, n));
                if !win.overlaps(lo, hi) {
                    continue;
                }
                let pts: Vec<Vec3> = if top {
                    (0..n).rev().map(|k| point((h, radius, n), k)).collect()
                } else {
                    (0..n).map(|k| point((h, radius, n), k)).collect()
                };
                win.push(pts, out);
            }
        }
    }
}

/// A flat, convex polygon of a floor, facing up.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Piece {
    /// Corners in order (counter-clockwise seen from above).
    pub pts: Vec<Vec3>,
    /// Unit normal, pointing up (`y >= UP_MIN`).
    pub normal: Vec3,
}

impl Piece {
    /// A piece from corners in outward counter-clockwise order (`None` for degenerate
    /// polygons and for walls and downward faces).
    pub(crate) fn new(pts: Vec<Vec3>) -> Option<Self> {
        if pts.len() < 3 || !pts.iter().all(|p| p.is_finite()) {
            return None;
        }
        let mut n = Vec3::ZERO;
        for i in 0..pts.len() {
            n += pts[i].cross(pts[(i + 1) % pts.len()]);
        }
        let n = n.normalize_or_zero();
        (n.y >= UP_MIN).then_some(Self { pts, normal: n })
    }

    /// Height of `p` above the piece's plane, measured vertically.
    fn height_of(&self, p: Vec3) -> f32 {
        (self.normal.dot(p) - self.normal.dot(self.pts[0])) / self.normal.y
    }

    /// Whether `(x, z)` lies over the piece (tolerance [`EPS`]).
    fn over(&self, p: Vec3) -> bool {
        let q = Vec2::new(p.x, p.z);
        (0..self.pts.len()).all(|i| {
            let a = self.pts[i];
            let b = self.pts[(i + 1) % self.pts.len()];
            let (a, b) = (Vec2::new(a.x, a.z), Vec2::new(b.x, b.z));
            // Counter-clockwise seen from above is clockwise in (x, z): inside is right.
            let e = b - a;
            let len = e.length();
            len < EPS || e.perp_dot(q - a) / len <= EPS
        })
    }

    /// The part of the piece between the heights `lo` and `hi` (`None` when nothing of it
    /// is left or it is too small to be a polygon).
    pub(crate) fn clipped(&self, lo: f32, hi: f32) -> Option<Self> {
        let mut pts = self.pts.clone();
        for (limit, keep_below) in [(hi, true), (lo, false)] {
            let inside = |p: &Vec3| {
                if keep_below {
                    p.y <= limit
                } else {
                    p.y >= limit
                }
            };
            if pts.iter().all(inside) {
                continue;
            }
            let mut next = Vec::with_capacity(pts.len() + 1);
            for i in 0..pts.len() {
                let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
                if inside(&p) {
                    next.push(p);
                }
                if inside(&p) != inside(&q) {
                    // Interpolate from the lower corner, so both pieces sharing this edge
                    // compute the same point.
                    let (a, b) = if (p.y, p.x, p.z) <= (q.y, q.x, q.z) {
                        (p, q)
                    } else {
                        (q, p)
                    };
                    let t = (limit - a.y) / (b.y - a.y);
                    next.push(a + (b - a) * t);
                }
            }
            pts = next;
            if pts.len() < 3 {
                return None;
            }
        }
        Some(Self {
            pts,
            normal: self.normal,
        })
    }

    /// The part of the piece where `d · (x, z) <= c` in plan view (`None` when nothing
    /// with an area is left).
    fn clip_plan(&self, (d, c): HalfPlane) -> Option<Self> {
        let side = |p: &Vec3| d.dot(Vec2::new(p.x, p.z)) - c;
        if self.pts.iter().all(|p| side(p) <= 0.0) {
            return Some(self.clone());
        }
        let count = self.pts.len();
        let mut next = Vec::with_capacity(count + 1);
        for i in 0..count {
            let (p, q) = (self.pts[i], self.pts[(i + 1) % count]);
            let (sp, sq) = (side(&p), side(&q));
            if sp <= 0.0 {
                next.push(p);
            }
            if (sp <= 0.0) != (sq <= 0.0) {
                next.push(p + (q - p) * (sp / (sp - sq)));
            }
        }
        if next.len() < 3 {
            return None;
        }
        let area: f32 = (0..next.len())
            .map(|i| {
                let (p, q) = (next[i], next[(i + 1) % next.len()]);
                p.x * q.z - q.x * p.z
            })
            .sum();
        (area.abs() > 1e-10).then_some(Self {
            pts: next,
            normal: self.normal,
        })
    }

    /// The piece minus the convex plan-view region where every half-plane of `region`
    /// holds, as convex parts: the part outside the first side, then the part inside it
    /// but outside the second, and so on.
    fn minus(&self, region: &[HalfPlane]) -> Vec<Self> {
        let mut out = Vec::new();
        let mut rest = Some(self.clone());
        for &(d, c) in region {
            let Some(r) = rest.take() else {
                break;
            };
            // Outside this side: d · q >= c.
            if let Some(o) = r.clip_plan((-d, -c)) {
                out.push(o);
            }
            rest = r.clip_plan((d, c));
        }
        out
    }
}

/// How far `shape` sticks out above `piece` (m; negative when sunk below it): the largest
/// height of the shape's top above the piece's plane over the part of the shape's footprint
/// the piece lies under. `None` when their plan views do not overlap. Exact (see the module
/// docs).
pub(crate) fn piece_reach(shape: &Shape, piece: &Piece, scratch: &mut Vec<Vec3>) -> Option<f32> {
    let n = piece.normal;
    let mut best: Option<f32> = None;
    let mut take = |v: f32| {
        if best.is_none_or(|b| v > b) {
            best = Some(v);
        }
    };
    // (1) The shape's highest point along the normal, over the piece.
    scratch.clear();
    shape.support_candidates(n, scratch);
    for p in scratch.iter() {
        if piece.over(*p) {
            take(piece.height_of(*p));
        }
    }
    let count = piece.pts.len();
    for i in 0..count {
        let (a, b) = (piece.pts[i], piece.pts[(i + 1) % count]);
        // (3) The shape's top over the corner.
        if let Some(y) = shape.top_at(a.x, a.z) {
            take(y - a.y);
        }
        // (2) The cross-section by the edge's vertical plane, within the edge.
        let Some(t) = horizontal(b - a) else {
            continue;
        };
        let nu = Vec3::new(-t.z, 0.0, t.x);
        let m = n - nu * n.dot(nu);
        if let Some(p) = shape.section_max(nu, nu.dot(a), m) {
            let (s, s0, s1) = (t.dot(p), t.dot(a), t.dot(b));
            if s >= s0.min(s1) - EPS && s <= s0.max(s1) + EPS {
                take(piece.height_of(p));
            }
        }
    }
    best
}

/// Quantised plan-view key of a point (0.1 mm).
fn key(p: Vec3) -> (i64, i64) {
    (
        (p.x as f64 * 1e4).round() as i64,
        (p.z as f64 * 1e4).round() as i64,
    )
}

/// Plan-view bounding box of a piece (`y` unused).
fn plan_box(piece: &Piece) -> (Vec3, Vec3) {
    piece.pts.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
    )
}

/// Where the plan views of the segments `a`–`b` and `c`–`d` cross, as the parameter along
/// `a`–`b` (0 at `a`, 1 at `b`); `None` when they do not cross or are parallel.
fn plan_crossing(a: Vec3, b: Vec3, c: Vec3, d: Vec3) -> Option<f32> {
    let (a, b, c, d) = (
        Vec2::new(a.x, a.z),
        Vec2::new(b.x, b.z),
        Vec2::new(c.x, c.z),
        Vec2::new(d.x, d.z),
    );
    let (r, q) = (b - a, d - c);
    let denom = r.perp_dot(q);
    if denom.abs() < 1e-12 {
        return None;
    }
    let t = (c - a).perp_dot(q) / denom;
    let u = (c - a).perp_dot(r) / denom;
    ((-1e-6..=1.0 + 1e-6).contains(&u) && (0.0..=1.0).contains(&t)).then_some(t)
}

/// Whether the pieces of a floor, together, cover the plan view of `shape` shrunk by
/// `slack`: the shape's centre lies over a piece, and no stretch of the floor's outline
/// crosses the shrunk plan view.
///
/// The outline is found in two steps. An edge that another piece runs along the other way
/// (a mesh's shared edge, a step's upper and lower edges in plan view) is inside the floor.
/// Every other edge that crosses the shrunk plan view (a tile's side, a hole's rim) is
/// followed [`SEAM_GAP`] outside its piece, across the part of the plan view it crosses:
/// that line is cut wherever another piece's edge crosses it, and each stretch between
/// cuts is outline when its midpoint lies over no piece. So tiles of any sizes side by
/// side, overlapping tiles and tiles a hair apart are one floor, while a gap or a pit
/// wider than the seam is a way in.
pub(crate) fn covers(pieces: &[Piece], shape: &Shape, slack: f32) -> bool {
    if !pieces.iter().any(|p| p.over(shape.center)) {
        return false;
    }
    let mut directed: HashSet<((i64, i64), (i64, i64))> = HashSet::new();
    for piece in pieces {
        let count = piece.pts.len();
        for i in 0..count {
            directed.insert((key(piece.pts[i]), key(piece.pts[(i + 1) % count])));
        }
    }
    let inner = shape.shrunk(slack);
    let reach = Window::around(&inner, SEAM_GAP + EPS, f32::NEG_INFINITY, f32::INFINITY);
    let boxes: Vec<(Vec3, Vec3)> = pieces.iter().map(plan_box).collect();
    let mut cuts: Vec<f32> = Vec::new();
    for piece in pieces {
        let count = piece.pts.len();
        for i in 0..count {
            let (a, b) = (piece.pts[i], piece.pts[(i + 1) % count]);
            let (ka, kb) = (key(a), key(b));
            if ka == kb || directed.contains(&(kb, ka)) {
                continue;
            }
            if !reach.overlaps(a.min(b), a.max(b)) || !inner.crossed_by(a, b) {
                continue;
            }
            // Outside the piece: to the left of a → b in plan view (see `Piece::over`).
            let Some(t) = horizontal(b - a) else {
                continue;
            };
            let out = Vec3::new(-t.z, 0.0, t.x) * SEAM_GAP;
            let (a, b) = (a + out, b + out);
            let Some((s0, s1)) = inner.chord(a, t) else {
                continue;
            };
            let (e0, e1) = (t.dot(a), t.dot(b));
            let (lo, hi) = (s0.max(e0), s1.min(e1));
            if hi - lo <= EPS {
                // The plan view is crossed only within the seam.
                continue;
            }
            let (p, q) = (a + t * (lo - e0), a + t * (hi - e0));
            let (line_lo, line_hi) = (p.min(q), p.max(q));
            cuts.clear();
            cuts.extend([0.0, 1.0]);
            for (other, (blo, bhi)) in pieces.iter().zip(&boxes) {
                if blo.x > line_hi.x || bhi.x < line_lo.x || blo.z > line_hi.z || bhi.z < line_lo.z
                {
                    continue;
                }
                let n = other.pts.len();
                for j in 0..n {
                    if let Some(u) = plan_crossing(p, q, other.pts[j], other.pts[(j + 1) % n]) {
                        cuts.push(u);
                    }
                }
            }
            cuts.sort_by(f32::total_cmp);
            for w in cuts.windows(2) {
                if w[1] - w[0] < 1e-6 {
                    continue;
                }
                let m = p + (q - p) * (0.5 * (w[0] + w[1]));
                let covered = pieces.iter().zip(&boxes).any(|(other, (blo, bhi))| {
                    m.x >= blo.x - EPS
                        && m.x <= bhi.x + EPS
                        && m.z >= blo.z - EPS
                        && m.z <= bhi.z + EPS
                        && other.over(m)
                });
                if !covered {
                    return false;
                }
            }
        }
    }
    true
}

/// The parts of `pieces` that are the floor's top (`owner`: the collider a piece belongs
/// to). Where the plan views of two pieces overlap, the part of the lower one under the
/// higher one is cut away, so a trigger lying on a tile laid over a larger floor is
/// measured against the tile. Pieces of one convex collider or heightfield never overlap
/// each other; those of an owner in `self_overlapping` (a triangle mesh: a bridge over
/// its own ground) are compared with each other too.
///
/// Every fragment stays a convex polygon (the piece minus a convex region is cut into the
/// parts outside each of the region's sides). Should the cuts run past [`MAX_FRAGMENTS`],
/// the pieces are kept whole: a lower piece then still counts, which can only make the
/// trigger reach further (the side on which the checks stay quiet).
pub(crate) fn top_parts(
    pieces: Vec<(usize, Piece)>,
    self_overlapping: &[usize],
) -> Vec<(usize, Piece)> {
    let boxes: Vec<(Vec3, Vec3)> = pieces.iter().map(|(_, p)| plan_box(p)).collect();
    let crowded =
        |owner: usize| pieces.iter().filter(|(o, _)| *o == owner).count() > MAX_SELF_OVERLAP_PIECES;
    let compare_own: Vec<usize> = self_overlapping
        .iter()
        .copied()
        .filter(|o| !crowded(*o))
        .collect();
    // Pairs whose plan boxes overlap, by a sweep along x.
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by(|&a, &b| boxes[a].0.x.total_cmp(&boxes[b].0.x).then(a.cmp(&b)));
    let mut hiders: Vec<Vec<usize>> = vec![Vec::new(); pieces.len()];
    for (n, &i) in order.iter().enumerate() {
        for &j in &order[n + 1..] {
            if boxes[j].0.x >= boxes[i].1.x - EPS {
                break;
            }
            if boxes[j].0.z >= boxes[i].1.z - EPS || boxes[i].0.z >= boxes[j].1.z - EPS {
                continue;
            }
            let (oi, oj) = (pieces[i].0, pieces[j].0);
            if oi == oj && !compare_own.contains(&oi) {
                continue;
            }
            if plan_separated(&pieces[i].1, &pieces[j].1) {
                continue;
            }
            hiders[i].push(j);
            hiders[j].push(i);
        }
    }
    let mut out: Vec<(usize, Piece)> = Vec::with_capacity(pieces.len());
    for (i, (owner, piece)) in pieces.iter().enumerate() {
        let mut parts = vec![piece.clone()];
        for &j in &hiders[i] {
            let Some(region) = hidden_region(piece, &pieces[j].1) else {
                continue;
            };
            parts = parts.iter().flat_map(|part| part.minus(&region)).collect();
            if parts.is_empty() || out.len() + parts.len() > MAX_FRAGMENTS {
                break;
            }
        }
        if out.len() + parts.len() > MAX_FRAGMENTS {
            out.clear();
            break;
        }
        out.extend(parts.into_iter().map(|p| (*owner, p)));
    }
    if out.is_empty() && !pieces.is_empty() {
        // Too many fragments (or, harmlessly, everything hidden by itself): keep them whole.
        return pieces;
    }
    out
}

/// A plan-view half-plane `d · (x, z) <= c`.
type HalfPlane = (Vec2, f32);

/// Whether the plan views of two convex pieces only touch or are apart (a separating
/// line among their edges).
fn plan_separated(a: &Piece, b: &Piece) -> bool {
    let separates = |p: &Piece, q: &Piece| {
        (0..p.pts.len()).any(|i| {
            let (d, c) = edge_half_plane(p.pts[i], p.pts[(i + 1) % p.pts.len()]);
            d.length_squared() > 1e-12
                && q.pts
                    .iter()
                    .all(|v| d.dot(Vec2::new(v.x, v.z)) >= c - EPS * d.length())
        })
    };
    separates(a, b) || separates(b, a)
}

/// The half-plane on the inside of a piece's edge `a` → `b` (see [`Piece::over`]).
fn edge_half_plane(a: Vec3, b: Vec3) -> HalfPlane {
    let e = Vec2::new(b.x - a.x, b.z - a.z);
    // e.perp_dot(q - a) <= 0  ⇔  (-e.y, e.x) · q <= (-e.y, e.x) · a
    let d = Vec2::new(-e.y, e.x);
    (d, d.dot(Vec2::new(a.x, a.z)))
}

/// The plan-view region where `above` lies higher than `piece` (by more than the
/// tolerance): `above`'s plan view and a half-plane. `None` when `above` is nowhere
/// higher over their overlap.
fn hidden_region(piece: &Piece, above: &Piece) -> Option<Vec<HalfPlane>> {
    // Height of each plane over (x, z): y = y0 − (n.x (x − x0) + n.z (z − z0)) / n.y.
    let plane = |p: &Piece| {
        let (n, o) = (p.normal, p.pts[0]);
        let (gx, gz) = (-n.x / n.y, -n.z / n.y);
        (gx, gz, o.y - gx * o.x - gz * o.z)
    };
    let ((ax, az, ac), (bx, bz, bc)) = (plane(above), plane(piece));
    // f = above − piece, linear; its largest value over the overlap is at most its
    // largest over both pieces' corners.
    let (fx, fz, fc) = (ax - bx, az - bz, ac - bc);
    let f = |v: &Vec3| fx * v.x + fz * v.z + fc;
    let tol = 1e-4;
    if piece.pts.iter().chain(&above.pts).all(|v| f(v) <= tol) {
        return None;
    }
    let count = above.pts.len();
    let mut region: Vec<HalfPlane> = (0..count)
        .map(|i| edge_half_plane(above.pts[i], above.pts[(i + 1) % count]))
        .filter(|(d, _)| d.length_squared() > 1e-12)
        .collect();
    // f > tol  ⇔  −(fx, fz) · q < fc − tol
    if fx.abs() + fz.abs() > 1e-9 {
        region.push((Vec2::new(-fx, -fz), fc - tol));
    } else if fc <= tol {
        return None;
    }
    Some(region)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::{EulerRot, Quat};

    fn shape(kind: Kind, center: Vec3, rot: Quat) -> Shape {
        Shape {
            center,
            axes: [rot * Vec3::X, rot * Vec3::Y, rot * Vec3::Z],
            kind,
        }
    }

    /// The top over (x, z) by brute force: the highest of many points of the shape on
    /// that vertical line, sampled densely.
    /// Whether `p` lies in `s` (within `tol`).
    fn inside(s: &Shape, p: Vec3, tol: f32) -> bool {
        let q = p - s.center;
        let l = Vec3::new(s.axes[0].dot(q), s.axes[1].dot(q), s.axes[2].dot(q));
        match s.kind {
            Kind::Box { half } => (l.abs() - half).max_element() <= tol,
            Kind::Sphere { radius } => l.length() <= radius + tol,
            Kind::Capsule {
                half_height,
                radius,
            } => {
                let y = l.y.clamp(-half_height, half_height);
                (l - Vec3::new(0.0, y, 0.0)).length() <= radius + tol
            }
            Kind::Cylinder {
                half_height,
                radius,
            } => l.y.abs() <= half_height + tol && Vec2::new(l.x, l.z).length() <= radius + tol,
        }
    }

    fn brute_top(s: &Shape, x: f32, z: f32) -> Option<f32> {
        let inside = |p: Vec3| inside(s, p, 1e-4);
        (0..20_000)
            .map(|i| s.center.y - 5.0 + 10.0 * i as f32 / 20_000.0)
            .filter(|y| inside(Vec3::new(x, *y, z)))
            .reduce(f32::max)
    }

    fn shapes() -> Vec<Shape> {
        let tilt = Quat::from_euler(EulerRot::XYZ, 0.4, 0.7, -0.3);
        let c = Vec3::new(0.3, 1.0, -0.2);
        vec![
            shape(
                Kind::Box {
                    half: Vec3::new(0.5, 0.1, 0.3),
                },
                c,
                tilt,
            ),
            shape(Kind::Sphere { radius: 0.6 }, c, tilt),
            shape(
                Kind::Capsule {
                    half_height: 0.4,
                    radius: 0.3,
                },
                c,
                tilt,
            ),
            shape(
                Kind::Cylinder {
                    half_height: 0.4,
                    radius: 0.3,
                },
                c,
                tilt,
            ),
            shape(
                Kind::Cylinder {
                    half_height: 0.4,
                    radius: 0.3,
                },
                c,
                Quat::IDENTITY,
            ),
            shape(
                Kind::Capsule {
                    half_height: 0.4,
                    radius: 0.3,
                },
                c,
                Quat::IDENTITY,
            ),
        ]
    }

    #[test]
    fn tops_match_brute_force() {
        for s in shapes() {
            for i in 0..15 {
                for j in 0..15 {
                    let (x, z) = (-0.8 + i as f32 * 0.11, -1.0 + j as f32 * 0.12);
                    let exact = s.top_at(x, z);
                    let brute = brute_top(&s, x, z);
                    match (exact, brute) {
                        (Some(e), Some(b)) => {
                            assert!((e - b).abs() < 2e-3, "{s:?} at {x},{z}: {e} vs {b}")
                        }
                        (None, None) => {}
                        // Grazing lines may differ by the sampling tolerance.
                        (e, b) => {
                            let near = e.or(b).unwrap();
                            assert!(
                                (near - s.center.y).abs() < 1.0,
                                "{s:?} at {x},{z}: {e:?} vs {b:?}"
                            );
                        }
                    }
                }
            }
            // The support function's top is never below a sampled top, and close to it
            // (the grid misses a box's top corner by up to its spacing times the slope).
            let sampled = brute_top_max(&s);
            assert!(
                s.top() >= sampled - 1e-4 && s.top() - sampled < 0.06,
                "{s:?}"
            );
        }
    }

    fn brute_top_max(s: &Shape) -> f32 {
        let mut best = f32::NEG_INFINITY;
        for i in 0..80 {
            for j in 0..80 {
                let (x, z) = (
                    s.center.x - 1.0 + i as f32 / 40.0,
                    s.center.z - 1.0 + j as f32 / 40.0,
                );
                if let Some(y) = s.top_at(x, z) {
                    best = best.max(y);
                }
            }
        }
        best
    }

    #[test]
    fn sections_match_brute_force() {
        // The maximum of m·p over the cross-section, against points of the section found by
        // vertical tops and bottoms along the plane.
        for s in shapes() {
            for (angle, offset) in [(0.3f32, 0.1f32), (1.2, -0.2), (2.5, 0.25)] {
                let nu = Vec3::new(angle.cos(), 0.0, angle.sin());
                let t = Vec3::new(-nu.z, 0.0, nu.x);
                let kappa = nu.dot(s.center) + offset;
                for m in [Vec3::Y, t, -t, (Vec3::Y + t * 0.5).normalize()] {
                    let exact = s.section_max(nu, kappa, m);
                    let mut brute = f32::NEG_INFINITY;
                    for i in 0..4000 {
                        let along = -2.0 + 4.0 * i as f32 / 4000.0;
                        let base = nu * kappa + t * along;
                        if let Some(top) = s.top_at(base.x, base.z) {
                            let bottom = -Shape {
                                center: Vec3::new(s.center.x, -s.center.y, s.center.z),
                                axes: [
                                    s.axes[0] * Vec3::new(1.0, -1.0, 1.0),
                                    s.axes[1] * Vec3::new(1.0, -1.0, 1.0),
                                    s.axes[2] * Vec3::new(1.0, -1.0, 1.0),
                                ],
                                kind: s.kind,
                            }
                            .top_at(base.x, base.z)
                            .unwrap_or(top);
                            for y in [top, bottom] {
                                brute = brute.max(m.dot(Vec3::new(base.x, y, base.z)));
                            }
                            // Interior heights matter for directions with a horizontal part.
                            for k in 1..20 {
                                let y = bottom + (top - bottom) * k as f32 / 20.0;
                                brute = brute.max(m.dot(Vec3::new(base.x, y, base.z)));
                            }
                        }
                    }
                    match exact {
                        Some(p) => {
                            assert!((nu.dot(p) - kappa).abs() < 1e-3, "{s:?}: off the plane");
                            assert!(
                                (m.dot(p) - brute).abs() < 5e-3,
                                "{s:?} m={m}: {} vs {brute}",
                                m.dot(p)
                            );
                        }
                        None => assert!(brute == f32::NEG_INFINITY, "{s:?}: missed a section"),
                    }
                }
            }
        }
    }

    /// The reach over a piece by brute force: the top minus the plane over a dense grid of
    /// columns inside the piece.
    fn brute_reach(s: &Shape, piece: &Piece) -> Option<f32> {
        let (lo, hi) = piece.pts.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(lo, hi), p| (lo.min(*p), hi.max(*p)),
        );
        let mut best: Option<f32> = None;
        let n = 300;
        for i in 0..=n {
            for j in 0..=n {
                let x = lo.x + (hi.x - lo.x) * i as f32 / n as f32;
                let z = lo.z + (hi.z - lo.z) * j as f32 / n as f32;
                let p = Vec3::new(x, 0.0, z);
                if !piece.over(p) {
                    continue;
                }
                if let Some(y) = s.top_at(x, z) {
                    let v = piece.height_of(Vec3::new(x, y, z));
                    best = Some(best.map_or(v, |b: f32| b.max(v)));
                }
            }
        }
        best
    }

    #[test]
    fn piece_reach_matches_brute_force() {
        let pieces = [
            // A sloped triangle partly under the shapes, a flat one under their middle, a
            // thin sliver (a narrow dip) and one off to the side.
            Piece::new(vec![
                Vec3::new(-1.0, 0.2, -1.0),
                Vec3::new(0.2, 0.5, 1.2),
                Vec3::new(1.0, 0.0, -0.8),
            ]),
            Piece::new(vec![
                Vec3::new(0.0, 0.6, -0.5),
                Vec3::new(0.2, 0.6, 0.4),
                Vec3::new(0.7, 0.6, -0.4),
            ]),
            Piece::new(vec![
                Vec3::new(0.25, 0.3, -1.5),
                Vec3::new(0.27, 0.3, 1.5),
                Vec3::new(0.29, 0.3, -1.5),
            ]),
            Piece::new(vec![
                Vec3::new(3.0, 0.0, 3.0),
                Vec3::new(3.0, 0.0, 4.0),
                Vec3::new(4.0, 0.0, 3.0),
            ]),
        ];
        let mut scratch = Vec::new();
        for s in shapes() {
            for p in pieces.iter() {
                let p = p.as_ref().expect("upward piece");
                let exact = piece_reach(&s, p, &mut scratch);
                let brute = brute_reach(&s, p);
                match (exact, brute) {
                    (Some(e), Some(b)) => {
                        assert!(e >= b - 2e-3, "{s:?} over {p:?}: {e} below sampled {b}");
                        assert!(e - b < 0.02, "{s:?} over {p:?}: {e} vs sampled {b}");
                    }
                    (None, None) => {}
                    (Some(e), None) => assert!(p.pts[0].x < 0.3, "{s:?}: {e} for a far piece"),
                    (None, Some(b)) => panic!("{s:?} over {p:?}: missed {b}"),
                }
            }
        }
    }

    #[test]
    fn pieces_clip_and_orient() {
        // Downward and vertical polygons are no floor.
        assert!(Piece::new(vec![Vec3::ZERO, Vec3::X, Vec3::Z]).is_none());
        assert!(Piece::new(vec![Vec3::ZERO, Vec3::Y, Vec3::X]).is_none());
        let up = Piece::new(vec![Vec3::ZERO, Vec3::Z, Vec3::X]).unwrap();
        assert!(up.normal.y > 0.99);
        let slope = Piece::new(vec![
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 1.0),
            Vec3::new(1.0, 0.0, 0.0),
        ])
        .unwrap();
        let cut = slope.clipped(0.25, 0.75).unwrap();
        assert!(
            cut.pts
                .iter()
                .all(|p| p.y >= 0.25 - 1e-6 && p.y <= 0.75 + 1e-6)
        );
        assert!(slope.clipped(2.0, 3.0).is_none());
        assert_eq!(slope.clipped(-1.0, 2.0).unwrap(), slope);
    }

    #[test]
    fn coverage_follows_the_outline() {
        // Two squares side by side (a seam) cover a box over the seam; one alone does not.
        let square = |x0: f32, y: f32| {
            Piece::new(vec![
                Vec3::new(x0, y, 0.0),
                Vec3::new(x0, y, 1.0),
                Vec3::new(x0 + 1.0, y, 1.0),
                Vec3::new(x0 + 1.0, y, 0.0),
            ])
            .unwrap()
        };
        let pad = shape(
            Kind::Box {
                half: Vec3::new(0.3, 0.05, 0.3),
            },
            Vec3::new(1.0, 0.1, 0.5),
            Quat::IDENTITY,
        );
        assert!(covers(&[square(0.0, 0.0), square(1.0, 0.0)], &pad, 0.01));
        assert!(!covers(&[square(0.0, 0.0)], &pad, 0.01));
        // A step: the upper and lower edges meet in plan view.
        assert!(covers(&[square(0.0, 0.0), square(1.0, 0.05)], &pad, 0.01));
        // Sticking out by less than the slack is fine.
        let edge = shape(
            Kind::Box {
                half: Vec3::new(0.3, 0.05, 0.3),
            },
            Vec3::new(0.705, 0.1, 0.5),
            Quat::IDENTITY,
        );
        assert!(covers(&[square(0.0, 0.0)], &edge, 0.01));
        // A disc over a corner of the seam, and one hanging off the outline.
        let disc = shape(
            Kind::Cylinder {
                half_height: 0.05,
                radius: 0.2,
            },
            Vec3::new(1.0, 0.1, 0.5),
            Quat::IDENTITY,
        );
        assert!(covers(&[square(0.0, 0.0), square(1.0, 0.0)], &disc, 0.01));
        let off = shape(
            Kind::Cylinder {
                half_height: 0.05,
                radius: 0.2,
            },
            Vec3::new(1.9, 0.1, 0.5),
            Quat::IDENTITY,
        );
        assert!(!covers(&[square(0.0, 0.0), square(1.0, 0.0)], &off, 0.01));
        // Nothing under the centre.
        let away = shape(
            Kind::Sphere { radius: 0.1 },
            Vec3::new(5.0, 0.0, 5.0),
            Quat::IDENTITY,
        );
        assert!(!covers(&[square(0.0, 0.0)], &away, 0.01));
    }

    #[test]
    fn round_floors_are_inscribed() {
        let mut pieces = Vec::new();
        let ball = shape(Kind::Sphere { radius: 1.0 }, Vec3::ZERO, Quat::IDENTITY);
        ball.floor_pieces(&Window::everywhere(), &mut pieces);
        assert!(!pieces.is_empty());
        for p in &pieces {
            assert!(p.normal.y >= UP_MIN);
            for q in &p.pts {
                assert!((q.length() - 1.0).abs() < 1e-4, "on the sphere: {q}");
            }
        }
        let mut pieces = Vec::new();
        let drum = shape(
            Kind::Cylinder {
                half_height: 0.5,
                radius: 1.0,
            },
            Vec3::ZERO,
            Quat::IDENTITY,
        );
        drum.floor_pieces(&Window::everywhere(), &mut pieces);
        assert!(
            pieces
                .iter()
                .all(|p| p.pts.iter().all(|q| (q.y - 0.5).abs() < 1e-5)),
            "the flat top only"
        );
        let mut pieces = Vec::new();
        let slab = shape(
            Kind::Box {
                half: Vec3::new(1.0, 0.1, 1.0),
            },
            Vec3::ZERO,
            Quat::from_rotation_x(0.3),
        );
        slab.floor_pieces(&Window::everywhere(), &mut pieces);
        assert_eq!(
            pieces.len(),
            2,
            "the top and the raised side of a tilted slab"
        );
    }

    /// Points of `s` on a dense grid over its bounding box.
    fn grid_points(s: &Shape, n: usize) -> Vec<Vec3> {
        let lo = Vec3::new(
            -s.support(Vec3::NEG_X),
            -s.support(Vec3::NEG_Y),
            -s.support(Vec3::NEG_Z),
        );
        let hi = Vec3::new(s.support(Vec3::X), s.support(Vec3::Y), s.support(Vec3::Z));
        let mut out = Vec::new();
        for i in 0..=n {
            for j in 0..=n {
                for k in 0..=n {
                    let f = Vec3::new(i as f32, j as f32, k as f32) / n as f32;
                    let p = lo + (hi - lo) * f;
                    if inside(s, p, 0.0) {
                        out.push(p);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn farthest_points_match_brute_force() {
        let tilt = Quat::from_euler(EulerRot::XYZ, -0.6, 0.2, 0.9);
        let cores = [
            Core::Point(Vec3::new(0.7, 1.4, 0.1)),
            Core::Segment(Vec3::new(-0.5, 0.2, 0.3), Vec3::new(0.9, 1.6, -0.4)),
            Core::Line(Vec3::new(0.1, 0.0, -0.3), (tilt * Vec3::Y).normalize()),
        ];
        for s in shapes() {
            let points = grid_points(&s, 48);
            for core in cores {
                let exact = s.farthest(core);
                let brute = points.iter().map(|p| core.distance(*p)).fold(0.0, f32::max);
                // The grid falls short of the extreme point by up to a cell.
                assert!(
                    exact >= brute - 1e-4 && exact - brute < 0.06,
                    "{s:?} from {core:?}: {exact} vs {brute}"
                );
            }
            // Through the circle search: a cylinder seen from a point straight off its rim.
            if let Kind::Cylinder {
                half_height,
                radius,
            } = s.kind
            {
                let rim = s.center + s.axes[1] * half_height + s.axes[0] * radius;
                let from = rim - s.axes[0] * 3.0 * radius;
                let far = s.farthest(Core::Point(from));
                let expect = Vec2::new(4.0 * radius, 0.0).length();
                assert!(
                    far >= expect - 1e-4
                        && far < (expect.powi(2) + 4.0 * half_height.powi(2)).sqrt() + 1e-4,
                    "{far} {expect}"
                );
            }
        }
    }

    #[test]
    fn containment_follows_the_real_shapes() {
        let tilt = Quat::from_euler(EulerRot::XYZ, 0.3, -0.5, 0.2);
        let c = Vec3::new(1.0, 2.0, -1.0);
        let solids = [
            shape(
                Kind::Box {
                    half: Vec3::new(1.0, 0.8, 1.2),
                },
                c,
                tilt,
            ),
            shape(Kind::Sphere { radius: 1.0 }, c, tilt),
            shape(
                Kind::Capsule {
                    half_height: 1.0,
                    radius: 0.8,
                },
                c,
                tilt,
            ),
            shape(
                Kind::Cylinder {
                    half_height: 1.0,
                    radius: 0.9,
                },
                c,
                tilt,
            ),
        ];
        let turn = Quat::from_euler(EulerRot::XYZ, 1.1, 0.4, -0.7);
        let inners = |at: Vec3, size: f32| {
            [
                shape(
                    Kind::Box {
                        half: Vec3::new(0.5, 0.2, 0.3) * size,
                    },
                    at,
                    turn,
                ),
                shape(Kind::Sphere { radius: 0.4 * size }, at, turn),
                shape(
                    Kind::Capsule {
                        half_height: 0.3 * size,
                        radius: 0.2 * size,
                    },
                    at,
                    turn,
                ),
                shape(
                    Kind::Cylinder {
                        half_height: 0.3 * size,
                        radius: 0.3 * size,
                    },
                    at,
                    turn,
                ),
            ]
        };
        for solid in solids {
            for offset in [
                Vec3::ZERO,
                Vec3::new(0.3, -0.2, 0.1),
                Vec3::new(0.0, 0.0, 0.7),
            ] {
                for size in [0.3f32, 0.8, 1.6] {
                    for inner in inners(c + offset, size) {
                        let exact = solid.contains(&inner);
                        // Sampled: every grid point of the inner shape inside the solid,
                        // with a margin either way so grid rounding cannot decide.
                        let points = grid_points(&inner, 24);
                        let clearly_in = points.iter().all(|p| inside(&solid, *p, -0.03));
                        let clearly_out = points.iter().any(|p| !inside(&solid, *p, 0.03));
                        if clearly_in {
                            assert!(exact, "{inner:?} lies in {solid:?}");
                        }
                        if clearly_out {
                            assert!(!exact, "{inner:?} pokes out of {solid:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn round_floors_stay_within_the_tolerance_and_near_the_window() {
        for kind in [
            Kind::Sphere { radius: 3.0 },
            Kind::Capsule {
                half_height: 1.0,
                radius: 2.0,
            },
            Kind::Cylinder {
                half_height: 1.0,
                radius: 4.0,
            },
        ] {
            let s = shape(kind, Vec3::new(0.0, 1.0, 0.0), Quat::from_rotation_x(0.4));
            let mut pieces = Vec::new();
            s.floor_pieces(&Window::everywhere(), &mut pieces);
            for p in &pieces {
                // Corners on the surface, the facet's middle at most the tolerance inside.
                let mid = p.pts.iter().copied().sum::<Vec3>() / p.pts.len() as f32;
                assert!(inside(&s, mid, 1e-5), "{s:?}: facet outside");
                assert!(
                    !inside(&s, mid + p.normal * ROUND_TOLERANCE, -1e-5),
                    "{s:?}: facet more than the tolerance inside"
                );
                for q in &p.pts {
                    assert!(inside(&s, *q, 1e-4) && !inside(&s, *q, -1e-4), "{s:?}: {q}");
                }
            }
            // A small window over the top measures only a few facets.
            let top = s.support_point(Vec3::Y);
            let near = Window {
                min: top - Vec3::splat(0.2),
                max: top + Vec3::splat(0.2),
                lo: top.y - 0.3,
                hi: top.y + 0.3,
            };
            let mut few = Vec::new();
            s.floor_pieces(&near, &mut few);
            assert!(
                !few.is_empty() && few.len() * 20 < pieces.len(),
                "{} of {}",
                few.len(),
                pieces.len()
            );
        }
        assert_eq!(round_segments(0.01), MIN_ROUND_SEGMENTS);
        assert_eq!(round_segments(1e6), MAX_ROUND_SEGMENTS);
        assert_eq!(round_segments(f32::INFINITY), MAX_ROUND_SEGMENTS);
        for r in [0.01f32, 0.3, 1.0, 7.0, 40.0] {
            let n = round_segments(r);
            assert!(
                n.is_multiple_of(4) && (MIN_ROUND_SEGMENTS..=MAX_ROUND_SEGMENTS).contains(&n),
                "{n}"
            );
            assert!((n >> n.trailing_zeros()) <= 7, "{n}");
        }
    }

    fn rect(x0: f32, z0: f32, x1: f32, z1: f32, y: f32) -> Piece {
        Piece::new(vec![
            Vec3::new(x0, y, z0),
            Vec3::new(x0, y, z1),
            Vec3::new(x1, y, z1),
            Vec3::new(x1, y, z0),
        ])
        .unwrap()
    }

    #[test]
    fn tiles_of_any_size_cover_together() {
        let pad = |x: f32, z: f32, half: f32| {
            shape(
                Kind::Box {
                    half: Vec3::new(half, 0.05, half),
                },
                Vec3::new(x, 0.1, z),
                Quat::IDENTITY,
            )
        };
        // A 2 m tile beside two 1 m tiles: the seam has a T-junction, no shared edges.
        let t = [
            rect(0.0, 0.0, 2.0, 2.0, 0.0),
            rect(2.0, 0.0, 3.0, 1.0, 0.0),
            rect(2.0, 1.0, 3.0, 2.0, 0.0),
        ];
        assert!(covers(&t, &pad(2.0, 1.0, 0.4), 0.01));
        assert!(covers(&t, &pad(2.5, 1.0, 0.4), 0.01));
        assert!(!covers(&t[..2], &pad(2.5, 1.0, 0.4), 0.01));
        // Overlapping tiles, and tiles a hair apart.
        let overlap = [rect(0.0, 0.0, 2.1, 2.0, 0.0), rect(1.9, 0.0, 4.0, 2.0, 0.0)];
        assert!(covers(&overlap, &pad(2.0, 1.0, 0.5), 0.01));
        let hair = [
            rect(0.0, 0.0, 2.0, 2.0, 0.0),
            rect(2.0005, 0.0, 4.0, 2.0, 0.0),
        ];
        assert!(covers(&hair, &pad(2.0, 1.0, 0.5), 0.01));
        // A gap a character's foot fits in is a way in.
        let gap = [
            rect(0.0, 0.0, 2.0, 2.0, 0.0),
            rect(2.05, 0.0, 4.0, 2.0, 0.0),
        ];
        assert!(!covers(&gap, &pad(2.0, 1.0, 0.5), 0.01));
        // A hole between four tiles.
        let ring = [
            rect(0.0, 0.0, 3.0, 1.0, 0.0),
            rect(0.0, 2.0, 3.0, 3.0, 0.0),
            rect(0.0, 1.0, 1.0, 2.0, 0.0),
            rect(2.0, 1.0, 3.0, 2.0, 0.0),
        ];
        assert!(!covers(&ring, &pad(1.2, 1.5, 0.5), 0.01));
        assert!(covers(&ring, &pad(1.5, 0.5, 0.4), 0.01));
        // Tiles at different heights meet in plan view (a step).
        let step = [rect(0.0, 0.0, 2.0, 2.0, 0.0), rect(1.5, 0.0, 4.0, 2.0, 0.1)];
        assert!(covers(&step, &pad(2.0, 1.0, 0.5), 0.01));
    }

    /// The summed plan-view area of pieces.
    fn plan_area(pieces: &[(usize, Piece)]) -> f32 {
        pieces
            .iter()
            .map(|(_, p)| {
                let n = p.pts.len();
                (0..n)
                    .map(|i| {
                        let (a, b) = (p.pts[i], p.pts[(i + 1) % n]);
                        a.x * b.z - b.x * a.z
                    })
                    .sum::<f32>()
                    .abs()
                    * 0.5
            })
            .sum()
    }

    #[test]
    fn the_top_of_overlapping_floors_is_what_is_highest() {
        // A rug on a floor: the floor's part under the rug is gone.
        let floor = rect(0.0, 0.0, 4.0, 4.0, 0.0);
        let rug = rect(1.0, 1.0, 2.0, 3.0, 0.02);
        let top = top_parts(vec![(0, floor.clone()), (1, rug.clone())], &[]);
        assert!((plan_area(&top) - 16.0).abs() < 1e-3, "{}", plan_area(&top));
        let floor_parts: Vec<_> = top.iter().filter(|(o, _)| *o == 0).cloned().collect();
        assert!((plan_area(&floor_parts) - 14.0).abs() < 1e-3);
        assert!(
            floor_parts
                .iter()
                .all(|(_, p)| !p.over(Vec3::new(1.5, 0.0, 2.0)))
        );
        // Pieces of one convex collider are not compared; a mesh's are.
        let same = top_parts(vec![(0, floor.clone()), (0, rug.clone())], &[]);
        assert!((plan_area(&same) - 18.0).abs() < 1e-3);
        let mesh = top_parts(vec![(0, floor.clone()), (0, rug)], &[0]);
        assert!((plan_area(&mesh) - 16.0).abs() < 1e-3);
        // A slope through a flat piece: each keeps the half where it is higher.
        let slope = Piece::new(vec![
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::new(0.0, -1.0, 4.0),
            Vec3::new(4.0, 1.0, 4.0),
            Vec3::new(4.0, 1.0, 0.0),
        ])
        .unwrap();
        let top = top_parts(vec![(0, floor.clone()), (1, slope)], &[]);
        // (Where they are within 0.1 mm of each other both stay: a 0.4 mm strip.)
        assert!((plan_area(&top) - 16.0).abs() < 3e-3, "{}", plan_area(&top));
        for (owner, p) in &top {
            let mid = p.pts.iter().copied().sum::<Vec3>() / p.pts.len() as f32;
            assert_eq!(*owner == 1, mid.x > 2.0, "{owner} {mid}");
        }
        // Side by side, nothing is cut.
        let beside = top_parts(
            vec![
                (0, rect(0.0, 0.0, 1.0, 1.0, 0.0)),
                (1, rect(1.0, 0.0, 2.0, 1.0, 0.5)),
            ],
            &[],
        );
        assert_eq!(beside.len(), 2);
    }

    #[test]
    fn root_form_is_maximised() {
        // f(s) = s + √(1 − s²) is largest at s = 1/√2.
        let (s, v) = max_root_form(0.0, 1.0, 1.0, 1.0, 0.0, 1.0, -2.0, 2.0).unwrap();
        assert!(
            (s - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5 && (v - 2f32.sqrt()).abs() < 1e-5
        );
        // Clamped to the interval, and infeasible ones.
        let (s, _) = max_root_form(0.0, 1.0, 1.0, 1.0, 0.0, 1.0, -2.0, 0.2).unwrap();
        assert!((s - 0.2).abs() < 1e-6);
        assert!(max_root_form(0.0, 1.0, 1.0, 1.0, 5.0, 1.0, 0.0, 1.0).is_none());
        assert!(max_root_form(0.0, 1.0, 1.0, -1.0, 0.0, 1.0, 0.0, 1.0).is_none());
        // Constant root: linear in s.
        let (s, _) = max_root_form(0.0, -1.0, 1.0, 1.0, 0.5, 0.0, 0.0, 1.0).unwrap();
        assert_eq!(s, 0.0);
    }
}
