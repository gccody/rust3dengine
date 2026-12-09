//! A binary cache of processed model geometry.
//!
//! Import processing ([`crate::mesh_process`]: smoothing, tangents, optimisation and above
//! all simplification into levels of detail) costs seconds for big models (about 0.3 s for
//! 125k triangles and 3 s for a million with four levels, release build), and it used to
//! run on every load: every scene open, play start and asset preview. Exported bundles
//! carry entries in this format too (`ember_runtime::asset_import::bake_geometry`). Its result is a pure function of
//! the parsed geometry, the node structure and the settings, so it is computed once and
//! stored, and later loads read it back in milliseconds.
//!
//! [`key`] hashes exactly the input of [`crate::mesh_process::process_scene`] (meshes,
//! node names, parents and mesh references, settings and the format version) with a
//! stable 128-bit hash, so any change to the file, its buffers or the import settings
//! misses the cache, and textures or materials (which processing never touches) do not.
//! [`process_and_encode`] runs the processing and returns the bytes to store;
//! [`apply`] validates a stored entry completely before it changes anything, so a stale,
//! truncated or corrupt file is reported as an error and the caller processes again.
//!
//! This module does no I/O (the renderer has no notion of projects); the runtime keeps the
//! files (`ember_runtime::asset_import`). Lengths and indices are little-endian; vertex
//! data and the key's input are native (every target the engine ships for is
//! little-endian; elsewhere the key does not match and the model is processed).

use crate::gltf_import::{GltfNode, GltfPrimitive, GltfScene};
use crate::mesh::{MeshData, MorphTarget, SkinVertex, Vertex};
use crate::mesh_process::{
    MeshProcessing, NormalGeneration, ProcessProgress, process_scene_traced,
};

/// Version of the entry layout and of the processing algorithms; bump it whenever either
/// changes so old entries miss.
pub const FORMAT_VERSION: u32 = 2;
const MAGIC: &[u8; 8] = b"EMBRGEO\0";

/// A 128-bit key of a processing input (see [`key`]).
pub type CacheKey = [u64; 2];

/// Why a stored entry was not used.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GeometryCacheError {
    /// Not a geometry cache entry.
    #[error("not a geometry cache entry")]
    Magic,
    /// Written by another version of the engine.
    #[error("geometry cache format {0} (this engine reads {FORMAT_VERSION})")]
    Version(u32),
    /// Written for another input (the model or its settings changed).
    #[error("the entry is for another version of the model or its settings")]
    Stale,
    /// The entry ends early.
    #[error("the entry is truncated")]
    Truncated,
    /// The entry does not fit the model it claims to describe.
    #[error("invalid entry: {0}")]
    Invalid(&'static str),
}

/// Stable 128-bit hash over 64-bit words (two independently seeded multiply-xorshift
/// lanes). Implemented here because `std`'s hashers do not promise stable output across
/// Rust releases, and the keys are stored on disk.
pub(crate) struct KeyHasher {
    a: u64,
    b: u64,
}

impl KeyHasher {
    pub(crate) fn new() -> Self {
        Self {
            a: 0x243f_6a88_85a3_08d3,
            b: 0x1319_8a2e_0370_7344,
        }
    }

    pub(crate) fn word(&mut self, w: u64) {
        self.a = (self.a ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.a ^= self.a >> 29;
        self.b = (self.b ^ w.rotate_left(17)).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
        self.b ^= self.b >> 31;
    }

    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        self.word(bytes.len() as u64);
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.word(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut w = [0u8; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.word(u64::from_le_bytes(w));
        }
    }

    fn option(&mut self, v: Option<usize>) {
        self.word(v.map_or(u64::MAX, |v| v as u64));
    }

    pub(crate) fn finish(mut self) -> CacheKey {
        // Final avalanche so short inputs spread over every bit.
        self.word(0x8000_0000_0000_0001);
        [
            self.a ^ self.b.rotate_left(32),
            self.b ^ self.a.rotate_left(17),
        ]
    }
}

/// The key of processing `scene` (as parsed, before processing) with `p`.
#[must_use]
pub fn key(scene: &GltfScene, p: &MeshProcessing) -> CacheKey {
    let mut h = KeyHasher::new();
    h.word(u64::from(FORMAT_VERSION));
    match p.normals {
        NormalGeneration::Keep => h.word(0),
        NormalGeneration::Smooth { angle } => {
            h.word(1);
            h.word(u64::from(angle.to_bits()));
        }
        NormalGeneration::Flat => h.word(2),
    }
    h.word(u64::from(p.generate_tangents));
    h.word(u64::from(p.optimize));
    h.word(u64::from(p.lod_count));
    h.word(u64::from(p.lod_reduction.to_bits()));
    h.word(u64::from(p.build_geometry));
    h.word(scene.nodes.len() as u64);
    for n in &scene.nodes {
        h.bytes(n.name.as_bytes());
        h.option(n.parent);
        h.option(n.mesh);
    }
    h.word(scene.meshes.len() as u64);
    for prims in &scene.meshes {
        h.word(prims.len() as u64);
        for prim in prims {
            h.option(prim.material);
            let m = &prim.mesh;
            h.bytes(bytemuck::cast_slice(&m.vertices));
            h.bytes(bytemuck::cast_slice(&m.indices));
            match &m.skin {
                Some(skin) => h.bytes(bytemuck::cast_slice(skin)),
                None => h.word(u64::MAX),
            }
            h.word(m.morph_targets.len() as u64);
            for t in &m.morph_targets {
                h.bytes(bytemuck::cast_slice(&t.positions));
                h.bytes(bytemuck::cast_slice(&t.normals));
            }
        }
    }
    h.finish()
}

/// Processes `scene` like [`crate::mesh_process::process_scene`] and returns the entry
/// that [`apply`] restores the result from (`key` is [`key`] of the unprocessed scene).
pub fn process_and_encode(scene: &mut GltfScene, p: &MeshProcessing, key: CacheKey) -> Vec<u8> {
    process_and_encode_with_progress(scene, p, key, None)
}

/// [`process_and_encode`] reporting to `progress` (see
/// [`crate::mesh_process::ProcessProgress`]).
pub fn process_and_encode_with_progress(
    scene: &mut GltfScene,
    p: &MeshProcessing,
    key: CacheKey,
    progress: Option<&ProcessProgress>,
) -> Vec<u8> {
    let original_nodes = scene.nodes.len();
    let original_meshes = scene.meshes.len();
    let original_warnings = scene.warnings.len();
    let sources = process_scene_traced(scene, p, progress);
    let mut w = Writer(Vec::new());
    w.0.extend_from_slice(MAGIC);
    w.u32(FORMAT_VERSION);
    w.u64(key[0]);
    w.u64(key[1]);
    w.len(original_nodes);
    w.len(original_meshes);
    w.len(scene.meshes.len());
    for prims in &scene.meshes {
        w.len(prims.len());
        for prim in prims {
            w.u64(prim.material.map_or(u64::MAX, |m| m as u64));
            w.mesh(&prim.mesh);
        }
    }
    let appended = &scene.nodes[original_nodes..];
    w.len(appended.len());
    for (node, &source) in appended.iter().zip(&sources) {
        w.len(source);
        w.u64(node.mesh.map_or(u64::MAX, |m| m as u64));
        w.bytes(node.name.as_bytes());
    }
    let warnings = &scene.warnings[original_warnings..];
    w.len(warnings.len());
    for warning in warnings {
        w.bytes(warning.as_bytes());
    }
    w.0
}

/// Restores the result of processing `scene` (as parsed, unprocessed, with key `key`)
/// from a stored `entry`. The entry is decoded and checked completely first: on error
/// `scene` is unchanged.
pub fn apply(scene: &mut GltfScene, entry: &[u8], key: CacheKey) -> Result<(), GeometryCacheError> {
    let mut r = Reader(entry);
    if r.take(MAGIC.len())? != MAGIC {
        return Err(GeometryCacheError::Magic);
    }
    let version = r.u32()?;
    if version != FORMAT_VERSION {
        return Err(GeometryCacheError::Version(version));
    }
    if [r.u64()?, r.u64()?] != key {
        return Err(GeometryCacheError::Stale);
    }
    if r.len()? != scene.nodes.len() || r.len()? != scene.meshes.len() {
        return Err(GeometryCacheError::Stale);
    }
    let mesh_count = r.count(1)?;
    if mesh_count < scene.meshes.len() {
        return Err(GeometryCacheError::Invalid("fewer meshes than the model"));
    }
    let mut meshes = Vec::with_capacity(mesh_count);
    for _ in 0..mesh_count {
        let prims = r.count(1)?;
        let mut list = Vec::with_capacity(prims);
        for _ in 0..prims {
            let material = r.index()?;
            if material.is_some_and(|m| m >= scene.materials.len()) {
                return Err(GeometryCacheError::Invalid("material index out of range"));
            }
            let mesh = r.mesh()?;
            list.push(GltfPrimitive { mesh, material });
        }
        meshes.push(list);
    }
    let node_count = r.count(1)?;
    let mut nodes = Vec::with_capacity(node_count);
    for _ in 0..node_count {
        let source = r.len()?;
        let mesh = r.index()?;
        let name = r.string()?;
        let Some(original) = scene.nodes.get(source) else {
            return Err(GeometryCacheError::Invalid("node index out of range"));
        };
        if mesh.is_none_or(|m| m >= meshes.len()) {
            return Err(GeometryCacheError::Invalid("mesh index out of range"));
        }
        nodes.push(GltfNode {
            name,
            mesh,
            physics: None,
            ..original.clone()
        });
    }
    let warning_count = r.count(1)?;
    let mut warnings = Vec::with_capacity(warning_count);
    for _ in 0..warning_count {
        warnings.push(r.string()?);
    }
    if !r.0.is_empty() {
        return Err(GeometryCacheError::Invalid("trailing bytes"));
    }
    scene.meshes = meshes;
    scene.nodes.extend(nodes);
    scene.warnings.extend(warnings);
    Ok(())
}

struct Writer(Vec<u8>);

impl Writer {
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn len(&mut self, v: usize) {
        self.u64(v as u64);
    }

    fn bytes(&mut self, b: &[u8]) {
        self.len(b.len());
        self.0.extend_from_slice(b);
    }

    fn mesh(&mut self, m: &MeshData) {
        self.len(m.vertices.len());
        self.0.extend_from_slice(bytemuck::cast_slice(&m.vertices));
        self.len(m.indices.len());
        self.0.extend_from_slice(bytemuck::cast_slice(&m.indices));
        match &m.skin {
            Some(skin) => {
                self.0.push(1);
                self.0.extend_from_slice(bytemuck::cast_slice(skin));
            }
            None => self.0.push(0),
        }
        self.len(m.morph_targets.len());
        for t in &m.morph_targets {
            self.len(t.positions.len());
            self.0.extend_from_slice(bytemuck::cast_slice(&t.positions));
            self.len(t.normals.len());
            self.0.extend_from_slice(bytemuck::cast_slice(&t.normals));
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], GeometryCacheError> {
        if n > self.0.len() {
            return Err(GeometryCacheError::Truncated);
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32, GeometryCacheError> {
        let mut b = [0u8; 4];
        b.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(b))
    }

    fn u64(&mut self) -> Result<u64, GeometryCacheError> {
        let mut b = [0u8; 8];
        b.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(b))
    }

    fn len(&mut self) -> Result<usize, GeometryCacheError> {
        usize::try_from(self.u64()?).map_err(|_| GeometryCacheError::Truncated)
    }

    /// A count of items at least `item_size` bytes each, bounded by the remaining bytes
    /// (a corrupt count never allocates more than the entry's size).
    fn count(&mut self, item_size: usize) -> Result<usize, GeometryCacheError> {
        let n = self.len()?;
        if n.checked_mul(item_size.max(1))
            .is_none_or(|bytes| bytes > self.0.len())
        {
            return Err(GeometryCacheError::Truncated);
        }
        Ok(n)
    }

    fn index(&mut self) -> Result<Option<usize>, GeometryCacheError> {
        let v = self.u64()?;
        if v == u64::MAX {
            return Ok(None);
        }
        usize::try_from(v)
            .map(Some)
            .map_err(|_| GeometryCacheError::Invalid("index out of range"))
    }

    fn string(&mut self) -> Result<String, GeometryCacheError> {
        let n = self.count(1)?;
        String::from_utf8(self.take(n)?.to_vec())
            .map_err(|_| GeometryCacheError::Invalid("text is not UTF-8"))
    }

    fn pods<T: bytemuck::Pod>(&mut self, n: usize) -> Result<Vec<T>, GeometryCacheError> {
        let size = size_of::<T>();
        let bytes = self.take(n.checked_mul(size).ok_or(GeometryCacheError::Truncated)?)?;
        let mut out = vec![T::zeroed(); n];
        bytemuck::cast_slice_mut::<T, u8>(&mut out).copy_from_slice(bytes);
        Ok(out)
    }

    fn mesh(&mut self) -> Result<MeshData, GeometryCacheError> {
        let vertex_count = self.count(size_of::<Vertex>())?;
        let vertices: Vec<Vertex> = self.pods(vertex_count)?;
        let index_count = self.count(4)?;
        let indices: Vec<u32> = self.pods(index_count)?;
        if !indices.len().is_multiple_of(3) || indices.iter().any(|&i| i as usize >= vertex_count) {
            return Err(GeometryCacheError::Invalid("vertex index out of range"));
        }
        let skin = match self.take(1)?[0] {
            0 => None,
            1 => Some(self.pods::<SkinVertex>(vertex_count)?),
            _ => return Err(GeometryCacheError::Invalid("bad skin flag")),
        };
        let target_count = self.count(1)?;
        let mut morph_targets = Vec::with_capacity(target_count);
        for _ in 0..target_count {
            if self.len()? != vertex_count {
                return Err(GeometryCacheError::Invalid("morph positions do not match"));
            }
            let positions: Vec<[f32; 3]> = self.pods(vertex_count)?;
            let normal_count = self.len()?;
            if normal_count != 0 && normal_count != vertex_count {
                return Err(GeometryCacheError::Invalid("morph normals do not match"));
            }
            let normals: Vec<[f32; 3]> = self.pods(normal_count)?;
            morph_targets.push(MorphTarget { positions, normals });
        }
        Ok(MeshData {
            vertices,
            indices,
            skin,
            morph_targets,
        })
    }
}

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec3};

    use super::*;
    use crate::mesh_process::process_scene;

    fn scene() -> GltfScene {
        let mut skinned = MeshData::uv_sphere(1.0, 12, 8);
        let n = skinned.vertices.len();
        skinned.skin = Some(vec![
            SkinVertex {
                joints: [0, 1, 0, 0],
                weights: [0.75, 0.25, 0.0, 0.0],
            };
            n
        ]);
        skinned.morph_targets = vec![MorphTarget {
            positions: vec![[0.0, 0.1, 0.0]; n],
            normals: Vec::new(),
        }];
        let node = |name: &str, mesh: usize| GltfNode {
            name: name.into(),
            parent: None,
            translation: Vec3::new(mesh as f32, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            mesh: Some(mesh),
            skin: None,
            weights: Vec::new(),
            visible: true,
            physics: None,
        };
        GltfScene {
            nodes: vec![node("Ball", 0), node("Crate", 1)],
            meshes: vec![
                vec![GltfPrimitive {
                    mesh: skinned,
                    material: Some(0),
                }],
                vec![GltfPrimitive {
                    mesh: MeshData::cube(1.0),
                    material: None,
                }],
            ],
            materials: vec![Default::default()],
            ..GltfScene::default()
        }
    }

    fn processing() -> MeshProcessing {
        MeshProcessing {
            normals: NormalGeneration::Smooth { angle: 50.0 },
            optimize: true,
            lod_count: 2,
            ..MeshProcessing::default()
        }
    }

    #[test]
    fn an_entry_restores_exactly_what_processing_produced() {
        let p = processing();
        let base = scene();
        let k = key(&base, &p);
        let mut processed = base.clone();
        let entry = process_and_encode(&mut processed, &p, k);
        let mut direct = base.clone();
        process_scene(&mut direct, &p);
        assert_eq!(processed, direct, "encoding does not change the result");

        let mut restored = base.clone();
        apply(&mut restored, &entry, k).unwrap();
        assert_eq!(restored, direct);
        assert!(restored.nodes.len() > base.nodes.len());
    }

    #[test]
    fn keys_follow_geometry_structure_and_settings() {
        let p = processing();
        let base = scene();
        let k = key(&base, &p);
        assert_eq!(k, key(&base.clone(), &p), "stable");
        let mut moved = base.clone();
        moved.meshes[1][0].mesh.vertices[0].position[0] += 0.001;
        assert_ne!(key(&moved, &p), k);
        let mut renamed = base.clone();
        renamed.nodes[0].name = "Orb".into();
        assert_ne!(key(&renamed, &p), k);
        assert_ne!(key(&base, &MeshProcessing { lod_count: 3, ..p }), k);
        assert_ne!(
            key(
                &base,
                &MeshProcessing {
                    normals: NormalGeneration::Smooth { angle: 51.0 },
                    ..p
                }
            ),
            k
        );
        // Placement and materials are not processing input.
        let mut placed = base.clone();
        placed.nodes[0].translation = Vec3::splat(9.0);
        placed.materials.push(Default::default());
        assert_eq!(key(&placed, &p), k);
    }

    #[test]
    fn bad_entries_are_refused_without_touching_the_scene() {
        let p = processing();
        let base = scene();
        let k = key(&base, &p);
        let entry = process_and_encode(&mut base.clone(), &p, k);
        let check = |bytes: &[u8], key: CacheKey| {
            let mut s = base.clone();
            let r = apply(&mut s, bytes, key);
            assert_eq!(s, base, "unchanged on error");
            r
        };
        assert_eq!(check(b"nope", k), Err(GeometryCacheError::Truncated));
        assert_eq!(check(&[0; 64], k), Err(GeometryCacheError::Magic));
        let mut other = entry.clone();
        other[8] = 99;
        assert_eq!(check(&other, k), Err(GeometryCacheError::Version(99)));
        assert_eq!(check(&entry, [1, 2]), Err(GeometryCacheError::Stale));
        // Every truncation is refused (never panics).
        for cut in (0..entry.len()).step_by(97) {
            assert!(check(&entry[..cut], k).is_err(), "cut at {cut}");
        }
        let mut longer = entry.clone();
        longer.push(0);
        assert!(check(&longer, k).is_err());
        // A huge count does not allocate.
        let mut huge = entry.clone();
        huge[44..52].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(check(&huge, k).is_err());
        // An entry for another model with the same key shape is refused by its counts.
        let mut fewer = base.clone();
        fewer.nodes.pop();
        assert!(apply(&mut fewer, &entry, k).is_err());
    }
}
