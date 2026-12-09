//! Linearly transformed cosine (LTC) tables for area-light specular.
//!
//! An area light's GGX highlight is the integral of the BRDF over the light's polygon. Heitz,
//! Dupuy, Hill and Neubelt ("Real-Time Polygonal-Light Shading with Linearly Transformed
//! Cosines", SIGGRAPH 2016) fit, for every roughness and view angle, a 3×3 matrix that turns
//! the GGX lobe into a clamped cosine; transforming the polygon by the inverse matrix turns
//! the integral into a polygon's form factor, which has a closed form. The fit is a 64×64
//! table of the four non-trivial inverse matrix entries plus a second table with the lobe's
//! magnitude, its Fresnel weight and the horizon-clipped sphere form factor. It is embedded
//! unchanged (`luts/ltc.bin`, provenance and licence in `luts/LICENSE-ltc`, converted by
//! `tools/make_ltc_table.py`).
//!
//! The renderer stores the tables as layers 1 and 2 of the BRDF lookup texture (layer 0 is
//! the split-sum table), so the forward shader gains no texture binding: it already uses all
//! 16 sampled textures WebGPU allows. That texture is half-float and 256² so the tables
//! are prepared here:
//!
//! * **Normalised.** The integral only depends on the *directions* of the transformed
//!   polygon, so the inverse matrix may be scaled freely. At low roughness its entries span
//!   ten orders of magnitude (down to 1e-10, which half floats flush to zero), so each texel's
//!   matrix (with its constant middle entry 1) is divided by its largest entry, and the
//!   scaled middle entry travels in the second table's unused channel.
//! * **Resampled** bilinearly onto the BRDF table's 256² grid, texel `j` holding the
//!   parameter `j / 255`, so sampling the 256² texture reproduces the fit's own bilinear
//!   lookup.

use half::f16;

/// Edge of the fitted tables.
pub(crate) const LTC_FIT_SIZE: usize = 64;

/// The fit: `g_ltc_1` then `g_ltc_2`, each `64 × 64` RGBA little-endian f32, row-major with
/// roughness along x and `sqrt(1 − cos θ)` along y.
const LTC_FIT: &[u8] = include_bytes!("luts/ltc.bin");

/// Texels of one fitted table.
const FIT_TEXELS: usize = LTC_FIT_SIZE * LTC_FIT_SIZE;

/// RGBA value `i` (0..4096) of fitted table `table` (0 or 1).
fn fit_texel(table: usize, i: usize) -> [f32; 4] {
    let at = (table * FIT_TEXELS + i) * 16;
    std::array::from_fn(|c| {
        let b = &LTC_FIT[at + c * 4..at + c * 4 + 4];
        f32::from_le_bytes([b[0], b[1], b[2], b[3]])
    })
}

/// The two tables as stored on the GPU, at the fit's resolution: the inverse matrix
/// entries `(m00, m02, m20, m22) / s`, and `(magnitude, fresnel, 1 / s, sphere)`, where `s`
/// is the largest magnitude among the matrix entries and its middle 1.
fn normalized_fit() -> [Vec<[f32; 4]>; 2] {
    let mut matrices = Vec::with_capacity(FIT_TEXELS);
    let mut extra = Vec::with_capacity(FIT_TEXELS);
    for i in 0..FIT_TEXELS {
        let m = fit_texel(0, i);
        let e = fit_texel(1, i);
        let s = m.iter().fold(1.0f32, |s, v| s.max(v.abs()));
        matrices.push(m.map(|v| v / s));
        extra.push([e[0], e[1], 1.0 / s, e[3]]);
    }
    [matrices, extra]
}

/// `table` (64² texels) sampled bilinearly at parameters `(u, v)` in `0..=1`.
fn bilinear(table: &[[f32; 4]], u: f32, v: f32) -> [f32; 4] {
    let last = (LTC_FIT_SIZE - 1) as f32;
    let (x, y) = (u.clamp(0.0, 1.0) * last, v.clamp(0.0, 1.0) * last);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = (
        (x0 + 1).min(LTC_FIT_SIZE - 1),
        (y0 + 1).min(LTC_FIT_SIZE - 1),
    );
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |x: usize, y: usize| table[y * LTC_FIT_SIZE + x];
    std::array::from_fn(|c| {
        let top = at(x0, y0)[c] * (1.0 - fx) + at(x1, y0)[c] * fx;
        let bottom = at(x0, y1)[c] * (1.0 - fx) + at(x1, y1)[c] * fx;
        top * (1.0 - fy) + bottom * fy
    })
}

/// The two LTC layers of the BRDF lookup texture, `size²` half-float RGBA texels each
/// (row-major, roughness along x), normalised and resampled as the module docs describe.
pub(crate) fn ltc_layers(size: u32) -> [Vec<u16>; 2] {
    let size = size.max(2) as usize;
    let last = (size - 1) as f32;
    normalized_fit().map(|table| {
        let mut out = Vec::with_capacity(size * size * 4);
        for y in 0..size {
            for x in 0..size {
                let texel = bilinear(&table, x as f32 / last, y as f32 / last);
                out.extend(texel.map(|v| f16::from_f32(v).to_bits()));
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn half(v: u16) -> f32 {
        f16::from_bits(v).to_f32()
    }

    #[test]
    fn the_embedded_fit_is_the_published_one() {
        assert_eq!(LTC_FIT.len(), 2 * FIT_TEXELS * 16);
        // Spot checks against `fit/results/ltc.js` of selfshadow/ltc_code.
        assert_eq!(fit_texel(0, 0), [1.0, 0.0, 0.0, 2e-05]);
        assert_eq!(fit_texel(0, 63), [1.0, 0.0, 0.0, 1.12813]);
        assert_eq!(
            fit_texel(0, 32 * 64 + 32),
            [0.626092, -0.219644, 0.531595, 0.312202]
        );
        assert_eq!(fit_texel(1, 63 * 64 + 63), [0.932164, 0.0471899, 0.0, 1.0]);
        for i in 0..FIT_TEXELS {
            for t in 0..2 {
                assert!(fit_texel(t, i).iter().all(|v| v.is_finite()), "{t} {i}");
            }
        }
    }

    #[test]
    fn normalised_matrices_are_the_fit_up_to_scale_and_fit_half_floats() {
        let [matrices, extra] = normalized_fit();
        for i in 0..FIT_TEXELS {
            let m = fit_texel(0, i);
            let inv_s = extra[i][2];
            assert!(inv_s > 0.0 && inv_s <= 1.0, "{i}: {inv_s}");
            // The middle entry was 1: scaling back by s recovers every entry.
            for c in 0..4 {
                let back = matrices[i][c] / inv_s;
                assert!(
                    (back - m[c]).abs() <= 1e-5 * m[c].abs().max(1.0),
                    "{i}: {back} vs {m:?}"
                );
            }
            // The largest scaled entry is 1, so none overflows or is lost to half precision.
            let largest = matrices[i].iter().fold(inv_s, |a, v| a.max(v.abs()));
            assert!((largest - 1.0).abs() < 1e-6, "{i}: {largest}");
        }
    }

    #[test]
    fn resampled_layers_hit_the_fit_on_shared_grid_points() {
        let [matrices, extra] = ltc_layers(256);
        assert_eq!(matrices.len(), 256 * 256 * 4);
        assert_eq!(extra.len(), 256 * 256 * 4);
        let [m, e] = normalized_fit();
        // Texel 85 of 256 holds parameter 1/3, fit texel 21 of 64.
        for (x, fx) in [(0usize, 0usize), (85, 21), (170, 42), (255, 63)] {
            for (y, fy) in [(0usize, 0usize), (85, 21), (255, 63)] {
                for c in 0..4 {
                    let at = (y * 256 + x) * 4 + c;
                    let want = |t: &[[f32; 4]]| t[fy * 64 + fx][c];
                    let tol = |v: f32| 2e-3 * v.abs().max(1e-3);
                    assert!((half(matrices[at]) - want(&m)).abs() <= tol(want(&m)));
                    assert!((half(extra[at]) - want(&e)).abs() <= tol(want(&e)));
                }
            }
        }
        // Between grid points: a blend of the neighbours.
        let mid = half(extra[2 * 4]);
        let (a, b) = (e[0][0], e[1][0]);
        assert!(
            mid >= a.min(b) - 1e-3 && mid <= a.max(b) + 1e-3,
            "{mid} {a} {b}"
        );
    }
}
