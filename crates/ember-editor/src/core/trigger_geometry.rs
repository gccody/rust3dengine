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
//! heightfield) under the trigger, and the upward facets of a round collider (inscribed, so
//! its surface is never overestimated). What the checks need is how far a trigger sticks out
//! of a floor: the largest height of the trigger's top above the piece's plane over the part
//! of the trigger's footprint the piece lies under ([`piece_reach`]). That is a linear
//! function maximised over the convex intersection of the trigger and the piece's vertical
//! prism, so its maximum is (1) the trigger's support point along the piece's normal, if
//! that lies over the piece, else (2) the maximum over a cross-section by the vertical plane
//! of one of the piece's edges, if that lies within the edge, else (3) the trigger's top over
//! one of the piece's corners. All three are closed-form for every shape (cross-sections of
//! balls, capsules and cylinders reduce to maximising `a + b·s + c·√(R² − (u + v·s)²)`), so
//! no narrow dip of a mesh can be missed between samples: every triangle under the trigger
//! is measured exactly.
//!
//! Whether a floor covers the trigger's whole footprint is decided by the floor's outline:
//! the edges of its pieces that no other piece continues on the other side (in plan view,
//! so a step's upper and lower edges join) must not cross the footprint ([`covers`]).

use std::collections::HashMap;

use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::core::{Collider, ColliderShape, World};

/// Geometric tolerance (m).
const EPS: f32 = 1e-5;

/// Pieces flatter than this (the `y` of their unit normal) are walls, not floors.
pub(crate) const UP_MIN: f32 = 0.05;

/// Segments around the axis of the inscribed facets of a round floor.
const ROUND_SEGMENTS: usize = 32;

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

    /// The upward facets of the shape as floor pieces (a box exactly; round shapes
    /// inscribed with [`ROUND_SEGMENTS`] segments around, so never above the true surface).
    pub(crate) fn floor_pieces(&self, out: &mut Vec<Piece>) {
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
                    let pts: Vec<Vec3> = f.iter().map(|&i| c[i]).collect();
                    if let Some(p) = Piece::new(pts) {
                        out.push(p);
                    }
                }
            }
            Kind::Sphere { radius } => self.round_pieces(0.0, radius, true, out),
            Kind::Capsule {
                half_height,
                radius,
            } => self.round_pieces(half_height, radius, true, out),
            Kind::Cylinder {
                half_height,
                radius,
            } => self.round_pieces(half_height, radius, false, out),
        }
    }

    /// Inscribed facets of a capsule (`caps`; a ball when `half_height` is 0) or cylinder.
    fn round_pieces(&self, half_height: f32, radius: f32, caps: bool, out: &mut Vec<Piece>) {
        let n = ROUND_SEGMENTS;
        let [x, y, z] = self.axes;
        // Rings from the bottom pole to the top pole: (axial position, ring radius).
        let mut rings: Vec<(f32, f32)> = Vec::new();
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
                rings.push((hh + radius * phi.sin(), radius * phi.cos()));
                if i == lat / 2 && half_height > 0.0 {
                    rings.push((half_height, radius));
                }
            }
        } else {
            rings = vec![
                (-half_height, 0.0),
                (-half_height, radius),
                (half_height, radius),
                (half_height, 0.0),
            ];
        }
        let point = |(h, r): (f32, f32), k: usize| {
            let theta = std::f32::consts::TAU * k as f32 / n as f32;
            self.center + y * h + (x * theta.cos() + z * theta.sin()) * r
        };
        for w in rings.windows(2) {
            for k in 0..n {
                let k1 = (k + 1) % n;
                // Outward counter-clockwise: lower ring, then upper ring.
                let quad = [
                    point(w[0], k),
                    point(w[0], k1),
                    point(w[1], k1),
                    point(w[1], k),
                ];
                for tri in [[quad[0], quad[2], quad[1]], [quad[0], quad[3], quad[2]]] {
                    if let Some(p) = Piece::new(tri.to_vec()) {
                        out.push(p);
                    }
                }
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

/// Whether the pieces of one floor cover the plan view of `shape` shrunk by `slack`: the
/// shape's centre lies over a piece, and no outline edge of the pieces (an edge with
/// pieces on one side only, in plan view) crosses the shrunk plan view.
pub(crate) fn covers(pieces: &[Piece], shape: &Shape, slack: f32) -> bool {
    if !pieces.iter().any(|p| p.over(shape.center)) {
        return false;
    }
    // Plan-view edge → (pieces on its left, pieces on its right), keyed by its sorted ends.
    let mut sides: HashMap<((i64, i64), (i64, i64)), (u32, u32, Vec3, Vec3)> = HashMap::new();
    for piece in pieces {
        let count = piece.pts.len();
        for i in 0..count {
            let (a, b) = (piece.pts[i], piece.pts[(i + 1) % count]);
            let (ka, kb) = (key(a), key(b));
            if ka == kb {
                continue;
            }
            // A piece is to the right of its own edges in plan view (see `Piece::over`);
            // seen along the sorted direction it is on the right when the edge runs forward.
            let forward = ka < kb;
            let entry = sides
                .entry(if forward { (ka, kb) } else { (kb, ka) })
                .or_insert((0, 0, a, b));
            if forward {
                entry.1 += 1;
            } else {
                entry.0 += 1;
            }
        }
    }
    let inner = shape.shrunk(slack);
    !sides
        .values()
        .any(|&(left, right, a, b)| (left == 0 || right == 0) && inner.crossed_by(a, b))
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
    fn brute_top(s: &Shape, x: f32, z: f32) -> Option<f32> {
        let inside = |p: Vec3| {
            let q = p - s.center;
            let l = Vec3::new(s.axes[0].dot(q), s.axes[1].dot(q), s.axes[2].dot(q));
            match s.kind {
                Kind::Box { half } => (l.abs() - half).max_element() <= 1e-4,
                Kind::Sphere { radius } => l.length() <= radius + 1e-4,
                Kind::Capsule {
                    half_height,
                    radius,
                } => {
                    let y = l.y.clamp(-half_height, half_height);
                    (l - Vec3::new(0.0, y, 0.0)).length() <= radius + 1e-4
                }
                Kind::Cylinder {
                    half_height,
                    radius,
                } => {
                    l.y.abs() <= half_height + 1e-4 && Vec2::new(l.x, l.z).length() <= radius + 1e-4
                }
            }
        };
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
        ball.floor_pieces(&mut pieces);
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
        drum.floor_pieces(&mut pieces);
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
        slab.floor_pieces(&mut pieces);
        assert_eq!(
            pieces.len(),
            2,
            "the top and the raised side of a tilted slab"
        );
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
