//! Physics components beyond plain rigid bodies and primitive colliders:
//! joints, character controllers, mesh/heightfield collider shapes, named
//! collision layers, and the runtime-only render interpolation pose.
//!
//! They live in their own module (rather than `components.rs`) because they
//! form one feature area and several of them carry data that is not `Copy`
//! (mesh references, heightfield samples); keeping them separate leaves
//! [`Collider`](crate::Collider) and [`RigidBody`](crate::RigidBody) cheap to
//! copy for every system that reads them each frame.
//!
//! All of them are plain data: `ember-physics` interprets them, the scene
//! files store them and the editor edits them through the generic component
//! reflection.

use std::sync::Arc;

use glam::{Affine3A, Vec3};
use serde::{Deserialize, Serialize};

use crate::{EntityId, GlobalTransform, MeshSource, World};

// ------------------------------------------------------------------ layers

/// Maximum number of named collision layers (one bit of a `u32` each).
pub const MAX_COLLISION_LAYERS: usize = 32;

/// Longest accepted collision layer name in bytes.
pub const MAX_LAYER_NAME_LEN: usize = 64;

/// The layer every collider belongs to by default (bit 0).
pub const DEFAULT_LAYER: u32 = 1;

/// A mask selecting every layer.
pub const ALL_LAYERS: u32 = u32::MAX;

/// Errors in a collision layer table.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LayerError {
    /// More than [`MAX_COLLISION_LAYERS`] names.
    #[error("at most {MAX_COLLISION_LAYERS} collision layers are supported, got {0}")]
    TooMany(usize),
    /// A name is empty, too long or uses characters other than ASCII
    /// letters, digits, `_` and `-`.
    #[error(
        "invalid collision layer name `{0}` (use 1-{MAX_LAYER_NAME_LEN} ASCII letters, digits, `_` or `-`)"
    )]
    InvalidName(String),
    /// The same name appears twice.
    #[error("collision layer `{0}` is defined twice")]
    Duplicate(String),
    /// A looked-up name is not in the table.
    #[error("unknown collision layer `{0}` (defined layers: {1})")]
    Unknown(String, String),
}

/// The project's named collision layers: the name at index `i` is bit `i`
/// of a collider's [`Collider::layers`](crate::Collider::layers) and
/// [`Collider::mask`](crate::Collider::mask).
///
/// Names are project-wide (stored in the manifest) so every scene and
/// script agrees on what `"enemy"` means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollisionLayers {
    names: Vec<String>,
}

impl Default for CollisionLayers {
    fn default() -> Self {
        Self {
            names: default_layer_names(),
        }
    }
}

/// The default layer table: just `"default"` (bit 0).
pub fn default_layer_names() -> Vec<String> {
    vec!["default".to_string()]
}

impl CollisionLayers {
    /// Validates a layer table: at most 32 unique, well-formed names.
    pub fn new(names: &[String]) -> Result<Self, LayerError> {
        if names.len() > MAX_COLLISION_LAYERS {
            return Err(LayerError::TooMany(names.len()));
        }
        for (i, name) in names.iter().enumerate() {
            let valid = !name.is_empty()
                && name.len() <= MAX_LAYER_NAME_LEN
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if !valid {
                return Err(LayerError::InvalidName(name.clone()));
            }
            if names[..i].contains(name) {
                return Err(LayerError::Duplicate(name.clone()));
            }
        }
        Ok(Self {
            names: names.to_vec(),
        })
    }

    /// The layer names in bit order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The single-bit mask of a named layer.
    pub fn bit(&self, name: &str) -> Result<u32, LayerError> {
        self.names
            .iter()
            .position(|n| n == name)
            .map(|i| 1u32 << i)
            .ok_or_else(|| LayerError::Unknown(name.to_string(), self.names.join(", ")))
    }

    /// Parses a mask expression: layer names separated by `|` (or `,`),
    /// plus the keywords `all` and `none`. Whitespace is ignored.
    pub fn mask(&self, expression: &str) -> Result<u32, LayerError> {
        let mut mask = 0u32;
        for part in expression.split(['|', ',']) {
            let part = part.trim();
            match part {
                "" | "none" => {}
                "all" => mask = ALL_LAYERS,
                name => mask |= self.bit(name)?,
            }
        }
        Ok(mask)
    }
}

// ------------------------------------------------------------------ joints

/// A joint motor driving the free axis of a hinge (angle, radians) or slider
/// (distance, metres) towards a target position and/or velocity.
///
/// The motor force is `stiffness * (target_position - position) + damping *
/// (target_velocity - velocity)`, clamped to `max_force`. A pure velocity
/// motor uses `stiffness = 0` and a positive `damping`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JointMotor {
    /// Whether the motor is active.
    pub enabled: bool,
    /// Target position along the free axis.
    pub target_position: f32,
    /// Target velocity along the free axis.
    pub target_velocity: f32,
    /// Spring constant towards `target_position`.
    pub stiffness: f32,
    /// Damping towards `target_velocity`.
    pub damping: f32,
    /// Maximum force (or torque) the motor applies; `0` means unlimited.
    pub max_force: f32,
}

impl Default for JointMotor {
    fn default() -> Self {
        Self {
            enabled: false,
            target_position: 0.0,
            target_velocity: 0.0,
            stiffness: 0.0,
            damping: 1.0,
            max_force: 0.0,
        }
    }
}

/// The kind of constraint a [`Joint`] applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum JointKind {
    /// Locks the relative pose the two bodies have when the joint is created.
    Fixed,
    /// A hinge: rotation about `axis` only.
    Hinge {
        /// Hinge axis in the joint entity's local space.
        axis: Vec3,
        /// Optional angle limits in radians (`[min, max]`, relative to the
        /// angle at creation).
        #[serde(default)]
        limits: Option<[f32; 2]>,
        /// Optional motor.
        #[serde(default)]
        motor: JointMotor,
    },
    /// A slider: translation along `axis` only.
    Slider {
        /// Slide axis in the joint entity's local space.
        axis: Vec3,
        /// Optional travel limits in metres (`[min, max]`, relative to the
        /// position at creation).
        #[serde(default)]
        limits: Option<[f32; 2]>,
        /// Optional motor.
        #[serde(default)]
        motor: JointMotor,
    },
    /// A ball-and-socket joint: free rotation about the anchor.
    #[default]
    Ball,
    /// A ball-and-socket joint whose rotation about each local axis of the
    /// joint entity is limited (Godot's `Generic6DOFJoint3D` with its linear
    /// axes locked): a trailer hitch that may pitch and yaw but not roll, a
    /// ragdoll shoulder. Limits are `[min, max]` in radians, measured from
    /// the pose at creation, within ±π; `[0, 0]` locks the axis.
    LimitedBall {
        /// Rotation limits about the entity's local X axis (pitch).
        x: [f32; 2],
        /// Rotation limits about the entity's local Y axis (yaw).
        y: [f32; 2],
        /// Rotation limits about the entity's local Z axis (roll).
        z: [f32; 2],
    },
    /// A rope: keeps the anchors at most `max` metres apart.
    ///
    /// `min` must be 0: rapier does not enforce a minimum on this kind of
    /// constraint, so a non-zero `min` is reported as an error instead of
    /// being silently ignored (use a [`JointKind::Spring`] or a
    /// [`JointKind::Slider`] with limits to keep bodies apart).
    Distance {
        /// Minimum distance; must be 0.
        min: f32,
        /// Maximum distance (> 0).
        max: f32,
    },
    /// A damped spring between the anchors.
    Spring {
        /// Length at rest.
        rest_length: f32,
        /// Spring constant (N/m).
        stiffness: f32,
        /// Damping coefficient (N·s/m).
        damping: f32,
    },
}

/// Connects the rigid body of this entity (its nearest ancestor-or-self
/// with a [`RigidBody`](crate::RigidBody)) to the body of `target`, or to a
/// fixed point in the world when `target` is invalid.
///
/// For fixed, hinge, slider and ball joints both bodies are attached at the
/// world position `anchor` has when the joint is created; for distance and
/// spring joints the second attachment point is `target_anchor` (in the
/// target's local space, or world space without a target). One joint per
/// entity: put further joints of the same body on child entities without a
/// body of their own.
///
/// The joint frames are captured once, when the joint is first created (or
/// its anchors, axis, kind or bodies change): limits and positions are
/// measured from that pose for the joint's whole life. Changing only motors,
/// limits, spring settings or break limits updates the running joint in
/// place.
///
/// If either body disappears the joint stops acting (it resumes, with its
/// original frames, if both exist again). A joint whose
/// `break_force`/`break_torque` is exceeded is removed from the entity and
/// scripts get `on_joint_break`.
///
/// Mass ratios matter: an iterative solver cannot hold a heavy body with a
/// chain of very light links (the default density of 1 kg/m³ makes a 0.1 m
/// link weigh about 4 g). Keep neighbouring bodies within roughly 1:10 of
/// each other — give links an explicit `RigidBody::mass` — and raise the
/// project's `physics_substeps` for long chains.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Joint {
    /// The constraint.
    pub kind: JointKind,
    /// The other entity (its nearest body is used), or invalid for a world
    /// anchor.
    pub target: EntityId,
    /// Attachment point in this entity's local space.
    pub anchor: Vec3,
    /// Second attachment point of distance and spring joints, in the
    /// target's local space (world space without a target).
    pub target_anchor: Vec3,
    /// Let the two connected bodies collide with each other.
    pub collide_connected: bool,
    /// Linear force (N) that breaks the joint; `0` means unbreakable.
    pub break_force: f32,
    /// Torque (N·m) that breaks the joint; `0` means unbreakable.
    pub break_torque: f32,
}

impl Default for Joint {
    fn default() -> Self {
        Self {
            kind: JointKind::default(),
            target: EntityId::INVALID,
            anchor: Vec3::ZERO,
            target_anchor: Vec3::ZERO,
            collide_connected: false,
            break_force: 0.0,
            break_torque: 0.0,
        }
    }
}

// ------------------------------------------------------------- character

/// A kinematic character controller (rapier's
/// `KinematicCharacterController`): scripts move the entity with
/// `move_and_slide` and the controller slides along walls, climbs steps and
/// slopes, snaps to the ground and rides moving platforms.
///
/// Scripts that call `walk` instead get a complete character motor on top:
/// gravity, jumps (with coyote time and jump buffering), ground and air
/// acceleration, a capped fall speed and the momentum of a moving platform
/// the character jumps off. The motor fields below only affect `walk`.
///
/// The entity needs a [`Collider`](crate::Collider) (a capsule works best)
/// and usually a `KinematicPosition` [`RigidBody`](crate::RigidBody) so that
/// dynamic bodies are pushed by it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterController {
    /// World-space up direction (floors face it).
    pub up: Vec3,
    /// Gap kept between the character and obstacles (m).
    pub offset: f32,
    /// Steepest slope the character can walk up, in degrees.
    pub max_slope_degrees: f32,
    /// Slopes steeper than this make the character slide down, in degrees.
    pub min_slide_degrees: f32,
    /// Highest step climbed automatically (m); `0` disables stepping.
    pub step_height: f32,
    /// Minimum free width on top of a step to climb it (m).
    pub step_min_width: f32,
    /// Also climb onto dynamic bodies.
    pub step_on_dynamic: bool,
    /// Snap down to the ground within this distance (m) to stay on it when
    /// going down slopes and stairs; `0` disables snapping.
    pub snap_to_ground: f32,
    /// Slide along obstacles instead of stopping at them.
    pub slide: bool,
    /// Push dynamic bodies out of the way.
    pub push_dynamic: bool,
    /// Mass used when pushing dynamic bodies (kg).
    pub mass: f32,
    /// Move along with the (kinematic or dynamic) body the character stands on.
    pub ride_platforms: bool,
    /// Multiplier of the scene gravity pulling a walking character down.
    pub gravity_scale: f32,
    /// Height of a jump (m); the take-off speed follows from the gravity.
    pub jump_height: f32,
    /// A jump still starts this long (s) after walking off a ledge.
    pub coyote_time: f32,
    /// A jump pressed this long (s) before landing starts on landing.
    pub jump_buffer: f32,
    /// How fast a walking character reaches its target speed on the ground
    /// (m/s²); `0` changes speed instantly.
    pub acceleration: f32,
    /// Acceleration while airborne (m/s²), i.e. air control; `0` changes
    /// speed instantly.
    pub air_acceleration: f32,
    /// Fastest fall (m/s).
    pub max_fall_speed: f32,
}

impl Default for CharacterController {
    fn default() -> Self {
        Self {
            up: Vec3::Y,
            offset: 0.02,
            max_slope_degrees: 45.0,
            min_slide_degrees: 45.0,
            step_height: 0.3,
            step_min_width: 0.1,
            step_on_dynamic: false,
            snap_to_ground: 0.2,
            slide: true,
            push_dynamic: true,
            mass: 80.0,
            ride_platforms: true,
            gravity_scale: 1.0,
            jump_height: 1.2,
            coyote_time: 0.12,
            jump_buffer: 0.12,
            acceleration: 60.0,
            air_acceleration: 25.0,
            max_fall_speed: 40.0,
        }
    }
}

// --------------------------------------------------------- mesh colliders

/// Most rows or columns of a heightfield.
pub const MAX_HEIGHTFIELD_SIDE: u32 = 4096;

/// Most samples of a heightfield.
pub const MAX_HEIGHTFIELD_SAMPLES: usize = 4 * 1024 * 1024;

/// A collision shape built from geometry rather than a primitive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MeshColliderShape {
    /// The exact triangles of a mesh. Only for fixed and kinematic bodies
    /// (or static geometry without a body): triangle meshes have no volume,
    /// so a dynamic one would get meaningless mass and tunnel easily.
    TriMesh {
        /// Mesh asset (a glTF node or a primitive).
        mesh: MeshSource,
    },
    /// The convex hull of a mesh's vertices; works on any body.
    ConvexHull {
        /// Mesh asset (a glTF node or a primitive).
        mesh: MeshSource,
    },
    /// A height grid on the local XZ plane, centred on the entity. Only for
    /// fixed and kinematic bodies (or static geometry without a body).
    Heightfield {
        /// Samples along Z (at least 2).
        rows: u32,
        /// Samples along X (at least 2).
        cols: u32,
        /// `rows * cols` heights, row-major (`heights[row * cols + col]`).
        /// Shared (`Arc`) so the physics can tell an unchanged terrain from
        /// a replaced one without comparing every sample each step.
        heights: Arc<[f32]>,
        /// Size of the grid: X extent, height scale, Z extent.
        size: Vec3,
    },
    /// The convex hull of a point list stored in the scene itself (no mesh
    /// asset needed); works on any body. Godot's `ConvexPolygonShape3D`.
    ConvexPoints {
        /// The points (at least four, not all on one plane). Shared (`Arc`)
        /// so copies of the component and the physics' shape cache do not
        /// duplicate them.
        points: Arc<[Vec3]>,
    },
    /// A triangle mesh stored in the scene itself (no mesh asset needed).
    /// Only for fixed and kinematic bodies (or static geometry without a
    /// body), like [`MeshColliderShape::TriMesh`]. Godot's
    /// `ConcavePolygonShape3D`.
    TriangleList {
        /// Vertex positions. Shared (`Arc`) like
        /// [`MeshColliderShape::ConvexPoints::points`].
        vertices: Arc<[Vec3]>,
        /// Triangles as indices into `vertices` (counter-clockwise).
        triangles: Arc<[[u32; 3]]>,
    },
    /// A mesh of a glTF document picked by its *mesh* index rather than by a
    /// node: glTF physics extensions (`OMI_physics_shape`) point at collision
    /// meshes that no node draws. Model placement creates these from the
    /// file's shapes.
    GltfMesh {
        /// Project-relative asset path.
        path: String,
        /// Mesh index inside the glTF document.
        mesh: usize,
        /// `true` for the convex hull of the mesh's vertices (any body),
        /// `false` for its exact triangles (fixed and kinematic bodies only).
        convex: bool,
    },
}

/// Most points of an inline convex collider ([`MeshColliderShape::ConvexPoints`]).
pub const MAX_INLINE_POINTS: usize = 1 << 16;

/// Most vertices of an inline triangle mesh ([`MeshColliderShape::TriangleList`]).
pub const MAX_INLINE_VERTICES: usize = 1 << 20;

/// Most triangles of an inline triangle mesh ([`MeshColliderShape::TriangleList`]).
pub const MAX_INLINE_TRIANGLES: usize = 1 << 20;

/// Why inline collider geometry ([`MeshColliderShape::ConvexPoints`],
/// [`MeshColliderShape::TriangleList`]) cannot become a collider.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InlineShapeError {
    /// No points or vertices at all.
    #[error("the shape has no points")]
    Empty,
    /// More data than the limits ([`MAX_INLINE_POINTS`],
    /// [`MAX_INLINE_VERTICES`], [`MAX_INLINE_TRIANGLES`]) allow.
    #[error("the shape has {count} {what} (at most {max} are supported)")]
    TooMany {
        /// `"points"`, `"vertices"` or `"triangles"`.
        what: &'static str,
        /// How many there are.
        count: usize,
        /// The limit.
        max: usize,
    },
    /// A coordinate is NaN or infinite.
    #[error("point {0} is NaN or infinite")]
    NonFinite(usize),
    /// A convex shape with fewer than four points.
    #[error("a convex shape needs at least 4 points, got {0}")]
    TooFewPoints(usize),
    /// Every point lies on one plane (or line): the hull has no volume.
    #[error("the points are flat (all on one plane or line), so their hull has no volume")]
    Flat,
    /// A triangle list without triangles.
    #[error("the triangle list has no triangles")]
    NoTriangles,
    /// A triangle refers to a vertex that does not exist.
    #[error("triangle {triangle} uses vertex {index}, but there are only {count} vertices")]
    IndexOutOfRange {
        /// The triangle.
        triangle: usize,
        /// The bad index.
        index: u32,
        /// Number of vertices.
        count: usize,
    },
    /// Every triangle has zero area.
    #[error("every triangle has zero area")]
    Degenerate,
}

impl MeshColliderShape {
    /// An inline convex shape, validated (see [`MeshColliderShape::validate`]).
    pub fn convex_points(points: Vec<Vec3>) -> Result<Self, InlineShapeError> {
        let shape = Self::ConvexPoints {
            points: points.into(),
        };
        shape.validate()?;
        Ok(shape)
    }

    /// An inline triangle mesh, validated (see [`MeshColliderShape::validate`]).
    pub fn triangle_list(
        vertices: Vec<Vec3>,
        triangles: Vec<[u32; 3]>,
    ) -> Result<Self, InlineShapeError> {
        let shape = Self::TriangleList {
            vertices: vertices.into(),
            triangles: triangles.into(),
        };
        shape.validate()?;
        Ok(shape)
    }

    /// `true` for the shapes that are convex hulls (they work on dynamic
    /// bodies); the others are static-only.
    pub fn is_convex(&self) -> bool {
        match self {
            Self::ConvexHull { .. } | Self::ConvexPoints { .. } => true,
            Self::GltfMesh { convex, .. } => *convex,
            Self::TriMesh { .. } | Self::Heightfield { .. } | Self::TriangleList { .. } => false,
        }
    }

    /// `true` for geometry stored in the component itself
    /// ([`MeshColliderShape::ConvexPoints`], [`MeshColliderShape::TriangleList`]).
    pub fn is_inline(&self) -> bool {
        matches!(self, Self::ConvexPoints { .. } | Self::TriangleList { .. })
    }

    /// Checks inline geometry the way the physics will use it: sizes within
    /// the limits, finite coordinates, indices in range, a convex point set
    /// with volume and a triangle list with at least one triangle of non-zero
    /// area. Other shapes refer to assets or are checked when built, so they
    /// always pass. Runs in linear time.
    pub fn validate(&self) -> Result<(), InlineShapeError> {
        match self {
            Self::ConvexPoints { points } => {
                check_points(points, "points", MAX_INLINE_POINTS)?;
                if points.len() < 4 {
                    return Err(InlineShapeError::TooFewPoints(points.len()));
                }
                if !has_volume(points) {
                    return Err(InlineShapeError::Flat);
                }
                Ok(())
            }
            Self::TriangleList {
                vertices,
                triangles,
            } => {
                check_points(vertices, "vertices", MAX_INLINE_VERTICES)?;
                if triangles.is_empty() {
                    return Err(InlineShapeError::NoTriangles);
                }
                if triangles.len() > MAX_INLINE_TRIANGLES {
                    return Err(InlineShapeError::TooMany {
                        what: "triangles",
                        count: triangles.len(),
                        max: MAX_INLINE_TRIANGLES,
                    });
                }
                let count = vertices.len();
                for (triangle, t) in triangles.iter().enumerate() {
                    if let Some(&index) = t.iter().find(|&&i| i as usize >= count) {
                        return Err(InlineShapeError::IndexOutOfRange {
                            triangle,
                            index,
                            count,
                        });
                    }
                }
                let extent = bounds_extent(vertices);
                // The same relative threshold the physics uses to drop
                // degenerate triangles.
                let min_area2 = (extent * extent * 1e-12).max(f32::MIN_POSITIVE);
                let any_area = triangles.iter().any(|t| {
                    let [a, b, c] = t.map(|i| vertices[i as usize]);
                    (b - a).cross(c - a).length_squared() > min_area2
                });
                if !any_area {
                    return Err(InlineShapeError::Degenerate);
                }
                Ok(())
            }
            Self::TriMesh { .. }
            | Self::ConvexHull { .. }
            | Self::Heightfield { .. }
            | Self::GltfMesh { .. } => Ok(()),
        }
    }
}

/// Count limit and finiteness of an inline point list.
fn check_points(points: &[Vec3], what: &'static str, max: usize) -> Result<(), InlineShapeError> {
    if points.is_empty() {
        return Err(InlineShapeError::Empty);
    }
    if points.len() > max {
        return Err(InlineShapeError::TooMany {
            what,
            count: points.len(),
            max,
        });
    }
    match points.iter().position(|p| !p.is_finite()) {
        Some(i) => Err(InlineShapeError::NonFinite(i)),
        None => Ok(()),
    }
}

/// Largest side of the bounding box of `points` (0 when empty).
fn bounds_extent(points: &[Vec3]) -> f32 {
    let (min, max) = points.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
    );
    (max - min).max_element().max(0.0)
}

/// Whether finite `points` span a volume: grows a tetrahedron from extreme
/// points (farthest point, farthest from that line, farthest from that
/// plane) and compares its volume with the bounding size. Deliberately
/// lenient (a factor of ten below the physics' own hull-volume check), so
/// it only rejects point sets the physics would reject as well.
fn has_volume(points: &[Vec3]) -> bool {
    let extent = bounds_extent(points);
    if !(extent > 0.0 && extent.is_finite()) {
        return false;
    }
    // Work relative to the bounding box so the thresholds are scale-free.
    let o = points[0];
    let far = |key: &dyn Fn(Vec3) -> f32| {
        points
            .iter()
            .map(|&p| (p - o) / extent)
            .max_by(|a, b| key(*a).total_cmp(&key(*b)))
            .unwrap_or(Vec3::ZERO)
    };
    let a = far(&|p| p.length_squared());
    let b = far(&|p| a.cross(p).length_squared());
    let n = a.cross(b);
    let c = far(&|p| n.dot(p).abs());
    // Six times the tetrahedron's volume, in units of extent³.
    n.dot(c).abs() / 6.0 > 1e-10
}

impl Default for MeshColliderShape {
    fn default() -> Self {
        Self::ConvexHull {
            mesh: MeshSource::default(),
        }
    }
}

/// Replaces the shape of the entity's [`Collider`](crate::Collider) with a
/// triangle mesh, convex hull or heightfield, from a mesh asset or from
/// geometry stored inline in the scene. The `Collider` (or its default
/// when absent) still provides the offset, rotation, material, layers and
/// sensor flag. Shapes are scaled by the entity's world scale (its
/// absolute value: mirroring with a negative scale is not supported). To keep animated
/// scales cheap, mesh shapes are rebuilt only when the scale changes by
/// about 1% (they use the scale rounded to 1% steps).
///
/// Invalid geometry (missing asset, empty, NaN or degenerate data, a
/// triangle mesh on a dynamic body) is reported in the log and produces no
/// collider instead of failing the game; [`MeshColliderShape::validate`]
/// checks inline geometry up front (the editor shows its error).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MeshCollider {
    /// The shape.
    pub shape: MeshColliderShape,
}

// ----------------------------------------------------- render interpolation

/// Runtime-only (never saved) render pose of a physics body, written by the
/// physics after each frame's fixed steps.
///
/// Physics runs at a fixed rate while frames render at any rate, so drawing
/// the latest simulated pose makes fast bodies judder. The renderer instead
/// draws `rendered` (the pose interpolated between the last two steps) —
/// but only while the body's [`GlobalTransform`] still equals `simulated`:
/// any script or editor edit (a teleport) shows immediately and is never
/// interpolated. Scripts keep reading the real, simulated transform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InterpolatedPose {
    /// The body's world transform when the pose was computed.
    pub simulated: Affine3A,
    /// The interpolated world transform to draw instead.
    pub rendered: Affine3A,
}

/// The world transform to *draw* an entity with: its [`GlobalTransform`]
/// moved along with the [`InterpolatedPose`] of its nearest interpolated
/// ancestor-or-self (so meshes, lights and cameras attached to a body follow
/// its interpolated pose). Falls back to the global transform when there is
/// no such ancestor or the ancestor was edited since the pose was computed.
pub fn render_transform(world: &World, id: EntityId) -> GlobalTransform {
    let global = world.global_transform(id);
    let mut cursor = Some(id);
    let mut depth = 0;
    while let Some(c) = cursor {
        if let Some(pose) = world.get::<InterpolatedPose>(c) {
            let current = if c == id {
                global.0
            } else {
                world.global_transform(c).0
            };
            if current != pose.simulated || pose.simulated.matrix3.determinant().abs() < 1e-12 {
                return global;
            }
            if pose.rendered == pose.simulated {
                // At rest: exactly the global transform, not a round trip
                // through an inverse that changes the last bits.
                return global;
            }
            return GlobalTransform(pose.rendered * pose.simulated.inverse() * global.0);
        }
        depth += 1;
        if depth > 1024 {
            break;
        }
        cursor = world.parent(c);
    }
    global
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Parent, Transform};
    use glam::Quat;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn layer_table_validation() {
        let layers = CollisionLayers::new(&names(&["default", "player", "enemy"])).unwrap();
        assert_eq!(layers.bit("default"), Ok(1));
        assert_eq!(layers.bit("enemy"), Ok(4));
        assert!(matches!(layers.bit("ghost"), Err(LayerError::Unknown(..))));
        assert_eq!(layers.mask("player | enemy"), Ok(6));
        assert_eq!(layers.mask("player,default"), Ok(3));
        assert_eq!(layers.mask("all"), Ok(u32::MAX));
        assert_eq!(layers.mask("none"), Ok(0));
        assert_eq!(layers.mask(""), Ok(0));
        assert!(layers.mask("player|ghost").is_err());

        assert!(matches!(
            CollisionLayers::new(&names(&["a", "a"])),
            Err(LayerError::Duplicate(_))
        ));
        assert!(matches!(
            CollisionLayers::new(&names(&["has space"])),
            Err(LayerError::InvalidName(_))
        ));
        assert!(matches!(
            CollisionLayers::new(&names(&[""])),
            Err(LayerError::InvalidName(_))
        ));
        let too_many: Vec<String> = (0..33).map(|i| format!("l{i}")).collect();
        assert_eq!(
            CollisionLayers::new(&too_many),
            Err(LayerError::TooMany(33))
        );
        let max: Vec<String> = (0..32).map(|i| format!("l{i}")).collect();
        assert_eq!(CollisionLayers::new(&max).unwrap().bit("l31"), Ok(1 << 31));
        assert_eq!(CollisionLayers::default().names(), &["default".to_string()]);
    }

    #[test]
    fn components_round_trip_through_ron() {
        let joint = Joint {
            kind: JointKind::Hinge {
                axis: Vec3::Z,
                limits: Some([-0.5, 0.5]),
                motor: JointMotor {
                    enabled: true,
                    target_velocity: 2.0,
                    ..JointMotor::default()
                },
            },
            target: EntityId(7),
            anchor: Vec3::new(0.0, 1.0, 0.0),
            break_force: 100.0,
            ..Joint::default()
        };
        let s = ron::to_string(&joint).unwrap();
        assert_eq!(ron::from_str::<Joint>(&s).unwrap(), joint);
        let j: Joint = ron::from_str("(kind: Hinge(axis: (0.0, 0.0, 1.0)))").unwrap();
        assert!(matches!(j.kind, JointKind::Hinge { limits: None, .. }));
        let j: Joint = ron::from_str("(kind: Distance(min: 0.0, max: 2.0))").unwrap();
        assert_eq!(j.kind, JointKind::Distance { min: 0.0, max: 2.0 });
        assert_eq!(j.target, EntityId::INVALID);

        let cc: CharacterController = ron::from_str("(step_height: 0.5)").unwrap();
        assert_eq!(cc.step_height, 0.5);
        assert_eq!(cc.up, Vec3::Y);

        let mc = MeshCollider {
            shape: MeshColliderShape::Heightfield {
                rows: 2,
                cols: 2,
                heights: vec![0.0, 1.0, 2.0, 3.0].into(),
                size: Vec3::new(10.0, 1.0, 10.0),
            },
        };
        let s = ron::to_string(&mc).unwrap();
        assert_eq!(ron::from_str::<MeshCollider>(&s).unwrap(), mc);
        let tri: MeshCollider =
            ron::from_str("(shape: TriMesh(mesh: Gltf(path: \"a.glb\", node: 2)))").unwrap();
        assert!(matches!(tri.shape, MeshColliderShape::TriMesh { .. }));
    }

    fn cube() -> Vec<Vec3> {
        (0..8)
            .map(|i| Vec3::new((i & 1) as f32, ((i >> 1) & 1) as f32, ((i >> 2) & 1) as f32))
            .collect()
    }

    #[test]
    fn inline_shapes_round_trip_through_ron() {
        let convex = MeshCollider {
            shape: MeshColliderShape::convex_points(cube()).unwrap(),
        };
        let s = ron::to_string(&convex).unwrap();
        assert_eq!(ron::from_str::<MeshCollider>(&s).unwrap(), convex);
        let tris = MeshCollider {
            shape: MeshColliderShape::triangle_list(
                vec![Vec3::ZERO, Vec3::X, Vec3::Z],
                vec![[0, 2, 1]],
            )
            .unwrap(),
        };
        let s = ron::to_string(&tris).unwrap();
        assert_eq!(ron::from_str::<MeshCollider>(&s).unwrap(), tris);
        // The hand-written form scene files use.
        let parsed: MeshCollider = ron::from_str(
            "(shape: TriangleList(vertices: [(0, 0, 0), (1, 0, 0), (0, 0, 1)], \
             triangles: [(0, 2, 1)]))",
        )
        .unwrap();
        assert_eq!(parsed, tris);
        let gltf: MeshCollider =
            ron::from_str("(shape: GltfMesh(path: \"a.glb\", mesh: 3, convex: true))").unwrap();
        assert!(gltf.shape.is_convex() && !gltf.shape.is_inline());
    }

    #[test]
    fn inline_shape_validation() {
        use InlineShapeError as E;
        let convex = |p: Vec<Vec3>| MeshColliderShape::convex_points(p).unwrap_err();
        assert_eq!(convex(vec![]), E::Empty);
        assert_eq!(convex(cube()[..3].to_vec()), E::TooFewPoints(3));
        let mut nan = cube();
        nan[5].y = f32::NAN;
        assert_eq!(convex(nan), E::NonFinite(5));
        // A flat square and points on a line have no volume.
        let flat: Vec<Vec3> = cube().into_iter().filter(|p| p.y == 0.0).collect();
        assert_eq!(convex(flat), E::Flat);
        assert_eq!(
            convex((0..6).map(|i| Vec3::X * i as f32).collect()),
            E::Flat
        );
        assert_eq!(convex(vec![Vec3::ONE; 5]), E::Flat);
        let many = vec![Vec3::ZERO; MAX_INLINE_POINTS + 1];
        assert!(matches!(convex(many), E::TooMany { what: "points", .. }));
        // Tiny and huge hulls are fine: the checks are relative to the size.
        let tiny: Vec<Vec3> = cube().into_iter().map(|p| p * 1e-4).collect();
        assert!(MeshColliderShape::convex_points(tiny).is_ok());
        let huge: Vec<Vec3> = cube().into_iter().map(|p| p * 1e5).collect();
        assert!(MeshColliderShape::convex_points(huge).is_ok());

        let tri = |v: Vec<Vec3>, t: Vec<[u32; 3]>| MeshColliderShape::triangle_list(v, t);
        let v = vec![Vec3::ZERO, Vec3::X, Vec3::Z];
        assert_eq!(tri(v.clone(), vec![]).unwrap_err(), E::NoTriangles);
        assert_eq!(
            tri(v.clone(), vec![[0, 1, 2], [0, 1, 3]]).unwrap_err(),
            E::IndexOutOfRange {
                triangle: 1,
                index: 3,
                count: 3
            }
        );
        assert_eq!(
            tri(
                vec![Vec3::ZERO, Vec3::X, Vec3::X * 2.0],
                vec![[0, 1, 2], [1, 1, 0]]
            )
            .unwrap_err(),
            E::Degenerate
        );
        assert_eq!(tri(vec![], vec![[0, 0, 0]]).unwrap_err(), E::Empty);
        assert!(
            tri(v, vec![[0, 2, 1], [0, 0, 1]]).is_ok(),
            "one good triangle is enough"
        );
        // Asset-backed shapes are checked when the physics builds them.
        assert!(MeshColliderShape::default().validate().is_ok());
        assert!(
            !MeshColliderShape::TriangleList {
                vertices: Arc::from(vec![]),
                triangles: Arc::from(vec![]),
            }
            .is_convex()
        );
    }

    #[test]
    fn render_transform_follows_interpolated_ancestors() {
        let mut w = World::new();
        let body = w.spawn();
        w.insert(body, Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)))
            .unwrap();
        let child = w.spawn();
        w.insert(child, Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)))
            .unwrap();
        w.insert(child, Parent(body)).unwrap();
        w.update_global_transforms();
        // Without a pose both are drawn where they are.
        assert_eq!(render_transform(&w, child), w.global_transform(child));

        let simulated = w.global_transform(body).0;
        let rendered =
            Affine3A::from_rotation_translation(Quat::IDENTITY, Vec3::new(9.0, 0.0, 0.0));
        w.insert(
            body,
            InterpolatedPose {
                simulated,
                rendered,
            },
        )
        .unwrap();
        assert_eq!(
            render_transform(&w, body).translation(),
            Vec3::new(9.0, 0.0, 0.0)
        );
        assert_eq!(
            render_transform(&w, child).translation(),
            Vec3::new(9.0, 1.0, 0.0)
        );

        // An edit (teleport) disables the interpolation immediately.
        w.get_mut::<Transform>(body).unwrap().translation.x = 50.0;
        w.update_global_transforms();
        assert_eq!(render_transform(&w, body).translation().x, 50.0);
        assert_eq!(render_transform(&w, child).translation().x, 50.0);
    }
}
