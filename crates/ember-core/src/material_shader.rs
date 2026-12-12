//! References from materials to custom material shaders, and their parameter values.
//!
//! A [`crate::Material`] may name a shader in [`crate::Material::shader`]: one of the
//! engine's built-in presets (`builtin:dissolve`), a `.wgsl` file of the project, or a
//! material graph (`.matgraph`, see [`crate::material_graph`]) that compiles to one. The
//! shader itself is compiled and validated by the renderer (it is untrusted code); this
//! module only validates what scenes, material assets, the editor and scripts store, so a
//! hostile scene cannot name a file outside the project or grow the parameter table without
//! bound.

use std::collections::BTreeMap;

use glam::Vec4;

use crate::assets::normalize_path;

/// Prefix of references to the engine's built-in shaders (`builtin:<id>`).
pub const BUILTIN_PREFIX: &str = "builtin:";
/// File extension of custom shader files.
pub const SHADER_EXTENSION: &str = ".wgsl";
/// Most parameter values a material stores (a shader has at most 16 numbers, so 16
/// parameters cover every shader).
pub const MAX_SHADER_PARAMS: usize = 16;
/// Longest parameter name stored.
pub const MAX_PARAM_NAME: usize = 32;
/// Most shader textures a material stores (a shader declares at most four `// @texture`s).
pub const MAX_SHADER_TEXTURES: usize = 4;
/// Parameter values are clamped to `±PARAM_LIMIT` (the renderer's limit).
pub const PARAM_LIMIT: f32 = 1.0e6;

/// What a material's `shader` field names.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ShaderRef {
    /// A built-in preset by id (`builtin:wind` → `"wind"`).
    Builtin(String),
    /// A normalized project path of a `.wgsl` file or a `.matgraph` material graph.
    Asset(String),
}

impl ShaderRef {
    /// The reference as materials store it.
    pub fn to_reference(&self) -> String {
        match self {
            Self::Builtin(id) => format!("{BUILTIN_PREFIX}{id}"),
            Self::Asset(path) => path.clone(),
        }
    }
}

/// Why a shader reference or parameter is rejected.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShaderRefError {
    /// Not `builtin:<id>` with a lowercase id, nor a project path ending in `.wgsl` or
    /// `.matgraph`.
    #[error(
        "`{0}` is not a shader reference (expected `builtin:<name>` or a project path ending in .wgsl or .matgraph)"
    )]
    BadReference(String),
    /// A parameter name that no shader can declare.
    #[error("`{0}` is not a shader parameter name (letters, digits and `_`, at most 32)")]
    BadParamName(String),
    /// The material already has [`MAX_SHADER_PARAMS`] parameters.
    #[error("a material stores at most {MAX_SHADER_PARAMS} shader parameters")]
    TooManyParams,
    /// A shader texture path outside the project or malformed.
    #[error("`{0}` is not a valid texture path")]
    BadTexturePath(String),
    /// The material already has [`MAX_SHADER_TEXTURES`] shader textures.
    #[error("a material stores at most {MAX_SHADER_TEXTURES} shader textures")]
    TooManyTextures,
}

/// Parses and validates a material's shader reference.
///
/// # Errors
///
/// [`ShaderRefError::BadReference`] for anything else than `builtin:<id>` (lowercase
/// letters, digits, `_`) or a valid project path ending in `.wgsl` or `.matgraph`.
pub fn parse_shader_ref(reference: &str) -> Result<ShaderRef, ShaderRefError> {
    let bad = || ShaderRefError::BadReference(reference.to_string());
    if let Some(id) = reference.strip_prefix(BUILTIN_PREFIX) {
        let valid = !id.is_empty()
            && id.len() <= MAX_PARAM_NAME
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        return if valid {
            Ok(ShaderRef::Builtin(id.to_string()))
        } else {
            Err(bad())
        };
    }
    let path = normalize_path(reference).map_err(|_| bad())?;
    let file = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    let ok = [
        SHADER_EXTENSION,
        crate::material_graph::MATERIAL_GRAPH_EXTENSION,
    ]
    .iter()
    .any(|ext| file.ends_with(ext) && file.len() > ext.len());
    if !ok {
        return Err(bad());
    }
    Ok(ShaderRef::Asset(path))
}

/// Whether `name` can be a shader parameter (an identifier of at most
/// [`MAX_PARAM_NAME`] bytes).
pub fn valid_param_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && name.len() <= MAX_PARAM_NAME
}

/// A parameter value as stored: non-finite components become 0, the rest is clamped to
/// `±PARAM_LIMIT`.
pub fn sanitize_value(v: Vec4) -> Vec4 {
    Vec4::from_array(v.to_array().map(|x| {
        if x.is_finite() {
            x.clamp(-PARAM_LIMIT, PARAM_LIMIT)
        } else {
            0.0
        }
    }))
}

/// Sets one parameter of a material's table, validating the name and the table size.
///
/// # Errors
///
/// [`ShaderRefError::BadParamName`] or [`ShaderRefError::TooManyParams`].
pub fn set_param(
    params: &mut BTreeMap<String, Vec4>,
    name: &str,
    value: Vec4,
) -> Result<(), ShaderRefError> {
    if !valid_param_name(name) {
        return Err(ShaderRefError::BadParamName(name.to_string()));
    }
    if !params.contains_key(name) && params.len() >= MAX_SHADER_PARAMS {
        return Err(ShaderRefError::TooManyParams);
    }
    params.insert(name.to_string(), sanitize_value(value));
    Ok(())
}

/// Cleans a parameter table read from a file: invalid names and entries beyond
/// [`MAX_SHADER_PARAMS`] are dropped, values sanitized.
pub fn sanitize_params(params: &mut BTreeMap<String, Vec4>) {
    params.retain(|name, _| valid_param_name(name));
    while params.len() > MAX_SHADER_PARAMS {
        params.pop_last();
    }
    for v in params.values_mut() {
        *v = sanitize_value(*v);
    }
}

/// Assigns (or, with `None` or an empty path, clears) one shader texture of a material's
/// table, validating the name, the path and the table size.
///
/// # Errors
///
/// [`ShaderRefError::BadParamName`], [`ShaderRefError::BadTexturePath`] or
/// [`ShaderRefError::TooManyTextures`].
pub fn set_texture(
    textures: &mut BTreeMap<String, String>,
    name: &str,
    path: Option<&str>,
) -> Result<(), ShaderRefError> {
    if !valid_param_name(name) {
        return Err(ShaderRefError::BadParamName(name.to_string()));
    }
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        textures.remove(name);
        return Ok(());
    };
    let path = normalize_path(path).map_err(|_| ShaderRefError::BadTexturePath(path.into()))?;
    if !textures.contains_key(name) && textures.len() >= MAX_SHADER_TEXTURES {
        return Err(ShaderRefError::TooManyTextures);
    }
    textures.insert(name.to_string(), path);
    Ok(())
}

/// Cleans a shader texture table read from a file: invalid names and paths and entries
/// beyond [`MAX_SHADER_TEXTURES`] are dropped, paths normalized.
pub fn sanitize_textures(textures: &mut BTreeMap<String, String>) {
    textures.retain(|name, path| match normalize_path(path) {
        Ok(normalized) if valid_param_name(name) => {
            *path = normalized;
            true
        }
        _ => false,
    });
    while textures.len() > MAX_SHADER_TEXTURES {
        textures.pop_last();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_parse_and_reject_escapes() {
        assert_eq!(
            parse_shader_ref("builtin:wind"),
            Ok(ShaderRef::Builtin("wind".into()))
        );
        assert_eq!(
            parse_shader_ref("shaders/./water.wgsl"),
            Ok(ShaderRef::Asset("shaders/water.wgsl".into()))
        );
        assert_eq!(
            parse_shader_ref("materials/lava.matgraph"),
            Ok(ShaderRef::Asset("materials/lava.matgraph".into()))
        );
        assert!(parse_shader_ref("materials/.matgraph").is_err());
        for bad in [
            "",
            "builtin:",
            "builtin:Wind",
            "builtin:../x",
            "../outside.wgsl",
            "/etc/passwd.wgsl",
            "shaders/water.txt",
            ".wgsl",
            "shaders/.wgsl",
        ] {
            assert!(parse_shader_ref(bad).is_err(), "{bad} must be rejected");
        }
        assert_eq!(
            ShaderRef::Builtin("ramp".into()).to_reference(),
            "builtin:ramp"
        );
    }

    #[test]
    fn params_are_validated_and_bounded() {
        let mut params = BTreeMap::new();
        set_param(&mut params, "amount", Vec4::new(f32::NAN, 2e9, -1.0, 0.5)).unwrap();
        assert_eq!(params["amount"], Vec4::new(0.0, PARAM_LIMIT, -1.0, 0.5));
        assert!(set_param(&mut params, "1bad", Vec4::ZERO).is_err());
        assert!(set_param(&mut params, "with space", Vec4::ZERO).is_err());
        assert!(set_param(&mut params, &"x".repeat(33), Vec4::ZERO).is_err());
        for i in 0..MAX_SHADER_PARAMS - 1 {
            set_param(&mut params, &format!("p{i}"), Vec4::ONE).unwrap();
        }
        assert_eq!(
            set_param(&mut params, "one_more", Vec4::ONE),
            Err(ShaderRefError::TooManyParams)
        );
        // Updating an existing entry still works when the table is full.
        set_param(&mut params, "amount", Vec4::ONE).unwrap();

        let mut loaded: BTreeMap<String, Vec4> = (0..40)
            .map(|i| (format!("p{i:02}"), Vec4::splat(f32::INFINITY)))
            .collect();
        loaded.insert("bad name".into(), Vec4::ONE);
        sanitize_params(&mut loaded);
        assert_eq!(loaded.len(), MAX_SHADER_PARAMS);
        assert!(loaded.values().all(|v| *v == Vec4::ZERO));
    }

    #[test]
    fn textures_are_validated_and_bounded() {
        let mut textures = BTreeMap::new();
        set_texture(&mut textures, "detail", Some("textures/./rock.png")).unwrap();
        assert_eq!(textures["detail"], "textures/rock.png");
        assert_eq!(
            set_texture(&mut textures, "detail", Some("../outside.png")),
            Err(ShaderRefError::BadTexturePath("../outside.png".into()))
        );
        assert!(set_texture(&mut textures, "bad name", Some("a.png")).is_err());
        for name in ["b", "c", "d"] {
            set_texture(&mut textures, name, Some("a.png")).unwrap();
        }
        assert_eq!(
            set_texture(&mut textures, "e", Some("a.png")),
            Err(ShaderRefError::TooManyTextures)
        );
        // Replacing and clearing work on a full table.
        set_texture(&mut textures, "b", Some("x.png")).unwrap();
        set_texture(&mut textures, "c", Some("")).unwrap();
        set_texture(&mut textures, "d", None).unwrap();
        assert_eq!(textures.len(), 2);

        let mut loaded: BTreeMap<String, String> = [
            ("ok", "t/a.png"),
            ("escape", "../../etc/passwd"),
            ("bad name", "t/b.png"),
            ("p1", "t/./c.png"),
            ("p2", "c.png"),
            ("p3", "d.png"),
            ("p4", "e.png"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        sanitize_textures(&mut loaded);
        assert_eq!(loaded.len(), MAX_SHADER_TEXTURES);
        assert!(!loaded.contains_key("escape") && !loaded.contains_key("bad name"));
        assert_eq!(loaded["p1"], "t/c.png");
    }
}
