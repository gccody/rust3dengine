//! Inspector sections for the stylised and lens rendering features: a material's stylised
//! shading (toon bands, rim light, outline), a camera's depth of field, reflection probes
//! and post-process volumes with their color grading.
//!
//! These get hand-made rows instead of the generic JSON form because their values only make
//! sense with units, ranges and explanations (an f-number, a band count, a blend distance in
//! metres), and because two of them come with actions: a probe's *Bake* runs the editor
//! command shared with the menu and the palette, and a volume's grading can be loaded from or
//! saved to a `.grading.ron` profile. Those actions need the editor mutably, so the rows only
//! report them ([`GradingAction`], [`super::commands::Command`]) and the inspector runs them
//! after the edit. The small decisions (which preset a grading matches, where a profile is
//! saved by default, resolution choices) are plain functions with unit tests.

use egui::{RichText, Ui};
use ember_runtime::core::EntityId;
use ember_runtime::core::lookdev::ColorGradingSettings;
use ember_runtime::core::render_features::{
    DepthOfField, DofQuality, GRADING_PROFILE_EXTENSION, GradingField, GradingOverrides,
    GradingPreset, MAX_OUTLINE_WIDTH, MAX_TOON_BANDS, MAX_VOLUME_SIZE, MaterialLayers,
    PROBE_RESOLUTIONS, PostProcessVolume, ProbeUpdate, ReflectionProbe, StylizedShading,
    nearest_resolution,
};
use serde_json::Value as Json;

use super::commands::Command;
use super::icons;
use super::reflect::{self, FieldCtx};
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};

/// A grading profile operation asked for by a post-process volume's rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GradingAction {
    /// Load the profile at this project path into the volume.
    Load(String),
    /// Save the volume's grading as a profile at this project path.
    Save(String),
}

/// The preset whose grading equals `grading` exactly, as an index into
/// [`GradingPreset::ALL`]; `None` for a custom grading.
pub fn preset_index(grading: &ColorGradingSettings) -> Option<usize> {
    GradingPreset::ALL
        .iter()
        .position(|p| p.grading() == *grading)
}

/// The labels of the preset menu: every preset, then "Custom" (shown when the grading
/// matches none of them).
pub fn preset_options() -> Vec<&'static str> {
    GradingPreset::ALL
        .iter()
        .map(|p| p.label())
        .chain(std::iter::once("Custom"))
        .collect()
}

/// Where the profile of an entity named `name` is saved unless the user types another path:
/// `gradings/<name>.grading.ron`, with the name reduced to lowercase letters, digits, `-`
/// and `_` (anything else becomes `_`), or `grading` for an empty name.
pub fn default_profile_path(name: &str) -> String {
    let mut slug: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if slug.trim_matches('_').is_empty() {
        slug = "grading".to_string();
    }
    format!("gradings/{slug}{GRADING_PROFILE_EXTENSION}")
}

/// The index of `resolution` in [`PROBE_RESOLUTIONS`] (the nearest supported one).
pub fn resolution_index(resolution: u32) -> usize {
    let r = nearest_resolution(resolution);
    PROBE_RESOLUTIONS.iter().position(|x| *x == r).unwrap_or(0)
}

/// The labels of the probe resolution menu.
pub fn resolution_options() -> Vec<String> {
    PROBE_RESOLUTIONS
        .iter()
        .map(|r| format!("{r} × {r}"))
        .collect()
}

/// The hierarchy icon and colour of reflection probes and post-process
/// volumes (they used to share the generic entity icon with spot lights).
pub fn entity_icon(
    world: &ember_runtime::core::World,
    id: EntityId,
) -> Option<(&'static str, egui::Color32)> {
    if world.has::<ReflectionProbe>(id) {
        Some((icons::PLANET, egui::Color32::from_rgb(0x8c, 0xd8, 0xf0)))
    } else if world.has::<PostProcessVolume>(id) {
        Some((icons::FILM_STRIP, egui::Color32::from_rgb(0xe0, 0x9c, 0xf0)))
    } else {
        None
    }
}

/// A section heading inside a card.
fn heading(u: &mut Ui, icon: &str, text: &str) {
    u.add_space(4.0);
    u.label(RichText::new(format!("{icon}  {text}")).color(PALETTE.text_dim));
}

/// A slider row with a tooltip.
fn slider(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    row_with_tip(u, label, Some(tip), |u| {
        u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
        widgets::add_slider(u, widgets::slider(v, range).max_decimals(2)).changed()
    })
}

/// The stylised shading rows of a material, in a collapsible block (open when the material
/// uses any of it). Returns true when a value changed.
pub fn stylized_ui(u: &mut Ui, salt: u64, s: &mut StylizedShading) -> bool {
    let mut c = false;
    egui::CollapsingHeader::new(
        RichText::new(format!("{}  Stylized shading", icons::PAINT_BRUSH)).color(PALETTE.text_dim),
    )
    .id_salt(("stylized", salt))
    .default_open(s.is_active())
    .show(u, |u| {
        c |= row_with_tip(
            u,
            "Toon bands",
            Some("Cel shading: the light falls into this many flat bands. 0 = realistic shading."),
            |u| {
                widgets::number(u, egui::DragValue::new(&mut s.toon_bands).range(0..=MAX_TOON_BANDS))
                    .changed()
            },
        );
        // Rows that need a non-zero value above stay visible but disabled, so
        // the card never reflows under the cursor.
        let toon = s.toon_bands > 0;
        u.add_enabled_ui(toon, |u| {
            c |= slider(
                u,
                "Band softness",
                "0 = hard band edges, 1 = smooth gradients between bands.",
                &mut s.band_smoothness,
                0.0..=1.0,
            );
            c |= row_with_tip(
                u,
                "Highlight",
                Some("Strength of the hard toon specular highlight (0 = none)."),
                |u| widgets::drag_f32(u, &mut s.toon_specular, 0.02, 0.0..=16.0).changed(),
            );
        });
        c |= row_with_tip(
            u,
            "Rim light",
            Some("Strength of the light along the silhouette (0 = off)."),
            |u| widgets::drag_f32(u, &mut s.rim_strength, 0.02, 0.0..=64.0).changed(),
        );
        let rim = s.rim_strength > 0.0;
        u.add_enabled_ui(rim, |u| {
            c |= widgets::color3_row(u, "Rim color", &mut s.rim_color);
            c |= row_with_tip(
                u,
                "Rim falloff",
                Some("Higher values keep the rim thinner, closer to the silhouette."),
                |u| widgets::drag_f32(u, &mut s.rim_power, 0.05, 0.1..=64.0).changed(),
            );
        });
        c |= row_with_tip(
            u,
            "Outline",
            Some("Outline width in pixels (0 = none). Drawn around every surface: closed opaque meshes get an inverted hull, open, cutout and transparent ones a screen-space outline."),
            |u| widgets::drag_f32(u, &mut s.outline_width, 0.1, 0.0..=MAX_OUTLINE_WIDTH).changed(),
        );
        let outline = s.outline_width > 0.0;
        u.add_enabled_ui(outline, |u| {
            c |= widgets::color3_row(u, "Outline color", &mut s.outline_color);
        });
    });
    c
}

/// The clearcoat, sheen and specular rows of a material, in a collapsible block (open when
/// the material uses any of them). Returns true when a value changed.
pub fn layers_ui(u: &mut Ui, salt: u64, l: &mut MaterialLayers) -> bool {
    let mut c = false;
    egui::CollapsingHeader::new(
        RichText::new(format!("{}  Clearcoat, sheen and specular", icons::STACK))
            .color(PALETTE.text_dim),
    )
    .id_salt(("layers", salt))
    .default_open(!l.is_default())
    .show(u, |u| {
        c |= slider(
            u,
            "Clearcoat",
            "A thin glossy varnish on top (car paint, lacquer): a second, sharp reflection. 0 = none.",
            &mut l.clearcoat,
            0.0..=1.0,
        );
        // Rows that need a non-zero value above stay visible but disabled, so the card
        // never reflows under the cursor.
        u.add_enabled_ui(l.clearcoat > 0.0, |u| {
            c |= slider(
                u,
                "Coat roughness",
                "0 = a mirror-like coat, 1 = a satin one.",
                &mut l.clearcoat_roughness,
                0.0..=1.0,
            );
        });
        // The soft glow of fibres at grazing angles (velvet, cloth); black = none.
        c |= widgets::color3_row(u, "Sheen color", &mut l.sheen_color);
        u.add_enabled_ui(l.sheen_color.max_element() > 0.0, |u| {
            c |= slider(
                u,
                "Sheen roughness",
                "Low: a thin rim of light at grazing angles. High: a broad, soft sheen.",
                &mut l.sheen_roughness,
                0.0..=1.0,
            );
        });
        c |= slider(
            u,
            "Specular",
            "How strongly a non-metal reflects (1 = as its IOR says, 0 = no reflection at all).",
            &mut l.specular,
            0.0..=1.0,
        );
        c |= widgets::color3_row(u, "Specular tint", &mut l.specular_color);
        c |= row_with_tip(
            u,
            "IOR",
            Some("Index of refraction of a non-metal: 1.5 is typical (4 % reflection head-on), water 1.33, glass 1.5–1.9, diamond 2.4."),
            |u| widgets::drag_f32(u, &mut l.ior, 0.01, 1.0..=5.0).changed(),
        );
    });
    c
}

/// The depth-of-field rows of a camera. Returns true when a value changed.
pub fn depth_of_field_ui(u: &mut Ui, id: EntityId, d: &mut DepthOfField) -> bool {
    heading(u, icons::CIRCLE_HALF, "Depth of field");
    let mut c = row_with_tip(
        u,
        "Enabled",
        Some("Blur what is nearer or farther than the focus distance, like a real lens."),
        |u| widgets::checkbox(u, &mut d.enabled).changed(),
    );
    // Off: the rows stay (disabled) so the camera card does not reflow.
    u.add_enabled_ui(d.enabled, |u| c |= dof_rows(u, id, d));
    c
}

/// The depth-of-field rows after Enabled.
fn dof_rows(u: &mut Ui, id: EntityId, d: &mut DepthOfField) -> bool {
    let mut c = row_with_tip(
        u,
        "Focus distance",
        Some("Distance from the camera that is perfectly sharp, in metres."),
        |u| widgets::drag_f32(u, &mut d.focus_distance, 0.05, 0.01..=1e6).changed(),
    );
    c |= row_with_tip(
        u,
        "Aperture",
        Some("f-number: small values (1.4) blur strongly, large values (16) keep more in focus."),
        |u| {
            u.spacing_mut().slider_width = (u.available_width() - 72.0).max(40.0);
            widgets::add_slider(
                u,
                widgets::slider(&mut d.f_stop, 0.7..=64.0)
                    .logarithmic(true)
                    .prefix("f/")
                    .max_decimals(1),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Max blur",
        Some("Largest blur radius in pixels at 1080 lines (scales with the view height)."),
        |u| widgets::drag_f32(u, &mut d.max_blur, 0.1, 0.0..=64.0).changed(),
    );
    let mut qi = DofQuality::ALL
        .iter()
        .position(|q| *q == d.quality)
        .unwrap_or(1);
    let names: Vec<&str> = DofQuality::ALL.iter().map(|q| q.label()).collect();
    if row_with_tip(
        u,
        "Quality",
        Some("Samples per pixel: Low 16, Medium 32, High 64."),
        |u| widgets::combo(u, ("dof_quality", id.0), &mut qi, &names),
    ) && let Some(q) = DofQuality::ALL.get(qi)
    {
        d.quality = *q;
        c = true;
    }
    c
}

/// The reflection probe section. Returns whether it changed, and the bake command when its
/// button was pressed.
pub fn reflection_probe_ui(
    u: &mut Ui,
    id: EntityId,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> (bool, Option<Command>) {
    let Ok(mut p) = serde_json::from_value::<ReflectionProbe>(json.clone()) else {
        return (reflect::edit_object(u, "reflection_probe", json, ctx), None);
    };
    let mut c = false;
    c |= row_with_tip(
        u,
        "Size",
        Some("Full size of the influence box (follows the entity's rotation and scale)."),
        |u| widgets::vec3_fields(u, &mut p.size, 0.05),
    );
    c |= row_with_tip(
        u,
        "Box projection",
        Some(
            "Parallax-correct reflections against the box: right for rooms whose walls match it. Off for open areas.",
        ),
        |u| widgets::checkbox(u, &mut p.box_projection).changed(),
    );
    c |= row_with_tip(
        u,
        "Blend distance",
        Some("Distance inside the box over which the probe fades in (0 = hard edge)."),
        |u| widgets::drag_f32(u, &mut p.blend_distance, 0.05, 0.0..=MAX_VOLUME_SIZE).changed(),
    );
    c |= row_with_tip(
        u,
        "Intensity",
        Some("Brightness of the captured light."),
        |u| widgets::drag_f32(u, &mut p.intensity, 0.02, 0.0..=16.0).changed(),
    );
    let mut ri = resolution_index(p.resolution);
    let options = resolution_options();
    let names: Vec<&str> = options.iter().map(String::as_str).collect();
    if row_with_tip(
        u,
        "Resolution",
        Some("Cube face size of the capture. Reflections are filtered to 128 for rough surfaces."),
        |u| widgets::combo(u, ("probe_res", id.0), &mut ri, &names),
    ) && let Some(r) = PROBE_RESOLUTIONS.get(ri)
    {
        p.resolution = *r;
        c = true;
    }
    c |= row_with_tip(
        u,
        "Priority",
        Some("Where probes overlap, the higher priority wins (then the smaller box)."),
        |u| widgets::number(u, egui::DragValue::new(&mut p.priority)).changed(),
    );
    let mut ui_index = update_index(p.update);
    let labels = ProbeUpdate::ALL.map(ProbeUpdate::label);
    if row_with_tip(
        u,
        "Update",
        Some(
            "When the probe is captured again. Static: on load, move and bake only. On Change: also when a mesh or light inside its box changes. Realtime: all the time. Dynamic probes refresh a few faces per frame.",
        ),
        |u| widgets::combo(u, ("probe_update", id.0), &mut ui_index, &labels),
    ) && let Some(mode) = ProbeUpdate::ALL.get(ui_index)
    {
        p.update = *mode;
        c = true;
    }
    let dynamic = p.update != ProbeUpdate::Static;
    c |= row_with_tip(
        u,
        "Faces per frame",
        Some(
            "Cube faces a refresh renders per frame (1 to 6): 1 spreads it over six frames. Dynamic probes share the scene's face budget (Scene Settings, Reflection Probes; six per frame by default).",
        ),
        |u| {
            u.add_enabled(
                dynamic,
                egui::DragValue::new(&mut p.faces_per_frame).range(1..=6),
            )
            .changed()
        },
    );
    let mut cmd = None;
    u.horizontal(|u| {
        if widgets::icon_text_button(u, icons::ARROWS_CLOCKWISE, "Bake probes")
            .on_hover_text(
                "Recapture every reflection probe (they capture by themselves when they appear or move).",
            )
            .clicked()
        {
            cmd = Some(Command::BakeReflectionProbes);
        }
    });
    if c && let Ok(v) = serde_json::to_value(p) {
        *json = v;
    }
    (c, cmd)
}

/// Menu entry of a probe update mode.
fn update_index(mode: ProbeUpdate) -> usize {
    ProbeUpdate::ALL
        .iter()
        .position(|m| *m == mode)
        .unwrap_or(0)
}

/// The post-process volume section. Returns whether it changed, and a profile operation
/// when one was asked for.
pub fn post_process_volume_ui(
    u: &mut Ui,
    id: EntityId,
    name: &str,
    json: &mut Json,
    ctx: &mut FieldCtx<'_>,
) -> (bool, Option<GradingAction>) {
    let Ok(mut v) = serde_json::from_value::<PostProcessVolume>(json.clone()) else {
        return (
            reflect::edit_object(u, "post_process_volume", json, ctx),
            None,
        );
    };
    let mut c = false;
    c |= row_with_tip(
        u,
        "Global",
        Some("Affect the camera everywhere instead of only inside the box."),
        |u| widgets::checkbox(u, &mut v.global).changed(),
    );
    // A global volume has no extent: its box rows stay in place, disabled,
    // so ticking Global never moves the rows below under the cursor.
    u.add_enabled_ui(!v.global, |u| {
        c |= row_with_tip(
            u,
            "Size",
            Some("Full size of the box (follows the entity's rotation and scale). Not used by a global volume."),
            |u| widgets::vec3_fields(u, &mut v.size, 0.05),
        );
        c |= row_with_tip(
            u,
            "Blend distance",
            Some("Distance outside the box over which the grading fades in as the camera nears. Not used by a global volume."),
            |u| widgets::drag_f32(u, &mut v.blend_distance, 0.05, 0.0..=MAX_VOLUME_SIZE).changed(),
        );
    });
    c |= row_with_tip(
        u,
        "Priority",
        Some("Volumes blend from low to high priority, so higher ones win where they overlap."),
        |u| widgets::number(u, egui::DragValue::new(&mut v.priority)).changed(),
    );
    c |= slider(
        u,
        "Weight",
        "How strongly the volume applies at full influence (0 none, 1 full).",
        &mut v.weight,
        0.0..=1.0,
    );

    heading(u, icons::PALETTE, "Color grading");
    let options = preset_options();
    let custom = options.len() - 1;
    let mut pi = preset_index(&v.grading).unwrap_or(custom);
    if row_with_tip(
        u,
        "Preset",
        Some("Start from a built-in look (overriding every field), then adjust the values below."),
        |u| widgets::combo(u, ("ppv_preset", id.0), &mut pi, &options),
    ) && let Some(p) = GradingPreset::ALL.get(pi)
    {
        v.grading = p.grading();
        v.overrides = GradingOverrides::all();
        c = true;
    }
    let before = v.grading;
    if super::grading_ui::grading_rows(u, ("ppv", id.0), &mut v.grading, |_| false) {
        mark_edited_overrides(&mut v, &before);
        c = true;
    }

    heading(u, icons::CHECK, "Overrides");
    u.label(
        RichText::new(
            "The volume blends only the checked fields; the others keep the scene's look. \
             Editing a value checks it.",
        )
        .small()
        .color(PALETTE.text_dim),
    );
    c |= override_rows(u, &mut v.overrides);

    let mut action = None;
    let mut pick: Option<String> = None;
    if row_with_tip(
        u,
        "Load profile",
        Some("Replace the grading with a saved .grading.ron profile."),
        |u| {
            reflect::asset_field(
                u,
                ("ppv_load", id.0),
                &mut pick,
                &[GRADING_PROFILE_EXTENSION],
                ctx,
            )
        },
    ) && let Some(path) = pick
    {
        action = Some(GradingAction::Load(path));
    }
    let key = u.make_persistent_id(("ppv_save_path", id.0));
    let mut path: String = u
        .data_mut(|d| d.get_temp::<String>(key))
        .unwrap_or_else(|| default_profile_path(name));
    row_with_tip(
        u,
        "Save profile",
        Some("Save this grading as a profile file to reuse in other volumes, cameras or scenes."),
        |u| {
            u.add(
                egui::TextEdit::singleline(&mut path)
                    .desired_width((u.available_width() - 34.0).max(60.0)),
            );
            if widgets::icon_button(u, icons::FLOPPY_DISK, "Save profile").clicked() {
                action = Some(GradingAction::Save(path.clone()));
            }
        },
    );
    u.data_mut(|d| d.insert_temp(key, path));

    if c && let Ok(j) = serde_json::to_value(v) {
        *json = j;
    }
    (c, action)
}

/// Turns on the override of every grading field that differs from `before` (editing a
/// volume's value means the volume should apply it).
fn mark_edited_overrides(v: &mut PostProcessVolume, before: &ColorGradingSettings) {
    v.overrides = v
        .overrides
        .union(GradingOverrides::changed(before, &v.grading));
}

/// One checkbox per grading field, plus all/none buttons. Returns whether any changed.
fn override_rows(u: &mut Ui, overrides: &mut GradingOverrides) -> bool {
    let mut c = false;
    u.horizontal(|u| {
        if u.small_button("All").clicked() && *overrides != GradingOverrides::all() {
            *overrides = GradingOverrides::all();
            c = true;
        }
        if u.small_button("None").clicked() && overrides.any() {
            *overrides = GradingOverrides::default();
            c = true;
        }
    });
    for field in GradingField::ALL {
        let mut on = overrides.get(field);
        if row_with_tip(u, field.label(), None, |u| {
            widgets::checkbox(u, &mut on).changed()
        }) {
            overrides.set(field, on);
            c = true;
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_rows_draw_and_open_for_layered_materials() {
        // The rows a material's layers show (closed for plain materials, open with the
        // clearcoat rows for coated ones); nothing changes without input.
        let shown = |mut l: MaterialLayers| {
            let ctx = egui::Context::default();
            let mut changed = true;
            let mut out = ctx.run_ui(egui::RawInput::default(), |u| {
                changed = layers_ui(u, 7, &mut l);
            });
            out.textures_delta.clear();
            assert!(!changed);
            format!("{:?}", out.shapes)
        };
        assert!(!shown(MaterialLayers::default()).contains("Coat roughness"));
        assert!(
            shown(MaterialLayers {
                clearcoat: 1.0,
                ..MaterialLayers::default()
            })
            .contains("Coat roughness")
        );
    }

    #[test]
    fn editing_a_volume_value_overrides_just_that_field() {
        let mut v = PostProcessVolume::default();
        let before = v.grading;
        v.grading.vignette_intensity = 0.6;
        mark_edited_overrides(&mut v, &before);
        assert!(v.overrides.vignette_intensity);
        let mut expected = GradingOverrides::default();
        expected.set(GradingField::VignetteIntensity, true);
        assert_eq!(v.overrides, expected);
        // Earlier overrides stay on; an unchanged edit adds nothing.
        let before = v.grading;
        v.grading.temperature = -20.0;
        mark_edited_overrides(&mut v, &before);
        assert!(v.overrides.vignette_intensity && v.overrides.temperature);
        let snapshot = v.overrides;
        let before = v.grading;
        mark_edited_overrides(&mut v, &before);
        assert_eq!(v.overrides, snapshot);
    }

    #[test]
    fn presets_are_recognised_and_custom_is_last() {
        for (i, p) in GradingPreset::ALL.iter().enumerate() {
            assert_eq!(preset_index(&p.grading()), Some(i), "{}", p.label());
        }
        let mut g = GradingPreset::Warm.grading();
        g.contrast += 0.1;
        assert_eq!(preset_index(&g), None);
        let options = preset_options();
        assert_eq!(options.len(), GradingPreset::ALL.len() + 1);
        assert_eq!(options.last(), Some(&"Custom"));
    }

    #[test]
    fn default_profile_paths_are_valid_profile_paths() {
        assert_eq!(
            default_profile_path("Cave Volume"),
            "gradings/cave_volume.grading.ron"
        );
        assert_eq!(
            default_profile_path("../../etc"),
            "gradings/______etc.grading.ron"
        );
        assert_eq!(default_profile_path("  "), "gradings/grading.grading.ron");
        assert_eq!(
            default_profile_path("Ünïcode"),
            "gradings/_n_code.grading.ron"
        );
        for name in ["Cave Volume", "../../etc", "", "a/b\\c"] {
            let p = default_profile_path(name);
            assert!(crate::core::profile_path(&p).is_ok(), "{p}");
        }
    }

    #[test]
    fn update_modes_map_to_menu_entries() {
        for (i, mode) in ProbeUpdate::ALL.iter().enumerate() {
            assert_eq!(update_index(*mode), i);
            assert_eq!(ProbeUpdate::ALL[update_index(*mode)], *mode);
        }
    }

    #[test]
    fn resolutions_map_to_menu_entries() {
        assert_eq!(resolution_options().len(), PROBE_RESOLUTIONS.len());
        for (i, r) in PROBE_RESOLUTIONS.iter().enumerate() {
            assert_eq!(resolution_index(*r), i);
        }
        assert_eq!(
            PROBE_RESOLUTIONS[resolution_index(100)],
            nearest_resolution(100)
        );
        assert_eq!(
            PROBE_RESOLUTIONS[resolution_index(1 << 20)],
            *PROBE_RESOLUTIONS.last().unwrap()
        );
    }
}
