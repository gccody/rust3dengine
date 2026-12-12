//! The custom-shader section of the material editor: choosing a built-in preset or a
//! project `.wgsl` file, the shader's description and error (with its line, the same text
//! the runtime reports when the material renders magenta), sliders and colour pickers for
//! the parameters it declares, texture pickers for its `// @texture`s, and "Make editable
//! copy" for presets.
//!
//! A shader is compiled (validated) only when its file changes: the result is cached in
//! egui's memory per reference and file time, so an open inspector costs a file-time
//! lookup per frame. Copying a preset writes a file, which the section cannot do while it
//! borrows the material, so it returns the request to its caller.

use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use egui::{RichText, Ui};
use ember_runtime::core::Material;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec4;
use ember_runtime::core::material_graph::is_graph_path;
use ember_runtime::core::material_shader::{
    self, BUILTIN_PREFIX, SHADER_EXTENSION, ShaderRef, parse_shader_ref,
};
use ember_runtime::material_shaders::compile_reference;
use ember_runtime::renderer::CustomShaderInfo;
use ember_runtime::renderer::custom_shader::{PRESETS, ParamKind, ShaderParam, TextureKind};

use super::icons;
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row, row_with_tip};

/// Label of the "no custom shader" choice.
const NONE_LABEL: &str = "None (standard PBR)";

/// The status of one shader reference: its declarations or its error.
type Status = Result<CustomShaderInfo, String>;

/// Compiled shaders by reference with the file time they were compiled at.
#[derive(Clone, Default)]
struct StatusCache(HashMap<String, (Option<SystemTime>, Status)>);

/// Most references the cache keeps (it starts over beyond that).
const MAX_CACHED: usize = 64;

/// The compiled state of `reference`, recompiled when its file changed.
pub fn shader_status(u: &Ui, assets: &dyn AssetSource, reference: &str) -> Status {
    let modified = match parse_shader_ref(reference) {
        Ok(ShaderRef::Asset(path)) => assets.modified(&path),
        _ => None,
    };
    let id = egui::Id::unique("shader_status_cache");
    let cached = u.ctx().memory_mut(|m| {
        m.data
            .get_temp_mut_or_default::<StatusCache>(id)
            .0
            .get(reference)
            .filter(|(time, _)| *time == modified)
            .map(|(_, status)| status.clone())
    });
    if let Some(status) = cached {
        return status;
    }
    let status = compile_reference(assets, reference).map(|c| c.info().clone());
    u.ctx().memory_mut(|m| {
        let cache = &mut m.data.get_temp_mut_or_default::<StatusCache>(id).0;
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert(reference.to_string(), (modified, status.clone()));
    });
    status
}

/// What the shader picker offers: `(reference, label)`, presets first, then the project's
/// material graphs (node materials), then its `.wgsl` files.
pub fn shader_choices(files: &[String]) -> Vec<(String, String)> {
    let presets = PRESETS
        .iter()
        .map(|p| (format!("{BUILTIN_PREFIX}{}", p.id), p.name.to_string()));
    let graphs = files
        .iter()
        .filter(|f| is_graph_path(f))
        .map(|f| (f.clone(), format!("{f}  (graph)")));
    let project = files
        .iter()
        .filter(|f| f.to_ascii_lowercase().ends_with(SHADER_EXTENSION))
        .map(|f| (f.clone(), f.clone()));
    presets.chain(graphs).chain(project).collect()
}

/// The default textures of material graph `path` (what a material picking it gets for its
/// texture parameters it has not assigned).
fn graph_default_textures(assets: &dyn AssetSource, path: &str) -> BTreeMap<String, String> {
    use ember_runtime::core::material_graph::{MAX_GRAPH_BYTES, parse_graph};
    if assets
        .size(path)
        .is_some_and(|n| n > MAX_GRAPH_BYTES as u64)
    {
        return BTreeMap::new();
    }
    assets
        .read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|t| parse_graph(&t).ok())
        .map(|g| g.default_textures())
        .unwrap_or_default()
}

/// The display label of a reference.
pub fn shader_label(reference: Option<&str>) -> String {
    match reference {
        None | Some("") => NONE_LABEL.to_string(),
        Some(r) => match parse_shader_ref(r) {
            Ok(ShaderRef::Builtin(id)) => PRESETS
                .iter()
                .find(|p| p.id == id)
                .map_or_else(|| r.to_string(), |p| p.name.to_string()),
            _ => r.to_string(),
        },
    }
}

/// The value a parameter shows: the material's, else the declared default.
pub fn param_value(params: &BTreeMap<String, Vec4>, p: &ShaderParam) -> Vec4 {
    params
        .get(&p.name)
        .copied()
        .unwrap_or_else(|| Vec4::from_array(p.default))
}

/// Edits one parameter's value with the widget its kind calls for.
fn param_row(u: &mut Ui, p: &ShaderParam, v: &mut Vec4) -> bool {
    let label = if p.label.is_empty() {
        reflect::pretty(&p.name)
    } else {
        p.label.clone()
    };
    match p.kind {
        ParamKind::Float => match p.range {
            Some((lo, hi)) if lo < hi => widgets::slider_row(u, &label, &mut v.x, lo..=hi),
            _ => widgets::f32_row(
                u,
                &label,
                &mut v.x,
                0.01,
                -material_shader::PARAM_LIMIT..=material_shader::PARAM_LIMIT,
            ),
        },
        ParamKind::Color => {
            let mut c = v.truncate();
            let changed = widgets::color3_row(u, &label, &mut c);
            *v = c.extend(v.w);
            changed
        }
        ParamKind::Color4 => widgets::color4_row(u, &label, v),
        ParamKind::Vec2 | ParamKind::Vec3 | ParamKind::Vec4 => {
            let n = p.kind.components();
            row(u, &label, |u| {
                let mut changed = false;
                let mut values = v.to_array();
                let range = p.range.filter(|(lo, hi)| lo < hi).map_or(
                    -material_shader::PARAM_LIMIT..=material_shader::PARAM_LIMIT,
                    |(lo, hi)| lo..=hi,
                );
                for x in values.iter_mut().take(n) {
                    changed |= widgets::drag_f32(u, x, 0.01, range.clone()).changed();
                }
                *v = Vec4::from_array(values);
                changed
            })
        }
    }
}

/// The shader section of a material. Returns true when `m` changed; a preset the user
/// wants an editable copy of is put in `copy` (see [`apply_copy`]).
pub fn shader_section(
    u: &mut Ui,
    assets: &dyn AssetSource,
    salt: u64,
    m: &mut Material,
    ctx: &mut FieldCtx<'_>,
    copy: &mut Option<String>,
) -> bool {
    let files = ctx.files;
    let mut changed = false;
    egui::CollapsingHeader::new(
        RichText::new(format!("{}  Custom shader", icons::SPARKLE)).color(PALETTE.text_dim),
    )
    .id_salt(("custom_shader", salt))
    .default_open(m.shader.is_some())
    .show(u, |u| {
        let current = m.shader.clone().filter(|s| !s.is_empty());
        row_with_tip(
            u,
            "Shader",
            Some("Code that changes how the surface looks: a built-in look, a material graph (node material, docs/materials.md) or a .wgsl file of the project (docs/custom-shaders.md)."),
            |u| {
                egui::ComboBox::from_id_salt(("shader_pick", salt))
                    .selected_text(shader_label(current.as_deref()))
                    .truncate()
                    .width(u.available_width())
                    .show_ui(u, |u| {
                        if u.selectable_label(current.is_none(), NONE_LABEL).clicked() {
                            m.shader = None;
                            changed = true;
                        }
                        for (reference, label) in shader_choices(files) {
                            let on = current.as_deref() == Some(reference.as_str());
                            if u.selectable_label(on, label).clicked() && !on {
                                if is_graph_path(&reference) {
                                    for (k, v) in graph_default_textures(assets, &reference) {
                                        m.shader_textures.entry(k).or_insert(v);
                                    }
                                }
                                m.shader = Some(reference);
                                changed = true;
                            }
                        }
                    });
            },
        );
        let Some(reference) = m.shader.clone().filter(|s| !s.is_empty()) else {
            widgets::hint(
                u,
                "Pick a look such as Toon ramp, Wind sway or Dissolve, a material graph, or a .wgsl file of your own.",
            );
            return;
        };
        match shader_status(u, assets, &reference) {
            Err(error) => {
                u.label(
                    RichText::new(format!("{}  {error}", icons::WARNING_CIRCLE))
                        .color(PALETTE.error),
                );
                widgets::hint(
                    u,
                    "Materials using this shader render magenta until it is fixed; saving the file reloads it.",
                );
            }
            Ok(info) => {
                if !info.description.is_empty() {
                    widgets::hint(u, &info.description);
                }
                for p in &info.params {
                    let mut v = param_value(&m.shader_params, p);
                    let set = m.shader_params.contains_key(&p.name);
                    u.horizontal(|u| {
                        let edited = u
                            .scope(|u| {
                                u.set_width((u.available_width() - 26.0).max(60.0));
                                param_row(u, p, &mut v)
                            })
                            .inner;
                        if edited
                            && material_shader::set_param(&mut m.shader_params, &p.name, v)
                                .is_ok()
                        {
                            changed = true;
                        }
                        if set
                            && widgets::icon_button(
                                u,
                                icons::ARROW_U_UP_LEFT,
                                "Back to the shader's default",
                            )
                            .clicked()
                        {
                            m.shader_params.remove(&p.name);
                            changed = true;
                        }
                    });
                }
                for t in &info.textures {
                    let mut slot = m.shader_textures.get(&t.name).cloned();
                    let tip = texture_tip(t.kind, &t.constant());
                    let edited = row_with_tip(u, &t.label, Some(&tip), |u| {
                        reflect::asset_field(
                            u,
                            ("shader_texture", salt, &t.name),
                            &mut slot,
                            &[".png", ".jpg", ".jpeg"],
                            ctx,
                        )
                    });
                    if edited
                        && material_shader::set_texture(
                            &mut m.shader_textures,
                            &t.name,
                            slot.as_deref(),
                        )
                        .is_ok()
                    {
                        changed = true;
                    }
                }
                // Values and textures the shader no longer declares.
                let stale = stale_entries(&info, m);
                if !stale.is_empty() {
                    u.horizontal(|u| {
                        widgets::hint(
                            u,
                            &format!("Unused values: {}", stale.join(", ")),
                        );
                        if u.small_button("Remove").clicked() {
                            for k in &stale {
                                m.shader_params.remove(k);
                                m.shader_textures.remove(k);
                            }
                            changed = true;
                        }
                    });
                }
            }
        }
        if let Ok(ShaderRef::Builtin(id)) = parse_shader_ref(&reference) {
            if u
                .button(format!("{}  Make editable copy", icons::COPY))
                .on_hover_text(
                    "Copies this look into shaders/ in the project and uses the copy, so you can change its code.",
                )
                .clicked()
            {
                *copy = Some(id);
            }
        } else if is_graph_path(&reference) {
            if u
                .button(format!("{}  Edit graph", icons::CIRCLE_HALF))
                .on_hover_text("Open the node editor; every change shows here and in the scene")
                .clicked()
            {
                super::material_graph_ui::request_open(u.ctx(), &reference);
            }
        } else {
            widgets::hint(
                u,
                &format!("Edit {reference} in any text editor; saving reloads it everywhere."),
            );
        }
    });
    changed
}

/// The hover text of a shader texture row.
fn texture_tip(kind: TextureKind, constant: &str) -> String {
    let (what, unassigned) = match kind {
        TextureKind::Color => ("Colour texture (sRGB)", "white"),
        TextureKind::Linear => ("Data texture (linear)", "white"),
        TextureKind::Normal => ("Normal map (linear)", "a flat normal"),
    };
    format!(
        "{what} the shader reads with sample_texture({constant}, uv). Without one it reads {unassigned}."
    )
}

/// Names of parameter values and textures the material stores that `info` does not
/// declare (left over from an earlier version of the shader or another shader).
fn stale_entries(info: &CustomShaderInfo, m: &Material) -> Vec<String> {
    let params = m.shader_params.keys().filter(|k| info.param(k).is_none());
    let textures = m
        .shader_textures
        .keys()
        .filter(|k| info.texture(k).is_none());
    params.chain(textures).cloned().collect()
}

/// Writes the editable copy of preset `preset` and returns its path, for the caller to
/// put into the material.
///
/// # Errors
///
/// The message to show when the file cannot be written.
pub fn apply_copy(core: &mut crate::core::EditorCore, preset: &str) -> Result<String, String> {
    let path = core.unused_shader_path(preset);
    core.create_shader(&path, Some(preset), false)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::EditorCore;

    fn frames(mut f: impl FnMut(&mut Ui)) {
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| f(ui));
            out.textures_delta.clear();
        }
    }

    #[test]
    fn choices_labels_and_values() {
        let files = vec![
            "shaders/water.wgsl".to_string(),
            "textures/a.png".to_string(),
        ];
        let choices = shader_choices(&files);
        assert_eq!(choices.len(), PRESETS.len() + 1);
        assert_eq!(choices[0].0, "builtin:ramp");
        assert_eq!(choices.last().unwrap().0, "shaders/water.wgsl");
        assert_eq!(shader_label(None), NONE_LABEL);
        assert_eq!(shader_label(Some("builtin:wind")), "Wind sway");
        assert_eq!(
            shader_label(Some("shaders/water.wgsl")),
            "shaders/water.wgsl"
        );

        let info = compile_reference(
            &ember_runtime::core::assets::FsAssetSource::new("."),
            "builtin:dissolve",
        )
        .unwrap()
        .info()
        .clone();
        let amount = info.param("amount").unwrap();
        let mut params = BTreeMap::new();
        assert_eq!(param_value(&params, amount).x, amount.default[0]);
        params.insert("amount".into(), Vec4::splat(0.3));
        assert_eq!(param_value(&params, amount).x, 0.3);
    }

    #[test]
    fn section_renders_presets_errors_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_asset_text(
            "shaders/bad.wgsl",
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s.nope;\n}\n",
        )
        .unwrap();
        core.write_asset_text(
            "shaders/textured.wgsl",
            "// @texture detail: color Detail\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.base_color = sample_texture(TEXTURE_DETAIL, input.uv).rgb;\n    return o;\n}\n",
        )
        .unwrap();
        let files = vec![
            "shaders/bad.wgsl".to_string(),
            "shaders/textured.wgsl".to_string(),
        ];
        let (mut dragging, mut no_entities) = (None, None);
        for reference in [
            None,
            Some("builtin:dissolve"),
            Some("shaders/bad.wgsl"),
            Some("shaders/textured.wgsl"),
        ] {
            let mut m = Material {
                shader: reference.map(str::to_string),
                ..Material::default()
            };
            let before = m.clone();
            let mut copy = None;
            frames(|u| {
                let mut ctx = FieldCtx {
                    files: &files,
                    dragging_asset: &mut dragging,
                    dragging_entities: &mut no_entities,
                    entities: &[],
                };
                assert!(!shader_section(
                    u,
                    core.assets.as_ref(),
                    1,
                    &mut m,
                    &mut ctx,
                    &mut copy
                ));
            });
            assert_eq!(m, before, "showing the section changes nothing");
            assert!(copy.is_none());
        }
        let status = {
            let ctx = egui::Context::default();
            let mut status = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                status = Some(shader_status(ui, core.assets.as_ref(), "shaders/bad.wgsl"));
            });
            out.textures_delta.clear();
            status.unwrap()
        };
        assert!(status.unwrap_err().starts_with("shaders/bad.wgsl:2:"));
        let path = apply_copy(&mut core, "ramp").unwrap();
        assert_eq!(path, "shaders/ramp.wgsl");
        assert_eq!(
            apply_copy(&mut core, "ramp").unwrap(),
            "shaders/ramp_2.wgsl"
        );
        assert!(apply_copy(&mut core, "nope").is_err());
    }

    #[test]
    fn stale_entries_cover_parameters_and_textures() {
        let info = ember_runtime::renderer::custom_shader::parse_info(
            "// @param amount: float = 0.5\n// @texture detail: normal\n",
        )
        .unwrap();
        let mut m = Material::default();
        m.shader_params.insert("amount".into(), Vec4::ONE);
        m.shader_params.insert("old".into(), Vec4::ONE);
        m.shader_textures.insert("detail".into(), "a.png".into());
        m.shader_textures.insert("gone".into(), "b.png".into());
        assert_eq!(stale_entries(&info, &m), ["old", "gone"]);
        let tip = texture_tip(info.textures[0].kind, &info.textures[0].constant());
        assert!(
            tip.contains("TEXTURE_DETAIL") && tip.contains("flat normal"),
            "{tip}"
        );
    }
}
