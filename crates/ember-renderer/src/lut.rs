//! 3D color lookup tables for color grading, and the Tony McMapface display transform.
//!
//! Grading LUTs are authored in a color grading tool (Resolve's `.cube` export) or painted
//! over a neutral PNG strip (the Unreal/Unity convention: `size` slices of `size × size`
//! texels laid out horizontally, red along x, green along y, blue selecting the slice).
//! Parsing is CPU-only and bounded so untrusted files cannot allocate unbounded memory or
//! panic.
//!
//! A LUT's [`LutInput`] says what it was authored against, and so where the tonemap pass
//! applies it:
//!
//! * [`LutInput::Display`] (the default; what a LUT painted over a screenshot is): sRGB-encoded
//!   display values in, display values out, applied after the tone mapper as a final grade;
//! * [`LutInput::AcesCct`] (an *HDR* LUT): the exposed scene-linear image, converted to ACES
//!   AP1 primaries and encoded as ACEScct, in; sRGB-encoded display values out. ACEScct is a
//!   log encoding covering scene values up to 222 (+10 stops over middle grey) with even
//!   precision per stop, so a 33³ LUT holds a whole film look including its highlight
//!   rolloff. Such a LUT replaces the tone mapper (Unity HDRP's "External" tonemapping uses
//!   the same convention; Resolve exports it from an ACEScct timeline).
//!
//! [`tony_mc_mapface_lut`] is the 48³ table of Tomasz Stachowiak's Tony McMapface tone
//! mapper (MIT, see `luts/LICENSE-tony-mc-mapface`), stored as the RGB9E5 texels Bevy ships
//! and uploaded unchanged. Its input is `x / (x + 1)` of the exposed scene-linear color, its
//! output display-linear.

use glam::Vec3;

use crate::error::RenderError;
use crate::image_data::decode_rgba8_limited;

/// Smallest supported LUT edge.
pub const MIN_LUT_SIZE: u32 = 2;
/// Largest supported LUT edge (65 is the largest size common grading tools export).
pub const MAX_LUT_SIZE: u32 = 65;

/// What a LUT's input values are (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LutInput {
    /// sRGB-encoded display values after tonemapping: a grade on top of the tone mapper.
    #[default]
    Display,
    /// Exposed scene-linear color in ACEScct (AP1 primaries): an HDR LUT that replaces the
    /// tone mapper. Its output is sRGB-encoded display values.
    AcesCct,
}

/// Edge of the Tony McMapface LUT.
pub const TONY_MC_MAPFACE_SIZE: u32 = 48;

/// The Tony McMapface LUT as RGB9E5 texels (red fastest), as uploaded to the GPU.
pub(crate) const TONY_MC_MAPFACE_RGB9E5: &[u8] = include_bytes!("luts/tony_mc_mapface.rgb9e5");

/// Linear Rec.709 / sRGB primaries (D65) to ACES AP1 (D60, Bradford adaptation), rows.
const REC709_TO_AP1: [[f32; 3]; 3] = [
    [0.613_097_4, 0.339_523_1, 0.047_379_45],
    [0.070_193_72, 0.916_353_9, 0.013_452_4],
    [0.020_615_59, 0.109_569_8, 0.869_814_6],
];

/// The inverse of [`REC709_TO_AP1`], rows.
const AP1_TO_REC709: [[f32; 3]; 3] = [
    [1.705_051, -0.621_792_1, -0.083_258_87],
    [-0.130_256_42, 1.140_804_7, -0.010_548_32],
    [-0.024_003_357, -0.128_968_98, 1.152_972_3],
];

fn mul3(m: &[[f32; 3]; 3], v: Vec3) -> Vec3 {
    Vec3::new(
        m[0][0] * v.x + m[0][1] * v.y + m[0][2] * v.z,
        m[1][0] * v.x + m[1][1] * v.y + m[1][2] * v.z,
        m[2][0] * v.x + m[2][1] * v.y + m[2][2] * v.z,
    )
}

/// ACEScct of a linear Rec.709 color (the encoding of [`LutInput::AcesCct`] LUTs; the shader
/// does the same). Negative AP1 components clamp to 0.
#[must_use]
pub fn acescct_from_linear(color: Vec3) -> Vec3 {
    let ap1 = mul3(&REC709_TO_AP1, color).max(Vec3::ZERO);
    Vec3::from_array(ap1.to_array().map(|x| {
        if x <= 0.007_812_5 {
            10.540_237 * x + 0.072_905_53
        } else {
            (x.log2() + 9.72) / 17.52
        }
    }))
}

/// Linear Rec.709 of an ACEScct color (the inverse of [`acescct_from_linear`] for colors
/// inside the Rec.709 gamut).
#[must_use]
pub fn linear_from_acescct(cct: Vec3) -> Vec3 {
    let ap1 = Vec3::from_array(cct.to_array().map(|c| {
        if c <= 0.155_251_14 {
            (c - 0.072_905_53) / 10.540_237
        } else {
            (c * 17.52 - 9.72).exp2()
        }
    }));
    mul3(&AP1_TO_REC709, ap1)
}

/// sRGB encoding of a linear value in `0..=1`.
#[must_use]
pub fn srgb_encode(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Linear value of an sRGB-encoded one in `0..=1`.
#[must_use]
pub fn srgb_decode(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Decodes one RGB9E5 texel (shared 5-bit exponent, 9-bit mantissas, red in the low bits).
fn rgb9e5_decode(v: u32) -> Vec3 {
    let scale = 2f32.powi((v >> 27) as i32 - 15 - 9);
    Vec3::new(
        (v & 0x1ff) as f32,
        ((v >> 9) & 0x1ff) as f32,
        ((v >> 18) & 0x1ff) as f32,
    ) * scale
}

/// The Tony McMapface LUT (decoded once). Its input is `x / (x + 1)` per channel of the
/// exposed scene-linear color, its output display-linear; see
/// [`crate::color::tony_mc_mapface`].
#[must_use]
pub fn tony_mc_mapface_lut() -> &'static ColorLut {
    static LUT: std::sync::OnceLock<ColorLut> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let n = TONY_MC_MAPFACE_SIZE;
        let entries: Vec<Vec3> = TONY_MC_MAPFACE_RGB9E5
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| rgb9e5_decode(u32::from_le_bytes(*b)))
            .collect();
        ColorLut::from_entries(n, entries).unwrap_or_else(|_| ColorLut::identity(n))
    })
}

/// A 3D color lookup table with `size³` entries.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorLut {
    size: u32,
    /// Entries with red varying fastest, then green, then blue (the `.cube` order).
    data: Vec<Vec3>,
    domain_min: Vec3,
    domain_max: Vec3,
    input: LutInput,
}

fn invalid(msg: impl Into<String>) -> RenderError {
    RenderError::InvalidInput(msg.into())
}

impl ColorLut {
    /// The identity LUT of the given edge length (clamped to the supported range).
    #[must_use]
    pub fn identity(size: u32) -> Self {
        let size = size.clamp(MIN_LUT_SIZE, MAX_LUT_SIZE);
        let max = (size - 1) as f32;
        let mut data = Vec::with_capacity((size * size * size) as usize);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    data.push(Vec3::new(r as f32, g as f32, b as f32) / max);
                }
            }
        }
        Self {
            size,
            data,
            domain_min: Vec3::ZERO,
            domain_max: Vec3::ONE,
            input: LutInput::Display,
        }
    }

    /// Builds a LUT from `size³` entries (red fastest). Values are clamped to `0..=1`.
    pub fn from_entries(size: u32, entries: Vec<Vec3>) -> Result<Self, RenderError> {
        if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&size) {
            return Err(invalid(format!(
                "LUT size {size} is outside {MIN_LUT_SIZE}..={MAX_LUT_SIZE}"
            )));
        }
        let expected = (size * size * size) as usize;
        if entries.len() != expected {
            return Err(invalid(format!(
                "LUT of size {size} needs {expected} entries, got {}",
                entries.len()
            )));
        }
        let data = entries
            .into_iter()
            .map(|v| {
                Vec3::from_array(v.to_array().map(|c| {
                    if c.is_finite() {
                        c.clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                }))
            })
            .collect();
        Ok(Self {
            size,
            data,
            domain_min: Vec3::ZERO,
            domain_max: Vec3::ONE,
            input: LutInput::Display,
        })
    }

    /// Parses an Adobe/Resolve `.cube` 3D LUT (`LUT_3D_SIZE`, optional `TITLE`,
    /// `DOMAIN_MIN`/`DOMAIN_MAX`, `#` comments). 1D LUTs are rejected.
    pub fn from_cube(text: &str) -> Result<Self, RenderError> {
        let mut size: Option<u32> = None;
        let mut domain_min = Vec3::ZERO;
        let mut domain_max = Vec3::ONE;
        let mut entries: Vec<Vec3> = Vec::new();
        let parse3 = |parts: &[&str], line_no: usize| -> Result<Vec3, RenderError> {
            if parts.len() != 3 {
                return Err(invalid(format!(
                    ".cube line {line_no}: expected 3 numbers, got {}",
                    parts.len()
                )));
            }
            let mut v = [0.0f32; 3];
            for (out, p) in v.iter_mut().zip(parts) {
                let f: f32 = p
                    .parse()
                    .map_err(|_| invalid(format!(".cube line {line_no}: `{p}` is not a number")))?;
                if !f.is_finite() {
                    return Err(invalid(format!(".cube line {line_no}: non-finite value")));
                }
                *out = f;
            }
            Ok(Vec3::from_array(v))
        };
        for (i, raw) in text.lines().enumerate() {
            let line_no = i + 1;
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts[0] {
                "TITLE" => {}
                "LUT_1D_SIZE" => return Err(invalid("1D .cube LUTs are not supported")),
                "LUT_3D_SIZE" => {
                    let n: u32 = parts
                        .get(1)
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| invalid(format!(".cube line {line_no}: bad LUT_3D_SIZE")))?;
                    if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&n) {
                        return Err(invalid(format!(
                            "LUT_3D_SIZE {n} is outside {MIN_LUT_SIZE}..={MAX_LUT_SIZE}"
                        )));
                    }
                    if size.replace(n).is_some() {
                        return Err(invalid("duplicate LUT_3D_SIZE"));
                    }
                    entries.reserve((n * n * n) as usize);
                }
                "DOMAIN_MIN" => domain_min = parse3(&parts[1..], line_no)?,
                "DOMAIN_MAX" => domain_max = parse3(&parts[1..], line_no)?,
                keyword if keyword.chars().next().is_some_and(char::is_alphabetic) => {
                    // Unknown keywords (e.g. LUT_IN_VIDEO_RANGE) are ignored, like Resolve.
                }
                _ => {
                    let n = size.ok_or_else(|| {
                        invalid(format!(".cube line {line_no}: data before LUT_3D_SIZE"))
                    })?;
                    if entries.len() >= (n * n * n) as usize {
                        return Err(invalid(format!(".cube line {line_no}: too many entries")));
                    }
                    entries.push(parse3(&parts, line_no)?);
                }
            }
        }
        let size = size.ok_or_else(|| invalid(".cube file has no LUT_3D_SIZE"))?;
        if (domain_max - domain_min).min_element() <= 1e-6 {
            return Err(invalid(".cube DOMAIN_MAX must exceed DOMAIN_MIN"));
        }
        let mut lut = Self::from_entries(size, entries)?;
        lut.domain_min = domain_min;
        lut.domain_max = domain_max;
        Ok(lut)
    }

    /// Decodes a PNG (or JPEG) strip of `size` slices of `size × size` texels laid out
    /// horizontally (`size² × size` pixels).
    pub fn from_strip_image(bytes: &[u8]) -> Result<Self, RenderError> {
        let max = MAX_LUT_SIZE - 1;
        let image = decode_rgba8_limited(bytes, None, max * max, u64::from(max * max * max) * 4)?;
        let size = image.height;
        if !(MIN_LUT_SIZE..MAX_LUT_SIZE).contains(&size) || image.width != size * size {
            return Err(invalid(format!(
                "a LUT strip must be size² × size pixels (e.g. 1024 × 32), got {} × {}",
                image.width, image.height
            )));
        }
        let mut entries = Vec::with_capacity((size * size * size) as usize);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let x = b * size + r;
                    let i = ((g * image.width + x) * 4) as usize;
                    let p = &image.pixels[i..i + 3];
                    entries.push(Vec3::new(
                        f32::from(p[0]) / 255.0,
                        f32::from(p[1]) / 255.0,
                        f32::from(p[2]) / 255.0,
                    ));
                }
            }
        }
        Self::from_entries(size, entries)
    }

    /// Parses LUT data by file name: `.cube` text, otherwise a PNG/JPEG strip.
    pub fn from_file_bytes(file_name: &str, bytes: &[u8]) -> Result<Self, RenderError> {
        if file_name.to_ascii_lowercase().ends_with(".cube") {
            let text =
                std::str::from_utf8(bytes).map_err(|_| invalid(".cube file is not UTF-8"))?;
            Self::from_cube(text)
        } else {
            Self::from_strip_image(bytes)
        }
    }

    /// Edge length.
    #[must_use]
    pub fn size(&self) -> u32 {
        self.size
    }

    /// The same table read as `input` values (parsing cannot tell: `.cube` files and strips
    /// do not record what they were authored against).
    #[must_use]
    pub fn with_input(mut self, input: LutInput) -> Self {
        self.input = input;
        self
    }

    /// What the table's input values are.
    #[must_use]
    pub fn input(&self) -> LutInput {
        self.input
    }

    /// The table applied the way the tonemap pass applies it at full strength: a
    /// [`LutInput::Display`] LUT to a display-linear color (after tonemapping), a
    /// [`LutInput::AcesCct`] LUT to an exposed scene-linear color (instead of tonemapping).
    /// Returns display-linear values.
    #[must_use]
    pub fn apply(&self, color: Vec3) -> Vec3 {
        let encoded = match self.input {
            LutInput::Display => Vec3::from_array(color.to_array().map(srgb_encode)),
            LutInput::AcesCct => acescct_from_linear(color),
        };
        Vec3::from_array(self.sample(encoded).to_array().map(srgb_decode))
    }

    /// Input domain `(min, max)`: inputs are remapped from it to `0..1` before lookup.
    #[must_use]
    pub fn domain(&self) -> (Vec3, Vec3) {
        (self.domain_min, self.domain_max)
    }

    fn entry(&self, r: u32, g: u32, b: u32) -> Vec3 {
        self.data[((b * self.size + g) * self.size + r) as usize]
    }

    /// Trilinear lookup on the CPU (the GPU path filters the same way).
    #[must_use]
    pub fn sample(&self, color: Vec3) -> Vec3 {
        let t = ((color - self.domain_min) / (self.domain_max - self.domain_min))
            .clamp(Vec3::ZERO, Vec3::ONE)
            * (self.size - 1) as f32;
        let i0 = t.floor().as_uvec3().min(glam::UVec3::splat(self.size - 1));
        let i1 = (i0 + 1).min(glam::UVec3::splat(self.size - 1));
        let f = t - i0.as_vec3();
        let lerp = |a: Vec3, b: Vec3, w: f32| a + (b - a) * w;
        let c00 = lerp(
            self.entry(i0.x, i0.y, i0.z),
            self.entry(i1.x, i0.y, i0.z),
            f.x,
        );
        let c10 = lerp(
            self.entry(i0.x, i1.y, i0.z),
            self.entry(i1.x, i1.y, i0.z),
            f.x,
        );
        let c01 = lerp(
            self.entry(i0.x, i0.y, i1.z),
            self.entry(i1.x, i0.y, i1.z),
            f.x,
        );
        let c11 = lerp(
            self.entry(i0.x, i1.y, i1.z),
            self.entry(i1.x, i1.y, i1.z),
            f.x,
        );
        lerp(lerp(c00, c10, f.y), lerp(c01, c11, f.y), f.z)
    }

    /// Entries packed as `Rgb10a2Unorm` texels (red in the low bits).
    pub(crate) fn packed_rgb10a2(&self) -> Vec<u32> {
        self.data
            .iter()
            .map(|c| {
                let q = |v: f32| (v.clamp(0.0, 1.0) * 1023.0).round() as u32;
                q(c.x) | (q(c.y) << 10) | (q(c.z) << 20) | (3 << 30)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_strip(size: u32, f: impl Fn(u32, u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut img = image::RgbaImage::new(size * size, size);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let c = f(r, g, b);
                    img.put_pixel(b * size + r, g, image::Rgba([c[0], c[1], c[2], 255]));
                }
            }
        }
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn identity_lut_is_identity() {
        let lut = ColorLut::identity(17);
        for c in [Vec3::ZERO, Vec3::ONE, Vec3::new(0.2, 0.55, 0.9)] {
            assert!(lut.sample(c).abs_diff_eq(c, 1e-5), "{c}");
        }
        assert_eq!(ColorLut::identity(0).size(), MIN_LUT_SIZE);
        assert_eq!(ColorLut::identity(1000).size(), MAX_LUT_SIZE);
        // Out-of-domain inputs clamp.
        assert!(lut.sample(Vec3::splat(4.0)).abs_diff_eq(Vec3::ONE, 1e-6));
    }

    #[test]
    fn cube_files_parse() {
        let text = "# comment\nTITLE \"invert\"\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n\
                    1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n";
        let lut = ColorLut::from_cube(text).unwrap();
        assert_eq!(lut.size(), 2);
        // Red inverted only (the first column flips with r).
        assert!(
            lut.sample(Vec3::new(0.25, 0.0, 0.0))
                .abs_diff_eq(Vec3::new(0.75, 1.0, 1.0), 1e-5)
        );
        assert!(lut.sample(Vec3::ONE).abs_diff_eq(Vec3::ZERO, 1e-6));
        // A custom domain remaps the input.
        let wide = "LUT_3D_SIZE 2\nDOMAIN_MAX 2 2 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let lut = ColorLut::from_cube(wide).unwrap();
        assert!(
            lut.sample(Vec3::splat(1.0))
                .abs_diff_eq(Vec3::splat(0.5), 1e-5)
        );
        assert_eq!(lut.domain().1, Vec3::splat(2.0));
    }

    #[test]
    fn bad_cube_files_are_errors() {
        let cases = [
            "",
            "LUT_1D_SIZE 16\n",
            "LUT_3D_SIZE 1\n",
            "LUT_3D_SIZE 99999\n",
            "0 0 0\n",
            "LUT_3D_SIZE 2\n0 0 0\n",
            "LUT_3D_SIZE 2\n0 0\n",
            "LUT_3D_SIZE 2\n0 0 x\n",
            "LUT_3D_SIZE 2\n0 0 inf\n",
            "LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n",
            "LUT_3D_SIZE 2\nDOMAIN_MIN 1 1 1\nDOMAIN_MAX 1 1 1\n",
        ];
        for text in cases {
            assert!(ColorLut::from_cube(text).is_err(), "{text:?}");
        }
        // Too many entries.
        let mut text = String::from("LUT_3D_SIZE 2\n");
        for _ in 0..9 {
            text.push_str("0 0 0\n");
        }
        assert!(ColorLut::from_cube(&text).is_err());
        assert!(ColorLut::from_file_bytes("x.cube", &[0xff, 0xfe]).is_err());
    }

    #[test]
    fn png_strips_parse() {
        let size = 4;
        let max = (size - 1) as f32;
        let bytes = png_strip(size, |r, g, b| {
            let s = |v: u32| (v as f32 / max * 255.0).round() as u8;
            [s(r), s(g), s(b)]
        });
        let lut = ColorLut::from_file_bytes("grade.png", &bytes).unwrap();
        assert_eq!(lut.size(), size);
        let c = Vec3::new(0.3, 0.6, 0.9);
        assert!(lut.sample(c).abs_diff_eq(c, 0.01));
        // Wrong proportions and garbage are errors.
        let wrong = png_strip(4, |_, _, _| [0; 3]);
        let img = image::load_from_memory(&wrong)
            .unwrap()
            .crop_imm(0, 0, 15, 4);
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        assert!(ColorLut::from_strip_image(&out.into_inner()).is_err());
        assert!(ColorLut::from_strip_image(b"not an image").is_err());
    }

    #[test]
    fn entries_are_validated_and_packed() {
        assert!(ColorLut::from_entries(2, vec![Vec3::ZERO; 7]).is_err());
        assert!(ColorLut::from_entries(1, vec![Vec3::ZERO]).is_err());
        let lut = ColorLut::from_entries(2, vec![Vec3::new(f32::NAN, 2.0, -1.0); 8]).unwrap();
        assert_eq!(lut.packed_rgb10a2()[0], (1023 << 10) | (3 << 30));
        let id = ColorLut::identity(2).packed_rgb10a2();
        assert_eq!(id[7], 1023 | (1023 << 10) | (1023 << 20) | (3 << 30));
    }

    #[test]
    fn acescct_encodes_scene_values_like_the_spec() {
        // Middle grey and black (AP1 has the same white, so greys stay grey).
        let grey = acescct_from_linear(Vec3::splat(0.18));
        assert!(grey.abs_diff_eq(Vec3::splat(0.413_588_4), 1e-5), "{grey}");
        assert!(acescct_from_linear(Vec3::ZERO).abs_diff_eq(Vec3::splat(0.072_905_53), 1e-6));
        // The linear toe meets the log segment at 0.0078125.
        let toe = acescct_from_linear(Vec3::splat(0.007_812_5)).x;
        assert!((toe - (0.007_812_5f32.log2() + 9.72) / 17.52).abs() < 1e-4);
        // Out-of-gamut negatives clamp; the top of the range is ~222.
        assert!(acescct_from_linear(Vec3::new(-1.0, 0.0, 0.0)).min_element() > 0.0);
        assert!((linear_from_acescct(Vec3::ONE).x - 222.861).abs() < 0.01);
        for c in [
            Vec3::new(0.01, 0.5, 2.0),
            Vec3::new(4.0, 0.2, 0.05),
            Vec3::splat(100.0),
        ] {
            let back = linear_from_acescct(acescct_from_linear(c));
            assert!(
                back.abs_diff_eq(c, 1e-4 * (1.0 + c.max_element())),
                "{c} {back}"
            );
        }
        // The matrices are inverses.
        let id = mul3(
            &AP1_TO_REC709,
            mul3(&REC709_TO_AP1, Vec3::new(0.3, 0.6, 0.9)),
        );
        assert!(id.abs_diff_eq(Vec3::new(0.3, 0.6, 0.9), 1e-5));
    }

    #[test]
    fn lut_inputs_select_where_the_table_applies() {
        let lut = ColorLut::identity(17);
        assert_eq!(lut.input(), LutInput::Display);
        // A display identity LUT changes nothing (through sRGB encoding and back).
        let c = Vec3::new(0.05, 0.4, 0.9);
        assert!(lut.apply(c).abs_diff_eq(c, 2e-3), "{}", lut.apply(c));
        // Read as an HDR LUT it maps ACEScct codes to themselves as display values.
        let hdr = lut.with_input(LutInput::AcesCct);
        assert_eq!(hdr.input(), LutInput::AcesCct);
        let grey = hdr.apply(Vec3::splat(0.18));
        assert!((srgb_encode(grey.x) - 0.413_588_4).abs() < 1e-3, "{grey}");
        assert!((srgb_decode(srgb_encode(0.25)) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn tony_mc_mapface_lut_decodes() {
        assert_eq!(TONY_MC_MAPFACE_RGB9E5.len(), 48 * 48 * 48 * 4);
        let lut = tony_mc_mapface_lut();
        assert_eq!(lut.size(), TONY_MC_MAPFACE_SIZE);
        // Black stays black, the white corner is white, a pure infinite red ends near white.
        assert!(lut.entry(0, 0, 0).max_element() < 1e-3);
        assert!(lut.entry(47, 47, 47).min_element() > 0.99);
        assert!(lut.entry(47, 0, 0).min_element() > 0.95);
        assert_eq!(
            rgb9e5_decode((15 + 9) << 27 | 256),
            Vec3::new(256.0, 0.0, 0.0)
        );
        // Greys map monotonically and stay neutral.
        let mut last = -1.0;
        for i in 0..=40 {
            let x = 0.01 * 1.3f32.powi(i);
            let y = crate::color::tony_mc_mapface(Vec3::splat(x));
            assert!(y.x > last, "{x}: {y}");
            assert!((y.x - y.z).abs() < 0.01, "{x}: {y}");
            last = y.x;
        }
        let bad = crate::color::tony_mc_mapface(Vec3::new(f32::NAN, f32::INFINITY, -1.0));
        assert!(bad.is_finite(), "{bad}");
    }
}
