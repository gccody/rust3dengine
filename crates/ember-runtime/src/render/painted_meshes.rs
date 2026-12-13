//! GPU meshes of vertex-painted mesh renderers
//! ([`MeshRenderer::vertex_paint`](ember_core::MeshRenderer::vertex_paint)).
//!
//! A painted instance draws its own copy of each painted part: the part's geometry with
//! the painted colours in place of the mesh's own. Each painted list is immutable and
//! shared (`Arc`), and a stroke in the editor makes a new one, so like editable meshes the
//! copies are cached by the list's address (the entry keeps the list alive so the address
//! cannot be reused) together with the part it paints. Entries no draw used for a while
//! are destroyed.
//!
//! The parts' geometry comes from [`crate::paint_mesh::paint_parts`]; a glTF model's is
//! parsed once and kept until the model is reloaded.

use std::collections::HashMap;
use std::sync::Arc;

use ember_core::MeshSource;
use ember_core::assets::AssetSource;
use ember_core::vertex_paint::{VertexColors, VertexPaint};
use ember_renderer::{GpuContext, MeshData, MeshHandle};

use super::SceneRenderer;
use crate::paint_mesh::{apply_vertex_paint, paint_parts};

/// Extractions an unused entry survives before its GPU mesh is freed.
const KEEP_UNUSED: u64 = 600;
/// How often (in extractions) unused entries are looked for.
const SWEEP_EVERY: u64 = 256;

/// The GPU mesh of one painted part.
#[derive(Debug)]
pub(super) struct CachedPainted {
    /// Keeps the list (and so its address, part of the key) alive.
    _colors: VertexColors,
    mesh: MeshHandle,
    last_used: u64,
}

/// What a painted copy is keyed by: the list's address and the part it paints.
type PaintKey = (usize, String);

/// Painted GPU meshes, and the parsed geometry of painted glTF nodes.
#[derive(Debug, Default)]
pub(super) struct PaintedCache {
    meshes: HashMap<PaintKey, CachedPainted>,
    /// glTF geometry by model path and node (`None`: cannot be painted).
    sources: HashMap<(String, usize), Option<Arc<Vec<MeshData>>>>,
}

/// The identity of part `part` of `mesh` (the editable mesh version's address keeps
/// copies apart when its geometry changes).
fn part_key(mesh: &MeshSource, part: usize) -> String {
    match mesh {
        MeshSource::Primitive(p) => format!("p:{p:?}:{part}"),
        MeshSource::Gltf { path, node } => format!("g:{path}#{node}:{part}"),
        MeshSource::Editable(m) => format!("e:{}:{part}", Arc::as_ptr(m) as usize),
        MeshSource::Generated(m) => format!("s:{}:{part}", Arc::as_ptr(m) as usize),
    }
}

impl SceneRenderer {
    /// The painted GPU mesh of part `part` of `mesh`, or `None` when `paint` has no list
    /// that fits the part (it then draws its own mesh).
    pub(super) fn painted_part(
        &mut self,
        ctx: &GpuContext,
        assets: &dyn AssetSource,
        mesh: &MeshSource,
        paint: &VertexPaint,
        part: usize,
    ) -> Option<MeshHandle> {
        let colors = paint.parts.get(part).filter(|c| !c.is_empty())?;
        let key = (Arc::as_ptr(&colors.0) as usize, part_key(mesh, part));
        let now = self.extract_count;
        if let Some(entry) = self.painted.meshes.get_mut(&key) {
            entry.last_used = now;
            return Some(entry.mesh);
        }
        let mut data = match mesh {
            MeshSource::Gltf { path, node } => {
                let source = self
                    .painted
                    .sources
                    .entry((path.clone(), *node))
                    .or_insert_with(|| paint_parts(assets, mesh).ok().map(Arc::new))
                    .clone()?;
                source.get(part)?.clone()
            }
            _ => paint_parts(assets, mesh).ok()?.into_iter().nth(part)?,
        };
        if !apply_vertex_paint(&mut data, colors) {
            return None;
        }
        let handle = self.renderer.create_mesh(ctx, &data);
        self.painted.meshes.insert(
            key,
            CachedPainted {
                _colors: colors.clone(),
                mesh: handle,
                last_used: now,
            },
        );
        Some(handle)
    }

    /// Forgets the parsed geometry of model `path` (it changed on disk) and the painted
    /// copies made from it.
    pub(super) fn forget_painted_model(&mut self, path: &str) {
        self.painted.sources.retain(|(p, _), _| p != path);
        let prefix = format!("g:{path}#");
        let stale: Vec<PaintKey> = self
            .painted
            .meshes
            .keys()
            .filter(|(_, k)| k.starts_with(&prefix))
            .cloned()
            .collect();
        for key in stale {
            if let Some(e) = self.painted.meshes.remove(&key) {
                self.renderer.destroy_mesh(e.mesh);
            }
        }
    }

    /// Frees painted copies no draw used for a while (old strokes, undone states).
    pub(super) fn sweep_painted_meshes(&mut self) {
        let now = self.extract_count;
        if !now.is_multiple_of(SWEEP_EVERY) {
            return;
        }
        let drawn = super::drawn_meshes(&self.draws);
        for entry in self.painted.meshes.values_mut() {
            if drawn.contains(&entry.mesh) {
                entry.last_used = now;
            }
        }
        let stale: Vec<PaintKey> = self
            .painted
            .meshes
            .iter()
            .filter(|(_, e)| e.last_used + KEEP_UNUSED < now)
            .map(|(k, _)| k.clone())
            .collect();
        if stale.is_empty() {
            return;
        }
        for key in stale {
            if let Some(e) = self.painted.meshes.remove(&key) {
                self.renderer.destroy_mesh(e.mesh);
            }
        }
        self.draw_epoch += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::Primitive;

    #[test]
    fn parts_of_different_meshes_never_share_a_key() {
        let a = part_key(&MeshSource::Primitive(Primitive::Cube), 0);
        let b = part_key(&MeshSource::Primitive(Primitive::Sphere), 0);
        let g = part_key(
            &MeshSource::Gltf {
                path: "m.glb".into(),
                node: 2,
            },
            1,
        );
        assert_ne!(a, b);
        assert_eq!(g, "g:m.glb#2:1");
    }
}
