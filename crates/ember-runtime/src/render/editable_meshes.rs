//! GPU meshes of the editable meshes stored in scenes
//! ([`MeshSource::Editable`](ember_core::MeshSource::Editable)).
//!
//! An editable mesh changes with every edit in the editor's mesh mode, and
//! undo brings old versions back. Each version is immutable and shared
//! (`Arc`), so its address identifies it: the GPU meshes are cached by that
//! address, and the cache keeps its own reference so the address cannot be
//! reused by another mesh while the entry exists. Copies of an object share
//! the version and so the GPU meshes.
//!
//! A mesh is uploaded as one GPU mesh per material slot it uses (see
//! [`EditableMesh::triangulate`]); entries no draw used for a while are
//! destroyed, and the draw cache is invalidated when that happens so no
//! cached draw keeps a destroyed handle.

use std::collections::HashMap;
use std::sync::Arc;

use ember_core::editable_mesh::EditableMesh;
use ember_renderer::{GpuContext, MeshData, MeshHandle, Vertex};

use super::SceneRenderer;

/// Extractions an unused entry survives before its GPU meshes are freed.
const KEEP_UNUSED: u64 = 600;
/// How often (in extractions) unused entries are looked for.
const SWEEP_EVERY: u64 = 256;

/// The GPU meshes of one editable mesh version.
#[derive(Debug)]
pub(super) struct CachedEditable {
    /// Keeps the version (and so its address, the cache key) alive.
    _mesh: Arc<EditableMesh>,
    /// One GPU mesh per material slot used, ascending by slot.
    parts: Vec<(u32, MeshHandle)>,
    /// The extraction that last drew it.
    last_used: u64,
}

/// Editable-mesh GPU meshes by version address.
pub(super) type EditableCache = HashMap<usize, CachedEditable>;

/// The renderer mesh of one material run of `mesh`'s triangles: only the
/// corners that run uses (faces of one slot are contiguous).
pub fn editable_mesh_parts(mesh: &EditableMesh) -> Vec<(u32, MeshData)> {
    let t = mesh.triangulate();
    t.parts
        .iter()
        .filter_map(|part| {
            let range = (part.first as usize)..(part.first + part.count) as usize;
            let indices = t.indices.get(range)?;
            let lo = *indices.iter().min()?;
            let hi = *indices.iter().max()?;
            let vertices = (lo..=hi)
                .map(|i| {
                    let i = i as usize;
                    Vertex::new(t.positions[i], t.normals[i], t.uvs[i])
                })
                .collect();
            let mut data = MeshData {
                vertices,
                indices: indices.iter().map(|i| i - lo).collect(),
                skin: None,
                morph_targets: Vec::new(),
            };
            data.generate_tangents();
            Some((part.material, data))
        })
        .collect()
}

impl SceneRenderer {
    /// The GPU meshes of `mesh` by material slot, uploaded on first use.
    pub(super) fn editable(
        &mut self,
        ctx: &GpuContext,
        mesh: &Arc<EditableMesh>,
    ) -> Vec<(u32, MeshHandle)> {
        let key = Arc::as_ptr(mesh) as usize;
        let now = self.extract_count;
        if let Some(entry) = self.editable_meshes.get_mut(&key) {
            entry.last_used = now;
            return entry.parts.clone();
        }
        let parts: Vec<(u32, MeshHandle)> = editable_mesh_parts(mesh)
            .iter()
            .map(|(slot, data)| (*slot, self.renderer.create_mesh(ctx, data)))
            .collect();
        self.editable_meshes.insert(
            key,
            CachedEditable {
                _mesh: Arc::clone(mesh),
                parts: parts.clone(),
                last_used: now,
            },
        );
        parts
    }

    /// Frees the GPU meshes of editable mesh versions no draw used for a
    /// while (old edits, undone states); cached draws are made again.
    pub(super) fn sweep_editable_meshes(&mut self) {
        let now = self.extract_count;
        if !now.is_multiple_of(SWEEP_EVERY) {
            return;
        }
        let drawn = super::drawn_meshes(&self.draws);
        for entry in self.editable_meshes.values_mut() {
            if entry.parts.iter().any(|(_, h)| drawn.contains(h)) {
                entry.last_used = now;
            }
        }
        let stale: Vec<usize> = self
            .editable_meshes
            .iter()
            .filter(|(_, e)| e.last_used + KEEP_UNUSED < now)
            .map(|(k, _)| *k)
            .collect();
        if stale.is_empty() {
            return;
        }
        for key in stale {
            if let Some(entry) = self.editable_meshes.remove(&key) {
                for (_, handle) in entry.parts {
                    self.renderer.destroy_mesh(handle);
                }
            }
        }
        self.draw_epoch += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::glam::Vec3;

    #[test]
    fn one_renderer_mesh_per_material_slot_with_local_indices() {
        let mut m = EditableMesh::cuboid(Vec3::ZERO, Vec3::ONE);
        m.faces[0].material = 1;
        m.faces[1].material = 1;
        m.faces[2].material = 3;
        let parts = editable_mesh_parts(&m);
        assert_eq!(
            parts.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            vec![0, 1, 3]
        );
        let (_, slot1) = &parts[1];
        assert_eq!(slot1.indices.len(), 12);
        assert_eq!(slot1.vertices.len(), 8, "two quads' own corners");
        assert!(
            slot1
                .indices
                .iter()
                .all(|i| (*i as usize) < slot1.vertices.len())
        );
        assert!(parts.iter().all(|(_, d)| d.validate().is_ok()));
    }
}
