//! Mesh geometry for physics mesh colliders, loaded from project assets.
//!
//! `ember-physics` cannot depend on the renderer, so it asks a
//! [`MeshProvider`] for triangle data. This implementation parses glTF
//! assets with the renderer's CPU importer (the same one `spawn_model`
//! uses) and generates primitive meshes in the engine's canonical sizes, so
//! a collider built from an entity's `MeshRenderer` source matches what is
//! drawn.
//!
//! Parsed models are cached per path, results per node: every collider of a
//! level that shares a mesh costs one parse. Failures are cached too so a
//! missing asset is not re-read every step (the physics reports the error
//! once).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use ember_core::MeshSource;
use ember_core::assets::AssetSource;
use ember_core::editable_mesh::EditableMesh;
use ember_core::glam::Vec3;
use ember_physics::{MeshGeometry, MeshProvider};
use ember_renderer::MeshData;

use crate::render::primitive_mesh;

/// Geometry of one parsed model (`None` where a node or mesh has no
/// triangles). Nodes share the `Arc` of their mesh.
#[derive(Debug)]
struct LoadedModel {
    /// Per node, in document order.
    nodes: Vec<Option<Arc<MeshGeometry>>>,
    /// Per glTF mesh, by mesh index (what `OMI_physics_shape` refers to).
    meshes: Vec<Option<Arc<MeshGeometry>>>,
    /// Per node, the triangle count of each primitive of its mesh, in the
    /// order of the geometry's triangles (empty for nodes without a mesh).
    node_parts: Vec<Vec<u32>>,
}

/// A parsed model, or why it could not be loaded.
type ModelGeometry = Result<LoadedModel, String>;

/// Serves mesh-collider geometry from an [`AssetSource`].
pub struct AssetMeshProvider {
    assets: Arc<dyn AssetSource>,
    models: RefCell<HashMap<String, ModelGeometry>>,
    primitives: RefCell<HashMap<ember_core::Primitive, Arc<MeshGeometry>>>,
}

impl std::fmt::Debug for AssetMeshProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssetMeshProvider")
            .field("models", &self.models.borrow().len())
            .finish_non_exhaustive()
    }
}

impl AssetMeshProvider {
    /// A provider reading models from `assets`.
    pub fn new(assets: Arc<dyn AssetSource>) -> Self {
        Self {
            assets,
            models: RefCell::new(HashMap::new()),
            primitives: RefCell::new(HashMap::new()),
        }
    }

    fn load_model(&self, path: &str) -> ModelGeometry {
        // The model's import settings give it the same node list as the instantiated
        // entities (generated level-of-detail nodes reuse the original geometry here; the
        // simplified triangles are a rendering concern).
        let scene = crate::asset_import::parse_model(
            self.assets.as_ref(),
            path,
            crate::asset_import::ModelDetail::Layout,
        )?
        .scene;
        let meshes: Vec<Option<Arc<MeshGeometry>>> = scene
            .meshes
            .iter()
            .map(|primitives| {
                let mut geometry = MeshGeometry::default();
                for p in primitives {
                    append(&mut geometry, &p.mesh);
                }
                (!geometry.triangles.is_empty()).then(|| Arc::new(geometry))
            })
            .collect();
        let parts: Vec<Vec<u32>> = scene
            .meshes
            .iter()
            .map(|primitives| {
                primitives
                    .iter()
                    .map(|p| u32::try_from(p.mesh.indices.len() / 3).unwrap_or(u32::MAX))
                    .collect()
            })
            .collect();
        let nodes = scene
            .nodes
            .iter()
            .map(|node| meshes.get(node.mesh?).cloned().flatten())
            .collect();
        let node_parts = scene
            .nodes
            .iter()
            .map(|node| {
                node.mesh
                    .and_then(|m| parts.get(m).cloned())
                    .unwrap_or_default()
            })
            .collect();
        Ok(LoadedModel {
            nodes,
            meshes,
            node_parts,
        })
    }

    /// How the triangles of `source`'s geometry ([`MeshProvider::mesh`])
    /// split into the mesh's primitives: the triangle count of each
    /// primitive, in order (the index is the primitive's material slot, see
    /// `MeshRenderer::material_slots`). A built-in primitive is one part.
    pub fn primitive_parts(&self, source: &MeshSource) -> Result<Vec<u32>, String> {
        match source {
            MeshSource::Primitive(_) => {
                let g = self.mesh(source)?;
                Ok(vec![u32::try_from(g.triangles.len()).unwrap_or(u32::MAX)])
            }
            // One part per material slot up to the highest one used (unused
            // slots are empty parts), so a part index is a slot like a glTF
            // primitive's.
            MeshSource::Editable(m) => Ok(editable_parts(m)),
            MeshSource::Generated(m) => Ok(vec![
                u32::try_from(m.triangles().count()).unwrap_or(u32::MAX),
            ]),
            MeshSource::Gltf { path, node } => self.with_model(path, |model| {
                model
                    .node_parts
                    .get(*node)
                    .cloned()
                    .ok_or_else(|| format!("{path} has no node {node}"))
            }),
        }
    }

    /// Runs `f` on the loaded geometry of `path` (parsing it on first use).
    fn with_model<T>(
        &self,
        path: &str,
        f: impl FnOnce(&LoadedModel) -> Result<T, String>,
    ) -> Result<T, String> {
        if !self.models.borrow().contains_key(path) {
            let loaded = self.load_model(path);
            self.models.borrow_mut().insert(path.to_string(), loaded);
        }
        let models = self.models.borrow();
        let model = models
            .get(path)
            .ok_or_else(|| format!("{path}: not loaded"))?
            .as_ref()
            .map_err(Clone::clone)?;
        f(model)
    }
}

/// The collision geometry of an editable mesh, its triangles ordered by
/// material slot (what [`editable_parts`] counts).
pub fn editable_geometry(mesh: &EditableMesh) -> MeshGeometry {
    let (vertices, _) = mesh.collision_triangles();
    let mut faces: Vec<usize> = (0..mesh.faces.len()).collect();
    faces.sort_by_key(|&f| (mesh.faces[f].material, f));
    let triangles = faces
        .into_iter()
        .flat_map(|f| mesh.face_triangles(f))
        .collect();
    MeshGeometry {
        vertices,
        triangles,
    }
}

/// Triangle count per material slot of an editable mesh's
/// [`editable_geometry`], from slot 0 to the highest slot used.
pub fn editable_parts(mesh: &EditableMesh) -> Vec<u32> {
    let mut parts = vec![0u32; mesh.max_material() as usize + 1];
    for f in 0..mesh.faces.len() {
        let n = mesh.face_triangles(f).len() as u32;
        if let Some(p) = parts.get_mut(mesh.faces[f].material as usize) {
            *p += n;
        }
    }
    parts
}

/// Appends a renderer mesh (positions and triangles only) to `out`.
fn append(out: &mut MeshGeometry, mesh: &MeshData) {
    let Ok(base) = u32::try_from(out.vertices.len()) else {
        return;
    };
    out.vertices
        .extend(mesh.vertices.iter().map(|v| Vec3::from_array(v.position)));
    let (triangles, _) = mesh.indices.as_chunks::<3>();
    out.triangles
        .extend(triangles.iter().map(|t| t.map(|i| i.saturating_add(base))));
}

impl MeshProvider for AssetMeshProvider {
    fn clear(&self) {
        self.models.borrow_mut().clear();
        self.primitives.borrow_mut().clear();
    }

    fn mesh(&self, source: &MeshSource) -> Result<Arc<MeshGeometry>, String> {
        match source {
            MeshSource::Primitive(p) => {
                if let Some(g) = self.primitives.borrow().get(p) {
                    return Ok(g.clone());
                }
                let mut geometry = MeshGeometry::default();
                append(&mut geometry, &primitive_mesh(*p));
                let geometry = Arc::new(geometry);
                self.primitives.borrow_mut().insert(*p, geometry.clone());
                Ok(geometry)
            }
            MeshSource::Editable(m) => Ok(Arc::new(editable_geometry(m))),
            MeshSource::Generated(m) => {
                let (vertices, triangles) = m.collision_triangles();
                Ok(Arc::new(MeshGeometry {
                    vertices,
                    triangles,
                }))
            }
            MeshSource::Gltf { path, node } => self.with_model(path, |model| {
                let nodes = &model.nodes;
                nodes
                    .get(*node)
                    .ok_or_else(|| format!("{path} has no node {node} ({} nodes)", nodes.len()))?
                    .clone()
                    .ok_or_else(|| format!("node {node} of {path} has no mesh"))
            }),
        }
    }

    fn gltf_mesh(&self, path: &str, mesh: usize) -> Result<Arc<MeshGeometry>, String> {
        self.with_model(path, |model| {
            let meshes = &model.meshes;
            meshes
                .get(mesh)
                .ok_or_else(|| format!("{path} has no mesh {mesh} ({} meshes)", meshes.len()))?
                .clone()
                .ok_or_else(|| format!("mesh {mesh} of {path} has no triangles"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::Primitive;
    use ember_core::assets::FsAssetSource;
    use std::path::PathBuf;

    fn sandbox() -> Arc<dyn AssetSource> {
        Arc::new(FsAssetSource::new(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox"),
        ))
    }

    #[test]
    fn primitives_and_gltf_nodes() {
        let provider = AssetMeshProvider::new(sandbox());
        let cube = provider
            .mesh(&MeshSource::Primitive(Primitive::Cube))
            .unwrap();
        assert_eq!(cube.triangles.len(), 12);
        let again = provider
            .mesh(&MeshSource::Primitive(Primitive::Cube))
            .unwrap();
        assert!(Arc::ptr_eq(&cube, &again), "cached");
        let max = cube
            .vertices
            .iter()
            .fold(Vec3::splat(f32::MIN), |m, v| m.max(*v));
        assert!(max.abs_diff_eq(Vec3::splat(0.5), 1e-6), "unit cube: {max}");

        let path = "assets/models/textured_crate.glb";
        let nodes = crate::render::load_model_nodes(sandbox().as_ref(), path).unwrap();
        let with_mesh = nodes.iter().position(|n| n.has_mesh).unwrap();
        let node = MeshSource::Gltf {
            path: path.into(),
            node: with_mesh,
        };
        let geometry = provider.mesh(&node).unwrap();
        assert!(!geometry.triangles.is_empty());
        let count = geometry.vertices.len() as u32;
        assert!(geometry.triangles.iter().flatten().all(|i| *i < count));
        // The same geometry by glTF mesh index (shared with the node).
        let by_mesh = provider.gltf_mesh(path, 0).unwrap();
        assert!(Arc::ptr_eq(&by_mesh, &geometry));
        assert!(
            provider
                .gltf_mesh(path, 99)
                .unwrap_err()
                .contains("no mesh 99")
        );
        assert!(provider.gltf_mesh("assets/models/missing.glb", 0).is_err());
        // The primitives split the node's triangles.
        let parts = provider.primitive_parts(&node).unwrap();
        assert_eq!(parts.iter().sum::<u32>() as usize, geometry.triangles.len());
        assert_eq!(
            provider
                .primitive_parts(&MeshSource::Primitive(Primitive::Cube))
                .unwrap(),
            vec![12]
        );
        let without = nodes.iter().position(|n| !n.has_mesh).unwrap();
        let err = provider
            .mesh(&MeshSource::Gltf {
                path: path.into(),
                node: without,
            })
            .unwrap_err();
        assert!(err.contains("has no mesh"), "{err}");
        assert!(
            provider
                .mesh(&MeshSource::Gltf {
                    path: path.into(),
                    node: 999
                })
                .unwrap_err()
                .contains("no node 999")
        );
        let missing = provider
            .mesh(&MeshSource::Gltf {
                path: "assets/models/missing.glb".into(),
                node: 0,
            })
            .unwrap_err();
        assert!(!missing.is_empty());
        let garbage = provider
            .mesh(&MeshSource::Gltf {
                path: "scripts/api_test.spk".into(),
                node: 0,
            })
            .unwrap_err();
        assert!(garbage.contains("api_test.spk"), "{garbage}");
    }
}
