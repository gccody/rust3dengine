//! Custom material shaders in the editor: the built-in presets, checking a shader the way
//! the runtime will compile it (so the inspector and `shader.check` show the same error,
//! with its line, that would make a material render magenta), and creating `.wgsl` files
//! from a preset (the editable copy of a look) or from a starter template.

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::material_shader::{BUILTIN_PREFIX, ShaderRef, parse_shader_ref};
use ember_runtime::material_shaders::compile_reference;
use ember_runtime::renderer::custom_shader::{self, CustomShaderInfo, PRESETS, ParamKind};
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid};

/// The template of a new shader that does not start from a preset.
pub const SHADER_TEMPLATE: &str = "\
// @description A custom material shader. See docs/custom-shaders.md.
// @param tint: color = 1.0, 1.0, 1.0 Tint

// Called for every pixel: change the material's colour, roughness, normal, emission...
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    out.base_color = s.base_color * input.params.tint;
    return out;
}
";

/// A parameter as clients see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShaderParamInfo {
    /// Name scripts and materials use.
    pub name: String,
    /// `float`, `vec2`, `vec3`, `vec4`, `color` or `color4`.
    pub kind: &'static str,
    /// Default value (the first `components` numbers are used).
    pub default: Vec<f32>,
    /// Slider range, if declared.
    pub range: Option<[f32; 2]>,
    /// Display label.
    pub label: String,
}

/// A shader texture as clients see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShaderTextureInfo {
    /// Name materials and scripts use (`shader_textures`, `set_shader_texture`).
    pub name: String,
    /// `color`, `linear` or `normal`.
    pub kind: &'static str,
    /// Display label.
    pub label: String,
}

/// What a shader declares, as clients see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShaderSummary {
    /// The `@description` line.
    pub description: String,
    /// Declared parameters, in order.
    pub params: Vec<ShaderParamInfo>,
    /// Declared textures, in order.
    pub textures: Vec<ShaderTextureInfo>,
    /// Which functions it defines (`vertex`, `surface`, `light`).
    pub hooks: Vec<&'static str>,
    /// It cuts holes (materials render alpha-tested).
    pub alpha_clip: bool,
}

impl ShaderSummary {
    /// The client view of compiled declarations.
    pub fn of(info: &CustomShaderInfo) -> Self {
        let hooks = [
            (info.hooks.vertex, "vertex"),
            (info.hooks.surface, "surface"),
            (info.hooks.light, "light"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        Self {
            description: info.description.clone(),
            params: info
                .params
                .iter()
                .map(|p| ShaderParamInfo {
                    name: p.name.clone(),
                    kind: p.kind.keyword(),
                    default: p.default[..p.kind.components()].to_vec(),
                    range: p.range.map(|(a, b)| [a, b]),
                    label: p.label.clone(),
                })
                .collect(),
            textures: info
                .textures
                .iter()
                .map(|t| ShaderTextureInfo {
                    name: t.name.clone(),
                    kind: t.kind.keyword(),
                    label: t.label.clone(),
                })
                .collect(),
            hooks,
            alpha_clip: info.alpha_clip,
        }
    }
}

/// A built-in preset as clients see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PresetSummary {
    /// Id (`ramp`).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// What materials store to use it (`builtin:ramp`).
    pub reference: String,
    /// Its declarations.
    pub shader: ShaderSummary,
}

/// The result of checking a shader.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShaderCheck {
    /// The reference checked (normalized).
    pub reference: String,
    /// The declarations when it compiles.
    pub shader: Option<ShaderSummary>,
    /// The error when it does not (`"<file>:<line>: <message>"`).
    pub error: Option<String>,
    /// The line of the error in the user's file, when known.
    pub line: Option<u32>,
}

/// Whether a parameter kind is edited as a colour.
pub fn is_color(kind: ParamKind) -> bool {
    matches!(kind, ParamKind::Color | ParamKind::Color4)
}

impl EditorCore {
    /// The built-in shader presets.
    pub fn shader_presets(&self) -> Vec<PresetSummary> {
        PRESETS
            .iter()
            .filter_map(|p| {
                let compiled = custom_shader::compile(p.source).ok()?;
                Some(PresetSummary {
                    id: p.id,
                    name: p.name,
                    reference: format!("{BUILTIN_PREFIX}{}", p.id),
                    shader: ShaderSummary::of(compiled.info()),
                })
            })
            .collect()
    }

    /// Compiles the shader `reference` names (a preset or a project `.wgsl` file) exactly
    /// as the runtime will, without a GPU.
    ///
    /// # Errors
    ///
    /// Only for an invalid reference; a shader that does not compile is a successful
    /// check with an `error`.
    pub fn check_shader(&self, reference: &str) -> EditorResult<ShaderCheck> {
        let parsed = parse_shader_ref(reference).map_err(|e| invalid(e.to_string()))?;
        let reference = parsed.to_reference();
        Ok(match compile_reference(self.assets.as_ref(), &reference) {
            Ok(compiled) => ShaderCheck {
                reference,
                shader: Some(ShaderSummary::of(compiled.info())),
                error: None,
                line: None,
            },
            Err(error) => ShaderCheck {
                line: error_line(&reference, &error),
                reference,
                shader: None,
                error: Some(error),
            },
        })
    }

    /// Writes a new `.wgsl` shader: a copy of preset `preset`, or the starter template.
    /// Fails if the file exists unless `overwrite`. Returns the normalized path.
    ///
    /// # Errors
    ///
    /// Invalid paths (outside the project, not `.wgsl`), unknown presets, existing files.
    pub fn create_shader(
        &mut self,
        path: &str,
        preset: Option<&str>,
        overwrite: bool,
    ) -> EditorResult<String> {
        let path = match parse_shader_ref(path).map_err(|e| invalid(e.to_string()))? {
            ShaderRef::Asset(path) => path,
            ShaderRef::Builtin(_) => {
                return Err(invalid(
                    "a new shader needs a project path ending in .wgsl, not a builtin: name",
                ));
            }
        };
        let source = match preset {
            Some(id) => {
                custom_shader::preset(id)
                    .ok_or_else(|| {
                        let known: Vec<&str> = PRESETS.iter().map(|p| p.id).collect();
                        invalid(format!(
                            "unknown shader preset `{id}` (known: {})",
                            known.join(", ")
                        ))
                    })?
                    .source
            }
            None => SHADER_TEMPLATE,
        };
        if self.assets.exists(&path) && !overwrite {
            return Err(invalid(format!(
                "shader `{path}` already exists (pass overwrite to replace it)"
            )));
        }
        self.write_asset_text(&path, source)?;
        self.log.info("editor", format!("created shader {path}"));
        Ok(path)
    }

    /// A free `shaders/<stem>.wgsl` path (`shaders/<stem>_2.wgsl`, ... when taken).
    pub fn unused_shader_path(&self, stem: &str) -> String {
        unused_path(self.assets.as_ref(), stem)
    }
}

fn unused_path(assets: &dyn AssetSource, stem: &str) -> String {
    let stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let stem = if stem.is_empty() {
        "shader".into()
    } else {
        stem
    };
    let first = format!("shaders/{stem}.wgsl");
    if !assets.exists(&first) {
        return first;
    }
    (2..10_000)
        .map(|i| format!("shaders/{stem}_{i}.wgsl"))
        .find(|p| !assets.exists(p))
        .unwrap_or(first)
}

/// The line number of a `"<reference>:<line>: ..."` message.
fn error_line(reference: &str, message: &str) -> Option<u32> {
    message
        .strip_prefix(reference)?
        .strip_prefix(':')?
        .split(':')
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    #[test]
    fn presets_check_and_copy() {
        let (_dir, mut core) = core();
        let presets = core.shader_presets();
        assert_eq!(presets.len(), PRESETS.len());
        let dissolve = presets.iter().find(|p| p.id == "dissolve").unwrap();
        assert!(dissolve.shader.alpha_clip);
        assert!(dissolve.shader.params.iter().any(|p| p.name == "amount"));

        let check = core.check_shader("builtin:wind").unwrap();
        assert!(check.error.is_none());
        assert_eq!(check.shader.unwrap().hooks, vec!["vertex"]);

        let path = core.unused_shader_path("wind");
        assert_eq!(path, "shaders/wind.wgsl");
        assert_eq!(
            core.create_shader(&path, Some("wind"), false).unwrap(),
            path
        );
        assert!(core.create_shader(&path, Some("wind"), false).is_err());
        assert_eq!(core.unused_shader_path("wind"), "shaders/wind_2.wgsl");
        assert!(core.check_shader(&path).unwrap().error.is_none());

        assert!(
            core.create_shader("shaders/x.wgsl", Some("nope"), false)
                .is_err()
        );
        assert!(core.create_shader("../x.wgsl", None, false).is_err());
        assert!(core.create_shader("builtin:ramp", None, false).is_err());
        assert!(core.check_shader("../x.wgsl").is_err());
    }

    #[test]
    fn broken_shaders_report_their_line() {
        let (_dir, mut core) = core();
        let path = core
            .create_shader("shaders/mine.wgsl", None, false)
            .unwrap();
        assert!(core.check_shader(&path).unwrap().error.is_none());
        core.write_asset_text(
            &path,
            "// @param speed: float = 1\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s.nope;\n}\n",
        )
        .unwrap();
        let check = core.check_shader(&path).unwrap();
        assert_eq!(check.line, Some(3), "{check:?}");
        assert!(check.error.unwrap().starts_with("shaders/mine.wgsl:3:"));
        let missing = core.check_shader("shaders/none.wgsl").unwrap();
        assert!(missing.error.is_some() && missing.line.is_none());
    }
}
