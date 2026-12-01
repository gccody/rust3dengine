//! 3D color lookup tables for color grading.
//!
//! Grading LUTs are authored in a color grading tool (Resolve's `.cube` export) or painted
//! over a neutral PNG strip (the Unreal/Unity convention: `size` slices of `size × size`
//! texels laid out horizontally, red along x, green along y, blue selecting the slice). Both
//! map sRGB-encoded display values to sRGB-encoded display values, which is where the tonemap
//! pass applies them. Parsing is CPU-only and bounded so untrusted files cannot allocate
//! unbounded memory or panic.

use glam::Vec3;

use crate::error::RenderError;
use crate::image_data::decode_rgba8_limited;

/// Smallest supported LUT edge.
pub const MIN_LUT_SIZE: u32 = 2;
/// Largest supported LUT edge (65 is the largest size common grading tools export).
pub const MAX_LUT_SIZE: u32 = 65;

/// A 3D color lookup table with `size³` entries.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorLut {
    size: u32,
    /// Entries with red varying fastest, then green, then blue (the `.cube` order).
    data: Vec<Vec3>,
    domain_min: Vec3,
    domain_max: Vec3,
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
}
