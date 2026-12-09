//! Color science helpers shared by lights and color grading: black-body color temperature,
//! white balance and conversions between photometric units and the renderer's light units.
//!
//! Everything works in linear Rec.709/sRGB primaries, the renderer's working space. The
//! functions are pure CPU code: lights are converted once per frame on the CPU, and the white
//! balance matrix is uploaded to the tonemap pass, so the shaders stay branch-free.

use glam::{Mat3, Vec3};

/// Lowest color temperature accepted by [`kelvin_to_linear_rgb`] (Kelvin).
pub const MIN_KELVIN: f32 = 1000.0;
/// Highest color temperature accepted by [`kelvin_to_linear_rgb`] (Kelvin).
pub const MAX_KELVIN: f32 = 40000.0;

/// Rec.709 luminance of a linear color.
#[must_use]
pub fn luminance(c: Vec3) -> f32 {
    c.dot(Vec3::new(0.2126, 0.7152, 0.0722))
}

/// CIE 1931 chromaticity of a black body (Planckian locus, Kim et al. 2002 cubic spline),
/// valid for 1667 K – 25000 K and clamped outside.
fn planckian_xy(kelvin: f32) -> (f64, f64) {
    let t = f64::from(kelvin.clamp(1667.0, 25000.0));
    let (t2, t3) = (t * t, t * t * t);
    let x = if t <= 4000.0 {
        -0.266_123_9e9 / t3 - 0.234_358_9e6 / t2 + 0.877_695_6e3 / t + 0.179_910
    } else {
        -3.025_846_9e9 / t3 + 2.107_037_9e6 / t2 + 0.222_634_7e3 / t + 0.240_390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if t <= 2222.0 {
        -1.106_381_4 * x3 - 1.348_110_20 * x2 + 2.185_558_32 * x - 0.202_196_83
    } else if t <= 4000.0 {
        -0.954_947_6 * x3 - 1.374_185_93 * x2 + 2.091_370_15 * x - 0.167_488_67
    } else {
        3.081_758_0 * x3 - 5.873_386_70 * x2 + 3.751_129_97 * x - 0.370_014_83
    };
    (x, y)
}

/// CIE XYZ (D65) to linear sRGB.
fn xyz_to_linear_srgb(x: f64, y: f64, z: f64) -> Vec3 {
    Vec3::new(
        (3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z) as f32,
        (-0.969_266_0 * x + 1.876_010_8 * y + 0.041_556_0 * z) as f32,
        (0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z) as f32,
    )
}

/// The linear RGB color of a black body at `kelvin` (clamped to
/// [`MIN_KELVIN`]`..=`[`MAX_KELVIN`]; non-finite input gives 6500 K), normalized to
/// luminance 1 so it can multiply a light's color without changing its brightness.
/// Channels outside the sRGB gamut are clamped to zero before normalizing.
///
/// 6500 K is close to white; lower temperatures are warmer (candle ≈ 1900 K, tungsten
/// ≈ 2700–3200 K), higher ones bluer (overcast sky ≈ 7000–10000 K).
#[must_use]
pub fn kelvin_to_linear_rgb(kelvin: f32) -> Vec3 {
    let kelvin = if kelvin.is_finite() {
        kelvin.clamp(MIN_KELVIN, MAX_KELVIN)
    } else {
        6500.0
    };
    let (x, y) = planckian_xy(kelvin);
    let rgb = xyz_to_linear_srgb(x / y, 1.0, (1.0 - x - y) / y).max(Vec3::ZERO);
    let lum = luminance(rgb);
    if lum > 1e-6 && rgb.is_finite() {
        rgb / lum
    } else {
        Vec3::ONE
    }
}

/// Stephen Hill's fitted ACES (RRT + ODT) curve on linear Rec.709, the CPU twin of the
/// tonemap shader's `aces_fitted` (used to document and test the shader's curves).
#[must_use]
pub fn aces_fitted(color: Vec3) -> Vec3 {
    let input = Mat3::from_cols(
        Vec3::new(0.59719, 0.07600, 0.02840),
        Vec3::new(0.35458, 0.90834, 0.13383),
        Vec3::new(0.04823, 0.01566, 0.83777),
    );
    let output = Mat3::from_cols(
        Vec3::new(1.60475, -0.10208, -0.00327),
        Vec3::new(-0.53108, 1.10813, -0.07276),
        Vec3::new(-0.07367, -0.00605, 1.07602),
    );
    let v = input * color;
    let a = v * (v + 0.024_578_6) - 0.000_090_537;
    let b = v * (0.983_729 * v + 0.432_951) + 0.238_081;
    (output * (a / b)).clamp(Vec3::ZERO, Vec3::ONE)
}

/// Peak brightness (in exposed scene units) where the hue-preserving tonemapper starts to
/// blend towards white.
pub const HUE_PRESERVING_WHITE_START: f32 = 4.0;

/// The largest half-float value; the tone-map shader clamps scene colour to it.
const MAX_HALF: f32 = 65504.0;

/// The hue-preserving tonemapper (CPU twin of the shader's `hue_preserving`): the ACES curve
/// applied to the brightest channel and the colour scaled with it, so the ratio between the
/// channels (hue and saturation) survives. ACES and AgX map each channel on its own, which
/// pushes bright saturated colours (an orange emissive of 20) towards yellow and white; this
/// keeps them orange. Far beyond the display range (peak above
/// [`HUE_PRESERVING_WHITE_START`]) the colour blends gently towards white (at most half way),
/// so extreme highlights still read as bright.
#[must_use]
pub fn hue_preserving_tonemap(color: Vec3) -> Vec3 {
    // The tone-map shader clamps its input to the half-float range first
    // (`clamp(c, 0, 65504)`), so an infinite channel is very bright, not
    // black. NaN counts as 0.
    let c = Vec3::from_array(color.to_array().map(|v| {
        if v.is_nan() {
            0.0
        } else {
            v.clamp(0.0, MAX_HALF)
        }
    }));
    let peak = c.max_element();
    if peak <= 1e-6 {
        return Vec3::ZERO;
    }
    let mapped = aces_fitted(Vec3::splat(peak)).y;
    let ratio = c / peak;
    let white = 1.0 - (-(peak - HUE_PRESERVING_WHITE_START).max(0.0) / 64.0).exp();
    let ratio = ratio.lerp(Vec3::ONE, white * 0.5);
    (ratio * mapped).clamp(Vec3::ZERO, Vec3::ONE)
}

// Linear Rec.709 <-> LMS (the CAT matrices used by Unity's white balance).
const LIN_TO_LMS: [[f32; 3]; 3] = [
    [3.904_05e-1, 5.499_41e-1, 8.926_32e-3],
    [7.084_16e-2, 9.631_72e-1, 1.357_75e-3],
    [2.310_82e-2, 1.280_21e-1, 9.362_45e-1],
];
const LMS_TO_LIN: [[f32; 3]; 3] = [
    [2.858_47, -1.628_79, -2.489_10e-2],
    [-2.101_82e-1, 1.158_20, 3.242_81e-4],
    [-4.181_20e-2, -1.181_69e-1, 1.068_67],
];

/// Builds a column-major matrix from row-major rows.
fn from_rows(r: [[f32; 3]; 3]) -> Mat3 {
    Mat3::from_cols_array_2d(&r).transpose()
}

/// LMS cone response of a chromaticity with luminance 1.
fn xy_to_lms(x: f32, y: f32) -> Vec3 {
    let big_y = 1.0;
    let big_x = big_y * x / y;
    let big_z = big_y * (1.0 - x - y) / y;
    Vec3::new(
        0.7328 * big_x + 0.4296 * big_y - 0.1624 * big_z,
        -0.7036 * big_x + 1.6975 * big_y + 0.0061 * big_z,
        0.0030 * big_x + 0.0136 * big_y + 0.9834 * big_z,
    )
}

/// Tony McMapface (Tomasz Stachowiak), the CPU twin of the shader's: the exposed
/// scene-linear color mapped through [`crate::lut::tony_mc_mapface_lut`] at `x / (x + 1)`
/// per channel. Returns display-linear values in `0..=1`. Middle grey (0.18) maps to about
/// 0.17; very bright saturated colours approach white without changing hue on the way.
#[must_use]
pub fn tony_mc_mapface(color: Vec3) -> Vec3 {
    let c = Vec3::from_array(color.to_array().map(|v| {
        if v.is_nan() {
            0.0
        } else {
            v.clamp(0.0, 65504.0)
        }
    }));
    crate::lut::tony_mc_mapface_lut().sample(c / (c + Vec3::ONE))
}

/// The white balance matrix (linear RGB → linear RGB) for a temperature and tint shift in
/// `-100..=100` (values are clamped; non-finite values count as 0). It is a von Kries
/// adaptation in LMS space from the shifted white point to D65; `(0, 0)` returns the exact
/// identity so neutral settings cost no precision.
///
/// Positive temperature warms the image (the scene is treated as if lit by a bluer
/// illuminant), positive tint adds magenta.
#[must_use]
pub fn white_balance_matrix(temperature: f32, tint: f32) -> Mat3 {
    let clean = |v: f32| {
        if v.is_finite() {
            v.clamp(-100.0, 100.0)
        } else {
            0.0
        }
    };
    let (temperature, tint) = (clean(temperature), clean(tint));
    if temperature == 0.0 && tint == 0.0 {
        return Mat3::IDENTITY;
    }
    let t1 = temperature / 65.0;
    let t2 = tint / 65.0;
    // Shift the white point along the daylight locus (x) and perpendicular to it (y).
    let x = 0.31271 - t1 * if t1 < 0.0 { 0.1 } else { 0.05 };
    let standard_y = 2.87 * x - 3.0 * x * x - 0.275_095_07;
    let y = standard_y + t2 * 0.05;
    let d65 = Vec3::new(0.949_237, 1.035_42, 1.087_28);
    let target = xy_to_lms(x, y);
    let coeffs = d65 / target;
    from_rows(LMS_TO_LIN) * Mat3::from_diagonal(coeffs) * from_rows(LIN_TO_LMS)
}

/// Luminous intensity (the renderer's point/spot `intensity` unit, ~candela) of a point light
/// emitting `lumens` uniformly in all directions: `Φ / 4π`.
#[must_use]
pub fn point_intensity_from_lumens(lumens: f32) -> f32 {
    lumens.max(0.0) / (4.0 * std::f32::consts::PI)
}

/// Luminous intensity of a spot light that concentrates `lumens` into a cone of half-angle
/// `outer_angle` radians: `Φ / (2π (1 − cos θ))`.
#[must_use]
pub fn spot_intensity_from_lumens(lumens: f32, outer_angle: f32) -> f32 {
    let solid_angle = 2.0 * std::f32::consts::PI * (1.0 - outer_angle.clamp(1e-3, 3.1).cos());
    lumens.max(0.0) / solid_angle.max(1e-6)
}

/// Exposure multiplier for a photographic exposure value at ISO 100 (`EV100`), using the
/// saturation-based sensitivity model: `1 / (1.2 · 2^EV100)`. Only meaningful when lights are
/// authored in physical units (lux, candela); the default scenes use relative units with an
/// exposure of 1.
#[must_use]
pub fn exposure_from_ev100(ev100: f32) -> f32 {
    1.0 / (1.2 * 2f32.powf(ev100.clamp(-20.0, 30.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hue_preserving_tonemap_keeps_bright_colours_saturated() {
        let orange = Vec3::new(20.0, 5.0, 0.5);
        let aces = aces_fitted(orange);
        let hue = hue_preserving_tonemap(orange);
        // ACES pushes a bright orange towards yellow-white: green catches up with red.
        assert!(aces.y / aces.x > 0.85, "{aces}");
        // Hue-preserving keeps the channel ratio close to the input's 0.25.
        assert!(hue.y / hue.x < 0.4, "{hue}");
        assert!(
            hue.x > 0.95,
            "the brightest channel still reaches the top: {hue}"
        );
        // Grey maps exactly like ACES; black and garbage are black.
        let grey = Vec3::splat(0.18);
        assert!((hue_preserving_tonemap(grey) - aces_fitted(grey)).length() < 1e-5);
        assert_eq!(hue_preserving_tonemap(Vec3::ZERO), Vec3::ZERO);
        assert_eq!(hue_preserving_tonemap(Vec3::splat(f32::NAN)), Vec3::ZERO);
        // Like the shader (which clamps to the half-float range first), an
        // infinite channel is as bright as 65504, not black.
        let inf = hue_preserving_tonemap(Vec3::new(f32::INFINITY, 0.0, 0.0));
        assert_eq!(inf, hue_preserving_tonemap(Vec3::new(65504.0, 0.0, 0.0)));
        assert!(inf.x > 0.95, "{inf}");
        assert_eq!(
            hue_preserving_tonemap(Vec3::new(-1.0, -2.0, 0.0)),
            Vec3::ZERO
        );
        // Monotonic in brightness.
        let mut last = 0.0;
        for i in 1..200 {
            let v = hue_preserving_tonemap(Vec3::new(1.0, 0.3, 0.1) * i as f32 * 0.25).x;
            assert!(v >= last - 1e-6, "{i}");
            last = v;
        }
    }

    #[test]
    fn kelvin_matches_known_colors() {
        // ~6500 K is nearly white.
        let d65 = kelvin_to_linear_rgb(6500.0);
        assert!((d65 - Vec3::ONE).abs().max_element() < 0.08, "{d65}");
        // Warm light is red-heavy, cold light blue-heavy.
        let warm = kelvin_to_linear_rgb(2700.0);
        assert!(warm.x > warm.y && warm.y > warm.z, "{warm}");
        let cold = kelvin_to_linear_rgb(12000.0);
        assert!(cold.z > cold.y && cold.y > cold.x, "{cold}");
        // Luminance normalized, never negative, garbage tolerated.
        for k in [
            500.0,
            1000.0,
            1900.0,
            4000.0,
            6500.0,
            25000.0,
            90000.0,
            f32::NAN,
        ] {
            let c = kelvin_to_linear_rgb(k);
            assert!(c.min_element() >= 0.0 && c.is_finite(), "{k}: {c}");
            assert!((luminance(c) - 1.0).abs() < 1e-4, "{k}: {c}");
        }
        assert_eq!(kelvin_to_linear_rgb(f32::NAN), kelvin_to_linear_rgb(6500.0));
        // Monotonic: hotter is always bluer.
        let mut last = 0.0;
        for k in (1000..20000).step_by(500) {
            let c = kelvin_to_linear_rgb(k as f32);
            let ratio = c.z / c.x.max(1e-6);
            assert!(ratio >= last, "{k}");
            last = ratio;
        }
    }

    #[test]
    fn white_balance_is_identity_when_neutral() {
        assert_eq!(white_balance_matrix(0.0, 0.0), Mat3::IDENTITY);
        assert_eq!(
            white_balance_matrix(f32::NAN, f32::INFINITY),
            Mat3::IDENTITY
        );
        // A tiny shift stays close to identity (the CAT is continuous).
        let m = white_balance_matrix(0.01, 0.0);
        assert!(m.abs_diff_eq(Mat3::IDENTITY, 0.01), "{m}");
    }

    #[test]
    fn white_balance_shifts_in_the_expected_direction() {
        let grey = Vec3::splat(0.5);
        let warm = white_balance_matrix(50.0, 0.0) * grey;
        assert!(warm.x > warm.z, "warm {warm}");
        let cool = white_balance_matrix(-50.0, 0.0) * grey;
        assert!(cool.z > cool.x, "cool {cool}");
        let magenta = white_balance_matrix(0.0, 60.0) * grey;
        assert!(
            magenta.y < magenta.x && magenta.y < magenta.z,
            "magenta {magenta}"
        );
        let green = white_balance_matrix(0.0, -60.0) * grey;
        assert!(green.y > green.x && green.y > green.z, "green {green}");
        // Out-of-range input is clamped, not extrapolated.
        assert_eq!(
            white_balance_matrix(1000.0, 0.0),
            white_balance_matrix(100.0, 0.0)
        );
    }

    #[test]
    fn photometric_conversions() {
        let p = point_intensity_from_lumens(800.0);
        assert!((p - 63.66).abs() < 0.01);
        // A hemisphere spot (90°) concentrates twice the point intensity.
        let s = spot_intensity_from_lumens(800.0, std::f32::consts::FRAC_PI_2);
        assert!((s - 2.0 * p).abs() < 0.01);
        assert_eq!(point_intensity_from_lumens(-5.0), 0.0);
        assert!(spot_intensity_from_lumens(100.0, 0.0).is_finite());
        // EV100 15 (sunny 16) ≈ 2.5e-5.
        assert!((exposure_from_ev100(15.0) - 2.543e-5).abs() < 1e-7);
        assert!(exposure_from_ev100(f32::INFINITY).is_finite());
    }
}
