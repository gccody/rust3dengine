//! GPU meshes of the meshes scripts generate at run time
//! ([`MeshSource::Generated`](ember_core::MeshSource::Generated)).
//!
//! Like editable meshes, each version is immutable and shared (`Arc`), so
//! its address identifies it: the GPU mesh is cached by that address, and
//! the cache keeps its own reference so the address cannot be reused while
//! the entry exists. Copies of an entity share the version and its GPU mesh.
//!
//! Generated meshes differ in how often they are replaced: a block game
//! remeshes a chunk on every block placed, a rope every frame. Keeping old
//! versions around for seconds (as the editable cache does for undo) would
//! pile up GPU memory, so an entry whose version nothing else holds any more
//! (the cache owns the last reference: the entity got a new mesh, or was
//! despawned) is freed at the next extraction. Versions still held but not
//! drawn (a hidden entity) are freed after a while like editable meshes;
//! what is still on screen counts as drawn even when the frame reused the
//! last frame's draws without asking this cache (`drawn_meshes`), so a
//! static chunk is uploaded once, not again every few hundred frames.

use std::collections::HashMap;
use std::sync::Arc;

use ember_core::generated_mesh::GeneratedMesh;
use ember_renderer::{GpuContext, MeshData, MeshHandle, Vertex};

use super::SceneRenderer;

/// Extractions an unused but still referenced entry survives.
const KEEP_UNUSED: u64 = 600;
/// How often (in extractions) still referenced entries are checked for use.
const SWEEP_EVERY: u64 = 256;

/// The GPU mesh of one generated mesh version.
#[derive(Debug)]
pub(super) struct CachedGenerated {
    /// Keeps the version (and so its address, the cache key) alive.
    mesh: Arc<GeneratedMesh>,
    handle: MeshHandle,
    /// The extraction that last drew it.
    last_used: u64,
}

/// Generated-mesh GPU meshes by version address.
pub(super) type GeneratedCache = HashMap<usize, CachedGenerated>;

/// The renderer mesh of a generated mesh: its usable triangles, with
/// normals computed where it has none and tangents for normal maps.
pub fn generated_mesh_data(mesh: &GeneratedMesh) -> MeshData {
    let normals = mesh.vertex_normals();
    let vertices = mesh
        .positions
        .iter()
        .zip(&normals)
        .enumerate()
        .map(|(i, (p, n))| {
            let p = if p.is_finite() {
                *p
            } else {
                Default::default()
            };
            let mut v = Vertex::new(p, *n, mesh.uv(i));
            v.color = mesh.color(i).to_array();
            v
        })
        .collect();
    let mut data = MeshData {
        vertices,
        indices: mesh.triangles().flatten().collect(),
        skin: None,
        morph_targets: Vec::new(),
    };
    data.generate_tangents();
    data
}

impl SceneRenderer {
    /// The GPU mesh of `mesh`, uploaded on first use.
    pub(super) fn generated(&mut self, ctx: &GpuContext, mesh: &Arc<GeneratedMesh>) -> MeshHandle {
        let key = Arc::as_ptr(mesh) as usize;
        let now = self.extract_count;
        if let Some(entry) = self.generated_meshes.get_mut(&key) {
            entry.last_used = now;
            return entry.handle;
        }
        let handle = self.renderer.create_mesh(ctx, &generated_mesh_data(mesh));
        self.generated_uploads += 1;
        self.generated_meshes.insert(
            key,
            CachedGenerated {
                mesh: Arc::clone(mesh),
                handle,
                last_used: now,
            },
        );
        handle
    }

    /// Number of generated mesh versions with a GPU mesh (diagnostics and
    /// tests: replaced versions must not pile up).
    pub fn generated_gpu_meshes(&self) -> usize {
        self.generated_meshes.len()
    }

    /// How many times every cached draw was invalidated (an asset replaced,
    /// a mesh freed that draws could still use) so far: diagnostics and
    /// tests (each costs the next frame a resolve of every entity).
    pub fn draw_cache_invalidations(&self) -> u64 {
        self.draw_epoch
    }

    /// Number of generated mesh versions uploaded to the GPU so far
    /// (diagnostics and tests: a mesh that stays on screen is uploaded once).
    pub fn generated_uploads(&self) -> u64 {
        self.generated_uploads
    }

    /// Frees the GPU meshes of versions nothing else holds any more (every
    /// extraction) and of versions no draw used for a while; cached draws
    /// are made again when one of the latter was freed.
    ///
    /// A version only this cache holds is in no cached draw (the draw cache
    /// keeps the mesh renderer it resolved, and with it the version, until it
    /// resolves the entity again) nor in the last frame's draws (made from
    /// the same mesh renderers after the last sweep), so freeing it leaves
    /// every cached draw valid. That is the common case, a script replacing
    /// meshes (a block world remeshing chunks, rebuilding far-land tiles),
    /// and invalidating the draw cache for it made the next frame resolve
    /// every entity again (9 ms with a couple of thousand).
    pub(super) fn sweep_generated_meshes(&mut self) {
        let now = self.extract_count;
        let check_unused = now.is_multiple_of(SWEEP_EVERY);
        if check_unused {
            let drawn = super::drawn_meshes(&self.draws);
            for entry in self.generated_meshes.values_mut() {
                if drawn.contains(&entry.handle) {
                    entry.last_used = now;
                }
            }
        }
        // (key, still held elsewhere)
        let stale: Vec<(usize, bool)> = self
            .generated_meshes
            .iter()
            .filter_map(|(k, e)| {
                let held = Arc::strong_count(&e.mesh) > 1;
                (!held || (check_unused && e.last_used + KEEP_UNUSED < now)).then_some((*k, held))
            })
            .collect();
        let mut held_freed = false;
        for (key, held) in stale {
            if let Some(entry) = self.generated_meshes.remove(&key) {
                self.renderer.destroy_mesh(entry.handle);
                held_freed |= held;
            }
        }
        if held_freed {
            self.draw_epoch += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::glam::{Vec2, Vec3, Vec4};

    #[test]
    fn renderer_mesh_keeps_uvs_and_colours_and_skips_bad_triangles() {
        let mesh = GeneratedMesh {
            positions: vec![Vec3::ZERO, Vec3::Z, Vec3::X, Vec3::NAN],
            normals: Vec::new(),
            uvs: vec![Vec2::ZERO, Vec2::Y, Vec2::X, Vec2::ONE],
            colors: vec![Vec4::new(0.5, 0.25, 1.0, 1.0); 4],
            indices: vec![0, 1, 2, 0, 1, 3, 0, 2, 7],
        };
        let data = generated_mesh_data(&mesh);
        assert_eq!(
            data.indices,
            vec![0, 1, 2],
            "NaN corner and out-of-range index skipped"
        );
        assert!(data.validate().is_ok());
        assert_eq!(data.vertices[1].uv, [0.0, 1.0]);
        assert_eq!(data.vertices[2].color, [0.5, 0.25, 1.0, 1.0]);
        assert_eq!(data.vertices[0].normal, [0.0, 1.0, 0.0]);
        assert_eq!(
            data.vertices[3].position, [0.0; 3],
            "non-finite position zeroed"
        );
    }
}
