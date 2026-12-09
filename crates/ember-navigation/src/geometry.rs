//! Bake input: triangle soup with per-triangle areas, area volumes and dynamic obstacles.
//!
//! The crate never sees entities or assets: the runtime flattens static colliders and
//! meshes into one world-space [`InputGeometry`]. Triangles are counter-clockwise when seen
//! from their front side (a floor's normal points up), the same convention as glTF.

use glam::{Quat, Vec2, Vec3};

use crate::config::{AREA_NONE, MAX_AREAS};
use crate::error::BakeError;

/// An axis-aligned bounding box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    /// Minimum corner.
    pub min: Vec3,
    /// Maximum corner.
    pub max: Vec3,
}

impl Aabb {
    /// The empty box (inverted, grows with [`Aabb::grow`]).
    pub const EMPTY: Aabb = Aabb {
        min: Vec3::splat(f32::INFINITY),
        max: Vec3::splat(f32::NEG_INFINITY),
    };

    /// Grows the box to contain `p`.
    pub fn grow(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    /// The union of two boxes.
    pub fn union(self, o: Aabb) -> Aabb {
        Aabb {
            min: self.min.min(o.min),
            max: self.max.max(o.max),
        }
    }

    /// Does the box contain anything?
    pub fn is_empty(&self) -> bool {
        self.min.x > self.max.x || self.min.y > self.max.y || self.min.z > self.max.z
    }

    /// Do the two boxes overlap (touching counts)?
    pub fn overlaps(&self, o: &Aabb) -> bool {
        self.min.x <= o.max.x
            && self.max.x >= o.min.x
            && self.min.y <= o.max.y
            && self.max.y >= o.min.y
            && self.min.z <= o.max.z
            && self.max.z >= o.min.z
    }

    /// The box grown by `d` on every side.
    pub fn expanded(&self, d: Vec3) -> Aabb {
        Aabb {
            min: self.min - d,
            max: self.max + d,
        }
    }
}

/// Most corners of an [`AreaShape::Prism`] outline.
pub const MAX_PRISM_POINTS: usize = 256;

/// The shape of an [`AreaVolume`], in the volume's local space (centred on
/// [`AreaVolume::center`], turned by [`AreaVolume::rotation`]; local Y is the volume's up).
#[derive(Clone, Debug, PartialEq)]
pub enum AreaShape {
    /// A box.
    Box {
        /// Half size along the local axes.
        half_extents: Vec3,
    },
    /// A cylinder around the local Y axis.
    Cylinder {
        /// Radius.
        radius: f32,
        /// Half height.
        half_height: f32,
    },
    /// A polygon in the local XZ plane extruded along local Y (a road outline, a lake, an
    /// L-shaped yard). Convex or not: inside is decided by the even-odd rule, so the
    /// outline should not cross itself. At least 3 and at most [`MAX_PRISM_POINTS`] corners,
    /// in either winding.
    Prism {
        /// Outline corners `(x, z)`.
        points: Vec<Vec2>,
        /// Half height.
        half_height: f32,
    },
}

/// A volume that changes the area of the walkable surface inside it (roads, mud, no-go
/// zones): a box, a cylinder or an extruded polygon ([`AreaShape`]). Volumes with
/// [`AREA_NONE`] cut holes that are eroded by the agent radius like walls; other areas are
/// painted after erosion.
#[derive(Clone, Debug, PartialEq)]
pub struct AreaVolume {
    /// Centre of the volume (world space).
    pub center: Vec3,
    /// Orientation of the volume.
    pub rotation: Quat,
    /// Shape in local space.
    pub shape: AreaShape,
    /// Area id painted inside.
    pub area: u8,
}

impl AreaVolume {
    /// An oriented box volume (`half_extents` along its local axes).
    pub fn new_box(center: Vec3, rotation: Quat, half_extents: Vec3, area: u8) -> Self {
        Self {
            center,
            rotation,
            shape: AreaShape::Box { half_extents },
            area,
        }
    }

    /// Is `p` inside the volume?
    pub fn contains(&self, p: Vec3) -> bool {
        let local = self.rotation.inverse() * (p - self.center);
        match &self.shape {
            AreaShape::Box { half_extents } => local.abs().cmple(*half_extents).all(),
            AreaShape::Cylinder {
                radius,
                half_height,
            } => {
                local.y.abs() <= *half_height
                    && local.x * local.x + local.z * local.z <= radius * radius
            }
            AreaShape::Prism {
                points,
                half_height,
            } => {
                local.y.abs() <= *half_height && inside_polygon(points, Vec2::new(local.x, local.z))
            }
        }
    }

    /// World-space bounds of the volume.
    pub fn aabb(&self) -> Aabb {
        match &self.shape {
            AreaShape::Box { half_extents } => {
                oriented_box_aabb(self.center, self.rotation, *half_extents)
            }
            AreaShape::Cylinder {
                radius,
                half_height,
            } => {
                // A disc of radius r around axis u reaches r·sqrt(1 - u_i²) along axis i.
                let up = self.rotation * Vec3::Y;
                let disc = (Vec3::ONE - up * up).max(Vec3::ZERO).map(f32::sqrt) * *radius;
                let e = up.abs() * *half_height + disc;
                Aabb {
                    min: self.center - e,
                    max: self.center + e,
                }
            }
            AreaShape::Prism {
                points,
                half_height,
            } => {
                let mut b = Aabb::EMPTY;
                for q in points {
                    for y in [-*half_height, *half_height] {
                        b.grow(self.center + self.rotation * Vec3::new(q.x, y, q.y));
                    }
                }
                b
            }
        }
    }

    /// Checks that every number is finite, sizes are non-negative, a prism has 3 to
    /// [`MAX_PRISM_POINTS`] corners enclosing some area, and the area id is in range.
    pub fn is_valid(&self) -> bool {
        let shape_ok = match &self.shape {
            AreaShape::Box { half_extents } => {
                half_extents.is_finite() && half_extents.cmpge(Vec3::ZERO).all()
            }
            AreaShape::Cylinder {
                radius,
                half_height,
            } => {
                radius.is_finite()
                    && half_height.is_finite()
                    && *radius >= 0.0
                    && *half_height >= 0.0
            }
            AreaShape::Prism {
                points,
                half_height,
            } => {
                (3..=MAX_PRISM_POINTS).contains(&points.len())
                    && points.iter().all(|q| q.is_finite())
                    && half_height.is_finite()
                    && *half_height >= 0.0
                    && polygon_area(points).abs() > 1e-8
            }
        };
        shape_ok
            && self.center.is_finite()
            && self.rotation.is_finite()
            && (self.area as usize) < MAX_AREAS
    }
}

/// Twice the signed area of a polygon (positive when counter-clockwise in x/y).
fn polygon_area(points: &[Vec2]) -> f32 {
    let n = points.len();
    (0..n)
        .map(|i| points[i].perp_dot(points[(i + 1) % n]))
        .sum()
}

/// Is `p` inside the polygon (even-odd rule; points on an edge may go either way)?
fn inside_polygon(points: &[Vec2], p: Vec2) -> bool {
    let n = points.len();
    let mut inside = false;
    let mut j = n.wrapping_sub(1);
    for i in 0..n {
        let (a, b) = (points[i], points[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn oriented_box_aabb(center: Vec3, rotation: Quat, half: Vec3) -> Aabb {
    let m = glam::Mat3::from_quat(rotation);
    let e = m.x_axis.abs() * half.x + m.y_axis.abs() * half.y + m.z_axis.abs() * half.z;
    Aabb {
        min: center - e,
        max: center + e,
    }
}

/// Shape of a dynamic obstacle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ObstacleShape {
    /// An oriented box.
    Box {
        /// Half size along the obstacle's local axes.
        half_extents: Vec3,
    },
    /// An upright (Y-aligned) cylinder.
    Cylinder {
        /// Radius.
        radius: f32,
        /// Half height.
        half_height: f32,
    },
}

/// A dynamic obstacle that carves the navmesh (tiles under it are rebaked) or that agents
/// steer around.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Obstacle {
    /// Centre of the shape (world space).
    pub center: Vec3,
    /// Orientation (boxes only; cylinders stay upright).
    pub rotation: Quat,
    /// Shape.
    pub shape: ObstacleShape,
}

impl Obstacle {
    /// World-space bounds.
    pub fn aabb(&self) -> Aabb {
        match self.shape {
            ObstacleShape::Box { half_extents } => {
                oriented_box_aabb(self.center, self.rotation, half_extents)
            }
            ObstacleShape::Cylinder {
                radius,
                half_height,
            } => Aabb {
                min: self.center - Vec3::new(radius, half_height, radius),
                max: self.center + Vec3::new(radius, half_height, radius),
            },
        }
    }

    /// Does the obstacle cover the floor point `p` (the floor may be up to `climb` below the
    /// obstacle's bottom: an agent cannot step under it)?
    pub fn covers(&self, p: Vec3, climb: f32) -> bool {
        match self.shape {
            ObstacleShape::Box { half_extents } => {
                let local = self.rotation.inverse() * (p - self.center);
                local.x.abs() <= half_extents.x
                    && local.z.abs() <= half_extents.z
                    && local.y <= half_extents.y
                    && local.y >= -half_extents.y - climb
            }
            ObstacleShape::Cylinder {
                radius,
                half_height,
            } => {
                let d = p - self.center;
                d.x * d.x + d.z * d.z <= radius * radius
                    && d.y <= half_height
                    && d.y >= -half_height - climb
            }
        }
    }

    /// Radius of the obstacle's footprint seen from above (for steering).
    pub fn footprint_radius(&self) -> f32 {
        match self.shape {
            ObstacleShape::Box { half_extents } => {
                let m = glam::Mat3::from_quat(self.rotation);
                let ex = m.x_axis * half_extents.x;
                let ez = m.z_axis * half_extents.z;
                let ey = m.y_axis * half_extents.y;
                // The largest horizontal reach of any corner.
                let mut r: f32 = 0.0;
                for sx in [-1.0, 1.0] {
                    for sy in [-1.0, 1.0] {
                        for sz in [-1.0, 1.0] {
                            let c = ex * sx + ey * sy + ez * sz;
                            r = r.max((c.x * c.x + c.z * c.z).sqrt());
                        }
                    }
                }
                r
            }
            ObstacleShape::Cylinder { radius, .. } => radius,
        }
    }

    /// Checks that every number is finite and sizes are non-negative.
    pub fn is_valid(&self) -> bool {
        let shape_ok = match self.shape {
            ObstacleShape::Box { half_extents } => {
                half_extents.is_finite() && half_extents.cmpge(Vec3::ZERO).all()
            }
            ObstacleShape::Cylinder {
                radius,
                half_height,
            } => {
                radius.is_finite() && half_height.is_finite() && radius >= 0.0 && half_height >= 0.0
            }
        };
        shape_ok && self.center.is_finite() && self.rotation.is_finite()
    }
}

/// World-space triangle soup to bake, with an area per triangle and area volumes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InputGeometry {
    /// Vertex positions.
    pub vertices: Vec<Vec3>,
    /// Counter-clockwise triangles (indices into `vertices`).
    pub triangles: Vec<[u32; 3]>,
    /// Area of each triangle (empty means [`AREA_DEFAULT`](crate::AREA_DEFAULT) for all).
    /// Triangles with [`AREA_NONE`] are solid but never walkable.
    pub areas: Vec<u8>,
    /// Area volumes painted onto the surface.
    pub volumes: Vec<AreaVolume>,
    /// Triangle ranges forming closed convex solids (boxes, cylinders, convex hulls). The
    /// voxel columns they cover are filled from their bottom to their top, so no walkable
    /// surface appears *inside* them (surface-only rasterisation would leave a hollow box
    /// with a walkable floor under its lid). Sorted and non-overlapping.
    pub solids: Vec<std::ops::Range<u32>>,
}

impl InputGeometry {
    /// An empty geometry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends triangles (with one area for all of them), offsetting their indices.
    pub fn add_mesh(&mut self, vertices: &[Vec3], triangles: &[[u32; 3]], area: u8) {
        let base = self.vertices.len() as u32;
        if self.areas.len() < self.triangles.len() {
            self.areas.resize(self.triangles.len(), crate::AREA_DEFAULT);
        }
        self.vertices.extend_from_slice(vertices);
        for t in triangles {
            self.triangles.push([t[0] + base, t[1] + base, t[2] + base]);
            self.areas.push(area);
        }
    }

    /// Appends a closed convex solid (see [`InputGeometry::solids`]).
    pub fn add_solid(&mut self, vertices: &[Vec3], triangles: &[[u32; 3]], area: u8) {
        let start = self.triangles.len() as u32;
        self.add_mesh(vertices, triangles, area);
        let end = self.triangles.len() as u32;
        if end > start {
            self.solids.push(start..end);
        }
    }

    /// Appends a solid axis-aligned box (useful for tests and blockouts).
    pub fn add_box(&mut self, min: Vec3, max: Vec3, area: u8) {
        let v = [
            Vec3::new(min.x, min.y, min.z),
            Vec3::new(max.x, min.y, min.z),
            Vec3::new(max.x, min.y, max.z),
            Vec3::new(min.x, min.y, max.z),
            Vec3::new(min.x, max.y, min.z),
            Vec3::new(max.x, max.y, min.z),
            Vec3::new(max.x, max.y, max.z),
            Vec3::new(min.x, max.y, max.z),
        ];
        let t = [
            [0, 1, 2],
            [0, 2, 3], // bottom (faces down)
            [4, 6, 5],
            [4, 7, 6], // top (faces up)
            [0, 4, 5],
            [0, 5, 1],
            [1, 5, 6],
            [1, 6, 2],
            [2, 6, 7],
            [2, 7, 3],
            [3, 7, 4],
            [3, 4, 0],
        ];
        self.add_solid(&v, &t, area);
    }

    /// Appends a quad `a b c d` (triangles `a b c` and `a c d`). It faces up (is walkable)
    /// when `(b - a) × (c - a)` points up, e.g. `(0,0,0) (0,0,1) (1,0,1) (1,0,0)`.
    pub fn add_quad(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3, area: u8) {
        self.add_mesh(&[a, b, c, d], &[[0, 1, 2], [0, 2, 3]], area);
    }

    /// The area of triangle `i`.
    pub fn area_of(&self, i: usize) -> u8 {
        self.areas.get(i).copied().unwrap_or(crate::AREA_DEFAULT)
    }

    /// Bounds of all vertices referenced by triangles.
    pub fn bounds(&self) -> Aabb {
        let mut b = Aabb::EMPTY;
        for t in &self.triangles {
            for &i in t {
                if let Some(v) = self.vertices.get(i as usize) {
                    b.grow(*v);
                }
            }
        }
        b
    }

    /// Checks indices, finiteness and areas.
    pub fn validate(&self, max_triangles: u32) -> Result<(), BakeError> {
        if self.triangles.len() > max_triangles as usize {
            return Err(BakeError::TooManyTriangles {
                count: self.triangles.len(),
                limit: max_triangles,
            });
        }
        if !self.areas.is_empty() && self.areas.len() != self.triangles.len() {
            return Err(BakeError::InvalidGeometry(format!(
                "{} areas for {} triangles",
                self.areas.len(),
                self.triangles.len()
            )));
        }
        if let Some(a) = self.areas.iter().find(|&&a| a as usize >= MAX_AREAS) {
            return Err(BakeError::InvalidGeometry(format!(
                "area {a} is out of range (0..{MAX_AREAS})"
            )));
        }
        let n = self.vertices.len();
        for (i, t) in self.triangles.iter().enumerate() {
            if t.iter().any(|&v| v as usize >= n) {
                return Err(BakeError::InvalidGeometry(format!(
                    "triangle {i} references a vertex out of range"
                )));
            }
        }
        if let Some(i) = self.vertices.iter().position(|v| !v.is_finite()) {
            return Err(BakeError::InvalidGeometry(format!(
                "vertex {i} is not finite"
            )));
        }
        let mut prev_end = 0u32;
        for (i, r) in self.solids.iter().enumerate() {
            if r.start < prev_end || r.start > r.end || r.end as usize > self.triangles.len() {
                return Err(BakeError::InvalidGeometry(format!(
                    "solid {i} has an invalid or overlapping triangle range"
                )));
            }
            prev_end = r.end;
        }
        for (i, v) in self.volumes.iter().enumerate() {
            if !v.is_valid() {
                return Err(BakeError::InvalidGeometry(format!(
                    "area volume {i} is invalid"
                )));
            }
        }
        Ok(())
    }

    /// A 64-bit fingerprint of the geometry (bit patterns of every value), used to tell
    /// whether a baked navmesh is out of date.
    pub fn fingerprint(&self) -> u64 {
        let mut h = Fnv::new();
        h.u64(self.vertices.len() as u64);
        for v in &self.vertices {
            h.vec3(*v);
        }
        h.u64(self.triangles.len() as u64);
        for (i, t) in self.triangles.iter().enumerate() {
            h.u32(t[0]);
            h.u32(t[1]);
            h.u32(t[2]);
            h.u32(u32::from(self.area_of(i)));
        }
        h.u64(self.solids.len() as u64);
        for r in &self.solids {
            h.u32(r.start);
            h.u32(r.end);
        }
        h.u64(self.volumes.len() as u64);
        for v in &self.volumes {
            h.vec3(v.center);
            h.u32(v.rotation.x.to_bits());
            h.u32(v.rotation.y.to_bits());
            h.u32(v.rotation.z.to_bits());
            h.u32(v.rotation.w.to_bits());
            // Boxes hash as before shapes existed, so their bakes stay up to date.
            match &v.shape {
                AreaShape::Box { half_extents } => h.vec3(*half_extents),
                AreaShape::Cylinder {
                    radius,
                    half_height,
                } => {
                    h.u32(0xA5EA_0001);
                    h.u32(radius.to_bits());
                    h.u32(half_height.to_bits());
                }
                AreaShape::Prism {
                    points,
                    half_height,
                } => {
                    h.u32(0xA5EA_0002);
                    h.u64(points.len() as u64);
                    for q in points {
                        h.u32(q.x.to_bits());
                        h.u32(q.y.to_bits());
                    }
                    h.u32(half_height.to_bits());
                }
            }
            h.u32(u32::from(v.area));
        }
        h.finish()
    }

    /// Is any triangle marked walkable-capable (area other than [`AREA_NONE`])?
    pub fn has_walkable_area(&self) -> bool {
        self.areas.is_empty() || self.areas.iter().any(|&a| a != AREA_NONE)
    }
}

/// FNV-1a 64-bit hasher (stable across platforms and releases, unlike `std`'s hasher).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= u64::from(x);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    pub(crate) fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }

    pub(crate) fn vec3(&mut self, v: Vec3) {
        self.u32(v.x.to_bits());
        self.u32(v.y.to_bits());
        self.u32(v.z.to_bits());
    }

    pub(crate) fn finish(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_catches_bad_input() {
        let mut g = InputGeometry::new();
        g.add_box(Vec3::ZERO, Vec3::ONE, 1);
        assert!(g.validate(100).is_ok());
        assert!(matches!(
            g.validate(3),
            Err(BakeError::TooManyTriangles { .. })
        ));
        let mut bad = g.clone();
        bad.triangles.push([0, 1, 99]);
        bad.areas.push(1);
        assert!(bad.validate(100).is_err());
        let mut nan = g.clone();
        nan.vertices[0].x = f32::NAN;
        assert!(nan.validate(100).is_err());
        let mut area = g.clone();
        area.areas[0] = 200;
        assert!(area.validate(100).is_err());
    }

    #[test]
    fn fingerprint_changes_with_content() {
        let mut a = InputGeometry::new();
        a.add_box(Vec3::ZERO, Vec3::ONE, 1);
        let mut b = a.clone();
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.vertices[3].y += 0.001;
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn area_shapes_contain_bound_and_validate() {
        let turn = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let cyl = AreaVolume {
            center: Vec3::new(10.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            shape: AreaShape::Cylinder {
                radius: 2.0,
                half_height: 1.0,
            },
            area: 3,
        };
        assert!(cyl.contains(Vec3::new(11.4, 0.5, 1.4)));
        assert!(
            !cyl.contains(Vec3::new(11.5, 0.5, 1.5)),
            "outside the circle"
        );
        assert!(!cyl.contains(Vec3::new(10.0, 1.5, 0.0)), "above");
        let b = cyl.aabb();
        assert!(
            (b.min - Vec3::new(8.0, -1.0, -2.0)).length() < 1e-5,
            "{b:?}"
        );
        assert!((b.max - Vec3::new(12.0, 1.0, 2.0)).length() < 1e-5, "{b:?}");
        // Lying on its side (axis along X): the bounds follow.
        let lying = AreaVolume {
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            ..cyl.clone()
        };
        let b = lying.aabb();
        assert!((b.max - Vec3::new(11.0, 2.0, 2.0)).length() < 2e-3, "{b:?}");

        // An L-shaped (concave) prism, turned a quarter around Y.
        let l = AreaVolume {
            center: Vec3::ZERO,
            rotation: turn,
            shape: AreaShape::Prism {
                points: vec![
                    Vec2::new(0.0, 0.0),
                    Vec2::new(4.0, 0.0),
                    Vec2::new(4.0, 1.0),
                    Vec2::new(1.0, 1.0),
                    Vec2::new(1.0, 4.0),
                    Vec2::new(0.0, 4.0),
                ],
                half_height: 0.5,
            },
            area: 2,
        };
        // Local (x, z) = (3, 0.5) is in the long arm; the quarter turn maps local x to -z.
        let world = |x: f32, z: f32| turn * Vec3::new(x, 0.0, z);
        assert!(l.contains(world(3.0, 0.5)));
        assert!(l.contains(world(0.5, 3.0)));
        assert!(!l.contains(world(3.0, 3.0)), "the notch of the L");
        assert!(!l.contains(world(3.0, 0.5) + Vec3::Y));
        let b = l.aabb();
        assert!(
            b.min.x > -0.01 && b.max.x < 4.01 && b.min.z > -4.01 && b.max.z < 0.01,
            "{b:?}"
        );
        assert!(l.is_valid() && cyl.is_valid());

        let bad = |shape: AreaShape| {
            !AreaVolume {
                shape,
                ..cyl.clone()
            }
            .is_valid()
        };
        assert!(bad(AreaShape::Prism {
            points: vec![Vec2::ZERO, Vec2::X],
            half_height: 1.0
        }));
        assert!(
            bad(AreaShape::Prism {
                points: vec![Vec2::ZERO, Vec2::X, Vec2::X * 2.0],
                half_height: 1.0
            }),
            "no area"
        );
        assert!(bad(AreaShape::Prism {
            points: vec![Vec2::ZERO, Vec2::X, Vec2::new(f32::NAN, 1.0)],
            half_height: 1.0
        }));
        assert!(bad(AreaShape::Prism {
            points: vec![Vec2::ZERO; MAX_PRISM_POINTS + 1],
            half_height: 1.0
        }));
        assert!(bad(AreaShape::Cylinder {
            radius: -1.0,
            half_height: 1.0
        }));
        assert!(
            !AreaVolume {
                area: 200,
                ..cyl.clone()
            }
            .is_valid()
        );
        let mut g = InputGeometry::new();
        g.add_box(Vec3::ZERO, Vec3::ONE, 1);
        g.volumes.push(AreaVolume {
            shape: AreaShape::Cylinder {
                radius: f32::INFINITY,
                half_height: 1.0,
            },
            ..cyl
        });
        assert!(g.validate(100).is_err());
    }

    #[test]
    fn box_volumes_keep_their_fingerprint_and_shapes_change_it() {
        let mut g = InputGeometry::new();
        g.add_box(Vec3::ZERO, Vec3::ONE, 1);
        let half = Vec3::new(1.0, 2.0, 3.0);
        g.volumes
            .push(AreaVolume::new_box(Vec3::X, Quat::IDENTITY, half, 2));
        // The hash of a box volume before shapes existed.
        let mut h = Fnv::new();
        h.u64(g.vertices.len() as u64);
        for v in &g.vertices {
            h.vec3(*v);
        }
        h.u64(g.triangles.len() as u64);
        for (i, t) in g.triangles.iter().enumerate() {
            h.u32(t[0]);
            h.u32(t[1]);
            h.u32(t[2]);
            h.u32(u32::from(g.area_of(i)));
        }
        h.u64(g.solids.len() as u64);
        for r in &g.solids {
            h.u32(r.start);
            h.u32(r.end);
        }
        h.u64(1);
        h.vec3(Vec3::X);
        for c in [0.0f32, 0.0, 0.0, 1.0] {
            h.u32(c.to_bits());
        }
        h.vec3(half);
        h.u32(2);
        assert_eq!(g.fingerprint(), h.finish());
        let boxed = g.fingerprint();
        g.volumes[0].shape = AreaShape::Cylinder {
            radius: 1.0,
            half_height: 2.0,
        };
        let cylinder = g.fingerprint();
        g.volumes[0].shape = AreaShape::Prism {
            points: vec![Vec2::ZERO, Vec2::X, Vec2::Y],
            half_height: 2.0,
        };
        assert!(boxed != cylinder && cylinder != g.fingerprint());
    }

    #[test]
    fn obstacle_cover_and_footprint() {
        let o = Obstacle {
            center: Vec3::new(0.0, 1.0, 0.0),
            rotation: Quat::IDENTITY,
            shape: ObstacleShape::Box {
                half_extents: Vec3::new(1.0, 1.0, 0.5),
            },
        };
        assert!(o.covers(Vec3::new(0.5, 0.0, 0.2), 0.3));
        assert!(!o.covers(Vec3::new(0.5, 0.0, 0.7), 0.3));
        assert!(!o.covers(Vec3::new(0.0, 2.5, 0.0), 0.3));
        assert!((o.footprint_radius() - 1.25f32.sqrt()).abs() < 1e-5);
        let c = Obstacle {
            center: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            shape: ObstacleShape::Cylinder {
                radius: 0.5,
                half_height: 1.0,
            },
        };
        assert!(c.covers(Vec3::new(0.3, -1.1, 0.3), 0.2));
        assert!(!c.covers(Vec3::new(0.4, 0.0, 0.4), 0.2));
    }
}
