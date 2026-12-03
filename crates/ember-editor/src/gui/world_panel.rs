//! Scene Settings: sky and image-based lighting, exposure and tonemapping,
//! post-processing, shadows and physics — everything that belongs to the
//! scene rather than to an entity.
//!
//! The well-known settings get dedicated widgets with explanations; any
//! setting added to the engine later appears automatically through the
//! JSON reflection, so this panel never falls behind the renderer.

use egui::{RichText, Ui};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::scene::{SceneSettings, Tonemapping};
use serde_json::Value as Json;

use super::icons;
use super::reflect::{self, FieldCtx};
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::EditorCore;

fn section(
    u: &mut Ui,
    id: &str,
    icon: &str,
    title: &str,
    body: impl FnOnce(&mut Ui) -> bool,
) -> bool {
    let mut changed = false;
    let card = widgets::component_card(u, ("world", id), icon, title, false, false, |u| {
        changed = body(u);
        changed
    });
    let _ = card;
    u.add_space(4.0);
    changed
}

/// Draws the scene settings panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let playing = core.is_playing();
    let current = match &core.play {
        Some(p) => p.sim.state.settings.clone(),
        None => core.settings.clone(),
    };
    let mut s = current.clone();
    u.horizontal(|u| {
        u.label(RichText::new(icons::GLOBE_HEMISPHERE_WEST).color(PALETTE.text_dim));
        u.label(RichText::new(&core.scene_name).text_style(super::theme::heading_style()));
        u.label(
            RichText::new(&core.scene_path)
                .small()
                .color(PALETTE.text_faint),
        );
    });
    if playing {
        widgets::hint(
            u,
            "Playing: changes affect the running game only and are discarded on Stop.",
        );
    }
    u.add_space(4.0);
    let entities: Vec<(ember_runtime::core::EntityId, String)> = Vec::new();
    let mut ctx = FieldCtx {
        files: &ui.assets.files,
        dragging_asset: &mut ui.dragging_asset,
        dragging_entities: &mut ui.hierarchy.dragging,
        entities: &entities,
    };
    let mut extra_changed = false;
    let mut lighting_actions = Vec::new();
    let mut extra: Json = serde_json::to_value(&current.environment).unwrap_or(Json::Null);
    egui::ScrollArea::vertical().id_salt("world_scroll").auto_shrink([false, false]).show(u, |u| {
        let env = &mut s.environment;
        section(u, "sky", icons::SUN_HORIZON, "Sky & Ambient Light", |u| {
            let mut c = false;
            c |= row_with_tip(u, "Sky (HDRI)", Some("An equirectangular .hdr image used for the sky and image-based lighting. None = procedural sky."), |u| {
                reflect::asset_field(u, "hdri", &mut env.hdri, &[".hdr"], &mut ctx)
            });
            c |= row_with_tip(u, "Ambient intensity", Some("Strength of the light and reflections from the environment."), |u| {
                widgets::drag_f32(u, &mut env.ibl_intensity, 0.01, 0.0..=16.0).changed()
            });
            c |= row_with_tip(u, "Show sky", Some("Draw the environment as the background. Off: use the background colour."), |u| u.checkbox(&mut env.show_skybox, "").changed());
            if !env.show_skybox {
                c |= widgets::color3_row(u, "Background", &mut env.clear_color);
            }
            c
        });
        section(u, "camera", icons::CAMERA, "Exposure & Tone Mapping", |u| {
            let mut c = false;
            c |= super::light_units::exposure_row(u, env);
            let tms = [Tonemapping::Aces, Tonemapping::AgX, Tonemapping::None];
            let names = ["ACES (filmic)", "AgX (neutral)", "None (clamp)"];
            let mut idx = tms.iter().position(|t| *t == env.tonemapping).unwrap_or(0);
            if widgets::combo_row(u, "Tone mapper", "tonemap", &mut idx, &names) {
                env.tonemapping = tms[idx];
                c = true;
            }
            c
        });
        section(u, "bloom", icons::SPARKLE, "Bloom", |u| {
            let mut c = false;
            c |= widgets::bool_row(u, "Enabled", &mut env.bloom.enabled);
            if env.bloom.enabled {
                c |= row_with_tip(u, "Threshold", Some("Brightness above which pixels start to glow."), |u| {
                    widgets::drag_f32(u, &mut env.bloom.threshold, 0.01, 0.0..=100.0).changed()
                });
                c |= widgets::slider_row(u, "Intensity", &mut env.bloom.intensity, 0.0..=1.0);
            }
            c
        });
        section(u, "ssao", icons::CIRCLE_HALF, "Ambient Occlusion", |u| {
            let mut c = false;
            c |= widgets::bool_row(u, "Enabled", &mut env.ssao.enabled);
            if env.ssao.enabled {
                c |= row_with_tip(u, "Radius", Some("How far (in metres) occlusion reaches."), |u| {
                    widgets::drag_f32(u, &mut env.ssao.radius, 0.01, 0.01..=10.0).changed()
                });
                c |= widgets::slider_row(u, "Intensity", &mut env.ssao.intensity, 0.0..=4.0);
            }
            c
        });
        section(u, "shadows", icons::CIRCLE_HALF, "Shadows", |u| {
            let mut c = false;
            c |= widgets::bool_row(u, "Enabled", &mut env.shadows.enabled);
            if env.shadows.enabled {
                let mut cascades = env.shadows.cascades as usize - 1;
                if widgets::combo_row(u, "Cascades", "cascades", &mut cascades, &["1", "2", "3", "4"]) {
                    env.shadows.cascades = cascades as u32 + 1;
                    c = true;
                }
                let sizes = [512u32, 1024, 2048, 4096];
                let names = ["512", "1024", "2048", "4096"];
                let mut idx = sizes.iter().position(|x| *x == env.shadows.resolution).unwrap_or(2);
                if widgets::combo_row(u, "Resolution", "shadowres", &mut idx, &names) {
                    env.shadows.resolution = sizes[idx];
                    c = true;
                }
                c |= row_with_tip(u, "Distance", Some("Shadows are drawn up to this distance from the camera."), |u| {
                    widgets::drag_f32(u, &mut env.shadows.max_distance, 0.5, 1.0..=2000.0).changed()
                });
                c |= row_with_tip(u, "Softness", Some("PCF filter radius in shadow-map texels."), |u| {
                    widgets::drag_f32(u, &mut env.shadows.pcf_radius, 0.05, 0.0..=8.0).changed()
                });
            }
            c
        });
        lighting_sections(u, env, core, &mut lighting_actions);
        // Settings this panel does not know about yet (added by newer
        // engine versions) are edited generically.
        let known = ["hdri", "exposure_ev", "tonemapping", "ibl_intensity", "show_skybox", "clear_color", "bloom", "ssao", "shadows", "volumetric_fog", "ssr"];
        if let Json::Object(map) = &mut extra {
            let unknown: Vec<String> = map.keys().filter(|k| !known.contains(&k.as_str())).cloned().collect();
            if !unknown.is_empty() {
                section(u, "more", icons::SLIDERS, "More Rendering Settings", |u| {
                    for k in unknown {
                        if let Some(v) = map.get_mut(&k) {
                            extra_changed |= reflect::edit_value(u, "env", &k, v, &mut ctx);
                        }
                    }
                    extra_changed
                });
            }
        }
        section(u, "physics", icons::ATOM, "Physics", |u| {
            let mut c = widgets::vec3_row(u, "Gravity", &mut s.gravity, 0.05);
            if u.small_button("Earth gravity").clicked() {
                s.gravity = Vec3::new(0.0, -9.81, 0.0);
                c = true;
            }
            c
        });
    });

    for cmd in lighting_actions {
        super::commands::run(cmd, u.ctx(), core, ui);
    }
    let mut next = s;
    if extra_changed && let Json::Object(map) = &extra {
        // Merge the generically edited keys into the typed settings.
        if let Ok(mut env_json) = serde_json::to_value(&next.environment)
            && let Json::Object(env_map) = &mut env_json
        {
            for (k, v) in map {
                env_map.insert(k.clone(), v.clone());
            }
            match serde_json::from_value(env_json) {
                Ok(env) => next.environment = env,
                Err(e) => ui.error(format!("invalid setting: {e}")),
            }
        }
    }
    if next != current {
        apply(core, ui, next);
    }
    let idle =
        u.ctx().input(|i| !i.pointer.any_down()) && u.ctx().memory(|m| m.focused().is_none());
    if ui.inspector_world_editing && idle {
        core.end_edit();
        ui.inspector_world_editing = false;
    }
}

/// The lighting sections (see [`super::lighting_ui`]); their enable switches lead the
/// rows here.
fn lighting_sections(
    u: &mut Ui,
    env: &mut ember_runtime::core::scene::EnvironmentSettings,
    core: &EditorCore,
    actions: &mut Vec<super::commands::Command>,
) {
    use super::lighting_ui::{self as l, SectionInfo};
    let toggle = |u: &mut Ui, info: &SectionInfo, on: &mut bool| {
        row_with_tip(u, "Enabled", info.enable_tip, |u| {
            u.checkbox(on, "").changed()
        })
    };
    let info = l::VOLUMETRIC_FOG_SECTION;
    section(u, info.id, info.icon, info.title, |u| {
        let mut c = toggle(u, &info, &mut env.volumetric_fog.enabled);
        if env.volumetric_fog.enabled {
            c |= l::volumetric_fog_rows(u, &mut env.volumetric_fog);
        }
        c
    });
    let info = l::SSR_SECTION;
    section(u, info.id, info.icon, info.title, |u| {
        let mut c = toggle(u, &info, &mut env.ssr.enabled);
        if env.ssr.enabled {
            c |= l::ssr_rows(u, &mut env.ssr);
        }
        c
    });
    let info = l::BAKED_LIGHTING_SECTION;
    section(u, info.id, info.icon, info.title, |u| {
        l::baked_lighting_section(u, &core.world, core.irradiance_bake_state(), actions)
    });
}

fn apply(core: &mut EditorCore, ui: &mut UiState, next: SceneSettings) {
    match &mut core.play {
        Some(p) => p.sim.state.settings = next,
        None => {
            if !ui.inspector_world_editing {
                core.begin_edit("Scene settings");
                ui.inspector_world_editing = true;
            }
            core.settings = next;
            core.dirty = true;
        }
    }
}
