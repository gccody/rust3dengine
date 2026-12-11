//! Material instances: a `.material.ron` asset whose `parent` names another material asset
//! and whose `overrides` list the fields it sets itself. Every other field comes from the
//! parent, so retuning a master material (a wet rock, the team's car paint) updates every
//! variant made from it, while each variant keeps its own colour or roughness.
//!
//! An instance file is still a complete material: the editor writes the parent's current
//! values into the fields it does not override. Code that ignores parents (or a parent that
//! cannot be read) therefore still sees a sensible material, the one it was last saved as.
//!
//! Resolution walks the chain of parents (at most [`MAX_MATERIAL_PARENTS`] deep, refusing
//! cycles) and applies each instance's overrides over its resolved parent, field by field
//! (whole top-level fields: an overridden `uv_transform` replaces the parent's tiling,
//! offset and rotation together). [`load_material`] does this for every reader of material
//! assets (renderer, previews, editor), reporting the files it read so caches can reload an
//! instance when any of its parents changes.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::components::Material;
use crate::lookdev::{MAX_MATERIAL_BYTES, MaterialAssetError, material_path, parse_material};

/// Most parents a material instance chain may have.
pub const MAX_MATERIAL_PARENTS: usize = 8;

/// The fields of [`Material`] an instance can override: every top-level field except the
/// instance's own `parent` and `overrides`.
#[must_use]
pub fn overridable_fields() -> Vec<String> {
    match serde_json::to_value(full_material()) {
        Ok(Value::Object(map)) => map
            .keys()
            .filter(|k| *k != "parent" && *k != "overrides")
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// A material whose optional fields, maps and sets are all set, so serializing it names
/// every field (some are only written when set): the shape JSON patches are checked
/// against.
#[must_use]
pub fn full_material() -> Material {
    use crate::lookdev::{TextureSamplers, TextureSampling};
    use crate::render_features::MaterialLayers;
    let full = TextureSampling::default();
    Material {
        texture_samplers: TextureSamplers {
            base_color: Some(full),
            metallic_roughness: Some(full),
            normal: Some(full),
            occlusion: Some(full),
            emissive: Some(full),
        },
        shader_textures: [(String::from("name"), String::from("path"))].into(),
        layers: MaterialLayers {
            clearcoat: 1.0,
            ..MaterialLayers::default()
        },
        parent: Some(String::from("parent.material.ron")),
        overrides: [String::from("roughness")].into(),
        ..Material::default()
    }
}

/// `child`'s overridden fields over `parent` (an already resolved material): the parent's
/// values everywhere else. The result keeps the child's `parent` and `overrides`. Unknown
/// override names are ignored.
#[must_use]
pub fn apply_overrides(parent: &Material, child: &Material) -> Material {
    let mut out = parent.clone();
    out.parent.clone_from(&child.parent);
    out.overrides.clone_from(&child.overrides);
    if child.overrides.is_empty() {
        return out;
    }
    let (Ok(Value::Object(mut base)), Ok(Value::Object(own))) =
        (serde_json::to_value(&out), serde_json::to_value(child))
    else {
        return out;
    };
    let known = overridable_fields();
    for field in &child.overrides {
        if !known.contains(field) {
            continue;
        }
        match own.get(field) {
            Some(v) => {
                base.insert(field.clone(), v.clone());
            }
            // Fields left out when empty: the child's value is the empty default.
            None => {
                base.remove(field);
            }
        }
    }
    serde_json::from_value(Value::Object(base)).unwrap_or(out)
}

/// The overridable fields whose values differ between `before` and `after` (what an edit
/// changed), sorted by name.
#[must_use]
pub fn changed_fields(before: &Material, after: &Material) -> Vec<String> {
    let (Ok(Value::Object(a)), Ok(Value::Object(b))) =
        (serde_json::to_value(before), serde_json::to_value(after))
    else {
        return Vec::new();
    };
    let mut out: Vec<String> = overridable_fields()
        .into_iter()
        .filter(|f| a.get(f) != b.get(f))
        .collect();
    out.sort();
    out
}

/// A material asset read with its parents applied.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedMaterial {
    /// The material with its parents' values in every field it does not override (its own
    /// stored values when the parents could not be applied, see `warning`).
    pub material: Material,
    /// The material as its file stores it (for an instance: the raw `parent`, `overrides`
    /// and stored values).
    pub own: Material,
    /// Every material file read, the asset's own first (normalized paths): a change to any
    /// of them changes the result.
    pub files: Vec<String>,
    /// Why the parents were not applied (missing or invalid parent, cycle, too deep).
    pub warning: Option<String>,
}

/// Reads one material file (bounded, UTF-8, parsed and validated) without its parents.
pub fn read_material_file(
    path: &str,
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<Material, MaterialAssetError> {
    let path = material_path(path)?;
    let bytes = read(&path).map_err(MaterialAssetError::Read)?;
    if bytes.len() > MAX_MATERIAL_BYTES {
        return Err(MaterialAssetError::TooLarge(bytes.len()));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| MaterialAssetError::Parse("not UTF-8 text".into()))?;
    parse_material(&text)
}

/// Reads the material asset at `path` with `read` and applies its parents. Fails only when
/// the asset itself cannot be read; problems with its parents leave its own stored values
/// and a warning.
pub fn load_material(
    path: &str,
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<LoadedMaterial, MaterialAssetError> {
    let own_path = material_path(path)?;
    let own = read_material_file(&own_path, read)?;
    let mut files = vec![own_path.clone()];
    let mut chain = vec![own.clone()];
    let mut warning = None;
    let mut seen: BTreeSet<String> = [own_path].into();
    while let Some(parent) = chain.last().and_then(|m| m.parent.clone()) {
        if chain.len() > MAX_MATERIAL_PARENTS {
            warning = Some(format!(
                "more than {MAX_MATERIAL_PARENTS} parent materials; its own values are used"
            ));
            break;
        }
        let parent = match material_path(&parent) {
            Ok(p) => p,
            Err(e) => {
                warning = Some(e.to_string());
                break;
            }
        };
        if !seen.insert(parent.clone()) {
            warning = Some(format!(
                "parent material `{parent}` is its own ancestor; its own values are used"
            ));
            break;
        }
        files.push(parent.clone());
        match read_material_file(&parent, read) {
            Ok(m) => chain.push(m),
            Err(e) => {
                warning = Some(format!(
                    "parent material `{parent}`: {e}; its own values are used"
                ));
                break;
            }
        }
    }
    let material = if warning.is_some() {
        own.clone()
    } else {
        let mut it = chain.iter().rev();
        let root = it.next().cloned().unwrap_or_else(|| own.clone());
        it.fold(root, |resolved, child| apply_overrides(&resolved, child))
    };
    Ok(LoadedMaterial {
        material,
        own,
        files,
        warning,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use glam::{Vec3, Vec4};

    use super::*;
    use crate::lookdev::material_to_ron;

    fn files(entries: &[(&str, Material)]) -> BTreeMap<String, Vec<u8>> {
        entries
            .iter()
            .map(|(p, m)| ((*p).to_string(), material_to_ron(m).unwrap().into_bytes()))
            .collect()
    }

    fn load(
        store: &BTreeMap<String, Vec<u8>>,
        path: &str,
    ) -> Result<LoadedMaterial, MaterialAssetError> {
        load_material(path, &mut |p| {
            store
                .get(p)
                .cloned()
                .ok_or_else(|| format!("{p} not found"))
        })
    }

    fn instance(parent: &str, overrides: &[&str], m: Material) -> Material {
        Material {
            parent: Some(parent.into()),
            overrides: overrides.iter().map(|s| (*s).to_string()).collect(),
            ..m
        }
    }

    #[test]
    fn instances_inherit_what_they_do_not_override() {
        let master = Material {
            base_color: Vec4::new(0.8, 0.1, 0.1, 1.0),
            roughness: 0.7,
            normal_texture: Some("t/n.png".into()),
            ..Material::default()
        };
        // Stored values that are stale (the master changed since) are not used.
        let variant = instance(
            "m/master.material.ron",
            &["roughness"],
            Material {
                base_color: Vec4::ONE,
                roughness: 0.2,
                ..Material::default()
            },
        );
        let nested = instance(
            "m/variant.material.ron",
            &["base_color"],
            Material {
                base_color: Vec4::new(0.0, 0.0, 1.0, 1.0),
                roughness: 0.9,
                ..Material::default()
            },
        );
        let store = files(&[
            ("m/master.material.ron", master.clone()),
            ("m/variant.material.ron", variant.clone()),
            ("m/nested.material.ron", nested),
        ]);
        let v = load(&store, "m/variant.material.ron").unwrap();
        assert_eq!(v.warning, None);
        assert_eq!(v.material.roughness, 0.2, "overridden");
        assert_eq!(v.material.base_color, master.base_color, "inherited");
        assert_eq!(v.material.normal_texture.as_deref(), Some("t/n.png"));
        assert_eq!(v.own, variant);
        assert_eq!(
            v.files,
            vec!["m/variant.material.ron", "m/master.material.ron"]
        );
        let n = load(&store, "m/nested.material.ron").unwrap();
        assert_eq!(n.material.base_color, Vec4::new(0.0, 0.0, 1.0, 1.0));
        assert_eq!(n.material.roughness, 0.2, "from the variant");
        assert_eq!(n.files.len(), 3);
        // A plain material is itself.
        let m = load(&store, "m/master.material.ron").unwrap();
        assert_eq!(m.material, master);
    }

    #[test]
    fn edits_name_the_fields_they_change() {
        let a = Material::default();
        let b = Material {
            roughness: 0.1,
            layers: crate::render_features::MaterialLayers {
                sheen_color: Vec3::ONE,
                ..Default::default()
            },
            overrides: ["metallic".to_string()].into(),
            ..Material::default()
        };
        assert_eq!(changed_fields(&a, &b), vec!["layers", "roughness"]);
        assert!(changed_fields(&b, &b).is_empty());
    }

    #[test]
    fn overriding_an_empty_field_clears_it() {
        let master = Material {
            shader_textures: [("mask".to_string(), "t/m.png".to_string())].into(),
            layers: crate::render_features::MaterialLayers {
                clearcoat: 1.0,
                ..Default::default()
            },
            ..Material::default()
        };
        let child = instance(
            "master.material.ron",
            &["shader_textures", "layers", "not_a_field"],
            Material::default(),
        );
        let out = apply_overrides(&master, &child);
        assert!(out.shader_textures.is_empty());
        assert!(out.layers.is_default());
        assert_eq!(out.parent.as_deref(), Some("master.material.ron"));
        assert!(overridable_fields().contains(&"layers".to_string()));
        assert!(!overridable_fields().contains(&"parent".to_string()));
    }

    #[test]
    fn broken_chains_fall_back_to_the_stored_values() {
        let own = Material {
            roughness: 0.3,
            ..Material::default()
        };
        let a = instance("c/b.material.ron", &[], own.clone());
        let b = instance("c/a.material.ron", &[], Material::default());
        let orphan = instance("c/missing.material.ron", &["metallic"], own.clone());
        let escape = instance("../outside.material.ron", &[], own.clone());
        let store = files(&[
            ("c/a.material.ron", a.clone()),
            ("c/b.material.ron", b),
            ("c/orphan.material.ron", orphan.clone()),
            ("c/escape.material.ron", escape),
        ]);
        let cycle = load(&store, "c/a.material.ron").unwrap();
        assert!(cycle.warning.unwrap().contains("own ancestor"));
        assert_eq!(cycle.material, a);
        let missing = load(&store, "c/orphan.material.ron").unwrap();
        assert!(missing.warning.unwrap().contains("c/missing.material.ron"));
        assert_eq!(missing.material, orphan);
        assert_eq!(missing.files.len(), 2, "the missing parent is watched too");
        // A parent outside the project makes the file itself invalid.
        assert!(matches!(
            load(&store, "c/escape.material.ron"),
            Err(MaterialAssetError::BadParent(_))
        ));
        assert!(load(&store, "c/none.material.ron").is_err());
        assert!(load(&store, "not-a-material.ron").is_err());

        // A long chain stops at the limit.
        let mut chain = Vec::new();
        for i in 0..=MAX_MATERIAL_PARENTS + 1 {
            let parent = format!("d/{}.material.ron", i + 1);
            chain.push((
                format!("d/{i}.material.ron"),
                instance(&parent, &[], own.clone()),
            ));
        }
        chain.push((
            format!("d/{}.material.ron", MAX_MATERIAL_PARENTS + 2),
            Material {
                emissive: Vec3::ONE,
                ..Material::default()
            },
        ));
        let store: BTreeMap<String, Vec<u8>> = chain
            .iter()
            .map(|(p, m)| (p.clone(), material_to_ron(m).unwrap().into_bytes()))
            .collect();
        let deep = load(&store, "d/0.material.ron").unwrap();
        assert!(deep.warning.unwrap().contains("parent materials"));
    }
}
