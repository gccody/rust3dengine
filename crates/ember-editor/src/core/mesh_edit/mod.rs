//! The editable-mesh tools of the editor (ProBuilder-style modelling of
//! level geometry): converting blockout pieces and built-in shapes to
//! editable meshes, the element operations (extrude, inset, bevel, loop
//! cut, subdivide, merge, weld, delete, flip, per-face materials and UVs)
//! and booleans between pieces.
//!
//! The geometry lives in the entity's mesh renderer
//! ([`MeshSource::Editable`]); its triangle-mesh collider shares the same
//! mesh, so collision follows every edit. Each operation here is one undo
//! step through [`EditorCore::edit`], and is reachable from the GUI (mesh
//! edit mode) and over RPC (`mesh.*`). The geometry itself is in
//! [`ops`], [`csg`] and [`convert`], plain functions tested without a
//! world.

pub mod convert;
pub mod csg;
pub mod ops;

use std::sync::Arc;

use ember_runtime::core::editable_mesh::{EditableMesh, FaceUv, MAX_MATERIAL_SLOTS};
use ember_runtime::core::glam::{Affine3A, Mat4, Vec3};
use ember_runtime::core::prefab::membership_of;
use ember_runtime::core::{
    BLOCKOUT_PART_TAG, Blockout, BodyType, Collider, ColliderShape, EntityId, MeshCollider,
    MeshColliderShape, MeshRenderer, MeshSource, RigidBody, Tags, Transform, World,
};
use serde::{Deserialize, Serialize};

pub use csg::BooleanOp;
pub use ops::MeshEditError;

use super::{EditorCore, EditorResult, invalid};

/// Which elements of a mesh the edit mode selects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementMode {
    /// Corners.
    Vertex,
    /// Edges.
    Edge,
    /// Faces (the default, like ProBuilder's).
    #[default]
    Face,
}

impl ElementMode {
    /// Every mode, in toolbar order (keys 1, 2, 3).
    pub const ALL: [ElementMode; 3] = [ElementMode::Vertex, ElementMode::Edge, ElementMode::Face];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            ElementMode::Vertex => "Vertex",
            ElementMode::Edge => "Edge",
            ElementMode::Face => "Face",
        }
    }
}

/// The selected elements of the mesh being edited.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MeshSelection {
    /// Selected vertices.
    pub vertices: Vec<u32>,
    /// Selected edges (`[low, high]`).
    pub edges: Vec<[u32; 2]>,
    /// Selected faces.
    pub faces: Vec<u32>,
}

impl MeshSelection {
    /// Nothing selected.
    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty() && self.edges.is_empty() && self.faces.is_empty()
    }

    /// Faces only.
    pub fn faces(faces: Vec<u32>) -> Self {
        Self {
            faces,
            ..Self::default()
        }
    }

    /// Edges only.
    pub fn edges(edges: Vec<[u32; 2]>) -> Self {
        Self {
            edges,
            ..Self::default()
        }
    }

    /// Vertices only.
    pub fn vertices(vertices: Vec<u32>) -> Self {
        Self {
            vertices,
            ..Self::default()
        }
    }

    /// The vertices the selection moves (of every kind it holds),
    /// ascending.
    pub fn moved_vertices(&self, mesh: &EditableMesh) -> Vec<u32> {
        let mut v = self.vertices.clone();
        v.extend(ops::edge_vertices(&self.edges));
        v.extend(ops::face_vertices(mesh, &self.faces));
        v.sort_unstable();
        v.dedup();
        v.retain(|i| (*i as usize) < mesh.vertices.len());
        v
    }

    /// The selection without elements that do not exist in `mesh`.
    pub fn valid_in(&self, mesh: &EditableMesh) -> Self {
        let edges = mesh.edges();
        Self {
            vertices: self
                .vertices
                .iter()
                .copied()
                .filter(|v| (*v as usize) < mesh.vertices.len())
                .collect(),
            edges: self
                .edges
                .iter()
                .copied()
                .filter(|e| edges.binary_search(e).is_ok())
                .collect(),
            faces: self
                .faces
                .iter()
                .copied()
                .filter(|f| (*f as usize) < mesh.faces.len())
                .collect(),
        }
    }
}

/// One mesh edit operation (the `mesh.*` RPC methods and the edit-mode
/// toolbar build these).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MeshOp {
    /// Moves vertices by an offset (mesh space).
    Translate {
        /// The vertices.
        vertices: Vec<u32>,
        /// The offset.
        offset: Vec3,
    },
    /// Sets vertex positions (what a gizmo drag of a sub-selection
    /// commits).
    SetPositions {
        /// The vertices.
        vertices: Vec<u32>,
        /// Their new positions, in the same order.
        positions: Vec<Vec3>,
    },
    /// Extrudes faces as a region.
    Extrude {
        /// The faces.
        faces: Vec<u32>,
        /// How far (m).
        distance: f32,
    },
    /// Extrudes open edges sideways.
    ExtrudeEdges {
        /// The edges.
        edges: Vec<[u32; 2]>,
        /// How far (m).
        distance: f32,
    },
    /// Insets faces.
    Inset {
        /// The faces.
        faces: Vec<u32>,
        /// How far in (m).
        amount: f32,
    },
    /// Bevels edges.
    Bevel {
        /// The edges.
        edges: Vec<[u32; 2]>,
        /// The chamfer width (m).
        width: f32,
    },
    /// Splits faces into quads.
    Subdivide {
        /// The faces.
        faces: Vec<u32>,
    },
    /// Splits edges at their middle.
    SubdivideEdges {
        /// The edges.
        edges: Vec<[u32; 2]>,
    },
    /// Cuts a loop through the quads an edge crosses.
    LoopCut {
        /// The edge the loop crosses.
        edge: [u32; 2],
        /// Where along it (0..1, default the middle).
        #[serde(default = "half")]
        position: f32,
    },
    /// Merges vertices into one at their centre.
    Merge {
        /// The vertices.
        vertices: Vec<u32>,
    },
    /// Welds vertices closer than a distance (all of them when empty).
    Weld {
        /// The vertices (empty: the whole mesh).
        #[serde(default)]
        vertices: Vec<u32>,
        /// The distance (m).
        #[serde(default = "weld_default")]
        distance: f32,
    },
    /// Deletes faces.
    DeleteFaces {
        /// The faces.
        faces: Vec<u32>,
    },
    /// Turns faces around.
    Flip {
        /// The faces.
        faces: Vec<u32>,
    },
    /// Sets the faces' material slot.
    SetMaterial {
        /// The faces.
        faces: Vec<u32>,
        /// The slot (0: the renderer's material).
        slot: u32,
    },
    /// Sets the faces' UV projection.
    SetUv {
        /// The faces.
        faces: Vec<u32>,
        /// The projection settings.
        uv: FaceUv,
    },
    /// Sets the faces' smoothing group (0: flat).
    SetSmooth {
        /// The faces.
        faces: Vec<u32>,
        /// The group.
        group: u32,
    },
}

fn half() -> f32 {
    0.5
}

fn weld_default() -> f32 {
    0.01
}

impl MeshOp {
    /// The undo label.
    pub fn label(&self) -> &'static str {
        match self {
            MeshOp::Translate { .. } | MeshOp::SetPositions { .. } => "Move mesh elements",
            MeshOp::Extrude { .. } => "Extrude faces",
            MeshOp::ExtrudeEdges { .. } => "Extrude edges",
            MeshOp::Inset { .. } => "Inset faces",
            MeshOp::Bevel { .. } => "Bevel edges",
            MeshOp::Subdivide { .. } => "Subdivide faces",
            MeshOp::SubdivideEdges { .. } => "Subdivide edges",
            MeshOp::LoopCut { .. } => "Loop cut",
            MeshOp::Merge { .. } => "Merge vertices",
            MeshOp::Weld { .. } => "Weld vertices",
            MeshOp::DeleteFaces { .. } => "Delete faces",
            MeshOp::Flip { .. } => "Flip normals",
            MeshOp::SetMaterial { .. } => "Set face material",
            MeshOp::SetUv { .. } => "Set face UVs",
            MeshOp::SetSmooth { .. } => "Set smoothing",
        }
    }
}

/// Applies `op` to `mesh`; returns what to select afterwards.
pub fn apply(mesh: &mut EditableMesh, op: &MeshOp) -> Result<MeshSelection, MeshEditError> {
    let remapped = |map: Vec<Option<u32>>, keep: &[u32]| {
        MeshSelection::vertices(
            keep.iter()
                .filter_map(|v| map.get(*v as usize).copied().flatten())
                .collect(),
        )
    };
    Ok(match op {
        MeshOp::Translate { vertices, offset } => {
            ops::translate(mesh, vertices, *offset)?;
            MeshSelection::vertices(vertices.clone())
        }
        MeshOp::SetPositions {
            vertices,
            positions,
        } => {
            if vertices.len() != positions.len() {
                return Err(MeshEditError::BadAmount(format!(
                    "{} vertices but {} positions",
                    vertices.len(),
                    positions.len()
                )));
            }
            let lookup: std::collections::BTreeMap<u32, Vec3> = vertices
                .iter()
                .copied()
                .zip(positions.iter().copied())
                .collect();
            ops::transform(mesh, vertices, |p| p)?;
            for (v, p) in lookup {
                if !p.is_finite() {
                    return Err(MeshEditError::BadAmount(
                        "a position is not a finite number".into(),
                    ));
                }
                mesh.vertices[v as usize] = p;
            }
            MeshSelection::vertices(vertices.clone())
        }
        MeshOp::Extrude { faces, distance } => {
            ops::extrude_faces(mesh, faces, *distance)?;
            MeshSelection::faces(faces.clone())
        }
        MeshOp::ExtrudeEdges { edges, distance } => {
            MeshSelection::edges(ops::extrude_edges(mesh, edges, *distance)?)
        }
        MeshOp::Inset { faces, amount } => {
            ops::inset_faces(mesh, faces, *amount)?;
            MeshSelection::faces(faces.clone())
        }
        MeshOp::Bevel { edges, width } => {
            MeshSelection::faces(ops::bevel_edges(mesh, edges, *width)?)
        }
        MeshOp::Subdivide { faces } => MeshSelection::faces(ops::subdivide_faces(mesh, faces)?),
        MeshOp::SubdivideEdges { edges } => {
            MeshSelection::vertices(ops::subdivide_edges(mesh, edges)?)
        }
        MeshOp::LoopCut { edge, position } => {
            MeshSelection::edges(ops::loop_cut(mesh, *edge, *position)?)
        }
        MeshOp::Merge { vertices } => {
            let map = ops::merge_vertices(mesh, vertices)?;
            remapped(map, &vertices[..1.min(vertices.len())])
        }
        MeshOp::Weld { vertices, distance } => {
            let map = ops::weld_vertices(mesh, vertices, *distance)?;
            remapped(map, vertices)
        }
        MeshOp::DeleteFaces { faces } => {
            ops::delete_faces(mesh, faces)?;
            MeshSelection::default()
        }
        MeshOp::Flip { faces } => {
            ops::flip_faces(mesh, faces)?;
            MeshSelection::faces(faces.clone())
        }
        MeshOp::SetMaterial { faces, slot } => {
            if *slot >= MAX_MATERIAL_SLOTS {
                return Err(MeshEditError::BadAmount(format!(
                    "material slots go from 0 to {}",
                    MAX_MATERIAL_SLOTS - 1
                )));
            }
            for f in face_set(mesh, faces)? {
                mesh.faces[f as usize].material = *slot;
            }
            MeshSelection::faces(faces.clone())
        }
        MeshOp::SetUv { faces, uv } => {
            if !uv.is_valid() {
                return Err(MeshEditError::BadAmount(
                    "UV offset, scale and rotation must be numbers, and the scale not zero".into(),
                ));
            }
            for f in face_set(mesh, faces)? {
                mesh.faces[f as usize].uv = *uv;
            }
            MeshSelection::faces(faces.clone())
        }
        MeshOp::SetSmooth { faces, group } => {
            for f in face_set(mesh, faces)? {
                mesh.faces[f as usize].smooth = *group;
            }
            MeshSelection::faces(faces.clone())
        }
    })
}

fn face_set(mesh: &EditableMesh, faces: &[u32]) -> Result<Vec<u32>, MeshEditError> {
    if faces.is_empty() {
        return Err(MeshEditError::NothingSelected("one or more faces"));
    }
    for &f in faces {
        if f as usize >= mesh.faces.len() {
            return Err(MeshEditError::Missing {
                what: "face",
                index: f,
            });
        }
    }
    Ok(faces.to_vec())
}

/// Sets material slot `slot` of a mesh renderer to the asset `path`
/// (`None` clears it), growing the slot list as needed. Slot names are not
/// used by editable meshes and are cleared.
pub(crate) fn set_slot_asset(mr: &mut MeshRenderer, slot: usize, path: Option<String>) {
    if mr.material_slots.len() <= slot {
        mr.material_slots.resize(slot + 1, None);
    }
    mr.material_slots[slot] = path;
    mr.material_slot_names.clear();
    while mr.material_slots.last().is_some_and(Option::is_none) {
        mr.material_slots.pop();
    }
}

/// The slot of `mr` drawing with the material asset `path`, adding one
/// past `used` (the highest slot faces use) when none does. `None` is
/// slot 0.
fn slot_for(mr: &mut MeshRenderer, path: Option<&str>, used: u32) -> u32 {
    let Some(path) = path else {
        return 0;
    };
    if mr.material_asset.as_deref() == Some(path) {
        return 0;
    }
    if let Some(i) = mr
        .material_slots
        .iter()
        .position(|s| s.as_deref() == Some(path))
        .filter(|i| *i > 0)
    {
        return i as u32;
    }
    let slot = (used + 1).max(mr.material_slots.len() as u32).max(1);
    set_slot_asset(mr, slot as usize, Some(path.to_string()));
    slot
}

/// Writes `mesh` into entity `id`'s mesh renderer and keeps its mesh
/// collider (when it follows the mesh) on the same geometry.
pub(crate) fn store(world: &mut World, id: EntityId, mesh: EditableMesh) -> EditorResult<()> {
    mesh.validate().map_err(|e| invalid(e.to_string()))?;
    let arc = Arc::new(mesh);
    let source = MeshSource::Editable(Arc::clone(&arc));
    {
        let Some(mut mr) = world.get_mut::<MeshRenderer>(id) else {
            return Err(invalid(format!("entity {id} has no mesh renderer")));
        };
        mr.mesh = source.clone();
    }
    let follow = world
        .get::<MeshCollider>(id)
        .and_then(|mc| match &mc.shape {
            MeshColliderShape::TriMesh {
                mesh: MeshSource::Editable(_),
            } => Some(MeshColliderShape::TriMesh {
                mesh: source.clone(),
            }),
            MeshColliderShape::ConvexHull {
                mesh: MeshSource::Editable(_),
            } => Some(MeshColliderShape::ConvexHull {
                mesh: source.clone(),
            }),
            _ => None,
        });
    if let Some(shape) = follow {
        world
            .insert(id, MeshCollider { shape })
            .map_err(|e| invalid(e.to_string()))?;
    }
    Ok(())
}

/// The editable mesh of entity `id` (`None` when it has none).
pub fn mesh_of(world: &World, id: EntityId) -> Option<Arc<EditableMesh>> {
    match &world.get::<MeshRenderer>(id)?.mesh {
        MeshSource::Editable(m) => Some(Arc::clone(m)),
        _ => None,
    }
}

/// What `id` can be turned into an editable mesh from.
enum Convertible {
    Editable(Arc<EditableMesh>),
    Primitive(ember_runtime::core::Primitive),
    Blockout(Blockout),
}

fn convertible(world: &World, id: EntityId) -> EditorResult<Convertible> {
    if !world.contains(id) {
        return Err(invalid(format!("entity {id} does not exist")));
    }
    if let Some(b) = world.get::<Blockout>(id) {
        return Ok(Convertible::Blockout(*b));
    }
    match world.get::<MeshRenderer>(id).map(|m| m.mesh.clone()) {
        Some(MeshSource::Editable(m)) => Ok(Convertible::Editable(m)),
        Some(MeshSource::Primitive(p)) => Ok(Convertible::Primitive(p)),
        Some(MeshSource::Generated(_)) => Err(invalid(format!(
            "`{}` draws a mesh a script generated; only blockout pieces, built-in shapes and editable meshes can be edited as meshes",
            world.name(id)
        ))),
        Some(MeshSource::Gltf { .. }) => Err(invalid(format!(
            "`{}` uses an imported model; only blockout pieces, built-in shapes and editable meshes can be edited as meshes",
            world.name(id)
        ))),
        None => Err(invalid(format!(
            "`{}` has no mesh; select a blockout piece, a built-in shape or an editable mesh",
            world.name(id)
        ))),
    }
}

/// The mesh `id` draws, in its own space without its scale applied
/// (blockout pieces: the union of their parts).
fn raw_mesh(world: &World, id: EntityId) -> EditorResult<EditableMesh> {
    Ok(match convertible(world, id)? {
        Convertible::Editable(m) => (*m).clone(),
        Convertible::Primitive(p) => convert::primitive(p),
        Convertible::Blockout(b) => convert::blockout(&b).map_err(invalid)?,
    })
}

/// Turns entity `id` into an editable mesh in place (keeping its look,
/// collision and children). Its scale is baked into the vertices so the
/// mesh's metres are world metres (UVs keep the 1 m grid). Does nothing
/// for an editable mesh.
pub(crate) fn convert_in_world(world: &mut World, id: EntityId) -> EditorResult<()> {
    let fail = |e: ember_runtime::core::WorldError| invalid(e.to_string());
    match convertible(world, id)? {
        Convertible::Editable(_) => Ok(()),
        Convertible::Blockout(piece) => {
            let parts = super::blockout::parts(world, id);
            if membership_of(world, id).is_some()
                || parts.iter().any(|p| membership_of(world, *p).is_some())
            {
                return Err(invalid(format!(
                    "`{}` is part of a linked prefab instance; unpack it first to edit its mesh",
                    world.name(id)
                )));
            }
            let mesh = convert::blockout(&piece).map_err(invalid)?;
            let look = parts
                .first()
                .and_then(|p| world.get::<MeshRenderer>(*p).map(|m| (*m).clone()))
                .unwrap_or_else(|| {
                    MeshRenderer::primitive(
                        ember_runtime::core::Primitive::Cube,
                        super::blockout::grid_material(0.6),
                    )
                });
            let collider = parts
                .first()
                .and_then(|p| world.get::<Collider>(*p).map(|c| *c))
                .unwrap_or_default();
            for part in &parts {
                for child in world.children_ordered(*part) {
                    let tagged = world
                        .get::<Tags>(child)
                        .is_some_and(|t| t.contains(BLOCKOUT_PART_TAG));
                    if !tagged {
                        world.set_parent_keep_world(child, Some(id)).map_err(fail)?;
                    }
                }
                world.despawn(*part).map_err(fail)?;
            }
            world.remove::<Blockout>(id);
            world
                .insert(
                    id,
                    MeshRenderer {
                        mesh: MeshSource::default(),
                        material_slots: Vec::new(),
                        material_slot_names: Vec::new(),
                        ..look
                    },
                )
                .map_err(fail)?;
            world
                .insert(
                    id,
                    Collider {
                        shape: ColliderShape::default(),
                        ..collider
                    },
                )
                .map_err(fail)?;
            world
                .insert(
                    id,
                    MeshCollider {
                        shape: MeshColliderShape::TriMesh {
                            mesh: MeshSource::default(),
                        },
                    },
                )
                .map_err(fail)?;
            if !world.has::<RigidBody>(id) {
                world
                    .insert(
                        id,
                        RigidBody {
                            body_type: BodyType::Fixed,
                            ..RigidBody::default()
                        },
                    )
                    .map_err(fail)?;
            }
            prepare_collider_follow(world, id);
            store(world, id, mesh)?;
            world.update_global_transforms();
            Ok(())
        }
        Convertible::Primitive(p) => {
            let t = world.get::<Transform>(id).map(|t| *t).unwrap_or_default();
            let scale = t.scale;
            let mesh = convert::transformed(&convert::primitive(p), Mat4::from_scale(scale));
            if scale != Vec3::ONE {
                // Bake the scale; children keep their place in the world.
                let children: Vec<(EntityId, Affine3A)> = world
                    .children_ordered(id)
                    .into_iter()
                    .map(|c| (c, world.world_affine(c)))
                    .collect();
                world
                    .insert(
                        id,
                        Transform {
                            scale: Vec3::ONE,
                            ..t
                        },
                    )
                    .map_err(fail)?;
                let parent_world = world.world_affine(id);
                for (c, child_world) in children {
                    let local = parent_world.inverse() * child_world;
                    world
                        .insert(c, Transform::from_affine(&local))
                        .map_err(fail)?;
                }
            }
            let solid = world.has::<Collider>(id) || world.has::<RigidBody>(id);
            let dynamic = world
                .get::<RigidBody>(id)
                .is_some_and(|b| b.body_type == BodyType::Dynamic);
            if solid && !world.has::<MeshCollider>(id) {
                let placeholder = MeshSource::default();
                let shape = if dynamic {
                    MeshColliderShape::ConvexHull { mesh: placeholder }
                } else {
                    MeshColliderShape::TriMesh { mesh: placeholder }
                };
                world.insert(id, MeshCollider { shape }).map_err(fail)?;
                prepare_collider_follow(world, id);
            }
            store(world, id, mesh)?;
            world.update_global_transforms();
            Ok(())
        }
    }
}

/// Marks the entity's mesh collider as following its editable mesh (its
/// source becomes an editable placeholder that [`store`] replaces).
fn prepare_collider_follow(world: &mut World, id: EntityId) {
    let placeholder = MeshSource::Editable(Arc::new(EditableMesh::default()));
    let shape = match world.get::<MeshCollider>(id).map(|m| m.shape.clone()) {
        Some(MeshColliderShape::ConvexHull { .. }) => {
            MeshColliderShape::ConvexHull { mesh: placeholder }
        }
        _ => MeshColliderShape::TriMesh { mesh: placeholder },
    };
    let _ = world.insert(id, MeshCollider { shape });
}

/// A summary of an editable mesh for RPC clients.
#[derive(Clone, Debug, Serialize)]
pub struct MeshInfo {
    /// Vertex positions.
    pub vertices: Vec<Vec3>,
    /// The faces (corners, material slot, smoothing group, UVs).
    pub faces: Vec<ember_runtime::core::MeshFace>,
    /// Every edge once.
    pub edges: Vec<[u32; 2]>,
    /// Whether the surface is closed (a solid).
    pub closed: bool,
    /// The material asset of each slot (slot 0: the renderer's).
    pub slots: Vec<Option<String>>,
}

impl EditorCore {
    /// The editable mesh of `id` in the active world.
    pub fn editable_mesh(&self, id: EntityId) -> Option<Arc<EditableMesh>> {
        mesh_of(self.active_world(), id)
    }

    /// Why `id` cannot be edited as a mesh (`Ok` when it can, converting
    /// first if needed).
    pub fn can_edit_mesh(&self, id: EntityId) -> EditorResult<()> {
        convertible(self.active_world(), id).map(|_| ())
    }

    /// Converts a blockout piece or built-in shape to an editable mesh that
    /// looks the same (one undo step). Already editable meshes are left as
    /// they are.
    pub fn convert_to_editable_mesh(&mut self, id: EntityId) -> EditorResult<()> {
        if let Convertible::Editable(_) = convertible(self.active_world(), id)? {
            return Ok(());
        }
        let name = self.active_world().name(id);
        self.edit(&format!("Convert {name} to editable mesh"), |w, _| {
            convert_in_world(w, id)
        })
    }

    /// Applies a mesh operation to the editable mesh of `id` (one undo
    /// step). Returns the selection the operation leaves (what it made).
    pub fn apply_mesh_op(&mut self, id: EntityId, op: &MeshOp) -> EditorResult<MeshSelection> {
        let Some(current) = self.editable_mesh(id) else {
            return Err(invalid(format!(
                "`{}` is not an editable mesh; convert it first",
                self.active_world().name(id)
            )));
        };
        let mut mesh = (*current).clone();
        let selection = apply(&mut mesh, op).map_err(|e| invalid(e.to_string()))?;
        mesh.validate().map_err(|e| invalid(e.to_string()))?;
        if mesh == *current {
            return Ok(selection);
        }
        self.edit(op.label(), |w, _| store(w, id, mesh))?;
        Ok(selection)
    }

    /// Gives faces of `id`'s editable mesh the material asset `path`
    /// (`None`: the renderer's own material), using or adding a material
    /// slot (one undo step). Returns the slot.
    pub fn set_face_material(
        &mut self,
        id: EntityId,
        faces: &[u32],
        path: Option<&str>,
    ) -> EditorResult<u32> {
        let path = match path {
            Some(p) => {
                let p = ember_runtime::core::lookdev::material_path(p)
                    .map_err(|e| invalid(e.to_string()))?;
                self.read_material(&p)?;
                Some(p)
            }
            None => None,
        };
        let Some(current) = self.editable_mesh(id) else {
            return Err(invalid("select faces of an editable mesh first"));
        };
        face_set(&current, faces).map_err(|e| invalid(e.to_string()))?;
        let faces = faces.to_vec();
        self.edit("Set face material", move |w, _| {
            let slot = {
                let Some(mut mr) = w.get_mut::<MeshRenderer>(id) else {
                    return Err(invalid("the entity has no mesh renderer"));
                };
                slot_for(&mut mr, path.as_deref(), current.max_material())
            };
            if slot >= MAX_MATERIAL_SLOTS {
                return Err(invalid("this mesh uses every material slot"));
            }
            let mut mesh = (*current).clone();
            for f in &faces {
                mesh.faces[*f as usize].material = slot;
            }
            store(w, id, mesh)?;
            Ok(slot)
        })
    }

    /// `target` `op` `cutter` (one undo step): the target becomes an
    /// editable mesh with the result (converted first when it is a
    /// blockout piece or built-in shape); the cutter is deleted unless
    /// `keep_cutter`. Faces from the cutter keep its material assets.
    pub fn mesh_boolean(
        &mut self,
        target: EntityId,
        cutter: EntityId,
        op: BooleanOp,
        keep_cutter: bool,
    ) -> EditorResult<()> {
        if target == cutter {
            return Err(invalid("pick two different objects for a boolean"));
        }
        let world = self.active_world();
        convertible(world, target)?;
        convertible(world, cutter)?;
        if world.descendants(cutter).contains(&target)
            || world.descendants(target).contains(&cutter)
        {
            return Err(invalid(
                "one object is inside the other's hierarchy; unparent them before a boolean",
            ));
        }
        let label = format!("{} {}", op.label(), world.name(cutter));
        self.edit(&label, |w, _| {
            convert_in_world(w, target)?;
            w.update_global_transforms();
            let a = mesh_of(w, target).ok_or_else(|| invalid("the target has no mesh"))?;
            let b = raw_mesh(w, cutter)?;
            let to_target = Mat4::from(w.world_affine(target).inverse() * w.world_affine(cutter));
            let mut b = convert::transformed(&b, to_target);
            // The cutter's materials, as slots of the target.
            let cutter_slots: Vec<Option<String>> = {
                let mr = w.get::<MeshRenderer>(cutter).map(|m| (*m).clone());
                let parts = super::blockout::parts(w, cutter);
                let mr = mr.or_else(|| {
                    parts
                        .first()
                        .and_then(|p| w.get::<MeshRenderer>(*p).map(|m| (*m).clone()))
                });
                match mr {
                    Some(mr) => {
                        let mut s = vec![mr.material_asset.clone()];
                        s.extend(mr.material_slots.iter().skip(1).cloned());
                        s
                    }
                    None => vec![None],
                }
            };
            {
                let Some(mut mr) = w.get_mut::<MeshRenderer>(target) else {
                    return Err(invalid("the target has no mesh renderer"));
                };
                let mut used = a.max_material();
                let mut map = std::collections::BTreeMap::new();
                for f in &mut b.faces {
                    let slot = *map.entry(f.material).or_insert_with(|| {
                        let path = cutter_slots.get(f.material as usize).cloned().flatten();
                        let s = slot_for(&mut mr, path.as_deref(), used);
                        used = used.max(s);
                        s
                    });
                    f.material = slot.min(MAX_MATERIAL_SLOTS - 1);
                }
            }
            let result = csg::boolean(&a, &b, op).map_err(|e| invalid(e.to_string()))?;
            store(w, target, result)?;
            if !keep_cutter {
                w.despawn(cutter).map_err(|e| invalid(e.to_string()))?;
            }
            w.update_global_transforms();
            Ok(())
        })
    }

    /// Creates a solid greybox object with the editable mesh `mesh` (the
    /// grid material, a fixed body and a collider that follows the mesh)
    /// at `transform`, where placed objects go (`nest`: the active folder),
    /// as one undo step. Returns the new entity.
    pub fn create_editable_mesh(
        &mut self,
        name: &str,
        mesh: EditableMesh,
        transform: Transform,
        nest: super::placement::Nest,
    ) -> EditorResult<EntityId> {
        mesh.validate().map_err(|e| invalid(e.to_string()))?;
        if mesh.faces.is_empty() {
            return Err(invalid("the mesh has no faces"));
        }
        if !(transform.translation.is_finite()
            && transform.rotation.is_finite()
            && transform.scale.is_finite())
        {
            return Err(invalid("the placement must be finite"));
        }
        self.check_nest(nest)?;
        let name = if name.trim().is_empty() {
            "Mesh"
        } else {
            name.trim()
        };
        self.edit(&format!("Create {name}"), |w, _| {
            let fail = |e: ember_runtime::core::WorldError| invalid(e.to_string());
            let id = w.spawn_named(super::unique_instance_name(w, name));
            w.insert(id, transform).map_err(fail)?;
            w.insert(
                id,
                MeshRenderer::primitive(
                    ember_runtime::core::Primitive::Cube,
                    super::blockout::grid_material(0.6),
                ),
            )
            .map_err(fail)?;
            w.insert(
                id,
                RigidBody {
                    body_type: BodyType::Fixed,
                    ..RigidBody::default()
                },
            )
            .map_err(fail)?;
            w.insert(id, Collider::default()).map_err(fail)?;
            w.insert(
                id,
                MeshCollider {
                    shape: MeshColliderShape::TriMesh {
                        mesh: MeshSource::default(),
                    },
                },
            )
            .map_err(fail)?;
            prepare_collider_follow(w, id);
            store(w, id, mesh)?;
            super::placement::apply_nest(w, id, nest).map_err(fail)?;
            w.update_global_transforms();
            Ok(id)
        })
    }

    /// The editable mesh of `id` for RPC clients.
    pub fn mesh_info(&self, id: EntityId) -> EditorResult<MeshInfo> {
        let world = self.active_world();
        let mesh = mesh_of(world, id).ok_or_else(|| {
            invalid(format!(
                "`{}` is not an editable mesh",
                if world.contains(id) {
                    world.name(id)
                } else {
                    format!("entity {id}")
                }
            ))
        })?;
        let mr = world.get::<MeshRenderer>(id);
        let mut slots = vec![mr.as_ref().and_then(|m| m.material_asset.clone())];
        for s in 1..=mesh.max_material() as usize {
            slots.push(
                mr.as_ref()
                    .and_then(|m| m.material_slots.get(s).cloned().flatten()),
            );
        }
        Ok(MeshInfo {
            vertices: mesh.vertices.clone(),
            faces: mesh.faces.clone(),
            edges: mesh.edges(),
            closed: csg::is_closed(&mesh),
            slots,
        })
    }
}

#[cfg(test)]
mod tests;
