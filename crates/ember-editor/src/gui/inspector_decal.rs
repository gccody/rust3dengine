//! Inspector section of the [`Decal`] component.
//!
//! Decals get hand-made rows instead of the generic JSON form because their values need
//! explanations and units to be usable (which way the box projects, what the angle limit
//! keeps off steps, that a normal-only decal needs "Affects colour" off), and because the
//! textures (and the material asset) want the same asset pickers as materials (with drag
//! and drop). Values are
//! sanitised before they are written back, so the inspector never stores something the
//! renderer would reject.

use egui::Ui;
use ember_runtime::core::decal::{
    Decal, MAX_DECAL_EMISSION, MAX_DECAL_NORMAL_STRENGTH, MAX_DECAL_SIZE, MIN_DECAL_SIZE,
};
use ember_runtime::core::glam::Vec3;
use serde_json::Value as Json;

use super::icons;
use super::reflect::{self, FieldCtx};
use super::widgets::{self, row_with_tip};

const IMAGES: &[&str] = &[".png", ".jpg", ".jpeg"];

/// Number of decal layers (`MeshRenderer::decal_layers`, `Decal::cull_mask`).
const DECAL_LAYERS: u32 = 8;

/// The closed combo box's text for a decal layer mask: "All layers", "None" or the
/// numbers of the layers that are on ("1, 3").
pub fn decal_layers_text(mask: u8) -> String {
    match mask {
        u8::MAX => "All layers".to_string(),
        0 => "None".to_string(),
        _ => (0..DECAL_LAYERS)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| (i + 1).to_string())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// A row editing an eight-layer decal mask (a mesh renderer's decal layers or a decal's
/// cull mask) with one checkbox per layer. Returns whether it changed.
pub fn decal_layers_row(
    u: &mut Ui,
    label: &str,
    tip: &str,
    id: (u64, &str),
    mask: &mut u8,
) -> bool {
    let mut changed = false;
    row_with_tip(u, label, Some(tip), |u| {
        egui::ComboBox::from_id_salt(id)
            .selected_text(decal_layers_text(*mask))
            .truncate()
            .width((u.available_width() - 30.0).clamp(60.0, 240.0))
            .show_ui(u, |u| {
                if u.button("All layers").clicked() {
                    *mask = u8::MAX;
                    changed = true;
                }
                if u.button("None").clicked() {
                    *mask = 0;
                    changed = true;
                }
                u.separator();
                for i in 0..DECAL_LAYERS {
                    let bit = 1u8 << i;
                    let mut on = *mask & bit != 0;
                    if u.checkbox(&mut on, format!("Layer {}", i + 1)).changed() {
                        *mask ^= bit;
                        changed = true;
                    }
                }
            });
    });
    changed
}

/// Title, icon, category and description of the decal component (Add Component menu and
/// card header).
pub fn component_info(
    name: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    (name == "decal").then_some((
        "Decal",
        icons::PAINT_BRUSH,
        "Rendering",
        "Projects a texture or colour (and normals) onto the surfaces inside its box: bullet holes, graffiti, puddles, cracks.",
    ))
}

/// Writes `d` (sanitised) into `json` and reports whether it differs from what was there.
fn store(json: &mut Json, d: &Decal) -> bool {
    match serde_json::to_value(d.sanitized()) {
        Ok(v) if v != *json => {
            *json = v;
            true
        }
        _ => false,
    }
}

/// The decal section. Returns whether the component changed.
pub fn decal_ui(u: &mut Ui, salt: u64, json: &mut Json, ctx: &mut FieldCtx<'_>) -> bool {
    let Ok(mut d) = serde_json::from_value::<Decal>(json.clone()) else {
        return reflect::edit_object(u, "decal", json, ctx);
    };
    let mut c = false;
    c |= row_with_tip(
        u,
        "Size",
        Some(
            "Width (X), height (Y) and depth (Z) of the box, times the entity's scale. The decal projects along the entity's forward (-Z) axis onto everything inside the box.",
        ),
        |u| widgets::vec3_fields(u, &mut d.size, 0.02),
    );
    c |= widgets::color4_row(u, "Color", &mut d.color);
    c |= row_with_tip(
        u,
        "Material",
        Some(
            "A material asset to paint: its colour, normal, roughness-metalness and emission maps and values replace the decal's own below (the decal's colour tints it).",
        ),
        |u| {
            reflect::asset_field(
                u,
                ("decal_material", salt),
                &mut d.material,
                &[".material.ron"],
                ctx,
            )
        },
    );
    if d.material.is_some() {
        widgets::hint(
            u,
            "Painting the material: the texture, maps, roughness, metalness and emission below are not used.",
        );
    }
    c |= row_with_tip(
        u,
        "Texture",
        Some("Colour and alpha of the decal (sRGB). Empty: a solid colour."),
        |u| reflect::asset_field(u, ("decal_tex", salt), &mut d.texture, IMAGES, ctx),
    );
    c |= row_with_tip(
        u,
        "Normal map",
        Some("Tangent-space normal map (OpenGL convention) for dents, cracks and grooves."),
        |u| {
            reflect::asset_field(
                u,
                ("decal_normal", salt),
                &mut d.normal_texture,
                IMAGES,
                ctx,
            )
        },
    );
    if d.normal_texture.is_some() {
        c |= row_with_tip(u, "Normal strength", None, |u| {
            widgets::drag_f32(
                u,
                &mut d.normal_strength,
                0.02,
                0.0..=MAX_DECAL_NORMAL_STRENGTH,
            )
            .changed()
        });
    }
    c |= row_with_tip(
        u,
        "Affects colour",
        Some("Off: only the normal map changes the surface (a dent without paint)."),
        |u| widgets::checkbox(u, &mut d.affect_color).changed(),
    );
    c |= row_with_tip(
        u,
        "Affects surface",
        Some(
            "Replace the surface's roughness and metalness (wet puddles on dry asphalt, rust on paint), weighted by the opacity and the texture's alpha.",
        ),
        |u| widgets::checkbox(u, &mut d.affect_surface).changed(),
    );
    let surface = d.affect_surface;
    c |= row_with_tip(u, "Roughness", None, |u| {
        u.add_enabled(
            surface,
            egui::Slider::new(&mut d.roughness, 0.0..=1.0).fixed_decimals(2),
        )
        .changed()
    });
    c |= row_with_tip(u, "Metallic", None, |u| {
        u.add_enabled(
            surface,
            egui::Slider::new(&mut d.metallic, 0.0..=1.0).fixed_decimals(2),
        )
        .changed()
    });
    c |= row_with_tip(
        u,
        "Surface map",
        Some(
            "Roughness in G and metalness in B (linear, the glTF metallic-roughness layout), multiplying the two values above.",
        ),
        |u| {
            reflect::asset_field(
                u,
                ("decal_surface", salt),
                &mut d.surface_texture,
                IMAGES,
                ctx,
            )
        },
    );
    c |= widgets::color3_row(u, "Emission", &mut d.emission);
    c |= row_with_tip(
        u,
        "Emission strength",
        Some(
            "Light the decal adds (times the emission colour and the emission map's, else the texture's, colour); 0 = none. Glowing signs, lava cracks.",
        ),
        |u| {
            widgets::drag_f32(u, &mut d.emission_strength, 0.05, 0.0..=MAX_DECAL_EMISSION).changed()
        },
    );
    c |= row_with_tip(
        u,
        "Emission map",
        Some("Colour of the glow (sRGB). Empty: the texture's colour."),
        |u| {
            reflect::asset_field(
                u,
                ("decal_emission", salt),
                &mut d.emission_texture,
                IMAGES,
                ctx,
            )
        },
    );
    c |= row_with_tip(
        u,
        "Max angle",
        Some(
            "Surfaces turned further than this from the projection fade out, so a floor decal does not smear down the sides of steps.",
        ),
        |u| {
            widgets::add_slider(
                u,
                egui::Slider::new(&mut d.max_angle, 0.0..=90.0)
                    .suffix("°")
                    .fixed_decimals(0),
            )
            .changed()
        },
    );
    c |= row_with_tip(
        u,
        "Depth fade",
        Some("Fraction of the box depth over which the decal fades out at its front and back."),
        |u| widgets::drag_f32(u, &mut d.depth_fade, 0.01, 0.0..=1.0).changed(),
    );
    c |= row_with_tip(
        u,
        "Sort",
        Some("Where decals overlap, higher values are drawn on top."),
        |u| widgets::number(u, egui::DragValue::new(&mut d.sort)).changed(),
    );
    c |= decal_layers_row(
        u,
        "Cull mask",
        "Decal layers this decal paints: only meshes whose Decal layers share one receive it (keep a car's blob shadow off its own wheels).",
        (salt, "decal_cull_mask"),
        &mut d.cull_mask,
    );
    if c {
        d.size = d
            .size
            .clamp(Vec3::splat(MIN_DECAL_SIZE), Vec3::splat(MAX_DECAL_SIZE));
        return store(json, &d);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decal_layer_masks_read_as_layer_numbers() {
        assert_eq!(decal_layers_text(u8::MAX), "All layers");
        assert_eq!(decal_layers_text(0), "None");
        assert_eq!(decal_layers_text(0b1), "1");
        assert_eq!(decal_layers_text(0b1000_0101), "1, 3, 8");
    }

    #[test]
    fn info_and_storing_sanitised_values() {
        assert_eq!(component_info("decal").unwrap().0, "Decal");
        assert!(component_info("lod").is_none());
        let mut json = serde_json::to_value(Decal::default()).unwrap();
        assert!(!store(&mut json, &Decal::default()), "unchanged");
        let d = Decal {
            size: Vec3::new(2.0, f32::NAN, 1.0),
            max_angle: 200.0,
            ..Decal::default()
        };
        assert!(store(&mut json, &d));
        let back: Decal = serde_json::from_value(json).unwrap();
        assert_eq!(back.size, Vec3::new(2.0, 1.0, 1.0));
        assert_eq!(back.max_angle, 90.0);
    }

    #[test]
    fn the_section_draws_and_leaves_values_alone() {
        let ctx = egui::Context::default();
        for decal in [
            Decal {
                normal_texture: Some("n.png".into()),
                ..Decal::default()
            },
            Decal {
                surface_texture: Some("decals/mr.png".into()),
                emission_texture: Some("decals/glow.png".into()),
                material: Some("rust.material.ron".into()),
                ..Decal::default()
            },
        ] {
            let mut json = serde_json::to_value(decal).unwrap();
            let before = json.clone();
            let files = vec!["decals/a.png".to_string()];
            let mut dragging = None;
            let mut dragging_entities = None;
            let mut changed = true;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let mut fctx = FieldCtx {
                    files: &files,
                    dragging_asset: &mut dragging,
                    dragging_entities: &mut dragging_entities,
                    entities: &[],
                };
                changed = decal_ui(ui, 7, &mut json, &mut fctx);
            });
            out.textures_delta.clear();
            assert!(!changed);
            assert_eq!(json, before);
        }
    }
}
