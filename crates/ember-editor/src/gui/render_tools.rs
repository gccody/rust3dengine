//! Inspector rows for the look-development fields of meshes: the `.material.ron` asset a
//! mesh renderer uses, and a material's texture sampling (filter and wrap modes).
//!
//! The mesh renderer has a hand-made inspector (see [`super::inspector`]), so fields added
//! to it later do not appear through the JSON reflection by themselves. These rows live
//! here, next to the other per-system editor tools, and the inspector calls them; the enum
//! choices come from the engine types so a renamed variant fails to compile instead of
//! silently writing a value the engine rejects.

use egui::Ui;
use ember_runtime::core::lookdev::{TextureFilter, TextureWrap};
use ember_runtime::core::{EntityId, Material, MeshRenderer};

use super::field_hints::MATERIAL_EXT;
use super::reflect::{self, FieldCtx};
use super::widgets::{self, row_with_tip};

/// Texture filters with their labels, in menu order.
pub const FILTERS: [(TextureFilter, &str); 2] = [
    (TextureFilter::Linear, "Linear (smooth)"),
    (TextureFilter::Nearest, "Nearest (pixel art)"),
];

/// Texture wrap modes with their labels, in menu order.
pub const WRAPS: [(TextureWrap, &str); 3] = [
    (TextureWrap::Repeat, "Repeat"),
    (TextureWrap::Clamp, "Clamp to edge"),
    (TextureWrap::Mirror, "Mirror"),
];

/// Picks one of `options` in a combo row; returns true when the value changed.
fn enum_row<T: Copy + PartialEq>(
    u: &mut Ui,
    label: &str,
    tip: &str,
    id: (&str, u64),
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut idx = options.iter().position(|(v, _)| v == value).unwrap_or(0);
    let names: Vec<&str> = options.iter().map(|(_, n)| *n).collect();
    let changed = row_with_tip(u, label, Some(tip), |u| {
        widgets::combo(u, id, &mut idx, &names)
    });
    if changed && let Some((v, _)) = options.get(idx) {
        *value = *v;
    }
    changed
}

/// The material asset row of a mesh renderer. Returns true when it changed.
pub fn material_asset_row(
    u: &mut Ui,
    id: EntityId,
    mr: &mut MeshRenderer,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    row_with_tip(
        u,
        "Material asset",
        Some(
            "A shared .material.ron file. When set it replaces the values below, except that Base color tints it, Emissive adds to it and a transparent mode fades it.",
        ),
        |u| {
            reflect::asset_field(
                u,
                ("material_asset", id.0),
                &mut mr.material_asset,
                &[MATERIAL_EXT],
                ctx,
            )
        },
    )
}

/// Filter and wrap rows of a material's textures. Returns true when one changed.
/// `salt` keeps widget ids apart (an entity id, or a hash of a material asset's path).
pub fn sampler_rows(u: &mut Ui, salt: u64, m: &mut Material) -> bool {
    let mut c = enum_row(
        u,
        "Filter",
        "How textures are sampled between texels: smooth, or sharp pixels for pixel art.",
        ("tex_filter", salt),
        &mut m.filter,
        &FILTERS,
    );
    c |= enum_row(
        u,
        "Wrap U",
        "What happens outside the 0–1 texture range horizontally.",
        ("tex_wrap_u", salt),
        &mut m.wrap_u,
        &WRAPS,
    );
    c |= enum_row(
        u,
        "Wrap V",
        "What happens outside the 0–1 texture range vertically.",
        ("tex_wrap_v", salt),
        &mut m.wrap_v,
        &WRAPS,
    );
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_tables_cover_every_variant_once() {
        let filters: Vec<TextureFilter> = FILTERS.iter().map(|(f, _)| *f).collect();
        assert!(
            filters.contains(&TextureFilter::Linear) && filters.contains(&TextureFilter::Nearest)
        );
        let wraps: Vec<TextureWrap> = WRAPS.iter().map(|(w, _)| *w).collect();
        for w in [TextureWrap::Repeat, TextureWrap::Clamp, TextureWrap::Mirror] {
            assert_eq!(wraps.iter().filter(|x| **x == w).count(), 1);
        }
        // The first entry is the engine default (what a new material shows).
        assert_eq!(FILTERS[0].0, TextureFilter::default());
        assert_eq!(WRAPS[0].0, TextureWrap::default());
    }

    #[test]
    fn enum_rows_change_values() {
        let ctx = egui::Context::default();
        let mut m = Material::default();
        // A frame without interaction changes nothing.
        let mut out = ctx.run_ui(Default::default(), |u| {
            assert!(!sampler_rows(u, 1, &mut m));
        });
        out.textures_delta.clear();
        assert_eq!(m, Material::default());
    }
}
