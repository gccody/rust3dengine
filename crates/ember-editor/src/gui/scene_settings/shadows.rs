//! Shadows: the sun's cascaded shadow maps and the shadow atlas of point
//! and spot lights. Resolutions and counts are dropdowns of the values the
//! renderer supports, so no invalid size can be entered.

use egui::Ui;

use super::super::icons;
use super::super::prop_rows::{self, subheading};
use super::section::{Section, SectionCtx};

/// Cascade counts.
pub const CASCADES: [(u32, &str, &str); 4] = [
    (
        1,
        "1",
        "One map for the whole shadow distance (cheapest, blurriest).",
    ),
    (2, "2", "Two cascades."),
    (3, "3", "Three cascades."),
    (
        4,
        "4",
        "Four cascades: sharp shadows near the camera and coverage far away.",
    ),
];

/// Shadow map resolutions of the sun's cascades.
pub const SUN_RESOLUTIONS: [(u32, &str, &str); 5] = [
    (
        512,
        "512",
        "Low: soft, blocky shadows (4 MB at 4 cascades).",
    ),
    (1024, "1024", "Medium."),
    (2048, "2048", "High (the default)."),
    (
        4096,
        "4096",
        "Very high: crisp shadows, 256 MB at 4 cascades.",
    ),
    (8192, "8192", "Ultra: needs a GPU with plenty of memory."),
];

/// Edge sizes of the point/spot shadow atlas.
pub const ATLAS_SIZES: [(u32, &str, &str); 5] = [
    (512, "512", ""),
    (1024, "1024", ""),
    (2048, "2048", ""),
    (4096, "4096", "The default."),
    (8192, "8192", "Needs a GPU with plenty of memory."),
];

/// Edge sizes of one atlas tile.
pub const TILE_SIZES: [(u32, &str, &str); 5] = [
    (128, "128", ""),
    (256, "256", ""),
    (512, "512", "The default."),
    (1024, "1024", ""),
    (2048, "2048", ""),
];

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = &ctx.defaults.environment.shadows;
    let s = &mut ctx.settings.environment.shadows;
    let mut c = false;
    subheading(u, "Sun");
    c |= prop_rows::toggle(
        u,
        "Sun shadows",
        "Cascaded shadow maps for the sun (the first directional light that casts shadows).",
        &mut s.enabled,
        d.enabled,
    );
    u.add_enabled_ui(s.enabled, |u| {
        c |= prop_rows::choice(
            u,
            "Cascades",
            "How many shadow maps split the shadow distance; more keep shadows sharp near the camera.",
            "scene_cascades",
            &mut s.cascades,
            d.cascades,
            &CASCADES,
        );
        c |= prop_rows::choice(
            u,
            "Resolution",
            "Texels per side of each cascade's shadow map.",
            "scene_shadow_res",
            &mut s.resolution,
            d.resolution,
            &SUN_RESOLUTIONS,
        );
        c |= prop_rows::log_slider(
            u,
            "Distance",
            "Shadows are drawn up to this distance from the camera, in metres. Shorter distances give sharper shadows.",
            &mut s.max_distance,
            d.max_distance,
            1.0..=2000.0,
            " m",
            0,
        );
        c |= prop_rows::slider(
            u,
            "Softness",
            "Blur radius of shadow edges, in shadow-map texels (PCF filter).",
            &mut s.pcf_radius,
            d.pcf_radius,
            0.0..=8.0,
            " px",
        );
    });
    subheading(u, "Point & spot lights");
    c |= prop_rows::toggle(
        u,
        "Local shadows",
        "Shadow maps for point and spot lights that have Cast shadows on.",
        &mut s.local_shadows,
        d.local_shadows,
    );
    u.add_enabled_ui(s.local_shadows, |u| {
        c |= prop_rows::drag_u32(
            u,
            "Max lights",
            "Most point and spot lights shadowed per frame (the most important ones are picked). A point light costs six atlas tiles, a spot light one.",
            &mut s.max_local_shadows,
            d.max_local_shadows,
            0..=32,
        );
        let atlas_changed = prop_rows::choice(
            u,
            "Atlas size",
            "Texels per side of the texture all point and spot shadows share.",
            "scene_atlas_res",
            &mut s.local_atlas_resolution,
            d.local_atlas_resolution,
            &ATLAS_SIZES,
        );
        if atlas_changed {
            s.local_tile_resolution = fit_tile(s.local_tile_resolution, s.local_atlas_resolution);
        }
        c |= atlas_changed;
        c |= prop_rows::choice(
            u,
            "Tile size",
            "Texels per side of one light's shadow map in the atlas, at most the atlas size (shrunk automatically when too many would not fit).",
            "scene_tile_res",
            &mut s.local_tile_resolution,
            d.local_tile_resolution,
            &tile_options(s.local_atlas_resolution),
        );
    });
    c
}

/// The tile sizes that fit in an atlas of `atlas` texels per side.
pub fn tile_options(atlas: u32) -> Vec<(u32, &'static str, &'static str)> {
    TILE_SIZES
        .iter()
        .copied()
        .filter(|(t, _, _)| *t <= atlas)
        .collect()
}

/// `tile` shrunk to the largest tile size that fits the atlas (unchanged
/// when it fits already).
pub fn fit_tile(tile: u32, atlas: u32) -> u32 {
    if tile <= atlas {
        return tile;
    }
    tile_options(atlas)
        .last()
        .map_or(atlas.min(tile), |(t, _, _)| *t)
}

/// The section.
pub const SECTION: Section = Section {
    id: "shadows",
    title: "Shadows",
    icon: icons::CIRCLE_HALF,
    keywords: "shadow cascades csm resolution distance softness pcf point spot local atlas tile",
    owns: &["environment.shadows"],
    enabled: None,
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::scene::ShadowSettings;

    #[test]
    fn the_defaults_are_among_the_options() {
        let d = ShadowSettings::default();
        assert!(CASCADES.iter().any(|(v, _, _)| *v == d.cascades));
        assert!(SUN_RESOLUTIONS.iter().any(|(v, _, _)| *v == d.resolution));
        assert!(
            ATLAS_SIZES
                .iter()
                .any(|(v, _, _)| *v == d.local_atlas_resolution)
        );
        assert!(
            TILE_SIZES
                .iter()
                .any(|(v, _, _)| *v == d.local_tile_resolution)
        );
    }

    #[test]
    fn tile_sizes_never_exceed_the_atlas() {
        for (atlas, _, _) in ATLAS_SIZES {
            let options = tile_options(atlas);
            assert!(!options.is_empty(), "{atlas}");
            assert!(options.iter().all(|(t, _, _)| *t <= atlas));
            for (tile, _, _) in TILE_SIZES {
                let fitted = fit_tile(tile, atlas);
                assert!(fitted <= atlas && fitted <= tile, "{tile} in {atlas}");
                let mut s = ember_runtime::core::scene::SceneSettings::default();
                s.environment.shadows.local_atlas_resolution = atlas;
                s.environment.shadows.local_tile_resolution = fitted;
                assert!(s.validate().is_ok(), "{tile} in {atlas}");
            }
        }
        assert_eq!(fit_tile(1024, 512), 512);
        assert_eq!(fit_tile(256, 512), 256);
    }
}
