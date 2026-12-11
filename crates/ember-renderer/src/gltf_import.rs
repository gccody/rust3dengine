//! glTF 2.0 / GLB parsing into CPU-side scene data.
//!
//! External resources (buffers and images referenced by relative URIs) are resolved through a
//! caller-supplied loader so shipped games can read them from a packed asset bundle. Data URIs
//! (`data:...;base64,`) are decoded internally. All malformed input is reported as
//! [`RenderError::Gltf`] (or [`RenderError::ImageDecode`] for broken textures); nothing panics.
//!
//! Besides geometry and materials the importer reads vertex colors (`COLOR_0`),
//! `KHR_texture_transform`, skins (joints, inverse bind matrices and up to eight weighted
//! influences per vertex, reduced to the four strongest), morph targets and animation
//! channels. Animation data is returned raw ([`GltfAnimation`]): the renderer does not play
//! animations, and keeping the decoded keyframes plain lets the runtime validate and sample them
//! with its own animation library. A skin that cannot be used (non-finite or singular inverse
//! bind matrices, vertices referencing joints the skin does not have) is reported and ignored,
//! so the mesh still renders, in its bind pose.
//!
//! Animation channels that target a `KHR_animation_pointer` (Godot 4 exports one for every
//! animated light energy, range or node visibility) have no `node`, which the `gltf` crate
//! refuses to parse. The importer drops those channels, and animations left without channels,
//! with a warning, so the model and its skeletal animations still load.

use std::collections::HashMap;

use glam::{Mat4, Quat, Vec2, Vec3, Vec4};

use crate::error::RenderError;
use crate::frame::{
    AlphaMode, MaterialLayers, SamplerOptions, TextureFilter, TextureWrap, UvTransform,
};
use crate::gltf_physics::{self, GltfNodePhysics};
use crate::image_data::{Rgba8Image, decode_base64, decode_rgba8_limited};
use crate::mesh::{MAX_MORPH_TARGETS, MeshData, MorphTarget, SkinVertex, Vertex};
use crate::mesh_process::{MeshProcessing, process_scene};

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
    /// `KHR_texture_transform` of each texture slot (base color, metallic-roughness, normal,
    /// occlusion, emissive).
    pub uv_transforms: [UvTransform; 5],
    /// Filtering and wrapping of each texture slot, from its texture's glTF sampler (same
    /// order as `uv_transforms`; slots without a texture keep the default).
    pub samplers: [SamplerOptions; 5],
    /// `KHR_materials_clearcoat`, `_sheen`, `_specular` and `_ior` factors (their textures
    /// are not read).
    pub layers: MaterialLayers,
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
            uv_transforms: [UvTransform::IDENTITY; 5],
            samplers: [SamplerOptions::default(); 5],
            layers: MaterialLayers::default(),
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
    /// The external image file this texture was decoded from, as passed to the loader (the
    /// document's URI, percent-decoded, relative to the model), so the host can apply that
    /// image's own import settings; `None` for images embedded in a buffer or a `data:`
    /// URI.
    pub uri: Option<String>,
    /// Upload with a mipmap chain (always `true` from the importer; the host may turn it off
    /// from the external image's import settings).
    pub mipmaps: bool,
    /// Sampled as a tangent-space normal map (the material's normal slot), which decides
    /// its compressed format.
    pub normal: bool,
    /// The image block-compressed by the host ([`crate::texture_compress`]; never set by
    /// the importer). Uploaded instead of [`Self::image`] where the device supports it.
    pub compressed: Option<crate::texture_compress::CompressedTexture>,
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
    /// Index into [`GltfScene::skins`] when the node's mesh is skinned with a usable skin.
    pub skin: Option<usize>,
    /// Default morph-target weights of the node's mesh (node `weights`, else mesh
    /// `weights`, else zeros; empty without morph targets).
    pub weights: Vec<f32>,
    /// Whether the node is shown: false when it or one of its ancestors is hidden with
    /// `KHR_node_visibility` (`"visible": false` hides a whole subtree). True without the
    /// extension.
    pub visible: bool,
    /// The node's `OMI_physics_body` (rigid body, collider and trigger shapes), `None`
    /// without the extension. Generated level-of-detail nodes never have one.
    pub physics: Option<GltfNodePhysics>,
}

/// A skin: the joint nodes and their inverse bind matrices.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfSkin {
    /// Skin name (may be empty).
    pub name: String,
    /// Joint node indices; vertex `JOINTS` index into this list.
    pub joints: Vec<usize>,
    /// One inverse bind matrix per joint (identity when the file has none).
    pub inverse_bind_matrices: Vec<Mat4>,
    /// Optional skeleton root node.
    pub skeleton: Option<usize>,
}

/// The node property an animation channel targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GltfAnimationPath {
    /// `translation` (3 floats per element).
    Translation,
    /// `rotation` (4 floats per element, x y z w).
    Rotation,
    /// `scale` (3 floats per element).
    Scale,
    /// `weights` (one float per morph target per element).
    Weights,
}

/// Keyframe interpolation of an animation sampler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GltfInterpolation {
    /// `STEP`.
    Step,
    /// `LINEAR`.
    Linear,
    /// `CUBICSPLINE` (in-tangent, value, out-tangent per keyframe).
    CubicSpline,
}

/// One animation channel with its decoded sampler data.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfChannel {
    /// Target node index.
    pub node: usize,
    /// Animated property.
    pub path: GltfAnimationPath,
    /// Interpolation mode.
    pub interpolation: GltfInterpolation,
    /// Keyframe times in seconds.
    pub times: Vec<f32>,
    /// Output values, flattened (normalized integer outputs are converted to floats).
    pub values: Vec<f32>,
}

/// A glTF animation (one clip).
#[derive(Clone, Debug, PartialEq)]
pub struct GltfAnimation {
    /// Animation name (falls back to `animation{index}`).
    pub name: String,
    /// Channels in document order.
    pub channels: Vec<GltfChannel>,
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
    /// Skins in document order.
    pub skins: Vec<GltfSkin>,
    /// Animations in document order.
    pub animations: Vec<GltfAnimation>,
    /// Problems that did not fail the import (ignored skins, ...), for user-facing logs.
    pub warnings: Vec<String>,
}

impl GltfScene {
    /// Bakes a uniform `scale` and a `rotation` (about the model's origin) into the scene:
    /// every root node's transform, and every animation channel that drives a root node,
    /// is pre-multiplied by them. The whole model then loads turned and scaled (meshes,
    /// child nodes, skins, morph targets and root motion all follow their root), while node
    /// indices, mesh data and everything below the roots stay as in the file.
    ///
    /// This is how an import scale or up-axis fix becomes part of the asset (like a DCC
    /// tool's export scale) instead of a transform every placed instance has to carry.
    /// Non-finite or non-positive scales are ignored (treated as 1).
    pub fn bake_root_transform(&mut self, rotation: Quat, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let rotation = if rotation.is_finite() {
            rotation.normalize()
        } else {
            Quat::IDENTITY
        };
        if scale == 1.0 && rotation == Quat::IDENTITY {
            return;
        }
        let n = self.nodes.len();
        let roots: Vec<bool> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, node)| node.parent.is_none_or(|p| p >= n || p == i))
            .collect();
        for (node, _) in self.nodes.iter_mut().zip(&roots).filter(|(_, r)| **r) {
            node.translation = rotation * node.translation * scale;
            node.rotation = (rotation * node.rotation).normalize();
            node.scale *= scale;
        }
        for animation in &mut self.animations {
            for channel in &mut animation.channels {
                if !roots.get(channel.node).copied().unwrap_or(false) {
                    continue;
                }
                // Every output (cubic-spline tangents included) is mapped by the same linear
                // map as the values, so interpolation commutes with the bake.
                match channel.path {
                    GltfAnimationPath::Translation => {
                        for v in channel.values.as_chunks_mut::<3>().0 {
                            let t = rotation * Vec3::from_array(*v) * scale;
                            *v = t.to_array();
                        }
                    }
                    GltfAnimationPath::Rotation => {
                        for v in channel.values.as_chunks_mut::<4>().0 {
                            let q = rotation * Quat::from_array(*v);
                            *v = q.to_array();
                        }
                    }
                    GltfAnimationPath::Scale => {
                        for v in &mut channel.values {
                            *v *= scale;
                        }
                    }
                    GltfAnimationPath::Weights => {}
                }
            }
        }
    }

    /// The model-space bounds of every mesh (node transforms applied from the roots down;
    /// skinned meshes in their bind pose), `None` without geometry.
    #[must_use]
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let parents: Vec<Option<usize>> = self.nodes.iter().map(|n| n.parent).collect();
        let locals: Vec<Mat4> = self
            .nodes
            .iter()
            .map(|n| Mat4::from_scale_rotation_translation(n.scale, n.rotation, n.translation))
            .collect();
        let worlds = node_world_matrices(&parents, &locals);
        let mut out: Option<(Vec3, Vec3)> = None;
        for (node, world) in self.nodes.iter().zip(&worlds) {
            let Some(prims) = node.mesh.and_then(|m| self.meshes.get(m)) else {
                continue;
            };
            for prim in prims {
                let Some(aabb) = prim.mesh.aabb() else {
                    continue;
                };
                let b = aabb.transformed(world);
                let (lo, hi) = (b.min, b.max);
                out = Some(match out {
                    Some((a, b)) => (a.min(lo), b.max(hi)),
                    None => (lo, hi),
                });
            }
        }
        out
    }
}

/// The world matrix of every node from its parent index and local matrix (parents applied
/// from the roots down; out-of-range parents and cycles count as roots).
#[must_use]
pub fn node_world_matrices(parents: &[Option<usize>], locals: &[Mat4]) -> Vec<Mat4> {
    let n = parents.len().min(locals.len());
    let mut out: Vec<Option<Mat4>> = vec![None; n];
    for start in 0..n {
        if out[start].is_some() {
            continue;
        }
        // Walk up to a resolved ancestor, a root or a cycle.
        let mut chain = vec![start];
        let mut base = Mat4::IDENTITY;
        let mut current = start;
        while let Some(p) = parents[current].filter(|&p| p < n) {
            if let Some(resolved) = out[p] {
                base = resolved;
                break;
            }
            if chain.contains(&p) {
                break;
            }
            chain.push(p);
            current = p;
        }
        for &i in chain.iter().rev() {
            base *= locals[i];
            out[i] = Some(base);
        }
    }
    out.into_iter()
        .map(|m| m.unwrap_or(Mat4::IDENTITY))
        .collect()
}

/// What [`parse_gltf_with_options`] decodes and how it processes the geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParseOptions {
    /// Decode texture images. CPU-only consumers (node structure, animation clips) skip
    /// this, the most expensive part of an import; materials then reference no textures.
    pub decode_textures: bool,
    /// Normals, tangents, optimisation and generated levels of detail (see
    /// [`crate::mesh_process`]). Generated LOD nodes are appended after the document's
    /// nodes, so node indices of the file stay valid.
    pub processing: MeshProcessing,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            decode_textures: true,
            processing: MeshProcessing::default(),
        }
    }
}

/// Reads the glTF container. A document the `gltf` crate rejects is retried without its
/// `KHR_animation_pointer` channels and with the extensions Ember handles itself
/// ([`HANDLED_EXTENSIONS`]) removed from `extensionsRequired` (see the module docs); any other
/// error is returned as is.
fn read_document(bytes: &[u8]) -> Result<gltf::Gltf, RenderError> {
    let first = match gltf::Gltf::from_slice(bytes) {
        Ok(gltf) => return Ok(gltf),
        Err(err) => err,
    };
    let (json, blob) = if bytes.starts_with(b"glTF") {
        let glb = gltf::Glb::from_slice(bytes)?;
        (glb.json, glb.bin.map(std::borrow::Cow::into_owned))
    } else {
        (std::borrow::Cow::Borrowed(bytes), None)
    };
    let mentions = |name: &str| json.windows(name.len()).any(|w| w == name.as_bytes());
    if !HANDLED_EXTENSIONS.iter().any(|e| mentions(e)) {
        return Err(first.into());
    }
    let Ok(mut value) = gltf::json::deserialize::from_slice::<gltf::json::Value>(&json) else {
        return Err(first.into());
    };
    let (channels, animations) = drop_pointer_channels(&mut value);
    use_webp_sources(&mut value);
    let root: gltf::json::Root =
        gltf::json::deserialize::from_value(value).map_err(|e| RenderError::Gltf(e.to_string()))?;
    let document = gltf::Document::from_json(root)?;
    if channels == 0 {
        return Ok(gltf::Gltf { document, blob });
    }
    log::warn!(
        "glTF: skipped {channels} KHR_animation_pointer animation channel(s){}; only node \
         transforms and morph weights are animated",
        if animations > 0 {
            format!(" and {animations} animation(s) that had no other channel")
        } else {
            String::new()
        }
    );
    Ok(gltf::Gltf { document, blob })
}

/// Extensions the `gltf` crate does not know but the importer handles:
/// `KHR_node_visibility` is read into [`GltfNode::visible`], `KHR_animation_pointer`
/// channels are dropped (the rest of the model does not depend on them), and
/// `EXT_texture_webp` textures are decoded from their WebP image (a texture without a
/// fallback `source` gets the WebP one, which the `gltf` crate requires).
const HANDLED_EXTENSIONS: [&str; 3] = [
    "KHR_node_visibility",
    "KHR_animation_pointer",
    "EXT_texture_webp",
];

/// Gives every texture that has no `source` but an `EXT_texture_webp` image that image as
/// its `source`, so the document validates.
fn use_webp_sources(root: &mut gltf::json::Value) {
    let Some(textures) = root.get_mut("textures").and_then(|t| t.as_array_mut()) else {
        return;
    };
    for texture in textures.iter_mut() {
        let webp = texture
            .get("extensions")
            .and_then(|e| e.get("EXT_texture_webp"))
            .and_then(|w| w.get("source"))
            .cloned();
        if let (Some(source), Some(object)) = (webp, texture.as_object_mut())
            && !object.contains_key("source")
        {
            object.insert("source".into(), source);
        }
    }
}

/// Removes the animation channels without a target node from a glTF JSON document, then the
/// animations left without channels, and [`HANDLED_EXTENSIONS`] from `extensionsRequired`.
/// Returns how many channels and animations were removed.
fn drop_pointer_channels(root: &mut gltf::json::Value) -> (usize, usize) {
    let mut channels = 0;
    let mut animations = 0;
    if let Some(list) = root.get_mut("animations").and_then(|a| a.as_array_mut()) {
        for animation in list.iter_mut() {
            if let Some(chans) = animation.get_mut("channels").and_then(|c| c.as_array_mut()) {
                let before = chans.len();
                chans.retain(|c| c.get("target").and_then(|t| t.get("node")).is_some());
                channels += before - chans.len();
            }
        }
        let before = list.len();
        list.retain(|a| {
            a.get("channels")
                .and_then(|c| c.as_array())
                .is_some_and(|c| !c.is_empty())
        });
        animations = before - list.len();
    }
    if let Some(required) = root
        .get_mut("extensionsRequired")
        .and_then(|r| r.as_array_mut())
    {
        required.retain(|e| !e.as_str().is_some_and(|e| HANDLED_EXTENSIONS.contains(&e)));
    }
    (channels, animations)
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
    parse_gltf_with_budget(bytes, loader, MAX_IMPORT_BYTES, ParseOptions::default())
}

/// [`parse_gltf`] with [`ParseOptions`] (e.g. without decoding textures).
pub fn parse_gltf_with_options(
    bytes: &[u8],
    loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    options: ParseOptions,
) -> Result<GltfScene, RenderError> {
    parse_gltf_with_budget(bytes, loader, MAX_IMPORT_BYTES, options)
}

/// [`parse_gltf`] with an explicit memory budget in bytes.
pub(crate) fn parse_gltf_with_budget(
    bytes: &[u8],
    loader: &dyn Fn(&str) -> Option<Vec<u8>>,
    budget_bytes: u64,
    options: ParseOptions,
) -> Result<GltfScene, RenderError> {
    let gltf = read_document(bytes)?;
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

    // Textures: decoded lazily per (image, color space, normal map) actually referenced.
    let mut textures: Vec<GltfTexture> = Vec::new();
    let mut texture_slots: HashMap<(usize, bool, bool), usize> = HashMap::new();
    let mut texture_index = |texture: gltf::Texture<'_>,
                             srgb: bool,
                             normal: bool,
                             tex_coord: u32|
     -> Result<Option<usize>, RenderError> {
        if tex_coord != 0 {
            log::warn!("glTF texture uses TEXCOORD_{tex_coord}; only set 0 is supported");
        }
        if !options.decode_textures {
            return Ok(None);
        }
        let image = webp_source(&texture, document).unwrap_or_else(|| texture.source());
        let key = (image.index(), srgb, normal);
        if let Some(&slot) = texture_slots.get(&key) {
            return Ok(Some(slot));
        }
        let decoded = load_image(&image, &buffers, loader, &mut budget)?;
        let uri = match image.source() {
            gltf::image::Source::Uri { uri, .. } if !uri.starts_with("data:") => {
                Some(percent_decode(uri))
            }
            _ => None,
        };
        textures.push(GltfTexture {
            image: decoded,
            srgb,
            uri,
            mipmaps: true,
            normal,
            compressed: None,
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
            layers: material_layers(|name| material.extension_value(name)),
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
            m.base_color_texture = texture_index(info.texture(), true, false, info.tex_coord())?;
            m.uv_transforms[0] = info_transform(&info);
            m.samplers[0] = sampler_options(&info.texture());
        }
        if let Some(info) = pbr.metallic_roughness_texture() {
            m.metallic_roughness_texture =
                texture_index(info.texture(), false, false, info.tex_coord())?;
            m.uv_transforms[1] = info_transform(&info);
            m.samplers[1] = sampler_options(&info.texture());
        }
        if let Some(normal) = material.normal_texture() {
            m.normal_scale = if normal.scale().is_finite() {
                normal.scale()
            } else {
                1.0
            };
            m.normal_texture = texture_index(normal.texture(), false, true, normal.tex_coord())?;
            m.samplers[2] = sampler_options(&normal.texture());
            m.uv_transforms[2] = extension_transform(
                normal
                    .extensions()
                    .and_then(|e| e.get("KHR_texture_transform")),
            );
        }
        if let Some(occlusion) = material.occlusion_texture() {
            m.occlusion_strength = finite_unit(occlusion.strength(), 1.0);
            m.occlusion_texture =
                texture_index(occlusion.texture(), false, false, occlusion.tex_coord())?;
            m.samplers[3] = sampler_options(&occlusion.texture());
            m.uv_transforms[3] = extension_transform(
                occlusion
                    .extensions()
                    .and_then(|e| e.get("KHR_texture_transform")),
            );
        }
        if let Some(info) = material.emissive_texture() {
            m.emissive_texture = texture_index(info.texture(), true, false, info.tex_coord())?;
            m.uv_transforms[4] = info_transform(&info);
            m.samplers[4] = sampler_options(&info.texture());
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

    let skins = read_skins(document, &buffer_data, &mut budget)?;
    let animations = read_animations(document, &buffer_data, &mut budget)?;
    let mut warnings = Vec::new();
    let mut nodes = read_nodes(document, &mut warnings)?;
    resolve_skins_and_weights(document, &mut nodes, &meshes, &skins, &mut warnings);
    let mut scene = GltfScene {
        nodes,
        meshes,
        materials,
        textures,
        skins,
        animations,
        warnings,
    };
    process_scene(&mut scene, &options.processing);
    Ok(scene)
}

/// Builds a [`UvTransform`] from `KHR_texture_transform` values, replacing non-finite
/// components with the identity's.
fn uv_transform(
    offset: [f32; 2],
    rotation: f32,
    scale: [f32; 2],
    tex_coord: Option<u32>,
) -> UvTransform {
    if let Some(set) = tex_coord.filter(|&s| s != 0) {
        log::warn!("KHR_texture_transform selects TEXCOORD_{set}; only set 0 is supported");
    }
    let finite2 = |v: [f32; 2], fallback: Vec2| {
        let v = Vec2::from(v);
        if v.is_finite() { v } else { fallback }
    };
    UvTransform {
        offset: finite2(offset, Vec2::ZERO),
        rotation: if rotation.is_finite() { rotation } else { 0.0 },
        scale: finite2(scale, Vec2::ONE),
    }
}

/// The filter and wrap modes of a texture's glTF sampler (the default sampler, linear and
/// repeating, when it names none). The magnification filter decides the filter (the
/// minification filter when only it is given): `NEAREST` samples nearest texels and mips,
/// `LINEAR` trilinearly with anisotropy; mip selection modes of the minification filter
/// are not distinguished.
fn sampler_options(texture: &gltf::Texture<'_>) -> SamplerOptions {
    use gltf::texture::{MagFilter, MinFilter, WrappingMode};
    let sampler = texture.sampler();
    let nearest = match (sampler.mag_filter(), sampler.min_filter()) {
        (Some(mag), _) => mag == MagFilter::Nearest,
        (None, Some(min)) => matches!(
            min,
            MinFilter::Nearest | MinFilter::NearestMipmapNearest | MinFilter::NearestMipmapLinear
        ),
        (None, None) => false,
    };
    let wrap = |mode: WrappingMode| match mode {
        WrappingMode::ClampToEdge => TextureWrap::Clamp,
        WrappingMode::MirroredRepeat => TextureWrap::Mirror,
        WrappingMode::Repeat => TextureWrap::Repeat,
    };
    SamplerOptions {
        filter: if nearest {
            TextureFilter::Nearest
        } else {
            TextureFilter::Linear
        },
        wrap_u: wrap(sampler.wrap_s()),
        wrap_v: wrap(sampler.wrap_t()),
    }
}

/// The `KHR_texture_transform` of a standard texture info (identity when absent).
fn info_transform(info: &gltf::texture::Info<'_>) -> UvTransform {
    info.texture_transform().map_or(UvTransform::IDENTITY, |t| {
        uv_transform(t.offset(), t.rotation(), t.scale(), t.tex_coord())
    })
}

/// The `KHR_texture_transform` of a normal or occlusion texture, read from its raw extension
/// map (the `gltf` crate only exposes the typed extension on standard texture infos).
fn extension_transform(ext: Option<&gltf::json::Value>) -> UvTransform {
    let Some(ext) = ext else {
        return UvTransform::IDENTITY;
    };
    let pair = |key: &str, fallback: [f32; 2]| -> [f32; 2] {
        ext.get(key)
            .and_then(gltf::json::Value::as_array)
            .filter(|a| a.len() == 2)
            .and_then(|a| Some([a[0].as_f64()? as f32, a[1].as_f64()? as f32]))
            .unwrap_or(fallback)
    };
    let rotation = ext
        .get("rotation")
        .and_then(gltf::json::Value::as_f64)
        .map_or(0.0, |r| r as f32);
    let tex_coord = ext
        .get("texCoord")
        .and_then(gltf::json::Value::as_u64)
        .map(|t| u32::try_from(t).unwrap_or(u32::MAX));
    uv_transform(
        pair("offset", [0.0, 0.0]),
        rotation,
        pair("scale", [1.0, 1.0]),
        tex_coord,
    )
}

/// Reduces a vertex's joint influences to the four strongest and normalizes their weights to
/// sum to one. Non-finite and negative weights count as zero and repeated joints are merged.
/// A vertex without any positive weight gets all-zero weights (it stays in its bind pose).
pub(crate) fn normalize_influences(influences: &mut Vec<(u16, f32)>) -> SkinVertex {
    for (_, w) in influences.iter_mut() {
        if !w.is_finite() || *w < 0.0 {
            *w = 0.0;
        }
    }
    influences.sort_by_key(|(j, _)| *j);
    influences.dedup_by(|b, a| {
        if a.0 == b.0 {
            a.1 += b.1;
            true
        } else {
            false
        }
    });
    // Strongest first; ties keep the lower joint index (deterministic).
    influences.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    influences.truncate(4);
    let total: f32 = influences.iter().map(|(_, w)| w).sum();
    let mut out = SkinVertex::default();
    if !(total > 1e-8 && total.is_finite()) {
        return out;
    }
    for (slot, (j, w)) in influences.iter().enumerate() {
        out.joints[slot] = *j;
        out.weights[slot] = w / total;
    }
    out
}

/// Reads every skin. Inverse bind matrices are checked for count; their values are checked
/// by [`skin_problem`] when nodes are resolved.
fn read_skins<'a, 's, F>(
    document: &'a gltf::Document,
    buffer_data: &F,
    budget: &mut Budget,
) -> Result<Vec<GltfSkin>, RenderError>
where
    F: Clone + Fn(gltf::Buffer<'a>) -> Option<&'s [u8]>,
{
    let mut skins = Vec::new();
    for skin in document.skins() {
        let what = format!("skin {}", skin.index());
        let joints: Vec<usize> = skin.joints().map(|n| n.index()).collect();
        budget.charge(joints.len() as u64 * (8 + 64), &what)?;
        let inverse_bind_matrices = match skin.inverse_bind_matrices() {
            None => vec![Mat4::IDENTITY; joints.len()],
            // A count mismatch makes the skin unusable (see `skin_problem`) without failing
            // the import: the meshes still render, unskinned.
            Some(accessor) if accessor.count() != joints.len() => {
                budget.charge(accessor.count() as u64 * 64, &what)?;
                gltf::accessor::Iter::<[[f32; 4]; 4]>::new(accessor, buffer_data.clone())
                    .map(|it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect())
                    .unwrap_or_default()
            }
            Some(accessor) => {
                let matrices: Vec<Mat4> =
                    gltf::accessor::Iter::<[[f32; 4]; 4]>::new(accessor, buffer_data.clone())
                        .map(|it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect())
                        .unwrap_or_default();
                if matrices.len() != joints.len() {
                    return Err(RenderError::Gltf(format!(
                        "{what}: inverse bind matrix data is truncated"
                    )));
                }
                matrices
            }
        };
        skins.push(GltfSkin {
            name: skin.name().unwrap_or_default().to_owned(),
            joints,
            inverse_bind_matrices,
            skeleton: skin.skeleton().map(|n| n.index()),
        });
    }
    Ok(skins)
}

/// Why a skin cannot be used, if it cannot: no joints, too many joints, or an inverse bind
/// matrix that is not finite or not invertible.
pub fn skin_problem(skin: &GltfSkin) -> Option<String> {
    if skin.joints.is_empty() {
        return Some("it has no joints".into());
    }
    if skin.joints.len() > usize::from(u16::MAX) + 1 {
        return Some(format!("it has {} joints (limit 65536)", skin.joints.len()));
    }
    if skin.inverse_bind_matrices.len() != skin.joints.len() {
        return Some(format!(
            "it has {} inverse bind matrices for {} joints",
            skin.inverse_bind_matrices.len(),
            skin.joints.len()
        ));
    }
    for (i, m) in skin.inverse_bind_matrices.iter().enumerate() {
        if !m.is_finite() {
            return Some(format!("inverse bind matrix {i} is not finite"));
        }
        let det = m.determinant();
        if !(det.is_finite() && det.abs() > 1e-12) {
            return Some(format!("inverse bind matrix {i} is not invertible"));
        }
    }
    None
}

/// Assigns usable skins and default morph weights to nodes. Skins that fail
/// [`skin_problem`], or whose joint list is shorter than the joint indices used by the
/// node's mesh, are reported and left unassigned (the mesh renders in its bind pose).
fn resolve_skins_and_weights(
    document: &gltf::Document,
    nodes: &mut [GltfNode],
    meshes: &[Vec<GltfPrimitive>],
    skins: &[GltfSkin],
    warnings: &mut Vec<String>,
) {
    for gnode in document.nodes() {
        let Some(node) = nodes.get_mut(gnode.index()) else {
            continue;
        };
        let primitives = node.mesh.and_then(|m| meshes.get(m));
        // Morph weights: node > mesh > zeros, sized to the target count.
        let targets = primitives
            .and_then(|p| p.iter().map(|p| p.mesh.morph_targets.len()).max())
            .unwrap_or(0);
        if targets > 0 {
            let defaults = gnode
                .weights()
                .or_else(|| gnode.mesh().and_then(|m| m.weights()))
                .unwrap_or(&[]);
            let mut weights: Vec<f32> = defaults
                .iter()
                .map(|w| if w.is_finite() { *w } else { 0.0 })
                .collect();
            weights.resize(targets, 0.0);
            node.weights = weights;
        }
        let (Some(skin_index), Some(primitives)) = (gnode.skin().map(|s| s.index()), primitives)
        else {
            continue;
        };
        let Some(skin) = skins.get(skin_index) else {
            continue;
        };
        if let Some(problem) = skin_problem(skin) {
            let message = format!(
                "node '{}': skin {skin_index} ignored because {problem}; the mesh renders unskinned",
                node.name
            );
            log::warn!("glTF {message}");
            warnings.push(message);
            continue;
        }
        let max_joint = primitives
            .iter()
            .filter_map(|p| p.mesh.skin.as_ref())
            .flat_map(|s| s.iter())
            .flat_map(|v| {
                v.joints
                    .iter()
                    .zip(v.weights)
                    .filter(|(_, w)| *w > 0.0)
                    .map(|(j, _)| usize::from(*j))
            })
            .max();
        if let Some(max) = max_joint
            && max >= skin.joints.len()
        {
            let message = format!(
                "node '{}': vertices use joint {max} but skin {skin_index} has {} joints; the mesh renders unskinned",
                node.name,
                skin.joints.len()
            );
            log::warn!("glTF {message}");
            warnings.push(message);
            continue;
        }
        node.skin = Some(skin_index);
    }
}

/// Reads every animation channel's keyframes.
fn read_animations<'a, 's, F>(
    document: &'a gltf::Document,
    buffer_data: &F,
    budget: &mut Budget,
) -> Result<Vec<GltfAnimation>, RenderError>
where
    F: Clone + Fn(gltf::Buffer<'a>) -> Option<&'s [u8]>,
{
    use gltf::animation::util::ReadOutputs;
    let mut animations = Vec::new();
    for animation in document.animations() {
        let name = animation
            .name()
            .map_or_else(|| format!("animation{}", animation.index()), str::to_owned);
        let mut channels = Vec::new();
        for channel in animation.channels() {
            let what = format!("animation '{name}' channel {}", channel.index());
            let sampler = channel.sampler();
            let input = sampler.input();
            let output = sampler.output();
            let floats = input.count() as u64
                + output.count() as u64 * output.dimensions().multiplicity() as u64;
            budget.charge(floats * 4, &what)?;
            let reader = channel.reader(buffer_data.clone());
            let times: Vec<f32> = reader
                .read_inputs()
                .ok_or_else(|| RenderError::Gltf(format!("{what}: missing keyframe times")))?
                .collect();
            let (path, values): (GltfAnimationPath, Vec<f32>) = match reader.read_outputs() {
                Some(ReadOutputs::Translations(it)) => {
                    (GltfAnimationPath::Translation, it.flatten().collect())
                }
                Some(ReadOutputs::Rotations(it)) => (
                    GltfAnimationPath::Rotation,
                    it.into_f32().flatten().collect(),
                ),
                Some(ReadOutputs::Scales(it)) => (GltfAnimationPath::Scale, it.flatten().collect()),
                Some(ReadOutputs::MorphTargetWeights(it)) => {
                    (GltfAnimationPath::Weights, it.into_f32().collect())
                }
                None => {
                    return Err(RenderError::Gltf(format!(
                        "{what}: missing keyframe values"
                    )));
                }
            };
            if times.len() != input.count() {
                return Err(RenderError::Gltf(format!(
                    "{what}: keyframe time data is truncated"
                )));
            }
            let interpolation = match sampler.interpolation() {
                gltf::animation::Interpolation::Step => GltfInterpolation::Step,
                gltf::animation::Interpolation::Linear => GltfInterpolation::Linear,
                gltf::animation::Interpolation::CubicSpline => GltfInterpolation::CubicSpline,
            };
            channels.push(GltfChannel {
                node: channel.target().node().index(),
                path,
                interpolation,
                times,
                values,
            });
        }
        animations.push(GltfAnimation { name, channels });
    }
    Ok(animations)
}

/// The clearcoat, sheen and specular layers of a material from its
/// `KHR_materials_clearcoat`, `KHR_materials_sheen`, `KHR_materials_specular` and
/// `KHR_materials_ior` extension objects (`ext` looks one up by name). Factors only;
/// missing, malformed or non-finite values keep glTF's defaults and the others are clamped
/// to their ranges.
fn material_layers<'a>(ext: impl Fn(&str) -> Option<&'a gltf::json::Value>) -> MaterialLayers {
    let mut layers = MaterialLayers::default();
    let number = |obj: Option<&gltf::json::Value>, key: &str| {
        obj.and_then(|o| o.get(key))
            .and_then(gltf::json::Value::as_f64)
            .map(|v| v as f32)
            .filter(|v| v.is_finite())
    };
    let color = |obj: Option<&gltf::json::Value>, key: &str| {
        let a = obj.and_then(|o| o.get(key))?.as_array()?;
        let c: Vec<f32> = a
            .iter()
            .filter_map(|v| v.as_f64().map(|v| v as f32))
            .collect();
        (c.len() == 3 && c.iter().all(|v| v.is_finite())).then(|| Vec3::new(c[0], c[1], c[2]))
    };
    let coat = ext("KHR_materials_clearcoat");
    if let Some(v) = number(coat, "clearcoatFactor") {
        layers.clearcoat = v.clamp(0.0, 1.0);
    }
    if let Some(v) = number(coat, "clearcoatRoughnessFactor") {
        layers.clearcoat_roughness = v.clamp(0.0, 1.0);
    }
    let sheen = ext("KHR_materials_sheen");
    if let Some(c) = color(sheen, "sheenColorFactor") {
        layers.sheen_color = c.clamp(Vec3::ZERO, Vec3::ONE);
    }
    if let Some(v) = number(sheen, "sheenRoughnessFactor") {
        layers.sheen_roughness = v.clamp(0.0, 1.0);
    }
    let specular = ext("KHR_materials_specular");
    if let Some(v) = number(specular, "specularFactor") {
        layers.specular = v.clamp(0.0, 1.0);
    }
    if let Some(c) = color(specular, "specularColorFactor") {
        layers.specular_color = c.clamp(Vec3::ZERO, Vec3::splat(10.0));
    }
    if let Some(v) = number(ext("KHR_materials_ior"), "ior") {
        // 0 means "no refraction" in the extension; this renderer has no transmission, so
        // it reads as the default reflectance.
        layers.ior = if v >= 1.0 { v.min(5.0) } else { 1.5 };
    }
    layers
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
        (gltf::Semantic::Colors(0), "COLOR_0"),
        (gltf::Semantic::Joints(0), "JOINTS_0"),
        (gltf::Semantic::Weights(0), "WEIGHTS_0"),
        (gltf::Semantic::Joints(1), "JOINTS_1"),
        (gltf::Semantic::Weights(1), "WEIGHTS_1"),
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
    let targets = primitive.morph_targets().len();
    if targets > MAX_MORPH_TARGETS {
        return Err(RenderError::Gltf(format!(
            "{label}: {targets} morph targets (limit {MAX_MORPH_TARGETS})"
        )));
    }
    for (i, target) in primitive.morph_targets().enumerate() {
        for accessor in [target.positions(), target.normals(), target.tangents()]
            .into_iter()
            .flatten()
        {
            if accessor.count() != count {
                return Err(RenderError::Gltf(format!(
                    "{label}: morph target {i} has {} elements but POSITION has {count}",
                    accessor.count()
                )));
            }
        }
    }
    // Raw colors, joints and weights (two sets) plus the skin stream, and per morph target
    // raw + stored position and normal deltas.
    let extra = 16 + 2 * (8 + 16) + 24 + targets as u64 * 4 * 12;
    let mut needed = count as u64 * (12 + 12 + 8 + 16 + vertex_size + extra) + index_count * 4 * 4;
    if primitive.get(&gltf::Semantic::Normals).is_none() {
        needed += index_count * 3 * (vertex_size + 24 + targets as u64 * 12);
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
    let colors: Option<Vec<[f32; 4]>> = reader.read_colors(0).map(|c| c.into_rgba_f32().collect());
    if let Some(c) = &colors {
        check_len("COLOR_0", c.len())?;
    }
    let skin = read_skin_attributes(&reader, count, label)?;
    let morph_targets = read_morph_targets(&reader, count, label)?;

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
            let mut v = Vertex::new(Vec3::from(positions[i]), normal, uv);
            if let Some(c) = &colors {
                v.color = c[i].map(|c| {
                    if c.is_finite() {
                        c.clamp(0.0, 1.0)
                    } else {
                        1.0
                    }
                });
            }
            v
        })
        .collect();
    let mut mesh = MeshData::new(vertices, indices);
    mesh.skin = skin;
    mesh.morph_targets = morph_targets;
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

/// Reads `JOINTS_n` / `WEIGHTS_n` (sets 0 and 1) and reduces them to four normalized
/// influences per vertex. `None` when the primitive is not skinned.
fn read_skin_attributes<'a, 's, F>(
    reader: &gltf::mesh::Reader<'a, 's, F>,
    count: usize,
    label: &str,
) -> Result<Option<Vec<SkinVertex>>, RenderError>
where
    F: Clone + Fn(gltf::Buffer<'a>) -> Option<&'s [u8]>,
{
    let mut sets: Vec<(Vec<[u16; 4]>, Vec<[f32; 4]>)> = Vec::new();
    for set in 0..2 {
        match (reader.read_joints(set), reader.read_weights(set)) {
            (Some(joints), Some(weights)) => {
                let joints: Vec<[u16; 4]> = joints.into_u16().collect();
                let weights: Vec<[f32; 4]> = weights.into_f32().collect();
                if joints.len() != count || weights.len() != count {
                    return Err(RenderError::Gltf(format!(
                        "{label}: JOINTS_{set}/WEIGHTS_{set} have {}/{} elements but POSITION has {count}",
                        joints.len(),
                        weights.len()
                    )));
                }
                sets.push((joints, weights));
            }
            (None, None) => break,
            _ => {
                log::warn!(
                    "{label}: JOINTS_{set} without WEIGHTS_{set} (or the reverse) is ignored"
                );
                break;
            }
        }
    }
    if sets.is_empty() {
        return Ok(None);
    }
    let mut influences = Vec::with_capacity(8);
    let mut unbound = 0usize;
    let skin = (0..count)
        .map(|i| {
            influences.clear();
            for (joints, weights) in &sets {
                influences.extend(joints[i].iter().copied().zip(weights[i]));
            }
            let v = normalize_influences(&mut influences);
            if v.weights == [0.0; 4] {
                unbound += 1;
            }
            v
        })
        .collect();
    if unbound > 0 {
        log::warn!("{label}: {unbound} vertices have no joint weight and stay in the bind pose");
    }
    Ok(Some(skin))
}

/// Reads the position and normal deltas of every morph target.
fn read_morph_targets<'a, 's, F>(
    reader: &gltf::mesh::Reader<'a, 's, F>,
    count: usize,
    label: &str,
) -> Result<Vec<MorphTarget>, RenderError>
where
    F: Clone + Fn(gltf::Buffer<'a>) -> Option<&'s [u8]>,
{
    let mut targets = Vec::new();
    for (i, (positions, normals, _tangents)) in reader.read_morph_targets().enumerate() {
        let positions: Vec<[f32; 3]> = positions.map(Iterator::collect).unwrap_or_default();
        let positions = if positions.is_empty() {
            vec![[0.0; 3]; count]
        } else {
            positions
        };
        let normals: Vec<[f32; 3]> = normals.map(Iterator::collect).unwrap_or_default();
        if positions.len() != count || !(normals.is_empty() || normals.len() == count) {
            return Err(RenderError::Gltf(format!(
                "{label}: morph target {i} does not have one delta per vertex"
            )));
        }
        if positions
            .iter()
            .chain(&normals)
            .flatten()
            .any(|c| !c.is_finite())
        {
            return Err(RenderError::Gltf(format!(
                "{label}: morph target {i} contains non-finite values"
            )));
        }
        targets.push(MorphTarget { positions, normals });
    }
    Ok(targets)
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

fn read_nodes(
    document: &gltf::Document,
    warnings: &mut Vec<String>,
) -> Result<Vec<GltfNode>, RenderError> {
    let count = document.nodes().len();
    let shapes = gltf_physics::read_shapes(document, warnings);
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
            skin: None,
            weights: Vec::new(),
            visible: node_visible(&node),
            physics: gltf_physics::node_physics(&node, &shapes, warnings),
        });
    }
    // A hidden node hides its subtree. The hierarchy has no cycles (checked above). Each
    // node's answer is computed once: walk up to the first known ancestor, then fill in
    // the path, so deep chains stay linear.
    let mut shown: Vec<Option<bool>> = vec![None; nodes.len()];
    let mut path = Vec::new();
    for i in 0..nodes.len() {
        let mut at = Some(i);
        let mut known = true;
        while let Some(n) = at {
            if let Some(v) = shown[n] {
                known = v;
                break;
            }
            path.push(n);
            at = parents[n];
        }
        for n in path.drain(..).rev() {
            known = known && nodes[n].visible;
            shown[n] = Some(known);
        }
    }
    for (node, shown) in nodes.iter_mut().zip(shown) {
        node.visible = shown.unwrap_or(true);
    }
    Ok(nodes)
}

/// A node's `KHR_node_visibility` flag: false only for an explicit `"visible": false`.
fn node_visible(node: &gltf::Node<'_>) -> bool {
    node.extensions()
        .and_then(|e| e.get("KHR_node_visibility"))
        .and_then(|v| v.get("visible"))
        .and_then(gltf::json::Value::as_bool)
        .unwrap_or(true)
}

/// The `EXT_texture_webp` image of a texture, when it names one that exists. Preferred over
/// the texture's `source`, which the extension makes an optional PNG/JPEG fallback.
fn webp_source<'a>(
    texture: &gltf::Texture<'a>,
    document: &'a gltf::Document,
) -> Option<gltf::Image<'a>> {
    let index = texture
        .extension_value("EXT_texture_webp")?
        .get("source")?
        .as_u64()?;
    document.images().nth(usize::try_from(index).ok()?)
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
            ..GlbNode::default()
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
        assert!(scene.textures.iter().all(|t| t.uri.is_none()), "embedded");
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
        let err = parse_gltf_with_budget(&glb, &no_loader, 10 << 20, ParseOptions::default())
            .unwrap_err();
        assert!(matches!(err, RenderError::LimitExceeded(_)), "{err}");
        assert_eq!(
            parse_gltf_with_budget(&glb, &no_loader, 64 << 20, ParseOptions::default())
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
    fn clearcoat_sheen_specular_and_ior_are_imported() {
        let json = r#"{"asset":{"version":"2.0"},
            "extensionsUsed":["KHR_materials_clearcoat","KHR_materials_sheen","KHR_materials_specular","KHR_materials_ior"],
            "materials":[
              {"name":"car_paint","extensions":{
                "KHR_materials_clearcoat":{"clearcoatFactor":1,"clearcoatRoughnessFactor":0.04},
                "KHR_materials_sheen":{"sheenColorFactor":[0.5,0.25,1],"sheenRoughnessFactor":0.3},
                "KHR_materials_specular":{"specularFactor":0.5,"specularColorFactor":[1,0.5,2]},
                "KHR_materials_ior":{"ior":1.33}}},
              {"name":"bad","extensions":{
                "KHR_materials_clearcoat":{"clearcoatFactor":7,"clearcoatRoughnessFactor":"x"},
                "KHR_materials_sheen":{"sheenColorFactor":[1,2],"sheenRoughnessFactor":-1},
                "KHR_materials_specular":{"specularFactor":1e30,"specularColorFactor":[1e30,1,1]},
                "KHR_materials_ior":{"ior":0}}},
              {"name":"plain"}]}"#;
        let scene = parse_gltf(json.as_bytes(), &no_loader).unwrap();
        let paint = scene.materials[0].layers;
        assert_eq!(paint.clearcoat, 1.0);
        assert_eq!(paint.clearcoat_roughness, 0.04);
        assert_eq!(paint.sheen_color, Vec3::new(0.5, 0.25, 1.0));
        assert_eq!(paint.sheen_roughness, 0.3);
        assert_eq!(paint.specular, 0.5);
        assert_eq!(paint.specular_color, Vec3::new(1.0, 0.5, 2.0));
        assert_eq!(paint.ior, 1.33);
        // Out-of-range values are clamped, malformed ones keep the defaults, and an IOR of
        // 0 (refraction off) reads as the default reflectance.
        let bad = scene.materials[1].layers;
        let d = MaterialLayers::default();
        assert_eq!(bad.clearcoat, 1.0);
        assert_eq!(bad.clearcoat_roughness, d.clearcoat_roughness);
        assert_eq!(bad.sheen_color, d.sheen_color);
        assert_eq!(bad.sheen_roughness, 0.0);
        assert_eq!(bad.specular, 1.0);
        assert_eq!(bad.specular_color, Vec3::new(10.0, 1.0, 1.0));
        assert_eq!(bad.ior, 1.5);
        assert_eq!(scene.materials[2].layers, d);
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

    #[test]
    fn rigged_model_imports_skin_colors_and_animations() {
        use crate::samples::{ARM_NODES, rigged_arm_glb};
        let scene = parse_gltf(&rigged_arm_glb().unwrap(), &no_loader).unwrap();
        let (bones, mesh_node, root) = ARM_NODES;
        assert_eq!(scene.skins.len(), 1);
        let skin = &scene.skins[0];
        assert_eq!(skin.joints, bones.to_vec());
        assert!(
            skin.inverse_bind_matrices[1]
                .abs_diff_eq(Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0)), 1e-6)
        );
        assert_eq!(scene.nodes[mesh_node].skin, Some(0));
        assert_eq!(scene.nodes[mesh_node].parent, Some(root));
        assert_eq!(scene.nodes[bones[1]].parent, Some(bones[0]));
        let mesh = &scene.meshes[0][0].mesh;
        let weights = mesh.skin.as_ref().unwrap();
        assert_eq!(weights.len(), mesh.vertices.len());
        assert!(
            weights
                .iter()
                .all(|w| (w.weights.iter().sum::<f32>() - 1.0).abs() < 1e-5)
        );
        // Vertex colors: orange base, blue tip.
        let low = mesh.vertices.iter().find(|v| v.position[1] == 0.0).unwrap();
        let high = mesh.vertices.iter().find(|v| v.position[1] == 3.0).unwrap();
        assert!(
            low.color[0] > 0.9 && high.color[2] > 0.9,
            "{low:?} {high:?}"
        );

        let names: Vec<&str> = scene.animations.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["wave", "bend", "walk"]);
        let wave = &scene.animations[0];
        assert_eq!(wave.channels.len(), 3);
        assert_eq!(wave.channels[0].node, bones[1]);
        assert_eq!(wave.channels[0].path, GltfAnimationPath::Rotation);
        assert_eq!(wave.channels[0].interpolation, GltfInterpolation::Linear);
        assert_eq!(wave.channels[0].times, vec![0.0, 1.0, 2.0]);
        assert_eq!(wave.channels[0].values.len(), 12);
        assert_eq!(wave.channels[2].path, GltfAnimationPath::Scale);
        assert_eq!(wave.channels[2].interpolation, GltfInterpolation::Step);
        let bend = &scene.animations[1].channels[0];
        assert_eq!(bend.interpolation, GltfInterpolation::CubicSpline);
        assert_eq!(bend.values.len(), 3 * 3 * 4);
        assert_eq!(
            scene.animations[2].channels[0].path,
            GltfAnimationPath::Translation
        );
    }

    #[test]
    fn animation_pointers_are_skipped_and_node_visibility_is_read() {
        use crate::samples::{ARM_NODES, rigged_arm_glb};
        // Godot 4 exports animated light energies and node visibility as
        // KHR_animation_pointer channels, which have no target node.
        let glb = rigged_arm_glb().unwrap();
        let parsed = gltf::Glb::from_slice(&glb).unwrap();
        let mut json: gltf::json::Value =
            gltf::json::deserialize::from_slice(&parsed.json).unwrap();
        let (bones, mesh_node, _) = ARM_NODES;
        json["extensionsUsed"] = gltf::json::Value::Array(vec![
            "KHR_animation_pointer".into(),
            "KHR_node_visibility".into(),
        ]);
        json["extensionsRequired"] = json["extensionsUsed"].clone();
        // The middle bone is hidden, and with it the tip bone below it.
        json["nodes"][bones[1]]["extensions"]["KHR_node_visibility"]["visible"] = false.into();
        let animations = json["animations"].as_array_mut().unwrap();
        animations[0]["channels"]
            .as_array_mut()
            .unwrap()
            .push(pointer_channel(
                "/nodes/0/extensions/KHR_node_visibility/visible",
            ));
        let mut flash = animations[0].clone();
        flash["name"] = "flash".into();
        flash["channels"] = gltf::json::Value::Array(vec![pointer_channel(
            "/extensions/KHR_lights_punctual/lights/0/intensity",
        )]);
        animations.push(flash);
        let edited = glb_from_json(
            &gltf::json::serialize::to_string(&json).unwrap(),
            parsed.bin.map(|b| b.into_owned()),
        );
        assert!(
            gltf::Gltf::from_slice(&edited).is_err(),
            "the gltf crate refuses these extensions"
        );

        let scene = parse_gltf(&edited, &no_loader).unwrap();
        let names: Vec<&str> = scene.animations.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            ["wave", "bend", "walk"],
            "`flash` animated only a light"
        );
        assert_eq!(scene.animations[0].channels.len(), 3);
        assert_eq!(scene.animations[0].channels[0].node, ARM_NODES.0[1]);
        assert_eq!(scene.skins.len(), 1);
        let shown: Vec<bool> = scene.nodes.iter().map(|n| n.visible).collect();
        assert!(shown[bones[0]] && shown[mesh_node], "{shown:?}");
        assert!(!shown[bones[1]] && !shown[bones[2]], "{shown:?}");
        // Without the extension every node is shown.
        let plain = parse_gltf(&glb, &no_loader).unwrap();
        assert!(plain.nodes.iter().all(|n| n.visible));

        // Other broken documents keep their own error.
        json_error_is_unchanged();
    }

    /// A `KHR_animation_pointer` channel of sampler 0 targeting `pointer`.
    fn pointer_channel(pointer: &str) -> gltf::json::Value {
        let mut target = gltf::json::Value::Object(Default::default());
        target["path"] = "pointer".into();
        target["extensions"] = gltf::json::Value::Object(Default::default());
        target["extensions"]["KHR_animation_pointer"] =
            gltf::json::Value::Object(Default::default());
        target["extensions"]["KHR_animation_pointer"]["pointer"] = pointer.into();
        let mut channel = gltf::json::Value::Object(Default::default());
        channel["sampler"] = 0.into();
        channel["target"] = target;
        channel
    }

    fn json_error_is_unchanged() {
        // Mentions the extension but fails for another reason (a node index out of range).
        let json = r#"{"asset":{"version":"2.0"},"extensionsUsed":["KHR_animation_pointer"],
            "scenes":[{"nodes":[7]}]}"#;
        let err = parse_gltf(json.as_bytes(), &no_loader).unwrap_err();
        assert!(matches!(err, RenderError::Gltf(_)), "{err}");
    }

    #[test]
    fn morph_targets_and_default_weights_are_imported() {
        let scene = parse_gltf(&crate::samples::morph_cube_glb().unwrap(), &no_loader).unwrap();
        let mesh = &scene.meshes[0][0].mesh;
        assert_eq!(mesh.morph_targets.len(), 2);
        assert_eq!(mesh.morph_targets[0].positions.len(), mesh.vertices.len());
        assert_eq!(scene.nodes[0].weights, vec![0.0, 0.0]);
        let pulse = &scene.animations[0].channels[0];
        assert_eq!(pulse.path, GltfAnimationPath::Weights);
        assert_eq!(pulse.values, vec![0.0, 0.0, 1.0, 0.5, 0.0, 0.0]);
        // A mesh without morph targets has no default weights.
        let crate_scene = parse_gltf(&crate::samples::crate_glb().unwrap(), &no_loader).unwrap();
        assert!(crate_scene.nodes.iter().all(|n| n.weights.is_empty()));
    }

    /// A one-node scene with the arm mesh, skinned by `binds.len()` joints.
    fn skinned_scene(binds: &[Mat4], mesh: &MeshData) -> Vec<u8> {
        let mut b = GlbBuilder::new();
        let m = b.add_mesh("M", &[(mesh, None, PrimitiveAttributes::default())]);
        let joints: Vec<usize> = (0..binds.len())
            .map(|i| {
                b.add_node(GlbNode {
                    name: format!("J{i}"),
                    ..GlbNode::default()
                })
            })
            .collect();
        let skin = b.add_skin(&joints, binds);
        b.add_node(GlbNode {
            name: "Skinned".into(),
            mesh: Some(m),
            skin: Some(skin),
            ..GlbNode::default()
        });
        b.to_glb().unwrap()
    }

    #[test]
    fn invalid_skins_are_reported_and_ignored() {
        let mesh = crate::samples::arm_mesh();
        let good = [Mat4::IDENTITY; 3];
        let scene = parse_gltf(&skinned_scene(&good, &mesh), &no_loader).unwrap();
        assert_eq!(scene.nodes[3].skin, Some(0));
        // A singular inverse bind matrix: the mesh renders unskinned.
        let mut singular = good;
        singular[1] = Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0));
        let scene = parse_gltf(&skinned_scene(&singular, &mesh), &no_loader).unwrap();
        assert_eq!(scene.nodes[3].skin, None);
        assert!(
            skin_problem(&scene.skins[0])
                .unwrap()
                .contains("not invertible")
        );
        // Joint indices beyond the skin's joint list.
        let scene = parse_gltf(&skinned_scene(&good[..2], &mesh), &no_loader).unwrap();
        assert_eq!(scene.nodes[2].skin, None);
        // Non-finite matrices and empty skins are problems too.
        let mut skin = scene.skins[0].clone();
        skin.inverse_bind_matrices[0] = Mat4::NAN;
        assert!(skin_problem(&skin).unwrap().contains("not finite"));
        skin.joints.clear();
        assert!(skin_problem(&skin).is_some());
    }

    #[test]
    fn influences_are_reduced_to_four_and_normalized() {
        let mut list = vec![
            (3, 0.1),
            (1, 0.4),
            (2, f32::NAN),
            (7, -1.0),
            (5, 0.2),
            (1, 0.1),
            (6, 0.15),
            (9, 0.05),
        ];
        let v = normalize_influences(&mut list);
        // Joint 1 (merged 0.5), 5 (0.2), 6 (0.15), 3 (0.1); renormalized over 0.95.
        assert_eq!(v.joints, [1, 5, 6, 3]);
        let total: f32 = v.weights.iter().sum();
        assert!((total - 1.0).abs() < 1e-6);
        assert!((v.weights[0] - 0.5 / 0.95).abs() < 1e-6);
        let v = normalize_influences(&mut vec![(4, 0.0), (2, f32::INFINITY)]);
        assert_eq!(v.weights, [0.0; 4], "no usable weight: bind pose");
        assert_eq!(normalize_influences(&mut Vec::new()).weights, [0.0; 4]);
    }

    #[test]
    fn eight_influences_from_two_joint_sets() {
        // One triangle; JOINTS_0/WEIGHTS_0 and JOINTS_1/WEIGHTS_1 give eight influences.
        let mut bin: Vec<u8> = Vec::new();
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let j0: [u8; 4] = [0, 1, 2, 3];
        let j1: [u8; 4] = [4, 5, 6, 7];
        let w0 = [0.05f32, 0.1, 0.05, 0.1];
        let w1 = [0.3f32, 0.2, 0.1, 0.1];
        for _ in 0..3 {
            bin.extend_from_slice(&j0);
        }
        for _ in 0..3 {
            for w in w0 {
                bin.extend_from_slice(&w.to_le_bytes());
            }
        }
        for _ in 0..3 {
            bin.extend_from_slice(&j1);
        }
        for _ in 0..3 {
            for w in w1 {
                bin.extend_from_slice(&w.to_le_bytes());
            }
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},
            "buffers":[{{"byteLength":{len},"uri":"data:application/octet-stream;base64,{b64}"}}],
            "bufferViews":[{{"buffer":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":12}},
                {{"buffer":0,"byteOffset":48,"byteLength":48}},{{"buffer":0,"byteOffset":96,"byteLength":12}},
                {{"buffer":0,"byteOffset":108,"byteLength":48}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},
                {{"bufferView":1,"componentType":5121,"count":3,"type":"VEC4"}},
                {{"bufferView":2,"componentType":5126,"count":3,"type":"VEC4"}},
                {{"bufferView":3,"componentType":5121,"count":3,"type":"VEC4"}},
                {{"bufferView":4,"componentType":5126,"count":3,"type":"VEC4"}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2,"JOINTS_1":3,"WEIGHTS_1":4}}}}]}}]}}"#,
            len = bin.len(),
            b64 = crate::glb::encode_base64(&bin)
        );
        let scene = parse_gltf(json.as_bytes(), &no_loader).unwrap();
        let skin = scene.meshes[0][0].mesh.skin.as_ref().unwrap();
        // Strongest four: joints 4 (0.3), 5 (0.2), then 1/3/6/7 tie at 0.1 (lowest index wins).
        assert_eq!(skin[0].joints, [4, 5, 1, 3]);
        let total: f32 = skin[0].weights.iter().sum();
        assert!((total - 1.0).abs() < 1e-6);
        assert!((skin[0].weights[0] - 0.3 / 0.7).abs() < 1e-6);
    }

    #[test]
    fn samplers_are_imported_per_texture() {
        // NEAREST = 9728, NEAREST_MIPMAP_NEAREST = 9984, NEAREST_MIPMAP_LINEAR = 9986,
        // LINEAR_MIPMAP_LINEAR = 9987, CLAMP_TO_EDGE = 33071, MIRRORED_REPEAT = 33648.
        let json = r#"{"asset":{"version":"2.0"},
            "images":[{"uri":"data:image/png;base64,AAAA"}],
            "samplers":[{"magFilter":9728,"minFilter":9984,"wrapS":33071,"wrapT":33648},
                        {"minFilter":9986},{"minFilter":9987,"wrapT":33071}],
            "textures":[{"source":0,"sampler":0},{"source":0,"sampler":1},
                        {"source":0,"sampler":2},{"source":0}],
            "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0},
                            "metallicRoughnessTexture":{"index":1}},
                          "normalTexture":{"index":2},"occlusionTexture":{"index":3},
                          "emissiveTexture":{"index":0}},{}]}"#;
        // Samplers are read without decoding the (broken) image.
        let scene = parse_gltf_with_options(
            json.as_bytes(),
            &no_loader,
            ParseOptions {
                decode_textures: false,
                ..ParseOptions::default()
            },
        )
        .unwrap();
        let s = scene.materials[0].samplers;
        let pixel = SamplerOptions {
            filter: TextureFilter::Nearest,
            wrap_u: TextureWrap::Clamp,
            wrap_v: TextureWrap::Mirror,
        };
        assert_eq!(s[0], pixel, "base colour");
        assert_eq!(s[4], pixel, "emissive shares the texture");
        assert_eq!(
            s[1],
            SamplerOptions {
                filter: TextureFilter::Nearest,
                ..SamplerOptions::default()
            },
            "only a nearest minification filter"
        );
        assert_eq!(
            s[2],
            SamplerOptions {
                wrap_v: TextureWrap::Clamp,
                ..SamplerOptions::default()
            }
        );
        assert_eq!(
            s[3],
            SamplerOptions::default(),
            "no sampler: glTF's default"
        );
        assert_eq!(scene.materials[1].samplers, [SamplerOptions::default(); 5]);
    }

    #[test]
    fn texture_transforms_are_imported_per_slot() {
        let mut b = GlbBuilder::new();
        let tex = b.add_png_image(checker_png(2));
        let transform = UvTransform {
            offset: Vec2::new(0.5, 0.25),
            rotation: 0.5,
            scale: Vec2::new(2.0, 3.0),
        };
        let mat = b.add_material(GlbMaterial {
            base_color_texture: Some(tex),
            normal_texture: Some(tex),
            occlusion_texture: Some(tex),
            texture_transform: Some(transform),
            ..GlbMaterial::default()
        });
        let mesh = b.add_mesh(
            "M",
            &[(
                &MeshData::cube(1.0),
                Some(mat),
                PrimitiveAttributes::default(),
            )],
        );
        b.add_node(GlbNode {
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        let scene = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap();
        let m = &scene.materials[0];
        assert_eq!(
            m.uv_transforms[0], transform,
            "base color (typed extension)"
        );
        assert_eq!(m.uv_transforms[2], transform, "normal (raw extension)");
        assert_eq!(m.uv_transforms[3], transform, "occlusion (raw extension)");
        assert!(m.uv_transforms[1].is_identity() && m.uv_transforms[4].is_identity());
        // Without decoding textures the transforms are still read.
        let lean = parse_gltf_with_options(
            &b.to_glb().unwrap(),
            &no_loader,
            ParseOptions {
                decode_textures: false,
                ..ParseOptions::default()
            },
        )
        .unwrap();
        assert!(lean.textures.is_empty());
        assert_eq!(lean.materials[0].base_color_texture, None);
        assert_eq!(lean.materials[0].uv_transforms[0], transform);
        // Garbage values fall back to the identity's components.
        let json = r#"{"asset":{"version":"2.0"},"extensionsUsed":["KHR_texture_transform"],
            "images":[{"uri":"data:image/png;base64,AAAA"}],"textures":[{"source":0}],
            "materials":[{"normalTexture":{"index":0,"extensions":{"KHR_texture_transform":{"offset":"x","scale":[1e40,2],"rotation":1}}}}]}"#;
        let t = extension_transform(
            gltf::json::deserialize::from_str::<gltf::json::Value>(json)
                .unwrap()
                .pointer("/materials/0/normalTexture/extensions/KHR_texture_transform"),
        );
        assert_eq!(t.offset, Vec2::ZERO);
        assert_eq!(t.rotation, 1.0);
        assert_eq!(t.scale, Vec2::ONE);
    }

    #[test]
    fn oversized_morph_target_accessors_are_rejected_before_reading() {
        // POSITION has 3 elements; the morph target claims a billion (sparse, no data).
        let mut bin: Vec<u8> = Vec::new();
        for c in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&c.to_le_bytes());
        }
        bin.extend_from_slice(&0u32.to_le_bytes());
        for c in [0.0f32; 3] {
            bin.extend_from_slice(&c.to_le_bytes());
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},
            "buffers":[{{"byteLength":{len},"uri":"data:application/octet-stream;base64,{b64}"}}],
            "bufferViews":[{{"buffer":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":4}},
                {{"buffer":0,"byteOffset":40,"byteLength":12}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},
                {{"componentType":5126,"count":1000000000,"type":"VEC3","min":[0,0,0],"max":[0,0,0],
                  "sparse":{{"count":1,"indices":{{"bufferView":1,"componentType":5125}},"values":{{"bufferView":2}}}}}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"targets":[{{"POSITION":1}}]}}]}}]}}"#,
            len = bin.len(),
            b64 = crate::glb::encode_base64(&bin)
        );
        let start = std::time::Instant::now();
        let err = parse_gltf(json.as_bytes(), &no_loader).unwrap_err();
        assert!(err.to_string().contains("morph target 0"), "{err}");
        assert!(start.elapsed().as_secs() < 2);
    }

    #[test]
    fn broken_animation_and_skin_data_are_errors() {
        // An inverse bind matrix count that differs from the joint count makes the skin
        // unusable without failing the import.
        let mut b = GlbBuilder::new();
        let m = b.add_mesh(
            "M",
            &[(
                &crate::samples::arm_mesh(),
                None,
                PrimitiveAttributes::default(),
            )],
        );
        let joints: Vec<usize> = (0..3).map(|_| b.add_node(GlbNode::default())).collect();
        let skin = b.add_skin(&joints, &[Mat4::IDENTITY; 2]);
        b.add_node(GlbNode {
            mesh: Some(m),
            skin: Some(skin),
            ..GlbNode::default()
        });
        let scene = parse_gltf(&b.to_glb().unwrap(), &no_loader).unwrap();
        assert_eq!(scene.nodes[3].skin, None);
        assert!(
            scene.warnings[0].contains("2 inverse bind matrices for 3 joints"),
            "{:?}",
            scene.warnings
        );
        // A channel whose sampler output accessor points past the buffer fails validation.
        let json = r#"{"asset":{"version":"2.0"},"nodes":[{}],
            "buffers":[{"byteLength":8,"uri":"data:application/octet-stream;base64,AAAAAAAAgD8="}],
            "bufferViews":[{"buffer":0,"byteLength":8}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":2,"type":"SCALAR","min":[0],"max":[1]},
                         {"bufferView":7,"componentType":5126,"count":2,"type":"VEC3"}],
            "animations":[{"channels":[{"sampler":0,"target":{"node":0,"path":"translation"}}],
                           "samplers":[{"input":0,"output":1}]}]}"#;
        assert!(parse_gltf(json.as_bytes(), &no_loader).is_err());
    }

    /// A 2x2 lossless WebP image of one color.
    fn solid_webp(rgba: [u8; 4]) -> Vec<u8> {
        use image::ImageEncoder;
        let mut out = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut out)
            .write_image(&rgba.repeat(4), 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    /// A one-cube model whose material samples texture 0 (a red PNG); image 1 is a blue
    /// WebP. Returns the GLB's JSON and binary chunk for editing.
    fn webp_model() -> (gltf::json::Value, Option<Vec<u8>>) {
        let mut b = GlbBuilder::new();
        let mut png = Vec::new();
        for _ in 0..4 {
            png.extend_from_slice(&[255, 0, 0, 255]);
        }
        let red = b.add_png_image(crate::glb::encode_png(2, 2, &png).unwrap());
        b.add_png_image(solid_webp([0, 0, 255, 255]));
        let mat = b.add_material(GlbMaterial {
            base_color_texture: Some(red),
            ..GlbMaterial::default()
        });
        let mesh = b.add_mesh(
            "Cube",
            &[(
                &MeshData::cube(1.0),
                Some(mat),
                PrimitiveAttributes::default(),
            )],
        );
        let node = b.add_node(GlbNode {
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![node]);
        let glb = b.to_glb().unwrap();
        let parsed = gltf::Glb::from_slice(&glb).unwrap();
        let mut json: gltf::json::Value =
            gltf::json::deserialize::from_slice(&parsed.json).unwrap();
        json["images"][1]["mimeType"] = "image/webp".into();
        json["extensionsUsed"] = gltf::json::Value::Array(vec!["EXT_texture_webp".into()]);
        json["textures"][0]["extensions"] = gltf::json::Value::Object(Default::default());
        json["textures"][0]["extensions"]["EXT_texture_webp"] =
            gltf::json::Value::Object(Default::default());
        json["textures"][0]["extensions"]["EXT_texture_webp"]["source"] = 1.into();
        (json, parsed.bin.map(|b| b.into_owned()))
    }

    #[test]
    fn webp_textures_are_decoded() {
        let base_color = |glb: &[u8]| {
            let scene = parse_gltf(glb, &no_loader).unwrap();
            let tex = scene.materials[0].base_color_texture.unwrap();
            scene.textures[tex].image.pixels[..4].to_vec()
        };
        // The WebP image wins over the PNG fallback in `source`.
        let (json, bin) = webp_model();
        let edited = glb_from_json(&gltf::json::serialize::to_string(&json).unwrap(), bin);
        assert_eq!(base_color(&edited), [0, 0, 255, 255]);

        // A WebP-only texture (no fallback; the extension is required): the gltf crate
        // alone refuses the document.
        let (mut json, bin) = webp_model();
        json["textures"][0]
            .as_object_mut()
            .unwrap()
            .remove("source");
        json["extensionsRequired"] = json["extensionsUsed"].clone();
        let edited = glb_from_json(&gltf::json::serialize::to_string(&json).unwrap(), bin);
        assert!(gltf::Gltf::from_slice(&edited).is_err());
        assert_eq!(base_color(&edited), [0, 0, 255, 255]);

        // A broken WebP is a decode error like any broken image, never a panic.
        let (json, bin) = webp_model();
        let mut bin = bin.unwrap();
        let webp = solid_webp([0, 0, 255, 255]);
        let at = bin.windows(4).position(|w| w == b"RIFF").unwrap();
        bin[at + 12..at + webp.len()].fill(0xAB);
        let edited = glb_from_json(&gltf::json::serialize::to_string(&json).unwrap(), Some(bin));
        assert!(matches!(
            parse_gltf(&edited, &no_loader),
            Err(RenderError::ImageDecode(_))
        ));
        assert!(crate::image_data::decode_rgba8(&solid_webp([1, 2, 3, 255])).is_ok());
    }

    #[test]
    fn omi_physics_bodies_and_shapes_are_read() {
        use crate::gltf_physics::{GltfMotionType, GltfPhysicsShape};
        use gltf::json::Value;
        let mut b = GlbBuilder::new();
        let cube = MeshData::cube(1.0);
        let visual = b.add_mesh("Visual", &[(&cube, None, PrimitiveAttributes::default())]);
        // A collision mesh no node draws, as Godot exports trimesh shapes.
        b.add_mesh(
            "Collision",
            &[(&cube, None, PrimitiveAttributes::default())],
        );
        let names = ["Collider", "Visual", "Trigger", "Bad", "Missing", "Plain"];
        let children: Vec<usize> = names
            .iter()
            .map(|n| {
                b.add_node(GlbNode {
                    name: (*n).into(),
                    mesh: (*n == "Visual").then_some(visual),
                    ..GlbNode::default()
                })
            })
            .collect();
        let body = b.add_node(GlbNode {
            name: "Body".into(),
            children: children.clone(),
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![body]);
        let glb = b.to_glb().unwrap();
        let parsed = gltf::Glb::from_slice(&glb).unwrap();
        let mut json: Value = gltf::json::deserialize::from_slice(&parsed.json).unwrap();
        let v = |s: &str| -> Value { gltf::json::deserialize::from_str(s).unwrap() };
        json["extensionsUsed"] = v(r#"["OMI_physics_shape", "OMI_physics_body"]"#);
        json["extensions"] = v(r#"{"OMI_physics_shape": {"shapes": [
            {"type": "trimesh", "trimesh": {"mesh": 1}},
            {"type": "box", "box": {"size": [2, 4, 6]}},
            {"type": "capsule", "capsule": {"radius": 0.5, "height": 3}},
            {"type": "sphere", "sphere": {"radius": -1}},
            {"type": "convex", "convex": {"mesh": 7}},
            {"type": "cone"},
            {"type": "cylinder"},
            {"type": "convex", "convex": {"mesh": 0}}
        ]}}"#);
        let set = |json: &mut Value, node: usize, body: &str| {
            json["nodes"][node]["extensions"] = v(&format!(r#"{{"OMI_physics_body": {body}}}"#));
        };
        set(
            &mut json,
            body,
            r#"{"motion": {"type": "dynamic", "mass": 5, "linearVelocity": [1, 0, 0],
                "centerOfMass": [0, 1, 0], "gravityFactor": 0.5}, "collider": {"shape": 1}}"#,
        );
        set(&mut json, children[0], r#"{"collider": {"shape": 0}}"#);
        set(
            &mut json,
            children[1],
            r#"{"collider": {"shape": 7}, "trigger": {"shape": 6}}"#,
        );
        set(&mut json, children[2], r#"{"trigger": {"shape": 2}}"#);
        set(&mut json, children[3], r#"{"collider": {"shape": 3}}"#);
        set(
            &mut json,
            children[4],
            r#"{"collider": {"shape": 99}, "motion": {"type": "floating"}}"#,
        );
        let edited = glb_from_json(
            &gltf::json::serialize::to_string(&json).unwrap(),
            parsed.bin.map(|b| b.into_owned()),
        );
        let scene = parse_gltf(&edited, &no_loader).unwrap();
        let physics = |i: usize| scene.nodes[i].physics;

        let root = physics(body).unwrap();
        let motion = root.motion.unwrap();
        assert_eq!(motion.kind, GltfMotionType::Dynamic);
        assert_eq!(motion.mass, Some(5.0));
        assert_eq!(motion.linear_velocity, Vec3::X);
        assert_eq!(motion.center_of_mass, Some(Vec3::Y));
        assert_eq!(motion.gravity_factor, 0.5);
        assert_eq!(
            root.collider,
            Some(GltfPhysicsShape::Box {
                size: Vec3::new(2.0, 4.0, 6.0)
            })
        );
        assert_eq!(
            physics(children[0]).unwrap().collider,
            Some(GltfPhysicsShape::Trimesh { mesh: 1 })
        );
        let visual_node = physics(children[1]).unwrap();
        assert_eq!(
            visual_node.collider,
            Some(GltfPhysicsShape::Convex { mesh: 0 })
        );
        assert_eq!(
            visual_node.trigger,
            Some(GltfPhysicsShape::Cylinder {
                radius: 0.5,
                height: 2.0
            }),
            "defaults from the specification"
        );
        let trigger = physics(children[2]).unwrap();
        assert_eq!(
            trigger.trigger,
            Some(GltfPhysicsShape::Capsule {
                radius: 0.5,
                height: 3.0
            })
        );
        assert!(trigger.collider.is_none() && trigger.motion.is_none());
        // Invalid shapes and references leave the node without physics.
        assert_eq!(physics(children[3]), None);
        assert_eq!(physics(children[4]), None);
        assert_eq!(physics(children[5]), None);
        // The collision mesh is imported even though no node draws it.
        assert_eq!(scene.meshes.len(), 2);
        assert!(!scene.meshes[1].is_empty());
        let warnings = scene.warnings.join("\n");
        for expected in [
            "shape 3: sphere radius must be a positive number",
            "shape 4: mesh 7 does not exist",
            "shape 5: unknown shape type `cone`",
            "collider shape 3 is missing or invalid",
            "collider shape 99 is missing or invalid",
            "unknown motion type `floating`",
        ] {
            assert!(warnings.contains(expected), "{expected}\n{warnings}");
        }
        // The builder writes the extensions itself (the sample model).
        let yard = parse_gltf(&crate::samples::physics_yard_glb().unwrap(), &no_loader).unwrap();
        let with: Vec<&str> = yard
            .nodes
            .iter()
            .filter(|n| n.physics.is_some())
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(
            with,
            [
                "GroundCollider",
                "Terrain",
                "CrateCollider",
                "Crate",
                "Zone"
            ]
        );
        assert!(yard.warnings.is_empty(), "{:?}", yard.warnings);
        // Without the extensions nothing has physics.
        let plain = parse_gltf(&glb, &no_loader).unwrap();
        assert!(plain.nodes.iter().all(|n| n.physics.is_none()));
        assert!(plain.warnings.is_empty());
    }

    fn node(name: &str, parent: Option<usize>, translation: Vec3, mesh: Option<usize>) -> GltfNode {
        GltfNode {
            name: name.into(),
            parent,
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            mesh,
            skin: None,
            weights: Vec::new(),
            visible: true,
            physics: None,
        }
    }

    /// Baking an import scale and up-axis turn changes the roots (and their animation)
    /// only: children and meshes stay as in the file, and the model's bounds follow.
    #[test]
    fn root_transform_bakes_into_roots_and_their_channels() {
        let mut scene = GltfScene {
            nodes: vec![
                node("root", None, Vec3::new(0.0, 0.0, 10.0), None),
                node("child", Some(0), Vec3::new(0.0, 5.0, 0.0), Some(0)),
                node("other_root", None, Vec3::new(100.0, 0.0, 0.0), Some(0)),
            ],
            meshes: vec![vec![GltfPrimitive {
                mesh: MeshData::cuboid(Vec3::splat(100.0)),
                material: None,
            }]],
            animations: vec![GltfAnimation {
                name: "walk".into(),
                channels: vec![
                    GltfChannel {
                        node: 0,
                        path: GltfAnimationPath::Translation,
                        interpolation: GltfInterpolation::Linear,
                        times: vec![0.0, 1.0],
                        values: vec![0.0, 0.0, 10.0, 0.0, 0.0, 20.0],
                    },
                    GltfChannel {
                        node: 0,
                        path: GltfAnimationPath::Scale,
                        interpolation: GltfInterpolation::Step,
                        times: vec![0.0],
                        values: vec![2.0, 2.0, 2.0],
                    },
                    GltfChannel {
                        node: 1,
                        path: GltfAnimationPath::Translation,
                        interpolation: GltfInterpolation::Linear,
                        times: vec![0.0],
                        values: vec![0.0, 5.0, 0.0],
                    },
                ],
            }],
            ..GltfScene::default()
        };
        let (lo, hi) = scene.bounds().unwrap();
        assert!((hi.x - lo.x - 200.0).abs() < 1e-3, "{lo} {hi}");
        let z_up = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        scene.bake_root_transform(z_up, 0.01);
        let eps = 1e-5;
        // -90 degrees about X turns the file's +Z (up in a Z-up file) into +Y.
        assert!((scene.nodes[0].translation - Vec3::new(0.0, 0.1, 0.0)).length() < eps);
        assert!((scene.nodes[0].scale - Vec3::splat(0.01)).length() < eps);
        assert!((scene.nodes[2].translation - Vec3::new(1.0, 0.0, 0.0)).length() < eps);
        assert_eq!(
            scene.nodes[1].translation,
            Vec3::new(0.0, 5.0, 0.0),
            "children keep theirs"
        );
        let ch = &scene.animations[0].channels;
        assert!((Vec3::from_slice(&ch[0].values[3..6]) - Vec3::new(0.0, 0.2, 0.0)).length() < eps);
        assert!((ch[1].values[0] - 0.02).abs() < eps);
        assert_eq!(
            ch[2].values,
            vec![0.0, 5.0, 0.0],
            "child channels untouched"
        );
        let (lo, hi) = scene.bounds().unwrap();
        assert!((hi.x - lo.x - 2.0).abs() < 1e-3, "{lo} {hi}");
        // Identity, invalid scales: nothing changes.
        let before = scene.clone();
        scene.bake_root_transform(Quat::IDENTITY, 1.0);
        scene.bake_root_transform(Quat::IDENTITY, f32::NAN);
        scene.bake_root_transform(Quat::IDENTITY, -2.0);
        assert_eq!(scene, before);
    }

    #[test]
    fn world_matrices_survive_cycles_and_bad_parents() {
        let locals = vec![Mat4::from_translation(Vec3::X); 4];
        let w = node_world_matrices(&[None, Some(0), Some(3), Some(2)], &locals);
        assert_eq!(w[1].transform_point3(Vec3::ZERO), Vec3::new(2.0, 0.0, 0.0));
        assert!(w[2].is_finite() && w[3].is_finite());
        let w = node_world_matrices(&[Some(9)], &locals[..1]);
        assert_eq!(w[0], locals[0]);
    }
}
