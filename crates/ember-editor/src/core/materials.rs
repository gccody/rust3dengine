//! Material assets in the editor: creating, reading and patching `.material.ron` files, and
//! extracting a glTF model's materials (and embedded textures, as PNG files) into material
//! assets that scenes can reference and artists can edit.
//!
//! Material JSON coming from clients is validated before anything is written: unknown
//! fields are rejected (typos would otherwise be silently ignored by serde defaults), numbers
//! must be finite, and texture paths must be project paths. Running renderers pick up the
//! written files through their material hot reload.

use std::collections::BTreeSet;

use ember_runtime::core::assets::{AssetSource, normalize_path, resolve_relative};
use ember_runtime::core::lookdev::{self, TextureTransforms, UvTransform};
use ember_runtime::core::{AlphaMode, Material};
use ember_runtime::renderer::gltf_import::{GltfMaterial, parse_gltf};
use serde::Serialize;
use serde_json::Value;

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Files written by [`EditorCore::extract_gltf_materials`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtractedMaterials {
    /// Material asset paths, one per glTF material (document order).
    pub materials: Vec<String>,
    /// PNG texture paths (each distinct embedded image once).
    pub textures: Vec<String>,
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
                let Some(expected) = s.get(k) else {
                    let known: Vec<&String> = s.keys().collect();
                    return Err(invalid(format!(
                        "unknown material field `{at}{k}` (known: {known:?})"
                    )));
                };
                // Optional fields (null in the default) and enum values accept any shape;
                // serde validates them below.
                if expected.is_object() {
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
    let shape =
        serde_json::to_value(Material::default()).map_err(|e| EditorError::Io(e.to_string()))?;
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

/// Converts an imported glTF material to a scene material referencing extracted textures.
fn gltf_to_material(m: &GltfMaterial, textures: &[Option<String>]) -> Material {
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
        ..Material::default()
    }
}

impl EditorCore {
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
    /// change) and returns the result.
    pub fn write_material(&mut self, path: &str, patch: Value) -> EditorResult<Material> {
        let current = self.read_material(path)?;
        let material = material_from_json(&current, patch)?;
        let path = lookdev::material_path(path).map_err(|e| invalid(e.to_string()))?;
        self.save_material(&path, &material)?;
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
        let stem = file
            .split('.')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("model");
        let out_dir = match out_dir {
            Some(d) => normalize_path(d).map_err(|e| invalid(e.to_string()))?,
            None => match model.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{stem}_materials"),
                None => format!("{stem}_materials"),
            },
        };

        // Each distinct image once (a glTF image used as color and as data is decoded twice).
        let mut texture_files: Vec<(String, Vec<u8>)> = Vec::new();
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
            let path = format!("{out_dir}/{stem}_tex{}.png", texture_files.len());
            texture_files.push((path.clone(), png.into_inner()));
            texture_paths.push(Some(path));
        }

        let mut used = BTreeSet::new();
        let mut material_files: Vec<(String, String)> = Vec::new();
        for (i, m) in scene.materials.iter().enumerate() {
            let mut name = file_stem(&m.name, i);
            while !used.insert(name.clone()) {
                name = format!("{name}_{i}");
            }
            let path = format!("{out_dir}/{name}{}", lookdev::MATERIAL_EXTENSION);
            let text = lookdev::material_to_ron(&gltf_to_material(m, &texture_paths))
                .map_err(|e| invalid(e.to_string()))?;
            material_files.push((path, text));
        }

        if !overwrite {
            let taken: Vec<&str> = texture_files
                .iter()
                .map(|(p, _)| p.as_str())
                .chain(material_files.iter().map(|(p, _)| p.as_str()))
                .filter(|p| self.assets.exists(p))
                .collect();
            if !taken.is_empty() {
                return Err(invalid(format!(
                    "files already exist (pass overwrite to replace them): {}",
                    taken.join(", ")
                )));
            }
        }
        for (path, png) in &texture_files {
            self.write_asset_bytes(path, png)?;
        }
        for (path, text) in &material_files {
            self.write_asset_text(path, text)?;
        }
        self.log.info(
            "editor",
            format!(
                "extracted {} material(s) and {} texture(s) from {model} into {out_dir}",
                material_files.len(),
                texture_files.len()
            ),
        );
        Ok(ExtractedMaterials {
            materials: material_files.into_iter().map(|(p, _)| p).collect(),
            textures: texture_files.into_iter().map(|(p, _)| p).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    }

    #[test]
    fn file_stems_are_safe() {
        assert_eq!(file_stem("Wood Planks/01", 0), "Wood_Planks_01");
        assert_eq!(file_stem("..", 3), "material3");
        assert_eq!(file_stem("", 7), "material7");
        assert_eq!(file_stem(&"x".repeat(200), 0).len(), 64);
    }
}
