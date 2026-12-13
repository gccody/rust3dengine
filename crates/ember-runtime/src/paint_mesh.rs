//! The geometry vertex and texture painting work on, and painted colours applied to it.
//!
//! Painting needs the mesh a renderer draws as plain data: positions to find the vertices
//! under the brush, UVs to find the texels, and the parts in the order
//! [`ember_core::vertex_paint::VertexPaint`] numbers them. [`paint_parts`] builds that
//! for every [`MeshSource`]: the primitives of a glTF node (parsed with the model's import
//! settings, like the renderer does), the mesh of a built-in shape, the material runs of an
//! editable mesh. The editor paints on it; the renderer uploads painted copies of it with
//! [`apply_vertex_paint`].
//!
//! Skinned meshes are refused: their vertices move every frame, so a brush on the bind
//! pose would paint somewhere else than the pointer.

use ember_core::MeshSource;
use ember_core::assets::AssetSource;
use ember_core::vertex_paint::VertexColors;
use ember_renderer::MeshData;

use crate::asset_import::{ModelDetail, parse_model};

/// Why a mesh cannot be painted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PaintMeshError {
    /// The model could not be read.
    #[error("{0}")]
    Model(String),
    /// The glTF node does not exist or has no mesh.
    #[error("{path} has no mesh at node {node}")]
    NoMesh {
        /// The model.
        path: String,
        /// The node.
        node: usize,
    },
    /// The mesh is skinned.
    #[error("{0} is a skinned (animated) mesh: paint its model in a modelling tool instead")]
    Skinned(String),
}

/// The parts of `mesh` in paint order (see the module docs), with their own vertex
/// colours (white where the model has none).
///
/// # Errors
/// The model cannot be read, the node has no mesh, or the mesh is skinned.
pub fn paint_parts(
    assets: &dyn AssetSource,
    mesh: &MeshSource,
) -> Result<Vec<MeshData>, PaintMeshError> {
    match mesh {
        MeshSource::Primitive(p) => Ok(vec![crate::render::primitive_mesh(*p)]),
        MeshSource::Generated(m) => Ok(vec![crate::render::generated_mesh_data(m)]),
        MeshSource::Editable(m) => Ok(crate::render::editable_mesh_parts(m)
            .into_iter()
            .map(|(_, data)| data)
            .collect()),
        MeshSource::Gltf { path, node } => {
            let parsed =
                parse_model(assets, path, ModelDetail::Geometry).map_err(PaintMeshError::Model)?;
            let scene = parsed.scene;
            let n = scene
                .nodes
                .get(*node)
                .ok_or_else(|| PaintMeshError::NoMesh {
                    path: path.clone(),
                    node: *node,
                })?;
            if n.skin.is_some() {
                return Err(PaintMeshError::Skinned(format!("{path} (node {node})")));
            }
            let mesh =
                n.mesh
                    .and_then(|m| scene.meshes.get(m))
                    .ok_or_else(|| PaintMeshError::NoMesh {
                        path: path.clone(),
                        node: *node,
                    })?;
            if mesh.iter().any(|p| p.mesh.skin.is_some()) {
                return Err(PaintMeshError::Skinned(format!("{path} (node {node})")));
            }
            Ok(mesh.iter().map(|p| p.mesh.clone()).collect())
        }
    }
}

/// Replaces the vertex colours of `data` with `colors` (one per vertex; a list of another
/// length leaves `data` unchanged and returns `false`).
pub fn apply_vertex_paint(data: &mut MeshData, colors: &VertexColors) -> bool {
    if colors.len() != data.vertices.len() {
        return false;
    }
    for (v, c) in data.vertices.iter_mut().zip(colors.0.iter()) {
        v.color = c.map(|x| f32::from(x) / 255.0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::Primitive;
    use ember_core::assets::FsAssetSource;
    use std::sync::Arc;

    #[test]
    fn shapes_and_editable_meshes_have_parts() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let cube = paint_parts(&assets, &MeshSource::Primitive(Primitive::Cube)).unwrap();
        assert_eq!(cube.len(), 1);
        assert_eq!(cube[0].vertices.len(), 24);
        let mut m =
            ember_core::editable_mesh::EditableMesh::cuboid(glam::Vec3::ZERO, glam::Vec3::ONE);
        m.faces[0].material = 1;
        let parts = paint_parts(&assets, &MeshSource::Editable(Arc::new(m))).unwrap();
        assert_eq!(parts.len(), 2, "one part per material run");
        let missing = MeshSource::Gltf {
            path: "models/none.glb".into(),
            node: 0,
        };
        assert!(matches!(
            paint_parts(&assets, &missing),
            Err(PaintMeshError::Model(_))
        ));
    }

    #[test]
    fn paint_replaces_colours_only_when_the_count_fits() {
        let mut data = crate::render::primitive_mesh(Primitive::Plane);
        let n = data.vertices.len();
        let mut colors = vec![[255u8, 255, 255, 255]; n];
        colors[0] = [255, 0, 0, 128];
        assert!(apply_vertex_paint(
            &mut data,
            &VertexColors(Arc::new(colors.clone()))
        ));
        assert_eq!(data.vertices[0].color, [1.0, 0.0, 0.0, 128.0 / 255.0]);
        colors.push([0; 4]);
        assert!(!apply_vertex_paint(
            &mut data,
            &VertexColors(Arc::new(colors))
        ));
    }
}
