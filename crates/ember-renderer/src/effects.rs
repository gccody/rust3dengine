//! Look-development extras that are not plain physically based shading: stylised (toon)
//! materials with rim light and outlines, and box-projected reflection probes.
//!
//! Both exist because a forward PBR renderer lit only by the sky looks wrong in two common
//! situations: indoor or enclosed spaces reflect a sky they cannot see (probes capture the
//! surroundings instead), and stylised games want hard-banded light and ink outlines rather
//! than photorealism (stylised shading replaces the BRDF per material, so both looks can
//! share one scene). Everything here is plain data; the GPU side lives in the renderer.

use glam::{Mat4, Vec3};

/// Stylised shading options of a material. The default is plain PBR shading with no rim
/// light and no outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StylizedShading {
    /// Number of lit bands above the dark tone (`0` keeps physically based shading; `1` is a
    /// classic two-tone cel look). Clamped to `0..=16`.
    pub toon_bands: u32,
    /// Softness of the band edges (`0` hard, `1` very soft).
    pub band_smoothness: f32,
    /// Strength of the hard toon highlight (`0` none). Only used with `toon_bands > 0`.
    pub toon_specular: f32,
    /// Linear color of the rim (fresnel) light, multiplied by `rim_strength`.
    pub rim_color: Vec3,
    /// Rim light strength (`0` off). Works with PBR and toon shading.
    pub rim_strength: f32,
    /// Rim falloff exponent (larger = thinner rim).
    pub rim_power: f32,
    /// Outline width in pixels (`0` off). Drawn as an inverted hull extruded in screen space,
    /// so the width stays constant with distance. Opaque and alpha-tested draws only.
    pub outline_width: f32,
    /// Linear outline color.
    pub outline_color: Vec3,
}

impl Default for StylizedShading {
    fn default() -> Self {
        Self {
            toon_bands: 0,
            band_smoothness: 0.05,
            toon_specular: 0.0,
            rim_color: Vec3::ONE,
            rim_strength: 0.0,
            rim_power: 3.0,
            outline_width: 0.0,
            outline_color: Vec3::ZERO,
        }
    }
}

/// Largest number of toon bands.
pub const MAX_TOON_BANDS: u32 = 16;
/// Largest outline width in pixels.
pub const MAX_OUTLINE_WIDTH: f32 = 32.0;

impl StylizedShading {
    /// Whether the draw needs an outline pass.
    #[must_use]
    pub fn has_outline(&self) -> bool {
        self.outline_width.is_finite() && self.outline_width > 0.0
    }

    /// The three shader vectors `(toon, rim, outline)`, sanitized: toon = (bands, smoothness,
    /// specular, 0), rim = (color × strength, power), outline = (color, width).
    pub(crate) fn packed(&self) -> [[f32; 4]; 3] {
        let f = |v: f32, lo: f32, hi: f32, fallback: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                fallback
            }
        };
        let color = |c: Vec3, fallback: Vec3| {
            if c.is_finite() {
                c.clamp(Vec3::ZERO, Vec3::splat(64.0))
            } else {
                fallback
            }
        };
        let rim = color(self.rim_color, Vec3::ONE) * f(self.rim_strength, 0.0, 64.0, 0.0);
        let outline = color(self.outline_color, Vec3::ZERO);
        [
            [
                self.toon_bands.min(MAX_TOON_BANDS) as f32,
                f(self.band_smoothness, 0.0, 1.0, 0.05),
                f(self.toon_specular, 0.0, 16.0, 0.0),
                0.0,
            ],
            [rim.x, rim.y, rim.z, f(self.rim_power, 0.1, 64.0, 3.0)],
            [
                outline.x,
                outline.y,
                outline.z,
                f(self.outline_width, 0.0, MAX_OUTLINE_WIDTH, 0.0),
            ],
        ]
    }
}

/// Handle to a captured reflection probe (see [`crate::Renderer::capture_reflection_probe`]).
/// Generational like [`crate::MeshHandle`]: a destroyed probe's handle is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProbeHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

/// Most reflection probes a frame can shade: the largest
/// [`crate::RenderSettings::max_reflection_probes`].
pub const MAX_FRAME_PROBES: usize = 8;
/// Reflection probes shaded per frame by default (the most relevant ones are kept; see
/// [`crate::RenderSettings::max_reflection_probes`]).
pub const DEFAULT_FRAME_PROBES: usize = 4;
/// Smallest and largest cube face size of a probe capture.
pub const PROBE_RESOLUTION_RANGE: (u32, u32) = (16, 512);

/// A reflection probe volume of this frame.
///
/// Inside the volume the probe's prefiltered cubemap replaces the sky's image-based
/// lighting (specular and diffuse). With `box_projection` reflections are parallax
/// corrected against the volume's box, so a room's walls line up with the reflections of a
/// probe captured in its middle. Overlapping probes blend by priority, then size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReflectionProbeDesc {
    /// The captured cubemap.
    pub probe: ProbeHandle,
    /// Maps the unit box `[-1, 1]³` to the world (centre, rotation and half extents).
    pub transform: Mat4,
    /// World position the cubemap was captured from (the parallax reference).
    pub capture_position: Vec3,
    /// Parallax-correct reflections against the box.
    pub box_projection: bool,
    /// Distance inside the box over which the probe fades in (world units, `0` = hard edge).
    pub blend_distance: f32,
    /// Brightness multiplier of the captured light.
    pub intensity: f32,
    /// Higher priorities win where volumes overlap (then the smaller volume).
    pub priority: i32,
}

impl ReflectionProbeDesc {
    /// The world-space bounding box of the volume (`None` for degenerate transforms).
    #[must_use]
    pub fn world_bounds(&self) -> Option<crate::Aabb> {
        if !self.transform.is_finite() || self.transform.determinant().abs() < 1e-12 {
            return None;
        }
        Some(
            crate::Aabb {
                min: Vec3::splat(-1.0),
                max: Vec3::ONE,
            }
            .transformed(&self.transform),
        )
    }

    /// World half extents along the box axes.
    #[must_use]
    pub fn half_extents(&self) -> Vec3 {
        Vec3::new(
            self.transform.x_axis.truncate().length(),
            self.transform.y_axis.truncate().length(),
            self.transform.z_axis.truncate().length(),
        )
    }
}

/// Picks at most `max` probes (at most [`MAX_FRAME_PROBES`]) for a frame and returns their
/// indices in blend order.
///
/// *Which* probes are kept depends on the camera: those whose volume passes `visible`,
/// ranked by priority (highest first), then distance from `eye` to the volume (inside
/// first), then volume (smallest first), then submission order. The returned *order*,
/// which the shader layers from first to last, does not: priority (highest first), then
/// volume (smallest first), then submission order. So a small probe nested in a big one
/// wins inside its box wherever the camera is, and walking into it does not pop.
#[must_use]
pub fn select_probes(
    probes: &[ReflectionProbeDesc],
    eye: Vec3,
    visible: &dyn Fn(&crate::Aabb) -> bool,
    max: usize,
) -> Vec<usize> {
    rank_boxes(
        probes
            .iter()
            .map(|p| (p.priority, p.world_bounds(), p.half_extents())),
        eye,
        visible,
        max.min(MAX_FRAME_PROBES),
    )
}

/// Ranks boxes `(priority, world bounds, half extents)` for a frame (see
/// [`select_probes`]) and returns at most `max` indices in blend order. Boxes without
/// bounds (degenerate transforms) or failing `visible` are skipped.
pub(crate) fn rank_boxes(
    boxes: impl Iterator<Item = (i32, Option<crate::Aabb>, Vec3)>,
    eye: Vec3,
    visible: &dyn Fn(&crate::Aabb) -> bool,
    max: usize,
) -> Vec<usize> {
    let mut ranked: Vec<(i32, f32, f32, usize)> = boxes
        .enumerate()
        .filter_map(|(i, (priority, bounds, h))| {
            let bounds = bounds?;
            if !visible(&bounds) {
                return None;
            }
            let closest = eye.clamp(bounds.min, bounds.max);
            Some((priority, (closest - eye).length(), h.x * h.y * h.z, i))
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.total_cmp(&b.1))
            .then(a.2.total_cmp(&b.2))
            .then(a.3.cmp(&b.3))
    });
    ranked.truncate(max);
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.2.total_cmp(&b.2)).then(a.3.cmp(&b.3)));
    ranked.into_iter().map(|r| r.3).collect()
}

/// The camera basis `(forward, up)` used to render cube face `face` (`+X, −X, +Y, −Y, +Z,
/// −Z`) of a probe capture.
#[must_use]
pub fn cube_face_basis(face: usize) -> (Vec3, Vec3) {
    match face {
        0 => (Vec3::X, Vec3::Y),
        1 => (Vec3::NEG_X, Vec3::Y),
        2 => (Vec3::Y, Vec3::Z),
        3 => (Vec3::NEG_Y, Vec3::Z),
        4 => (Vec3::Z, Vec3::Y),
        _ => (Vec3::NEG_Z, Vec3::Y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylized_values_are_sanitized() {
        let s = StylizedShading {
            toon_bands: 1000,
            band_smoothness: f32::NAN,
            toon_specular: -1.0,
            rim_color: Vec3::new(f32::INFINITY, 1.0, 1.0),
            rim_strength: 2.0,
            rim_power: 0.0,
            outline_width: 1e9,
            outline_color: Vec3::new(0.1, 0.2, 0.3),
        };
        let [toon, rim, outline] = s.packed();
        assert_eq!(toon, [16.0, 0.05, 0.0, 0.0]);
        assert_eq!(rim, [2.0, 2.0, 2.0, 0.1]);
        assert_eq!(outline, [0.1, 0.2, 0.3, MAX_OUTLINE_WIDTH]);
        assert!(s.has_outline());
        assert!(!StylizedShading::default().has_outline());
        assert_eq!(
            StylizedShading::default().packed()[0][0],
            0.0,
            "PBR by default"
        );
    }

    #[test]
    fn cube_face_cameras_cover_every_axis() {
        // `ibl_faces.wgsl` mirrors this table: six orthonormal cameras, one per axis.
        let mut forwards: Vec<_> = (0..6).map(|f| cube_face_basis(f).0).collect();
        for face in 0..6 {
            let (forward, up) = cube_face_basis(face);
            assert!(forward.dot(up).abs() < 1e-6 && up.is_normalized());
        }
        forwards.dedup();
        assert_eq!(forwards.len(), 6);
        assert_eq!(forwards.iter().copied().sum::<Vec3>(), Vec3::ZERO);
    }

    fn probe(center: Vec3, half: f32, priority: i32) -> ReflectionProbeDesc {
        ReflectionProbeDesc {
            probe: ProbeHandle {
                index: 0,
                generation: 0,
            },
            transform: Mat4::from_scale_rotation_translation(
                Vec3::splat(half),
                glam::Quat::IDENTITY,
                center,
            ),
            capture_position: center,
            box_projection: true,
            blend_distance: 0.5,
            intensity: 1.0,
            priority,
        }
    }

    #[test]
    fn probe_selection_ranks_priority_distance_and_size() {
        let probes = [
            probe(Vec3::new(50.0, 0.0, 0.0), 1.0, 0),
            probe(Vec3::ZERO, 10.0, 0),
            probe(Vec3::ZERO, 2.0, 0),
            probe(Vec3::new(30.0, 0.0, 0.0), 1.0, 5),
            probe(Vec3::new(5.0, 0.0, 0.0), 1.0, 0),
            ReflectionProbeDesc {
                transform: Mat4::ZERO,
                ..probe(Vec3::ZERO, 1.0, 9)
            },
        ];
        let all = |_: &crate::Aabb| true;
        let picked = select_probes(&probes, Vec3::ZERO, &all, DEFAULT_FRAME_PROBES);
        // Kept: priority first, then the two containing the eye, then the nearest (the far
        // probe 0 is dropped). Blend order: priority, then size, whatever the distance.
        assert_eq!(picked, vec![3, 4, 2, 1]);
        // A smaller budget keeps the best ranked, a larger one adds the far probe (the
        // degenerate one never counts), and the budget never passes the hard cap.
        assert_eq!(select_probes(&probes, Vec3::ZERO, &all, 2), vec![3, 2]);
        assert_eq!(
            select_probes(&probes, Vec3::ZERO, &all, 8),
            vec![3, 0, 4, 2, 1]
        );
        assert!(select_probes(&probes, Vec3::ZERO, &all, 0).is_empty());
        let many: Vec<_> = (0..12)
            .map(|i| probe(Vec3::new(i as f32 * 3.0, 0.0, 0.0), 1.0, 0))
            .collect();
        assert_eq!(
            select_probes(&many, Vec3::ZERO, &all, usize::MAX).len(),
            MAX_FRAME_PROBES
        );
        // A small probe nested in a big one is layered first from inside and outside it.
        let nested = [probe(Vec3::ZERO, 10.0, 0), probe(Vec3::ZERO, 1.5, 0)];
        for eye in [
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 4.0),
            Vec3::new(0.0, 0.0, 40.0),
        ] {
            assert_eq!(
                select_probes(&nested, eye, &all, DEFAULT_FRAME_PROBES),
                vec![1, 0],
                "eye {eye}"
            );
        }
        let none = |_: &crate::Aabb| false;
        assert!(select_probes(&probes, Vec3::ZERO, &none, DEFAULT_FRAME_PROBES).is_empty());
        assert_eq!(probes[1].half_extents(), Vec3::splat(10.0));
        assert!(probes[5].world_bounds().is_none());
    }
}
