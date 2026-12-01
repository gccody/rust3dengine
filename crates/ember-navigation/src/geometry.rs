//! Bake input: triangle soup with per-triangle areas, area volumes and dynamic obstacles.
//!
//! The crate never sees entities or assets: the runtime flattens static colliders and
//! meshes into one world-space [`InputGeometry`]. Triangles are counter-clockwise when seen
//! from their front side (a floor's normal points up), the same convention as glTF.

use glam::{Quat, Vec3};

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

/// A box that changes the area of the walkable surface inside it (roads, mud, no-go
/// zones). Volumes with [`AREA_NONE`] cut holes that are eroded by the agent radius like
/// walls; other areas are painted after erosion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AreaVolume {
    /// Centre of the box (world space).
    pub center: Vec3,
    /// Orientation of the box.
    pub rotation: Quat,
    /// Half size along the box's local axes.
    pub half_extents: Vec3,
    /// Area id painted inside.
    pub area: u8,
}

impl AreaVolume {
    /// Is `p` inside the box?
    pub fn contains(&self, p: Vec3) -> bool {
        let local = self.rotation.inverse() * (p - self.center);
        local.abs().cmple(self.half_extents).all()
    }

    /// World-space bounds of the box.
    pub fn aabb(&self) -> Aabb {
        oriented_box_aabb(self.center, self.rotation, self.half_extents)
    }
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
            if !(v.center.is_finite() && v.rotation.is_finite() && v.half_extents.is_finite())
                || v.area as usize >= MAX_AREAS
            {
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
            h.vec3(v.half_extents);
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
