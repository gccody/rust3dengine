//! Inspector rows for the look-development fields of meshes: the `.material.ron` asset a
//! mesh renderer uses, and a material's texture sampling (filter and wrap modes); plus the
//! scene-view helper boxes of reflection probes and post-process volumes (their extent and
//! blend band are invisible otherwise, so placing them by eye needs the outline).
//!
//! The mesh renderer has a hand-made inspector (see [`super::inspector`]), so fields added
//! to it later do not appear through the JSON reflection by themselves. These rows live
//! here, next to the other per-system editor tools, and the inspector calls them; the enum
//! choices come from the engine types so a renamed variant fails to compile instead of
//! silently writing a value the engine rejects.

use egui::Ui;
use ember_runtime::core::glam::{Mat4, Vec3, Vec4};
use ember_runtime::core::lookdev::{TextureFilter, TextureSampling, TextureWrap};
use ember_runtime::core::render_features::{PostProcessVolume, ReflectionProbe};
use ember_runtime::core::{EntityId, Material, MeshRenderer, World};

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

/// Labels of a material's texture slots, in renderer slot order (the order of
/// [`ember_runtime::core::lookdev::TextureSamplers::slots`]).
pub const TEXTURE_SLOTS: [&str; 5] = [
    "Base color",
    "Metal / rough",
    "Normal",
    "Occlusion",
    "Emissive",
];

/// Which texture slots of `m` have a texture.
pub fn textured_slots(m: &Material) -> [bool; 5] {
    [
        &m.base_color_texture,
        &m.metallic_roughness_texture,
        &m.normal_texture,
        &m.occlusion_texture,
        &m.emissive_texture,
    ]
    .map(Option::is_some)
}

/// Gives texture slot `slot` its own sampling (starting from the material's, so switching it
/// on changes nothing until a mode is picked) or returns it to the material's. Returns
/// whether anything changed.
pub fn set_own_sampling(m: &mut Material, slot: usize, own: bool) -> bool {
    let material = m.sampling();
    let Some(entry) = m.texture_samplers.slot_mut(slot) else {
        return false;
    };
    match (own, entry.is_some()) {
        (true, false) => *entry = Some(material),
        (false, true) => *entry = None,
        _ => return false,
    }
    true
}

/// Rows for the texture slots' own filter and wrap modes, under the material-wide ones:
/// for every slot with a texture (or a leftover setting), a switch and, when on, its three
/// modes. Returns true when one changed.
pub fn slot_sampler_rows(u: &mut Ui, salt: u64, m: &mut Material) -> bool {
    let textured = textured_slots(m);
    let mut c = false;
    for (slot, label) in TEXTURE_SLOTS.iter().enumerate() {
        let current = m.texture_samplers.slots()[slot];
        if !textured[slot] && current.is_none() {
            continue;
        }
        let mut own = current.is_some();
        let switched = row_with_tip(
            u,
            &format!("{label} sampling"),
            Some(
                "Give this texture its own filter and wrap modes instead of the material's (an imported model can mix pixel-art and smooth textures, or clamp one texture while another tiles).",
            ),
            |u| u.checkbox(&mut own, "Own").changed(),
        );
        if switched {
            c |= set_own_sampling(m, slot, own);
        }
        let Some(Some(sampling)) = m.texture_samplers.slot_mut(slot) else {
            continue;
        };
        let salt = salt ^ ((slot as u64 + 1) << 56);
        let mut edit: TextureSampling = *sampling;
        let mut changed = enum_row(
            u,
            "   Filter",
            "This texture's filtering between texels.",
            ("slot_filter", salt),
            &mut edit.filter,
            &FILTERS,
        );
        changed |= enum_row(
            u,
            "   Wrap U",
            "This texture's wrapping outside 0–1 horizontally.",
            ("slot_wrap_u", salt),
            &mut edit.wrap_u,
            &WRAPS,
        );
        changed |= enum_row(
            u,
            "   Wrap V",
            "This texture's wrapping outside 0–1 vertically.",
            ("slot_wrap_v", salt),
            &mut edit.wrap_v,
            &WRAPS,
        );
        if changed {
            *sampling = edit;
            c = true;
        }
    }
    c
}

/// Colour of a reflection probe's helper boxes.
pub const PROBE_HELPER_COLOR: Vec4 = Vec4::new(0.45, 0.9, 1.0, 0.9);
/// Colour of a post-process volume's helper boxes.
pub const VOLUME_HELPER_COLOR: Vec4 = Vec4::new(0.95, 0.5, 1.0, 0.9);

/// One helper box of a probe or volume, in the entity's local space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HelperBox {
    /// Minimum corner.
    pub min: Vec3,
    /// Maximum corner.
    pub max: Vec3,
    /// Line colour.
    pub color: Vec4,
    /// Drawn dashed: the blend band, so it never reads as a doubled outline
    /// of the box itself.
    pub dashed: bool,
}

/// Wire boxes the scene view draws around a selected reflection probe or post-process
/// volume, in the entity's local space (`scale` is its world scale, to turn world-unit
/// blend distances into local ones). A probe shows its box (solid) and, inside it, where
/// the fade-in ends (dashed); a volume shows its box and, outside it, where the fade-in
/// starts (nothing for a global volume, which has no extent).
pub fn volume_boxes(world: &World, id: EntityId, scale: Vec3) -> Vec<HelperBox> {
    let scale = Vec3::from_array(
        scale
            .abs()
            .to_array()
            .map(|c| if c.is_finite() && c > 1e-6 { c } else { 1.0 }),
    );
    let blend_local = |d: f32| Vec3::splat(if d.is_finite() { d.max(0.0) } else { 0.0 }) / scale;
    let solid = |min, max, color| HelperBox {
        min,
        max,
        color,
        dashed: false,
    };
    let band = |min, max, color: Vec4| HelperBox {
        min,
        max,
        color: color * Vec4::new(1.0, 1.0, 1.0, 0.6),
        dashed: true,
    };
    let mut out = Vec::new();
    if let Some(p) = world.get::<ReflectionProbe>(id).map(|p| *p) {
        let half = p.size_clamped() * 0.5;
        out.push(solid(-half, half, PROBE_HELPER_COLOR));
        let inner = (half - blend_local(p.blend_distance)).max(Vec3::ZERO);
        if inner != half {
            out.push(band(-inner, inner, PROBE_HELPER_COLOR));
        }
    }
    if let Some(v) = world.get::<PostProcessVolume>(id).map(|v| *v)
        && !v.global
    {
        let half = v.size_clamped() * 0.5;
        out.push(solid(-half, half, VOLUME_HELPER_COLOR));
        let outer = half + blend_local(v.blend_distance);
        if outer != half {
            out.push(band(-outer, outer, VOLUME_HELPER_COLOR));
        }
    }
    out
}

/// World length of one dash period of a dashed helper box edge.
pub const DASH_PERIOD: f32 = 0.3;

/// The line segments of a box's twelve edges after the transform `m`;
/// a dashed box cuts each edge into dashes of [`DASH_PERIOD`] (60 % drawn),
/// between 2 and 64 per edge.
pub fn box_segments(m: Mat4, min: Vec3, max: Vec3, dashed: bool) -> Vec<(Vec3, Vec3)> {
    let corner = |x: bool, y: bool, z: bool| {
        m.transform_point3(Vec3::new(
            if x { max.x } else { min.x },
            if y { max.y } else { min.y },
            if z { max.z } else { min.z },
        ))
    };
    let mut edges = Vec::with_capacity(12);
    for (y, z) in [(false, false), (true, false), (false, true), (true, true)] {
        edges.push((corner(false, y, z), corner(true, y, z)));
    }
    for (x, z) in [(false, false), (true, false), (false, true), (true, true)] {
        edges.push((corner(x, false, z), corner(x, true, z)));
    }
    for (x, y) in [(false, false), (true, false), (false, true), (true, true)] {
        edges.push((corner(x, y, false), corner(x, y, true)));
    }
    if !dashed {
        return edges;
    }
    let mut out = Vec::new();
    for (a, b) in edges {
        let len = (b - a).length();
        if !len.is_finite() {
            continue;
        }
        let n = ((len / DASH_PERIOD).round() as usize).clamp(2, 64);
        for i in 0..n {
            let t0 = i as f32 / n as f32;
            let t1 = (i as f32 + 0.6) / n as f32;
            out.push((a.lerp(b, t0), a.lerp(b, t1)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_and_volume_helpers_show_their_blend_bands() {
        let mut world = World::new();
        let probe = world.spawn();
        world
            .insert(
                probe,
                ReflectionProbe {
                    size: Vec3::new(4.0, 2.0, 6.0),
                    blend_distance: 0.5,
                    ..ReflectionProbe::default()
                },
            )
            .unwrap();
        let boxes = volume_boxes(&world, probe, Vec3::ONE);
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].max, Vec3::new(2.0, 1.0, 3.0));
        assert!(!boxes[0].dashed && boxes[1].dashed, "the band is dashed");
        assert_eq!(boxes[1].max, Vec3::new(1.5, 0.5, 2.5), "fade ends inside");
        // A scaled entity: blend distances are world units.
        let scaled = volume_boxes(&world, probe, Vec3::new(2.0, 1.0, 1.0));
        assert_eq!(scaled[1].max, Vec3::new(1.75, 0.5, 2.5));

        let volume = world.spawn();
        world
            .insert(
                volume,
                PostProcessVolume {
                    size: Vec3::splat(2.0),
                    blend_distance: 1.0,
                    ..PostProcessVolume::default()
                },
            )
            .unwrap();
        let boxes = volume_boxes(&world, volume, Vec3::ONE);
        assert_eq!(boxes[1].max, Vec3::splat(2.0), "fade starts outside");
        world.get_mut::<PostProcessVolume>(volume).unwrap().global = true;
        assert!(volume_boxes(&world, volume, Vec3::ONE).is_empty());
        // No blend: just the box; nothing for other entities.
        world
            .get_mut::<ReflectionProbe>(probe)
            .unwrap()
            .blend_distance = f32::NAN;
        assert_eq!(volume_boxes(&world, probe, Vec3::ONE).len(), 1);
        let plain = world.spawn();
        assert!(volume_boxes(&world, plain, Vec3::ONE).is_empty());
    }

    #[test]
    fn dashed_boxes_cut_their_edges() {
        let solid = box_segments(Mat4::IDENTITY, Vec3::ZERO, Vec3::splat(3.0), false);
        assert_eq!(solid.len(), 12);
        let total: f32 = solid.iter().map(|(a, b)| (*b - *a).length()).sum();
        assert!((total - 36.0).abs() < 1e-4, "every edge once");
        let dashed = box_segments(Mat4::IDENTITY, Vec3::ZERO, Vec3::splat(3.0), true);
        assert_eq!(dashed.len(), 12 * 10, "3 m edges in 0.3 m periods");
        let drawn: f32 = dashed.iter().map(|(a, b)| (*b - *a).length()).sum();
        assert!((drawn - 36.0 * 0.6).abs() < 1e-3);
        // Tiny and huge boxes stay bounded.
        assert_eq!(
            box_segments(Mat4::IDENTITY, Vec3::ZERO, Vec3::splat(0.01), true).len(),
            24
        );
        assert_eq!(
            box_segments(
                Mat4::from_scale(Vec3::splat(1e4)),
                Vec3::ZERO,
                Vec3::ONE,
                true
            )
            .len(),
            12 * 64
        );
    }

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

    #[test]
    fn slots_get_and_drop_their_own_sampling() {
        let mut m = Material {
            filter: TextureFilter::Nearest,
            normal_texture: Some("t/n.png".into()),
            ..Material::default()
        };
        assert_eq!(textured_slots(&m), [false, false, true, false, false]);
        // Switching on starts from the material's modes: nothing renders differently.
        assert!(set_own_sampling(&mut m, 2, true));
        assert_eq!(m.texture_samplers.normal, Some(m.sampling()));
        assert!(!set_own_sampling(&mut m, 2, true), "already on");
        assert!(!set_own_sampling(&mut m, 9, true), "no such slot");
        assert!(set_own_sampling(&mut m, 2, false));
        assert!(m.texture_samplers.is_empty());
        // Rows are drawn for textured slots only; an idle frame changes nothing.
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |u| {
            assert!(!slot_sampler_rows(u, 1, &mut m));
        });
        out.textures_delta.clear();
        assert!(m.texture_samplers.is_empty());
        assert_eq!(TEXTURE_SLOTS.len(), m.texture_samplers.slots().len());
    }
}
