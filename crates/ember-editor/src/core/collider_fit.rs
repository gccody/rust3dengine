//! Colliders that fit the object they are added to.
//!
//! A collider added to a model used to be the default 1 m box whatever the
//! model's size: a 0.5 m gem got a box twice its height, and the box sat on
//! the entity's origin even when the model hangs below or beside it. Unity,
//! Godot and Unreal all size a new collision shape to the mesh; so does
//! Ember. The fit measures every visible mesh of the entity and its
//! descendants (a model's meshes live on child entities) in the entity's own
//! frame, so the shape and its offset are in the collider's local units and
//! follow the entity's scale like any collider.

use super::{EditorCore, EditorError, EditorResult};
use ember_runtime::core::{Collider, ColliderShape, EntityId, MeshRenderer, MeshSource, Primitive};
use glam::Vec3;

/// The smallest half extent or radius a fitted shape gets (a flat plane
/// still gets a thin, solid box).
const MIN_HALF: f32 = 0.01;

/// Which kind of shape to fit (the shapes of [`ColliderShape`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitShape {
    /// An axis-aligned box around the meshes.
    Box,
    /// A sphere as wide as the widest side.
    Sphere,
    /// A Y-aligned capsule as tall as the meshes.
    Capsule,
    /// A Y-aligned cylinder as tall as the meshes.
    Cylinder,
}

impl FitShape {
    /// Parses `box`, `sphere`, `capsule` or `cylinder`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "box" => Some(Self::Box),
            "sphere" => Some(Self::Sphere),
            "capsule" => Some(Self::Capsule),
            "cylinder" => Some(Self::Cylinder),
            _ => None,
        }
    }

    /// The kind of an existing shape (to refit a collider keeping its kind).
    pub fn of(shape: &ColliderShape) -> Self {
        match shape {
            ColliderShape::Box { .. } => Self::Box,
            ColliderShape::Sphere { .. } => Self::Sphere,
            ColliderShape::Capsule { .. } => Self::Capsule,
            ColliderShape::Cylinder { .. } => Self::Cylinder,
        }
    }

    /// The shape that matches a primitive mesh (a ball gets a sphere, a
    /// capsule a capsule, a cylinder or cone a cylinder, the rest a box).
    pub fn for_primitive(p: Primitive) -> Self {
        match p {
            Primitive::Sphere => Self::Sphere,
            Primitive::Capsule => Self::Capsule,
            Primitive::Cylinder | Primitive::Cone => Self::Cylinder,
            Primitive::Cube | Primitive::Wedge | Primitive::Plane => Self::Box,
        }
    }
}

/// The `kind` of shape that encloses the local box `lo..hi`, and the offset
/// of its centre from the entity origin. Round shapes take the widest side
/// as their radius (a sphere mesh's box gives that sphere back exactly).
pub fn fit_shape(kind: FitShape, lo: Vec3, hi: Vec3) -> (ColliderShape, Vec3) {
    let half = ((hi - lo) * 0.5).abs().max(Vec3::splat(MIN_HALF));
    let centre = (lo + hi) * 0.5;
    let round = half.x.max(half.z);
    let shape = match kind {
        FitShape::Box => ColliderShape::Box { half_extents: half },
        FitShape::Sphere => ColliderShape::Sphere {
            radius: half.max_element(),
        },
        FitShape::Capsule => ColliderShape::Capsule {
            half_height: (half.y - round).max(0.0),
            radius: round,
        },
        FitShape::Cylinder => ColliderShape::Cylinder {
            half_height: half.y,
            radius: round,
        },
    };
    (shape, centre)
}

impl EditorCore {
    /// The box around the visible meshes of `id` and its descendants in
    /// `id`'s own frame (before its transform), or `None` when they draw
    /// nothing.
    pub fn local_mesh_bounds(&mut self, id: EntityId) -> Option<(Vec3, Vec3)> {
        if !self.active_world().contains(id) {
            return None;
        }
        let points = self.subtree_vertices(&[id]);
        let to_local = self
            .active_world()
            .compute_global_transform(id)
            .matrix()
            .inverse();
        if !to_local.is_finite() {
            return None;
        }
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for p in points {
            let l = to_local.transform_point3(p);
            if l.is_finite() {
                lo = lo.min(l);
                hi = hi.max(l);
            }
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// The collider shape (and offset) that fits `id`'s meshes, of `kind`
    /// or, without one, the kind that suits the entity (its primitive's
    /// shape, else a box). `None` when the entity draws nothing.
    pub fn fitted_collider_shape(
        &mut self,
        id: EntityId,
        kind: Option<FitShape>,
    ) -> Option<(ColliderShape, Vec3)> {
        let (lo, hi) = self.local_mesh_bounds(id)?;
        let kind = kind.unwrap_or_else(|| {
            match self
                .active_world()
                .get::<MeshRenderer>(id)
                .map(|m| m.mesh.clone())
            {
                Some(MeshSource::Primitive(p)) => FitShape::for_primitive(p),
                _ => FitShape::Box,
            }
        });
        Some(fit_shape(kind, lo, hi))
    }

    /// Fits `id`'s collider to its meshes (adding one when it has none),
    /// keeping the collider's other settings and, without `kind`, its shape
    /// kind. One undo step; returns the new collider.
    pub fn fit_collider(&mut self, id: EntityId, kind: Option<FitShape>) -> EditorResult<Collider> {
        if !self.active_world().contains(id) {
            return Err(EditorError::Invalid(format!("no entity {}", id.0)));
        }
        let current = self.active_world().get::<Collider>(id).map(|c| *c);
        let kind = kind.or(current.map(|c| FitShape::of(&c.shape)));
        let (shape, offset) = self.fitted_collider_shape(id, kind).ok_or_else(|| {
            EditorError::Invalid("the object has no visible mesh to fit a collider to".into())
        })?;
        let collider = Collider {
            shape,
            offset,
            rotation: glam::Quat::IDENTITY,
            ..current.unwrap_or_default()
        };
        self.edit("Fit collider", |w, _| {
            w.insert(id, collider)
                .map_err(|e| EditorError::Invalid(e.to_string()))
        })?;
        Ok(collider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{Material, Parent, Transform};

    fn shape_close(a: ColliderShape, b: ColliderShape) -> bool {
        match (a, b) {
            (ColliderShape::Box { half_extents: x }, ColliderShape::Box { half_extents: y }) => {
                x.abs_diff_eq(y, 1e-4)
            }
            (ColliderShape::Sphere { radius: x }, ColliderShape::Sphere { radius: y }) => {
                (x - y).abs() < 1e-4
            }
            (
                ColliderShape::Capsule {
                    half_height: h1,
                    radius: r1,
                },
                ColliderShape::Capsule {
                    half_height: h2,
                    radius: r2,
                },
            )
            | (
                ColliderShape::Cylinder {
                    half_height: h1,
                    radius: r1,
                },
                ColliderShape::Cylinder {
                    half_height: h2,
                    radius: r2,
                },
            ) => (h1 - h2).abs() < 1e-4 && (r1 - r2).abs() < 1e-4,
            _ => false,
        }
    }

    #[test]
    fn shapes_enclose_the_box() {
        let (lo, hi) = (Vec3::new(-1.0, 0.0, -0.5), Vec3::new(1.0, 3.0, 0.5));
        let (b, c) = fit_shape(FitShape::Box, lo, hi);
        assert!(shape_close(
            b,
            ColliderShape::Box {
                half_extents: Vec3::new(1.0, 1.5, 0.5)
            }
        ));
        assert!(c.abs_diff_eq(Vec3::new(0.0, 1.5, 0.0), 1e-5));
        let (s, _) = fit_shape(FitShape::Sphere, lo, hi);
        assert!(shape_close(s, ColliderShape::Sphere { radius: 1.5 }));
        // A capsule as tall as the box: 0.5 of cylinder + a 1 m radius cap each end.
        let (cap, _) = fit_shape(FitShape::Capsule, lo, hi);
        assert!(shape_close(
            cap,
            ColliderShape::Capsule {
                half_height: 0.5,
                radius: 1.0
            }
        ));
        let (cyl, _) = fit_shape(FitShape::Cylinder, lo, hi);
        assert!(shape_close(
            cyl,
            ColliderShape::Cylinder {
                half_height: 1.5,
                radius: 1.0
            }
        ));
        // A flat box stays solid; a capsule wider than tall is a ball.
        let (flat, _) = fit_shape(
            FitShape::Box,
            Vec3::splat(-0.5).with_y(0.0),
            Vec3::splat(0.5).with_y(0.0),
        );
        assert!(shape_close(
            flat,
            ColliderShape::Box {
                half_extents: Vec3::new(0.5, MIN_HALF, 0.5)
            }
        ));
        let (ball, _) = fit_shape(
            FitShape::Capsule,
            Vec3::splat(-1.0).with_y(-0.2),
            Vec3::splat(1.0).with_y(0.2),
        );
        assert!(matches!(ball, ColliderShape::Capsule { half_height, .. } if half_height == 0.0));
    }

    #[test]
    fn primitives_get_their_own_shape() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        for (p, want) in [
            (Primitive::Sphere, ColliderShape::Sphere { radius: 0.5 }),
            (
                Primitive::Cube,
                ColliderShape::Box {
                    half_extents: Vec3::splat(0.5),
                },
            ),
            (
                Primitive::Cylinder,
                ColliderShape::Cylinder {
                    half_height: 0.5,
                    radius: 0.5,
                },
            ),
        ] {
            let id = core
                .edit("Spawn", |w, _| {
                    let id = w.spawn_named("p");
                    w.insert(id, Transform::from_translation(Vec3::new(3.0, 1.0, 0.0)))
                        .unwrap();
                    w.insert(id, MeshRenderer::primitive(p, Material::default()))
                        .unwrap();
                    Ok(id)
                })
                .unwrap();
            let (shape, offset) = core.fitted_collider_shape(id, None).unwrap();
            assert!(shape_close(shape, want), "{p:?}: {shape:?}");
            assert!(offset.abs_diff_eq(Vec3::ZERO, 1e-4), "{p:?}: {offset:?}");
        }
    }

    #[test]
    fn a_model_collider_fits_its_child_meshes_in_local_units() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        // A scaled root without a mesh of its own (like an imported model or a
        // prefab) whose cube child is 0.5 m tall and sits 0.25 m above it.
        let (root, child) = core
            .edit("Spawn", |w, _| {
                let root = w.spawn_named("gem");
                w.insert(
                    root,
                    Transform {
                        translation: Vec3::new(3.0, 0.6, -3.0),
                        scale: Vec3::splat(2.0),
                        ..Transform::default()
                    },
                )
                .unwrap();
                let child = w.spawn_named("mesh");
                w.insert(child, Parent(root)).unwrap();
                w.insert(
                    child,
                    Transform {
                        translation: Vec3::new(0.0, 0.25, 0.0),
                        scale: Vec3::new(0.4, 0.5, 0.3),
                        ..Transform::default()
                    },
                )
                .unwrap();
                w.insert(
                    child,
                    MeshRenderer::primitive(Primitive::Cube, Material::default()),
                )
                .unwrap();
                Ok((root, child))
            })
            .unwrap();
        let _ = child;
        let c = core.fit_collider(root, None).unwrap();
        assert!(shape_close(
            c.shape,
            ColliderShape::Box {
                half_extents: Vec3::new(0.2, 0.25, 0.15)
            }
        ));
        assert!(c.offset.abs_diff_eq(Vec3::new(0.0, 0.25, 0.0), 1e-4));
        assert_eq!(core.world.get::<Collider>(root).map(|c| *c), Some(c));
        // Refitting keeps the kind and the other settings; asking for a kind changes it.
        let sensor = core
            .edit("Sensor", |w, _| {
                if let Some(mut c) = w.get_mut::<Collider>(root) {
                    c.is_sensor = true;
                    c.shape = ColliderShape::Sphere { radius: 9.0 };
                }
                Ok(())
            })
            .map(|_| ());
        assert!(sensor.is_ok());
        let c = core.fit_collider(root, None).unwrap();
        assert!(c.is_sensor);
        assert!(shape_close(c.shape, ColliderShape::Sphere { radius: 0.25 }));
        let c = core.fit_collider(root, Some(FitShape::Capsule)).unwrap();
        assert!(matches!(c.shape, ColliderShape::Capsule { .. }));
        // One undo step per fit.
        assert!(core.undo().is_ok());
        assert!(matches!(
            core.world.get::<Collider>(root).map(|c| c.shape),
            Some(ColliderShape::Sphere { .. })
        ));
        // Nothing to fit to.
        let empty = core
            .edit("Spawn", |w, _| Ok(w.spawn_named("empty")))
            .unwrap();
        assert!(core.fitted_collider_shape(empty, None).is_none());
        assert!(core.fit_collider(empty, None).is_err());
    }
}
