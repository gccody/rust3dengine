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
use ember_core::glam::Vec3;
use ember_physics::{MeshGeometry, MeshProvider};
use ember_renderer::MeshData;

use crate::render::primitive_mesh;

/// Per-node geometry of one parsed model (`None` for nodes without a mesh).
type ModelGeometry = Result<Vec<Option<Arc<MeshGeometry>>>, String>;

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
        Ok(scene
            .nodes
            .iter()
            .map(|node| {
                let primitives = scene.meshes.get(node.mesh?)?;
                let mut geometry = MeshGeometry::default();
                for p in primitives {
                    append(&mut geometry, &p.mesh);
                }
                (!geometry.triangles.is_empty()).then(|| Arc::new(geometry))
            })
            .collect())
    }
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
            MeshSource::Gltf { path, node } => {
                if !self.models.borrow().contains_key(path) {
                    let loaded = self.load_model(path);
                    self.models.borrow_mut().insert(path.clone(), loaded);
                }
                let models = self.models.borrow();
                let nodes = models
                    .get(path)
                    .ok_or_else(|| format!("{path}: not loaded"))?
                    .as_ref()
                    .map_err(Clone::clone)?;
                nodes
                    .get(*node)
                    .ok_or_else(|| format!("{path} has no node {node} ({} nodes)", nodes.len()))?
                    .clone()
                    .ok_or_else(|| format!("node {node} of {path} has no mesh"))
            }
        }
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
