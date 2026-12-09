//! glTF physics extensions (`OMI_physics_shape`, `OMI_physics_body`) read
//! into plain data.
//!
//! The renderer owns the glTF parser but knows nothing about the ECS or the
//! physics engine, so this module only decodes and validates what the file
//! says: which nodes are bodies (and how they move), and which nodes carry a
//! collider or trigger of which shape. The runtime turns that into
//! components when a model is placed. Godot 4 exports these extensions for
//! every `StaticBody3D`, `RigidBody3D` and `CollisionShape3D` of a scene.
//!
//! The data is untrusted: sizes must be finite and positive, mesh indices
//! must exist, and anything else is dropped with a warning in
//! [`GltfScene::warnings`](crate::gltf_import::GltfScene::warnings) instead
//! of failing the import, so the model still loads without that collider.

use glam::Vec3;
use gltf::json::Value;

/// A collision shape of the `OMI_physics_shape` extension, in the local
/// space of the node that uses it (the node's scale applies).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GltfPhysicsShape {
    /// A box of full side lengths `size`.
    Box {
        /// Full extents.
        size: Vec3,
    },
    /// A sphere.
    Sphere {
        /// Radius.
        radius: f32,
    },
    /// A Y-aligned capsule.
    Capsule {
        /// Radius of the caps and the cylinder.
        radius: f32,
        /// Total height, caps included (at least `2 * radius`).
        height: f32,
    },
    /// A Y-aligned cylinder.
    Cylinder {
        /// Radius.
        radius: f32,
        /// Total height.
        height: f32,
    },
    /// The convex hull of a mesh's vertices.
    Convex {
        /// glTF mesh index.
        mesh: usize,
    },
    /// The exact triangles of a mesh (static and kinematic bodies only).
    Trimesh {
        /// glTF mesh index.
        mesh: usize,
    },
}

/// How a physics body moves (`OMI_physics_body` `motion.type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GltfMotionType {
    /// Never moves.
    Static,
    /// Moved by animation or code; pushes dynamic bodies.
    Kinematic,
    /// Simulated by forces and contacts.
    Dynamic,
}

/// The `motion` of an `OMI_physics_body` node: the node is a rigid body.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GltfPhysicsMotion {
    /// Motion type.
    pub kind: GltfMotionType,
    /// Mass in kilograms (`None`: derived from the colliders).
    pub mass: Option<f32>,
    /// Initial linear velocity (m/s).
    pub linear_velocity: Vec3,
    /// Initial angular velocity (rad/s).
    pub angular_velocity: Vec3,
    /// Centre of mass in the node's local space (`None`: from the colliders).
    pub center_of_mass: Option<Vec3>,
    /// Gravity multiplier (1 by default).
    pub gravity_factor: f32,
}

/// The `OMI_physics_body` of one node.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GltfNodePhysics {
    /// Set when the node is a rigid body.
    pub motion: Option<GltfPhysicsMotion>,
    /// A solid collider on the node.
    pub collider: Option<GltfPhysicsShape>,
    /// A trigger (sensor) volume on the node.
    pub trigger: Option<GltfPhysicsShape>,
}

impl GltfNodePhysics {
    /// `true` when the extension gave the node nothing usable.
    pub fn is_empty(&self) -> bool {
        self.motion.is_none() && self.collider.is_none() && self.trigger.is_none()
    }
}

/// Largest accepted shape dimension (m): bigger values are almost certainly
/// corrupt and would break the physics' numeric tolerances.
pub const MAX_SHAPE_SIZE: f32 = 1.0e6;

/// Largest accepted body mass (kg).
const MAX_MASS: f32 = 1.0e9;

/// Most shapes read from one document.
pub const MAX_PHYSICS_SHAPES: usize = 1 << 16;

/// Reads the document's `OMI_physics_shape` shape list. Entries that are
/// malformed become `None` (with a warning), so indices stay aligned.
pub(crate) fn read_shapes(
    document: &gltf::Document,
    warnings: &mut Vec<String>,
) -> Vec<Option<GltfPhysicsShape>> {
    let Some(list) = document
        .extension_value("OMI_physics_shape")
        .and_then(|e| e.get("shapes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    if list.len() > MAX_PHYSICS_SHAPES {
        warnings.push(format!(
            "OMI_physics_shape: {} shapes (at most {MAX_PHYSICS_SHAPES} are read); \
             the colliders were skipped",
            list.len()
        ));
        return Vec::new();
    }
    let meshes = document.meshes().len();
    list.iter()
        .enumerate()
        .map(|(i, v)| match shape(v, meshes) {
            Ok(s) => Some(s),
            Err(e) => {
                warnings.push(format!("OMI_physics_shape shape {i}: {e}; skipped"));
                None
            }
        })
        .collect()
}

/// One shape entry.
fn shape(v: &Value, meshes: usize) -> Result<GltfPhysicsShape, String> {
    let kind = v
        .get("type")
        .and_then(Value::as_str)
        .ok_or("it has no type")?;
    // Properties live in an object named after the type; every one has a
    // default in the specification.
    let props = v.get(kind);
    let num = |key: &str, default: f32| -> Result<f32, String> {
        match props.and_then(|p| p.get(key)) {
            None => Ok(default),
            Some(x) => x
                .as_f64()
                .map(|x| x as f32)
                .filter(|x| x.is_finite() && *x > 0.0 && *x <= MAX_SHAPE_SIZE)
                .ok_or_else(|| {
                    format!("{kind} {key} must be a positive number up to {MAX_SHAPE_SIZE}")
                }),
        }
    };
    let mesh = || -> Result<usize, String> {
        let m = props
            .and_then(|p| p.get("mesh"))
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("the {kind} shape has no mesh"))?;
        usize::try_from(m)
            .ok()
            .filter(|&m| m < meshes)
            .ok_or_else(|| format!("mesh {m} does not exist ({meshes} meshes)"))
    };
    Ok(match kind {
        "box" => {
            let size = match props.and_then(|p| p.get("size")) {
                None => Vec3::ONE,
                Some(s) => vec3(s)
                    .filter(|s| {
                        s.cmpgt(Vec3::ZERO).all() && s.cmple(Vec3::splat(MAX_SHAPE_SIZE)).all()
                    })
                    .ok_or("box size must be three positive numbers")?,
            };
            GltfPhysicsShape::Box { size }
        }
        "sphere" => GltfPhysicsShape::Sphere {
            radius: num("radius", 0.5)?,
        },
        "capsule" => {
            let radius = num("radius", 0.5)?;
            GltfPhysicsShape::Capsule {
                radius,
                height: num("height", 2.0)?.max(2.0 * radius),
            }
        }
        "cylinder" => GltfPhysicsShape::Cylinder {
            radius: num("radius", 0.5)?,
            height: num("height", 2.0)?,
        },
        "convex" => GltfPhysicsShape::Convex { mesh: mesh()? },
        "trimesh" => GltfPhysicsShape::Trimesh { mesh: mesh()? },
        other => return Err(format!("unknown shape type `{other}`")),
    })
}

/// The `OMI_physics_body` of a node, `None` without the extension (or when
/// nothing in it is usable).
pub(crate) fn node_physics(
    node: &gltf::Node<'_>,
    shapes: &[Option<GltfPhysicsShape>],
    warnings: &mut Vec<String>,
) -> Option<GltfNodePhysics> {
    let body = node.extension_value("OMI_physics_body")?;
    let label = node.name().map_or_else(
        || format!("node {}", node.index()),
        |n| format!("node '{n}'"),
    );
    let mut out = GltfNodePhysics::default();
    if let Some(m) = body.get("motion") {
        match motion(m) {
            Ok(m) => out.motion = Some(m),
            Err(e) => warnings.push(format!("OMI_physics_body of {label}: {e}; no body")),
        }
    }
    let mut pick = |key: &str| -> Option<GltfPhysicsShape> {
        let index = body.get(key)?.get("shape")?;
        let shape = index
            .as_u64()
            .and_then(|i| shapes.get(usize::try_from(i).ok()?))
            .copied()
            .flatten();
        if shape.is_none() {
            warnings.push(format!(
                "OMI_physics_body of {label}: {key} shape {index} is missing or invalid; skipped"
            ));
        }
        shape
    };
    out.collider = pick("collider");
    out.trigger = pick("trigger");
    (!out.is_empty()).then_some(out)
}

/// A `motion` object.
fn motion(m: &Value) -> Result<GltfPhysicsMotion, String> {
    let kind = match m.get("type").and_then(Value::as_str) {
        Some("static") => GltfMotionType::Static,
        Some("kinematic") => GltfMotionType::Kinematic,
        Some("dynamic") => GltfMotionType::Dynamic,
        Some(other) => return Err(format!("unknown motion type `{other}`")),
        None => return Err("the motion has no type".into()),
    };
    let finite3 = |key: &str| m.get(key).and_then(vec3).filter(|v| v.is_finite());
    Ok(GltfPhysicsMotion {
        kind,
        mass: m
            .get("mass")
            .and_then(Value::as_f64)
            .map(|x| x as f32)
            .filter(|x| x.is_finite() && *x > 0.0)
            .map(|x| x.min(MAX_MASS)),
        linear_velocity: finite3("linearVelocity").unwrap_or(Vec3::ZERO),
        angular_velocity: finite3("angularVelocity").unwrap_or(Vec3::ZERO),
        center_of_mass: finite3("centerOfMass"),
        gravity_factor: m
            .get("gravityFactor")
            .and_then(Value::as_f64)
            .map(|x| x as f32)
            .filter(|x| x.is_finite())
            .unwrap_or(1.0),
    })
}

/// A JSON array of three finite numbers.
fn vec3(v: &Value) -> Option<Vec3> {
    let a = v.as_array()?;
    if a.len() != 3 {
        return None;
    }
    let f = |i: usize| a[i].as_f64().map(|x| x as f32).filter(|x| x.is_finite());
    Some(Vec3::new(f(0)?, f(1)?, f(2)?))
}
