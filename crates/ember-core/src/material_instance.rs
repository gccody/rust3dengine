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

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::components::Material;
use crate::lookdev::{MAX_MATERIAL_BYTES, MaterialAssetError, material_path, parse_material};

/// Most parents a material instance chain may have.
pub const MAX_MATERIAL_PARENTS: usize = 8;

/// Most parameters a material may expose.
pub const MAX_MATERIAL_PARAMETERS: usize = 64;

/// Fields whose entries are overridden one by one (`shader_params.tint`,
/// `layers.clearcoat`): an instance changing one custom-shader parameter keeps inheriting
/// the others.
pub const PER_ENTRY_FIELDS: [&str; 4] = ["shader_params", "shader_textures", "layers", "stylized"];

/// A parameter a parent material exposes to its instances: which field (or entry, such as
/// `shader_params.tint`) it is, the name instances show it under, and its group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaterialParameter {
    /// The overridable field (`roughness`) or entry (`shader_params.tint`).
    pub field: String,
    /// The name instances show (empty: the field's own name).
    pub name: String,
    /// The group it is listed under (empty: "Parameters").
    pub group: String,
}

impl MaterialParameter {
    /// A parameter for `field` named `name` in `group`.
    pub fn new(field: &str, name: &str, group: &str) -> Self {
        Self {
            field: field.to_string(),
            name: name.to_string(),
            group: group.to_string(),
        }
    }

    /// The name shown for it: its own, else the field's ("base_color" → "Base color").
    pub fn label(&self) -> String {
        if self.name.trim().is_empty() {
            field_label(&self.field)
        } else {
            self.name.clone()
        }
    }

    /// The group shown for it.
    pub fn group_label(&self) -> &str {
        if self.group.trim().is_empty() {
            "Parameters"
        } else {
            self.group.trim()
        }
    }
}

/// A field or entry name as editors show it: "base_color" → "Base color",
/// "shader_params.wave_speed" → "Wave speed".
#[must_use]
pub fn field_label(field: &str) -> String {
    let last = field.rsplit('.').next().unwrap_or(field);
    let mut out = last.replace('_', " ");
    if let Some(first) = out.get(..1) {
        let upper = first.to_uppercase();
        out.replace_range(..1, &upper);
    }
    out
}

/// Whether `field` is a valid override or parameter name: a field (`roughness`) or a
/// field's entry (`shader_params.tint`), short and plain.
#[must_use]
pub fn valid_field_name(field: &str) -> bool {
    let (top, entry) = match field.split_once('.') {
        Some((t, e)) => (t, Some(e)),
        None => (field, None),
    };
    !top.is_empty()
        && field.len() <= 96
        && top.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        && entry.is_none_or(|e| {
            !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// The parameters of a material without an exposed list: the standard PBR fields a
/// material instance usually changes, grouped as the material editor shows them.
#[must_use]
pub fn standard_parameters() -> Vec<MaterialParameter> {
    let p = MaterialParameter::new;
    vec![
        p("base_color", "Base color", "Surface"),
        p("metallic", "Metallic", "Surface"),
        p("roughness", "Roughness", "Surface"),
        p("emissive", "Emissive", "Emission"),
        p("emissive_strength", "Glow strength", "Emission"),
        p("base_color_texture", "Base color map", "Textures"),
        p(
            "metallic_roughness_texture",
            "Metal / rough map",
            "Textures",
        ),
        p("normal_texture", "Normal map", "Textures"),
        p("normal_scale", "Normal strength", "Textures"),
        p("occlusion_texture", "Occlusion map", "Textures"),
        p("occlusion_strength", "Occlusion strength", "Textures"),
        p("emissive_texture", "Emissive map", "Textures"),
        p("uv_transform", "Tiling and offset", "Textures"),
        p("alpha_mode", "Transparency", "Rendering"),
        p("double_sided", "Double sided", "Rendering"),
    ]
}

/// Whether `overrides` makes an instance set `field` itself: listed, or (for an entry such
/// as `shader_params.tint`) its whole field is.
#[must_use]
pub fn is_overridden(overrides: &BTreeSet<String>, field: &str) -> bool {
    overrides.contains(field)
        || field
            .split_once('.')
            .is_some_and(|(top, _)| overrides.contains(top))
}

/// Makes an instance inherit `field` again: removes it from `overrides`. When only its whole
/// field is overridden (`shader_params` for `shader_params.tint`), the field's other entries
/// (as `own` stores them) stay overridden one by one. Returns false when `field` was not
/// overridden.
pub fn remove_override(overrides: &mut BTreeSet<String>, own: &Material, field: &str) -> bool {
    if overrides.remove(field) {
        return true;
    }
    let Some((top, entry)) = field.split_once('.') else {
        return false;
    };
    if !overrides.remove(top) {
        return false;
    }
    let entries = match top {
        "layers" => serde_json::to_value(own.layers).ok(),
        "stylized" => serde_json::to_value(own.stylized).ok(),
        _ => serde_json::to_value(own)
            .ok()
            .and_then(|v| v.get(top).cloned()),
    };
    if let Some(Value::Object(entries)) = entries {
        overrides.extend(
            entries
                .keys()
                .filter(|k| *k != entry)
                .map(|k| format!("{top}.{k}")),
        );
    }
    true
}

/// The fields of [`Material`] an instance can override: every top-level field except the
/// instance's own `parent`, `overrides` and `parameters` (inherited from the parents).
#[must_use]
pub fn overridable_fields() -> Vec<String> {
    match serde_json::to_value(full_material()) {
        Ok(Value::Object(map)) => map
            .keys()
            .filter(|k| !matches!(k.as_str(), "parent" | "overrides" | "parameters"))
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
        parameters: vec![MaterialParameter::new("roughness", "", "")],
        ..Material::default()
    }
}

/// The JSON of a top-level field as a material without it writes it (fields left out when
/// they are the default read as these values).
fn default_field(top: &str) -> Option<Value> {
    use crate::render_features::MaterialLayers;
    match top {
        "layers" => serde_json::to_value(MaterialLayers::default()).ok(),
        "shader_textures" | "shader_params" => Some(Value::Object(serde_json::Map::new())),
        _ => match serde_json::to_value(Material::default()) {
            Ok(Value::Object(mut m)) => m.remove(top),
            _ => None,
        },
    }
}

/// `child`'s overridden fields over `parent` (an already resolved material): the parent's
/// values everywhere else. The result keeps the child's `parent` and `overrides` (and the
/// parent's exposed `parameters`). An override of an entry (`shader_params.tint`) replaces
/// only that entry. Unknown override names are ignored.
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
    // Whole fields first, so an entry override on top of a whole one still applies.
    let (entries, whole): (Vec<&String>, Vec<&String>) =
        child.overrides.iter().partition(|f| f.contains('.'));
    for field in whole {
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
    for field in entries {
        let Some((top, key)) = field.split_once('.') else {
            continue;
        };
        if !PER_ENTRY_FIELDS.contains(&top) {
            continue;
        }
        let child_value = own
            .get(top)
            .cloned()
            .or_else(|| default_field(top))
            .and_then(|v| v.get(key).cloned());
        let Value::Object(target) = base
            .entry(top.to_string())
            .or_insert_with(|| default_field(top).unwrap_or(Value::Null))
        else {
            continue;
        };
        match child_value {
            Some(v) => {
                target.insert(key.to_string(), v);
            }
            None => {
                target.remove(key);
            }
        }
    }
    serde_json::from_value(Value::Object(base)).unwrap_or(out)
}

/// The overridable fields whose values differ between `before` and `after` (what an edit
/// changed), sorted by name. Fields of [`PER_ENTRY_FIELDS`] name the entries that changed
/// (`shader_params.tint`).
#[must_use]
pub fn changed_fields(before: &Material, after: &Material) -> Vec<String> {
    let (Ok(Value::Object(a)), Ok(Value::Object(b))) =
        (serde_json::to_value(before), serde_json::to_value(after))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for f in overridable_fields() {
        let (x, y) = (a.get(&f), b.get(&f));
        if x == y {
            continue;
        }
        if PER_ENTRY_FIELDS.contains(&f.as_str()) {
            let x = x.cloned().or_else(|| default_field(&f));
            let y = y.cloned().or_else(|| default_field(&f));
            if let (Some(Value::Object(x)), Some(Value::Object(y))) = (x, y) {
                let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
                for k in keys {
                    if x.get(k) != y.get(k) {
                        out.push(format!("{f}.{k}"));
                    }
                }
                continue;
            }
        }
        out.push(f);
    }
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
        assert_eq!(
            changed_fields(&a, &b),
            vec!["layers.sheen_color", "roughness"]
        );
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
    fn entries_are_overridden_one_by_one() {
        let master = Material {
            shader_params: [
                ("tint".to_string(), Vec4::ONE),
                ("speed".to_string(), Vec4::splat(2.0)),
            ]
            .into(),
            layers: crate::render_features::MaterialLayers {
                clearcoat: 1.0,
                ..Default::default()
            },
            ..Material::default()
        };
        // The child changed one shader parameter and the sheen; its stored copy of the
        // other parameter and the clearcoat are stale.
        let child = instance(
            "m.material.ron",
            &["shader_params.tint", "layers.sheen_roughness"],
            Material {
                shader_params: [
                    ("tint".to_string(), Vec4::ZERO),
                    ("speed".to_string(), Vec4::splat(9.0)),
                ]
                .into(),
                layers: crate::render_features::MaterialLayers {
                    sheen_roughness: 0.5,
                    ..Default::default()
                },
                ..Material::default()
            },
        );
        let out = apply_overrides(&master, &child);
        assert_eq!(out.shader_params["tint"], Vec4::ZERO, "overridden");
        assert_eq!(out.shader_params["speed"], Vec4::splat(2.0), "inherited");
        assert_eq!(out.layers.sheen_roughness, 0.5);
        assert_eq!(out.layers.clearcoat, 1.0, "inherited");
        // A parent without layers (left out of its file) still takes the entry.
        let plain = apply_overrides(&Material::default(), &child);
        assert_eq!(plain.layers.sheen_roughness, 0.5);
        // An entry the child removed is removed.
        let removed = instance(
            "m.material.ron",
            &["shader_params.speed"],
            Material::default(),
        );
        assert!(
            !apply_overrides(&master, &removed)
                .shader_params
                .contains_key("speed")
        );
        // Edits name the entry; a whole-field override covers its entries.
        assert_eq!(
            changed_fields(&master, &out),
            vec!["layers.sheen_roughness", "shader_params.tint"]
        );
        let whole: BTreeSet<String> = ["shader_params".to_string()].into();
        assert!(is_overridden(&whole, "shader_params.tint"));
        assert!(!is_overridden(&whole, "roughness"));
    }

    #[test]
    fn parameters_are_inherited_and_validated() {
        let master = Material {
            parameters: vec![
                MaterialParameter::new("base_color", "Paint", "Car"),
                MaterialParameter::new("shader_params.flake", "", ""),
            ],
            ..Material::default()
        };
        let child = instance("m.material.ron", &["base_color"], Material::default());
        let out = apply_overrides(&master, &child);
        assert_eq!(out.parameters, master.parameters, "from the parent");
        assert_eq!(out.parameters[0].label(), "Paint");
        assert_eq!(out.parameters[1].label(), "Flake");
        assert_eq!(out.parameters[1].group_label(), "Parameters");
        assert!(!overridable_fields().contains(&"parameters".to_string()));
        assert!(valid_field_name("shader_params.Tint_2"));
        for bad in ["", "Base", "a.b.c", "shader_params.", "a b", ".x"] {
            assert!(!valid_field_name(bad), "{bad}");
        }
        // Files: bad and duplicate parameters are dropped, long names cut.
        let text = format!(
            "(parameters: [(field: \"roughness\"), (field: \"roughness\"), (field: \"../x\"), (field: \"metallic\", name: \"{}\")], overrides: [\"shader_params.tint\", \"no way\"])",
            "n".repeat(100)
        );
        let m = parse_material(&text).unwrap();
        assert_eq!(m.parameters.len(), 2);
        assert_eq!(m.parameters[1].name.len(), 64);
        assert_eq!(m.overrides.len(), 1);
        assert!(
            standard_parameters()
                .iter()
                .all(|p| overridable_fields().contains(&p.field))
        );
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
