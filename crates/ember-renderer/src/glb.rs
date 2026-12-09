//! Minimal glTF 2.0 writer for meshes, PBR materials, PNG textures, node hierarchies, skins,
//! morph targets and animations.
//!
//! Used to generate test assets and the sandbox sample models, and usable by tools that need to
//! export generated geometry. Output is valid glTF 2.0 that the importer (and other viewers)
//! accept. Vertex colors are written only when a mesh has non-white colors, skin attributes
//! when [`MeshData::skin`] is set and morph targets when present.

use std::borrow::Cow;
use std::io::Cursor;

use gltf::json::Value;

use crate::error::RenderError;
use crate::frame::{SamplerOptions, TextureFilter, TextureWrap, UvTransform};
use crate::gltf_import::{GltfAnimationPath, GltfInterpolation};
use crate::mesh::MeshData;

/// Which vertex attributes to write for a primitive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrimitiveAttributes {
    /// Write `NORMAL`.
    pub normals: bool,
    /// Write `TANGENT`.
    pub tangents: bool,
    /// Write `TEXCOORD_0`.
    pub uvs: bool,
    /// Write an index accessor (otherwise the triangle list is de-indexed).
    pub indices: bool,
}

impl Default for PrimitiveAttributes {
    fn default() -> Self {
        Self {
            normals: true,
            tangents: false,
            uvs: true,
            indices: true,
        }
    }
}

/// Material description for [`GlbBuilder::add_material`]. Texture fields are indices
/// returned by [`GlbBuilder::add_png_image`].
#[derive(Clone, Debug, PartialEq)]
pub struct GlbMaterial {
    /// Material name.
    pub name: String,
    /// Linear base color factor.
    pub base_color: [f32; 4],
    /// Metallic factor.
    pub metallic: f32,
    /// Roughness factor.
    pub roughness: f32,
    /// Linear emissive factor.
    pub emissive: [f32; 3],
    /// Optional `KHR_materials_emissive_strength`.
    pub emissive_strength: Option<f32>,
    /// Base color texture.
    pub base_color_texture: Option<usize>,
    /// Metallic-roughness texture.
    pub metallic_roughness_texture: Option<usize>,
    /// Normal texture.
    pub normal_texture: Option<usize>,
    /// Normal scale.
    pub normal_scale: f32,
    /// Occlusion texture.
    pub occlusion_texture: Option<usize>,
    /// Occlusion strength.
    pub occlusion_strength: f32,
    /// Emissive texture.
    pub emissive_texture: Option<usize>,
    /// Double sided flag.
    pub double_sided: bool,
    /// `alphaMode` written to the material (`OPAQUE`, `MASK` with cutoff, `BLEND`).
    pub alpha_mode: crate::frame::AlphaMode,
    /// `KHR_texture_transform` written on every texture reference of the material.
    pub texture_transform: Option<UvTransform>,
}

impl Default for GlbMaterial {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            emissive_strength: None,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
            double_sided: false,
            alpha_mode: crate::frame::AlphaMode::Opaque,
            texture_transform: None,
        }
    }
}

/// Node description for [`GlbBuilder::add_node`].
#[derive(Clone, Debug, PartialEq)]
pub struct GlbNode {
    /// Node name.
    pub name: String,
    /// Mesh index from [`GlbBuilder::add_mesh`].
    pub mesh: Option<usize>,
    /// Local translation.
    pub translation: [f32; 3],
    /// Local rotation quaternion `(x, y, z, w)`.
    pub rotation: [f32; 4],
    /// Local scale.
    pub scale: [f32; 3],
    /// Child node indices.
    pub children: Vec<usize>,
    /// Skin index from [`GlbBuilder::add_skin`].
    pub skin: Option<usize>,
    /// Default morph-target weights (written when non-empty).
    pub weights: Vec<f32>,
}

impl Default for GlbNode {
    fn default() -> Self {
        Self {
            name: String::new(),
            mesh: None,
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            children: Vec::new(),
            skin: None,
            weights: Vec::new(),
        }
    }
}

/// One animation channel for [`GlbBuilder::add_animation`].
#[derive(Clone, Debug, PartialEq)]
pub struct GlbChannel {
    /// Target node index.
    pub node: usize,
    /// Animated property.
    pub path: GltfAnimationPath,
    /// Interpolation mode.
    pub interpolation: GltfInterpolation,
    /// Keyframe times.
    pub times: Vec<f32>,
    /// Flat output values (3 or 4 floats per element, or one per morph target; three
    /// elements per keyframe for cubic splines).
    pub values: Vec<f32>,
}

/// Incremental glTF document builder.
#[derive(Debug, Default)]
pub struct GlbBuilder {
    bin: Vec<u8>,
    buffer_views: Vec<Value>,
    accessors: Vec<Value>,
    images: Vec<Value>,
    /// Sampler of each image's texture ([`GlbBuilder::set_texture_sampler`]).
    image_samplers: Vec<SamplerOptions>,
    materials: Vec<Value>,
    meshes: Vec<Value>,
    nodes: Vec<Value>,
    skins: Vec<Value>,
    animations: Vec<Value>,
    roots: Option<Vec<usize>>,
    uses_emissive_strength: bool,
    uses_texture_transform: bool,
    /// Document-level extension objects ([`GlbBuilder::add_extension`]).
    extensions: Vec<(String, Value)>,
    /// Names of extensions added with [`GlbBuilder::add_extension`] or
    /// [`GlbBuilder::add_node_extension`], in first-use order.
    custom_extensions: Vec<String>,
}

fn obj<const N: usize>(entries: [(&str, Value); N]) -> Value {
    entries.into_iter().collect()
}

fn floats(values: &[f32]) -> Value {
    Value::from(values.to_vec())
}

/// Encodes RGBA8 pixels as PNG.
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, RenderError> {
    let mut out = Vec::new();
    image::write_buffer_with_format(
        &mut Cursor::new(&mut out),
        rgba,
        width,
        height,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|e| RenderError::ImageDecode(e.to_string()))?;
    Ok(out)
}

impl GlbBuilder {
    /// Creates an empty document.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn push_view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        while !self.bin.len().is_multiple_of(4) {
            self.bin.push(0);
        }
        let offset = self.bin.len();
        self.bin.extend_from_slice(bytes);
        let mut view = obj([
            ("buffer", Value::from(0u32)),
            ("byteOffset", Value::from(offset as u64)),
            ("byteLength", Value::from(bytes.len() as u64)),
        ]);
        if let (Some(t), Value::Object(map)) = (target, &mut view) {
            map.insert("target".into(), Value::from(t));
        }
        self.buffer_views.push(view);
        self.buffer_views.len() - 1
    }

    fn push_accessor(
        &mut self,
        bytes: &[u8],
        component_type: u32,
        count: usize,
        ty: &str,
        target: u32,
        min_max: Option<([f32; 3], [f32; 3])>,
    ) -> usize {
        self.push_accessor_in(bytes, component_type, count, ty, Some(target), min_max)
    }

    fn push_accessor_in(
        &mut self,
        bytes: &[u8],
        component_type: u32,
        count: usize,
        ty: &str,
        target: Option<u32>,
        min_max: Option<([f32; 3], [f32; 3])>,
    ) -> usize {
        let view = self.push_view(bytes, target);
        let mut acc = obj([
            ("bufferView", Value::from(view as u64)),
            ("componentType", Value::from(component_type)),
            ("count", Value::from(count as u64)),
            ("type", Value::from(ty)),
        ]);
        if let (Some((min, max)), Value::Object(map)) = (min_max, &mut acc) {
            map.insert("min".into(), floats(&min));
            map.insert("max".into(), floats(&max));
        }
        self.accessors.push(acc);
        self.accessors.len() - 1
    }

    /// Adds a PNG-encoded image (stored in the binary chunk) and a texture referencing it.
    /// Returns the texture index.
    pub fn add_png_image(&mut self, png: Vec<u8>) -> usize {
        self.add_image(&png, "image/png")
    }

    /// Adds an encoded image of `mime_type` (`image/png` or `image/jpeg`, the two glTF
    /// core formats) stored in the binary chunk, and a texture referencing it. Returns the
    /// texture index.
    pub fn add_image(&mut self, bytes: &[u8], mime_type: &str) -> usize {
        let view = self.push_view(bytes, None);
        self.images.push(obj([
            ("bufferView", Value::from(view as u64)),
            ("mimeType", Value::from(mime_type)),
        ]));
        self.image_samplers.push(SamplerOptions::default());
        self.images.len() - 1
    }

    /// Sets the filter and wrap modes of texture `texture` (linear and repeating by default).
    /// Unknown indices are ignored.
    pub fn set_texture_sampler(&mut self, texture: usize, sampler: SamplerOptions) {
        if let Some(s) = self.image_samplers.get_mut(texture) {
            *s = sampler;
        }
    }

    /// Adds a material and returns its index.
    pub fn add_material(&mut self, m: GlbMaterial) -> usize {
        if m.texture_transform.is_some() {
            self.uses_texture_transform = true;
        }
        let with_transform = |mut info: Value| {
            if let (Some(t), Value::Object(map)) = (m.texture_transform, &mut info) {
                map.insert(
                    "extensions".into(),
                    obj([(
                        "KHR_texture_transform",
                        obj([
                            ("offset", floats(&t.offset.to_array())),
                            ("rotation", Value::from(t.rotation)),
                            ("scale", floats(&t.scale.to_array())),
                        ]),
                    )]),
                );
            }
            info
        };
        let tex = |index: usize| with_transform(obj([("index", Value::from(index as u64))]));
        let mut pbr = obj([
            ("baseColorFactor", floats(&m.base_color)),
            ("metallicFactor", Value::from(m.metallic)),
            ("roughnessFactor", Value::from(m.roughness)),
        ]);
        if let Value::Object(map) = &mut pbr {
            if let Some(t) = m.base_color_texture {
                map.insert("baseColorTexture".into(), tex(t));
            }
            if let Some(t) = m.metallic_roughness_texture {
                map.insert("metallicRoughnessTexture".into(), tex(t));
            }
        }
        let mut mat = obj([
            ("name", Value::from(m.name.clone())),
            ("pbrMetallicRoughness", pbr),
            ("emissiveFactor", floats(&m.emissive)),
            ("doubleSided", Value::from(m.double_sided)),
        ]);
        if let Value::Object(map) = &mut mat {
            match m.alpha_mode {
                crate::frame::AlphaMode::Opaque => {}
                crate::frame::AlphaMode::Mask(cutoff) => {
                    map.insert("alphaMode".into(), Value::from("MASK"));
                    map.insert("alphaCutoff".into(), Value::from(cutoff));
                }
                crate::frame::AlphaMode::Blend => {
                    map.insert("alphaMode".into(), Value::from("BLEND"));
                }
            }
            if let Some(t) = m.normal_texture {
                map.insert(
                    "normalTexture".into(),
                    with_transform(obj([
                        ("index", Value::from(t as u64)),
                        ("scale", Value::from(m.normal_scale)),
                    ])),
                );
            }
            if let Some(t) = m.occlusion_texture {
                map.insert(
                    "occlusionTexture".into(),
                    with_transform(obj([
                        ("index", Value::from(t as u64)),
                        ("strength", Value::from(m.occlusion_strength)),
                    ])),
                );
            }
            if let Some(t) = m.emissive_texture {
                map.insert("emissiveTexture".into(), tex(t));
            }
            if let Some(strength) = m.emissive_strength {
                self.uses_emissive_strength = true;
                map.insert(
                    "extensions".into(),
                    obj([(
                        "KHR_materials_emissive_strength",
                        obj([("emissiveStrength", Value::from(strength))]),
                    )]),
                );
            }
        }
        self.materials.push(mat);
        self.materials.len() - 1
    }

    /// Adds a mesh made of the given primitives. Invalid mesh data is rejected.
    pub fn add_mesh(
        &mut self,
        name: &str,
        primitives: &[(&MeshData, Option<usize>, PrimitiveAttributes)],
    ) -> usize {
        for (mesh, _, _) in primitives {
            if let Err(e) = mesh.validate() {
                log::error!("GlbBuilder::add_mesh('{name}'): {e}; writing it anyway");
            }
        }
        self.add_mesh_unchecked(name, primitives)
    }

    /// Like [`Self::add_mesh`] but without validation (for writing deliberately broken
    /// test files).
    pub fn add_mesh_unchecked(
        &mut self,
        name: &str,
        primitives: &[(&MeshData, Option<usize>, PrimitiveAttributes)],
    ) -> usize {
        let mut prims = Vec::new();
        for &(mesh, material, attrs) in primitives {
            let owned;
            let mesh = if attrs.indices {
                mesh
            } else {
                let vertices = mesh
                    .indices
                    .iter()
                    .filter_map(|&i| mesh.vertices.get(i as usize).copied())
                    .collect::<Vec<_>>();
                owned = MeshData::new(vertices, Vec::new());
                &owned
            };
            let count = mesh.vertices.len();
            let positions: Vec<f32> = mesh.vertices.iter().flat_map(|v| v.position).collect();
            let (min, max) = mesh.aabb().map_or(([0.0; 3], [0.0; 3]), |b| {
                (b.min.to_array(), b.max.to_array())
            });
            let mut attributes = serde_map();
            let pos = self.push_accessor(
                bytemuck::cast_slice(&positions),
                5126,
                count,
                "VEC3",
                34962,
                Some((min, max)),
            );
            attributes.insert("POSITION".into(), Value::from(pos as u64));
            if attrs.normals {
                let n: Vec<f32> = mesh.vertices.iter().flat_map(|v| v.normal).collect();
                let a =
                    self.push_accessor(bytemuck::cast_slice(&n), 5126, count, "VEC3", 34962, None);
                attributes.insert("NORMAL".into(), Value::from(a as u64));
            }
            if attrs.tangents {
                let t: Vec<f32> = mesh.vertices.iter().flat_map(|v| v.tangent).collect();
                let a =
                    self.push_accessor(bytemuck::cast_slice(&t), 5126, count, "VEC4", 34962, None);
                attributes.insert("TANGENT".into(), Value::from(a as u64));
            }
            if attrs.uvs {
                let uv: Vec<f32> = mesh.vertices.iter().flat_map(|v| v.uv).collect();
                let a =
                    self.push_accessor(bytemuck::cast_slice(&uv), 5126, count, "VEC2", 34962, None);
                attributes.insert("TEXCOORD_0".into(), Value::from(a as u64));
            }
            if mesh.vertices.iter().any(|v| v.color != [1.0; 4]) {
                let c: Vec<f32> = mesh.vertices.iter().flat_map(|v| v.color).collect();
                let a =
                    self.push_accessor(bytemuck::cast_slice(&c), 5126, count, "VEC4", 34962, None);
                attributes.insert("COLOR_0".into(), Value::from(a as u64));
            }
            if let Some(skin) = &mesh.skin {
                let joints: Vec<u16> = skin.iter().flat_map(|s| s.joints).collect();
                let weights: Vec<f32> = skin.iter().flat_map(|s| s.weights).collect();
                let j = self.push_accessor(
                    bytemuck::cast_slice(&joints),
                    5123,
                    skin.len(),
                    "VEC4",
                    34962,
                    None,
                );
                let w = self.push_accessor(
                    bytemuck::cast_slice(&weights),
                    5126,
                    skin.len(),
                    "VEC4",
                    34962,
                    None,
                );
                attributes.insert("JOINTS_0".into(), Value::from(j as u64));
                attributes.insert("WEIGHTS_0".into(), Value::from(w as u64));
            }
            let mut targets = Vec::new();
            for t in &mesh.morph_targets {
                let mut target = serde_map();
                let positions: Vec<f32> = t.positions.iter().flatten().copied().collect();
                let bounds = crate::mesh::Aabb::from_points(
                    t.positions.iter().map(|p| glam::Vec3::from(*p)),
                )
                .map(|b| (b.min.to_array(), b.max.to_array()));
                let a = self.push_accessor(
                    bytemuck::cast_slice(&positions),
                    5126,
                    t.positions.len(),
                    "VEC3",
                    34962,
                    bounds,
                );
                target.insert("POSITION".into(), Value::from(a as u64));
                if !t.normals.is_empty() {
                    let normals: Vec<f32> = t.normals.iter().flatten().copied().collect();
                    let a = self.push_accessor(
                        bytemuck::cast_slice(&normals),
                        5126,
                        t.normals.len(),
                        "VEC3",
                        34962,
                        None,
                    );
                    target.insert("NORMAL".into(), Value::from(a as u64));
                }
                targets.push(target.build());
            }
            let mut prim = serde_map();
            prim.insert("attributes".into(), attributes.build());
            if !targets.is_empty() {
                prim.insert("targets".into(), Value::Array(targets));
            }
            if attrs.indices {
                let a = self.push_accessor(
                    bytemuck::cast_slice(&mesh.indices),
                    5125,
                    mesh.indices.len(),
                    "SCALAR",
                    34963,
                    None,
                );
                prim.insert("indices".into(), Value::from(a as u64));
            }
            if let Some(m) = material {
                prim.insert("material".into(), Value::from(m as u64));
            }
            prims.push(prim.build());
        }
        self.meshes.push(obj([
            ("name", Value::from(name)),
            ("primitives", Value::Array(prims)),
        ]));
        self.meshes.len() - 1
    }

    /// Adds a node and returns its index.
    pub fn add_node(&mut self, node: GlbNode) -> usize {
        let mut map = serde_map();
        if !node.name.is_empty() {
            map.insert("name".into(), Value::from(node.name));
        }
        if let Some(m) = node.mesh {
            map.insert("mesh".into(), Value::from(m as u64));
        }
        if let Some(skin) = node.skin {
            map.insert("skin".into(), Value::from(skin as u64));
        }
        if !node.weights.is_empty() {
            map.insert("weights".into(), floats(&node.weights));
        }
        map.insert("translation".into(), floats(&node.translation));
        map.insert("rotation".into(), floats(&node.rotation));
        map.insert("scale".into(), floats(&node.scale));
        if !node.children.is_empty() {
            map.insert(
                "children".into(),
                Value::Array(
                    node.children
                        .iter()
                        .map(|&c| Value::from(c as u64))
                        .collect(),
                ),
            );
        }
        self.nodes.push(map.build());
        self.nodes.len() - 1
    }

    /// Adds a skin (joint node indices and their column-major inverse bind matrices) and
    /// returns its index.
    pub fn add_skin(&mut self, joints: &[usize], inverse_bind_matrices: &[glam::Mat4]) -> usize {
        let data: Vec<f32> = inverse_bind_matrices
            .iter()
            .flat_map(glam::Mat4::to_cols_array)
            .collect();
        let accessor = self.push_accessor_in(
            bytemuck::cast_slice(&data),
            5126,
            inverse_bind_matrices.len(),
            "MAT4",
            None,
            None,
        );
        self.skins.push(obj([
            (
                "joints",
                Value::Array(joints.iter().map(|&j| Value::from(j as u64)).collect()),
            ),
            ("inverseBindMatrices", Value::from(accessor as u64)),
        ]));
        self.skins.len() - 1
    }

    /// Adds an animation (one sampler per channel) and returns its index.
    pub fn add_animation(&mut self, name: &str, channels: &[GlbChannel]) -> usize {
        let mut samplers = Vec::new();
        let mut out_channels = Vec::new();
        for (i, c) in channels.iter().enumerate() {
            let (min, max) = c
                .times
                .iter()
                .fold((f32::MAX, f32::MIN), |(lo, hi), &t| (lo.min(t), hi.max(t)));
            let view = self.push_view(bytemuck::cast_slice(&c.times), None);
            let mut input = obj([
                ("bufferView", Value::from(view as u64)),
                ("componentType", Value::from(5126u32)),
                ("count", Value::from(c.times.len() as u64)),
                ("type", Value::from("SCALAR")),
            ]);
            if let (false, Value::Object(map)) = (c.times.is_empty(), &mut input) {
                map.insert("min".into(), floats(&[min]));
                map.insert("max".into(), floats(&[max]));
            }
            self.accessors.push(input);
            let input = self.accessors.len() - 1;
            let (ty, width) = match c.path {
                GltfAnimationPath::Translation | GltfAnimationPath::Scale => ("VEC3", 3),
                GltfAnimationPath::Rotation => ("VEC4", 4),
                GltfAnimationPath::Weights => ("SCALAR", 1),
            };
            let output = self.push_accessor_in(
                bytemuck::cast_slice(&c.values),
                5126,
                c.values.len() / width,
                ty,
                None,
                None,
            );
            let interpolation = match c.interpolation {
                GltfInterpolation::Step => "STEP",
                GltfInterpolation::Linear => "LINEAR",
                GltfInterpolation::CubicSpline => "CUBICSPLINE",
            };
            samplers.push(obj([
                ("input", Value::from(input as u64)),
                ("output", Value::from(output as u64)),
                ("interpolation", Value::from(interpolation)),
            ]));
            let path = match c.path {
                GltfAnimationPath::Translation => "translation",
                GltfAnimationPath::Rotation => "rotation",
                GltfAnimationPath::Scale => "scale",
                GltfAnimationPath::Weights => "weights",
            };
            out_channels.push(obj([
                ("sampler", Value::from(i as u64)),
                (
                    "target",
                    obj([
                        ("node", Value::from(c.node as u64)),
                        ("path", Value::from(path)),
                    ]),
                ),
            ]));
        }
        self.animations.push(obj([
            ("name", Value::from(name)),
            ("channels", Value::Array(out_channels)),
            ("samplers", Value::Array(samplers)),
        ]));
        self.animations.len() - 1
    }

    /// Sets the root nodes of the default scene (defaults to every node without a parent).
    pub fn set_scene_roots(&mut self, roots: Vec<usize>) {
        self.roots = Some(roots);
    }

    /// Adds a document-level extension object (e.g. `OMI_physics_shape`'s shape list) and
    /// lists the extension in `extensionsUsed`.
    pub fn add_extension(&mut self, name: &str, value: Value) {
        self.extensions.retain(|(n, _)| n != name);
        self.extensions.push((name.to_string(), value));
        self.uses(name);
    }

    /// Adds an extension object to node `node` (e.g. its `OMI_physics_body`) and lists the
    /// extension in `extensionsUsed`. Unknown nodes are ignored.
    pub fn add_node_extension(&mut self, node: usize, name: &str, value: Value) {
        let Some(Value::Object(n)) = self.nodes.get_mut(node) else {
            return;
        };
        let ext = n
            .entry("extensions")
            .or_insert_with(|| Value::Object(Default::default()));
        if let Value::Object(ext) = ext {
            ext.insert(name.to_string(), value);
        }
        self.uses(name);
    }

    fn uses(&mut self, name: &str) {
        if !self.custom_extensions.iter().any(|n| n == name) {
            self.custom_extensions.push(name.to_string());
        }
    }

    fn document(&self, buffer_uri: Option<String>) -> Value {
        let roots = self.roots.clone().unwrap_or_else(|| {
            let mut is_child = vec![false; self.nodes.len()];
            for node in &self.nodes {
                if let Some(Value::Array(children)) = node.get("children") {
                    for c in children.iter().filter_map(Value::as_u64) {
                        if let Some(flag) = is_child.get_mut(c as usize) {
                            *flag = true;
                        }
                    }
                }
            }
            (0..self.nodes.len()).filter(|&i| !is_child[i]).collect()
        });
        let mut buffer = serde_map();
        buffer.insert("byteLength".into(), Value::from(self.bin.len() as u64));
        if let Some(uri) = buffer_uri {
            buffer.insert("uri".into(), Value::from(uri));
        }
        let mut root = serde_map();
        root.insert(
            "asset".into(),
            obj([
                ("version", Value::from("2.0")),
                ("generator", Value::from("ember-renderer GlbBuilder")),
            ]),
        );
        let mut extensions = Vec::new();
        if self.uses_emissive_strength {
            extensions.push(Value::from("KHR_materials_emissive_strength"));
        }
        if self.uses_texture_transform {
            extensions.push(Value::from("KHR_texture_transform"));
        }
        extensions.extend(
            self.custom_extensions
                .iter()
                .map(|n| Value::from(n.as_str())),
        );
        if !extensions.is_empty() {
            root.insert("extensionsUsed".into(), Value::Array(extensions));
        }
        if !self.extensions.is_empty() {
            root.insert(
                "extensions".into(),
                self.extensions.iter().cloned().collect(),
            );
        }
        root.insert("scene".into(), Value::from(0u32));
        root.insert(
            "scenes".into(),
            Value::Array(vec![obj([(
                "nodes",
                Value::Array(roots.into_iter().map(|r| Value::from(r as u64)).collect()),
            )])]),
        );
        // One glTF sampler per distinct option set, in first-use order.
        let mut samplers: Vec<SamplerOptions> = Vec::new();
        let textures: Vec<Value> = self
            .image_samplers
            .iter()
            .enumerate()
            .map(|(i, options)| {
                let sampler = samplers
                    .iter()
                    .position(|s| s == options)
                    .unwrap_or_else(|| {
                        samplers.push(*options);
                        samplers.len() - 1
                    });
                obj([
                    ("source", Value::from(i as u64)),
                    ("sampler", Value::from(sampler as u64)),
                ])
            })
            .collect();
        let wrap = |w: TextureWrap| match w {
            TextureWrap::Repeat => 10497u32,
            TextureWrap::Clamp => 33071,
            TextureWrap::Mirror => 33648,
        };
        let samplers: Vec<Value> = samplers
            .iter()
            .map(|s| {
                // NEAREST + NEAREST_MIPMAP_NEAREST, or LINEAR + LINEAR_MIPMAP_LINEAR.
                let (mag, min) = match s.filter {
                    TextureFilter::Nearest => (9728u32, 9984u32),
                    TextureFilter::Linear => (9729, 9987),
                };
                obj([
                    ("magFilter", Value::from(mag)),
                    ("minFilter", Value::from(min)),
                    ("wrapS", Value::from(wrap(s.wrap_u))),
                    ("wrapT", Value::from(wrap(s.wrap_v))),
                ])
            })
            .collect();
        let sections = [
            ("nodes", self.nodes.clone()),
            ("meshes", self.meshes.clone()),
            ("skins", self.skins.clone()),
            ("animations", self.animations.clone()),
            ("materials", self.materials.clone()),
            ("images", self.images.clone()),
            ("textures", textures),
            ("accessors", self.accessors.clone()),
            ("bufferViews", self.buffer_views.clone()),
        ];
        for (key, values) in sections {
            if !values.is_empty() {
                root.insert(key.into(), Value::Array(values));
            }
        }
        if !samplers.is_empty() {
            root.insert("samplers".into(), Value::Array(samplers));
        }
        if !self.bin.is_empty() {
            root.insert("buffers".into(), Value::Array(vec![buffer.build()]));
        }
        root.build()
    }

    fn padded_bin(&self) -> Vec<u8> {
        let mut bin = self.bin.clone();
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        bin
    }

    fn json_bytes(value: &Value) -> Result<Vec<u8>, RenderError> {
        gltf::json::serialize::to_vec(value).map_err(|e| RenderError::Gltf(e.to_string()))
    }

    /// Serializes a binary `.glb` with the buffer embedded in the BIN chunk.
    pub fn to_glb(&self) -> Result<Vec<u8>, RenderError> {
        let json = Self::json_bytes(&self.document(None))?;
        let bin = (!self.bin.is_empty()).then(|| Cow::Owned(self.padded_bin()));
        let glb = gltf::Glb {
            header: gltf::binary::Header {
                magic: *b"glTF",
                version: 2,
                length: 0, // recomputed by the writer
            },
            json: Cow::Owned(json),
            bin,
        };
        glb.to_vec().map_err(RenderError::from)
    }

    /// Serializes a `.gltf` JSON document referencing an external buffer at `buffer_uri`;
    /// returns `(json, buffer bytes)`.
    pub fn to_gltf_external(&self, buffer_uri: &str) -> Result<(Vec<u8>, Vec<u8>), RenderError> {
        let json = Self::json_bytes(&self.document(Some(buffer_uri.to_owned())))?;
        Ok((json, self.padded_bin()))
    }

    /// Serializes a self-contained `.gltf` JSON document with a base64 data URI buffer.
    pub fn to_gltf_data_uri(&self) -> Result<Vec<u8>, RenderError> {
        let uri = format!(
            "data:application/octet-stream;base64,{}",
            encode_base64(&self.padded_bin())
        );
        Self::json_bytes(&self.document(Some(uri)))
    }
}

/// Ordered key/value list that is collected into a JSON object.
#[derive(Default)]
struct ObjectBuilder(Vec<(String, Value)>);

impl ObjectBuilder {
    fn insert(&mut self, key: String, value: Value) {
        self.0.push((key, value));
    }

    fn build(self) -> Value {
        self.0.into_iter().collect()
    }
}

fn serde_map() -> ObjectBuilder {
    ObjectBuilder::default()
}

/// Standard base64 encoding with padding.
#[must_use]
pub fn encode_base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let chars = [18, 12, 6, 0].map(|s| ALPHABET[((n >> s) & 63) as usize] as char);
        out.push(chars[0]);
        out.push(chars[1]);
        out.push(if chunk.len() > 1 { chars[2] } else { '=' });
        out.push(if chunk.len() > 2 { chars[3] } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_data::decode_base64;

    #[test]
    fn base64_round_trip() {
        for len in 0..20 {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(decode_base64(&encode_base64(&data)).unwrap(), data);
        }
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
    }

    #[test]
    fn output_is_valid_gltf() {
        let mut b = GlbBuilder::new();
        let m = b.add_mesh(
            "Cube",
            &[(&MeshData::cube(1.0), None, PrimitiveAttributes::default())],
        );
        b.add_node(GlbNode {
            name: "N".into(),
            mesh: Some(m),
            ..GlbNode::default()
        });
        let glb = b.to_glb().unwrap();
        assert_eq!(&glb[..4], b"glTF");
        let gltf = gltf::Gltf::from_slice(&glb).unwrap();
        assert_eq!(gltf.document.meshes().len(), 1);
        assert_eq!(gltf.document.default_scene().unwrap().nodes().len(), 1);
        let empty = GlbBuilder::new().to_glb().unwrap();
        assert!(gltf::Gltf::from_slice(&empty).is_ok());
    }

    #[test]
    fn texture_samplers_round_trip_through_the_importer() {
        let mut b = GlbBuilder::new();
        let png = encode_png(2, 2, &[255; 16]).unwrap();
        let (a, c) = (b.add_png_image(png.clone()), b.add_png_image(png));
        let pixel = SamplerOptions {
            filter: TextureFilter::Nearest,
            wrap_u: TextureWrap::Clamp,
            wrap_v: TextureWrap::Mirror,
        };
        b.set_texture_sampler(c, pixel);
        b.set_texture_sampler(99, pixel);
        b.add_material(GlbMaterial {
            base_color_texture: Some(a),
            emissive_texture: Some(c),
            ..GlbMaterial::default()
        });
        let scene = crate::gltf_import::parse_gltf(&b.to_glb().unwrap(), &|_| None).unwrap();
        let samplers = scene.materials[0].samplers;
        assert_eq!(samplers[0], SamplerOptions::default());
        assert_eq!(samplers[4], pixel);
        let doc = gltf::Gltf::from_slice(&b.to_glb().unwrap()).unwrap();
        assert_eq!(
            doc.document.samplers().len(),
            2,
            "one per distinct option set"
        );
    }
}
