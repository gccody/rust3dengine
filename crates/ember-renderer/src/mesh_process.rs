//! Geometry processing applied to imported models: normals, tangents, mesh optimisation and
//! generated levels of detail.
//!
//! Exported models arrive with faceted normals where they should be smooth (or the other
//! way round), without tangents, with duplicated vertices and in triangle orders that thrash
//! the GPU's vertex cache, and without levels of detail. Artists fix that once, in the
//! model's import settings, and every load applies it ([`process_scene`], called by the glTF
//! importer through [`crate::gltf_import::ParseOptions::processing`]). Everything is CPU
//! code with unit tests and no GPU.
//!
//! * [`smooth_normals`]: angle-weighted vertex normals, where faces meeting at more than a
//!   crease angle keep separate normals (hard edges stay hard).
//! * [`optimize`]: exact duplicate vertices merged, degenerate triangles dropped, triangles
//!   reordered for a 32-entry vertex cache (Forsyth's linear-speed algorithm) and vertices
//!   renumbered in first-use order (fetch locality).
//! * [`simplify`]: quadric-error half-edge collapse. A collapse moves a vertex onto a
//!   neighbour, so surviving vertices keep every attribute (texture coordinates, colours,
//!   skin weights, morph deltas) exactly; mesh borders and attribute seams (UV islands,
//!   hard edges) only collapse along themselves, collapses that would flip a triangle or
//!   pinch the surface are refused, so the silhouette and texture layout survive.
//! * Generated levels become sibling nodes named `<node>_LOD<n>` after the original nodes
//!   (whose indices never change), which the runtime groups like hand-made LOD meshes.
//!   They are appended *level by level* (every node's `_LOD1`, then every node's `_LOD2`,
//!   ...), so the index of a node's level `k` does not depend on how many levels are
//!   generated: placed instances store LOD levels by node index, and changing the level
//!   count must only add or drop levels at the end, never move the others. The layout
//!   depends only on the node structure (never on triangle counts), so a layout-only
//!   parse ([`MeshProcessing::layout_only`]) and a full parse always agree.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use glam::{DMat4, DVec3, DVec4, Vec3};

use crate::gltf_import::{GltfNode, GltfPrimitive, GltfScene};
use crate::mesh::{MeshData, SkinVertex, Vertex};

/// Largest triangle count a mesh may have for levels of detail to be simplified (the
/// levels of bigger meshes reuse the full mesh and a warning is reported; simplification
/// time grows with the triangle count).
pub const MAX_SIMPLIFY_TRIANGLES: usize = 1_000_000;
/// Most generated levels of detail per mesh.
pub const MAX_LOD_LEVELS: u32 = 4;
/// Entries of the simulated vertex cache of [`optimize`].
const CACHE_SIZE: usize = 32;

/// Where vertex normals come from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum NormalGeneration {
    /// As imported (flat where the file has none, as glTF requires).
    #[default]
    Keep,
    /// Smooth normals; faces meeting at more than `angle` degrees keep a hard edge.
    Smooth {
        /// Crease angle in degrees (0–180).
        angle: f32,
    },
    /// Flat (faceted) normals.
    Flat,
}

/// Processing applied to every mesh of an imported model (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshProcessing {
    /// Normal generation.
    pub normals: NormalGeneration,
    /// Regenerate tangents (they are always regenerated when the normals are).
    pub generate_tangents: bool,
    /// Merge duplicate vertices and reorder for the vertex cache.
    pub optimize: bool,
    /// Levels of detail generated per mesh node (0–[`MAX_LOD_LEVELS`]).
    pub lod_count: u32,
    /// Triangle count of each level relative to the previous one (0.1–0.9).
    pub lod_reduction: f32,
    /// Compute the geometry. `false` only builds the node structure (the generated LOD
    /// nodes reference the original meshes), for callers that need the node layout of a
    /// model and not its triangles.
    pub build_geometry: bool,
}

impl Default for MeshProcessing {
    fn default() -> Self {
        Self {
            normals: NormalGeneration::Keep,
            generate_tangents: false,
            optimize: false,
            lod_count: 0,
            lod_reduction: 0.5,
            build_geometry: true,
        }
    }
}

impl MeshProcessing {
    /// Whether processing changes nothing.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.normals == NormalGeneration::Keep
            && !self.generate_tangents
            && !self.optimize
            && self.lod_count == 0
    }

    /// The same processing producing only the node structure (see
    /// [`Self::build_geometry`]).
    #[must_use]
    pub fn layout_only(self) -> Self {
        Self {
            build_geometry: false,
            ..self
        }
    }

    fn lod_count_clamped(&self) -> u32 {
        self.lod_count.min(MAX_LOD_LEVELS)
    }

    fn reduction_clamped(&self) -> f32 {
        if self.lod_reduction.is_finite() {
            self.lod_reduction.clamp(0.1, 0.9)
        } else {
            0.5
        }
    }
}

/// `true` when `name` ends in `_LOD<digits>` (case-insensitive), like the runtime's level
/// grouping expects.
fn has_lod_suffix(name: &str) -> bool {
    let Some(idx) = name.rfind('_') else {
        return false;
    };
    let suffix = &name[idx + 1..];
    idx > 0
        && suffix.len() > 3
        && suffix[..3].eq_ignore_ascii_case("lod")
        && suffix[3..].bytes().all(|b| b.is_ascii_digit())
}

/// Applies `p` to every mesh of `scene` and appends the generated level-of-detail meshes
/// and nodes. Problems that do not stop the import are added to `scene.warnings`.
pub fn process_scene(scene: &mut GltfScene, p: &MeshProcessing) {
    let _ = process_scene_traced(scene, p);
}

/// [`process_scene`], returning the source node of every appended node (in order), for
/// the geometry cache ([`crate::geometry_cache`]).
pub(crate) fn process_scene_traced(scene: &mut GltfScene, p: &MeshProcessing) -> Vec<usize> {
    if p.is_identity() {
        return Vec::new();
    }
    if p.build_geometry {
        for prims in &mut scene.meshes {
            for prim in prims.iter_mut() {
                process_mesh(&mut prim.mesh, p);
            }
        }
    }
    let levels = p.lod_count_clamped() as usize;
    if levels == 0 {
        return Vec::new();
    }
    let sources = lod_sources(scene);
    // Generated meshes per original mesh index (a mesh shared by several nodes is
    // simplified once).
    let mut generated: HashMap<usize, Vec<usize>> = HashMap::new();
    let reduction = p.reduction_clamped();
    for &i in &sources {
        let Some(mesh) = scene.nodes[i].mesh else {
            continue;
        };
        if generated.contains_key(&mesh) {
            continue;
        }
        let list = if p.build_geometry {
            let source = scene.meshes[mesh].clone();
            let triangles: usize = source.iter().map(|g| g.mesh.triangle_count()).sum();
            if triangles > MAX_SIMPLIFY_TRIANGLES {
                scene.warnings.push(format!(
                    "mesh of node '{}' has {triangles} triangles; levels of detail are simplified for meshes up to {MAX_SIMPLIFY_TRIANGLES}, its levels reuse the full mesh",
                    scene.nodes[i].name
                ));
                vec![mesh; levels]
            } else {
                let mut out = Vec::with_capacity(levels);
                let mut previous = source;
                for _ in 0..levels {
                    let level: Vec<GltfPrimitive> = previous
                        .iter()
                        .map(|g| {
                            let target = ((g.mesh.triangle_count() as f32 * reduction).round()
                                as usize)
                                .max(1);
                            let mut mesh = simplify(&g.mesh, target);
                            if p.optimize {
                                optimize(&mut mesh);
                            }
                            GltfPrimitive {
                                mesh,
                                material: g.material,
                            }
                        })
                        .collect();
                    scene.meshes.push(level.clone());
                    out.push(scene.meshes.len() - 1);
                    previous = level;
                }
                out
            }
        } else {
            vec![mesh; levels]
        };
        generated.insert(mesh, list);
    }
    // Level-major: the node of source `s` at level `k` (1-based) is always
    // `original + (k - 1) * sources.len() + s`, whatever the level count.
    let mut appended = Vec::with_capacity(levels * sources.len());
    for level in 0..levels {
        for &i in &sources {
            let node = &scene.nodes[i];
            let Some(&mesh) = node.mesh.and_then(|m| generated.get(&m)?.get(level)) else {
                continue;
            };
            let lod = GltfNode {
                name: format!("{}_LOD{}", node.name, level + 1),
                mesh: Some(mesh),
                physics: None,
                ..node.clone()
            };
            scene.nodes.push(lod);
            appended.push(i);
        }
    }
    appended
}

/// Nodes that get generated levels of detail, in document order: nodes with a mesh that
/// are not hand-made LOD levels and whose siblings do not already form a LOD group with
/// their name. Depends only on the node structure, never on the processing settings.
fn lod_sources(scene: &GltfScene) -> Vec<usize> {
    // Siblings that already form LOD groups keep their hand-made levels.
    let mut taken: std::collections::HashSet<(Option<usize>, String)> =
        std::collections::HashSet::new();
    for n in &scene.nodes {
        if has_lod_suffix(&n.name)
            && let Some(idx) = n.name.rfind('_')
        {
            taken.insert((n.parent, n.name[..idx].to_ascii_lowercase()));
        }
    }
    scene
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| {
            node.mesh
                .is_some_and(|m| scene.meshes.get(m).is_some_and(|p| !p.is_empty()))
                && !has_lod_suffix(&node.name)
                && !taken.contains(&(node.parent, node.name.to_ascii_lowercase()))
        })
        .map(|(i, _)| i)
        .collect()
}

/// Normals, tangents and optimisation of one mesh (no levels of detail).
pub fn process_mesh(mesh: &mut MeshData, p: &MeshProcessing) {
    let mut tangents = p.generate_tangents;
    match p.normals {
        NormalGeneration::Keep => {}
        NormalGeneration::Smooth { angle } => {
            smooth_normals(mesh, angle);
            tangents = true;
        }
        NormalGeneration::Flat => {
            mesh.generate_flat_normals();
            tangents = true;
        }
    }
    if tangents {
        mesh.generate_tangents();
    }
    if p.optimize {
        optimize(mesh);
    }
}

/// Rebuilds `mesh` from new vertices, where `sources[i]` is the old vertex new vertex `i`
/// came from (skin attributes and morph deltas follow it).
fn rebuild(mesh: &mut MeshData, vertices: Vec<Vertex>, sources: &[usize], indices: Vec<u32>) {
    if let Some(skin) = &mut mesh.skin {
        *skin = sources
            .iter()
            .map(|&i| skin.get(i).copied().unwrap_or_default())
            .collect();
    }
    for target in &mut mesh.morph_targets {
        target.positions = sources
            .iter()
            .map(|&i| target.positions.get(i).copied().unwrap_or_default())
            .collect();
        if !target.normals.is_empty() {
            target.normals = sources
                .iter()
                .map(|&i| target.normals.get(i).copied().unwrap_or_default())
                .collect();
        }
    }
    mesh.vertices = vertices;
    mesh.indices = indices;
}

/// The bit pattern of a position (exact welding: vertices split only by their attributes
/// share it).
fn position_key(p: [f32; 3]) -> [u32; 3] {
    // -0.0 and 0.0 are the same point.
    p.map(|c| if c == 0.0 { 0 } else { c.to_bits() })
}

/// Triangles with all indices in range, as vertex index triples.
fn triangles(mesh: &MeshData) -> Vec<[usize; 3]> {
    let n = mesh.vertices.len();
    mesh.indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| t.map(|i| i as usize))
        .filter(|t| t.iter().all(|&i| i < n))
        .collect()
}

/// Smooth vertex normals with a crease angle (degrees): each triangle corner averages the
/// angle-weighted normals of the triangles around its position whose facing is within
/// `angle` of its own triangle's, so edges sharper than the angle stay hard. Vertices split
/// by texture seams keep their own texture coordinates; corners that end up with the same
/// vertex and normal are shared again. Out-of-range triangles are dropped.
pub fn smooth_normals(mesh: &mut MeshData, angle: f32) {
    let angle = if angle.is_finite() {
        angle.clamp(0.0, 180.0)
    } else {
        60.0
    };
    let cos = angle.to_radians().cos() - 1e-5;
    let tris = triangles(mesh);
    let mut pos_ids: HashMap<[u32; 3], usize> = HashMap::new();
    let pos_of: Vec<usize> = mesh
        .vertices
        .iter()
        .map(|v| {
            let next = pos_ids.len();
            *pos_ids.entry(position_key(v.position)).or_insert(next)
        })
        .collect();
    // Triangles around each position with the corner angle they have there.
    let mut faces_at: Vec<Vec<(usize, f32)>> = vec![Vec::new(); pos_ids.len()];
    let mut unit_n = Vec::with_capacity(tris.len());
    for (f, t) in tris.iter().enumerate() {
        let p = t.map(|i| Vec3::from(mesh.vertices[i].position));
        let n = (p[1] - p[0]).cross(p[2] - p[0]);
        unit_n.push(if n.is_finite() {
            n.normalize_or_zero()
        } else {
            Vec3::ZERO
        });
        for k in 0..3 {
            let e1 = p[(k + 1) % 3] - p[k];
            let e2 = p[(k + 2) % 3] - p[k];
            let corner = e1.angle_between(e2);
            let corner = if corner.is_finite() { corner } else { 0.0 };
            let list = &mut faces_at[pos_of[t[k]]];
            if list.last().map(|e| e.0) != Some(f) {
                list.push((f, corner));
            }
        }
    }
    let mut vertices = Vec::with_capacity(mesh.vertices.len());
    let mut sources = Vec::with_capacity(mesh.vertices.len());
    let mut lookup: HashMap<(usize, [u32; 3]), u32> = HashMap::new();
    let mut indices = Vec::with_capacity(tris.len() * 3);
    for (f, t) in tris.iter().enumerate() {
        for &v in t {
            let mut sum = Vec3::ZERO;
            for &(g, corner) in &faces_at[pos_of[v]] {
                if g == f || unit_n[g].dot(unit_n[f]) >= cos {
                    sum += unit_n[g] * corner;
                }
            }
            let original = Vec3::from(mesh.vertices[v].normal);
            let n = sum.normalize_or(original.normalize_or(Vec3::Y));
            let key = (v, n.to_array().map(f32::to_bits));
            let index = *lookup.entry(key).or_insert_with(|| {
                let mut vertex = mesh.vertices[v];
                vertex.normal = n.to_array();
                vertices.push(vertex);
                sources.push(v);
                (vertices.len() - 1) as u32
            });
            indices.push(index);
        }
    }
    rebuild(mesh, vertices, &sources, indices);
}

/// Merges exactly identical vertices (every attribute, skin weights and morph deltas
/// included), drops triangles that repeat a vertex or index out of range, reorders the
/// triangles for a [`CACHE_SIZE`]-entry vertex cache and renumbers the vertices in the order
/// the triangles first use them (unused vertices are dropped).
pub fn optimize(mesh: &mut MeshData) {
    // 1. Weld identical vertices.
    let mut keys: HashMap<Vec<u32>, u32> = HashMap::new();
    let mut remap = Vec::with_capacity(mesh.vertices.len());
    let mut welded = Vec::new();
    let mut sources = Vec::new();
    for (i, v) in mesh.vertices.iter().enumerate() {
        let mut key: Vec<u32> =
            bytemuck::cast_slice::<Vertex, u32>(std::slice::from_ref(v)).to_vec();
        if let Some(skin) = &mesh.skin {
            let s = skin.get(i).copied().unwrap_or_default();
            key.extend(bytemuck::cast_slice::<SkinVertex, u32>(
                std::slice::from_ref(&s),
            ));
        }
        for t in &mesh.morph_targets {
            key.extend(
                t.positions
                    .get(i)
                    .into_iter()
                    .flatten()
                    .map(|c| c.to_bits()),
            );
            key.extend(t.normals.get(i).into_iter().flatten().map(|c| c.to_bits()));
        }
        let next = welded.len() as u32;
        let id = *keys.entry(key).or_insert_with(|| {
            welded.push(*v);
            sources.push(i);
            next
        });
        remap.push(id);
    }
    // 2. Valid, non-degenerate triangles.
    let tris: Vec<[u32; 3]> = triangles(mesh)
        .into_iter()
        .map(|t| t.map(|i| remap[i]))
        .filter(|t| t[0] != t[1] && t[1] != t[2] && t[0] != t[2])
        .collect();
    // 3. Vertex cache order.
    let order = cache_order(&tris, welded.len());
    // 4. Fetch order: vertices numbered by first use.
    let mut new_index = vec![u32::MAX; welded.len()];
    let mut vertices = Vec::with_capacity(welded.len());
    let mut final_sources = Vec::with_capacity(welded.len());
    let mut indices = Vec::with_capacity(tris.len() * 3);
    for &t in &order {
        for &v in &tris[t] {
            let v = v as usize;
            if new_index[v] == u32::MAX {
                new_index[v] = vertices.len() as u32;
                vertices.push(welded[v]);
                final_sources.push(sources[v]);
            }
            indices.push(new_index[v]);
        }
    }
    rebuild(mesh, vertices, &final_sources, indices);
}

/// Forsyth's vertex score: recently used vertices and vertices with few remaining
/// triangles score high.
fn vertex_score(cache_position: Option<usize>, valence: usize) -> f32 {
    if valence == 0 {
        return -1.0;
    }
    let mut score = match cache_position {
        Some(p) if p < 3 => 0.75,
        Some(p) => (1.0 - (p - 3) as f32 / (CACHE_SIZE - 3) as f32).powf(1.5),
        None => 0.0,
    };
    score += 2.0 / (valence as f32).sqrt();
    score
}

/// Triangle order for a [`CACHE_SIZE`]-entry LRU vertex cache (Tom Forsyth, "Linear-Speed
/// Vertex Cache Optimisation"). Deterministic: ties go to the lower triangle index.
fn cache_order(tris: &[[u32; 3]], vertex_count: usize) -> Vec<usize> {
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); vertex_count];
    for (t, tri) in tris.iter().enumerate() {
        for &v in tri {
            adjacency[v as usize].push(t);
        }
    }
    let mut cache_pos: Vec<Option<usize>> = vec![None; vertex_count];
    let mut score: Vec<f32> = adjacency
        .iter()
        .map(|a| vertex_score(None, a.len()))
        .collect();
    let mut tri_score: Vec<f32> = tris
        .iter()
        .map(|t| t.iter().map(|&v| score[v as usize]).sum())
        .collect();
    let mut emitted = vec![false; tris.len()];
    let mut order = Vec::with_capacity(tris.len());
    let mut cache: Vec<u32> = Vec::with_capacity(CACHE_SIZE + 3);
    let mut scan = 0usize;
    let mut best: Option<usize> = None;
    while order.len() < tris.len() {
        let t = match best.take() {
            Some(t) => t,
            None => {
                // No candidate in the cache: the next triangle not emitted yet.
                while scan < tris.len() && emitted[scan] {
                    scan += 1;
                }
                if scan >= tris.len() {
                    break;
                }
                scan
            }
        };
        emitted[t] = true;
        order.push(t);
        for &v in &tris[t] {
            let list = &mut adjacency[v as usize];
            if let Some(i) = list.iter().position(|&x| x == t) {
                list.swap_remove(i);
            }
            if let Some(i) = cache.iter().position(|&x| x == v) {
                cache.remove(i);
            }
            cache.insert(0, v);
        }
        let evicted: Vec<u32> = if cache.len() > CACHE_SIZE {
            cache.split_off(CACHE_SIZE)
        } else {
            Vec::new()
        };
        for &v in &evicted {
            cache_pos[v as usize] = None;
        }
        for (i, &v) in cache.iter().enumerate() {
            cache_pos[v as usize] = Some(i);
        }
        // Rescore the vertices whose cache position or valence changed, then their
        // triangles, and pick the best triangle touching the cache.
        let mut best_score = f32::NEG_INFINITY;
        for &v in cache.iter().chain(&evicted) {
            let v = v as usize;
            score[v] = vertex_score(cache_pos[v], adjacency[v].len());
        }
        for &v in cache.iter().chain(&evicted) {
            for &u in &adjacency[v as usize] {
                let s: f32 = tris[u].iter().map(|&x| score[x as usize]).sum();
                tri_score[u] = s;
                let better = match best {
                    None => true,
                    Some(b) => s > best_score || (s == best_score && u < b),
                };
                if cache_pos[v as usize].is_some() && better {
                    best = Some(u);
                    best_score = s;
                }
            }
        }
    }
    order
}

// ------------------------------------------------------------------------ simplification

/// How a position may move during simplification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Inside a smooth region: may collapse onto any neighbour.
    Interior,
    /// On a mesh border: only along border edges.
    Border,
    /// On an attribute seam (texture or normal discontinuity): only along seam edges.
    Seam,
    /// Non-manifold or on both a border and a seam: never moves.
    Locked,
}

/// A quadric (symmetric 4×4 error matrix) in double precision.
#[derive(Clone, Copy, Debug, Default)]
struct Quadric(DMat4);

impl Quadric {
    fn plane(n: DVec3, d: f64, weight: f64) -> Self {
        let p = DVec4::new(n.x, n.y, n.z, d);
        Self(DMat4::from_cols(p * p.x, p * p.y, p * p.z, p * p.w) * weight)
    }

    fn add(&mut self, o: &Self) {
        self.0 += o.0;
    }

    fn error(&self, p: DVec3) -> f64 {
        let v = DVec4::new(p.x, p.y, p.z, 1.0);
        v.dot(self.0 * v).max(0.0)
    }
}

/// A candidate collapse in the queue (smallest error first; ties by position index).
#[derive(Clone, Copy, Debug)]
struct Candidate {
    cost: f64,
    from: usize,
    to: usize,
    version: u32,
}

impl PartialEq for Candidate {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Candidate {}
impl PartialOrd for Candidate {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Candidate {
    fn cmp(&self, o: &Self) -> Ordering {
        // Reversed: BinaryHeap is a max-heap.
        o.cost
            .total_cmp(&self.cost)
            .then_with(|| o.from.cmp(&self.from))
            .then_with(|| o.to.cmp(&self.to))
    }
}

/// State of one simplification.
struct Simplifier {
    positions: Vec<DVec3>,
    /// Position of each vertex.
    pos_of: Vec<usize>,
    /// Vertices at each position.
    verts_at: Vec<Vec<usize>>,
    /// Triangles as vertex indices (`None` once collapsed away).
    tris: Vec<Option<[usize; 3]>>,
    /// Triangles around each position (may list dead or moved triangles; filtered on use).
    faces_at: Vec<Vec<usize>>,
    quadrics: Vec<Quadric>,
    kind: Vec<Kind>,
    /// Border and seam edges (position pairs, smaller first).
    special_edges: std::collections::HashSet<(usize, usize)>,
    /// Position removed by a collapse.
    removed: Vec<bool>,
    version: Vec<u32>,
    /// Vertex replacing each vertex (itself while alive).
    vertex_target: Vec<usize>,
}

fn edge(a: usize, b: usize) -> (usize, usize) {
    (a.min(b), a.max(b))
}

impl Simplifier {
    fn new(mesh: &MeshData) -> Self {
        let mut pos_ids: HashMap<[u32; 3], usize> = HashMap::new();
        let mut positions = Vec::new();
        let pos_of: Vec<usize> = mesh
            .vertices
            .iter()
            .map(|v| {
                let next = positions.len();
                *pos_ids.entry(position_key(v.position)).or_insert_with(|| {
                    positions.push(Vec3::from(v.position).as_dvec3());
                    next
                })
            })
            .collect();
        let mut verts_at = vec![Vec::new(); positions.len()];
        for (v, &p) in pos_of.iter().enumerate() {
            verts_at[p].push(v);
        }
        let tris: Vec<Option<[usize; 3]>> = triangles(mesh)
            .into_iter()
            .filter(|t| {
                let p = t.map(|v| pos_of[v]);
                p[0] != p[1] && p[1] != p[2] && p[0] != p[2]
            })
            .map(Some)
            .collect();
        let mut faces_at = vec![Vec::new(); positions.len()];
        let mut quadrics = vec![Quadric::default(); positions.len()];
        // Edge (positions) -> the triangles using it with their vertex pair.
        let mut edges: HashMap<(usize, usize), Vec<(usize, (usize, usize))>> = HashMap::new();
        for (f, t) in tris.iter().enumerate() {
            let Some(t) = t else { continue };
            let p = t.map(|v| pos_of[v]);
            let [a, b, c] = p.map(|i| positions[i]);
            let n = (b - a).cross(c - a);
            let area = n.length();
            if area > 0.0 && area.is_finite() {
                let n = n / area;
                let q = Quadric::plane(n, -n.dot(a), area);
                for &i in &p {
                    quadrics[i].add(&q);
                }
            }
            for k in 0..3 {
                faces_at[p[k]].push(f);
                let (va, vb) = (t[k], t[(k + 1) % 3]);
                let (pa, pb) = (pos_of[va], pos_of[vb]);
                let pair = if pa < pb { (va, vb) } else { (vb, va) };
                edges.entry(edge(pa, pb)).or_default().push((f, pair));
            }
        }
        let mut kind = vec![Kind::Interior; positions.len()];
        let mut special_edges = std::collections::HashSet::new();
        let mut border = vec![false; positions.len()];
        let mut seam = vec![false; positions.len()];
        let mut locked = vec![false; positions.len()];
        let mut sorted: Vec<_> = edges.into_iter().collect();
        sorted.sort_by_key(|(e, _)| *e);
        for ((pa, pb), uses) in sorted {
            match uses.len() {
                1 => {
                    border[pa] = true;
                    border[pb] = true;
                    special_edges.insert((pa, pb));
                    // Keep the border in place: a plane through the edge, perpendicular to
                    // the face, weighted strongly.
                    let f = uses[0].0;
                    if let Some(t) = tris[f] {
                        let p = t.map(|v| positions[pos_of[v]]);
                        let fn_ = (p[1] - p[0]).cross(p[2] - p[0]);
                        let e = positions[pb] - positions[pa];
                        let n = e.cross(fn_).normalize_or_zero();
                        let len2 = e.length_squared();
                        if n != DVec3::ZERO {
                            let q = Quadric::plane(n, -n.dot(positions[pa]), len2 * 10.0);
                            quadrics[pa].add(&q);
                            quadrics[pb].add(&q);
                        }
                    }
                }
                2 => {
                    if uses[0].1 != uses[1].1 {
                        seam[pa] = true;
                        seam[pb] = true;
                        special_edges.insert((pa, pb));
                    }
                }
                _ => {
                    locked[pa] = true;
                    locked[pb] = true;
                }
            }
        }
        for i in 0..positions.len() {
            kind[i] = if locked[i] || (border[i] && seam[i]) {
                Kind::Locked
            } else if border[i] {
                Kind::Border
            } else if seam[i] {
                Kind::Seam
            } else {
                Kind::Interior
            };
        }
        let n = positions.len();
        Self {
            positions,
            pos_of,
            verts_at,
            tris,
            faces_at,
            quadrics,
            kind,
            special_edges,
            removed: vec![false; n],
            version: vec![0; n],
            vertex_target: (0..mesh.vertices.len()).collect(),
        }
    }

    /// Live triangles around position `p`.
    ///
    /// The lists never hold a triangle twice (a collapse moves onto `to` only triangles
    /// that did not touch it: those that did become degenerate and die), and a live
    /// triangle in the list of `p` always touches `p` (only collapsing `p` itself moves its
    /// corners away, and that clears the list), so filtering out dead triangles suffices.
    fn faces(&self, p: usize) -> impl Iterator<Item = usize> + '_ {
        self.faces_at[p]
            .iter()
            .copied()
            .filter(|&f| self.tris[f].is_some())
    }

    /// Positions sharing a live triangle with `p`.
    fn neighbours(&self, p: usize) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .faces(p)
            .filter_map(|f| self.tris[f])
            .flat_map(|t| t.map(|v| self.pos_of[v]))
            .filter(|&q| q != p)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    fn allowed(&self, from: usize, to: usize) -> bool {
        match self.kind[from] {
            Kind::Interior => true,
            Kind::Locked => false,
            Kind::Border | Kind::Seam => self.special_edges.contains(&edge(from, to)),
        }
    }

    /// The cheapest allowed collapse of `from`, if any.
    fn best(&self, from: usize) -> Option<Candidate> {
        if self.removed[from] || self.kind[from] == Kind::Locked {
            return None;
        }
        let mut best: Option<Candidate> = None;
        for to in self.neighbours(from) {
            if !self.allowed(from, to) {
                continue;
            }
            let mut q = self.quadrics[from];
            q.add(&self.quadrics[to]);
            let cost = q.error(self.positions[to]);
            if best.is_none_or(|b| cost < b.cost) {
                best = Some(Candidate {
                    cost,
                    from,
                    to,
                    version: self.version[from],
                });
            }
        }
        best
    }

    /// Whether moving `from` onto `to` keeps the surface manifold and no triangle flips.
    fn valid(&self, from: usize, to: usize) -> bool {
        // Link condition: the shared neighbours are exactly the triangles' third corners.
        let a = self.neighbours(from);
        let b = self.neighbours(to);
        let common = a.iter().filter(|x| b.binary_search(x).is_ok()).count();
        let shared = self
            .faces(from)
            .filter(|&f| self.tris[f].is_some_and(|t| t.iter().any(|&v| self.pos_of[v] == to)))
            .count();
        if common != shared {
            return false;
        }
        let target = self.positions[to];
        for f in self.faces(from) {
            let Some(t) = self.tris[f] else { continue };
            let p = t.map(|v| self.pos_of[v]);
            if p.contains(&to) {
                continue;
            }
            let old = p.map(|i| self.positions[i]);
            let new = p.map(|i| if i == from { target } else { self.positions[i] });
            let n_old = (old[1] - old[0]).cross(old[2] - old[0]);
            let n_new = (new[1] - new[0]).cross(new[2] - new[0]);
            let (lo, ln) = (n_old.length(), n_new.length());
            if ln <= 1e-12 * lo.max(1e-30) || n_old.dot(n_new) < 0.2 * lo * ln {
                return false;
            }
        }
        true
    }

    /// The vertex at position `to` that vertex `v` (at the collapsing position) becomes: one
    /// sharing a triangle with it, else the one with the nearest texture coordinate.
    fn vertex_target(&self, v: usize, to: usize, mesh: &MeshData) -> usize {
        let from = self.pos_of[v];
        for f in self.faces(from) {
            if let Some(t) = self.tris[f]
                && t.contains(&v)
                && let Some(&w) = t.iter().find(|&&w| self.pos_of[w] == to)
            {
                return w;
            }
        }
        let uv = glam::Vec2::from(mesh.vertices[v].uv);
        self.verts_at[to]
            .iter()
            .copied()
            .min_by(|&a, &b| {
                let da = glam::Vec2::from(mesh.vertices[a].uv).distance_squared(uv);
                let db = glam::Vec2::from(mesh.vertices[b].uv).distance_squared(uv);
                da.total_cmp(&db).then(a.cmp(&b))
            })
            .unwrap_or(v)
    }

    /// Collapses `from` onto `to`. Returns the number of triangles removed.
    fn collapse(&mut self, from: usize, to: usize, mesh: &MeshData) -> usize {
        let moved: Vec<(usize, usize)> = self.verts_at[from]
            .iter()
            .map(|&v| (v, self.vertex_target(v, to, mesh)))
            .collect();
        let mut removed = 0;
        let mut dead_at = Vec::new();
        let faces: Vec<usize> = self.faces(from).collect();
        for f in faces {
            let Some(mut t) = self.tris[f] else { continue };
            for v in &mut t {
                if let Some(&(_, w)) = moved.iter().find(|(m, _)| m == v) {
                    *v = w;
                }
            }
            let p = t.map(|v| self.pos_of[v]);
            if p[0] == p[1] || p[1] == p[2] || p[0] == p[2] {
                self.tris[f] = None;
                removed += 1;
                dead_at.extend(p);
            } else {
                self.tris[f] = Some(t);
                self.faces_at[to].push(f);
            }
        }
        for (v, w) in moved {
            self.vertex_target[v] = w;
        }
        // Keep the lists of the positions that lost triangles short.
        dead_at.sort_unstable();
        dead_at.dedup();
        for q in dead_at {
            if q != from {
                let tris = &self.tris;
                self.faces_at[q].retain(|&f| tris[f].is_some());
            }
        }
        let q = self.quadrics[from];
        self.quadrics[to].add(&q);
        self.removed[from] = true;
        self.faces_at[from].clear();
        self.verts_at[from].clear();
        removed
    }
}

/// A simplified copy of `mesh` with at most about `target_triangles` triangles (see the
/// module docs). Stops early when no collapse is left that keeps the surface intact, so
/// the result may have more triangles than asked for. Surviving vertices keep all their
/// attributes; unused ones are dropped.
#[must_use]
pub fn simplify(mesh: &MeshData, target_triangles: usize) -> MeshData {
    let mut s = Simplifier::new(mesh);
    let mut live = s.tris.iter().flatten().count();
    let mut heap: BinaryHeap<Candidate> =
        (0..s.positions.len()).filter_map(|p| s.best(p)).collect();
    while live > target_triangles {
        let Some(c) = heap.pop() else { break };
        if s.removed[c.from] || s.removed[c.to] || c.version != s.version[c.from] {
            continue;
        }
        if !s.valid(c.from, c.to) {
            // Try this position's next option later (its quadric grows as neighbours
            // collapse into it, so the same edge may become valid).
            s.version[c.from] = s.version[c.from].wrapping_add(1);
            continue;
        }
        live -= s.collapse(c.from, c.to, mesh);
        let mut touched = s.neighbours(c.to);
        touched.push(c.to);
        for p in touched {
            s.version[p] = s.version[p].wrapping_add(1);
            if let Some(next) = s.best(p) {
                heap.push(next);
            }
        }
    }
    // Compact: surviving vertices in their original order.
    let mut used = vec![false; mesh.vertices.len()];
    for t in s.tris.iter().flatten() {
        for &v in t {
            used[v] = true;
        }
    }
    let mut new_index = vec![u32::MAX; mesh.vertices.len()];
    let mut vertices = Vec::new();
    let mut sources = Vec::new();
    for (v, &u) in used.iter().enumerate() {
        if u {
            new_index[v] = vertices.len() as u32;
            vertices.push(mesh.vertices[v]);
            sources.push(v);
        }
    }
    let indices: Vec<u32> = s
        .tris
        .iter()
        .flatten()
        .flat_map(|t| t.map(|v| new_index[v]))
        .collect();
    let mut out = mesh.clone();
    rebuild(&mut out, vertices, &sources, indices);
    out
}

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec2};

    use super::*;
    use crate::gltf_import::GltfScene;
    use crate::mesh::MorphTarget;

    /// A flat grid of `n × n` quads on XZ (welded, one UV island).
    fn grid(n: u32) -> MeshData {
        MeshData::plane(Vec2::splat(2.0), n)
    }

    #[test]
    fn smoothing_keeps_hard_edges_above_the_angle() {
        // A cube with split (flat) normals: at 60° the 90° edges stay hard.
        let mut cube = MeshData::cube(1.0);
        smooth_normals(&mut cube, 60.0);
        for v in &cube.vertices {
            let n = Vec3::from(v.normal);
            assert!(
                [Vec3::X, Vec3::Y, Vec3::Z]
                    .iter()
                    .any(|a| n.abs().dot(*a) > 0.999),
                "{n}"
            );
        }
        // At 180° every corner averages its three faces.
        let mut round = MeshData::cube(1.0);
        smooth_normals(&mut round, 180.0);
        for v in &round.vertices {
            let n = Vec3::from(v.normal);
            let expect = Vec3::from(v.position).normalize();
            assert!(n.dot(expect) > 0.999, "{n} vs {expect}");
        }
        // UV seams survive: the 24 vertices keep their own texture coordinates.
        assert_eq!(round.vertices.len(), 24);
        round.validate().unwrap();
    }

    #[test]
    fn smoothing_carries_skin_and_morph_data() {
        let mut mesh = MeshData::cube(1.0);
        let n = mesh.vertices.len();
        mesh.skin = Some((0..n).map(|i| SkinVertex::single(i as u16)).collect());
        mesh.morph_targets = vec![MorphTarget {
            positions: (0..n).map(|i| [i as f32, 0.0, 0.0]).collect(),
            normals: Vec::new(),
        }];
        let before: Vec<([f32; 3], u16)> = mesh
            .vertices
            .iter()
            .zip(mesh.skin.as_ref().unwrap())
            .map(|(v, s)| (v.position, s.joints[0]))
            .collect();
        smooth_normals(&mut mesh, 30.0);
        mesh.validate().unwrap();
        let skin = mesh.skin.as_ref().unwrap();
        for (i, v) in mesh.vertices.iter().enumerate() {
            let j = skin[i].joints[0];
            assert!(before.contains(&(v.position, j)));
            assert_eq!(mesh.morph_targets[0].positions[i][0], f32::from(j));
        }
    }

    #[test]
    fn optimizing_welds_and_reorders_without_changing_the_surface() {
        // Unwelded sphere: every triangle owns its vertices.
        let mut sphere = MeshData::uv_sphere(1.0, 16, 12);
        let tris_before = sphere.triangle_count();
        let mut corners: Vec<[[u32; 3]; 3]> = triangles(&sphere)
            .into_iter()
            .map(|t| t.map(|v| position_key(sphere.vertices[v].position)))
            .collect();
        let mut unwelded = MeshData::new(
            sphere
                .indices
                .iter()
                .map(|&i| sphere.vertices[i as usize])
                .collect(),
            (0..sphere.indices.len() as u32).collect(),
        );
        // A degenerate triangle and an out-of-range one are dropped.
        unwelded.indices.extend([0, 0, 1, 0, 1, 999_999]);
        optimize(&mut unwelded);
        unwelded.validate().unwrap();
        assert_eq!(unwelded.triangle_count(), tris_before);
        assert!(unwelded.vertices.len() <= sphere.vertices.len());
        let mut after: Vec<[[u32; 3]; 3]> = triangles(&unwelded)
            .into_iter()
            .map(|t| t.map(|v| position_key(unwelded.vertices[v].position)))
            .collect();
        // Same triangles (as rotations of their corners) in another order.
        let canon = |t: &mut [[u32; 3]; 3]| {
            let i = (0..3).min_by_key(|&i| t[i]).unwrap_or(0);
            t.rotate_left(i);
        };
        corners.iter_mut().for_each(canon);
        after.iter_mut().for_each(canon);
        corners.sort();
        after.sort();
        assert_eq!(corners, after);
        // Vertices are numbered in first-use order.
        let mut seen = 0u32;
        for &i in &unwelded.indices {
            assert!(i <= seen);
            if i == seen {
                seen += 1;
            }
        }
        // Optimised order touches the cache better than the original scan order.
        sphere.indices.reverse();
        let acmr = |m: &MeshData| {
            let mut cache: Vec<u32> = Vec::new();
            let mut misses = 0;
            for &i in &m.indices {
                if !cache.contains(&i) {
                    misses += 1;
                    cache.insert(0, i);
                    cache.truncate(16);
                }
            }
            misses as f32 / m.triangle_count() as f32
        };
        let mut shuffled = sphere.clone();
        // Interleave far-apart triangles to ruin locality.
        let t = triangles(&shuffled);
        let half = t.len() / 2;
        shuffled.indices = (0..half)
            .flat_map(|i| [t[i], t[i + half]])
            .flat_map(|tri| tri.map(|v| v as u32))
            .collect();
        let bad = acmr(&shuffled);
        optimize(&mut shuffled);
        assert!(acmr(&shuffled) < bad, "{} < {bad}", acmr(&shuffled));
        assert!(acmr(&shuffled) < 1.0);
    }

    #[test]
    fn simplification_reaches_the_target_and_keeps_the_shape() {
        let sphere = MeshData::uv_sphere(1.0, 48, 32);
        let full = sphere.triangle_count();
        let half = simplify(&sphere, full / 2);
        half.validate().unwrap();
        assert!(
            half.triangle_count() <= full / 2 + 2,
            "{}",
            half.triangle_count()
        );
        assert!(half.triangle_count() > full / 4);
        // Surviving vertices are original vertices (positions untouched): still on the
        // sphere.
        for v in &half.vertices {
            assert!((Vec3::from(v.position).length() - 1.0).abs() < 1e-4);
            assert!(sphere.vertices.contains(v));
        }
        // Bounds barely change.
        let (a, b) = (sphere.aabb().unwrap(), half.aabb().unwrap());
        assert!((a.size() - b.size()).abs().max_element() < 0.1);
        // No triangle flipped: every face still points outwards.
        for t in triangles(&half) {
            let [p0, p1, p2] = t.map(|v| Vec3::from(half.vertices[v].position));
            let n = (p1 - p0).cross(p2 - p0);
            assert!(n.dot(p0 + p1 + p2) > 0.0);
        }
        let quarter = simplify(&half, full / 8);
        assert!(quarter.triangle_count() < half.triangle_count());
    }

    #[test]
    fn flat_regions_collapse_and_borders_stay() {
        let plane = grid(16);
        let small = simplify(&plane, 2);
        small.validate().unwrap();
        assert!(small.triangle_count() < plane.triangle_count() / 4);
        // The outline is kept: the corners survive and the area is the same.
        let area = |m: &MeshData| -> f32 {
            triangles(m)
                .into_iter()
                .map(|t| {
                    let [a, b, c] = t.map(|v| Vec3::from(m.vertices[v].position));
                    (b - a).cross(c - a).length() * 0.5
                })
                .sum()
        };
        assert!(
            (area(&small) - area(&plane)).abs() < 1e-3,
            "{}",
            area(&small)
        );
        for c in [[-1.0, 0.0, -1.0], [1.0, 0.0, 1.0]] {
            assert!(small.vertices.iter().any(|v| v.position == c), "{c:?}");
        }
    }

    #[test]
    fn simplification_handles_degenerate_input() {
        assert_eq!(simplify(&MeshData::default(), 0).triangle_count(), 0);
        let mut bad = grid(2);
        bad.indices.extend([0, 0, 0, 1, 2, 1000]);
        let out = simplify(&bad, 1);
        out.validate().unwrap();
        let cube = MeshData::cube(1.0);
        // A cube's hard edges are seams: it keeps its shape however low the target.
        let c = simplify(&cube, 1);
        c.validate().unwrap();
        assert_eq!(c.aabb().unwrap().size(), Vec3::ONE);
    }

    fn scene_with(mesh: MeshData, names: &[&str]) -> GltfScene {
        let mut scene = GltfScene {
            meshes: vec![vec![GltfPrimitive {
                mesh,
                material: Some(0),
            }]],
            ..GltfScene::default()
        };
        for (i, name) in names.iter().enumerate() {
            scene.nodes.push(GltfNode {
                name: (*name).to_string(),
                parent: None,
                translation: Vec3::new(i as f32, 0.0, 0.0),
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                mesh: Some(0),
                skin: None,
                weights: Vec::new(),
                visible: true,
                physics: None,
            });
        }
        scene
    }

    #[test]
    fn lod_nodes_are_appended_after_the_originals() {
        let mut scene = scene_with(MeshData::uv_sphere(1.0, 24, 16), &["Rock", "Rock2"]);
        let p = MeshProcessing {
            lod_count: 2,
            optimize: true,
            ..MeshProcessing::default()
        };
        let mut layout = scene.clone();
        process_scene(&mut scene, &p);
        let names: Vec<&str> = scene.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Rock",
                "Rock2",
                "Rock_LOD1",
                "Rock2_LOD1",
                "Rock_LOD2",
                "Rock2_LOD2"
            ]
        );
        // The shared mesh is simplified once; each level halves the triangles.
        assert_eq!(scene.meshes.len(), 3);
        let tris = |m: usize| scene.meshes[m][0].mesh.triangle_count();
        assert!(tris(1) < tris(0) && tris(2) < tris(1));
        assert_eq!(scene.nodes[2].mesh, Some(1));
        assert_eq!(scene.nodes[3].mesh, Some(1));
        assert_eq!(scene.nodes[5].mesh, Some(2));
        assert_eq!(scene.nodes[4].translation, scene.nodes[0].translation);
        assert_eq!(scene.meshes[1][0].material, Some(0));
        // The layout-only pass builds the same nodes without geometry.
        process_scene(&mut layout, &p.layout_only());
        let layout_names: Vec<&str> = layout.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(layout_names, names);
        assert_eq!(layout.meshes.len(), 1);
    }

    #[test]
    fn hand_made_lods_are_kept() {
        let mut scene = scene_with(MeshData::cube(1.0), &["Crate", "Crate_LOD1", "Barrel_LOD0"]);
        process_scene(
            &mut scene,
            &MeshProcessing {
                lod_count: 1,
                ..MeshProcessing::default()
            },
        );
        let names: Vec<&str> = scene.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Crate", "Crate_LOD1", "Barrel_LOD0"]);
    }

    fn names(scene: &GltfScene) -> Vec<String> {
        scene.nodes.iter().map(|n| n.name.clone()).collect()
    }

    fn lods(count: u32) -> MeshProcessing {
        MeshProcessing {
            lod_count: count,
            ..MeshProcessing::default()
        }
    }

    /// Placed instances store generated levels by node index: changing the level count
    /// may only add or drop levels at the end, never move the remaining ones.
    #[test]
    fn generated_node_indices_do_not_depend_on_the_level_count() {
        let mut base = scene_with(MeshData::uv_sphere(1.0, 12, 8), &["A", "B"]);
        base.meshes.push(base.meshes[0].clone());
        base.nodes[1].mesh = Some(1);
        let layouts: Vec<Vec<String>> = (0..=MAX_LOD_LEVELS)
            .map(|count| {
                let mut s = base.clone();
                process_scene(&mut s, &lods(count));
                names(&s)
            })
            .collect();
        let longest = &layouts[MAX_LOD_LEVELS as usize];
        for layout in &layouts {
            assert_eq!(
                layout[..],
                longest[..layout.len()],
                "a prefix of the longest"
            );
        }
        assert_eq!(layouts[1], ["A", "B", "A_LOD1", "B_LOD1"]);
        assert_eq!(layouts[2][4..], ["A_LOD2", "B_LOD2"]);
    }

    /// A layout-only parse (entities, clips, physics) and a full parse (the GPU model)
    /// produce the same nodes for every option combination, including meshes too big to
    /// simplify.
    #[test]
    fn layout_and_full_parses_agree() {
        let shape = |s: &GltfScene| {
            s.nodes
                .iter()
                .map(|n| (n.name.clone(), n.parent, n.mesh.is_some()))
                .collect::<Vec<_>>()
        };
        let mut small = scene_with(MeshData::uv_sphere(1.0, 12, 8), &["Rock", "Crate", "Rock"]);
        small.nodes.push(GltfNode {
            name: "Crate_LOD1".into(),
            ..small.nodes[1].clone()
        });
        let normals = [
            NormalGeneration::Keep,
            NormalGeneration::Smooth { angle: 60.0 },
            NormalGeneration::Flat,
        ];
        for count in 0..=MAX_LOD_LEVELS + 1 {
            for optimize in [false, true] {
                for generate_tangents in [false, true] {
                    for normals in normals {
                        let p = MeshProcessing {
                            normals,
                            generate_tangents,
                            optimize,
                            lod_count: count,
                            lod_reduction: 0.3,
                            build_geometry: true,
                        };
                        let mut full = small.clone();
                        process_scene(&mut full, &p);
                        let mut layout = small.clone();
                        process_scene(&mut layout, &p.layout_only());
                        assert_eq!(shape(&full), shape(&layout), "{p:?}");
                        let levels = count.min(MAX_LOD_LEVELS) as usize;
                        // Crate has hand-made levels; both Rocks get generated ones.
                        assert_eq!(full.nodes.len(), 4 + 2 * levels, "{p:?}");
                    }
                }
            }
        }

        let n = ((MAX_SIMPLIFY_TRIANGLES / 2) as f32).sqrt().ceil() as u32 + 1;
        let big = MeshData::plane(Vec2::splat(2.0), n);
        assert!(big.triangle_count() > MAX_SIMPLIFY_TRIANGLES);
        let mut base = scene_with(MeshData::plane(Vec2::splat(2.0), 6), &["Rock"]);
        base.meshes.push(vec![GltfPrimitive {
            mesh: big,
            material: None,
        }]);
        base.nodes.insert(
            0,
            GltfNode {
                name: "Terrain".into(),
                mesh: Some(1),
                ..base.nodes[0].clone()
            },
        );
        for count in [1, 3] {
            let mut full = base.clone();
            process_scene(&mut full, &lods(count));
            let mut layout = base.clone();
            process_scene(&mut layout, &lods(count).layout_only());
            assert_eq!(shape(&full), shape(&layout));
            assert_eq!(full.nodes.len(), 2 + 2 * count as usize);
            assert!(
                full.warnings.iter().any(|w| w.contains("Terrain")),
                "the big mesh is reported: {:?}",
                full.warnings
            );
            // The big mesh's levels reuse it; the small one's are simplified.
            assert_eq!(full.nodes[2].name, "Terrain_LOD1");
            assert_eq!(full.nodes[2].mesh, Some(1));
            assert_eq!(full.meshes.len(), 2 + count as usize);
        }
    }

    /// Siblings with the same name get levels in the same order, so the runtime can pair
    /// the k-th `Crate` with the k-th `Crate_LOD1`.
    #[test]
    fn same_named_siblings_get_levels_in_document_order() {
        let mut s = scene_with(MeshData::cube(1.0), &["Crate", "Crate"]);
        s.meshes.push(vec![GltfPrimitive {
            mesh: MeshData::uv_sphere(1.0, 12, 8),
            material: None,
        }]);
        s.nodes[1].mesh = Some(1);
        process_scene(&mut s, &lods(1));
        assert_eq!(names(&s), ["Crate", "Crate", "Crate_LOD1", "Crate_LOD1"]);
        let tris = |node: usize| {
            s.meshes[s.nodes[node].mesh.unwrap()][0]
                .mesh
                .triangle_count()
        };
        assert!(tris(2) <= MeshData::cube(1.0).triangle_count());
        assert!(
            tris(3) > MeshData::cube(1.0).triangle_count(),
            "the sphere's level"
        );
    }

    #[test]
    fn processing_regenerates_normals_and_tangents() {
        let mut mesh = MeshData::uv_sphere(1.0, 8, 6);
        for v in &mut mesh.vertices {
            v.normal = [0.0, 1.0, 0.0];
            v.tangent = [0.0; 4];
        }
        let mut scene = scene_with(mesh, &["Ball"]);
        process_scene(
            &mut scene,
            &MeshProcessing {
                normals: NormalGeneration::Smooth { angle: 80.0 },
                ..MeshProcessing::default()
            },
        );
        let m = &scene.meshes[0][0].mesh;
        m.validate().unwrap();
        for v in &m.vertices {
            let n = Vec3::from(v.normal);
            assert!(n.dot(Vec3::from(v.position).normalize()) > 0.9);
            assert!(Vec3::from_slice(&v.tangent[..3]).length() > 0.99);
        }
        let mut flat = scene_with(MeshData::uv_sphere(1.0, 8, 6), &["Ball"]);
        process_scene(
            &mut flat,
            &MeshProcessing {
                normals: NormalGeneration::Flat,
                ..MeshProcessing::default()
            },
        );
        let m = &flat.meshes[0][0].mesh;
        assert_eq!(m.vertices.len(), m.indices.len());
        assert!(MeshProcessing::default().is_identity());
    }
}
