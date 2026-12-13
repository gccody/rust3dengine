//! The material part of the inspector: a mesh renderer's material section and the editor
//! of a `.material.ron` asset with its preview sphere.
//!
//! Users kept editing inline material fields that did nothing (a material asset or the
//! model's own material applied instead), lost a model's textures the moment they ticked
//! Override to change one value, and could not see what a mesh really renders with. So the
//! section is built around the material that *applies* ([`EditorCore::effective_materials`],
//! the renderer's own rules):
//!
//! * where each primitive's material comes from (slot asset, material asset, the model, or
//!   the inline values) and its effective values, read-only, after overrides and tint;
//! * per-primitive material slots of glTF models, and "Extract materials", which turns the
//!   model's materials into assets that keep their textures and assigns them;
//! * per-parameter overrides layered on whatever material applies (textures stay);
//! * the tint the inline values add on top of an asset or model material;
//! * the full inline editor only where the inline material is what renders.
//!
//! Operations that change files or several entities are returned as [`MaterialRequest`]s
//! and run by the inspector after its frame, like its other helper actions.

use std::collections::BTreeSet;
use std::time::SystemTime;

use egui::{RichText, Ui};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::lookdev::{self, MaterialOverrides, UvTransform};
use ember_runtime::core::material_instance;
use ember_runtime::core::{AlphaMode, EntityId, Material, MeshRenderer, MeshSource, TextureAtlas};
use ember_runtime::renderer::CustomShaderInfo;

use super::field_hints::MATERIAL_EXT;
use super::icons;
use super::previews::INSPECTOR_SIZE;
use super::reflect::{self, FieldCtx};
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets::{self, row, row_with_tip};
use crate::core::{EditorCore, EffectiveMaterial, MaterialSource, ModelMaterials};

/// An operation the material section asks the inspector to run after the frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaterialRequest {
    /// Extract a model's materials and bind them to the model (every instance uses them).
    Extract {
        /// The glTF model.
        model: String,
    },
    /// Open the import settings of a model (its material remap is edited there).
    ModelSettings(String),
    /// Show a material asset in the inspector.
    EditAsset(String),
    /// Create a material instance of the asset primitive `primitive` of `id` renders with,
    /// for this object only, and assign it (see [`EditorCore::make_material_instance_for`]).
    MakeInstance {
        /// The entity.
        id: EntityId,
        /// The primitive (material slot).
        primitive: usize,
    },
    /// Write an inline edit of a material asset (material JSON, as text).
    WriteAsset {
        /// The `.material.ron` asset.
        path: String,
        /// The material JSON to patch it with.
        patch: String,
    },
    /// Give the glossy-plastic materials of an entity's model a matte roughness
    /// ([`EditorCore::make_materials_matte`]).
    MakeMatte(EntityId),
    /// Copy a built-in shader preset into the project and give the entity's material the
    /// copy.
    CopyShader {
        /// The entity whose inline material uses the preset.
        id: EntityId,
        /// The preset id.
        preset: String,
    },
}

/// Extracts a model's materials and binds them to the model (every instance renders with
/// them), also assigning them as per-instance slots of `only` when given; reports the
/// result and selects the first material in the Assets panel.
pub fn extract_materials(
    core: &mut EditorCore,
    ui: &mut UiState,
    model: &str,
    only: Option<&[EntityId]>,
) {
    let r = core.extract_and_assign_materials(model, None, false, only);
    let name = model.rsplit('/').next().unwrap_or(model).to_string();
    if let Some((out, _)) = ui.report(r, |(out, assigned)| {
        if only.is_some() {
            format!(
                "Extracted {} material(s) and {} texture(s); {} mesh(es) use them",
                out.materials.len(),
                out.textures.len(),
                assigned.len()
            )
        } else {
            format!(
                "Extracted {} material(s) and {} texture(s); every instance of {name} uses them",
                out.materials.len(),
                out.textures.len(),
            )
        }
    }) && let Some(first) = out.materials.first()
    {
        super::assets::refresh(core, ui, true);
        ui.assets.selected = Some(first.clone());
    }
}

/// Opens a material asset in the inspector (until the entity selection changes). Edits of
/// the material open before, still waiting for the end of an interaction, are saved first.
pub fn open_asset(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    close_asset(core, ui);
    ui.material_asset = Some(MaterialAssetEdit::new(path, core.selection.ids()));
    ui.assets.selected = Some(path.to_string());
}

/// Closes the material asset editor, saving edits that are still pending.
pub fn close_asset(core: &mut EditorCore, ui: &mut UiState) {
    let Some(mut edit) = ui.material_asset.take() else {
        return;
    };
    ui.previews.set_draft(&edit.path, None);
    if !edit.path.is_empty()
        && let Err(e) = edit.save(core)
    {
        ui.error(format!("{}: {e}", edit.path));
    }
}

/// Human name of a material source.
pub fn source_label(source: MaterialSource) -> &'static str {
    match source {
        MaterialSource::Slot => "Slot material",
        MaterialSource::Asset => "Material asset",
        MaterialSource::Inline => "Inline values",
        MaterialSource::Remap => "The model's material asset (import settings)",
        MaterialSource::Model => "The model's material",
    }
}

/// The material section of a mesh renderer. Returns true when `mr` changed.
pub fn mesh_section(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    mr: &mut MeshRenderer,
    ctx: &mut FieldCtx<'_>,
    requests: &mut Vec<MaterialRequest>,
) -> bool {
    let mut c = false;
    u.add_space(4.0);
    u.label(RichText::new(format!("{}  Material", icons::PALETTE)).color(PALETTE.text_dim));
    c |= row_with_tip(
        u,
        "Material asset",
        Some(
            "A shared .material.ron file. When set it replaces the values below, except that Base color tints it, Emissive adds to it and a transparent mode fades it.",
        ),
        |u| {
            let changed = u
                .scope(|u| {
                    u.set_max_width((u.available_width() - 28.0).max(60.0));
                    reflect::asset_field(
                        u,
                        ("material_asset", id.0),
                        &mut mr.material_asset,
                        &[MATERIAL_EXT],
                        ctx,
                    )
                })
                .inner;
            slot_menu(u, id, None, mr.material_asset.as_deref(), requests);
            changed
        },
    );
    let model = match &mr.mesh {
        MeshSource::Gltf { path, node } => Some((path.clone(), *node)),
        _ => None,
    };
    if let Some((path, node)) = &model {
        c |= slot_rows(u, core, id, mr, path, *node, ctx, requests);
        if mr.material_asset.is_none() {
            c |= row_with_tip(
                u,
                "Replace",
                Some(
                    "Off: the model's own materials (textures, colours) are used and the values below tint them. On: the inline values below replace the model's materials (primitives without a slot material).",
                ),
                |u| widgets::checkbox(u, &mut mr.material.override_asset).changed(),
            );
        }
    }
    let effective = core.effective_materials(id).unwrap_or_default();
    for w in effective.iter().filter_map(|e| e.warning.as_deref()) {
        u.label(RichText::new(format!("{}  {w}", icons::WARNING)).color(PALETTE.warning));
    }
    if let Some(note) = glossy_note(&effective) {
        glossy_hint(u, &note, id, requests);
    }
    let any_inline =
        effective.is_empty() || effective.iter().any(|e| e.source == MaterialSource::Inline);
    let layered: Vec<&EffectiveMaterial> = effective
        .iter()
        .filter(|e| e.source != MaterialSource::Inline)
        .collect();
    if !layered.is_empty() {
        effective_view(
            u,
            core,
            id,
            &effective,
            &mr.material_overrides,
            ctx,
            requests,
        );
        if !any_inline {
            c |= tint_rows(u, id, &mut mr.material);
        }
    }
    // Overrides start from the unlayered source values (emission not yet multiplied by its
    // strength), so switching one on keeps the look.
    let base = effective.first().map(|e| e.base.clone());
    if super::simple_mode::show_advanced(u, mr.material_overrides.count() == 0) {
        c |= overrides_section(
            u,
            id.0,
            &mut mr.material_overrides,
            base.as_ref().unwrap_or(&mr.material),
        );
    }
    if any_inline {
        if !layered.is_empty() {
            widgets::hint(
                u,
                "Inline values: they draw the primitives listed as inline above and tint the others.",
            );
        }
        c |= material_fields(u, id.0, &mut mr.material, ctx);
    }
    // The inline shader draws inline materials and the model's own ones, and material
    // assets without a shader of their own (see `lookdev::layer_material`), so it stays
    // visible (and removable) whenever it is set.
    let has_asset = mr.material_asset.as_deref().is_some_and(|p| !p.is_empty());
    let shader_set = mr.material.shader.as_deref().is_some_and(|s| !s.is_empty());
    if shader_row_visible(has_asset, mr.material.shader.as_deref())
        && super::simple_mode::show_advanced(u, !shader_set)
    {
        if has_asset && let Some(hint) = inline_shader_hint(&effective) {
            widgets::hint(u, hint);
        }
        let mut copy = None;
        c |= super::shader_ui::shader_section(
            u,
            core.assets.as_ref(),
            id.0,
            &mut mr.material,
            ctx,
            &mut copy,
        );
        if let Some(preset) = copy {
            requests.push(MaterialRequest::CopyShader { id, preset });
        }
    }
    c
}

/// The hint over a model whose own materials render like glossy plastic
/// ([`crate::core::looks_like_glossy_plastic`]; roughness 0 is a common
/// exporter default), or `None`.
fn glossy_note(effective: &[EffectiveMaterial]) -> Option<String> {
    let glossy = effective
        .iter()
        .filter(|e| {
            matches!(e.source, MaterialSource::Model | MaterialSource::Remap)
                && crate::core::looks_like_glossy_plastic(&e.base)
        })
        .count();
    (glossy > 0).then(|| {
        let what = if glossy == effective.len() && glossy > 1 {
            format!("All {glossy} of this model's materials have")
        } else if glossy == 1 {
            "A material of this model has".to_string()
        } else {
            format!("{glossy} of this model's materials have")
        };
        format!(
            "{what} roughness 0: they render like glossy plastic. Exporters often write 0 when the source had no roughness."
        )
    })
}

/// The glossy-plastic note with its one-click fix.
fn glossy_hint(u: &mut Ui, note: &str, id: EntityId, requests: &mut Vec<MaterialRequest>) {
    // Wrap at the visible edge: a long row above (a model path) can make
    // the inspector's content wider than the panel.
    let visible = (u.clip_rect().right() - u.cursor().left()).min(u.available_width());
    egui::Frame::new()
        .fill(PALETTE.accent_bg)
        .corner_radius(4)
        .inner_margin(6)
        .show(u, |u| {
            u.set_max_width((visible - 16.0).max(80.0));
            u.label(RichText::new(format!("{}  {note}", icons::INFO)).small());
            if u.small_button(format!(
                "Make matte (roughness {})",
                crate::core::MATTE_ROUGHNESS
            ))
            .on_hover_text(
                "Give the model's glossy materials roughness 0.6 (a painted or plastic surface). Embedded materials are extracted to files first, so every instance of the model changes.",
            )
            .clicked()
            {
                requests.push(MaterialRequest::MakeMatte(id));
            }
        });
}

/// Whether the inline material's Shader row is shown: always without a material asset
/// (the inline shader is how primitives get one), and with one whenever an inline shader
/// is set, because the runtime still uses it for assets that have no shader.
fn shader_row_visible(has_asset: bool, inline_shader: Option<&str>) -> bool {
    !has_asset || inline_shader.is_some_and(|s| !s.is_empty())
}

/// What the inline shader does next to material assets: used by those without a shader
/// of their own, ignored by those with one (the runtime's precedence).
fn inline_shader_hint(effective: &[EffectiveMaterial]) -> Option<&'static str> {
    let assets: Vec<&EffectiveMaterial> = effective
        .iter()
        .filter(|e| {
            matches!(
                e.source,
                MaterialSource::Asset | MaterialSource::Slot | MaterialSource::Remap
            )
        })
        .collect();
    if assets.is_empty() {
        return None;
    }
    let own = |e: &&EffectiveMaterial| e.base.shader.as_deref().is_some_and(|s| !s.is_empty());
    Some(if assets.iter().all(own) {
        "The material asset has its own shader, which wins: this inline shader is not used."
    } else if assets.iter().any(own) {
        "Used by the materials without a shader of their own; the others keep theirs."
    } else {
        "The material asset has no shader, so this inline shader draws it."
    })
}

/// Per-primitive material slots of a glTF mesh, and the extraction button.
#[allow(clippy::too_many_arguments)]
fn slot_rows(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    mr: &mut MeshRenderer,
    model: &str,
    node: usize,
    ctx: &mut FieldCtx<'_>,
    requests: &mut Vec<MaterialRequest>,
) -> bool {
    let info = match core.model_materials(model) {
        Ok(info) => info,
        Err(e) => {
            widgets::hint(u, &format!("The model's materials cannot be read: {e}"));
            return false;
        }
    };
    let prims = info.nodes.get(node).cloned().unwrap_or_default();
    let mut c = false;
    if !prims.is_empty() {
        let mut slots = primitive_slots(&info, mr, node);
        let assigned = slots.iter().filter(|s| s.is_some()).count();
        let remap = core.model_material_remap(model, &info);
        let inherited = |gltf: Option<usize>| gltf.and_then(|g| remap.get(g).cloned().flatten());
        egui::CollapsingHeader::new(
            RichText::new(format!(
                "{}  Material slots ({assigned}/{})",
                icons::STACK,
                prims.len()
            ))
            .color(PALETTE.text_dim),
        )
        .id_salt(("material_slots", id.0))
        .default_open(assigned > 0)
        .show(u, |u| {
            for (i, gltf) in prims.iter().enumerate() {
                let name = gltf
                    .and_then(|g| info.names.get(g).cloned())
                    .unwrap_or_else(|| "default material".into());
                let from_model = inherited(*gltf);
                let tip = format!(
                    "Primitive {i} (glTF material \"{name}\"). A material asset here overrides the model's material for this instance only; empty uses the model's{}.",
                    from_model
                        .as_deref()
                        .map_or(String::new(), |p| format!(" ({p}, from its import settings)"))
                );
                let shown = slots[i].clone().or_else(|| from_model.clone());
                if row_with_tip(u, &name, Some(&tip), |u| {
                    let changed = u
                        .scope(|u| {
                            u.set_max_width((u.available_width() - 28.0).max(60.0));
                            reflect::asset_field(
                                u,
                                ("material_slot", id.0, i),
                                &mut slots[i],
                                &[MATERIAL_EXT],
                                ctx,
                            )
                        })
                        .inner;
                    slot_menu(u, id, Some(i), shown.as_deref(), requests);
                    changed
                }) {
                    c = true;
                }
                if slots[i].is_none()
                    && let Some(p) = &from_model
                {
                    u.horizontal(|u| {
                        u.add_space(16.0);
                        u.label(
                            RichText::new(format!(
                                "{}  from the model: {}",
                                icons::LINK,
                                p.rsplit('/').next().unwrap_or(p)
                            ))
                            .small()
                            .color(PALETTE.text_faint),
                        )
                        .on_hover_text(format!(
                            "{p}: set in the model's import settings; every instance uses it unless it picks its own here."
                        ));
                    });
                }
            }
        });
        if c {
            apply_primitive_slots(&info, mr, node, &slots);
        }
    }
    // Wraps onto two lines in a narrow inspector rather than widening it.
    u.horizontal_wrapped(|u| {
        if remap_is_empty(core, model)
            && u.button(format!("{}  Extract materials", icons::EXPORT))
                .on_hover_text(
                    "Write this model's materials as .material.ron assets (textures as PNG files next to the model) and make them the model's materials: every instance of it, in every scene, uses them. Edit the assets to change the look; a slot above overrides one for this instance only.",
                )
                .clicked()
        {
            requests.push(MaterialRequest::Extract {
                model: model.to_string(),
            });
        }
        if u.button(format!("{}  Model materials…", icons::CUBE_TRANSPARENT))
            .on_hover_text(
                "Open the model's import settings: choose the material every instance of it uses, per material slot.",
            )
            .clicked()
        {
            requests.push(MaterialRequest::ModelSettings(model.to_string()));
        }
    });
    c
}

/// The "⋯" menu of a material slot (`primitive`) or of the material asset row (`None`):
/// make an instance for this object, open the material.
fn slot_menu(
    u: &mut Ui,
    id: EntityId,
    primitive: Option<usize>,
    path: Option<&str>,
    requests: &mut Vec<MaterialRequest>,
) {
    u.menu_button(icons::DOTS_THREE, |m| {
        if m.add_enabled(
            path.is_some() || primitive.is_some(),
            egui::Button::new(format!("{}  Make instance for this object", icons::LINK)),
        )
        .on_hover_text("A material instance of this material for this object only: change its parameters without touching the material other objects share")
        .clicked()
        {
            requests.push(MaterialRequest::MakeInstance {
                id,
                primitive: primitive.unwrap_or(0),
            });
            m.close();
        }
        if let Some(p) = path
            && m.button(format!("{}  Open material", icons::PENCIL_SIMPLE))
                .clicked()
        {
            requests.push(MaterialRequest::EditAsset(p.to_string()));
            m.close();
        }
    })
    .response
    .on_hover_text("Material options");
}

/// Whether the model's import settings bind none of its materials to assets.
fn remap_is_empty(core: &EditorCore, model: &str) -> bool {
    core.model_import_settings(model)
        .map_or(true, |s| s.materials.iter().all(Option::is_none))
}

/// The slot asset of each primitive of `node`, as the inspector lists them (found by the
/// primitive's glTF material, see [`MeshRenderer::material_slot_for`]).
pub fn primitive_slots(
    info: &ModelMaterials,
    mr: &MeshRenderer,
    node: usize,
) -> Vec<Option<String>> {
    let count = info.nodes.get(node).map_or(0, Vec::len);
    (0..count)
        .map(|i| info.slot_of(mr, node, i).map(str::to_string))
        .collect()
}

/// Stores the inspector's edited list of [`primitive_slots`]: every changed primitive's
/// slot is set under its glTF material's key, so the other entries (another order, the
/// LOD levels' own materials) stay as they are.
pub fn apply_primitive_slots(
    info: &ModelMaterials,
    mr: &mut MeshRenderer,
    node: usize,
    edited: &[Option<String>],
) {
    let before = primitive_slots(info, mr, node);
    let prims = info.nodes.get(node).cloned().unwrap_or_default();
    for (i, (old, new)) in before.iter().zip(edited).enumerate() {
        let new = new.clone().filter(|p| !p.is_empty());
        if *old != new {
            let key = info.slot_key(prims.get(i).copied().flatten()).to_string();
            mr.set_material_slot(i, &key, new, |k| info.has_slot_key(k));
        }
    }
}

/// What each primitive renders with. Shared material assets (a slot, the material asset,
/// or the model's materials from its import settings) are edited right here, with who
/// else uses them and "Make instance for this object"; the model's own embedded materials
/// and inline values are shown read-only with the way to make them editable.
#[allow(clippy::too_many_arguments)]
fn effective_view(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    effective: &[EffectiveMaterial],
    overrides: &MaterialOverrides,
    ctx: &mut FieldCtx<'_>,
    requests: &mut Vec<MaterialRequest>,
) {
    let many = effective.len() > 1;
    for (i, e) in effective.iter().enumerate() {
        let title = if many {
            format!("{}  {i}: {}", source_icon(e.source), short_label(e))
        } else {
            format!("{}  {}", source_icon(e.source), short_label(e))
        };
        let editable = matches!(
            e.source,
            MaterialSource::Slot | MaterialSource::Asset | MaterialSource::Remap
        );
        let header = egui::CollapsingHeader::new(RichText::new(title).color(PALETTE.text_dim))
            .id_salt(("effective_material", id.0, i))
            .default_open(!many || i == 0)
            .show(u, |u| {
                row(u, "Source", |u| {
                    u.label(RichText::new(source_label(e.source)).color(PALETTE.text_faint));
                });
                match e.source {
                    MaterialSource::Inline => {
                        widgets::hint(u, "Drawn with the inline values below.");
                    }
                    MaterialSource::Model => {
                        widgets::hint(
                            u,
                            "The model's own material, stored inside the model file. Extract it to a material asset to edit it, or give this object an instance of it.",
                        );
                        u.horizontal_wrapped(|u| {
                            if let MeshSource::Gltf { path, .. } = core
                                .active_world()
                                .get::<MeshRenderer>(id)
                                .map(|m| m.mesh.clone())
                                .unwrap_or_default()
                                && u.button(format!("{}  Make editable", icons::EXPORT))
                                    .on_hover_text("Extract the model's materials to .material.ron assets every instance of it uses, then edit them here")
                                    .clicked()
                            {
                                requests.push(MaterialRequest::Extract { model: path });
                            }
                            if u.button(format!("{}  Make instance for this object", icons::LINK))
                                .on_hover_text("Extract the model's materials, then give this object its own instance of this one")
                                .clicked()
                            {
                                requests.push(MaterialRequest::MakeInstance { id, primitive: i });
                            }
                        });
                        values_view(u, &e.material, overrides);
                    }
                    _ => inline_asset_editor(u, core, id, i, e, ctx, requests),
                }
            });
        if editable {
            let resp = header
                .header_response
                .on_hover_text(format!("{}: double-click to open it", e.label));
            if resp.double_clicked() {
                requests.push(MaterialRequest::EditAsset(e.label.clone()));
            }
        }
    }
}

fn source_icon(source: MaterialSource) -> &'static str {
    match source {
        MaterialSource::Slot | MaterialSource::Asset | MaterialSource::Remap => icons::PALETTE,
        MaterialSource::Inline => icons::SLIDERS_HORIZONTAL,
        MaterialSource::Model => icons::CUBE_TRANSPARENT,
    }
}

fn short_label(e: &EffectiveMaterial) -> String {
    match e.source {
        MaterialSource::Inline => "Inline values".into(),
        _ => e.label.rsplit('/').next().unwrap_or(&e.label).to_string(),
    }
}

/// A linear colour as a swatch and hex value.
fn swatch(u: &mut Ui, c: Vec3, alpha: f32) {
    let shown = egui::Color32::from(egui::Rgba::from_rgba_unmultiplied(
        c.x.clamp(0.0, 1.0),
        c.y.clamp(0.0, 1.0),
        c.z.clamp(0.0, 1.0),
        alpha.clamp(0.0, 1.0),
    ));
    let (rect, _) = u.allocate_exact_size(egui::vec2(28.0, 14.0), egui::Sense::hover());
    u.painter().rect_filled(rect, 3.0, shown);
    u.painter().rect_stroke(
        rect,
        3.0,
        egui::Stroke::new(1.0, PALETTE.border),
        egui::StrokeKind::Inside,
    );
    u.label(
        RichText::new(widgets::hex_in(c, widgets::ColorSpace::Linear))
            .monospace()
            .color(PALETTE.text_faint),
    );
}

/// Read-only rows of a material's values; overridden ones are marked.
fn values_view(u: &mut Ui, m: &Material, o: &MaterialOverrides) {
    let mark = |u: &mut Ui, on: bool| {
        if on {
            u.label(RichText::new("override").small().color(PALETTE.accent));
        }
    };
    row(u, "Base color", |u| {
        swatch(u, m.base_color.truncate(), m.base_color.w)
    });
    row(u, "Metallic", |u| {
        u.label(RichText::new(format!("{:.2}", m.metallic)).color(PALETTE.text_faint));
        mark(u, o.metallic.is_some());
    });
    row(u, "Roughness", |u| {
        u.label(RichText::new(format!("{:.2}", m.roughness)).color(PALETTE.text_faint));
        mark(u, o.roughness.is_some());
    });
    if m.emissive != Vec3::ZERO || o.emissive.is_some() {
        row(u, "Emissive", |u| {
            swatch(u, m.emissive, 1.0);
            u.label(
                RichText::new(format!("× {:.2}", m.emissive_strength)).color(PALETTE.text_faint),
            );
            mark(u, o.emissive.is_some() || o.emissive_strength.is_some());
        });
    }
    let textures = [
        ("Base color map", &m.base_color_texture),
        ("Metal / rough map", &m.metallic_roughness_texture),
        ("Normal map", &m.normal_texture),
        ("Occlusion map", &m.occlusion_texture),
        ("Emissive map", &m.emissive_texture),
    ];
    for (label, t) in textures {
        if let Some(t) = t {
            row(u, label, |u| {
                u.label(
                    RichText::new(format!(
                        "{}  {}",
                        icons::IMAGE,
                        t.rsplit('/').next().unwrap_or(t)
                    ))
                    .color(PALETTE.text_faint),
                )
                .on_hover_text(t.as_str());
            });
        }
    }
    let alpha = match m.alpha_mode {
        AlphaMode::Opaque => "Opaque".to_string(),
        AlphaMode::Mask(c) => format!("Cutout at {c:.2}"),
        AlphaMode::Blend => "Transparent".to_string(),
    };
    row(u, "Transparency", |u| {
        u.label(RichText::new(alpha).color(PALETTE.text_faint))
    });
}

/// The inline values that layer on an asset or model material: colour tint, added glow
/// and transparency.
fn tint_rows(u: &mut Ui, id: EntityId, m: &mut Material) -> bool {
    let mut c = false;
    widgets::hint(
        u,
        "Tint multiplies the material's base colour (white keeps it); glow adds to its emission.",
    );
    c |= widgets::color4_row(u, "Tint", &mut m.base_color);
    c |= widgets::color3_row(u, "Add glow", &mut m.emissive);
    c |= row_with_tip(
        u,
        "Glow strength",
        Some("Strength of the added glow; values above 1 bloom."),
        |u| widgets::drag_f32(u, &mut m.emissive_strength, 0.05, 0.0..=1000.0).changed(),
    );
    c |= alpha_rows(u, id.0, m);
    c
}

/// An optional number: a checkbox turns the override on (starting from `current`), the
/// value is edited while it is on, and `current` is shown faintly while it is off.
fn optional_number(
    u: &mut Ui,
    label: &str,
    tip: &str,
    value: &mut Option<f32>,
    current: f32,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    row_with_tip(u, label, Some(tip), |u| {
        let mut on = value.is_some();
        let mut changed = false;
        if widgets::checkbox(u, &mut on).changed() {
            *value = on.then_some(current);
            changed = true;
        }
        match value {
            Some(v) => {
                u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
                changed |=
                    widgets::add_slider(u, widgets::slider(v, range).max_decimals(2)).changed();
            }
            None => {
                u.label(RichText::new(format!("{current:.2}")).color(PALETTE.text_faint));
            }
        }
        changed
    })
}

/// Per-parameter overrides layered on the material that applies. `base` provides the
/// starting values when an override is turned on.
pub fn overrides_section(
    u: &mut Ui,
    salt: u64,
    o: &mut MaterialOverrides,
    base: &Material,
) -> bool {
    let mut c = false;
    let n = o.count();
    egui::CollapsingHeader::new(
        RichText::new(format!("{}  Overrides ({n})", icons::SLIDERS_HORIZONTAL))
            .color(PALETTE.text_dim),
    )
    .id_salt(("material_overrides", salt))
    .default_open(n > 0)
    .show(u, |u| {
        widgets::hint(
            u,
            "Replace single values of the material that applies; its textures stay.",
        );
        c |= optional_number(
            u,
            "Metallic",
            "0 = plastic, wood, stone… 1 = bare metal. Multiplies a metal/rough map.",
            &mut o.metallic,
            base.metallic,
            0.0..=1.0,
        );
        c |= optional_number(
            u,
            "Roughness",
            "0 = mirror-smooth, 1 = fully matte. Multiplies a metal/rough map.",
            &mut o.roughness,
            base.roughness,
            0.0..=1.0,
        );
        c |= row_with_tip(
            u,
            "Emissive",
            Some("Replaces the emission colour (multiplies an emissive map)."),
            |u| {
                let mut on = o.emissive.is_some();
                let changed = widgets::checkbox(u, &mut on).changed();
                if changed {
                    o.emissive = on.then_some(base.emissive);
                }
                changed
            },
        );
        if let Some(e) = &mut o.emissive {
            c |= widgets::color3_row(u, "   colour", e);
        }
        c |= optional_number(
            u,
            "Glow strength",
            "Emission multiplier; values above 1 bloom.",
            &mut o.emissive_strength,
            base.emissive_strength,
            0.0..=100.0,
        );
        c |= optional_number(
            u,
            "Normal strength",
            "Strength of the normal map's bumps (0 = flat).",
            &mut o.normal_scale,
            base.normal_scale,
            0.0..=4.0,
        );
        c |= optional_number(
            u,
            "Occlusion",
            "How much the occlusion map darkens crevices.",
            &mut o.occlusion_strength,
            base.occlusion_strength,
            0.0..=1.0,
        );
        c |= row_with_tip(
            u,
            "UV transform",
            Some("Replaces the texture tiling, offset and rotation."),
            |u| {
                let mut on = o.uv_transform.is_some();
                let changed = widgets::checkbox(u, &mut on).changed();
                if changed {
                    o.uv_transform = on.then_some(base.uv_transform);
                }
                changed
            },
        );
        if let Some(t) = &mut o.uv_transform {
            c |= uv_rows(u, t);
        }
    });
    c
}

fn vec2_row(u: &mut Ui, label: &str, v: &mut Vec2, speed: f64) -> bool {
    row(u, label, |u| {
        let a = widgets::drag_f32(u, &mut v.x, speed, -1000.0..=1000.0).changed();
        let b = widgets::drag_f32(u, &mut v.y, speed, -1000.0..=1000.0).changed();
        a || b
    })
}

fn uv_rows(u: &mut Ui, t: &mut UvTransform) -> bool {
    let mut c = vec2_row(u, "   tiling", &mut t.scale, 0.01);
    c |= vec2_row(u, "   offset", &mut t.offset, 0.01);
    c |= row(u, "   rotation", |u| {
        widgets::drag_f32(u, &mut t.rotation, 0.5, -360.0..=360.0).changed()
    });
    c
}

/// The texture atlas rows: cells across and down, and the margin around each cell.
fn atlas_rows(u: &mut Ui, a: &mut TextureAtlas) -> bool {
    let mut c = row_with_tip(
        u,
        "Atlas columns",
        Some(
            "The textures are an atlas of this many equal cells across; mesh UVs pick a cell by their whole part (column × 1024) and repeat within it. 0 = no atlas.",
        ),
        |u| widgets::number(u, egui::DragValue::new(&mut a.columns).range(0..=64)).changed(),
    );
    u.add_enabled_ui(a.columns > 0, |u| {
        c |= row_with_tip(
            u,
            "Atlas rows",
            Some("Cells down the atlas (a UV's row × 1024 picks one)."),
            |u| widgets::number(u, egui::DragValue::new(&mut a.rows).range(0..=64)).changed(),
        );
        c |= row_with_tip(
            u,
            "Atlas inset",
            Some("The margin around each cell's texture, as a fraction of the cell: 32-pixel cells holding 16-pixel textures have 0.25."),
            |u| widgets::drag_f32(u, &mut a.inset, 0.005, 0.0..=0.49).changed(),
        );
    });
    c
}

/// Transparency mode (and cutoff) rows.
fn alpha_rows(u: &mut Ui, salt: u64, m: &mut Material) -> bool {
    let mut c = false;
    let names = ["Opaque", "Cutout (alpha test)", "Transparent (blend)"];
    let current = match m.alpha_mode {
        AlphaMode::Opaque => 0,
        AlphaMode::Mask(_) => 1,
        AlphaMode::Blend => 2,
    };
    let mut sel = current;
    if widgets::combo_row(u, "Transparency", ("alpha", salt), &mut sel, &names) && sel != current {
        m.alpha_mode = match sel {
            0 => AlphaMode::Opaque,
            1 => AlphaMode::Mask(AlphaMode::DEFAULT_CUTOFF),
            _ => AlphaMode::Blend,
        };
        c = true;
    }
    if let AlphaMode::Mask(cutoff) = &mut m.alpha_mode {
        c |= widgets::slider_row(u, "Alpha cutoff", cutoff, 0.0..=1.0);
    }
    c
}

/// The full material editor (inline materials and material assets). `salt` keeps widget
/// ids apart (an entity id, or a hash of the asset path).
pub fn material_fields(u: &mut Ui, salt: u64, m: &mut Material, ctx: &mut FieldCtx<'_>) -> bool {
    let mut c = false;
    c |= widgets::color4_row(u, "Base color", &mut m.base_color);
    c |= row_with_tip(
        u,
        "Metallic",
        Some("0 = plastic, wood, stone… 1 = bare metal."),
        |u| {
            u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
            widgets::add_slider(
                u,
                widgets::slider(&mut m.metallic, 0.0..=1.0).max_decimals(2),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Roughness",
        Some("0 = mirror-smooth, 1 = fully matte."),
        |u| {
            u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
            widgets::add_slider(
                u,
                widgets::slider(&mut m.roughness, 0.0..=1.0).max_decimals(2),
            )
            .changed()
        },
    );
    c |= widgets::color3_row(u, "Emissive", &mut m.emissive);
    c |= row_with_tip(
        u,
        "Glow strength",
        Some("Values above 1 glow and bloom."),
        |u| widgets::drag_f32(u, &mut m.emissive_strength, 0.05, 0.0..=1000.0).changed(),
    );
    let tex = |u: &mut Ui,
               label: &str,
               tip: &str,
               slot: &mut Option<String>,
               key: &str,
               ctx: &mut FieldCtx<'_>| {
        row_with_tip(u, label, Some(tip), |u| {
            reflect::asset_field(u, (key, salt), slot, &[".png", ".jpg", ".jpeg"], ctx)
        })
    };
    egui::CollapsingHeader::new(
        RichText::new(format!("{}  Textures", icons::IMAGE)).color(PALETTE.text_dim),
    )
    .id_salt(("textures", salt))
    .default_open(m.base_color_texture.is_some() || m.normal_texture.is_some())
    .show(u, |u| {
        c |= tex(
            u,
            "Base color",
            "Albedo (sRGB). Multiplied by Base color.",
            &mut m.base_color_texture,
            "t_base",
            ctx,
        );
        let had_mr = m.metallic_roughness_texture.is_some();
        let mr_changed = tex(
            u,
            "Metal / rough",
            "glTF layout: roughness in G, metallic in B (linear). The Metallic and Roughness values above multiply the texture.",
            &mut m.metallic_roughness_texture,
            "t_mr",
            ctx,
        );
        if mr_changed && !had_mr && m.metallic_roughness_texture.is_some() {
            // Factors multiply the texture (glTF): start at 1 so the map
            // shows as authored instead of being scaled to nothing.
            m.metallic = 1.0;
            m.roughness = 1.0;
        }
        c |= mr_changed;
        if m.metallic_roughness_texture.is_some() && (m.metallic < 0.999 || m.roughness < 0.999) {
            widgets::hint(u, "Metallic and Roughness multiply this texture; set both to 1 to use the map as authored.");
        }
        c |= tex(
            u,
            "Normal",
            "Tangent-space normal map (OpenGL convention, linear).",
            &mut m.normal_texture,
            "t_n",
            ctx,
        );
        if m.normal_texture.is_some() {
            c |= widgets::slider_row(u, "Normal strength", &mut m.normal_scale, 0.0..=4.0);
        }
        c |= tex(
            u,
            "Occlusion",
            "Ambient occlusion in R (linear).",
            &mut m.occlusion_texture,
            "t_ao",
            ctx,
        );
        if m.occlusion_texture.is_some() {
            c |= widgets::slider_row(u, "Occlusion strength", &mut m.occlusion_strength, 0.0..=1.0);
        }
        c |= tex(
            u,
            "Emissive",
            "Emission colour (sRGB). Multiplied by Emissive.",
            &mut m.emissive_texture,
            "t_e",
            ctx,
        );
        c |= uv_rows(u, &mut m.uv_transform);
        // Atlases are for script-built meshes (voxel faces); the Simple view leaves them
        // out until one is set.
        if super::simple_mode::show_advanced(u, m.atlas.is_off()) {
            c |= atlas_rows(u, &mut m.atlas);
        }
        c |= super::render_tools::sampler_rows(u, salt, m);
        c |= super::render_tools::slot_sampler_rows(u, salt, m);
    });
    c |= widgets::bool_row(u, "Double sided", &mut m.double_sided);
    c |= alpha_rows(u, salt, m);
    if !matches!(m.alpha_mode, AlphaMode::Opaque)
        && m.base_color.w >= 0.999
        && m.base_color_texture.is_none()
    {
        widgets::hint(
            u,
            "Lower the alpha of Base color to make the surface see-through.",
        );
    }
    // Clearcoat, sheen and toon shading are for look-development; the
    // Simple view leaves them out until one is used.
    if super::simple_mode::show_advanced(u, m.layers == Default::default()) {
        c |= super::inspector_render::layers_ui(u, salt, &mut m.layers);
    }
    if super::simple_mode::show_advanced(u, m.stylized == Default::default()) {
        c |= super::inspector_render::stylized_ui(u, salt, &mut m.stylized);
    }
    c
}

// ---------------------------------------------------------------- material assets

/// The material asset shown in the inspector and its unsaved edits.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialAssetEdit {
    /// The `.material.ron` path.
    pub path: String,
    /// The entity selection when the asset was opened: selecting something else returns the
    /// inspector to entities.
    pub selection: Vec<EntityId>,
    /// The values being edited.
    pub material: Option<Material>,
    /// Modification time of the file the values were read from.
    pub modified: Option<SystemTime>,
    /// Edits not written yet (written when the interaction ends).
    pub pending: bool,
    /// The last load or save error.
    pub error: Option<String>,
    /// For a material instance: the values when it was read or last saved (what an edit
    /// is compared with to find the fields it overrides), the files of its parents with
    /// their modification times (it reloads when one changes), and why its parents could
    /// not be applied.
    pub instance: Option<InstanceState>,
}

/// What the asset editor keeps about a material instance.
#[derive(Debug, Clone, PartialEq)]
pub struct InstanceState {
    /// The shown values when read or last saved.
    pub baseline: Material,
    /// The parents' files and their modification times.
    pub parents: Vec<(String, Option<SystemTime>)>,
    /// Why the parents were not applied.
    pub warning: Option<String>,
}

impl MaterialAssetEdit {
    /// Opens `path` for editing with the current entity selection.
    pub fn new(path: &str, selection: &[EntityId]) -> Self {
        Self {
            path: path.to_string(),
            selection: selection.to_vec(),
            material: None,
            modified: None,
            pending: false,
            error: None,
            instance: None,
        }
    }

    /// The unsaved values renderers should show while an edit is pending (a colour or
    /// slider being dragged is written when it is let go): the normalized path and the
    /// values as shown, which already include an instance's parents.
    pub fn draft(&self) -> Option<(String, Material)> {
        if !self.pending {
            return None;
        }
        let mut m = self.material.clone()?;
        m.parent = None;
        m.overrides.clear();
        let path = lookdev::material_path(&self.path).ok()?;
        Some((path, m))
    }

    /// Whether the asset editor still applies (the entity selection did not change).
    pub fn still_current(&self, selection: &[EntityId]) -> bool {
        self.selection == selection
    }

    /// Reads the file when it is not loaded or changed on disk (and nothing is pending).
    pub fn sync(&mut self, core: &EditorCore) {
        if self.pending {
            return;
        }
        let modified = core.assets.modified(&self.path);
        let parents_fresh = self
            .instance
            .as_ref()
            .is_none_or(|i| i.parents.iter().all(|(f, t)| core.assets.modified(f) == *t));
        if self.material.is_some() && modified == self.modified && parents_fresh {
            return;
        }
        // Instances show their values with the parents applied.
        match core.load_material(&self.path) {
            Ok(loaded) => {
                self.instance = loaded.own.parent.is_some().then(|| InstanceState {
                    baseline: loaded.material.clone(),
                    parents: loaded.files[1..]
                        .iter()
                        .map(|f| (f.clone(), core.assets.modified(f)))
                        .collect(),
                    warning: loaded.warning.clone(),
                });
                self.material = Some(loaded.material);
                self.error = None;
            }
            Err(e) => {
                self.material = None;
                self.instance = None;
                self.error = Some(e.to_string());
            }
        }
        self.modified = modified;
    }

    /// Marks the fields edited since the last read or save as overridden (instances).
    fn mark_overrides(&mut self) {
        if let (Some(m), Some(inst)) = (&mut self.material, &self.instance) {
            for f in material_instance::changed_fields(&inst.baseline, m) {
                m.overrides.insert(f);
            }
        }
    }

    /// The fields an instance sets itself as shown: the stored overrides and every field
    /// edited since the last save.
    pub fn overrides_shown(&self) -> BTreeSet<String> {
        let (Some(m), Some(inst)) = (&self.material, &self.instance) else {
            return BTreeSet::new();
        };
        let mut shown = m.overrides.clone();
        shown.extend(material_instance::changed_fields(&inst.baseline, m));
        shown
    }

    /// Makes an instance set `field` itself (with the value it shows now).
    pub fn set_override(&mut self, field: &str) {
        if self.instance.is_some()
            && let Some(m) = &mut self.material
        {
            m.overrides.insert(field.to_string());
            self.pending = true;
        }
    }

    /// Makes an instance inherit `field` from its parent again (every field when empty):
    /// the shown values take the parent's, edits not saved yet to other fields stay
    /// overridden. Returns false when it is not an instance or its parent cannot be read.
    pub fn reset_override(&mut self, core: &EditorCore, field: &str) -> bool {
        let (Some(inst), Some(m)) = (&self.instance, &mut self.material) else {
            return false;
        };
        let Some(parent) = m.parent.clone() else {
            return false;
        };
        let Ok(p) = core.load_material(&parent) else {
            return false;
        };
        let mut own = m.clone();
        own.overrides
            .extend(material_instance::changed_fields(&inst.baseline, m));
        if field.is_empty() {
            own.overrides.clear();
        } else {
            let stored = own.clone();
            material_instance::remove_override(&mut own.overrides, &stored, field);
        }
        let resolved = material_instance::apply_overrides(&p.material, &own);
        *m = resolved.clone();
        if let Some(inst) = &mut self.instance {
            inst.baseline = resolved;
        }
        self.pending = true;
        true
    }

    /// The material JSON a save writes (overrides marked, listed explicitly so the write
    /// does not take every field of the patch for an override); clears `pending`. `None`
    /// when nothing is pending.
    fn save_patch(&mut self) -> Option<Result<serde_json::Value, String>> {
        if !self.pending {
            return None;
        }
        self.pending = false;
        self.mark_overrides();
        let m = self.material.as_ref()?;
        Some(
            serde_json::to_value(m)
                .map_err(|e| e.to_string())
                .map(|mut value| {
                    if let serde_json::Value::Object(map) = &mut value {
                        map.insert("overrides".into(), serde_json::json!(m.overrides));
                    }
                    value
                }),
        )
    }

    /// Writes pending edits. Returns the error message when saving failed.
    pub fn save(&mut self, core: &mut EditorCore) -> Result<(), String> {
        let value = match self.save_patch() {
            None => return Ok(()),
            Some(v) => v?,
        };
        match core.write_material(&self.path, value) {
            Ok(saved) => {
                if let Some(inst) = &mut self.instance {
                    inst.baseline = saved.clone();
                }
                self.material = Some(saved);
                self.modified = core.assets.modified(&self.path);
                self.error = None;
                Ok(())
            }
            Err(e) => {
                let msg = e.to_string();
                self.error = Some(msg.clone());
                Err(msg)
            }
        }
    }
}

fn path_salt(path: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    h.finish() | (1 << 63)
}

/// The compiled declarations of `m`'s custom shader, when it has one that compiles.
fn shader_info(u: &Ui, core: &EditorCore, m: &Material) -> Option<CustomShaderInfo> {
    let reference = m.shader.as_deref().filter(|s| !s.is_empty())?;
    super::shader_ui::shader_status(u, core.assets.as_ref(), reference).ok()
}

/// The inspector for a material asset: preview sphere and editable values, saved when an
/// interaction ends (a drag released, a text field left). A material instance lists the
/// parameters of the material it comes from, each with an override checkbox and a reset
/// arrow; a parent material also edits the parameters it exposes to its instances.
pub fn asset_inspector(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    // Inset like the entity inspector's cards, so labels never sit on (and get clipped
    // by) the panel's edge.
    egui::Frame::NONE
        .inner_margin(ASSET_INSPECTOR_MARGIN)
        .show(u, |u| asset_inspector_body(u, core, ui));
}

/// The inner margin of the material and texture asset inspectors: the entity inspector's
/// card inset, so their labels line up with it instead of touching the panel's edge.
pub const ASSET_INSPECTOR_MARGIN: egui::Margin = egui::Margin {
    left: 8,
    right: 6,
    top: 2,
    bottom: 0,
};

fn asset_inspector_body(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let Some(mut edit) = ui.material_asset.take() else {
        return;
    };
    edit.sync(core);
    let mut make_instance = false;
    u.horizontal(|u| {
        // Buttons first (right to left), so a long path is cut instead of covering them.
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if widgets::icon_button(u, icons::X, "Close the material").clicked() {
                // Unsaved edits are written before the editor closes.
                if let Err(e) = edit.save(core) {
                    ui.error(format!("{}: {e}", edit.path));
                }
                edit.selection.clear();
                edit.path.clear();
            }
            if widgets::icon_button(u, icons::FOLDER_OPEN, "Show in Assets").clicked() {
                super::assets::reveal(ui, &edit.path);
            }
            u.with_layout(egui::Layout::left_to_right(egui::Align::Center), |u| {
                u.add(
                    egui::Label::new(
                        RichText::new(format!("{}  {}", icons::PALETTE, edit.path))
                            .strong()
                            .color(PALETTE.text),
                    )
                    .truncate(),
                )
                .on_hover_text(edit.path.clone());
            });
        });
    });
    if edit.path.is_empty() {
        return;
    }
    u.horizontal(|u| {
        if u.button(format!("{}  Create material instance", icons::LINK))
            .on_hover_text("A new material that inherits every value from this one until you change it on the instance: retune this material and every instance follows (Unreal's material instances)")
            .clicked()
        {
            make_instance = true;
        }
    });
    u.separator();
    let side = (u.available_width() - 16.0).clamp(96.0, INSPECTOR_SIZE as f32);
    u.vertical_centered(
        |u| match ui.previews.request(core, &edit.path, INSPECTOR_SIZE) {
            Some(tex) => {
                u.image((tex, egui::vec2(side, side)));
            }
            None => {
                let (rect, _) = u.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
                u.painter().rect_filled(rect, 6.0, PALETTE.bg_raised);
                let text = ui
                    .previews
                    .error(&edit.path, INSPECTOR_SIZE)
                    .map_or("Rendering preview…".to_string(), |e| {
                        format!("No preview: {e}")
                    });
                u.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    text,
                    egui::FontId::proportional(12.0),
                    PALETTE.text_faint,
                );
            }
        },
    );
    u.vertical_centered(|u| super::assets::preview_lighting_button(u, core, ui));
    if let Some(e) = &edit.error {
        u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
    }
    let files = ui.assets.files.clone();
    let mut no_drag = None;
    let mut ctx = FieldCtx {
        files: &files,
        dragging_asset: &mut ui.dragging_asset,
        dragging_entities: &mut no_drag,
        entities: &[],
    };
    let salt = path_salt(&edit.path);
    let assets = core.assets.clone();
    let mut copy = None;
    let mut open_parent = None;
    let mut reset_all = false;
    let shown = edit.overrides_shown();
    if let Some(inst) = &edit.instance
        && let Some(parent) = edit.material.as_ref().and_then(|m| m.parent.clone())
    {
        u.horizontal(|u| {
            u.label(
                RichText::new(format!("{}  Instance of", icons::LINK)).color(PALETTE.text_dim),
            );
            if u.link(parent.rsplit('/').next().unwrap_or(&parent))
                .on_hover_text(format!("{parent}\n\nOpen the parent material: every parameter this instance does not override comes from it"))
                .clicked()
            {
                open_parent = Some(parent.clone());
            }
            if !shown.is_empty()
                && u.small_button(format!("{}  Reset all", icons::ARROW_COUNTER_CLOCKWISE))
                    .on_hover_text("Inherit every value from the parent again")
                    .clicked()
            {
                reset_all = true;
            }
        });
        if let Some(w) = &inst.warning {
            u.label(RichText::new(format!("{}  {w}", icons::WARNING)).color(PALETTE.warning));
        }
    }
    let shader = edit.material.as_ref().and_then(|m| shader_info(u, core, m));
    let is_instance = edit.instance.is_some();
    let mut outcome = super::material_params::ParamsOutcome::default();
    if let Some(m) = &mut edit.material {
        egui::ScrollArea::vertical()
            .id_salt("material_asset_fields")
            .auto_shrink([false, false])
            .show(u, |u| {
                if is_instance {
                    widgets::hint(
                        u,
                        "Tick a parameter (or change it) to set it on this instance; the others follow the parent.",
                    );
                    let list = super::material_params::parameter_list(m, shader.as_ref());
                    outcome = super::material_params::parameter_rows(
                        u,
                        salt,
                        m,
                        &list,
                        true,
                        &shown,
                        &mut ctx,
                        shader.as_ref(),
                    );
                    egui::CollapsingHeader::new(
                        RichText::new(format!("{}  All fields", icons::SLIDERS_HORIZONTAL))
                            .color(PALETTE.text_dim),
                    )
                    .id_salt(("instance_all_fields", salt))
                    .default_open(false)
                    .show(u, |u| {
                        widgets::hint(
                            u,
                            "Every field of the material; a field changed here is overridden on this instance.",
                        );
                        if material_fields(u, salt, m, &mut ctx) {
                            outcome.changed = true;
                        }
                        if super::shader_ui::shader_section(
                            u,
                            assets.as_ref(),
                            salt,
                            m,
                            &mut ctx,
                            &mut copy,
                        ) {
                            outcome.changed = true;
                        }
                    });
                } else {
                    if material_fields(u, salt, m, &mut ctx) {
                        outcome.changed = true;
                    }
                    if super::shader_ui::shader_section(
                        u,
                        assets.as_ref(),
                        salt,
                        m,
                        &mut ctx,
                        &mut copy,
                    ) {
                        outcome.changed = true;
                    }
                    if super::material_params::exposed_editor(u, salt, m, shader.as_ref()) {
                        outcome.changed = true;
                    }
                }
                let users = core.material_users(&edit.path);
                u.add_space(6.0);
                widgets::hint(
                    u,
                    &match users {
                        0 => "No entity in this scene uses this material.".to_string(),
                        1 => "1 entity in this scene uses this material.".to_string(),
                        n => format!("{n} entities in this scene use this material."),
                    },
                );
            });
    }
    if outcome.changed {
        edit.pending = true;
    }
    if let Some(f) = &outcome.override_on {
        edit.set_override(f);
    }
    if let Some(f) = &outcome.reset {
        edit.reset_override(core, f);
    }
    if reset_all {
        edit.reset_override(core, "");
    }
    if let Some(preset) = copy {
        match super::shader_ui::apply_copy(core, &preset) {
            Ok(path) => {
                if let Some(m) = &mut edit.material {
                    m.shader = Some(path.clone());
                    edit.pending = true;
                }
                ui.status(format!("Created {path}"));
            }
            Err(e) => ui.error(e),
        }
    }
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    // Until it is written, the inspector preview shows the edit as it happens (the
    // viewport takes the same draft from `MaterialAssetEdit::draft`).
    if !(edit.pending && idle) {
        let draft = edit.draft();
        ui.previews
            .set_draft(&edit.path, draft.as_ref().map(|(_, m)| m));
    }
    if edit.pending && idle {
        let path = edit.path.clone();
        match edit.save(core) {
            Ok(()) => {
                ui.previews.set_draft(&path, None);
                ui.previews.invalidate(&path);
                u.ctx().request_repaint();
                ui.status(format!("Saved {path}"));
            }
            Err(e) => ui.error(format!("{path}: {e}")),
        }
    }
    if let Some(parent) = open_parent {
        ui.previews.set_draft(&edit.path, None);
        if let Err(e) = edit.save(core) {
            ui.error(format!("{}: {e}", edit.path));
        }
        ui.assets.selected = Some(parent.clone());
        edit = MaterialAssetEdit::new(&parent, core.selection.ids());
    }
    let path = edit.path.clone();
    ui.material_asset = Some(edit);
    if make_instance {
        super::assets::create_material_instance(core, ui, &path);
    }
}

// ---------------------------------------------------------------- inline asset editing

/// Material assets edited inline in entity inspectors (by path), kept in egui's memory
/// between frames: the entity inspector draws from a shared borrow of the editor and
/// hands the writes back as [`MaterialRequest::WriteAsset`].
#[derive(Clone, Debug, Default)]
pub struct InlineMaterials(pub std::collections::BTreeMap<String, MaterialAssetEdit>);

fn inline_id() -> egui::Id {
    egui::Id::unique("ember_inline_material_edits")
}

/// The unsaved values of materials being edited inline (a slider being dragged): what
/// renderers show until the edit is written.
pub fn inline_drafts(ctx: &egui::Context) -> Vec<(String, Material)> {
    ctx.data(|d| {
        d.get_temp::<InlineMaterials>(inline_id())
            .map(|m| m.0.values().filter_map(MaterialAssetEdit::draft).collect())
            .unwrap_or_default()
    })
}

/// A shared material asset (slot, material asset or the model's remap) edited from the
/// entity's inspector: who else uses it, "Make instance for this object", and its
/// parameters (with override checkboxes when it is an instance).
#[allow(clippy::too_many_arguments)]
fn inline_asset_editor(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    primitive: usize,
    e: &EffectiveMaterial,
    ctx: &mut FieldCtx<'_>,
    requests: &mut Vec<MaterialRequest>,
) {
    let path = e.label.clone();
    let mut edit = u
        .ctx()
        .data_mut(|d| {
            d.get_temp_mut_or_default::<InlineMaterials>(inline_id())
                .0
                .remove(&path)
        })
        .unwrap_or_else(|| MaterialAssetEdit::new(&path, &[]));
    edit.sync(core);
    let users = core.material_users(&path);
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    let mut note = match users {
        0 => format!("{name} is a shared material asset: changes here apply wherever it is used"),
        1 => format!(
            "Only this object in this scene uses {name}; changes apply wherever else it is used"
        ),
        n => format!(
            "Editing the shared asset {name}, used by {n} objects in this scene: changes apply to all of them"
        ),
    };
    if e.source == MaterialSource::Remap {
        note.push_str(" and to every instance of this model");
    }
    note.push('.');
    let width = super::material_params::visible_width(u);
    u.scope(|u| {
        u.set_max_width(width);
        u.label(
            RichText::new(format!("{}  {note}", icons::INFO))
                .small()
                .color(PALETTE.text_dim),
        );
    });
    u.horizontal_wrapped(|u| {
        if u.button(format!("{}  Make instance for this object", icons::LINK))
            .on_hover_text(format!(
                "Create a material instance of {name} for this object only: it inherits everything from {name} until you change a parameter on it"
            ))
            .clicked()
        {
            requests.push(MaterialRequest::MakeInstance { id, primitive });
        }
        if u.button(format!("{}  Open", icons::PENCIL_SIMPLE))
            .on_hover_text(format!("Edit {path} in the inspector (double-click the material's name does the same)"))
            .clicked()
        {
            requests.push(MaterialRequest::EditAsset(path.clone()));
        }
    });
    if let Some(parent) = edit.material.as_ref().and_then(|m| m.parent.clone()) {
        u.label(
            RichText::new(format!(
                "{}  Instance of {}",
                icons::LINK,
                parent.rsplit('/').next().unwrap_or(&parent)
            ))
            .small()
            .color(PALETTE.text_faint),
        )
        .on_hover_text(parent);
    }
    if let Some(err) = &edit.error {
        u.label(RichText::new(format!("{}  {err}", icons::WARNING)).color(PALETTE.error));
    }
    let shader = edit.material.as_ref().and_then(|m| shader_info(u, core, m));
    let shown = edit.overrides_shown();
    let is_instance = edit.instance.is_some();
    let salt = path_salt(&path) ^ (id.0 << 8) ^ primitive as u64;
    let mut outcome = super::material_params::ParamsOutcome::default();
    if let Some(m) = &mut edit.material {
        let list = super::material_params::parameter_list(m, shader.as_ref());
        outcome = super::material_params::parameter_rows(
            u,
            salt,
            m,
            &list,
            is_instance,
            &shown,
            ctx,
            shader.as_ref(),
        );
    }
    if outcome.changed {
        edit.pending = true;
    }
    if let Some(f) = &outcome.override_on {
        edit.set_override(f);
    }
    if let Some(f) = &outcome.reset {
        edit.reset_override(core, f);
    }
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    if edit.pending && idle {
        match edit.save_patch() {
            Some(Ok(patch)) => requests.push(MaterialRequest::WriteAsset {
                path: path.clone(),
                patch: patch.to_string(),
            }),
            Some(Err(err)) => edit.error = Some(err),
            None => {}
        }
    }
    u.ctx().data_mut(|d| {
        let all = &mut d.get_temp_mut_or_default::<InlineMaterials>(inline_id()).0;
        // Bounded: entries of materials no longer shown are dropped when it fills up.
        if all.len() >= 32 {
            all.retain(|_, e| e.pending);
        }
        all.insert(path, edit);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inline_shader_row_stays_visible_next_to_a_material_asset() {
        // Regression: with a material asset the row was hidden although the runtime still
        // draws the asset with the inline shader when the asset has none.
        assert!(shader_row_visible(false, None));
        assert!(shader_row_visible(false, Some("builtin:toon")));
        assert!(!shader_row_visible(true, None));
        assert!(!shader_row_visible(true, Some("")));
        assert!(shader_row_visible(true, Some("builtin:toon")));

        let entry = |source, shader: Option<&str>| EffectiveMaterial {
            source,
            label: String::new(),
            material: Material::default(),
            base: Material {
                shader: shader.map(str::to_string),
                ..Material::default()
            },
            warning: None,
        };
        assert_eq!(
            inline_shader_hint(&[entry(MaterialSource::Inline, None)]),
            None
        );
        let used = inline_shader_hint(&[entry(MaterialSource::Asset, None)]).unwrap();
        assert!(used.contains("draws it"), "{used}");
        let ignored =
            inline_shader_hint(&[entry(MaterialSource::Asset, Some("shaders/wind.wgsl"))]).unwrap();
        assert!(ignored.contains("not used"), "{ignored}");
        let mixed = inline_shader_hint(&[
            entry(MaterialSource::Slot, Some("shaders/wind.wgsl")),
            entry(MaterialSource::Asset, None),
        ])
        .unwrap();
        assert!(mixed.contains("without a shader"), "{mixed}");

        // The runtime agrees: an asset without a shader takes the inline one.
        let inline = Material {
            shader: Some("builtin:toon".into()),
            ..Material::default()
        };
        let layered = lookdev::layer_material(&Material::default(), &inline, &Default::default());
        assert_eq!(layered.shader.as_deref(), Some("builtin:toon"));
        let own = Material {
            shader: Some("shaders/wind.wgsl".into()),
            ..Material::default()
        };
        let layered = lookdev::layer_material(&own, &inline, &Default::default());
        assert_eq!(layered.shader.as_deref(), Some("shaders/wind.wgsl"));
    }

    #[test]
    fn slot_rows_edit_by_material_and_keep_the_rest() {
        let info = ModelMaterials {
            names: vec!["a".into(), "b".into(), "lod".into()],
            materials: Vec::new(),
            // Node 0: `b` then `a` (reordered since the slots were written); node 1 has `lod`.
            nodes: vec![vec![Some(1), Some(0)], vec![Some(2)]],
            keys: vec!["a".into(), "b".into(), "lod".into()],
        };
        let mut mr = MeshRenderer {
            material_slots: vec![
                Some("a.material.ron".into()),
                None,
                Some("l.material.ron".into()),
            ],
            material_slot_names: vec!["a".into(), String::new(), "lod".into()],
            ..MeshRenderer::default()
        };
        assert_eq!(
            primitive_slots(&info, &mr, 0),
            [None, Some("a.material.ron".to_string())]
        );
        // Clearing `a` (an empty path clears too) and setting `b` leave the level's slot.
        apply_primitive_slots(
            &info,
            &mut mr,
            0,
            &[Some("b.material.ron".into()), Some(String::new())],
        );
        assert_eq!(
            primitive_slots(&info, &mr, 0),
            [Some("b.material.ron".to_string()), None]
        );
        assert!(mr.material_slots.contains(&Some("l.material.ron".into())));
        apply_primitive_slots(&info, &mut mr, 0, &[None, None]);
        assert_eq!(mr.material_slots.iter().flatten().count(), 1, "{mr:?}");
    }

    #[test]
    fn asset_editor_reads_saves_and_follows_the_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.create_material("m.material.ron", None, false).unwrap();
        let mut edit = MaterialAssetEdit::new("m.material.ron", &[]);
        edit.sync(&core);
        assert!(edit.error.is_none());
        edit.material.as_mut().unwrap().roughness = 0.25;
        edit.pending = true;
        edit.sync(&core);
        assert_eq!(
            edit.material.as_ref().unwrap().roughness,
            0.25,
            "pending edits are not replaced by the file"
        );
        edit.save(&mut core).unwrap();
        assert!(!edit.pending);
        assert_eq!(
            core.read_material("m.material.ron").unwrap().roughness,
            0.25
        );
        assert!(edit.still_current(&[]));
        assert!(!edit.still_current(&[EntityId(3)]));

        let mut missing = MaterialAssetEdit::new("gone.material.ron", &[]);
        missing.sync(&core);
        assert!(missing.material.is_none() && missing.error.is_some());
    }

    /// Draws `f` for a couple of frames (egui lays out on the first) and returns whether
    /// any frame reported a change.
    fn frames(mut f: impl FnMut(&mut Ui, &mut FieldCtx<'_>) -> bool) -> bool {
        let ctx = egui::Context::default();
        let files: Vec<String> = Vec::new();
        let mut dragging = None;
        let mut dragging_entities = None;
        let mut changed = false;
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |root| {
                let mut fctx = FieldCtx {
                    files: &files,
                    dragging_asset: &mut dragging,
                    dragging_entities: &mut dragging_entities,
                    entities: &[],
                };
                changed |= f(root, &mut fctx);
            });
            out.textures_delta.clear();
        }
        changed
    }

    /// Showing values outside the widgets' ranges must not rewrite them (egui clamps by
    /// default and reports a change, which used to auto-save material files and add undo
    /// steps to entities just by selecting them).
    #[test]
    fn out_of_range_values_survive_being_shown() {
        let original = Material {
            metallic: 2.0,
            roughness: -0.5,
            emissive_strength: 5000.0,
            normal_scale: -1.0,
            occlusion_strength: 3.0,
            normal_texture: Some("n.png".into()),
            occlusion_texture: Some("o.png".into()),
            ..Material::default()
        };
        let mut m = original.clone();
        assert!(!frames(|u, ctx| material_fields(u, 7, &mut m, ctx)));
        assert_eq!(m, original);

        let mut o = MaterialOverrides {
            emissive_strength: Some(5000.0),
            roughness: Some(-2.0),
            ..MaterialOverrides::default()
        };
        let before = o;
        assert!(!frames(|u, _| overrides_section(u, 7, &mut o, &original)));
        assert_eq!(o, before);
    }

    /// Opening another material (or closing the editor) saves edits that were still
    /// waiting for the end of an interaction; each save is one undo step.
    #[test]
    fn pending_edits_are_drafts_for_renderers() {
        let mut edit = MaterialAssetEdit::new("./m/a.material.ron", &[]);
        assert!(edit.draft().is_none(), "nothing loaded");
        edit.material = Some(Material {
            parent: Some("m/p.material.ron".into()),
            overrides: ["roughness".to_string()].into(),
            roughness: 0.25,
            ..Material::default()
        });
        assert!(edit.draft().is_none(), "nothing pending");
        edit.pending = true;
        let (path, m) = edit.draft().unwrap();
        assert_eq!(path, "m/a.material.ron");
        // The shown values already include the parents.
        assert!(m.parent.is_none() && m.overrides.is_empty());
        assert_eq!(m.roughness, 0.25);
    }

    #[test]
    fn switching_materials_saves_pending_edits_as_undo_steps() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        core.create_material("a.material.ron", None, false).unwrap();
        core.create_material("b.material.ron", None, false).unwrap();
        let undo_len = core.history.undo_len();
        open_asset(&mut core, &mut ui, "a.material.ron");
        let edit = ui.material_asset.as_mut().unwrap();
        edit.sync(&core);
        edit.material.as_mut().unwrap().roughness = 0.125;
        edit.pending = true;
        open_asset(&mut core, &mut ui, "b.material.ron");
        assert_eq!(
            core.read_material("a.material.ron").unwrap().roughness,
            0.125
        );
        assert_eq!(ui.material_asset.as_ref().unwrap().path, "b.material.ron");
        assert_eq!(core.history.undo_len(), undo_len + 1);
        // Closing with nothing pending writes nothing.
        close_asset(&mut core, &mut ui);
        assert!(ui.material_asset.is_none());
        assert_eq!(core.history.undo_len(), undo_len + 1);
        // Undo restores the file.
        core.undo().unwrap();
        assert_eq!(
            core.read_material("a.material.ron").unwrap().roughness,
            Material::default().roughness
        );
    }

    #[test]
    fn every_source_has_a_label() {
        for s in [
            MaterialSource::Slot,
            MaterialSource::Asset,
            MaterialSource::Inline,
            MaterialSource::Model,
        ] {
            assert!(!source_label(s).is_empty());
        }
    }

    /// The instance editor's checkboxes and reset arrows: ticking overrides a parameter
    /// with its current value, editing overrides it too, unticking inherits it again.
    #[test]
    fn instance_parameters_override_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let master = core
            .create_material(
                "m/rock.material.ron",
                Some(serde_json::json!({"roughness": 0.8})),
                false,
            )
            .unwrap();
        let inst = core.create_material_instance(&master, None).unwrap();
        let mut edit = MaterialAssetEdit::new(&inst, &[]);
        edit.sync(&core);
        assert!(edit.overrides_shown().is_empty());
        edit.set_override("roughness");
        assert!(edit.pending);
        edit.save(&mut core).unwrap();
        assert!(
            core.read_material(&inst)
                .unwrap()
                .overrides
                .contains("roughness")
        );
        // An edit overrides what it changes.
        edit.material.as_mut().unwrap().metallic = 1.0;
        edit.pending = true;
        assert!(edit.overrides_shown().contains("metallic"));
        edit.save(&mut core).unwrap();
        // Retuning the parent: inherited values follow, overridden ones stay.
        core.write_material(
            &master,
            serde_json::json!({"roughness": 0.3, "metallic": 0.0, "emissive_strength": 7.0}),
        )
        .unwrap();
        edit.sync(&core);
        let m = edit.material.clone().unwrap();
        assert_eq!(
            (m.roughness, m.metallic, m.emissive_strength),
            (0.8, 1.0, 7.0)
        );
        // Reset one: the parent's value at once, saved without it.
        assert!(edit.reset_override(&core, "metallic"));
        assert_eq!(edit.material.as_ref().unwrap().metallic, 0.0);
        edit.save(&mut core).unwrap();
        let own = core.read_material(&inst).unwrap();
        assert_eq!(own.overrides, ["roughness".to_string()].into());
        // Reset all.
        assert!(edit.reset_override(&core, ""));
        edit.save(&mut core).unwrap();
        assert!(core.read_material(&inst).unwrap().overrides.is_empty());
        assert_eq!(core.load_material(&inst).unwrap().material.roughness, 0.3);
        // A plain material has nothing to reset.
        let mut plain = MaterialAssetEdit::new(&master, &[]);
        plain.sync(&core);
        assert!(!plain.reset_override(&core, "roughness"));
        plain.set_override("roughness");
        assert!(!plain.pending);
    }

    /// Regression (round-2 test): an imported model's material showed greyed out in the
    /// entity inspector, so an artist concluded it could not be edited there. The shared
    /// asset is edited inline, with who else uses it, and "Make instance for this object"
    /// gives the object its own instance.
    #[test]
    fn imported_materials_are_edited_from_the_entity() {
        use crate::gui::harness::Harness;
        let mut h = Harness::new();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb");
        let options = crate::core::ImportOptions {
            extract_materials: true,
            ..crate::core::ImportOptions::default()
        };
        let r = h.core.import_files(&[src], &options).unwrap();
        let material = r.materials[0].clone();
        h.core.import_model(&r.imported[0], None, None).unwrap();
        let mesh = h
            .core
            .active_world()
            .entities()
            .into_iter()
            .find(|e| {
                h.core
                    .active_world()
                    .get::<MeshRenderer>(*e)
                    .is_some_and(|m| matches!(m.mesh, MeshSource::Gltf { .. }))
            })
            .unwrap();
        h.core.selection.set(Some(mesh));
        for _ in 0..3 {
            h.idle();
        }
        assert!(
            !h.texts_containing("wherever").is_empty(),
            "{:?}",
            h.texts().iter().map(|t| &t.0).collect::<Vec<_>>()
        );
        // Its parameters are listed (editable, not greyed values).
        assert!(h.find("Roughness").is_some());
        let button = h
            .find_containing("Make instance for this object")
            .expect("the button");
        h.click(button.center());
        h.idle();
        let eff = h.core.effective_materials(mesh).unwrap();
        assert_ne!(eff[0].label, material, "{:?}", h.ui.status);
        let own = h.core.read_material(&eff[0].label).unwrap();
        assert_eq!(own.parent.as_deref(), Some(material.as_str()));
        for _ in 0..3 {
            h.idle();
        }
        // The instance shows override checkboxes: its header names its parent.
        assert!(!h.texts_containing("Instance of").is_empty());
    }
}
