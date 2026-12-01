//! glTF 2.0 / GLB parsing into CPU-side scene data.
//!
//! External resources (buffers and images referenced by relative URIs) are resolved through a
//! caller-supplied loader so shipped games can read them from a packed asset bundle. Data URIs
//! (`data:...;base64,`) are decoded internally. All malformed input is reported as
//! [`RenderError::Gltf`] (or [`RenderError::ImageDecode`] for broken textures); nothing panics.

use std::collections::HashMap;

use glam::{Quat, Vec2, Vec3, Vec4};

use crate::error::RenderError;
use crate::frame::AlphaMode;
use crate::image_data::{Rgba8Image, decode_base64, decode_rgba8_limited};
use crate::mesh::{MeshData, Vertex};

/// Upper bound (1 GiB) on the memory a single import may allocate: external/data-URI buffers, decoded
/// textures and mesh data together. Imports that would exceed it fail with
/// [`RenderError::LimitExceeded`] before allocating, so a tiny malicious file cannot exhaust
/// memory (e.g. a sparse accessor claiming a billion vertices).
pub const MAX_IMPORT_BYTES: u64 = 1 << 30;
/// Largest accepted glTF texture edge in pixels.
pub const MAX_TEXTURE_DIMENSION: u32 = 8192;

/// Tracks the remaining import memory budget.
#[derive(Debug)]
struct Budget {
    remaining: u64,
}

impl Budget {
    fn charge(&mut self, bytes: u64, what: &str) -> Result<(), RenderError> {
        if bytes > self.remaining {
            return Err(RenderError::LimitExceeded(format!(
                "{what} needs {bytes} bytes, exceeding the glTF import budget of \
                 {MAX_IMPORT_BYTES} bytes ({} left)",
                self.remaining
            )));
        }
        self.remaining -= bytes;
        Ok(())
    }
}

/// Material as described in the glTF file. Texture references index into
/// [`GltfScene::textures`].
#[derive(Clone, Debug, PartialEq)]
pub struct GltfMaterial {
    /// Material name (may be empty).
    pub name: String,
    /// Linear base color factor.
    pub base_color: Vec4,
    /// Metallic factor.
    pub metallic: f32,
    /// Roughness factor.
    pub roughness: f32,
    /// Linear emissive factor.
    pub emissive: Vec3,
    /// `KHR_materials_emissive_strength` (1.0 when absent).
    pub emissive_strength: f32,
    /// Normal map scale.
    pub normal_scale: f32,
    /// Occlusion strength.
    pub occlusion_strength: f32,
    /// Base color texture (sRGB).
    pub base_color_texture: Option<usize>,
    /// Metallic-roughness texture (linear).
    pub metallic_roughness_texture: Option<usize>,
    /// Normal texture (linear).
    pub normal_texture: Option<usize>,
    /// Occlusion texture (linear).
    pub occlusion_texture: Option<usize>,
    /// Emissive texture (sRGB).
    pub emissive_texture: Option<usize>,
    /// Double sided flag.
    pub double_sided: bool,
    /// `alphaMode` (`MASK` keeps `alphaCutoff`, default 0.5).
    pub alpha_mode: AlphaMode,
}

impl Default for GltfMaterial {
    fn default() -> Self {
        // glTF's default material: white, fully metallic, fully rough.
        Self {
            name: String::new(),
            base_color: Vec4::ONE,
            metallic: 1.0,
            roughness: 1.0,
            emissive: Vec3::ZERO,
            emissive_strength: 1.0,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
            double_sided: false,
            alpha_mode: AlphaMode::Opaque,
        }
    }
}

/// A decoded texture image plus the color space it must be sampled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GltfTexture {
    /// Decoded pixels.
    pub image: Rgba8Image,
    /// `true` for color data (base color, emissive), `false` for linear data.
    pub srgb: bool,
}

/// One triangle-list primitive.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfPrimitive {
    /// Vertex/index data (normals and tangents always present).
    pub mesh: MeshData,
    /// Index into [`GltfScene::materials`], `None` for the glTF default material.
    pub material: Option<usize>,
}

/// One node of the hierarchy.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfNode {
    /// Node name (falls back to `node{index}`).
    pub name: String,
    /// Index of the parent node, `None` for roots.
    pub parent: Option<usize>,
    /// Local translation.
    pub translation: Vec3,
    /// Local rotation.
    pub rotation: Quat,
    /// Local scale.
    pub scale: Vec3,
    /// Index into [`GltfScene::meshes`].
    pub mesh: Option<usize>,
}

/// Fully parsed glTF document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GltfScene {
    /// Nodes in document order.
    pub nodes: Vec<GltfNode>,
    /// Meshes; each is a list of primitives.
    pub meshes: Vec<Vec<GltfPrimitive>>,
    /// Materials in document order.
    pub materials: Vec<GltfMaterial>,
    /// Decoded textures referenced by materials. A glTF image used both as color and as data
    /// appears twice (once per color space).
    pub textures: Vec<GltfTexture>,
}

/// Parses a `.gltf` (JSON) or `.glb` document.
///
/// `loader` receives the percent-decoded relative URI of every external buffer or image and
/// returns its bytes, or `None` when unavailable (which fails the import).
///
/// Allocations are bounded by [`MAX_IMPORT_BYTES`] and texture edges by
/// [`MAX_TEXTURE_DIMENSION`]; exceeding either fails with [`RenderError::LimitExceeded`].
pub fn parse_gltf(
    bytes: &[u8],
    loader: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<GltfScene, RenderError> {
    parse_gltf_with_budget(bytes, loader, MAX_IMPORT_BYTES)
}

/// [`parse_gltf`] with an explicit memory budget in bytes.
pub(crate) fn parse_gltf_with_budget(
    bytes: &[u8],
    loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    budget_bytes: u64,
) -> Result<GltfScene, RenderError> {
    let gltf = gltf::Gltf::from_slice(bytes)?;
    let document = &gltf.document;
    let mut budget = Budget {
        remaining: budget_bytes,
    };
    let blob = gltf.blob.as_deref();
    let (store, sources) = load_buffers(document, blob, loader, &mut budget)?;
    let buffers: Vec<&[u8]> = sources
        .iter()
        .map(|source| match source {
            BufferSource::Blob => blob.unwrap_or_default(),
            BufferSource::Owned(i) => store[*i].as_slice(),
        })
        .collect();
    let buffer_data = |buffer: gltf::Buffer<'_>| buffers.get(buffer.index()).copied();

    // Textures: decoded lazily per (image, color space) pair actually referenced.
    let mut textures: Vec<GltfTexture> = Vec::new();
    let mut texture_slots: HashMap<(usize, bool), usize> = HashMap::new();
    let mut texture_index = |texture: gltf::Texture<'_>,
                             srgb: bool,
                             tex_coord: u32|
     -> Result<Option<usize>, RenderError> {
        if tex_coord != 0 {
            log::warn!("glTF texture uses TEXCOORD_{tex_coord}; only set 0 is supported");
        }
        let image = texture.source();
        let key = (image.index(), srgb);
        if let Some(&slot) = texture_slots.get(&key) {
            return Ok(Some(slot));
        }
        let decoded = load_image(&image, &buffers, loader, &mut budget)?;
        textures.push(GltfTexture {
            image: decoded,
            srgb,
        });
        texture_slots.insert(key, textures.len() - 1);
        Ok(Some(textures.len() - 1))
    };

    let mut materials = Vec::new();
    for material in document.materials() {
        let pbr = material.pbr_metallic_roughness();
        let mut m = GltfMaterial {
            name: material.name().unwrap_or_default().to_owned(),
            base_color: finite_vec4(pbr.base_color_factor(), Vec4::ONE)
                .clamp(Vec4::ZERO, Vec4::ONE),
            metallic: finite_unit(pbr.metallic_factor(), 1.0),
            roughness: finite_unit(pbr.roughness_factor(), 1.0),
            emissive: sanitize_color(Vec3::from(material.emissive_factor())),
            emissive_strength: material
                .emissive_strength()
                .filter(|s| s.is_finite())
                .map_or(1.0, |s| s.clamp(0.0, MAX_HALF)),
            double_sided: material.double_sided(),
            ..GltfMaterial::default()
        };
        m.alpha_mode = match material.alpha_mode() {
            gltf::material::AlphaMode::Opaque => AlphaMode::Opaque,
            gltf::material::AlphaMode::Blend => AlphaMode::Blend,
            gltf::material::AlphaMode::Mask => AlphaMode::Mask(
                material
                    .alpha_cutoff()
                    .filter(|c| c.is_finite())
                    .map_or(AlphaMode::DEFAULT_CUTOFF, |c| c.clamp(0.0, 1.0)),
            ),
        };
        if let Some(info) = pbr.base_color_texture() {
            m.base_color_texture = texture_index(info.texture(), true, info.tex_coord())?;
        }
        if let Some(info) = pbr.metallic_roughness_texture() {
            m.metallic_roughness_texture = texture_index(info.texture(), false, info.tex_coord())?;
        }
        if let Some(normal) = material.normal_texture() {
            m.normal_scale = if normal.scale().is_finite() {
                normal.scale()
            } else {
                1.0
            };
            m.normal_texture = texture_index(normal.texture(), false, normal.tex_coord())?;
        }
        if let Some(occlusion) = material.occlusion_texture() {
            m.occlusion_strength = finite_unit(occlusion.strength(), 1.0);
            m.occlusion_texture = texture_index(occlusion.texture(), false, occlusion.tex_coord())?;
        }
        if let Some(info) = material.emissive_texture() {
            m.emissive_texture = texture_index(info.texture(), true, info.tex_coord())?;
        }
        materials.push(m);
    }

    let mut meshes = Vec::new();
    for mesh in document.meshes() {
        let mut primitives = Vec::new();
        for (p_index, primitive) in mesh.primitives().enumerate() {
            let label = format!(
                "mesh '{}' primitive {p_index}",
                mesh.name().unwrap_or_default()
            );
            if let Some(data) = read_primitive(&primitive, &buffer_data, &label, &mut budget)? {
                primitives.push(GltfPrimitive {
                    mesh: data,
                    material: primitive.material().index(),
                });
            }
        }
        meshes.push(primitives);
    }

    let nodes = read_nodes(document)?;
    Ok(GltfScene {
        nodes,
        meshes,
        materials,
        textures,
    })
}

fn finite_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

/// Largest finite half-float value; radiance beyond it becomes infinity in HDR targets.
const MAX_HALF: f32 = 65504.0;

/// Replaces non-finite components with 0 and clamps to `[0, 1]` (glTF color factor range).
fn sanitize_color(c: Vec3) -> Vec3 {
    let f = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    Vec3::new(f(c.x), f(c.y), f(c.z))
}

fn finite_vec4(v: [f32; 4], fallback: Vec4) -> Vec4 {
    let v = Vec4::from(v);
    if v.is_finite() { v } else { fallback }
}

/// Decodes `%XX` escapes of a URI reference.
fn percent_decode(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Resolves a URI to bytes: data URIs are decoded, anything else goes through the loader.
fn resolve_uri(
    uri: &str,
    loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    what: &str,
) -> Result<Vec<u8>, RenderError> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let Some((_, payload)) = rest.split_once(";base64,") else {
            return Err(RenderError::Gltf(format!(
                "{what}: only base64 data URIs are supported"
            )));
        };
        return decode_base64(payload);
    }
    if uri.contains("://") || uri.starts_with("file:") {
        return Err(RenderError::Gltf(format!(
            "{what}: absolute URI '{uri}' is not supported (use relative paths)"
        )));
    }
    let path = percent_decode(uri);
    loader(&path).ok_or_else(|| RenderError::Gltf(format!("{what}: '{path}' could not be loaded")))
}

/// Where a glTF buffer's bytes live.
#[derive(Clone, Copy, Debug)]
enum BufferSource {
    /// The GLB `BIN` chunk (borrowed, only valid for buffer 0).
    Blob,
    /// Index into the owned storage (external or data-URI buffers, deduplicated by URI).
    Owned(usize),
}

fn load_buffers(
    document: &gltf::Document,
    blob: Option<&[u8]>,
    loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    budget: &mut Budget,
) -> Result<(Vec<Vec<u8>>, Vec<BufferSource>), RenderError> {
    let mut store: Vec<Vec<u8>> = Vec::new();
    let mut by_uri: HashMap<&str, usize> = HashMap::new();
    let mut sources = Vec::new();
    for buffer in document.buffers() {
        let what = format!("buffer {}", buffer.index());
        let (source, len) = match buffer.source() {
            gltf::buffer::Source::Bin => {
                if buffer.index() != 0 {
                    return Err(RenderError::Gltf(format!(
                        "{what}: only buffer 0 may reference the GLB BIN chunk"
                    )));
                }
                let blob =
                    blob.ok_or_else(|| RenderError::Gltf(format!("{what}: GLB has no BIN chunk")))?;
                (BufferSource::Blob, blob.len())
            }
            gltf::buffer::Source::Uri(uri) => {
                let index = match by_uri.get(uri) {
                    Some(&index) => index,
                    None => {
                        let data = resolve_uri(uri, loader, &what)?;
                        budget.charge(data.len() as u64, &what)?;
                        store.push(data);
                        by_uri.insert(uri, store.len() - 1);
                        store.len() - 1
                    }
                };
                (BufferSource::Owned(index), store[index].len())
            }
        };
        if len < buffer.length() {
            return Err(RenderError::Gltf(format!(
                "{what}: expected {} bytes, got {len}",
                buffer.length()
            )));
        }
        sources.push(source);
    }
    Ok((store, sources))
}

fn load_image(
    image: &gltf::Image<'_>,
    buffers: &[&[u8]],
    loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    budget: &mut Budget,
) -> Result<Rgba8Image, RenderError> {
    let what = format!("image {}", image.index());
    let owned;
    let (bytes, mime): (&[u8], Option<&str>) = match image.source() {
        gltf::image::Source::View { view, mime_type } => {
            let buffer = buffers
                .get(view.buffer().index())
                .ok_or_else(|| RenderError::Gltf(format!("{what}: missing buffer")))?;
            let start = view.offset();
            let end = start
                .checked_add(view.length())
                .ok_or_else(|| RenderError::Gltf(format!("{what}: view overflows")))?;
            let slice = buffer
                .get(start..end)
                .ok_or_else(|| RenderError::Gltf(format!("{what}: view out of bounds")))?;
            (slice, Some(mime_type))
        }
        gltf::image::Source::Uri { uri, mime_type } => {
            owned = resolve_uri(uri, loader, &what)?;
            budget.charge(owned.len() as u64, &what)?;
            (owned.as_slice(), mime_type)
        }
    };
    let image = decode_rgba8_limited(bytes, mime, MAX_TEXTURE_DIMENSION, budget.remaining)
        .map_err(|e| match e {
            RenderError::ImageDecode(msg) => RenderError::ImageDecode(format!("{what}: {msg}")),
            RenderError::LimitExceeded(msg) => RenderError::LimitExceeded(format!("{what}: {msg}")),
            other => other,
        })?;
    budget.charge(image.pixels.len() as u64, &what)?;
    Ok(image)
}

fn read_primitive<'a, 's, F>(
    primitive: &'a gltf::Primitive<'a>,
    buffer_data: &F,
    label: &str,
    budget: &mut Budget,
) -> Result<Option<MeshData>, RenderError>
where
    F: Clone + Fn(gltf::Buffer<'a>) -> Option<&'s [u8]>,
{
    use gltf::mesh::Mode;
    let mode = primitive.mode();
    if !matches!(
        mode,
        Mode::Triangles | Mode::TriangleStrip | Mode::TriangleFan
    ) {
        log::warn!("{label}: primitive mode {mode:?} is not supported; skipped");
        return Ok(None);
    }
    // Validate accessor counts and charge the memory budget *before* reading anything:
    // accessors without a buffer view (or sparse ones) may claim huge counts for free.
    let Some(position_accessor) = primitive.get(&gltf::Semantic::Positions) else {
        log::warn!("{label}: no POSITION attribute; skipped");
        return Ok(None);
    };
    let count = position_accessor.count();
    for (semantic, name) in [
        (gltf::Semantic::Normals, "NORMAL"),
        (gltf::Semantic::TexCoords(0), "TEXCOORD_0"),
        (gltf::Semantic::Tangents, "TANGENT"),
    ] {
        if let Some(accessor) = primitive.get(&semantic)
            && accessor.count() != count
        {
            return Err(RenderError::Gltf(format!(
                "{label}: {name} has {} elements but POSITION has {count}",
                accessor.count()
            )));
        }
    }
    let index_count = primitive.indices().map_or(count, |a| a.count()) as u64;
    let vertex_size = size_of::<Vertex>() as u64;
    // Raw attribute arrays + interleaved vertices, raw + triangulated indices, and the
    // unwelded copy made when flat normals must be generated.
    let mut needed = count as u64 * (12 + 12 + 8 + 16 + vertex_size) + index_count * 4 * 4;
    if primitive.get(&gltf::Semantic::Normals).is_none() {
        needed += index_count * 3 * vertex_size;
    }
    budget.charge(needed, label)?;

    let reader = primitive.reader(buffer_data.clone());
    let Some(positions) = reader.read_positions() else {
        log::warn!("{label}: no POSITION attribute; skipped");
        return Ok(None);
    };
    let positions: Vec<[f32; 3]> = positions.collect();
    if positions.len() != count {
        return Err(RenderError::Gltf(format!(
            "{label}: POSITION accessor data is truncated ({} of {count})",
            positions.len()
        )));
    }
    if positions.iter().flatten().any(|c| !c.is_finite()) {
        return Err(RenderError::Gltf(format!(
            "{label}: POSITION contains non-finite values"
        )));
    }
    let check_len = |name: &str, len: usize| -> Result<(), RenderError> {
        if len == count {
            Ok(())
        } else {
            Err(RenderError::Gltf(format!(
                "{label}: {name} has {len} elements but POSITION has {count}"
            )))
        }
    };
    let normals: Option<Vec<[f32; 3]>> = reader.read_normals().map(Iterator::collect);
    if let Some(n) = &normals {
        check_len("NORMAL", n.len())?;
    }
    let uvs: Option<Vec<[f32; 2]>> = reader.read_tex_coords(0).map(|t| t.into_f32().collect());
    if let Some(t) = &uvs {
        check_len("TEXCOORD_0", t.len())?;
    }
    let tangents: Option<Vec<[f32; 4]>> = reader.read_tangents().map(Iterator::collect);
    if let Some(t) = &tangents {
        check_len("TANGENT", t.len())?;
    }

    let raw_indices: Vec<u32> = match reader.read_indices() {
        Some(indices) => {
            let idx: Vec<u32> = indices.into_u32().collect();
            let expected = primitive.indices().map_or(0, |a| a.count());
            if idx.len() != expected {
                return Err(RenderError::Gltf(format!(
                    "{label}: index accessor data is truncated ({} of {expected})",
                    idx.len()
                )));
            }
            idx
        }
        None => (0..u32::try_from(count)
            .map_err(|_| RenderError::Gltf(format!("{label}: too many vertices ({count})")))?)
            .collect(),
    };
    if let Some(bad) = raw_indices.iter().find(|&&i| i as usize >= count) {
        return Err(RenderError::Gltf(format!(
            "{label}: index {bad} out of range for {count} vertices"
        )));
    }
    let indices = triangulate(mode, &raw_indices);

    let vertices: Vec<Vertex> = (0..count)
        .map(|i| {
            let normal = normals
                .as_ref()
                .map_or(Vec3::Y, |n| Vec3::from(n[i]).normalize_or(Vec3::Y));
            let uv = uvs.as_ref().map_or(Vec2::ZERO, |t| Vec2::from(t[i]));
            let uv = if uv.is_finite() { uv } else { Vec2::ZERO };
            Vertex::new(Vec3::from(positions[i]), normal, uv)
        })
        .collect();
    let mut mesh = MeshData::new(vertices, indices);
    let tangents_valid = tangents.as_ref().is_some_and(|t| {
        t.iter()
            .all(|t| t.iter().all(|c| c.is_finite()) && Vec3::from_slice(&t[..3]).length() > 1e-6)
    });
    if normals.is_none() {
        // glTF: "When normals are not specified, client implementations MUST calculate flat
        // normals". Provided tangents no longer match the unwelded vertices.
        mesh.generate_flat_normals();
        mesh.generate_tangents();
    } else if let (true, Some(t)) = (tangents_valid, tangents) {
        for (v, t) in mesh.vertices.iter_mut().zip(t) {
            let n = Vec3::from(v.normal);
            let tan = Vec3::from_slice(&t[..3]);
            let ortho = (tan - n * n.dot(tan)).normalize_or(tan.normalize());
            v.tangent = [
                ortho.x,
                ortho.y,
                ortho.z,
                if t[3] < 0.0 { -1.0 } else { 1.0 },
            ];
        }
    } else {
        mesh.generate_tangents();
    }
    mesh.validate()
        .map_err(|e| RenderError::Gltf(format!("{label}: {e}")))?;
    Ok(Some(mesh))
}

/// Converts strips and fans into triangle lists.
fn triangulate(mode: gltf::mesh::Mode, idx: &[u32]) -> Vec<u32> {
    use gltf::mesh::Mode;
    match mode {
        Mode::TriangleStrip => {
            let mut out = Vec::with_capacity(idx.len().saturating_sub(2) * 3);
            for i in 0..idx.len().saturating_sub(2) {
                if i % 2 == 0 {
                    out.extend_from_slice(&[idx[i], idx[i + 1], idx[i + 2]]);
                } else {
                    out.extend_from_slice(&[idx[i + 1], idx[i], idx[i + 2]]);
                }
            }
            out
        }
        Mode::TriangleFan => {
            let mut out = Vec::with_capacity(idx.len().saturating_sub(2) * 3);
            for i in 1..idx.len().saturating_sub(1) {
                out.extend_from_slice(&[idx[0], idx[i], idx[i + 1]]);
            }
            out
        }
        _ => {
            let whole = idx.len() - idx.len() % 3;
            idx[..whole].to_vec()
        }
    }
}

/// Finds a node on a cycle of the parent graph in `O(n)` (white/grey/black marking).
pub(crate) fn find_parent_cycle(parents: &[Option<usize>]) -> Option<usize> {
    const WHITE: u8 = 0;
    const GREY: u8 = 1;
    const BLACK: u8 = 2;
    let mut state = vec![WHITE; parents.len()];
    let mut path = Vec::new();
    for start in 0..parents.len() {
        let mut current = Some(start);
        while let Some(n) = current.filter(|&n| n < parents.len()) {
            match state[n] {
                BLACK => break,
                GREY => return Some(n),
                _ => {
                    state[n] = GREY;
                    path.push(n);
                    current = parents[n];
                }
            }
        }
        for n in path.drain(..) {
            state[n] = BLACK;
        }
    }
    None
}

fn read_nodes(document: &gltf::Document) -> Result<Vec<GltfNode>, RenderError> {
    let count = document.nodes().len();
    let mut parents: Vec<Option<usize>> = vec![None; count];
    for node in document.nodes() {
        for child in node.children() {
            let c = child.index();
            if c == node.index() {
                return Err(RenderError::Gltf(format!(
                    "node {c} lists itself as a child"
                )));
            }
            if parents[c].is_some() {
                return Err(RenderError::Gltf(format!("node {c} has multiple parents")));
            }
            parents[c] = Some(node.index());
        }
    }
    if let Some(n) = find_parent_cycle(&parents) {
        return Err(RenderError::Gltf(format!(
            "node hierarchy contains a cycle through node {n}"
        )));
    }
    let mut nodes = Vec::with_capacity(count);
    for node in document.nodes() {
        let (t, r, s) = node.transform().decomposed();
        let translation = Vec3::from(t);
        let rotation = Quat::from_array(r);
        let scale = Vec3::from(s);
        let rotation = if rotation.is_finite() && rotation.length_squared() > 1e-12 {
            rotation.normalize()
        } else {
            Quat::IDENTITY
        };
        nodes.push(GltfNode {
            name: node
                .name()
                .map_or_else(|| format!("node{}", node.index()), str::to_owned),
            parent: parents[node.index()],
            translation: if translation.is_finite() {
                translation
            } else {
                Vec3::ZERO
            },
            rotation,
            scale: if scale.is_finite() { scale } else { Vec3::ONE },
            mesh: node.mesh().map(|m| m.index()),
        });
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes};

    fn no_loader(_: &str) -> Option<Vec<u8>> {
        None
    }

    fn checker_png(size: u32) -> Vec<u8> {
        let mut pixels = Vec::new();
        for y in 0..size {
            for x in 0..size {
                let on = (x + y) % 2 == 0;
                pixels.extend_from_slice(if on {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 0, 255, 255]
                });
            }
        }
        crate::glb::encode_png(size, size, &pixels).unwrap()
    }

    fn sample_scene() -> GlbBuilder {
        let mut b = GlbBuilder::new();
        let tex = b.add_png_image(checker_png(4));
        let normal_tex = b.add_png_image(checker_png(2));
        let mat = b.add_material(GlbMaterial {
            name: "Painted".into(),
            base_color: [0.5, 0.25, 1.0, 1.0],
            metallic: 0.2,
            roughness: 0.7,
            emissive: [1.0, 0.5, 0.0],
            emissive_strength: Some(4.0),
            base_color_texture: Some(tex),
            metallic_roughness_texture: Some(tex),
            normal_texture: Some(normal_tex),
            emissive_texture: Some(tex),
            double_sided: true,
            ..GlbMaterial::default()
        });
        let cube = b.add_mesh(
            "Cube",
            &[(
                &MeshData::cube(1.0),
                Some(mat),
                PrimitiveAttributes::default(),
            )],
        );
        let two = b.add_mesh(
            "TwoParts",
            &[
                (
                    &MeshData::uv_sphere(0.5, 8, 4),
                    None,
                    PrimitiveAttributes::default(),
                ),
                (
                    &MeshData::plane(Vec2::ONE, 1),
                    Some(mat),
                    PrimitiveAttributes::default(),
                ),
            ],
        );
        let child = b.add_node(GlbNode {
            name: "Child".into(),
            mesh: Some(two),
            translation: [0.0, 2.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [2.0, 2.0, 2.0],
            children: vec![],
        });
        let root = b.add_node(GlbNode {
            name: "Root".into(),
            mesh: Some(cube),
            translation: [1.0, 0.0, 0.0],
            children: vec![child],
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![root]);
        b
    }

    #[test]
    fn imports_hierarchy_materials_and_meshes() {
        let glb = sample_scene().to_glb().unwrap();
        let scene = parse_gltf(&glb, &no_loader).unwrap();
        assert_eq!(scene.nodes.len(), 2);
        let child = &scene.nodes[0];
        let root = &scene.nodes[1];
        assert_eq!(child.name, "Child");
        assert_eq!(child.parent, Some(1));
        assert_eq!(root.parent, None);
        assert_eq!(child.translation, Vec3::new(0.0, 2.0, 0.0));
        assert_eq!(child.scale, Vec3::splat(2.0));
        assert_eq!(root.translation, Vec3::X);

        assert_eq!(scene.meshes.len(), 2);
        assert_eq!(scene.meshes[0].len(), 1);
        assert_eq!(scene.meshes[1].len(), 2, "multiple primitives per mesh");
        assert_eq!(scene.meshes[0][0].mesh.vertices.len(), 24);
        assert_eq!(scene.meshes[0][0].mesh.indices.len(), 36);
        assert_eq!(scene.meshes[1][0].material, None);
        assert_eq!(scene.meshes[1][1].material, Some(0));

        let m = &scene.materials[0];
        assert_eq!(m.name, "Painted");
        assert_eq!(m.base_color, Vec4::new(0.5, 0.25, 1.0, 1.0));
        assert!((m.metallic - 0.2).abs() < 1e-6 && (m.roughness - 0.7).abs() < 1e-6);
        assert_eq!(m.emissive, Vec3::new(1.0, 0.5, 0.0));
        assert_eq!(m.emissive_strength, 4.0);
        assert!(m.double_sided);
        // Image 0 is used as sRGB (base color, emissive) and linear (metallic-roughness).
        let bc = m.base_color_texture.unwrap();
        let mr = m.metallic_roughness_texture.unwrap();
        assert_eq!(m.emissive_texture, Some(bc));
        assert_ne!(bc, mr);
        assert!(scene.textures[bc].srgb);
        assert!(!scene.textures[mr].srgb);
        assert!(!scene.textures[m.normal_texture.unwrap()].srgb);
        assert_eq!(scene.textures.len(), 3);
        assert_eq!(scene.textures[bc].image.width, 4);
        assert_eq!(&scene.textures[bc].image.pixels[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn missing_normals_generate_flat_normals_and_tangents() {
        let mut b = GlbBuilder::new();
        let mesh = b.add_mesh(
            "NoNormals",
            &[(
                &MeshData::uv_sphere(1.0, 8, 4),
                None,
                PrimitiveAttributes {
                    normals: false,
                    tangents: false,
                    uvs: true,
                    indices: true,
                },
            )],
        );
        let node = b.add_node(GlbNode {
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![node]);
        let scene = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap();
        let data = &scene.meshes[0][0].mesh;
        assert_eq!(
            data.vertices.len(),
            data.indices.len(),
            "flat shading unwelds"
        );
        for tri in data.indices.as_chunks::<3>().0 {
            let v: Vec<&Vertex> = tri.iter().map(|&i| &data.vertices[i as usize]).collect();
            let p: Vec<Vec3> = v.iter().map(|v| Vec3::from(v.position)).collect();
            let face = (p[1] - p[0]).cross(p[2] - p[0]);
            if face.length() < 1e-8 {
                continue;
            }
            for vert in &v {
                let n = Vec3::from(vert.normal);
                assert!((n.length() - 1.0).abs() < 1e-4);
                assert!(
                    n.dot(face.normalize()) > 0.999,
                    "flat normal equals face normal"
                );
                let t = Vec3::from_slice(&vert.tangent[..3]);
                assert!(t.dot(n).abs() < 1e-4);
            }
        }
        // The node got the default name.
        assert_eq!(scene.nodes[0].name, "node0");
    }

    #[test]
    fn non_indexed_and_no_uv_primitives() {
        let mut b = GlbBuilder::new();
        let mesh = b.add_mesh(
            "Soup",
            &[(
                &MeshData::cube(1.0),
                None,
                PrimitiveAttributes {
                    normals: true,
                    tangents: false,
                    uvs: false,
                    indices: false,
                },
            )],
        );
        b.add_node(GlbNode {
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        let scene = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap();
        let data = &scene.meshes[0][0].mesh;
        assert_eq!(data.indices.len(), 36);
        data.validate().unwrap();
        assert!(data.vertices.iter().all(|v| v.uv == [0.0, 0.0]));
    }

    #[test]
    fn provided_tangents_are_kept() {
        let mut b = GlbBuilder::new();
        let mut cube = MeshData::cube(1.0);
        for v in &mut cube.vertices {
            v.tangent[3] = -1.0;
        }
        let mesh = b.add_mesh(
            "T",
            &[(
                &cube,
                None,
                PrimitiveAttributes {
                    tangents: true,
                    ..PrimitiveAttributes::default()
                },
            )],
        );
        b.add_node(GlbNode {
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        let scene = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap();
        assert!(
            scene.meshes[0][0]
                .mesh
                .vertices
                .iter()
                .all(|v| v.tangent[3] == -1.0)
        );
    }

    #[test]
    fn external_buffers_and_images_resolve_through_loader() {
        let (json, bin) = sample_scene()
            .to_gltf_external("models/scene%20data.bin")
            .unwrap();
        let requested = std::cell::RefCell::new(Vec::new());
        let loader = |uri: &str| {
            requested.borrow_mut().push(uri.to_owned());
            (uri == "models/scene data.bin").then(|| bin.clone())
        };
        let scene = parse_gltf(&json, &loader).unwrap();
        assert_eq!(scene.meshes.len(), 2);
        assert_eq!(requested.borrow().as_slice(), ["models/scene data.bin"]);

        let err = parse_gltf(&json, &no_loader).unwrap_err();
        assert!(matches!(err, RenderError::Gltf(_)), "{err}");
        assert!(err.to_string().contains("scene data.bin"));
    }

    #[test]
    fn data_uri_buffers() {
        let json = sample_scene().to_gltf_data_uri().unwrap();
        let scene = parse_gltf(&json, &no_loader).unwrap();
        assert_eq!(scene.textures.len(), 3);
    }

    #[test]
    fn corrupt_documents_are_errors() {
        let glb = sample_scene().to_glb().unwrap();
        // Truncated GLB.
        assert!(parse_gltf(&glb[..glb.len() / 2], &no_loader).is_err());
        assert!(parse_gltf(&glb[..10], &no_loader).is_err());
        // Garbage.
        assert!(parse_gltf(b"not a gltf file at all", &no_loader).is_err());
        assert!(parse_gltf(&[], &no_loader).is_err());
        // Valid JSON, invalid glTF (accessor references a missing buffer view).
        let bad = br#"{"asset":{"version":"2.0"},"accessors":[{"bufferView":5,"componentType":5126,"count":3,"type":"VEC3"}]}"#;
        assert!(parse_gltf(bad, &no_loader).is_err());
        // Buffer declared larger than the data provided.
        let short = br#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":64,"uri":"data:application/octet-stream;base64,AAAA"}]}"#;
        assert!(matches!(
            parse_gltf(short, &no_loader),
            Err(RenderError::Gltf(_))
        ));
        // Corrupt base64.
        let b64 = br#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":3,"uri":"data:application/octet-stream;base64,A!AA"}]}"#;
        assert!(parse_gltf(b64, &no_loader).is_err());
        // Absolute URIs are rejected.
        let abs = br#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":3,"uri":"http://example.com/x.bin"}]}"#;
        assert!(parse_gltf(abs, &no_loader).is_err());
    }

    #[test]
    fn out_of_range_indices_are_errors() {
        let mut b = GlbBuilder::new();
        let mut mesh = MeshData::cube(1.0);
        mesh.indices[5] = 1000;
        // Bypass the builder's validation to write a deliberately broken file.
        let m = b.add_mesh_unchecked("Broken", &[(&mesh, None, PrimitiveAttributes::default())]);
        b.add_node(GlbNode {
            mesh: Some(m),
            ..GlbNode::default()
        });
        let err = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap_err();
        assert!(err.to_string().contains("out of range"), "{err}");
    }

    #[test]
    fn corrupt_texture_is_an_error() {
        let mut b = GlbBuilder::new();
        let tex = b.add_png_image(b"\x89PNG\r\n\x1a\nthis is not really a png".to_vec());
        let mat = b.add_material(GlbMaterial {
            base_color_texture: Some(tex),
            ..GlbMaterial::default()
        });
        let m = b.add_mesh(
            "M",
            &[(
                &MeshData::cube(1.0),
                Some(mat),
                PrimitiveAttributes::default(),
            )],
        );
        b.add_node(GlbNode {
            mesh: Some(m),
            ..GlbNode::default()
        });
        let err = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap_err();
        assert!(matches!(err, RenderError::ImageDecode(_)), "{err}");
    }

    #[test]
    fn hierarchy_cycles_are_errors() {
        let json = br#"{"asset":{"version":"2.0"},"nodes":[{"children":[1]},{"children":[0]}]}"#;
        let err = parse_gltf(json, &no_loader).unwrap_err();
        assert!(matches!(err, RenderError::Gltf(_)));
        let json = br#"{"asset":{"version":"2.0"},"nodes":[{"children":[2]},{"children":[2]},{}]}"#;
        assert!(parse_gltf(json, &no_loader).is_err());
        let json = br#"{"asset":{"version":"2.0"},"nodes":[{"children":[0]}]}"#;
        assert!(parse_gltf(json, &no_loader).is_err());
    }

    #[test]
    fn strips_and_fans_are_triangulated() {
        use gltf::mesh::Mode;
        assert_eq!(
            triangulate(Mode::TriangleStrip, &[0, 1, 2, 3]),
            vec![0, 1, 2, 2, 1, 3]
        );
        assert_eq!(
            triangulate(Mode::TriangleFan, &[0, 1, 2, 3]),
            vec![0, 1, 2, 0, 2, 3]
        );
        assert_eq!(triangulate(Mode::Triangles, &[0, 1, 2, 3]), vec![0, 1, 2]);
        assert!(triangulate(Mode::TriangleStrip, &[0, 1]).is_empty());
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b.png"), "a b.png");
        assert_eq!(percent_decode("plain.bin"), "plain.bin");
        assert_eq!(percent_decode("bad%zz"), "bad%zz");
        assert_eq!(percent_decode("end%2"), "end%2");
        assert_eq!(percent_decode("%41%42"), "AB");
    }

    fn glb_from_json(json: &str, bin: Option<Vec<u8>>) -> Vec<u8> {
        gltf::Glb {
            header: gltf::binary::Header {
                magic: *b"glTF",
                version: 2,
                length: 0,
            },
            json: std::borrow::Cow::Owned(json.as_bytes().to_vec()),
            bin: bin.map(std::borrow::Cow::Owned),
        }
        .to_vec()
        .unwrap()
    }

    #[test]
    fn sparse_accessor_with_huge_count_is_rejected_before_allocating() {
        // 16 zero bytes: a u32 sparse index (0) followed by one VEC3 value.
        let json = r#"{"asset":{"version":"2.0"},
            "buffers":[{"byteLength":16,"uri":"data:application/octet-stream;base64,AAAAAAAAAAAAAAAAAAAAAA=="}],
            "bufferViews":[{"buffer":0,"byteLength":4},{"buffer":0,"byteOffset":4,"byteLength":12}],
            "accessors":[{"componentType":5126,"count":1000000000,"type":"VEC3","min":[0,0,0],"max":[0,0,0],
                "sparse":{"count":1,"indices":{"bufferView":0,"componentType":5125},"values":{"bufferView":1}}}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}]}"#;
        let start = std::time::Instant::now();
        let err = parse_gltf(json.as_bytes(), &no_loader).unwrap_err();
        assert!(matches!(err, RenderError::LimitExceeded(_)), "{err}");
        assert!(start.elapsed().as_secs() < 2);

        // Without any buffer view or sparse block the document is invalid: a clean error.
        let json = r#"{"asset":{"version":"2.0"},
            "accessors":[{"componentType":5126,"count":2000000000,"type":"VEC3","min":[0,0,0],"max":[0,0,0]}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}]}"#;
        assert!(parse_gltf(json.as_bytes(), &no_loader).is_err());
    }

    #[test]
    fn small_sparse_accessor_is_read() {
        // Sparse indices [1, 2] (u32) then values (1,0,0) and (0,1,0) over a zero base.
        let mut bytes = Vec::new();
        for i in [1u32, 2] {
            bytes.extend_from_slice(&i.to_le_bytes());
        }
        for v in [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},
            "buffers":[{{"byteLength":{len},"uri":"data:application/octet-stream;base64,{b64}"}}],
            "bufferViews":[{{"buffer":0,"byteLength":8}},{{"buffer":0,"byteOffset":8,"byteLength":24}}],
            "accessors":[{{"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0],
                "sparse":{{"count":2,"indices":{{"bufferView":0,"componentType":5125}},"values":{{"bufferView":1}}}}}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}]}}"#,
            len = bytes.len(),
            b64 = crate::glb::encode_base64(&bytes)
        );
        let scene = parse_gltf(json.as_bytes(), &no_loader).unwrap();
        let mesh = &scene.meshes[0][0].mesh;
        assert_eq!(mesh.vertices.len(), 3, "flat normals over one triangle");
        assert_eq!(mesh.vertices[1].position, [1.0, 0.0, 0.0]);
        assert_eq!(mesh.vertices[2].position, [0.0, 1.0, 0.0]);
        assert_eq!(mesh.vertices[0].normal, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn only_buffer_zero_may_use_the_bin_chunk() {
        let buffers: Vec<String> = (0..100).map(|_| r#"{"byteLength":4}"#.to_owned()).collect();
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{}]}}"#,
            buffers.join(",")
        );
        let err = parse_gltf(&glb_from_json(&json, Some(vec![0; 4])), &no_loader).unwrap_err();
        assert!(err.to_string().contains("only buffer 0"), "{err}");
        // A single BIN buffer is fine.
        let json = r#"{"asset":{"version":"2.0"},"buffers":[{"byteLength":4}]}"#;
        assert!(parse_gltf(&glb_from_json(json, Some(vec![0; 4])), &no_loader).is_ok());
    }

    #[test]
    fn repeated_buffer_uris_are_loaded_once() {
        let (json, bin) = sample_scene().to_gltf_external("shared.bin").unwrap();
        // Point 50 buffers at the same file.
        let text = String::from_utf8(json).unwrap();
        let buffer = text[text.find(r#""buffers":["#).unwrap() + 11..]
            .split(']')
            .next()
            .unwrap()
            .to_owned();
        let many = vec![buffer.clone(); 50].join(",");
        let text = text.replacen(
            &format!(r#""buffers":[{buffer}]"#),
            &format!(r#""buffers":[{many}]"#),
            1,
        );
        let calls = std::cell::Cell::new(0);
        let loader = |uri: &str| {
            calls.set(calls.get() + 1);
            (uri == "shared.bin").then(|| bin.clone())
        };
        let scene = parse_gltf(text.as_bytes(), &loader).unwrap();
        assert_eq!(scene.meshes.len(), 2);
        assert_eq!(calls.get(), 1, "the shared buffer is fetched once");
    }

    #[test]
    fn decoded_textures_count_against_the_budget() {
        let png = crate::glb::encode_png(1024, 1024, &vec![128; 1024 * 1024 * 4]).unwrap();
        let mut b = GlbBuilder::new();
        let images: Vec<usize> = (0..4).map(|_| b.add_png_image(png.clone())).collect();
        for &image in &images {
            let mat = b.add_material(GlbMaterial {
                base_color_texture: Some(image),
                ..GlbMaterial::default()
            });
            let m = b.add_mesh(
                "M",
                &[(
                    &MeshData::cube(1.0),
                    Some(mat),
                    PrimitiveAttributes::default(),
                )],
            );
            b.add_node(GlbNode {
                mesh: Some(m),
                ..GlbNode::default()
            });
        }
        let glb = b.to_glb().unwrap();
        // 4 MiB per decoded texture: 10 MiB fits two, the third fails.
        let err = parse_gltf_with_budget(&glb, &no_loader, 10 << 20).unwrap_err();
        assert!(matches!(err, RenderError::LimitExceeded(_)), "{err}");
        assert_eq!(
            parse_gltf_with_budget(&glb, &no_loader, 64 << 20)
                .unwrap()
                .textures
                .len(),
            4
        );
    }

    #[test]
    fn oversized_textures_are_rejected() {
        let png = crate::glb::encode_png(
            MAX_TEXTURE_DIMENSION + 1,
            1,
            &vec![0; (MAX_TEXTURE_DIMENSION as usize + 1) * 4],
        )
        .unwrap();
        let mut b = GlbBuilder::new();
        let tex = b.add_png_image(png);
        let mat = b.add_material(GlbMaterial {
            base_color_texture: Some(tex),
            ..GlbMaterial::default()
        });
        let m = b.add_mesh(
            "M",
            &[(
                &MeshData::cube(1.0),
                Some(mat),
                PrimitiveAttributes::default(),
            )],
        );
        b.add_node(GlbNode {
            mesh: Some(m),
            ..GlbNode::default()
        });
        let err = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap_err();
        assert!(matches!(err, RenderError::LimitExceeded(_)), "{err}");
    }

    fn chain_json(count: usize, reversed: bool) -> String {
        let nodes: Vec<String> = (0..count)
            .map(|i| {
                let child = if reversed {
                    i.checked_sub(1)
                } else {
                    (i + 1 < count).then_some(i + 1)
                };
                match child {
                    Some(c) => format!(r#"{{"children":[{c}],"translation":[1,0,0]}}"#),
                    None => r#"{"translation":[1,0,0]}"#.to_owned(),
                }
            })
            .collect();
        format!(
            r#"{{"asset":{{"version":"2.0"}},"nodes":[{}]}}"#,
            nodes.join(",")
        )
    }

    #[test]
    fn deep_and_reversed_hierarchies_parse_in_linear_time() {
        for reversed in [false, true] {
            let json = chain_json(100_000, reversed);
            let start = std::time::Instant::now();
            let scene = parse_gltf(json.as_bytes(), &no_loader).unwrap();
            assert!(start.elapsed().as_secs() < 3, "took {:?}", start.elapsed());
            assert_eq!(scene.nodes.len(), 100_000);
            let roots = scene.nodes.iter().filter(|n| n.parent.is_none()).count();
            assert_eq!(roots, 1);
            if reversed {
                assert_eq!(scene.nodes[0].parent, Some(1));
            } else {
                assert_eq!(scene.nodes[1].parent, Some(0));
            }
        }
        // A long cycle is detected.
        let mut json = chain_json(50_000, false);
        json = json.replacen(
            r#"{"translation":[1,0,0]}]"#,
            r#"{"children":[0],"translation":[1,0,0]}]"#,
            1,
        );
        assert!(parse_gltf(json.as_bytes(), &no_loader).is_err());
    }

    #[test]
    fn cycle_detection_unit() {
        assert_eq!(find_parent_cycle(&[None, Some(0), Some(1)]), None);
        assert!(find_parent_cycle(&[Some(1), Some(0)]).is_some());
        assert!(find_parent_cycle(&[Some(2), None, Some(3), Some(0)]).is_some());
        assert_eq!(find_parent_cycle(&[Some(1), None, Some(1), Some(2)]), None);
        assert_eq!(find_parent_cycle(&[]), None);
    }

    #[test]
    fn huge_emissive_values_are_sanitized_on_import() {
        let json = r#"{"asset":{"version":"2.0"},"extensionsUsed":["KHR_materials_emissive_strength"],
            "materials":[{"emissiveFactor":[1e30,0.5,-3],"pbrMetallicRoughness":{"baseColorFactor":[2,0.5,-1,1]},
              "extensions":{"KHR_materials_emissive_strength":{"emissiveStrength":1e20}}}]}"#;
        let scene = parse_gltf(json.as_bytes(), &no_loader).unwrap();
        let m = &scene.materials[0];
        assert_eq!(m.emissive, Vec3::new(1.0, 0.5, 0.0));
        assert_eq!(m.emissive_strength, MAX_HALF);
        assert_eq!(m.base_color, Vec4::new(1.0, 0.5, 0.0, 1.0));
    }

    #[test]
    fn alpha_modes_are_imported() {
        let mut b = GlbBuilder::new();
        let modes = [AlphaMode::Opaque, AlphaMode::Mask(0.3), AlphaMode::Blend];
        let mut prims = Vec::new();
        let cube = MeshData::cube(1.0);
        for mode in modes {
            prims.push(b.add_material(GlbMaterial {
                alpha_mode: mode,
                ..GlbMaterial::default()
            }));
        }
        let list: Vec<_> = prims
            .iter()
            .map(|&m| (&cube, Some(m), PrimitiveAttributes::default()))
            .collect();
        let mesh = b.add_mesh("M", &list);
        b.add_node(GlbNode {
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        let scene = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap();
        let imported: Vec<AlphaMode> = scene.materials.iter().map(|m| m.alpha_mode).collect();
        assert_eq!(imported, modes);
        // MASK without alphaCutoff uses glTF's default; garbage cutoffs are clamped.
        let json = r#"{"asset":{"version":"2.0"},"materials":[{"alphaMode":"MASK"},{"alphaMode":"MASK","alphaCutoff":7}]}"#;
        let scene = parse_gltf(json.as_bytes(), &no_loader).unwrap();
        assert_eq!(scene.materials[0].alpha_mode, AlphaMode::Mask(0.5));
        assert_eq!(scene.materials[1].alpha_mode, AlphaMode::Mask(1.0));
    }
}
