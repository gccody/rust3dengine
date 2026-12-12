//! Material parameters as material instances show them: grouped, named rows, each with an
//! override checkbox and a reset arrow, like Unreal's material instance editor.
//!
//! A technical artist used to Unreal concluded that Ember had no material instances: the
//! instance's inspector looked like a full copy of the material, with nothing telling which
//! values were its own. So an instance lists the *parameters* of the material it comes
//! from (the ones that material exposes, with its names and groups, or the standard PBR
//! fields when it exposes none), each row saying whether this instance sets it (checkbox,
//! highlighted name, reset arrow) or inherits it. A parent material edits the list it
//! exposes in [`exposed_editor`]. The same rows edit shared material assets inline from an
//! entity's inspector (see `material_ui::mesh_section`).

use std::collections::BTreeSet;

use egui::{RichText, Ui};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::material_instance::{
    MaterialParameter, PER_ENTRY_FIELDS, field_label, is_overridden, overridable_fields,
    standard_parameters,
};
use ember_runtime::core::material_shader;
use ember_runtime::core::{AlphaMode, Material};
use ember_runtime::renderer::CustomShaderInfo;
use ember_runtime::renderer::custom_shader::ParamKind;
use serde_json::Value;

use super::color_field::{self, ColorSpace};
use super::icons;
use super::reflect::{self, FieldCtx};
use super::theme::{PALETTE, ROW_HEIGHT};
use super::widgets;

/// Image files a texture parameter accepts.
const IMAGE_EXTS: [&str; 3] = [".png", ".jpg", ".jpeg"];

/// The parameters an instance of `m` lists: the ones `m` (with its parents applied)
/// exposes, else the standard fields followed by its custom shader's parameters and
/// textures.
pub fn parameter_list(m: &Material, shader: Option<&CustomShaderInfo>) -> Vec<MaterialParameter> {
    if !m.parameters.is_empty() {
        return m.parameters.clone();
    }
    let mut list = standard_parameters();
    list.extend(shader_parameters(shader));
    list
}

/// The custom shader's parameters and textures as material parameters (group "Shader").
fn shader_parameters(shader: Option<&CustomShaderInfo>) -> Vec<MaterialParameter> {
    let Some(info) = shader else {
        return Vec::new();
    };
    let params = info
        .params
        .iter()
        .map(|p| MaterialParameter::new(&format!("shader_params.{}", p.name), &p.label, "Shader"));
    let textures = info.textures.iter().map(|t| {
        MaterialParameter::new(&format!("shader_textures.{}", t.name), &t.label, "Shader")
    });
    params.chain(textures).collect()
}

/// Every field a material can expose, with a readable label: the standard fields, the
/// remaining top-level fields, the clearcoat/sheen layers and stylized-shading entries,
/// and the custom shader's parameters.
pub fn exposable_fields(shader: Option<&CustomShaderInfo>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = standard_parameters()
        .into_iter()
        .map(|p| (p.field.clone(), p.label()))
        .collect();
    for f in overridable_fields() {
        if PER_ENTRY_FIELDS.contains(&f.as_str()) || out.iter().any(|(x, _)| *x == f) {
            continue;
        }
        out.push((f.clone(), field_label(&f)));
    }
    let entries = |top: &str, v: Value| -> Vec<(String, String)> {
        match v {
            Value::Object(map) => map
                .keys()
                .map(|k| (format!("{top}.{k}"), format!("{} ({top})", field_label(k))))
                .collect(),
            _ => Vec::new(),
        }
    };
    let m = Material::default();
    out.extend(entries(
        "layers",
        serde_json::to_value(m.layers).unwrap_or(Value::Null),
    ));
    out.extend(entries(
        "stylized",
        serde_json::to_value(m.stylized).unwrap_or(Value::Null),
    ));
    out.extend(
        shader_parameters(shader)
            .into_iter()
            .map(|p| (p.field.clone(), format!("{} (shader)", p.label()))),
    );
    out
}

/// A short explanation of a standard field (the row's hover text).
fn field_tip(field: &str) -> Option<&'static str> {
    Some(match field {
        "base_color" => "Albedo colour (multiplies the base colour map).",
        "metallic" => "0 = plastic, wood, stone… 1 = bare metal.",
        "roughness" => "0 = mirror-smooth, 1 = fully matte.",
        "emissive" => "Emission colour (multiplies the emissive map).",
        "emissive_strength" => "Emission multiplier; values above 1 glow and bloom.",
        "normal_scale" => "Strength of the normal map's bumps (0 = flat).",
        "occlusion_strength" => "How much the occlusion map darkens crevices.",
        "uv_transform" => "Texture tiling (×) and offset (+).",
        "alpha_mode" => "Opaque, cutout (alpha test) or transparent (blend).",
        "double_sided" => "Draw back faces too.",
        _ => return None,
    })
}

/// What a parameter row asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParamsOutcome {
    /// A value changed.
    pub changed: bool,
    /// Ticked: the instance should set this field itself (with its current value).
    pub override_on: Option<String>,
    /// Unticked or reset: the instance should inherit this field again.
    pub reset: Option<String>,
}

/// The parameter rows of `list`, grouped. On an instance (`instance`), each row has an
/// override checkbox, its name highlighted and a reset arrow while overridden (`overrides`,
/// which include unsaved edits). Without, the rows just edit the values.
#[allow(clippy::too_many_arguments)]
pub fn parameter_rows(
    u: &mut Ui,
    salt: u64,
    m: &mut Material,
    list: &[MaterialParameter],
    instance: bool,
    overrides: &BTreeSet<String>,
    ctx: &mut FieldCtx<'_>,
    shader: Option<&CustomShaderInfo>,
) -> ParamsOutcome {
    let mut out = ParamsOutcome::default();
    let mut groups: Vec<&str> = Vec::new();
    for p in list {
        if !groups.contains(&p.group_label()) {
            groups.push(p.group_label());
        }
    }
    for group in groups {
        let in_group: Vec<&MaterialParameter> =
            list.iter().filter(|p| p.group_label() == group).collect();
        let set = in_group
            .iter()
            .filter(|p| is_overridden(overrides, &p.field))
            .count();
        let title = if instance && set > 0 {
            format!("{group}  ({set} overridden)")
        } else {
            group.to_string()
        };
        egui::CollapsingHeader::new(RichText::new(title).strong().color(PALETTE.text_dim))
            .id_salt(("material_param_group", salt, group))
            .default_open(true)
            .show(u, |u| {
                for p in in_group {
                    let on = instance && is_overridden(overrides, &p.field);
                    let r = param_row(u, salt, m, p, instance, on, ctx, shader);
                    out.changed |= r.changed;
                    if r.override_on.is_some() {
                        out.override_on = r.override_on;
                    }
                    if r.reset.is_some() {
                        out.reset = r.reset;
                    }
                }
            });
    }
    out
}

/// One parameter: [override checkbox] name | value | [reset].
#[allow(clippy::too_many_arguments)]
fn param_row(
    u: &mut Ui,
    salt: u64,
    m: &mut Material,
    p: &MaterialParameter,
    instance: bool,
    overridden: bool,
    ctx: &mut FieldCtx<'_>,
    shader: Option<&CustomShaderInfo>,
) -> ParamsOutcome {
    let mut out = ParamsOutcome::default();
    let label = p.label();
    let avail = visible_width(u);
    u.horizontal(|u| {
        u.set_min_height(ROW_HEIGHT);
        u.set_max_width(avail);
        let lw = widgets::label_width(avail);
        let mut used = 0.0;
        if instance {
            let mut on = overridden;
            let resp = u.checkbox(&mut on, "").on_hover_text(if overridden {
                "Set on this instance. Untick to inherit the parent's value again."
            } else {
                "Inherited from the parent. Tick (or change the value) to set it on this instance."
            });
            used = resp.rect.width() + u.spacing().item_spacing.x;
            if resp.changed() {
                if on {
                    out.override_on = Some(p.field.clone());
                } else {
                    out.reset = Some(p.field.clone());
                }
            }
        }
        let text = if overridden {
            RichText::new(&label).strong().color(PALETTE.accent)
        } else {
            RichText::new(&label).color(PALETTE.text_dim)
        };
        let (rect, resp) = u.allocate_exact_size(
            egui::vec2((lw - used).max(40.0), ROW_HEIGHT),
            egui::Sense::hover(),
        );
        let galley = u.painter().layout_no_wrap(
            text.text().to_string(),
            egui::FontId::proportional(super::theme::BODY_SIZE - 0.5),
            if overridden {
                PALETTE.accent
            } else {
                PALETTE.text_dim
            },
        );
        u.painter().with_clip_rect(rect).galley(
            egui::pos2(rect.min.x, rect.center().y - galley.size().y / 2.0),
            galley,
            PALETTE.text_dim,
        );
        let mut tip = label.clone();
        if let Some(t) = field_tip(&p.field) {
            tip.push_str("\n\n");
            tip.push_str(t);
        }
        if instance {
            tip.push_str(if overridden {
                "\n\nSet on this instance."
            } else {
                "\n\nInherited from the parent material."
            });
        }
        resp.on_hover_text(tip);
        let reset_room = if overridden { 26.0 } else { 0.0 };
        let width = (visible_width(u) - reset_room).max(60.0);
        let changed = u
            .scope(|u| {
                u.set_max_width(width);
                field_widget(u, salt, m, &p.field, ctx, shader)
            })
            .inner;
        out.changed |= changed;
        if overridden
            && widgets::icon_button(
                u,
                icons::ARROW_COUNTER_CLOCKWISE,
                &format!("Reset {label} to the parent's value"),
            )
            .clicked()
        {
            out.reset = Some(p.field.clone());
        }
    });
    out
}

/// The width left on this line that is actually visible: the available width, cut at the
/// clip rectangle (nested collapsing sections in a narrow inspector can lay out wider than
/// the panel shows, which pushed sliders' values and pickers out of sight).
pub fn visible_width(u: &Ui) -> f32 {
    let right = u.clip_rect().right().min(u.max_rect().right());
    (right - u.cursor().left() - 4.0)
        .min(u.available_width())
        .max(40.0)
}

/// Edits the value of one field (or entry) of `m` with the widget it calls for (no
/// label). Returns true when it changed.
pub fn field_widget(
    u: &mut Ui,
    salt: u64,
    m: &mut Material,
    field: &str,
    ctx: &mut FieldCtx<'_>,
    shader: Option<&CustomShaderInfo>,
) -> bool {
    let id = format!("{salt}.{field}");
    let slider = |u: &mut Ui, v: &mut f32, hi: f32| {
        u.spacing_mut().slider_width = (u.available_width() - 64.0).max(40.0);
        u.add(widgets::slider(v, 0.0..=hi).max_decimals(2))
            .changed()
    };
    let texture = |u: &mut Ui, slot: &mut Option<String>, ctx: &mut FieldCtx<'_>| {
        reflect::asset_field(
            u,
            ("material_param_tex", salt, field),
            slot,
            &IMAGE_EXTS,
            ctx,
        )
    };
    match field {
        "base_color" => color_field::color4(u, &id, &mut m.base_color, ColorSpace::Linear),
        "emissive" => color_field::color3(u, &id, &mut m.emissive, ColorSpace::Linear),
        "metallic" => slider(u, &mut m.metallic, 1.0),
        "roughness" => slider(u, &mut m.roughness, 1.0),
        "occlusion_strength" => slider(u, &mut m.occlusion_strength, 1.0),
        "normal_scale" => slider(u, &mut m.normal_scale, 4.0),
        "emissive_strength" => {
            widgets::drag_f32(u, &mut m.emissive_strength, 0.05, 0.0..=1000.0).changed()
        }
        "base_color_texture" => texture(u, &mut m.base_color_texture, ctx),
        "metallic_roughness_texture" => texture(u, &mut m.metallic_roughness_texture, ctx),
        "normal_texture" => texture(u, &mut m.normal_texture, ctx),
        "occlusion_texture" => texture(u, &mut m.occlusion_texture, ctx),
        "emissive_texture" => texture(u, &mut m.emissive_texture, ctx),
        "double_sided" => u.checkbox(&mut m.double_sided, "").changed(),
        "uv_transform" => {
            let t = &mut m.uv_transform;
            u.label(RichText::new("×").color(PALETTE.text_faint));
            let mut c = widgets::drag_f32(u, &mut t.scale.x, 0.01, -1000.0..=1000.0).changed();
            c |= widgets::drag_f32(u, &mut t.scale.y, 0.01, -1000.0..=1000.0).changed();
            u.label(RichText::new("+").color(PALETTE.text_faint));
            c |= widgets::drag_f32(u, &mut t.offset.x, 0.01, -1000.0..=1000.0).changed();
            c |= widgets::drag_f32(u, &mut t.offset.y, 0.01, -1000.0..=1000.0).changed();
            c
        }
        "alpha_mode" => alpha_widget(u, salt, &mut m.alpha_mode),
        _ => match field.split_once('.') {
            Some(("shader_params", name)) => shader_param_widget(u, m, name, shader),
            Some(("shader_textures", name)) => {
                let mut slot = m.shader_textures.get(name).cloned();
                let changed = texture(u, &mut slot, ctx);
                changed
                    && material_shader::set_texture(&mut m.shader_textures, name, slot.as_deref())
                        .is_ok()
            }
            _ => json_widget(u, &id, m, field),
        },
    }
}

/// Opaque / cutout / transparent, with the cutoff of a cutout.
fn alpha_widget(u: &mut Ui, salt: u64, mode: &mut AlphaMode) -> bool {
    let names = ["Opaque", "Cutout", "Transparent"];
    let current = match mode {
        AlphaMode::Opaque => 0,
        AlphaMode::Mask(_) => 1,
        AlphaMode::Blend => 2,
    };
    let mut sel = current;
    let mut changed = false;
    egui::ComboBox::from_id_salt(("material_param_alpha", salt))
        .selected_text(names[current])
        .truncate()
        .width(100.0)
        .show_ui(u, |u| {
            for (i, n) in names.iter().enumerate() {
                u.selectable_value(&mut sel, i, *n);
            }
        });
    if sel != current {
        *mode = match sel {
            0 => AlphaMode::Opaque,
            1 => AlphaMode::Mask(AlphaMode::DEFAULT_CUTOFF),
            _ => AlphaMode::Blend,
        };
        changed = true;
    }
    if let AlphaMode::Mask(cutoff) = mode {
        changed |= widgets::drag_f32(u, cutoff, 0.01, 0.0..=1.0)
            .on_hover_text("Alpha cutoff")
            .changed();
    }
    changed
}

/// A custom shader parameter with the widget its declared kind calls for.
fn shader_param_widget(
    u: &mut Ui,
    m: &mut Material,
    name: &str,
    shader: Option<&CustomShaderInfo>,
) -> bool {
    let Some(p) = shader.and_then(|s| s.params.iter().find(|p| p.name == name)) else {
        u.label(
            RichText::new("not declared by the shader")
                .small()
                .color(PALETTE.text_faint),
        );
        return false;
    };
    let mut v = super::shader_ui::param_value(&m.shader_params, p);
    let limit = material_shader::PARAM_LIMIT;
    let changed = match p.kind {
        ParamKind::Float => match p.range {
            Some((lo, hi)) if lo < hi => {
                u.spacing_mut().slider_width = (u.available_width() - 64.0).max(40.0);
                u.add(egui::Slider::new(&mut v.x, lo..=hi).max_decimals(3))
                    .changed()
            }
            _ => widgets::drag_f32(u, &mut v.x, 0.01, -limit..=limit).changed(),
        },
        ParamKind::Color => {
            let mut c = v.truncate();
            let ch = color_field::color3(u, name, &mut c, ColorSpace::Linear);
            v = c.extend(v.w);
            ch
        }
        ParamKind::Color4 => color_field::color4(u, name, &mut v, ColorSpace::Linear),
        ParamKind::Vec2 | ParamKind::Vec3 | ParamKind::Vec4 => {
            let range = p
                .range
                .filter(|(lo, hi)| lo < hi)
                .map_or(-limit..=limit, |(lo, hi)| lo..=hi);
            let mut values = v.to_array();
            let mut ch = false;
            for x in values.iter_mut().take(p.kind.components()) {
                ch |= widgets::drag_f32(u, x, 0.01, range.clone()).changed();
            }
            v = Vec4::from_array(values);
            ch
        }
    };
    changed && material_shader::set_param(&mut m.shader_params, &p.name, v).is_ok()
}

/// Any other field or entry (clearcoat, sheen, rim light…), edited through its JSON
/// value: numbers drag, switches tick, three numbers named `*color*` pick a colour.
fn json_widget(u: &mut Ui, id: &str, m: &mut Material, field: &str) -> bool {
    let Ok(Value::Object(mut root)) = serde_json::to_value(&*m) else {
        return false;
    };
    let (top, entry) = match field.split_once('.') {
        Some((t, e)) => (t, Some(e)),
        None => (field, None),
    };
    // Fields left out when default (`layers`) are read from the struct itself.
    let mut top_value = match top {
        "layers" => serde_json::to_value(m.layers).unwrap_or(Value::Null),
        "stylized" => serde_json::to_value(m.stylized).unwrap_or(Value::Null),
        _ => root.get(top).cloned().unwrap_or(Value::Null),
    };
    let slot = match entry {
        Some(e) => match top_value.get_mut(e) {
            Some(v) => v,
            None => return false,
        },
        None => &mut top_value,
    };
    let key = entry.unwrap_or(top);
    let changed = match slot {
        Value::Bool(b) => u.checkbox(b, "").changed(),
        Value::Number(n) => {
            let mut x = n.as_f64().unwrap_or(0.0) as f32;
            let c = widgets::drag_f32(u, &mut x, 0.01, -1.0e6..=1.0e6).changed();
            if c {
                *slot = serde_json::json!(x);
            }
            c
        }
        Value::Array(a) if a.len() == 3 && a.iter().all(Value::is_number) => {
            let mut v = Vec3::new(
                a[0].as_f64().unwrap_or(0.0) as f32,
                a[1].as_f64().unwrap_or(0.0) as f32,
                a[2].as_f64().unwrap_or(0.0) as f32,
            );
            let c = if key.contains("color") {
                color_field::color3(u, id, &mut v, ColorSpace::Linear)
            } else {
                widgets::vec3_fields(u, &mut v, 0.01)
            };
            if c {
                *slot = serde_json::json!([v.x, v.y, v.z]);
            }
            c
        }
        _ => {
            u.label(
                RichText::new("edit it under All fields")
                    .small()
                    .color(PALETTE.text_faint),
            );
            false
        }
    };
    if !changed {
        return false;
    }
    root.insert(top.to_string(), top_value);
    match serde_json::from_value::<Material>(Value::Object(root)) {
        Ok(next) => {
            *m = next;
            true
        }
        Err(_) => false,
    }
}

/// The list of parameters a (parent) material exposes to its instances: each with its
/// field, the name and group instances show, and a remove button; "Expose parameter" adds
/// one. Returns true when the list changed.
pub fn exposed_editor(
    u: &mut Ui,
    salt: u64,
    m: &mut Material,
    shader: Option<&CustomShaderInfo>,
) -> bool {
    let mut changed = false;
    let n = m.parameters.len();
    egui::CollapsingHeader::new(
        RichText::new(format!("{}  Instance parameters ({n})", icons::LIST_BULLETS))
            .color(PALETTE.text_dim),
    )
    .id_salt(("exposed_params", salt))
    .default_open(n > 0)
    .show(u, |u| {
        widgets::hint(
            u,
            if n == 0 {
                "Instances of this material list the standard fields. Expose parameters to give them your own names and groups (like Unreal's material parameters): instances then show just these."
            } else {
                "Instances of this material list these parameters, named and grouped as here."
            },
        );
        let fields = exposable_fields(shader);
        let mut remove = None;
        let mut swap = None;
        // Field, name and group share what the two buttons leave.
        let avail = visible_width(u);
        let room = (avail - 64.0).max(150.0);
        let (wf, wn, wg) = (room * 0.36, room * 0.36, room * 0.28 - 8.0);
        for (i, p) in m.parameters.iter_mut().enumerate() {
            u.horizontal(|u| {
                let label = fields
                    .iter()
                    .find(|(f, _)| *f == p.field)
                    .map_or_else(|| p.field.clone(), |(_, l)| l.clone());
                u.allocate_ui_with_layout(
                    egui::vec2(wf, ROW_HEIGHT),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |u| {
                        u.set_min_width(wf);
                        u.add(
                            egui::Label::new(RichText::new(label).color(PALETTE.text_dim))
                                .truncate(),
                        )
                    },
                )
                .inner
                .on_hover_text(&p.field);
                changed |= u
                    .add(
                        egui::TextEdit::singleline(&mut p.name)
                            .hint_text(field_label(&p.field))
                            .desired_width(wn),
                    )
                    .on_hover_text("The name instances show")
                    .changed();
                changed |= u
                    .add(
                        egui::TextEdit::singleline(&mut p.group)
                            .hint_text("Parameters")
                            .desired_width(wg),
                    )
                    .on_hover_text("The group instances list it under")
                    .changed();
                if i > 0 && widgets::icon_button(u, icons::ARROW_UP, "Move up").clicked() {
                    swap = Some(i);
                }
                if widgets::icon_button(u, icons::X, "Stop exposing it").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            m.parameters.remove(i);
            changed = true;
        }
        if let Some(i) = swap {
            m.parameters.swap(i - 1, i);
            changed = true;
        }
        u.horizontal(|u| {
            u.menu_button(format!("{}  Expose parameter", icons::PLUS), |menu| {
                menu.set_max_height(320.0);
                for (field, label) in &fields {
                    let taken = m.parameters.iter().any(|p| p.field == *field);
                    if menu
                        .add_enabled(!taken, egui::Button::new(label))
                        .clicked()
                    {
                        let group = standard_parameters()
                            .into_iter()
                            .find(|p| p.field == *field)
                            .map(|p| p.group)
                            .unwrap_or_default();
                        m.parameters
                            .push(MaterialParameter::new(field, "", &group));
                        changed = true;
                        menu.close();
                    }
                }
            });
            if m.parameters.is_empty()
                && u.button("Expose the standard set")
                    .on_hover_text("Start from the fields instances list by default, then rename, regroup or remove them")
                    .clicked()
            {
                m.parameters = parameter_list(&Material::default(), shader);
                changed = true;
            }
        });
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_list_the_exposed_parameters_or_the_standard_ones() {
        let mut m = Material::default();
        assert_eq!(parameter_list(&m, None), standard_parameters());
        m.parameters = vec![MaterialParameter::new("roughness", "Wetness", "Weather")];
        assert_eq!(parameter_list(&m, None), m.parameters);
        let fields = exposable_fields(None);
        for f in [
            "roughness",
            "layers.clearcoat",
            "stylized.rim_strength",
            "filter",
        ] {
            assert!(fields.iter().any(|(x, _)| x == f), "{f}");
        }
        assert!(
            !fields
                .iter()
                .any(|(x, _)| x == "parameters" || x == "layers")
        );
    }

    #[test]
    fn every_exposable_field_has_a_widget() {
        // Drawing each field once must neither panic nor change the material.
        let ctx = egui::Context::default();
        let mut m = Material::default();
        let before = m.clone();
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            let mut drag = None;
            let mut ents = None;
            let mut fctx = FieldCtx {
                files: &[],
                dragging_asset: &mut drag,
                dragging_entities: &mut ents,
                entities: &[],
            };
            for (field, _) in exposable_fields(None) {
                root.horizontal(|u| {
                    assert!(
                        !field_widget(u, 1, &mut m, &field, &mut fctx, None),
                        "{field}"
                    );
                });
            }
        });
        out.textures_delta.clear();
        assert_eq!(m, before);
    }

    #[test]
    fn json_fields_edit_their_entry_only() {
        let ctx = egui::Context::default();
        let mut m = Material::default();
        // Not changed without input; the entry exists.
        let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
            root.horizontal(|u| assert!(!json_widget(u, "x", &mut m, "layers.clearcoat")));
            root.horizontal(|u| assert!(!json_widget(u, "y", &mut m, "layers.nope")));
        });
        out.textures_delta.clear();
        assert_eq!(m, Material::default());
    }
}
