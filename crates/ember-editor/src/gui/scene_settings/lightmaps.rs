//! Lightmaps: the bake of the static meshes' indirect light (the meshes are chosen with
//! Lightmapped in their Mesh Renderer), its progress, what the scene's lightmap file holds
//! and which objects changed since, and the bake's quality settings.
//!
//! Next to Baked Lighting because both bake bounce light and people look for them
//! together: irradiance volumes light whatever moves through them, lightmaps give static
//! geometry sharp contact shading. The bake runs through the shared
//! [`super::super::commands::Command::BakeLightmaps`], so the button, Edit › Rendering and
//! the palette agree on when it is available; Clear is an ordinary settings edit (one
//! undo step, like every row here).

use egui::Ui;
use ember_runtime::core::lighting::{MAX_LIGHTMAP_BOUNCES, MAX_LIGHTMAP_SAMPLES};

use super::super::icons;
use super::super::lightmap_ui;
use super::super::prop_rows;
use super::section::{PanelAction, Section, SectionCtx};

/// The page sizes offered (the bake packs every object's charts into pages this large).
const PAGE_SIZES: &[(u32, &str, &str)] = &[
    (
        256,
        "256 × 256",
        "Small pages: more of them, least memory wasted on a small level.",
    ),
    (512, "512 × 512", ""),
    (
        1024,
        "1024 × 1024",
        "The default: fits a typical level in one or two pages.",
    ),
    (2048, "2048 × 2048", ""),
    (
        4096,
        "4096 × 4096",
        "Largest: for very large levels or high texel densities.",
    ),
];

/// What a bake covers, under the bake controls.
const WHAT_IS_BAKED: &str = "Bakes every lightmapped static mesh, each level of detail on its own, \
under all lights (IES profiles, cookies and area lights included); alpha-tested cut-outs let \
light through their holes. Skinned meshes move, so they stay dynamic: the volumes and the sky \
light them.";

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let blocked = lightmap_ui::lightmap_bake_blocked_reason(ctx.playing, ctx.world);
    let (cmd, clear) = lightmap_ui::bake_controls(u, ctx.lightmaps, blocked);
    if let Some(cmd) = cmd {
        ctx.actions.push(PanelAction::Command(cmd));
    }
    let mut c = false;
    if clear {
        ctx.settings.environment.lightmaps.data = None;
        c = true;
    }
    super::super::widgets::hint(u, WHAT_IS_BAKED);
    prop_rows::subheading(u, "Quality");
    let d = &ctx.defaults.environment.lightmaps;
    let s = &mut ctx.settings.environment.lightmaps;
    c |= prop_rows::drag(
        u,
        "Texel density",
        "Lightmap texels per metre of surface (times each mesh's Lightmap scale). Higher shows finer contact shadows and costs memory and bake time with the square: 8 is a texel every 12.5 cm.",
        &mut s.texels_per_meter,
        d.texels_per_meter,
        0.1,
        0.05..=1024.0,
        " /m",
    );
    c |= prop_rows::choice(
        u,
        "Page size",
        "Width and height of a lightmap page. Objects that do not fit in one page shrink until they do.",
        "scene_lightmap_page",
        &mut s.page_size,
        d.page_size,
        PAGE_SIZES,
    );
    c |= prop_rows::drag_u32(
        u,
        "Samples",
        "Rays traced per texel. More gives less noise (before the denoiser) and a longer bake: 128 suits previews, 512 or more final lighting.",
        &mut s.samples,
        d.samples,
        1..=MAX_LIGHTMAP_SAMPLES,
    );
    c |= prop_rows::drag_u32(
        u,
        "Bounces",
        "Times light bounces between surfaces. 2 or 3 light most interiors; more brightens deep corners and lengthens the bake.",
        &mut s.bounces,
        d.bounces,
        1..=MAX_LIGHTMAP_BOUNCES,
    );
    c |= prop_rows::toggle(
        u,
        "Denoise",
        "Smooth the remaining noise after tracing, keeping edges between surfaces sharp.",
        &mut s.denoise,
        d.denoise,
    );
    if c {
        *s = s.sanitized();
    }
    c
}

/// The section.
pub const SECTION: Section = Section {
    id: "lightmaps",
    title: "Lightmaps",
    icon: icons::GRID_FOUR,
    keywords: "lightmap lightmass bake static gi global illumination indirect contact shadows texel density samples bounces denoise uv",
    owns: &["environment.lightmaps"],
    enabled: None,
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_sizes_are_the_powers_of_two_a_bake_accepts() {
        for (size, ..) in PAGE_SIZES {
            let s = ember_runtime::core::lighting::LightmapSettings {
                page_size: *size,
                ..Default::default()
            };
            assert_eq!(s.sanitized().page_size, *size);
        }
        let default = ember_runtime::core::lighting::LightmapSettings::default().page_size;
        assert!(PAGE_SIZES.iter().any(|(s, ..)| *s == default));
    }
}
