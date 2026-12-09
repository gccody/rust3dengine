//! CPU-side image decoding (PNG/JPEG/Radiance HDR) and procedural environment generation.
//! Everything here is pure CPU code so it can be unit tested without a GPU.

use std::io::Cursor;

use glam::Vec3;
use image::{ImageFormat, ImageReader, Limits};

use crate::error::RenderError;

/// Largest accepted image edge, independent of device limits (guards decoder allocations).
const MAX_DECODE_DIMENSION: u32 = 16384;
/// Largest decoder allocation (bytes).
const MAX_DECODE_ALLOC: u64 = 1 << 30;

/// Decoded 8-bit RGBA image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba8Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixels, row-major, top row first.
    pub pixels: Vec<u8>,
}

/// Decoded floating-point RGBA image (linear radiance for HDR environments).
#[derive(Clone, Debug, PartialEq)]
pub struct RgbaF32Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA32F pixels, row-major, top row first.
    pub pixels: Vec<f32>,
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

/// Decodes a PNG, JPEG or WebP image (format detected from the content) into RGBA8.
pub fn decode_rgba8(bytes: &[u8]) -> Result<Rgba8Image, RenderError> {
    decode_rgba8_with_hint(bytes, None)
}

/// Decodes PNG/JPEG/WebP data, optionally using a MIME type hint when content sniffing fails.
pub fn decode_rgba8_with_hint(
    bytes: &[u8],
    mime_type: Option<&str>,
) -> Result<Rgba8Image, RenderError> {
    decode_rgba8_limited(bytes, mime_type, MAX_DECODE_DIMENSION, MAX_DECODE_ALLOC)
}

/// Like [`decode_rgba8_with_hint`] with explicit limits: images wider or taller than
/// `max_dimension`, or whose RGBA8 result would exceed `max_bytes`, are rejected with
/// [`RenderError::LimitExceeded`] after reading only the header.
pub fn decode_rgba8_limited(
    bytes: &[u8],
    mime_type: Option<&str>,
    max_dimension: u32,
    max_bytes: u64,
) -> Result<Rgba8Image, RenderError> {
    if bytes.is_empty() {
        return Err(RenderError::ImageDecode("empty image data".into()));
    }
    let guessed = image::guess_format(bytes).ok();
    let format = match (guessed, mime_type) {
        (Some(f @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)), _) => f,
        (None, Some("image/png")) => ImageFormat::Png,
        (None, Some("image/jpeg")) => ImageFormat::Jpeg,
        (None, Some("image/webp")) => ImageFormat::WebP,
        (Some(other), _) => {
            return Err(RenderError::ImageDecode(format!(
                "unsupported image format {other:?} (expected PNG, JPEG or WebP)"
            )));
        }
        (None, _) => {
            return Err(RenderError::ImageDecode(
                "unrecognized image format (expected PNG, JPEG or WebP)".into(),
            ));
        }
    };
    let (width, height) = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|e| RenderError::ImageDecode(e.to_string()))?;
    if width > max_dimension || height > max_dimension {
        return Err(RenderError::LimitExceeded(format!(
            "image is {width}x{height}, the maximum edge is {max_dimension}"
        )));
    }
    let rgba_bytes = u64::from(width) * u64::from(height) * 4;
    if rgba_bytes > max_bytes {
        return Err(RenderError::LimitExceeded(format!(
            "decoding a {width}x{height} image needs {rgba_bytes} bytes, only {max_bytes} allowed"
        )));
    }
    let mut limits = limits();
    limits.max_alloc = Some(max_bytes.min(MAX_DECODE_ALLOC));
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| RenderError::ImageDecode(e.to_string()))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err(RenderError::ImageDecode("image has zero size".into()));
    }
    Ok(Rgba8Image {
        width,
        height,
        pixels: rgba.into_raw(),
    })
}

/// Decodes a Radiance `.hdr` (RGBE) file into linear RGBA32F.
pub fn decode_hdr(bytes: &[u8]) -> Result<RgbaF32Image, RenderError> {
    if bytes.is_empty() {
        return Err(RenderError::HdrDecode("empty HDR data".into()));
    }
    if !bytes.starts_with(b"#?") {
        return Err(RenderError::HdrDecode(
            "not a Radiance HDR file (missing '#?' signature)".into(),
        ));
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Hdr);
    reader.limits(limits());
    let img = reader
        .decode()
        .map_err(|e| RenderError::HdrDecode(e.to_string()))?;
    let rgba = img.to_rgba32f();
    let (width, height) = rgba.dimensions();
    if width < 2 || height < 1 {
        return Err(RenderError::HdrDecode(format!(
            "HDR image too small ({width}x{height})"
        )));
    }
    let mut pixels = rgba.into_raw();
    // Sanitize: negative, NaN or infinite radiance would poison the IBL convolutions.
    for (i, v) in pixels.iter_mut().enumerate() {
        if i % 4 == 3 {
            *v = 1.0;
        } else if !v.is_finite() || *v < 0.0 {
            *v = if v.is_infinite() && *v > 0.0 {
                65504.0
            } else {
                0.0
            };
        } else {
            *v = v.min(65504.0);
        }
    }
    Ok(RgbaF32Image {
        width,
        height,
        pixels,
    })
}

/// Parameters of the procedural gradient sky used when no HDRI is set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProceduralSky {
    /// Radiance straight up.
    pub zenith: Vec3,
    /// Radiance at the horizon.
    pub horizon: Vec3,
    /// Radiance of the ground hemisphere.
    pub ground: Vec3,
}

impl Default for ProceduralSky {
    fn default() -> Self {
        Self {
            zenith: Vec3::new(0.18, 0.32, 0.70),
            horizon: Vec3::new(0.75, 0.82, 0.92),
            ground: Vec3::new(0.22, 0.20, 0.18),
        }
    }
}

impl ProceduralSky {
    /// Radiance for a unit direction (Y up).
    #[must_use]
    pub fn radiance(&self, dir: Vec3) -> Vec3 {
        let y = dir.y.clamp(-1.0, 1.0);
        if y >= 0.0 {
            let t = y.powf(0.45);
            self.horizon.lerp(self.zenith, t)
        } else {
            let t = (-y * 6.0).min(1.0);
            let t = t * t * (3.0 - 2.0 * t);
            self.horizon.lerp(self.ground, t)
        }
    }

    /// Renders the sky into an equirectangular image of the given size.
    #[must_use]
    pub fn to_equirect(&self, width: u32, height: u32) -> RgbaF32Image {
        vertical_gradient_equirect(width, height, |dir| self.radiance(dir))
    }
}

/// An equirectangular image of a sky that only varies with elevation (a gradient):
/// `radiance` is called once per row with a unit direction (Y up) and its value fills the
/// row. Non-finite or negative values become black. Hosts use it for gradient skies
/// whose parameters live outside the renderer.
#[must_use]
pub fn vertical_gradient_equirect(
    width: u32,
    height: u32,
    radiance: impl Fn(Vec3) -> Vec3,
) -> RgbaF32Image {
    let width = width.max(2);
    let height = height.max(1);
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let theta = (y as f32 + 0.5) / height as f32 * std::f32::consts::PI;
        let c = radiance(Vec3::new(theta.sin(), theta.cos(), 0.0));
        let c = if c.is_finite() {
            c.max(Vec3::ZERO)
        } else {
            Vec3::ZERO
        };
        for _ in 0..width {
            pixels.extend_from_slice(&[c.x, c.y, c.z, 1.0]);
        }
    }
    RgbaF32Image {
        width,
        height,
        pixels,
    }
}

impl RgbaF32Image {
    /// This image scaled down to at most `max_width` pixels across (aspect kept), each new
    /// pixel the average of the source pixels it covers; `None` when it is not wider. Small
    /// pictures of a sky (asset previews) do not need a 4K or 8K panorama, and filtering a
    /// smaller one for lighting is far cheaper.
    #[must_use]
    pub fn downscaled(&self, max_width: u32) -> Option<RgbaF32Image> {
        let (sw, sh) = (self.width as usize, self.height as usize);
        if max_width == 0 || self.width <= max_width || self.pixels.len() != sw * sh * 4 {
            return None;
        }
        let w = max_width as usize;
        let h = ((sh * w + sw / 2) / sw).max(1);
        // Source column/row range of each destination column/row (never empty: w <= sw).
        let span = |i: usize, n: usize, src: usize| {
            (i * src / n, ((i + 1) * src / n).max(i * src / n + 1))
        };
        let mut pixels = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let (y0, y1) = span(y, h, sh);
            for x in 0..w {
                let (x0, x1) = span(x, w, sw);
                let mut sum = [0.0f32; 4];
                for row in y0..y1 {
                    let run = &self.pixels[(row * sw + x0) * 4..(row * sw + x1) * 4];
                    for px in run.as_chunks::<4>().0 {
                        for (s, v) in sum.iter_mut().zip(px) {
                            *s += v;
                        }
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as f32;
                pixels.extend(sum.map(|s| s / n));
            }
        }
        Some(RgbaF32Image {
            width: max_width,
            height: h as u32,
            pixels,
        })
    }
}

/// Decodes standard (RFC 4648) base64, ignoring ASCII whitespace. Used for glTF data URIs.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, RenderError> {
    fn value(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let data: Vec<u8> = input.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let trimmed = {
        let mut end = data.len();
        while end > 0 && data[end - 1] == b'=' {
            end -= 1;
        }
        if data.len() - end > 2 {
            return Err(RenderError::Gltf("invalid base64 padding".into()));
        }
        &data[..end]
    };
    if trimmed.len() % 4 == 1 {
        return Err(RenderError::Gltf("invalid base64 length".into()));
    }
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    for chunk in trimmed.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            let v = value(c).ok_or_else(|| {
                RenderError::Gltf(format!("invalid base64 character {:?}", c as char))
            })?;
            acc |= v << (18 - 6 * i as u32);
        }
        let bytes = acc.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn panoramas_scale_down_by_averaging() {
        // 8x4 with a bright left half: 4x2 keeps the split, energy and aspect.
        let mut pixels = Vec::new();
        for _ in 0..4 {
            for x in 0..8 {
                let v = if x < 4 { 2.0 } else { 0.0 };
                pixels.extend_from_slice(&[v, v * 0.5, 1.0, 1.0]);
            }
        }
        let image = RgbaF32Image {
            width: 8,
            height: 4,
            pixels,
        };
        assert!(image.downscaled(8).is_none() && image.downscaled(16).is_none());
        assert!(image.downscaled(0).is_none());
        let small = image.downscaled(4).unwrap();
        assert_eq!((small.width, small.height), (4, 2));
        assert_eq!(small.pixels.len(), 4 * 2 * 4);
        assert_eq!(&small.pixels[..4], &[2.0, 1.0, 1.0, 1.0]);
        assert_eq!(&small.pixels[12..16], &[0.0, 0.0, 1.0, 1.0]);
        // Uneven factors still cover every source pixel.
        let odd = image.downscaled(3).unwrap();
        assert_eq!((odd.width, odd.height), (3, 2));
        let mean = |img: &RgbaF32Image| {
            img.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .sum::<f32>()
                / (img.pixels.len() / 4) as f32
        };
        assert!((mean(&odd) - mean(&image)).abs() < 0.2);
    }

    use super::*;

    fn encode_png(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        image::write_buffer_with_format(
            &mut Cursor::new(&mut out),
            pixels,
            w,
            h,
            image::ExtendedColorType::Rgba8,
            ImageFormat::Png,
        )
        .unwrap();
        out
    }

    #[test]
    fn decodes_png_round_trip() {
        let pixels: Vec<u8> = (0..2 * 3 * 4).map(|i| (i * 10) as u8).collect();
        let png = encode_png(2, 3, &pixels);
        let img = decode_rgba8(&png).unwrap();
        assert_eq!((img.width, img.height), (2, 3));
        assert_eq!(img.pixels, pixels);
    }

    #[test]
    fn decodes_jpeg() {
        let rgb = vec![200u8; 8 * 8 * 3];
        let mut jpg = Vec::new();
        image::write_buffer_with_format(
            &mut Cursor::new(&mut jpg),
            &rgb,
            8,
            8,
            image::ExtendedColorType::Rgb8,
            ImageFormat::Jpeg,
        )
        .unwrap();
        let img = decode_rgba8(&jpg).unwrap();
        assert_eq!((img.width, img.height), (8, 8));
        assert!(
            img.pixels
                .chunks(4)
                .all(|p| p[3] == 255 && p[0].abs_diff(200) < 4)
        );
    }

    #[test]
    fn rejects_corrupt_images() {
        assert!(matches!(
            decode_rgba8(&[]),
            Err(RenderError::ImageDecode(_))
        ));
        assert!(matches!(
            decode_rgba8(b"hello world"),
            Err(RenderError::ImageDecode(_))
        ));
        let mut png = encode_png(4, 4, &[7u8; 64]);
        png.truncate(png.len() / 2);
        assert!(matches!(
            decode_rgba8(&png),
            Err(RenderError::ImageDecode(_))
        ));
        // Valid PNG signature followed by garbage.
        let mut garbage = b"\x89PNG\r\n\x1a\n".to_vec();
        garbage.extend_from_slice(&[0xAB; 64]);
        assert!(decode_rgba8(&garbage).is_err());
    }

    fn tiny_hdr() -> Vec<u8> {
        // Uncompressed (flat) RGBE scanlines: 4x2 pixels.
        let mut data = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 2 +X 4\n".to_vec();
        for i in 0..8u8 {
            // Mantissas with exponent 128 => value = m / 256 * 2^(128-128) ... ~ m/256.
            data.extend_from_slice(&[128, 64 + i, 32, 129]);
        }
        data
    }

    #[test]
    fn decodes_hdr() {
        let img = decode_hdr(&tiny_hdr()).unwrap();
        assert_eq!((img.width, img.height), (4, 2));
        assert_eq!(img.pixels.len(), 4 * 2 * 4);
        assert!(
            img.pixels
                .chunks(4)
                .all(|p| p[3] == 1.0 && p[0] > 0.9 && p[0] < 1.1)
        );
        assert!(img.pixels.iter().all(|v| v.is_finite() && *v >= 0.0));
    }

    #[test]
    fn decodes_shipped_hdri() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../projects/sandbox/assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr"
        );
        let bytes = std::fs::read(path).expect("sandbox HDRI must be present");
        let img = decode_hdr(&bytes).unwrap();
        assert_eq!((img.width, img.height), (1024, 512));
        let max = img.pixels.iter().copied().fold(0.0f32, f32::max);
        assert!(max > 1.0, "an outdoor HDRI must contain values above 1.0");
    }

    #[test]
    fn hdr_errors() {
        assert!(matches!(decode_hdr(&[]), Err(RenderError::HdrDecode(_))));
        assert!(matches!(
            decode_hdr(b"P6 not an hdr"),
            Err(RenderError::HdrDecode(_))
        ));
        let mut truncated = tiny_hdr();
        truncated.truncate(truncated.len() - 10);
        assert!(matches!(
            decode_hdr(&truncated),
            Err(RenderError::HdrDecode(_))
        ));
        let bad_header = b"#?RADIANCE\nFORMAT=garbage\n\n-Y 2 +X 4\n".to_vec();
        assert!(matches!(
            decode_hdr(&bad_header),
            Err(RenderError::HdrDecode(_))
        ));
        let huge = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 99999 +X 99999\n".to_vec();
        assert!(matches!(decode_hdr(&huge), Err(RenderError::HdrDecode(_))));
    }

    #[test]
    fn gradient_equirect_rows_follow_elevation_and_clean_values() {
        let img = vertical_gradient_equirect(4, 8, |d| {
            if d.y > 0.9 {
                Vec3::splat(f32::NAN)
            } else {
                Vec3::splat(d.y)
            }
        });
        assert_eq!((img.width, img.height), (4, 8));
        // The top row is NaN in, black out; rows go from up (+) to down (-).
        assert_eq!(&img.pixels[0..4], &[0.0, 0.0, 0.0, 1.0]);
        let row = |r: usize| img.pixels[r * 16];
        assert!(row(1) > row(3) && row(3) > 0.0);
        assert_eq!(row(7), 0.0, "negative radiance clamps to zero");
    }

    #[test]
    fn procedural_sky_gradient() {
        let sky = ProceduralSky::default();
        assert_eq!(sky.radiance(Vec3::Y), sky.zenith);
        assert_eq!(sky.radiance(Vec3::X), sky.horizon);
        assert_eq!(sky.radiance(Vec3::NEG_Y), sky.ground);
        let eq = sky.to_equirect(16, 8);
        assert_eq!(eq.pixels.len(), 16 * 8 * 4);
        // Top row is bluer than the bottom row.
        assert!(eq.pixels[2] > eq.pixels[eq.pixels.len() - 2]);
    }

    #[test]
    fn base64_decoding() {
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("Zg==").unwrap(), b"f");
        assert_eq!(decode_base64("Zm8=").unwrap(), b"fo");
        assert_eq!(decode_base64("Zm9v").unwrap(), b"foo");
        assert_eq!(decode_base64("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(decode_base64("Zm9v\nYmE=").unwrap(), b"fooba");
        assert_eq!(decode_base64("Zm9vYg").unwrap(), b"foob");
        assert_eq!(decode_base64("//79").unwrap(), [0xFF, 0xFE, 0xFD]);
        assert!(decode_base64("Zm9v!").is_err());
        assert!(decode_base64("Z").is_err());
        assert!(decode_base64("Zg===").is_err());
    }
}
