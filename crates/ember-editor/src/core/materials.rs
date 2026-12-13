//! Material assets in the editor: creating, reading and patching `.material.ron` files,
//! extracting a glTF model's materials (and embedded textures, as PNG files) into material
//! assets that scenes can reference and artists can edit, assigning extracted materials to
//! the model's instances (per-primitive material slots), and computing the material an
//! entity effectively renders with, so the inspector can show the values that apply instead
//! of inline fields that a material asset or the model's own material overrides.
//!
//! Material JSON coming from clients is validated before anything is written: unknown
//! fields are rejected (typos would otherwise be silently ignored by serde defaults), numbers
//! must be finite, and texture paths must be project paths. Running renderers pick up the
//! written files through their material hot reload.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::SystemTime;

use ember_runtime::core::assets::{AssetSource, normalize_path, resolve_relative};
use ember_runtime::core::lookdev::{
    self, TextureFilter, TextureSamplers, TextureSampling, TextureTransforms, TextureWrap,
    UvTransform,
};
use ember_runtime::core::material_instance::{self, LoadedMaterial};
use ember_runtime::core::{AlphaMode, EntityId, Material, MeshRenderer, MeshSource};
use ember_runtime::renderer::gltf_import::{GltfMaterial, parse_gltf};
use serde::Serialize;
use serde_json::Value;

use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// Files written by [`EditorCore::extract_gltf_materials`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtractedMaterials {
    /// Material asset paths, one per glTF material (document order).
    pub materials: Vec<String>,
    /// PNG texture paths written (each distinct embedded image once).
    pub textures: Vec<String>,
    /// Materials the project already had that the model uses instead of new
    /// copies (only when extracting with `reuse`; also listed in `materials`).
    pub reused: Vec<String>,
}

/// The materials of a glTF model as the editor shows them (see
/// [`EditorCore::model_materials`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelMaterials {
    /// glTF material names in document order (`material{i}` when unnamed).
    pub names: Vec<String>,
    /// The materials as scene materials. Texture slots name the model's image
    /// (`"<model texture 2>"`); they are labels for display, not asset paths.
    pub materials: Vec<Material>,
    /// For every node: the glTF material index of each of its mesh's primitives, in
    /// primitive order (`None`: the glTF default material). Empty for nodes without a mesh.
    pub nodes: Vec<Vec<Option<usize>>>,
    /// The slot key of every glTF material ([`ember_runtime::core::material_slot_key`]:
    /// its name when unique, else a generated `#<n>` / `#<n>:<name>`), what
    /// [`MeshRenderer::material_slot_names`] holds.
    pub keys: Vec<String>,
}

impl ModelMaterials {
    /// The slot key of glTF material `material` (empty for the default material).
    pub fn slot_key(&self, material: Option<usize>) -> &str {
        material
            .and_then(|m| self.keys.get(m))
            .map_or("", String::as_str)
    }

    /// Whether `key` is the slot key of one of the model's materials.
    pub fn has_slot_key(&self, key: &str) -> bool {
        !key.is_empty() && self.keys.iter().any(|k| k == key)
    }

    /// The material slot asset of primitive `index` of `node` for a mesh renderer drawing
    /// that node ([`MeshRenderer::material_slot`]).
    pub fn slot_of<'a>(&self, mr: &'a MeshRenderer, node: usize, index: usize) -> Option<&'a str> {
        let material = *self.nodes.get(node)?.get(index)?;
        mr.material_slot(Some(index), self.slot_key(material), |k| {
            self.has_slot_key(k)
        })
    }

    /// The material slots (assets and their keys) of a mesh renderer that draws `node`
    /// with the coarser LOD levels `levels` (nodes of the same model), from extracted
    /// materials (`extracted[i]` is the asset for glTF material `i`): one entry per
    /// primitive of `node`, then one per named material that only the levels use, so a
    /// level with materials of its own gets their extracted assets too.
    pub fn slots_for(
        &self,
        node: usize,
        levels: &[usize],
        extracted: &[Option<String>],
    ) -> (Vec<Option<String>>, Vec<String>) {
        let asset = |m: &Option<usize>| m.and_then(|i| extracted.get(i).cloned().flatten());
        let own = self.nodes.get(node).map_or(&[][..], Vec::as_slice);
        let mut slots: Vec<Option<String>> = own.iter().map(asset).collect();
        let mut keys: Vec<String> = own.iter().map(|m| self.slot_key(*m).to_string()).collect();
        for level in levels {
            for m in self.nodes.get(*level).into_iter().flatten() {
                let key = self.slot_key(*m);
                if key.is_empty() || own.contains(m) || keys.iter().any(|k| k == key) {
                    continue;
                }
                if let Some(path) = asset(m) {
                    slots.push(Some(path));
                    keys.push(key.to_string());
                }
            }
        }
        let mut mr = MeshRenderer {
            material_slots: slots,
            material_slot_names: keys,
            ..MeshRenderer::default()
        };
        mr.compact_material_slots();
        (mr.material_slots, mr.material_slot_names)
    }
}

/// The nodes of `model` that the [`ember_runtime::core::Lod`] of entity `id` draws as its
/// coarser levels.
pub(crate) fn lod_level_nodes(
    w: &ember_runtime::core::World,
    id: EntityId,
    model: &str,
) -> Vec<usize> {
    w.get::<ember_runtime::core::Lod>(id)
        .map(|lod| {
            lod.levels
                .iter()
                .filter_map(|l| match &l.mesh {
                    MeshSource::Gltf { path, node } if path == model => Some(*node),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Cache of [`ModelMaterials`] and parsed material assets by path, invalidated by the
/// files' modification times. The inspector asks every frame, so failures are cached too
/// (a broken model is not parsed again until it changes).
#[derive(Debug, Default)]
pub(crate) struct ModelMaterialCache {
    map: HashMap<String, (Option<SystemTime>, Result<Arc<ModelMaterials>, String>)>,
    /// Material assets with their parents applied, with the files read (its own and its
    /// parents') and their modification times.
    assets: HashMap<String, (CachedFiles, Result<Material, String>)>,
}

/// Files a cached value was read from, with their modification times then.
type CachedFiles = Vec<(String, Option<SystemTime>)>;

/// Entries kept per cache map before it is emptied (bounded memory).
const CACHE_ENTRIES: usize = 64;

/// Where a primitive's material comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterialSource {
    /// A per-primitive slot asset ([`MeshRenderer::material_slots`]).
    Slot,
    /// The mesh renderer's material asset.
    Asset,
    /// The inline material (primitives, or glTF meshes with Override on).
    Inline,
    /// The material asset the model's import settings put in place of its own material
    /// (the model's material remap, shared by every instance).
    Remap,
    /// The glTF model's own material.
    Model,
}

/// The material one primitive of an entity renders with.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EffectiveMaterial {
    /// Where the base material comes from.
    pub source: MaterialSource,
    /// The asset path (slot or material asset) or the glTF material name, for display.
    pub label: String,
    /// The values after overrides and tint ([`lookdev::layer_material`]); for inline
    /// materials, the inline material with the overrides applied.
    pub material: Material,
    /// The source material before overrides and tint (the slot or material asset, the
    /// glTF material, or the inline material): what an override starts from when it is
    /// switched on, so enabling one never changes the look.
    pub base: Material,
    /// Problems resolving it (an asset that does not load, so another rule applied).
    pub warning: Option<String>,
}

/// A file-name stem made from an entity name ("Red Car (2)" → "red_car_2"; "object" when
/// nothing usable is left).
pub(crate) fn project_file_stem(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().take(48) {
        if c.is_ascii_alphanumeric() || c == '-' {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_end_matches('_').to_string();
    if out.is_empty() { "object".into() } else { out }
}

/// Recursively merges `patch` into `target` (objects key by key, other values replace).
fn merge(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(t), Value::Object(p)) => {
            for (k, v) in p {
                merge(t.entry(k).or_insert(Value::Null), v);
            }
        }
        (t, p) => *t = p,
    }
}

/// Rejects keys that `Material` does not have (at any depth of the default's shape) and
/// numbers that overflow `f32`.
fn check_material_json(value: &Value, shape: &Value, at: &str) -> EditorResult<()> {
    match (value, shape) {
        (Value::Object(v), Value::Object(s)) => {
            for (k, child) in v {
                let free = at.is_empty() && (k == "shader_params" || k == "shader_textures");
                let Some(expected) = s.get(k) else {
                    let known: Vec<&String> = s.keys().collect();
                    return Err(invalid(format!(
                        "unknown material field `{at}{k}` (known: {known:?})"
                    )));
                };
                // Optional fields (null in the default) and enum values accept any shape;
                // serde validates them below. Shader parameters and textures are free maps
                // of names (validated when the material is parsed).
                if expected.is_object() && !free {
                    check_material_json(child, expected, &format!("{at}{k}."))?;
                } else {
                    check_finite(child, &format!("{at}{k}"))?;
                }
            }
            Ok(())
        }
        (v, _) => check_finite(v, at),
    }
}

fn check_finite(v: &Value, at: &str) -> EditorResult<()> {
    match v {
        Value::Number(n) if n.as_f64().is_some_and(|f| !(f as f32).is_finite()) => Err(invalid(
            format!("material field `{at}` must be a finite number"),
        )),
        Value::Array(a) => a.iter().try_for_each(|x| check_finite(x, at)),
        Value::Object(o) => o.values().try_for_each(|x| check_finite(x, at)),
        _ => Ok(()),
    }
}

/// Builds a material from JSON layered over `base`.
fn material_from_json(base: &Material, patch: Value) -> EditorResult<Material> {
    if !patch.is_object() {
        return Err(invalid("`material` must be a JSON object"));
    }
    let mut value = serde_json::to_value(base).map_err(|e| EditorError::Io(e.to_string()))?;
    // Every optional field set, so the shape lists the fields a default one does not write.
    let shape = serde_json::to_value(material_instance::full_material())
        .map_err(|e| EditorError::Io(e.to_string()))?;
    check_material_json(&patch, &shape, "")?;
    merge(&mut value, patch);
    let material: Material =
        serde_json::from_value(value).map_err(|e| invalid(format!("invalid material: {e}")))?;
    // Same validation as loading the file (texture paths).
    let text = lookdev::material_to_ron(&material).map_err(|e| invalid(e.to_string()))?;
    lookdev::parse_material(&text).map_err(|e| invalid(e.to_string()))
}

/// A file-name-safe version of a glTF material name.
fn file_stem(name: &str, index: usize) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        format!("material{index}")
    } else {
        trimmed.to_string()
    }
}

/// Whether a model's material name is an exporter's default (`Material.001`,
/// `lambert1`, 3ds Max's `Material #25`, an empty name…) that says nothing
/// about the material: such materials are shared with an existing one only
/// when they are identical, never by name.
pub fn is_generic_material_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let core = lower.trim_matches(|c: char| {
        c.is_ascii_digit() || c.is_whitespace() || matches!(c, '.' | '_' | '-' | '#')
    });
    core.is_empty()
        || matches!(
            core,
            "material"
                | "mat"
                | "default"
                | "defaultmat"
                | "defaultmaterial"
                | "default material"
                | "default_material"
                | "none"
                | "noname"
                | "unnamed"
                | "untitled"
                | "lambert"
                | "phong"
                | "blinn"
                | "standardsurface"
                | "aistandardsurface"
                | "initialshadinggroup"
                | "principled bsdf"
        )
}

/// `m` without its five texture paths (the paths of two copies of one
/// material differ even when their images are the same).
fn without_textures(m: &Material) -> Material {
    Material {
        base_color_texture: None,
        metallic_roughness_texture: None,
        normal_texture: None,
        occlusion_texture: None,
        emissive_texture: None,
        ..m.clone()
    }
}

/// The five texture slots of `m`, in a fixed order.
fn texture_slots(m: &Material) -> [&Option<String>; 5] {
    [
        &m.base_color_texture,
        &m.metallic_roughness_texture,
        &m.normal_texture,
        &m.occlusion_texture,
        &m.emissive_texture,
    ]
}

/// A glTF texture sampler as scene filter and wrap modes.
fn texture_sampling(s: &ember_runtime::renderer::SamplerOptions) -> TextureSampling {
    use ember_runtime::renderer::{TextureFilter as F, TextureWrap as W};
    let wrap = |w: W| match w {
        W::Repeat => TextureWrap::Repeat,
        W::Clamp => TextureWrap::Clamp,
        W::Mirror => TextureWrap::Mirror,
    };
    TextureSampling {
        filter: match s.filter {
            F::Linear => TextureFilter::Linear,
            F::Nearest => TextureFilter::Nearest,
        },
        wrap_u: wrap(s.wrap_u),
        wrap_v: wrap(s.wrap_v),
    }
}

/// The material-wide sampling and the slots' own of a glTF material's textures: the
/// material takes the sampler most of its textures use (the first slot's on a tie), and
/// only textures that differ get their own, so the usual model (one sampler) extracts
/// without per-texture entries.
fn gltf_samplings(m: &GltfMaterial) -> (TextureSampling, TextureSamplers) {
    let used = [
        m.base_color_texture,
        m.metallic_roughness_texture,
        m.normal_texture,
        m.occlusion_texture,
        m.emissive_texture,
    ]
    .map(|t| t.is_some());
    let slots = m.samplers.map(|s| texture_sampling(&s));
    let candidates: Vec<TextureSampling> = (0..5).filter(|&i| used[i]).map(|i| slots[i]).collect();
    let common = candidates
        .iter()
        .max_by_key(|c| {
            let count = candidates.iter().filter(|o| o == c).count();
            // Ties go to the earliest slot (max_by_key keeps the last maximum).
            let first = candidates.iter().position(|o| o == *c).unwrap_or(0);
            (count, usize::MAX - first)
        })
        .copied()
        .unwrap_or_default();
    let mut own = TextureSamplers::default();
    for (i, s) in slots.iter().enumerate() {
        if used[i]
            && *s != common
            && let Some(slot) = own.slot_mut(i)
        {
            *slot = Some(*s);
        }
    }
    (common, own)
}

/// Converts an imported glTF material to a scene material referencing extracted textures.
fn gltf_to_material(m: &GltfMaterial, textures: &[Option<String>]) -> Material {
    let (sampling, texture_samplers) = gltf_samplings(m);
    let tex = |i: Option<usize>| i.and_then(|i| textures.get(i).cloned().flatten());
    let uv = |t: &ember_runtime::renderer::UvTransform| UvTransform {
        scale: t.scale,
        offset: t.offset,
        rotation: t.rotation.to_degrees(),
    };
    Material {
        base_color: m.base_color,
        metallic: m.metallic,
        roughness: m.roughness,
        emissive: m.emissive,
        emissive_strength: m.emissive_strength,
        normal_scale: m.normal_scale,
        occlusion_strength: m.occlusion_strength,
        base_color_texture: tex(m.base_color_texture),
        metallic_roughness_texture: tex(m.metallic_roughness_texture),
        normal_texture: tex(m.normal_texture),
        occlusion_texture: tex(m.occlusion_texture),
        emissive_texture: tex(m.emissive_texture),
        double_sided: m.double_sided,
        alpha_mode: match m.alpha_mode {
            ember_runtime::renderer::AlphaMode::Opaque => AlphaMode::Opaque,
            ember_runtime::renderer::AlphaMode::Mask(c) => AlphaMode::Mask(c),
            ember_runtime::renderer::AlphaMode::Blend => AlphaMode::Blend,
        },
        texture_transforms: TextureTransforms {
            base_color: uv(&m.uv_transforms[0]),
            metallic_roughness: uv(&m.uv_transforms[1]),
            normal: uv(&m.uv_transforms[2]),
            occlusion: uv(&m.uv_transforms[3]),
            emissive: uv(&m.uv_transforms[4]),
        },
        filter: sampling.filter,
        wrap_u: sampling.wrap_u,
        wrap_v: sampling.wrap_v,
        texture_samplers,
        layers: ember_runtime::render_effects::scene_material_layers(&m.layers),
        ..Material::default()
    }
}

/// A scene-material view of a glTF material whose texture slots are display labels.
/// glTF texture indices of a material's base color, metal/rough, normal, occlusion and
/// emissive slots, in that order.
type TextureSlots = [Option<usize>; 5];

/// The texture slots of every material of a glTF document, read from its JSON (no image is
/// decoded).
fn gltf_texture_slots(bytes: &[u8]) -> Vec<TextureSlots> {
    let Some(doc) = super::import::gltf_json(bytes) else {
        return Vec::new();
    };
    let index = |v: Option<&Value>| {
        v.and_then(|t| t.get("index"))
            .and_then(Value::as_u64)
            .map(|i| i as usize)
    };
    doc.get("materials")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|m| {
                    let pbr = m.get("pbrMetallicRoughness");
                    [
                        index(pbr.and_then(|p| p.get("baseColorTexture"))),
                        index(pbr.and_then(|p| p.get("metallicRoughnessTexture"))),
                        index(m.get("normalTexture")),
                        index(m.get("occlusionTexture")),
                        index(m.get("emissiveTexture")),
                    ]
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A glTF material as a scene material whose texture slots name the model's textures
/// (`"<model texture 2>"`, labels for display).
/// The display name and values of a model's own material `gltf_index` (the glTF default
/// material for `None`).
fn own_material(info: &ModelMaterials, gltf_index: Option<usize>) -> (String, Material) {
    gltf_index
        .and_then(|g| Some((info.names.get(g)?.clone(), info.materials.get(g)?.clone())))
        .unwrap_or_else(|| {
            (
                "default material".to_string(),
                labelled_material(&GltfMaterial::default(), [None; 5]),
            )
        })
}

fn labelled_material(m: &GltfMaterial, slots: TextureSlots) -> Material {
    let label = |i: Option<usize>| i.map(|i| format!("<model texture {i}>"));
    let mut out = gltf_to_material(m, &[]);
    out.base_color_texture = label(slots[0]);
    out.metallic_roughness_texture = label(slots[1]);
    out.normal_texture = label(slots[2]);
    out.occlusion_texture = label(slots[3]);
    out.emissive_texture = label(slots[4]);
    out
}

/// The mesh entities a material given to `id` goes on: every part of a
/// blockout piece when `id` is the piece or one of its parts; else `id`
/// itself when it has a mesh; else the meshes among its descendants (an
/// imported model's root, a prefab), in ascending id order. Empty when there
/// is no mesh.
pub fn material_targets(world: &ember_runtime::core::World, id: EntityId) -> Vec<EntityId> {
    let piece = if world.has::<ember_runtime::core::Blockout>(id) {
        Some(id)
    } else {
        world.parent(id).filter(|p| {
            world.has::<ember_runtime::core::Blockout>(*p)
                && super::blockout::parts(world, *p).contains(&id)
        })
    };
    if let Some(piece) = piece {
        let parts: Vec<EntityId> = super::blockout::parts(world, piece)
            .into_iter()
            .filter(|p| world.has::<MeshRenderer>(*p))
            .collect();
        if !parts.is_empty() {
            return parts;
        }
    }
    if world.has::<MeshRenderer>(id) {
        return vec![id];
    }
    let mut meshes: Vec<EntityId> = world
        .descendants(id)
        .into_iter()
        .filter(|d| world.has::<MeshRenderer>(*d))
        .collect();
    meshes.sort();
    meshes
}

/// The roughness "Make matte" gives materials exported as perfectly smooth
/// (a typical painted or plastic surface).
pub const MATTE_ROUGHNESS: f32 = 0.6;

/// Whether a material renders like glossy plastic by accident: a non-metal
/// with roughness (about) 0, opaque, without a custom shader. Exporters
/// often write roughness 0 when the source had no roughness value (Blender's
/// glTF exporter for a material without a Principled BSDF, many asset packs),
/// and the model then looks like wet plastic under any light.
pub fn looks_like_glossy_plastic(m: &Material) -> bool {
    m.roughness.is_finite()
        && m.roughness <= 0.02
        && m.metallic < 0.5
        && m.alpha_mode != AlphaMode::Blend
        && m.shader.as_deref().is_none_or(str::is_empty)
}

/// Resets the parts of an inline material that layer over a material asset
/// (see [`MeshRenderer::material_asset`]): the base colour tint, the added
/// emission and a non-opaque alpha mode. The rest of the inline material is
/// kept (it is the fallback when the asset cannot be loaded).
pub fn reset_asset_tint(m: &mut Material) {
    let d = Material::default();
    m.base_color = d.base_color;
    m.emissive = d.emissive;
    m.emissive_strength = d.emissive_strength;
    m.alpha_mode = d.alpha_mode;
    m.override_asset = d.override_asset;
}

impl EditorCore {
    /// The materials of a glTF model and which primitives use them (cached until the file
    /// changes). The model's textures are not decoded (the inspector asks for this when a
    /// mesh is selected; texture slots are read from the glTF JSON as labels).
    pub fn model_materials(&self, model: &str) -> EditorResult<Arc<ModelMaterials>> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        let modified = self.assets.modified(&model);
        if let Some((t, info)) = self.model_materials.borrow().map.get(&model)
            && *t == modified
        {
            return info.clone().map_err(invalid);
        }
        let result = self
            .parse_model_materials(&model)
            .map(Arc::new)
            .map_err(|e| e.to_string());
        let mut cache = self.model_materials.borrow_mut();
        if cache.map.len() >= CACHE_ENTRIES {
            cache.map.clear();
        }
        cache.map.insert(model, (modified, result.clone()));
        result.map_err(invalid)
    }

    /// A material asset as it renders (with its parents applied, see
    /// [`EditorCore::load_material`]), cached until it or one of its parents changes (the
    /// inspector shows effective values every frame).
    pub fn cached_material(&self, path: &str) -> EditorResult<Material> {
        let path = lookdev::material_path(path).map_err(|e| invalid(e.to_string()))?;
        if let Some((files, m)) = self.model_materials.borrow().assets.get(&path)
            && files.iter().all(|(f, t)| self.assets.modified(f) == *t)
        {
            return m.clone().map_err(invalid);
        }
        let loaded = self.load_material(&path);
        let files = loaded
            .as_ref()
            .map_or_else(|_| vec![path.clone()], |l| l.files.clone())
            .into_iter()
            .map(|f| {
                let t = self.assets.modified(&f);
                (f, t)
            })
            .collect();
        let result = loaded.map(|l| l.material).map_err(|e| e.to_string());
        let mut cache = self.model_materials.borrow_mut();
        if cache.assets.len() >= CACHE_ENTRIES {
            cache.assets.clear();
        }
        cache.assets.insert(path, (files, result.clone()));
        result.map_err(invalid)
    }

    /// The files the material asset `path` is made of: the asset and, for a material
    /// instance, its parents (also a missing one, so its appearance is noticed). Just the
    /// path when it cannot be read.
    pub fn material_files(&self, path: &str) -> Vec<String> {
        let Ok(path) = lookdev::material_path(path) else {
            return vec![path.to_string()];
        };
        // Refreshes the cache entry when one of the files changed.
        let _ = self.cached_material(&path);
        self.model_materials.borrow().assets.get(&path).map_or_else(
            || vec![path.clone()],
            |(files, _)| files.iter().map(|(f, _)| f.clone()).collect(),
        )
    }

    /// Reads a material asset and applies its parents (a material instance takes every
    /// field it does not override from its parent). Fails only when the asset itself cannot
    /// be read; a missing or circular parent leaves its stored values and a warning.
    pub fn load_material(&self, path: &str) -> EditorResult<LoadedMaterial> {
        let assets = self.assets.clone();
        material_instance::load_material(path, &mut |f| assets.read(f).map_err(|e| e.to_string()))
            .map_err(|e| invalid(format!("{path}: {e}")))
    }

    /// Creates a material instance of the material asset `parent`: a new
    /// `.material.ron` that inherits every field from it until one is changed on the
    /// instance. Written to `path`, or next to the parent as `<name>_instance.material.ron`
    /// (numbered when taken). Returns the new asset's path.
    pub fn create_material_instance(
        &mut self,
        parent: &str,
        path: Option<&str>,
    ) -> EditorResult<String> {
        let parent = lookdev::material_path(parent).map_err(|e| invalid(e.to_string()))?;
        let loaded = self.load_material(&parent)?;
        let path = match path {
            Some(p) => {
                let p = lookdev::material_path(p).map_err(|e| invalid(e.to_string()))?;
                if self.assets.exists(&p) {
                    return Err(invalid(format!("material asset `{p}` already exists")));
                }
                p
            }
            None => {
                let (dir, file) = parent.rsplit_once('/').unwrap_or(("", &parent));
                let stem = &file[..file.len() - lookdev::MATERIAL_EXTENSION.len()];
                super::import::free_path(
                    self,
                    dir,
                    &format!("{stem}_instance{}", lookdev::MATERIAL_EXTENSION),
                    &BTreeSet::new(),
                )?
            }
        };
        if path == parent {
            return Err(invalid("a material cannot be an instance of itself"));
        }
        // It starts as a copy of the parent's values (what it looks like until the parent
        // changes), with nothing overridden.
        let material = Material {
            parent: Some(parent.clone()),
            overrides: BTreeSet::new(),
            ..loaded.material
        };
        self.save_material(&path, &material)?;
        self.log.info(
            "editor",
            format!("created material instance {path} of {parent}"),
        );
        Ok(path)
    }

    /// Stops a material instance overriding `field` (a field, or an entry such as
    /// `shader_params.tint`): it inherits its parent's value again. Resetting an entry of a
    /// field the instance overrides whole keeps the field's other entries overridden. One
    /// undo step. Returns the instance with its parents applied.
    pub fn reset_material_override(&mut self, path: &str, field: &str) -> EditorResult<Material> {
        let own = self.read_material(path)?;
        if own.parent.is_none() {
            return Err(invalid(format!("`{path}` is not a material instance")));
        }
        if !material_instance::is_overridden(&own.overrides, field) {
            return Err(invalid(format!(
                "`{path}` does not override `{field}` (it overrides: {})",
                own.overrides.iter().cloned().collect::<Vec<_>>().join(", ")
            )));
        }
        let mut overrides = own.overrides.clone();
        material_instance::remove_override(&mut overrides, &own, field);
        self.write_material(path, serde_json::json!({ "overrides": overrides }))?;
        Ok(self.load_material(path)?.material)
    }

    /// Sets the parameters a material exposes to its instances (names and groups shown in
    /// their inspectors; see [`material_instance::MaterialParameter`]). Instances inherit
    /// the list, so it is set on the material they come from. One undo step. Returns the
    /// stored list (invalid fields refused, duplicates dropped).
    pub fn set_material_parameters(
        &mut self,
        path: &str,
        parameters: Vec<material_instance::MaterialParameter>,
    ) -> EditorResult<Vec<material_instance::MaterialParameter>> {
        let own = self.read_material(path)?;
        if let Some(parent) = &own.parent {
            return Err(invalid(format!(
                "`{path}` is an instance: it shows the parameters of `{parent}`; expose them there"
            )));
        }
        if parameters.len() > material_instance::MAX_MATERIAL_PARAMETERS {
            return Err(invalid(format!(
                "at most {} parameters",
                material_instance::MAX_MATERIAL_PARAMETERS
            )));
        }
        let known = material_instance::overridable_fields();
        for p in &parameters {
            let top = p.field.split_once('.').map_or(p.field.as_str(), |(t, _)| t);
            let entry_ok =
                !p.field.contains('.') || material_instance::PER_ENTRY_FIELDS.contains(&top);
            if !material_instance::valid_field_name(&p.field)
                || !known.iter().any(|k| k == top)
                || !entry_ok
            {
                return Err(invalid(format!("`{}` is not a material field", p.field)));
            }
        }
        let value = serde_json::to_value(&parameters).map_err(|e| invalid(e.to_string()))?;
        Ok(self
            .write_material(path, serde_json::json!({ "parameters": value }))?
            .parameters)
    }

    /// The parameters an instance of the material `path` shows: the list exposed by its
    /// root material (or [`material_instance::standard_parameters`] when it exposes none),
    /// each with whether `path` overrides it.
    pub fn material_parameters(
        &self,
        path: &str,
    ) -> EditorResult<Vec<(material_instance::MaterialParameter, bool)>> {
        let loaded = self.load_material(path)?;
        let list = if loaded.material.parameters.is_empty() {
            material_instance::standard_parameters()
        } else {
            loaded.material.parameters.clone()
        };
        Ok(list
            .into_iter()
            .map(|p| {
                let on = loaded.own.parent.is_some()
                    && material_instance::is_overridden(&loaded.own.overrides, &p.field);
                (p, on)
            })
            .collect())
    }

    /// Gives one object its own variation of the material it renders with: creates a
    /// material instance of the asset that applies to `primitive` (default: the first one
    /// drawn with an asset), named after the entity, and assigns it to that primitive (as
    /// its slot, or as the entity's material asset when that is where the material came
    /// from). A model's own (embedded) material is extracted into an asset first. Returns
    /// the new instance's path.
    pub fn make_material_instance_for(
        &mut self,
        id: EntityId,
        primitive: Option<usize>,
    ) -> EditorResult<String> {
        let mut effective = self.effective_materials(id)?;
        let pick = |eff: &[EffectiveMaterial]| -> EditorResult<usize> {
            match primitive {
                Some(i) if i < eff.len() => Ok(i),
                Some(i) => Err(invalid(format!("there is no primitive {i}"))),
                None => Ok(eff
                    .iter()
                    .position(|e| e.source != MaterialSource::Inline)
                    .unwrap_or(0)),
            }
        };
        let mut index = pick(&effective)?;
        if effective[index].source == MaterialSource::Model {
            let model = match &self
                .active_world()
                .get::<MeshRenderer>(id)
                .map(|m| m.mesh.clone())
            {
                Some(MeshSource::Gltf { path, .. }) => path.clone(),
                _ => return Err(invalid("the material is not a model's")),
            };
            self.extract_and_assign_materials(&model, None, false, None)?;
            effective = self.effective_materials(id)?;
            index = pick(&effective)?;
        }
        let e = &effective[index];
        if e.source == MaterialSource::Inline {
            return Err(invalid(
                "this object draws with its inline values: save them as a material asset first",
            ));
        }
        let parent = e.label.clone();
        let from_asset = e.source == MaterialSource::Asset;
        let name = project_file_stem(&self.active_world().name(id));
        let parent_path = lookdev::material_path(&parent).map_err(|x| invalid(x.to_string()))?;
        let (dir, file) = parent_path.rsplit_once('/').unwrap_or(("", &parent_path));
        let stem = &file[..file.len() - lookdev::MATERIAL_EXTENSION.len()];
        let target = super::import::free_path(
            self,
            dir,
            &format!("{stem}_{name}{}", lookdev::MATERIAL_EXTENSION),
            &BTreeSet::new(),
        )?;
        let path = self.create_material_instance(&parent_path, Some(&target))?;
        if from_asset {
            self.edit("Use material instance", {
                let path = path.clone();
                move |w, _| {
                    if let Some(mut mr) = w.get_mut::<MeshRenderer>(id) {
                        mr.material_asset = Some(path);
                    }
                    Ok(())
                }
            })?;
        } else {
            self.assign_material_slot(id, index, &path)?;
        }
        Ok(path)
    }

    /// How many entities of the active world use the material asset `path` (as their
    /// material asset or in a material slot).
    pub fn material_users(&self, path: &str) -> usize {
        let Ok(path) = normalize_path(path) else {
            return 0;
        };
        let w = self.active_world();
        let uses = |p: &Option<String>| {
            p.as_deref()
                .is_some_and(|p| normalize_path(p).is_ok_and(|p| p == path))
        };
        w.entities()
            .into_iter()
            .filter(|e| {
                w.get::<MeshRenderer>(*e).is_some_and(|mr| {
                    uses(&mr.material_asset) || mr.material_slots.iter().any(uses)
                })
            })
            .count()
    }

    /// The mesh entities of the model instance `id` belongs to: every entity drawing the
    /// model below its instance root (the nearest ancestor without a mesh named after the
    /// model file, as placing a model creates it; when it was renamed, the highest ancestor
    /// whose subtree draws only this model). Ascending ids; empty when `id` does not draw a glTF model.
    pub fn model_instance_meshes(&self, id: EntityId) -> Vec<EntityId> {
        let w = self.active_world();
        let model_of = |e: EntityId| -> Option<String> {
            match &w.get::<MeshRenderer>(e)?.mesh {
                MeshSource::Gltf { path, .. } => normalize_path(path).ok(),
                _ => None,
            }
        };
        let Some(model) = model_of(id) else {
            return Vec::new();
        };
        let file = model.rsplit('/').next().unwrap_or(&model).to_string();
        // Climb to the instance root: the ancestor without a mesh named after the file (as
        // placing a model creates it), or, when it was renamed, the highest ancestor whose
        // subtree draws nothing but this model.
        let only_this_model = |e: EntityId| {
            std::iter::once(e).chain(w.descendants(e)).all(|d| {
                w.get::<MeshRenderer>(d).is_none() || model_of(d).as_deref() == Some(model.as_str())
            })
        };
        let mut top = id;
        for _ in 0..1024 {
            let Some(parent) = w.parent(top) else {
                break;
            };
            let is_root = w.get::<MeshRenderer>(parent).is_none() && w.name(parent) == file;
            if !is_root && !only_this_model(parent) {
                break;
            }
            top = parent;
            if is_root {
                break;
            }
        }
        let mut out: Vec<EntityId> = std::iter::once(top)
            .chain(w.descendants(top))
            .filter(|e| model_of(*e).as_deref() == Some(model.as_str()))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn parse_model_materials(&self, model: &str) -> EditorResult<ModelMaterials> {
        let model = model.to_string();
        let bytes = self
            .assets
            .read(&model)
            .map_err(|e| invalid(e.to_string()))?;
        // Parsed with the model's import settings, so the per-node slots cover generated
        // level-of-detail nodes too.
        let scene = ember_runtime::asset_import::parse_model(
            self.assets.as_ref(),
            &model,
            ember_runtime::asset_import::ModelDetail::Layout,
        )
        .map_err(invalid)?
        .scene;
        let slots = gltf_texture_slots(&bytes);
        Ok(ModelMaterials {
            names: scene
                .materials
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    if m.name.is_empty() {
                        format!("material{i}")
                    } else {
                        m.name.clone()
                    }
                })
                .collect(),
            materials: scene
                .materials
                .iter()
                .enumerate()
                .map(|(i, m)| labelled_material(m, slots.get(i).copied().unwrap_or_default()))
                .collect(),
            nodes: scene
                .nodes
                .iter()
                .map(|n| {
                    n.mesh
                        .and_then(|m| scene.meshes.get(m))
                        .map(|prims| prims.iter().map(|p| p.material).collect())
                        .unwrap_or_default()
                })
                .collect(),
            keys: ember_runtime::core::material_slot_keys(
                &scene
                    .materials
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect::<Vec<_>>(),
            ),
        })
    }

    /// Sets the material slots of every mesh renderer of the active world that draws a node
    /// of `model` (or only of `only`, when given) from extracted materials (`materials[i]`
    /// is the asset for glTF material `i`). One undo step. Returns the entities changed.
    pub fn assign_model_materials(
        &mut self,
        model: &str,
        materials: &[Option<String>],
        only: Option<&[EntityId]>,
    ) -> EditorResult<Vec<EntityId>> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        for p in materials.iter().flatten() {
            lookdev::material_path(p).map_err(|e| invalid(e.to_string()))?;
        }
        let info = self.model_materials(&model)?;
        if let Some(ids) = only {
            for id in ids {
                if !self.active_world().contains(*id) {
                    return Err(invalid(format!("entity {id} does not exist")));
                }
            }
        }
        type Slots = (Vec<Option<String>>, Vec<String>);
        let targets: Vec<(EntityId, Slots)> = {
            let w = self.active_world();
            let mut ids = w.entities();
            ids.sort();
            ids.into_iter()
                .filter(|id| only.is_none_or(|o| o.contains(id)))
                .filter_map(|id| {
                    let mr = w.get::<MeshRenderer>(id)?;
                    let MeshSource::Gltf { path, node } = &mr.mesh else {
                        return None;
                    };
                    if normalize_path(path).ok()? != model {
                        return None;
                    }
                    info.nodes.get(*node)?;
                    let slots = info.slots_for(*node, &lod_level_nodes(w, id, path), materials);
                    let current = (&mr.material_slots, &mr.material_slot_names);
                    (current != (&slots.0, &slots.1)).then_some((id, slots))
                })
                .collect()
        };
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let name = model.rsplit('/').next().unwrap_or(&model).to_string();
        self.edit(&format!("Assign materials of {name}"), |w, _| {
            for (id, (slots, keys)) in &targets {
                if let Some(mut mr) = w.get_mut::<MeshRenderer>(*id) {
                    mr.material_slots = slots.clone();
                    mr.material_slot_names = keys.clone();
                }
            }
            Ok(())
        })?;
        Ok(targets.into_iter().map(|(id, _)| id).collect())
    }

    /// Extracts a model's materials (see [`EditorCore::extract_gltf_materials`]) and binds
    /// them at the asset level: the model's import settings remember them as its material
    /// remap, which every instance (in every scene, placed before or after) renders with
    /// unless it overrides a primitive with a slot of its own. With `only`, the materials
    /// are also assigned as explicit per-instance slots on those mesh entities (returned);
    /// without, no instance is changed and the list is empty. When the extracted files
    /// already exist and `overwrite` is false they are reused instead of failing
    /// (extracting twice is how a user re-applies them).
    pub fn extract_and_assign_materials(
        &mut self,
        model: &str,
        out_dir: Option<&str>,
        overwrite: bool,
        only: Option<&[EntityId]>,
    ) -> EditorResult<(ExtractedMaterials, Vec<EntityId>)> {
        self.extract_and_assign_materials_with(model, out_dir, overwrite, false, only)
    }

    /// [`EditorCore::extract_and_assign_materials`], optionally reusing the project's
    /// materials instead of new copies (`reuse`, see
    /// [`EditorCore::extract_gltf_materials_with`]).
    pub fn extract_and_assign_materials_with(
        &mut self,
        model: &str,
        out_dir: Option<&str>,
        overwrite: bool,
        reuse: bool,
        only: Option<&[EntityId]>,
    ) -> EditorResult<(ExtractedMaterials, Vec<EntityId>)> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        let mut settings = self.model_import_settings(&model).unwrap_or_default();
        let extract = self.extract_gltf_materials_with(&model, out_dir, overwrite, reuse);
        let (extracted, fresh) = match extract {
            Ok(x) => (x, true),
            Err(e) if !overwrite && !settings.materials.is_empty() => {
                // Already extracted: reuse what the settings remember if it still exists.
                let existing: Vec<String> = settings.materials.iter().flatten().cloned().collect();
                if existing.is_empty() || existing.iter().any(|p| !self.assets.exists(p)) {
                    return Err(e);
                }
                let reused = ExtractedMaterials {
                    reused: existing.clone(),
                    materials: existing,
                    textures: Vec::new(),
                };
                (reused, false)
            }
            Err(e) => return Err(e),
        };
        // A successful extraction (possibly into another folder) is what the model uses now.
        let keys = self.model_materials(&model)?.keys.clone();
        if fresh {
            settings.materials = extracted.materials.iter().cloned().map(Some).collect();
            settings.material_names = keys.clone();
            self.set_model_import_settings(&model, settings.clone())?;
        }
        let assigned = match only {
            Some(ids) => {
                let materials = settings.extracted_materials(&keys);
                self.assign_model_materials(&model, &materials, Some(ids))?
            }
            None => Vec::new(),
        };
        Ok((extracted, assigned))
    }

    /// The material each primitive of an entity's mesh renderer renders with, with where it
    /// comes from (the same rules as the renderer, see `ember_runtime::render`).
    pub fn effective_materials(&self, id: EntityId) -> EditorResult<Vec<EffectiveMaterial>> {
        let w = self.active_world();
        if !w.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let mr = w
            .get::<MeshRenderer>(id)
            .map(|m| (*m).clone())
            .ok_or_else(|| invalid(format!("entity {id} has no mesh renderer")))?;
        let asset = |path: &Option<String>| -> Option<(String, Result<Material, String>)> {
            let p = path.as_deref().filter(|p| !p.is_empty())?;
            Some((
                p.to_string(),
                self.cached_material(p).map_err(|e| e.to_string()),
            ))
        };
        let layered =
            |base: &Material| lookdev::layer_material(base, &mr.material, &mr.material_overrides);
        let inline = || {
            let mut m = mr.material.clone();
            mr.material_overrides.apply(&mut m);
            m
        };
        let mut warning = None;
        let whole = match asset(&mr.material_asset) {
            Some((p, Ok(m))) => Some(EffectiveMaterial {
                source: MaterialSource::Asset,
                label: p,
                material: layered(&m),
                base: m,
                warning: None,
            }),
            Some((p, Err(e))) => {
                warning = Some(format!("material asset {p} does not load: {e}"));
                None
            }
            None => None,
        };
        let (path, node) = match &mr.mesh {
            MeshSource::Gltf { path, node } => (path.clone(), *node),
            _ => {
                return Ok(vec![whole.unwrap_or(EffectiveMaterial {
                    source: MaterialSource::Inline,
                    label: String::new(),
                    material: inline(),
                    base: mr.material.clone(),
                    warning,
                })]);
            }
        };
        let info = self.model_materials(&path)?;
        let remap = self.model_material_remap(&path, &info);
        let prims = info.nodes.get(node).cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(prims.len());
        for (i, gltf_index) in prims.iter().enumerate() {
            let slot = info.slot_of(&mr, node, i).map(str::to_string);
            let mut warn = warning.clone();
            if let Some((p, result)) = asset(&slot) {
                match result {
                    Ok(m) => {
                        out.push(EffectiveMaterial {
                            source: MaterialSource::Slot,
                            label: p,
                            material: layered(&m),
                            base: m,
                            warning: None,
                        });
                        continue;
                    }
                    Err(e) => warn = Some(format!("slot material {p} does not load: {e}")),
                }
            }
            let entry = match &whole {
                Some(w) => EffectiveMaterial {
                    warning: warn,
                    ..w.clone()
                },
                None if mr.material.override_asset => EffectiveMaterial {
                    source: MaterialSource::Inline,
                    label: String::new(),
                    material: inline(),
                    base: mr.material.clone(),
                    warning: warn,
                },
                None => {
                    let remapped = asset(&gltf_index.and_then(|g| remap.get(g).cloned().flatten()));
                    match remapped {
                        Some((p, Ok(m))) => EffectiveMaterial {
                            source: MaterialSource::Remap,
                            label: p,
                            material: layered(&m),
                            base: m,
                            warning: warn,
                        },
                        other => {
                            if let Some((p, Err(e))) = other {
                                warn = Some(format!(
                                    "the model's material asset {p} does not load: {e}"
                                ));
                            }
                            let (label, base) = own_material(&info, *gltf_index);
                            EffectiveMaterial {
                                source: MaterialSource::Model,
                                label,
                                material: layered(&base),
                                base,
                                warning: warn,
                            }
                        }
                    }
                }
            };
            out.push(entry);
        }
        Ok(out)
    }

    /// Gives the glossy-plastic materials ([`looks_like_glossy_plastic`]) of
    /// `id`'s mesh and of its model [`MATTE_ROUGHNESS`]: the model's own
    /// (embedded) materials are extracted first (every instance then uses the
    /// files), then each glossy material file it renders with is written.
    /// Returns the material files changed (empty when nothing was glossy).
    pub fn make_materials_matte(&mut self, id: EntityId) -> EditorResult<Vec<String>> {
        let effective = self.effective_materials(id)?;
        let model = match self
            .active_world()
            .get::<MeshRenderer>(id)
            .map(|m| m.mesh.clone())
        {
            Some(MeshSource::Gltf { path, .. }) => Some(path),
            _ => None,
        };
        let embedded = effective
            .iter()
            .any(|e| e.source == MaterialSource::Model && looks_like_glossy_plastic(&e.base));
        if embedded && let Some(model) = &model {
            self.extract_and_assign_materials(model, None, false, None)?;
        }
        let mut paths = BTreeSet::new();
        for e in self.effective_materials(id)? {
            if matches!(
                e.source,
                MaterialSource::Remap | MaterialSource::Slot | MaterialSource::Asset
            ) && looks_like_glossy_plastic(&e.base)
            {
                paths.insert(e.label);
            }
        }
        // The model's other materials (on its other meshes) too.
        if let Some(model) = &model
            && let Ok(info) = self.model_materials(model)
        {
            for p in self
                .model_material_remap(model, &info)
                .into_iter()
                .flatten()
            {
                if self
                    .cached_material(&p)
                    .is_ok_and(|m| looks_like_glossy_plastic(&m))
                {
                    paths.insert(p);
                }
            }
        }
        for p in &paths {
            self.write_material(p, serde_json::json!({ "roughness": MATTE_ROUGHNESS }))?;
        }
        Ok(paths.into_iter().collect())
    }

    /// The material asset the import settings of `model` put in place of each of its
    /// materials (by glTF material index, matched by name; see
    /// [`ModelImportSettings::extracted_materials`](crate::core::ModelImportSettings)). Empty
    /// when there are none or the settings cannot be read.
    pub fn model_material_remap(&self, model: &str, info: &ModelMaterials) -> Vec<Option<String>> {
        self.model_import_settings(model)
            .map(|s| s.extracted_materials(&info.keys))
            .unwrap_or_default()
    }

    /// Creates a `.material.ron` asset from optional material JSON (missing fields use
    /// defaults). Fails if the file exists unless `overwrite`. Returns the normalized path.
    pub fn create_material(
        &mut self,
        path: &str,
        material: Option<Value>,
        overwrite: bool,
    ) -> EditorResult<String> {
        let path = lookdev::material_path(path).map_err(|e| invalid(e.to_string()))?;
        if self.assets.exists(&path) && !overwrite {
            return Err(invalid(format!(
                "material asset `{path}` already exists (pass overwrite to replace it)"
            )));
        }
        let material = match material {
            Some(json) => material_from_json(&Material::default(), json)?,
            None => Material::default(),
        };
        self.save_material(&path, &material)?;
        self.log.info("editor", format!("created material {path}"));
        Ok(path)
    }

    /// Makes a material asset the material of an entity's mesh renderer, as
    /// one undo step. The inline material's tint (base colour, emissive and
    /// a fading alpha mode, which layer over an asset) and the per-parameter
    /// overrides are reset so the object looks like the asset, and
    /// per-primitive slots (which would win over it) are cleared. A missing
    /// or unreadable material is refused before anything changes (a typo
    /// must not wipe the tint). Returns how many slots were replaced.
    ///
    /// Objects made of several meshes take it on all of them
    /// ([`material_targets`]): a blockout piece (dropped on the piece or on
    /// any of its parts: its parts are regenerated from the first one's
    /// look, so they must all change), and an object without a mesh of its
    /// own whose children have them (an imported model's root, a prefab).
    pub fn assign_material(&mut self, id: EntityId, path: &str) -> EditorResult<usize> {
        let path = lookdev::material_path(path).map_err(|e| invalid(e.to_string()))?;
        self.read_material(&path)?;
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {} does not exist", id.0)));
        }
        let targets = material_targets(world, id);
        if targets.is_empty() {
            return Err(invalid(format!(
                "{} has no mesh to put a material on",
                world.name(id)
            )));
        }
        let slots = targets
            .iter()
            .filter_map(|t| world.get::<MeshRenderer>(*t))
            .map(|mr| mr.material_slots.iter().flatten().count())
            .sum();
        self.edit("Assign material", move |w, _| {
            for t in &targets {
                if let Some(mut mr) = w.get_mut::<MeshRenderer>(*t) {
                    mr.material_asset = Some(path.clone());
                    mr.material_slots.clear();
                    mr.material_slot_names.clear();
                    reset_asset_tint(&mut mr.material);
                    mr.material_overrides = lookdev::MaterialOverrides::default();
                }
            }
            Ok(())
        })?;
        Ok(slots)
    }

    /// Makes a material asset the material of one primitive of an
    /// entity's model mesh (its material slot `primitive`, see
    /// [`MeshRenderer::material_slots`]), as one undo step. The other
    /// primitives keep their materials. A mesh with a single primitive (and
    /// a built-in shape) takes it as its whole material
    /// ([`EditorCore::assign_material`]). Returns whether only the slot was
    /// set.
    pub fn assign_material_slot(
        &mut self,
        id: EntityId,
        primitive: usize,
        path: &str,
    ) -> EditorResult<bool> {
        let path = lookdev::material_path(path).map_err(|e| invalid(e.to_string()))?;
        self.read_material(&path)?;
        let world = self.active_world();
        let Some(mr) = world.get::<MeshRenderer>(id) else {
            return Err(invalid(format!(
                "{} has no mesh to put a material on",
                if world.contains(id) {
                    world.name(id)
                } else {
                    format!("entity {}", id.0)
                }
            )));
        };
        let (count, info) = match &mr.mesh {
            MeshSource::Gltf { path: model, node } => {
                let info = self.model_materials(model)?;
                let prims = info.nodes.get(*node).cloned().unwrap_or_default();
                (prims.len(), Some((info, prims)))
            }
            MeshSource::Primitive(_) | MeshSource::Generated(_) => (1, None),
            MeshSource::Editable(m) => (m.max_material() as usize + 1, None),
        };
        let editable = matches!(mr.mesh, MeshSource::Editable(_));
        drop(mr);
        if primitive >= count.max(1) {
            return Err(invalid(format!(
                "{} has {count} primitive(s); there is no primitive {primitive}",
                self.active_world().name(id)
            )));
        }
        if count <= 1 {
            self.assign_material(id, &path)?;
            return Ok(false);
        }
        if editable {
            // An editable mesh's slots are its faces' material numbers.
            self.edit("Assign material to slot", move |w, _| {
                if let Some(mut mr) = w.get_mut::<MeshRenderer>(id) {
                    super::mesh_edit::set_slot_asset(&mut mr, primitive, Some(path));
                }
                Ok(())
            })?;
            return Ok(true);
        }
        // Keyed by the primitive's glTF material, so it stays on that material when a
        // re-export reorders the primitives.
        let Some((info, prims)) = info else {
            return Err(invalid("a built-in shape has one material"));
        };
        let key = info
            .slot_key(prims.get(primitive).copied().flatten())
            .to_string();
        self.edit("Assign material to slot", move |w, _| {
            if let Some(mut mr) = w.get_mut::<MeshRenderer>(id) {
                mr.set_material_slot(primitive, &key, Some(path), |k| info.has_slot_key(k));
            }
            Ok(())
        })?;
        Ok(true)
    }

    /// Reads and parses a material asset.
    pub fn read_material(&self, path: &str) -> EditorResult<Material> {
        let path = lookdev::material_path(path).map_err(|e| invalid(e.to_string()))?;
        let bytes = self
            .assets
            .read(&path)
            .map_err(|e| invalid(e.to_string()))?;
        if bytes.len() > lookdev::MAX_MATERIAL_BYTES {
            return Err(invalid(format!("material asset `{path}` is too large")));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| invalid(format!("material asset `{path}` is not UTF-8 text")))?;
        lookdev::parse_material(&text).map_err(|e| invalid(format!("{path}: {e}")))
    }

    /// Patches an existing material asset with material JSON (only the given fields
    /// change) and returns the result. The write is an undo step (undo restores the
    /// previous file); a patch that changes nothing writes nothing.
    pub fn write_material(&mut self, path: &str, patch: Value) -> EditorResult<Material> {
        let current = self.read_material(path)?;
        // A patch of an instance that does not list its overrides overrides the fields it
        // sets.
        // Entries of per-entry fields (`shader_params`) are overridden one by one.
        let patched: Vec<String> = match &patch {
            Value::Object(map) if !map.contains_key("overrides") => map
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "parent" | "parameters"))
                .flat_map(|(k, v)| match v {
                    Value::Object(entries)
                        if material_instance::PER_ENTRY_FIELDS.contains(&k.as_str()) =>
                    {
                        entries.keys().map(|e| format!("{k}.{e}")).collect()
                    }
                    _ => vec![k.clone()],
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut material = material_from_json(&current, patch)?;
        let path = lookdev::material_path(path).map_err(|e| invalid(e.to_string()))?;
        if let Some(parent) = material.parent.clone() {
            if parent == path {
                return Err(invalid("a material cannot be an instance of itself"));
            }
            material.overrides.extend(patched);
            // The stored values of inherited fields follow the parent, so the file reads
            // right even where parents are not applied.
            if let Ok(p) = self.load_material(&parent) {
                if p.files.contains(&path) {
                    return Err(invalid(format!(
                        "`{parent}` inherits from `{path}`: it cannot also be its parent"
                    )));
                }
                if p.warning.is_none() {
                    material = material_instance::apply_overrides(&p.material, &material);
                }
            }
        }
        if material == current {
            return Ok(material);
        }
        let before = self.assets.read(&path).ok();
        let text = lookdev::material_to_ron(&material).map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(&path, &text)?;
        let file = FileChange {
            path: path.clone(),
            before,
            after: Some(text.into_bytes()),
        };
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        if let Some(change) = Change::files_only(format!("Edit material {name}"), vec![file]) {
            self.history.push(change);
        }
        Ok(material)
    }

    fn save_material(&mut self, path: &str, material: &Material) -> EditorResult<()> {
        let text = lookdev::material_to_ron(material).map_err(|e| invalid(e.to_string()))?;
        self.write_asset_text(path, &text)
    }

    /// Extracts every material of a glTF/GLB model into `<out_dir>/<name>.material.ron`
    /// and every embedded or referenced texture into `<out_dir>/<model>_texN.png` (default
    /// directory: `<model dir>/<model>_materials`). Nothing is written when a target file
    /// exists and `overwrite` is false.
    pub fn extract_gltf_materials(
        &mut self,
        model: &str,
        out_dir: Option<&str>,
        overwrite: bool,
    ) -> EditorResult<ExtractedMaterials> {
        self.extract_gltf_materials_with(model, out_dir, overwrite, false)
    }

    /// [`EditorCore::extract_gltf_materials`], optionally reusing the project's
    /// materials (`reuse`, the import default, like Unreal's "use existing"):
    /// a model material named like a material asset the project already has
    /// (`Stone` and `Stone.material.ron`, case ignored; one in `out_dir`
    /// first) uses that asset, edits included, instead of a new copy, so a
    /// kit of models sharing materials imports them once. A material with an
    /// exporter's default name ([`is_generic_material_name`]) is shared only
    /// with an identical one (same values, textures with the same pixels).
    /// Textures only reused materials need are not written, and a name taken
    /// by a different file gets a free one instead of failing.
    pub fn extract_gltf_materials_with(
        &mut self,
        model: &str,
        out_dir: Option<&str>,
        overwrite: bool,
        reuse: bool,
    ) -> EditorResult<ExtractedMaterials> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        let bytes = self
            .assets
            .read(&model)
            .map_err(|e| invalid(e.to_string()))?;
        let assets = self.assets.clone();
        let loader = |uri: &str| -> Option<Vec<u8>> {
            let p = resolve_relative(&model, uri).ok()?;
            assets.read(&p).ok()
        };
        let scene = parse_gltf(&bytes, &loader).map_err(|e| invalid(format!("{model}: {e}")))?;
        let file = model.rsplit('/').next().unwrap_or(&model);
        // The whole name before the extension: `tree.v1.glb` and `tree.v2.glb` must not
        // share a folder.
        let stem = super::import::file_stem(file);
        let out_dir = match out_dir {
            Some(d) => normalize_path(d).map_err(|e| invalid(e.to_string()))?,
            None => match model.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{stem}_materials"),
                None => format!("{stem}_materials"),
            },
        };
        // With reuse, a file already there is never replaced: the same bytes are
        // used as they are, different ones get a free name.
        let free = |path: String, same: &dyn Fn(&str) -> bool| -> (String, bool) {
            if !reuse || !self.assets.exists(&path) {
                return (path, false);
            }
            if same(&path) {
                return (path, true);
            }
            let (base, ext) = path.rsplit_once('.').unwrap_or((path.as_str(), ""));
            let (base, ext) = match base.strip_suffix(".material") {
                Some(b) => (b, format!("material.{ext}")),
                None => (base, ext.to_string()),
            };
            let free = (1..)
                .map(|n| format!("{base}_{n}.{ext}"))
                .find(|p| !self.assets.exists(p))
                .unwrap_or_else(|| path.clone());
            (free, false)
        };

        // Each distinct image once (a glTF image used as color and as data is decoded twice).
        // (path, PNG bytes, already in the project)
        let mut texture_files: Vec<(String, Vec<u8>, bool)> = Vec::new();
        let mut texture_paths: Vec<Option<String>> = Vec::with_capacity(scene.textures.len());
        for (i, t) in scene.textures.iter().enumerate() {
            let existing = scene.textures[..i]
                .iter()
                .position(|o| o.image == t.image)
                .and_then(|j| texture_paths[j].clone());
            if let Some(p) = existing {
                texture_paths.push(Some(p));
                continue;
            }
            let img =
                image::RgbaImage::from_raw(t.image.width, t.image.height, t.image.pixels.clone())
                    .ok_or_else(|| invalid(format!("{model}: texture {i} has an invalid size")))?;
            let mut png = std::io::Cursor::new(Vec::new());
            img.write_to(&mut png, image::ImageFormat::Png)
                .map_err(|e| EditorError::Io(e.to_string()))?;
            let png = png.into_inner();
            let wanted = format!("{out_dir}/{stem}_tex{}.png", texture_files.len());
            let (path, there) = free(wanted, &|p| self.assets.read(p).is_ok_and(|b| b == png));
            texture_files.push((path.clone(), png, there));
            texture_paths.push(Some(path));
        }

        // The project's materials, read once (only to reuse them).
        let library: Vec<(String, Material)> = if reuse {
            let mut paths: Vec<String> = self
                .assets
                .list()
                .into_iter()
                .filter(|p| p.ends_with(lookdev::MATERIAL_EXTENSION))
                .collect();
            paths.sort();
            paths
                .into_iter()
                .filter_map(|p| self.read_material(&p).ok().map(|m| (p, m)))
                .collect()
        } else {
            Vec::new()
        };
        let in_out_dir = |p: &str| p.rsplit_once('/').is_some_and(|(d, _)| d == out_dir);
        // The bytes of one of our textures (by its path) or of a project file.
        let texture_bytes = |p: &str| -> Option<Vec<u8>> {
            match texture_files.iter().find(|(q, _, _)| q == p) {
                Some((_, b, _)) => Some(b.clone()),
                None => self.assets.read(p).ok(),
            }
        };
        let identical = |theirs: &Material, ours: &Material| {
            without_textures(theirs) == without_textures(ours)
                && texture_slots(theirs)
                    .into_iter()
                    .zip(texture_slots(ours))
                    .all(|(a, b)| match (a, b) {
                        (None, None) => true,
                        (Some(a), Some(b)) => {
                            a == b || {
                                let theirs = self.assets.read(a).ok();
                                theirs.is_some() && theirs == texture_bytes(b)
                            }
                        }
                        _ => false,
                    })
        };

        let mut used = BTreeSet::new();
        let mut materials: Vec<String> = Vec::with_capacity(scene.materials.len());
        let mut reused: Vec<String> = Vec::new();
        let mut material_files: Vec<(String, String, Material)> = Vec::new();
        for (i, m) in scene.materials.iter().enumerate() {
            let ours = gltf_to_material(m, &texture_paths);
            let mut name = file_stem(&m.name, i);
            if reuse {
                let file_name = format!("{name}{}", lookdev::MATERIAL_EXTENSION);
                let found = if is_generic_material_name(&m.name) {
                    let same = |(_, theirs): &&(String, Material)| identical(theirs, &ours);
                    let mut hits = library.iter().filter(same);
                    let first = hits.next();
                    library
                        .iter()
                        .filter(|(p, _)| in_out_dir(p))
                        .find(|e| same(e))
                        .or(first)
                } else {
                    let named = |(p, _): &&(String, Material)| {
                        p.rsplit('/')
                            .next()
                            .is_some_and(|f| f.eq_ignore_ascii_case(&file_name))
                    };
                    let first = library.iter().find(named);
                    library
                        .iter()
                        .filter(|(p, _)| in_out_dir(p))
                        .find(|e| named(e))
                        .or(first)
                };
                // Two materials of this model identical to each other share one
                // file too (generic duplicates from an exporter).
                let found = found.map(|(p, _)| p.clone()).or_else(|| {
                    material_files
                        .iter()
                        .find(|(_, _, theirs)| {
                            is_generic_material_name(&m.name) && identical(theirs, &ours)
                        })
                        .map(|(p, _, _)| p.clone())
                });
                if let Some(path) = found {
                    if !reused.contains(&path) && !material_files.iter().any(|(p, ..)| *p == path) {
                        reused.push(path.clone());
                    }
                    materials.push(path);
                    continue;
                }
            }
            while !used.insert(name.clone()) {
                name = format!("{name}_{i}");
            }
            let wanted = format!("{out_dir}/{name}{}", lookdev::MATERIAL_EXTENSION);
            let text = lookdev::material_to_ron(&ours).map_err(|e| invalid(e.to_string()))?;
            let (path, _) = free(wanted, &|_| false);
            materials.push(path.clone());
            material_files.push((path, text, ours));
        }
        // Only the textures the new materials use (a reused material has its own).
        if reuse {
            texture_files.retain(|(p, _, there)| {
                !there
                    && material_files
                        .iter()
                        .any(|(_, _, m)| m.texture_paths().any(|t| t == p))
            });
        }

        if !overwrite {
            let taken: Vec<&str> = texture_files
                .iter()
                .map(|(p, _, _)| p.as_str())
                .chain(material_files.iter().map(|(p, _, _)| p.as_str()))
                .filter(|p| self.assets.exists(p))
                .collect();
            if !taken.is_empty() {
                return Err(invalid(format!(
                    "files already exist (pass overwrite to replace them): {}",
                    taken.join(", ")
                )));
            }
        }
        for (path, png, _) in &texture_files {
            self.write_asset_bytes(path, png)?;
        }
        for (path, text, _) in &material_files {
            self.write_asset_text(path, text)?;
        }
        let mut msg = format!(
            "extracted {} material(s) and {} texture(s) from {model} into {out_dir}",
            material_files.len(),
            texture_files.len()
        );
        if !reused.is_empty() {
            msg.push_str(&format!("; reused {}", reused.join(", ")));
        }
        self.log.info("editor", msg);
        Ok(ExtractedMaterials {
            materials,
            textures: texture_files.into_iter().map(|(p, _, _)| p).collect(),
            reused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assigning_an_asset_resets_only_the_tint() {
        let mut m = Material {
            base_color: glam::Vec4::new(1.0, 0.2, 0.2, 0.5),
            emissive: glam::Vec3::X,
            emissive_strength: 4.0,
            alpha_mode: AlphaMode::Blend,
            override_asset: true,
            roughness: 0.9,
            ..Material::default()
        };
        reset_asset_tint(&mut m);
        let d = Material::default();
        assert_eq!(m.base_color, d.base_color);
        assert_eq!(m.emissive, d.emissive);
        assert_eq!(m.emissive_strength, d.emissive_strength);
        assert_eq!(m.alpha_mode, AlphaMode::Opaque);
        assert!(!m.override_asset);
        assert_eq!(m.roughness, 0.9, "the fallback material is kept");
    }

    #[test]
    fn material_instances_inherit_override_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let master = core
            .create_material(
                "assets/m/rock.material.ron",
                Some(json!({"roughness": 0.8, "metallic": 0.1})),
                false,
            )
            .unwrap();
        let inst = core.create_material_instance(&master, None).unwrap();
        assert_eq!(inst, "assets/m/rock_instance.material.ron");
        let second = core.create_material_instance(&master, None).unwrap();
        assert_ne!(second, inst, "a free name");
        let raw = core.read_material(&inst).unwrap();
        assert_eq!(raw.parent.as_deref(), Some(master.as_str()));
        assert!(raw.overrides.is_empty());
        assert_eq!(raw.roughness, 0.8, "starts as a copy");

        // Patching an instance overrides what it sets; the rest follows the parent.
        core.write_material(&inst, json!({"roughness": 0.2}))
            .unwrap();
        core.write_material(&master, json!({"roughness": 0.9, "metallic": 0.5}))
            .unwrap();
        let loaded = core.load_material(&inst).unwrap();
        assert_eq!(loaded.material.roughness, 0.2);
        assert_eq!(loaded.material.metallic, 0.5, "inherited");
        assert_eq!(core.cached_material(&inst).unwrap().metallic, 0.5);
        assert!(
            core.read_material(&inst)
                .unwrap()
                .overrides
                .contains("roughness")
        );

        // Reset: the parent's value again, as one undo step.
        let reset = core.reset_material_override(&inst, "roughness").unwrap();
        assert_eq!(reset.roughness, 0.9);
        assert!(core.read_material(&inst).unwrap().overrides.is_empty());
        assert!(core.reset_material_override(&inst, "roughness").is_err());
        assert!(core.reset_material_override(&master, "roughness").is_err());
        core.undo().unwrap();
        assert!(
            core.read_material(&inst)
                .unwrap()
                .overrides
                .contains("roughness")
        );

        // No cycles, no self-parenting, no instances of missing materials.
        assert!(
            core.write_material(&master, json!({"parent": inst.clone()}))
                .is_err()
        );
        assert!(
            core.write_material(&inst, json!({"parent": inst.clone()}))
                .is_err()
        );
        assert!(
            core.create_material_instance("assets/m/none.material.ron", None)
                .is_err()
        );
        assert!(
            core.create_material_instance(&master, Some(&master))
                .is_err()
        );

        // An entity using the instance shows the inherited values as effective.
        let id = core.create_entity("Rock", None, None).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(id, MeshRenderer::default())
                .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        core.assign_material(id, &inst).unwrap();
        let eff = core.effective_materials(id).unwrap();
        assert_eq!(eff[0].material.metallic, 0.5);
    }

    #[test]
    fn material_json_is_validated() {
        let base = Material::default();
        let m = material_from_json(
            &base,
            json!({"roughness": 0.25, "uv_transform": {"scale": [2.0, 2.0]}}),
        )
        .unwrap();
        assert_eq!(m.roughness, 0.25);
        assert_eq!(m.uv_transform.scale.x, 2.0);
        assert_eq!(m.uv_transform.rotation, 0.0, "nested fields merge");
        assert!(
            material_from_json(&base, json!({"rougness": 0.25})).is_err(),
            "typo"
        );
        assert!(material_from_json(&base, json!({"uv_transform": {"scael": 1}})).is_err());
        // Layers are written only when set, yet always editable, a field at a time.
        let coated = material_from_json(&base, json!({"layers": {"clearcoat": 0.8}})).unwrap();
        assert_eq!(coated.layers.clearcoat, 0.8);
        assert_eq!(coated.layers.ior, 1.5);
        let both = material_from_json(&coated, json!({"layers": {"ior": 1.33}})).unwrap();
        assert_eq!((both.layers.clearcoat, both.layers.ior), (0.8, 1.33));
        assert!(material_from_json(&base, json!({"layers": {"clearcot": 1}})).is_err());
        assert!(material_from_json(&base, json!({"roughness": 1e300})).is_err());
        assert!(material_from_json(&base, json!({"roughness": "x"})).is_err());
        assert!(material_from_json(&base, json!(5)).is_err());
        assert!(
            material_from_json(&base, json!({"base_color_texture": "../../secret.png"})).is_err()
        );
        let m = material_from_json(
            &base,
            json!({"alpha_mode": {"Mask": 0.3}, "filter": "Nearest"}),
        )
        .unwrap();
        assert_eq!(m.alpha_mode, AlphaMode::Mask(0.3));
        // Per-texture samplers: set (sparse), typo-checked, cleared.
        let m = material_from_json(
            &base,
            json!({"texture_samplers": {"normal": {"filter": "Nearest"}}}),
        )
        .unwrap();
        assert_eq!(
            m.texture_samplers.normal,
            Some(TextureSampling {
                filter: TextureFilter::Nearest,
                ..TextureSampling::default()
            })
        );
        assert!(material_from_json(&base, json!({"texture_samplers": {"normals": {}}})).is_err());
        assert!(
            material_from_json(&base, json!({"texture_samplers": {"normal": {"filtr": 1}}}))
                .is_err()
        );
        let cleared =
            material_from_json(&m, json!({"texture_samplers": {"normal": null}})).unwrap();
        assert!(cleared.texture_samplers.is_empty());
    }

    #[test]
    fn gltf_samplers_fold_into_the_material() {
        use ember_runtime::renderer::{SamplerOptions, TextureFilter as F, TextureWrap as W};
        let pixel = SamplerOptions {
            filter: F::Nearest,
            ..SamplerOptions::default()
        };
        let clamp = SamplerOptions {
            wrap_u: W::Clamp,
            wrap_v: W::Clamp,
            ..SamplerOptions::default()
        };
        // Three textures: two pixel-art ones and a clamped normal map. The unused slot's
        // sampler does not count.
        let m = GltfMaterial {
            base_color_texture: Some(0),
            normal_texture: Some(1),
            emissive_texture: Some(0),
            samplers: [pixel, clamp, clamp, clamp, pixel],
            ..GltfMaterial::default()
        };
        let out = gltf_to_material(&m, &[]);
        assert_eq!(out.filter, TextureFilter::Nearest);
        assert_eq!(out.wrap_u, TextureWrap::Repeat);
        assert_eq!(
            out.texture_samplers.slots(),
            [None, None, Some(texture_sampling(&clamp)), None, None]
        );
        assert_eq!(out.slot_samplings()[2].wrap_v, TextureWrap::Clamp);
        assert_eq!(out.slot_samplings()[4].filter, TextureFilter::Nearest);
        // One sampler everywhere (the usual model): no per-texture entries.
        let plain = gltf_to_material(
            &GltfMaterial {
                base_color_texture: Some(0),
                normal_texture: Some(1),
                samplers: [clamp; 5],
                ..GltfMaterial::default()
            },
            &[],
        );
        assert!(plain.texture_samplers.is_empty());
        assert_eq!(plain.wrap_u, TextureWrap::Clamp);
        // No textures: the defaults.
        let bare = gltf_to_material(&GltfMaterial::default(), &[]);
        assert_eq!(bare.sampling(), TextureSampling::default());
        assert!(bare.texture_samplers.is_empty());
        assert!(bare.layers.is_default());
        // Extracted materials keep the model's clearcoat (car paint).
        let paint = gltf_to_material(
            &GltfMaterial {
                layers: ember_runtime::renderer::MaterialLayers {
                    clearcoat: 0.8,
                    clearcoat_roughness: 0.05,
                    ..Default::default()
                },
                ..GltfMaterial::default()
            },
            &[],
        );
        assert_eq!(paint.layers.clearcoat, 0.8);
        assert_eq!(paint.layers.clearcoat_roughness, 0.05);
    }

    /// Entities with a mesh renderer below (and including) `root`, ascending.
    fn mesh_entities(core: &EditorCore, root: EntityId) -> Vec<EntityId> {
        let w = core.active_world();
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(e) = stack.pop() {
            if w.get::<MeshRenderer>(e).is_some() {
                out.push(e);
            }
            stack.extend(w.children(e));
        }
        out.sort();
        out
    }

    /// A project with a model whose one mesh has two primitives (two
    /// cubes, the second 3 m along +X) with their own glTF materials.
    fn two_part_project() -> (tempfile::TempDir, EditorCore, EntityId) {
        use ember_runtime::renderer::MeshData;
        use ember_runtime::renderer::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes};
        let mut b = GlbBuilder::new();
        let red = b.add_material(GlbMaterial {
            name: "Red".into(),
            ..GlbMaterial::default()
        });
        let blue = b.add_material(GlbMaterial {
            name: "Blue".into(),
            ..GlbMaterial::default()
        });
        let left = MeshData::cube(1.0);
        let mut right = MeshData::cube(1.0);
        for v in &mut right.vertices {
            v.position[0] += 3.0;
        }
        let mesh = b.add_mesh(
            "Pair",
            &[
                (&left, Some(red), PrimitiveAttributes::default()),
                (&right, Some(blue), PrimitiveAttributes::default()),
            ],
        );
        let node = b.add_node(GlbNode {
            name: "Pair".into(),
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![node]);
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        core.write_asset_bytes("models/pair.glb", &b.to_glb().unwrap())
            .unwrap();
        let root = core.import_model("models/pair.glb", None, None).unwrap();
        let mesh = mesh_entities(&core, root)[0];
        (dir, core, mesh)
    }

    /// A model of one node with a primitive per named material, in the given order (the
    /// glTF materials in the same order), and optionally coarser `_LOD1` level with a
    /// material of its own.
    fn named_parts_glb(materials: &[&str], lod_material: Option<&str>) -> Vec<u8> {
        use ember_runtime::renderer::MeshData;
        use ember_runtime::renderer::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes};
        let mut b = GlbBuilder::new();
        let parts: Vec<(MeshData, usize)> = materials
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let m = b.add_material(GlbMaterial {
                    name: (*name).into(),
                    ..GlbMaterial::default()
                });
                let mut cube = MeshData::cube(1.0);
                for v in &mut cube.vertices {
                    v.position[0] += 3.0 * i as f32;
                }
                (cube, m)
            })
            .collect();
        let refs: Vec<_> = parts
            .iter()
            .map(|(mesh, m)| (mesh, Some(*m), PrimitiveAttributes::default()))
            .collect();
        let mesh = b.add_mesh("Parts", &refs);
        let suffix = if lod_material.is_some() { "_LOD0" } else { "" };
        let mut roots = vec![b.add_node(GlbNode {
            name: format!("Parts{suffix}"),
            mesh: Some(mesh),
            ..GlbNode::default()
        })];
        if let Some(name) = lod_material {
            let m = b.add_material(GlbMaterial {
                name: name.into(),
                ..GlbMaterial::default()
            });
            let low = MeshData::cube(1.0);
            let mesh = b.add_mesh("Low", &[(&low, Some(m), PrimitiveAttributes::default())]);
            roots.push(b.add_node(GlbNode {
                name: "Parts_LOD1".into(),
                mesh: Some(mesh),
                ..GlbNode::default()
            }));
        }
        b.set_scene_roots(roots);
        b.to_glb().unwrap()
    }

    /// Extracted and hand-assigned slots stay on their glTF material when a re-export
    /// reorders the primitives and materials, on the placed instance and on new ones.
    #[test]
    fn slots_follow_their_material_through_a_re_export() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        let model = "models/parts.glb";
        core.write_asset_bytes(model, &named_parts_glb(&["Red", "Blue", "Green"], None))
            .unwrap();
        let root = core.import_model(model, None, None).unwrap();
        let mesh = mesh_entities(&core, root)[0];
        let (extracted, _) = core
            .extract_and_assign_materials(model, None, false, None)
            .unwrap();
        let [red, blue, green] = [0, 1, 2].map(|i| extracted.materials[i].clone());
        let custom = "mats/custom.material.ron";
        core.create_material(custom, None, false).unwrap();
        assert!(core.assign_material_slot(mesh, 2, custom).unwrap());
        let labels = |core: &EditorCore, id| -> Vec<String> {
            core.effective_materials(id)
                .unwrap()
                .into_iter()
                .map(|m| m.label)
                .collect()
        };
        assert_eq!(labels(&core, mesh), [red.as_str(), blue.as_str(), custom]);

        // Re-exported: Green, Red, Blue.
        core.write_asset_bytes(model, &named_parts_glb(&["Green", "Red", "Blue"], None))
            .unwrap();
        assert_eq!(labels(&core, mesh), [custom, red.as_str(), blue.as_str()]);
        let placed = core.import_model(model, None, None).unwrap();
        let placed = mesh_entities(&core, placed)[0];
        assert_eq!(
            labels(&core, placed),
            [green.as_str(), red.as_str(), blue.as_str()],
            "the settings remember the extracted materials by name"
        );
        // The inspector's slot of the moved primitive is the custom one, and clearing it
        // leaves the others.
        let info = core.model_materials(model).unwrap();
        let mut mr = (*core.active_world().get::<MeshRenderer>(mesh).unwrap()).clone();
        assert_eq!(info.slot_of(&mr, 0, 0), Some(custom));
        mr.set_material_slot(0, info.slot_key(Some(0)), None, |k| info.has_slot_key(k));
        assert_eq!(info.slot_of(&mr, 0, 0), None);
        // The others never had instance slots: the model's materials apply to them.
        assert_eq!(info.slot_of(&mr, 0, 2), None);
        assert_eq!(
            core.model_material_remap(model, &info),
            [Some(green.clone()), Some(red.clone()), Some(blue.clone())]
        );
    }

    /// A model of one node whose glTF materials are `materials` (document order, may be
    /// unnamed or repeat names) and whose primitives use the materials `order`, in that
    /// order.
    fn ordered_parts_glb(materials: &[&str], order: &[usize]) -> Vec<u8> {
        use ember_runtime::renderer::MeshData;
        use ember_runtime::renderer::glb::{GlbBuilder, GlbMaterial, GlbNode, PrimitiveAttributes};
        let mut b = GlbBuilder::new();
        let ids: Vec<usize> = materials
            .iter()
            .map(|name| {
                b.add_material(GlbMaterial {
                    name: (*name).into(),
                    ..GlbMaterial::default()
                })
            })
            .collect();
        let parts: Vec<MeshData> = (0..order.len())
            .map(|i| {
                let mut cube = MeshData::cube(1.0);
                for v in &mut cube.vertices {
                    v.position[0] += 3.0 * i as f32;
                }
                cube
            })
            .collect();
        let refs: Vec<_> = parts
            .iter()
            .zip(order)
            .map(|(mesh, &m)| (mesh, Some(ids[m]), PrimitiveAttributes::default()))
            .collect();
        let mesh = b.add_mesh("Parts", &refs);
        let root = b.add_node(GlbNode {
            name: "Parts".into(),
            mesh: Some(mesh),
            ..GlbNode::default()
        });
        b.set_scene_roots(vec![root]);
        b.to_glb().unwrap()
    }

    /// Unnamed materials and materials sharing a name get generated slot keys, so their
    /// slots also stay with them when a re-export reorders the primitives and adds a
    /// material.
    #[test]
    fn unnamed_and_duplicate_material_slots_follow_a_re_export() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        let model = "models/anon.glb";
        let materials = ["", "Metal", "", "Metal"];
        core.write_asset_bytes(model, &ordered_parts_glb(&materials, &[0, 1, 2, 3]))
            .unwrap();
        let root = core.import_model(model, None, None).unwrap();
        let mesh = mesh_entities(&core, root)[0];
        let info = core.model_materials(model).unwrap();
        assert_eq!(info.keys, ["#0", "#0:Metal", "#1", "#1:Metal"]);
        let custom: Vec<String> = (0..4)
            .map(|i| {
                let path = format!("mats/custom{i}.material.ron");
                core.create_material(&path, None, false).unwrap();
                assert!(core.assign_material_slot(mesh, i, &path).unwrap());
                path
            })
            .collect();
        let labels = |core: &EditorCore| -> Vec<String> {
            core.effective_materials(mesh)
                .unwrap()
                .into_iter()
                .map(|m| m.label)
                .collect()
        };
        assert_eq!(labels(&core), custom);
        let keys = core
            .active_world()
            .get::<MeshRenderer>(mesh)
            .unwrap()
            .material_slot_names
            .clone();
        assert_eq!(keys, info.keys, "every slot has a key");

        // Re-exported with a new material first and the primitives reversed.
        let materials = ["Wood", "", "Metal", "", "Metal"];
        core.write_asset_bytes(model, &ordered_parts_glb(&materials, &[4, 3, 2, 1]))
            .unwrap();
        assert_eq!(
            labels(&core),
            [3, 2, 1, 0].map(|i| custom[i].clone()),
            "each slot stays with its material"
        );
    }

    /// A LOD level with a material of its own (one material per level, like
    /// `lod_rock.glb`) gets that material's extracted asset, not the model's material.
    #[test]
    fn lod_levels_with_their_own_materials_get_the_extracted_assets() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        let model = "models/rock.glb";
        core.write_asset_bytes(model, &named_parts_glb(&["RockHigh"], Some("RockLow")))
            .unwrap();
        let root = core.import_model(model, None, None).unwrap();
        let meshes = mesh_entities(&core, root);
        assert_eq!(meshes.len(), 1, "the level is drawn by the LOD 0 entity");
        let mesh = meshes[0];
        assert!(
            core.active_world()
                .get::<ember_runtime::core::Lod>(mesh)
                .is_some()
        );
        let (extracted, _) = core
            .extract_and_assign_materials(model, None, false, None)
            .unwrap();
        let info = core.model_materials(model).unwrap();
        let low_material = info.keys.iter().position(|k| k == "RockLow").unwrap();
        let low = extracted.materials[low_material].clone();
        // The model's remap covers the level's own material (the renderer looks it up by
        // the drawn primitive's glTF material, whichever level is drawn).
        assert_eq!(
            core.model_material_remap(model, &info)[low_material].as_deref(),
            Some(low.as_str())
        );
        // Assigned explicitly to an instance, the level's material gets a keyed slot.
        core.extract_and_assign_materials(model, None, false, Some(&[mesh]))
            .unwrap();
        let mr = (*core.active_world().get::<MeshRenderer>(mesh).unwrap()).clone();
        assert_eq!(
            mr.material_slot(None, "RockLow", |k| info.has_slot_key(k)),
            Some(low.as_str()),
            "{mr:?}"
        );
        assert_eq!(mr.material_slots.len(), 2);
    }

    #[test]
    fn a_material_goes_onto_the_primitive_under_the_ray() {
        use ember_runtime::core::glam::Vec3;
        let (_d, mut core, mesh) = two_part_project();
        let at = core.active_world().global_transform(mesh).translation();
        // The triangle-exact cast knows which primitive it hit.
        let left = core
            .raycast_surface(at + Vec3::new(0.0, 0.0, 5.0), Vec3::NEG_Z, &[], false)
            .unwrap();
        assert_eq!((left.entity, left.primitive), (Some(mesh), Some(0)));
        let right = core
            .raycast_surface(at + Vec3::new(3.0, 0.0, 5.0), Vec3::NEG_Z, &[], false)
            .unwrap();
        assert_eq!((right.entity, right.primitive), (Some(mesh), Some(1)));
        let ground = core
            .raycast_surface(Vec3::new(50.0, 5.0, 0.0), Vec3::NEG_Y, &[], true)
            .unwrap();
        assert_eq!((ground.entity, ground.primitive), (None, None));

        let mat = core
            .create_material("materials/gold.material.ron", None, false)
            .unwrap();
        let undo = core.history.undo_len();
        assert!(core.assign_material_slot(mesh, 1, &mat).unwrap());
        assert_eq!(core.history.undo_len(), undo + 1, "one undo step");
        let mr = MeshRenderer::clone(&core.active_world().get::<MeshRenderer>(mesh).unwrap());
        assert_eq!(mr.material_slots, vec![None, Some(mat.clone())]);
        assert_eq!(
            mr.material_asset, None,
            "the other primitive keeps its material"
        );
        // Refused: a primitive the mesh does not have, a missing material,
        // an entity without a mesh.
        assert!(core.assign_material_slot(mesh, 2, &mat).is_err());
        assert!(
            core.assign_material_slot(mesh, 0, "materials/none.material.ron")
                .is_err()
        );
        let empty = core.edit("e", |w, _| Ok(w.spawn_named("Empty"))).unwrap();
        assert!(core.assign_material_slot(empty, 0, &mat).is_err());
        core.undo().unwrap();
        core.undo().unwrap();
        assert!(
            core.active_world()
                .get::<MeshRenderer>(mesh)
                .unwrap()
                .material_slots
                .is_empty()
        );
        // A built-in shape has one part: it takes the material whole.
        let cube = core
            .edit("cube", |w, _| {
                let cube = w.spawn_named("Cube");
                w.insert(
                    cube,
                    MeshRenderer::primitive(
                        ember_runtime::core::Primitive::Cube,
                        Material::default(),
                    ),
                )
                .map_err(|e| invalid(e.to_string()))?;
                Ok(cube)
            })
            .unwrap();
        assert!(!core.assign_material_slot(cube, 0, &mat).unwrap());
        assert_eq!(
            core.active_world()
                .get::<MeshRenderer>(cube)
                .unwrap()
                .material_asset,
            Some(mat)
        );
    }

    fn crate_project() -> (tempfile::TempDir, EditorCore, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb");
        let r = core
            .import_files(&[src], &crate::core::ImportOptions::default())
            .unwrap();
        let model = r.imported[0].clone();
        (dir, core, model)
    }

    #[test]
    fn materials_go_on_every_part_of_a_blockout_piece_and_a_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mat = core
            .create_material("m/brick.material.ron", None, false)
            .unwrap();
        let wall = core
            .create_blockout(
                ember_runtime::core::BlockoutShape::DEFAULT_DOOR_WALL,
                None,
                ember_runtime::core::Transform::default(),
            )
            .unwrap();
        let parts = super::super::blockout::parts(&core.world, wall);
        assert!(parts.len() > 1);
        // On the piece (it has no mesh of its own) or on any part: all parts.
        for target in [wall, parts[parts.len() - 1]] {
            core.edit("reset", |w, _| {
                for p in &parts {
                    w.get_mut::<MeshRenderer>(*p).unwrap().material_asset = None;
                }
                Ok(())
            })
            .unwrap();
            core.assign_material(target, &mat).unwrap();
            for p in &parts {
                assert_eq!(
                    core.world
                        .get::<MeshRenderer>(*p)
                        .unwrap()
                        .material_asset
                        .as_deref(),
                    Some(mat.as_str())
                );
            }
        }
        // The look survives a rebuild (the first part is the template).
        core.edit("longer", |w, _| {
            if let Some(mut b) = w.get_mut::<ember_runtime::core::Blockout>(wall)
                && let ember_runtime::core::BlockoutShape::Wall { length, .. } = &mut b.shape
            {
                *length = 6.0;
            }
            Ok(())
        })
        .unwrap();
        for p in super::super::blockout::parts(&core.world, wall) {
            assert_eq!(
                core.world
                    .get::<MeshRenderer>(p)
                    .unwrap()
                    .material_asset
                    .as_deref(),
                Some(mat.as_str())
            );
        }
        // A model's root takes it on all of its meshes; an empty entity refuses.
        let model = glossy_model(&mut core);
        let root = core.import_model(&model, None, None).unwrap();
        core.assign_material(root, &mat).unwrap();
        for m in mesh_entities(&core, root) {
            assert_eq!(
                core.world
                    .get::<MeshRenderer>(m)
                    .unwrap()
                    .material_asset
                    .as_deref(),
                Some(mat.as_str())
            );
        }
        let empty = core.create_entity("Empty", None, None).unwrap();
        let err = core.assign_material(empty, &mat).unwrap_err().to_string();
        assert!(err.contains("no mesh"), "{err}");
    }

    /// A one-triangle glTF (external buffer) whose two meshes use a material
    /// with roughness 0 (an exporter's default) and a rough one.
    fn glossy_model(core: &mut EditorCore) -> String {
        let mut bin = Vec::new();
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        core.write_asset_bytes("m/tri.bin", &bin).unwrap();
        let gltf = json!({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "tri.bin", "byteLength": 36}],
            "bufferViews": [{"buffer": 0, "byteLength": 36}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                "min": [0, 0, 0], "max": [1, 1, 0]}],
            "materials": [
                {"name": "Shiny", "pbrMetallicRoughness": {"roughnessFactor": 0.0, "metallicFactor": 0.0}},
                {"name": "Rough", "pbrMetallicRoughness": {"roughnessFactor": 0.8, "metallicFactor": 0.0}}
            ],
            "meshes": [
                {"primitives": [{"attributes": {"POSITION": 0}, "material": 0}]},
                {"primitives": [{"attributes": {"POSITION": 0}, "material": 1}]}
            ],
            "nodes": [{"mesh": 0, "name": "a"}, {"mesh": 1, "name": "b"}],
            "scenes": [{"nodes": [0, 1]}],
            "scene": 0
        });
        core.write_asset_bytes("m/tri.gltf", gltf.to_string().as_bytes())
            .unwrap();
        "m/tri.gltf".to_string()
    }

    #[test]
    fn glossy_plastic_is_detected_and_made_matte() {
        let glossy = Material {
            roughness: 0.0,
            ..Material::default()
        };
        assert!(looks_like_glossy_plastic(&glossy));
        assert!(!looks_like_glossy_plastic(&Material::default()));
        // Polished metal, glass and custom shaders may be smooth on purpose.
        for m in [
            Material {
                metallic: 1.0,
                ..glossy.clone()
            },
            Material {
                alpha_mode: AlphaMode::Blend,
                ..glossy.clone()
            },
            Material {
                shader: Some("shaders/water.wgsl".into()),
                ..glossy.clone()
            },
            Material {
                roughness: f32::NAN,
                ..glossy.clone()
            },
        ] {
            assert!(!looks_like_glossy_plastic(&m), "{m:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let model = glossy_model(&mut core);
        let root = core.import_model(&model, None, None).unwrap();
        let meshes = mesh_entities(&core, root);
        let shiny = meshes
            .iter()
            .copied()
            .find(|m| {
                core.effective_materials(*m)
                    .unwrap()
                    .iter()
                    .any(|e| looks_like_glossy_plastic(&e.base))
            })
            .expect("a glossy mesh");
        assert_eq!(
            core.effective_materials(shiny).unwrap()[0].source,
            MaterialSource::Model
        );
        // The embedded materials are extracted; only the glossy one changes.
        let changed = core.make_materials_matte(shiny).unwrap();
        assert_eq!(changed.len(), 1, "{changed:?}");
        let eff = core.effective_materials(shiny).unwrap();
        assert_eq!(eff[0].source, MaterialSource::Remap);
        assert_eq!(eff[0].base.roughness, MATTE_ROUGHNESS);
        let others: Vec<f32> = meshes
            .iter()
            .filter(|m| **m != shiny)
            .map(|m| core.effective_materials(*m).unwrap()[0].base.roughness)
            .collect();
        assert_eq!(others, vec![0.8]);
        // Nothing left to fix.
        assert!(core.make_materials_matte(shiny).unwrap().is_empty());
    }

    #[test]
    fn model_materials_are_listed_and_cached() {
        let (_d, core, model) = crate_project();
        let info = core.model_materials(&model).unwrap();
        assert_eq!(info.names, vec!["CrateWood"]);
        assert_eq!(info.nodes[0], vec![Some(0)]);
        assert!(info.nodes.iter().all(|n| n.iter().all(|m| *m == Some(0))));
        let m = &info.materials[0];
        assert_eq!(m.base_color_texture.as_deref(), Some("<model texture 0>"));
        assert!(m.metallic_roughness_texture.is_some());
        assert!(
            Arc::ptr_eq(&info, &core.model_materials(&model).unwrap()),
            "cached"
        );
        assert!(core.model_materials("missing.glb").is_err());
    }

    #[test]
    fn exposed_parameters_and_entry_overrides() {
        use material_instance::MaterialParameter;
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let master = core
            .create_material(
                "m/paint.material.ron",
                Some(json!({"shader_params": {"flake": [1, 0, 0, 0], "gloss": [0.5, 0, 0, 0]}})),
                false,
            )
            .unwrap();
        let inst = core.create_material_instance(&master, None).unwrap();
        // Without an exposed list an instance shows the standard fields.
        let standard = core.material_parameters(&inst).unwrap();
        assert_eq!(
            standard.len(),
            material_instance::standard_parameters().len()
        );
        assert!(standard.iter().all(|(_, on)| !on));
        let list = vec![
            MaterialParameter::new("base_color", "Paint colour", "Paint"),
            MaterialParameter::new("shader_params.flake", "Flakes", "Paint"),
        ];
        assert_eq!(
            core.set_material_parameters(&master, list.clone()).unwrap(),
            list
        );
        assert!(
            core.set_material_parameters(&inst, list.clone()).is_err(),
            "set on the root"
        );
        for bad in ["nope", "roughness.x", "shader_params.", "parent"] {
            assert!(
                core.set_material_parameters(&master, vec![MaterialParameter::new(bad, "", "")])
                    .is_err(),
                "{bad}"
            );
        }
        // An instance edits one shader parameter: only that entry is overridden.
        core.write_material(&inst, json!({"shader_params": {"flake": [0, 1, 0, 0]}}))
            .unwrap();
        let raw = core.read_material(&inst).unwrap();
        assert_eq!(raw.overrides, ["shader_params.flake".to_string()].into());
        assert!(raw.parameters == list || raw.parameters.is_empty() || raw.parameters == list);
        core.write_material(&master, json!({"shader_params": {"gloss": [0.9, 0, 0, 0]}}))
            .unwrap();
        let m = core.load_material(&inst).unwrap().material;
        assert_eq!(m.shader_params["flake"].y, 1.0, "own");
        assert_eq!(m.shader_params["gloss"].x, 0.9, "inherited");
        assert_eq!(m.parameters, list, "the parent's list");
        let shown = core.material_parameters(&inst).unwrap();
        assert_eq!(shown.len(), 2);
        assert!(!shown[0].1 && shown[1].1);
        // Resetting one entry of a whole-field override keeps the others overridden.
        core.write_material(&inst, json!({"overrides": ["shader_params"]}))
            .unwrap();
        core.reset_material_override(&inst, "shader_params.flake")
            .unwrap();
        let raw = core.read_material(&inst).unwrap();
        assert_eq!(raw.overrides, ["shader_params.gloss".to_string()].into());
    }

    #[test]
    fn objects_get_their_own_material_instance() {
        let (_d, mut core, model) = crate_project();
        let root = core.import_model(&model, None, None).unwrap();
        let mesh = mesh_entities(&core, root)[0];
        core.rename_entity(mesh, "Red Crate (2)").unwrap();
        // The model's own material is extracted first, then the instance is the slot's.
        let path = core.make_material_instance_for(mesh, None).unwrap();
        assert!(path.ends_with("_red_crate_2.material.ron"), "{path}");
        let own = core.read_material(&path).unwrap();
        assert!(own.parent.is_some());
        let eff = core.effective_materials(mesh).unwrap();
        assert_eq!(eff[0].label, path);
        // One primitive: the instance becomes the whole mesh's material.
        assert_eq!(eff[0].source, MaterialSource::Asset);
        // Again: an instance of the instance, numbered.
        let again = core.make_material_instance_for(mesh, Some(0)).unwrap();
        assert_ne!(again, path);
        assert!(core.make_material_instance_for(mesh, Some(5)).is_err());
        // A plain mesh with a material asset gets it as its material asset.
        let mat = core
            .create_material("m/stone.material.ron", None, false)
            .unwrap();
        let cube = core.create_entity("Cube", None, None).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(cube, MeshRenderer::default())
                .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        assert!(
            core.make_material_instance_for(cube, None).is_err(),
            "inline values"
        );
        core.assign_material(cube, &mat).unwrap();
        let p = core.make_material_instance_for(cube, None).unwrap();
        assert_eq!(p, "m/stone_cube.material.ron");
        assert_eq!(
            core.active_world()
                .get::<MeshRenderer>(cube)
                .unwrap()
                .material_asset
                .as_deref(),
            Some(p.as_str())
        );
    }

    #[test]
    fn instances_are_found_and_materials_cached() {
        let (_d, mut core, model) = crate_project();
        let a = core.import_model(&model, None, None).unwrap();
        let b = core.import_model(&model, None, None).unwrap();
        let (ma, mb) = (mesh_entities(&core, a), mesh_entities(&core, b));
        assert_eq!(core.model_instance_meshes(ma[0]), ma, "one instance only");
        assert_eq!(core.model_instance_meshes(mb[0]), mb);
        assert!(
            core.model_instance_meshes(a).is_empty(),
            "the root draws nothing"
        );
        // A renamed root inside a group with other meshes: the group is not the instance.
        let group = core
            .edit("group", |w, _| {
                let g = w.spawn_named("Props");
                let cube = w.spawn_named("Cube");
                w.insert(
                    cube,
                    MeshRenderer::primitive(
                        ember_runtime::core::Primitive::Cube,
                        Material::default(),
                    ),
                )
                .map_err(|e| invalid(e.to_string()))?;
                w.insert(cube, ember_runtime::core::Parent(g))
                    .map_err(|e| invalid(e.to_string()))?;
                w.insert(b, ember_runtime::core::Parent(g))
                    .map_err(|e| invalid(e.to_string()))?;
                w.insert(b, ember_runtime::core::Name("Stack".into()))
                    .map_err(|e| invalid(e.to_string()))?;
                Ok(g)
            })
            .unwrap();
        assert_eq!(core.model_instance_meshes(mb[0]), mb, "renamed root found");
        assert!(core.active_world().parent(b) == Some(group));
        // Extraction limited to one instance leaves the other alone.
        let (_, assigned) = core
            .extract_and_assign_materials(&model, None, false, Some(&ma))
            .unwrap();
        assert_eq!(assigned, ma);
        for e in &mb {
            let w = core.active_world();
            assert!(w.get::<MeshRenderer>(*e).unwrap().material_slots.is_empty());
        }
        let slot = core
            .active_world()
            .get::<MeshRenderer>(ma[0])
            .unwrap()
            .material_slots[0]
            .clone()
            .unwrap();
        assert_eq!(core.material_users(&slot), ma.len());
        // Cached reads follow the file.
        assert_eq!(
            core.cached_material(&slot).unwrap().roughness,
            core.read_material(&slot).unwrap().roughness
        );
        core.write_material(&slot, serde_json::json!({"roughness": 0.125}))
            .unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(core.project_dir.join(&slot))
            .unwrap();
        file.set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(core.cached_material(&slot).unwrap().roughness, 0.125);
        assert!(core.cached_material("missing.material.ron").is_err());
        assert!(core.model_materials("missing.glb").is_err());
        assert!(
            core.model_materials("missing.glb").is_err(),
            "failures are cached too"
        );
    }

    #[test]
    fn extracting_assigns_slots_that_keep_textures() {
        let (_d, mut core, model) = crate_project();
        let a = core.import_model(&model, None, None).unwrap();
        let meshes = mesh_entities(&core, a);
        assert!(!meshes.is_empty());
        let mesh = meshes[0];
        // Before: the model's own material, textures labelled.
        let before = core.effective_materials(mesh).unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].source, MaterialSource::Model);
        assert_eq!(before[0].label, "CrateWood");
        let (extracted, assigned) = core
            .extract_and_assign_materials(&model, None, false, None)
            .unwrap();
        assert!(
            assigned.is_empty(),
            "bound to the model, no instance edited"
        );
        let after = core.effective_materials(mesh).unwrap();
        assert_eq!(after[0].source, MaterialSource::Remap);
        assert_eq!(after[0].label, extracted.materials[0]);
        let tex = after[0].material.base_color_texture.clone().unwrap();
        assert!(
            core.assets.exists(&tex),
            "extracted texture {tex} referenced"
        );
        // A new instance uses them too, without slots of its own.
        let b = core.import_model(&model, None, None).unwrap();
        for e in mesh_entities(&core, b) {
            assert!(
                core.active_world()
                    .get::<MeshRenderer>(e)
                    .unwrap()
                    .material_slots
                    .is_empty()
            );
            assert_eq!(
                core.effective_materials(e).unwrap()[0].label,
                extracted.materials[0]
            );
        }
        // Extracting again reuses the files instead of failing; assigning to chosen
        // instances writes their slots.
        let (again, changed) = core
            .extract_and_assign_materials(&model, None, false, Some(&meshes))
            .unwrap();
        assert_eq!(again.materials, extracted.materials);
        assert_eq!(changed, meshes);
        assert_eq!(
            core.effective_materials(mesh).unwrap()[0].source,
            MaterialSource::Slot
        );
        // Undo takes the instance slots off again.
        core.undo().unwrap();
        assert!(
            core.active_world()
                .get::<MeshRenderer>(mesh)
                .is_none_or(|m| m.material_slots.is_empty())
        );
    }

    /// Overrides are seeded from `base`, the source material before layering: switching on
    /// the emissive or glow override must keep the look (the layered value has the glow
    /// strength multiplied in already).
    #[test]
    fn the_base_material_is_the_unlayered_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = core
            .create_material(
                "glow.material.ron",
                Some(json!({"emissive": [1.0, 0.0, 0.0], "emissive_strength": 4.0})),
                false,
            )
            .unwrap();
        let id = core
            .edit("spawn", |w, _| {
                let id = w.spawn_named("Lamp");
                w.insert(
                    id,
                    MeshRenderer {
                        material_asset: Some(path.clone()),
                        ..MeshRenderer::default()
                    },
                )
                .unwrap();
                Ok(id)
            })
            .unwrap();
        let e = core.effective_materials(id).unwrap();
        assert_eq!(e[0].base.emissive, glam::Vec3::new(1.0, 0.0, 0.0));
        assert_eq!(e[0].base.emissive_strength, 4.0);
        // Seeding both overrides from the base renders exactly as before.
        let seeded = lookdev::MaterialOverrides {
            emissive: Some(e[0].base.emissive),
            emissive_strength: Some(e[0].base.emissive_strength),
            ..lookdev::MaterialOverrides::default()
        };
        let mr = MeshRenderer {
            material_overrides: seeded,
            ..MeshRenderer::default()
        };
        let relayered = lookdev::layer_material(&e[0].base, &mr.material, &mr.material_overrides);
        assert_eq!(relayered.emissive, e[0].material.emissive);
        assert_eq!(relayered.emissive_strength, e[0].material.emissive_strength);
    }

    /// Re-extracting into another folder points the settings and slots there even when
    /// the model has no textures; folders use the whole file stem.
    #[test]
    fn re_extraction_follows_the_new_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/morph_cube.glb");
        let copy = dir.path().join("cube.v1.glb");
        std::fs::copy(&src, &copy).unwrap();
        let model = "cube.v1.glb".to_string();
        let root = core.import_model(&model, None, None).unwrap();
        let meshes = mesh_entities(&core, root);
        let (first, _) = core
            .extract_and_assign_materials(&model, None, false, None)
            .unwrap();
        assert!(first.textures.is_empty(), "the model has no textures");
        assert!(
            first.materials[0].starts_with("cube.v1_materials/"),
            "{:?}",
            first.materials
        );
        let (second, _) = core
            .extract_and_assign_materials(&model, Some("other"), false, None)
            .unwrap();
        assert!(second.materials[0].starts_with("other/"));
        let settings = core.model_import_settings(&model).unwrap();
        assert_eq!(
            settings.materials[0].as_deref(),
            Some(second.materials[0].as_str())
        );
        assert_eq!(
            core.effective_materials(meshes[0]).unwrap()[0].label,
            second.materials[0]
        );
    }

    #[test]
    fn effective_values_follow_the_renderer_rules() {
        let (_d, mut core, model) = crate_project();
        let path = core
            .create_material(
                "m/red.material.ron",
                Some(serde_json::json!({"roughness": 0.2, "base_color": [1.0, 0.0, 0.0, 1.0]})),
                false,
            )
            .unwrap();
        let id = core
            .edit("spawn", |w, _| {
                let id = w.spawn_named("Ball");
                w.insert(
                    id,
                    MeshRenderer {
                        material_asset: Some(path.clone()),
                        ..MeshRenderer::default()
                    },
                )
                .unwrap();
                Ok(id)
            })
            .unwrap();
        let set = |core: &mut EditorCore, f: &dyn Fn(&mut MeshRenderer)| {
            core.edit("set", |w, _| {
                f(&mut w.get_mut::<MeshRenderer>(id).unwrap());
                Ok(())
            })
            .unwrap();
        };
        let e = core.effective_materials(id).unwrap();
        assert_eq!(e[0].source, MaterialSource::Asset);
        assert_eq!(
            e[0].material.roughness, 0.2,
            "the asset's, not the inline 0.5"
        );
        set(&mut core, &|mr| {
            mr.material.metallic = 1.0; // inline: ignored under an asset
            mr.material.base_color = glam::Vec4::new(0.5, 1.0, 1.0, 1.0);
            mr.material_overrides.roughness = Some(0.7);
        });
        let e = core.effective_materials(id).unwrap();
        assert_eq!(e[0].material.metallic, 0.0);
        assert_eq!(e[0].material.roughness, 0.7, "override");
        assert_eq!(e[0].material.base_color.x, 0.5, "tint");
        // A broken asset falls back to the inline material, with a warning.
        set(&mut core, &|mr| {
            mr.material_asset = Some("m/missing.material.ron".into())
        });
        let e = core.effective_materials(id).unwrap();
        assert_eq!(e[0].source, MaterialSource::Inline);
        assert!(e[0].warning.as_deref().unwrap().contains("missing"));
        assert_eq!(
            e[0].material.roughness, 0.7,
            "overrides apply to inline too"
        );
        // glTF: a slot for a model primitive; a bad slot falls back to the model's material.
        set(&mut core, &|mr| {
            mr.material_asset = None;
            mr.mesh = MeshSource::Gltf {
                path: model.clone(),
                node: 0,
            };
            mr.material_slots = vec![Some("m/nope.material.ron".into())];
        });
        let e = core.effective_materials(id).unwrap();
        assert_eq!(e[0].source, MaterialSource::Model);
        assert!(e[0].warning.is_some());
        assert!(core.effective_materials(EntityId(999_999)).is_err());
        assert!(
            core.assign_model_materials(&model, &[Some("../bad.material.ron".into())], None)
                .is_err()
        );
    }

    #[test]
    fn exporter_default_material_names_are_generic() {
        for n in [
            "",
            "Material",
            "Material.001",
            "Material #25",
            "02 - Default",
            "lambert1",
            "DefaultMaterial",
            "initialShadingGroup",
            "material3",
        ] {
            assert!(is_generic_material_name(n), "{n:?}");
        }
        for n in [
            "Stone",
            "M_Brick",
            "Wood Planks",
            "Metal_02",
            "Material_Gold",
        ] {
            assert!(!is_generic_material_name(n), "{n:?}");
        }
    }

    #[test]
    fn file_stems_are_safe() {
        assert_eq!(file_stem("Wood Planks/01", 0), "Wood_Planks_01");
        assert_eq!(file_stem("..", 3), "material3");
        assert_eq!(file_stem("", 7), "material7");
        assert_eq!(file_stem(&"x".repeat(200), 0).len(), 64);
    }
}
