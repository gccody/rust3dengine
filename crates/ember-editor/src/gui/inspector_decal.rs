//! Inspector section of the [`Decal`] component.
//!
//! Decals get hand-made rows instead of the generic JSON form because their values need
//! explanations and units to be usable (which way the box projects, what the angle limit
//! keeps off steps, that a normal-only decal needs "Affects colour" off), and because the
//! two textures want the same asset pickers as materials (with drag and drop). Values are
//! sanitised before they are written back, so the inspector never stores something the
//! renderer would reject.

use egui::Ui;
use ember_runtime::core::decal::{
    Decal, MAX_DECAL_NORMAL_STRENGTH, MAX_DECAL_SIZE, MIN_DECAL_SIZE,
};
use ember_runtime::core::glam::Vec3;
use serde_json::Value as Json;

use super::icons;
use super::reflect::{self, FieldCtx};
use super::widgets::{self, row_with_tip};

const IMAGES: &[&str] = &[".png", ".jpg", ".jpeg"];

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
        |u| u.checkbox(&mut d.affect_color, "").changed(),
    );
    c |= row_with_tip(
        u,
        "Max angle",
        Some(
            "Surfaces turned further than this from the projection fade out, so a floor decal does not smear down the sides of steps.",
        ),
        |u| {
            u.add(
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
        |u| u.add(egui::DragValue::new(&mut d.sort)).changed(),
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
        let mut json = serde_json::to_value(Decal {
            normal_texture: Some("n.png".into()),
            ..Decal::default()
        })
        .unwrap();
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
