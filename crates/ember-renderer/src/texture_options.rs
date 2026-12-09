//! How an image becomes a GPU texture: colour space, largest edge, mipmaps and block
//! compression ([`crate::texture_compress`]).
//!
//! Projects keep source art at full resolution and choose per texture what the game loads
//! (a 4K rock texture loaded at 1K on a small prop, a pixel-art sprite without mipmaps). The
//! renderer only sees these plain options; where they come from (`.import.ron` files next to
//! the images) is the runtime's business, so this crate stays free of project data.
//!
//! Downscaling runs on the CPU before upload ([`fit_image`]): colour images are filtered in
//! linear light (averaging sRGB-encoded values would darken every edge between bright and
//! dark texels), data images (normal, roughness and occlusion maps) on their stored values.
//! Big reductions (an 8K texture loaded at 1K) first average whole blocks of texels straight
//! from the 8-bit source down to twice the target size, so the floating-point working copy
//! is a small fraction of the image instead of four floats per source texel (1 GiB for
//! 8192²); the final resample then filters that intermediate.

use image::{ImageBuffer, Rgba, imageops};

use crate::image_data::Rgba8Image;
use crate::renderer::srgb_to_linear;

/// How an image is uploaded as a texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureOptions {
    /// Sample as sRGB colour (`true`) or linear data.
    pub srgb: bool,
    /// Largest edge in pixels; bigger images are downscaled keeping their aspect ratio.
    /// `None` (or 0) keeps the image's size.
    pub max_size: Option<u32>,
    /// Generate a full mipmap chain on the GPU (otherwise one level).
    pub mipmaps: bool,
    /// GPU block compression ([`crate::texture_compress`]); [`BlockCompression::None`]
    /// uploads RGBA8.
    pub compression: BlockCompression,
}

/// The GPU block-compressed format a texture is stored in (see
/// [`crate::texture_compress`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlockCompression {
    /// Uncompressed RGBA8 (4 bytes per texel).
    #[default]
    None,
    /// BC7: RGBA at 1 byte per texel (colour and packed data maps).
    Bc7,
    /// BC5: two channels (red and green) at 1 byte per texel, each with the precision of a
    /// BC4 block: tangent-space normal maps, whose third component the shaders
    /// reconstruct.
    Bc5,
}

impl TextureOptions {
    /// sRGB colour with mipmaps at full size (base colour and emissive textures).
    pub const COLOR: Self = Self {
        srgb: true,
        max_size: None,
        mipmaps: true,
        compression: BlockCompression::None,
    };
    /// Linear data with mipmaps at full size (normal, metallic-roughness, occlusion).
    pub const DATA: Self = Self {
        srgb: false,
        max_size: None,
        mipmaps: true,
        compression: BlockCompression::None,
    };

    /// The defaults for a colour (`srgb`) or data texture.
    #[must_use]
    pub fn new(srgb: bool) -> Self {
        if srgb { Self::COLOR } else { Self::DATA }
    }

    /// The size a `width × height` image is uploaded at.
    #[must_use]
    pub fn fitted_size(&self, width: u32, height: u32) -> (u32, u32) {
        let max = match self.max_size {
            Some(m) if m > 0 => m,
            _ => return (width, height),
        };
        let edge = width.max(height);
        if edge <= max {
            return (width, height);
        }
        let scale = f64::from(max) / f64::from(edge);
        let fit = |v: u32| ((f64::from(v) * scale).round() as u32).clamp(1, max);
        (fit(width), fit(height))
    }
}

impl Default for TextureOptions {
    fn default() -> Self {
        Self::COLOR
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// `image` downscaled to the size of [`TextureOptions::fitted_size`] (returned unchanged when
/// it already fits). Colour images are filtered in linear light with premultiplied alpha, so
/// transparent texels do not bleed their colour into the edges of opaque ones.
#[must_use]
pub fn fit_image(image: Rgba8Image, options: &TextureOptions) -> Rgba8Image {
    fit_image_with(image, options, true)
}

/// `image` resampled to exactly `width × height` with the filtering of [`fit_image`]
/// (colour in linear light when `srgb`). Returned unchanged when it already has that size.
#[must_use]
pub fn resize_image(image: Rgba8Image, width: u32, height: u32, srgb: bool) -> Rgba8Image {
    resample(image, (width.max(1), height.max(1)), srgb, true)
}

/// [`fit_image`], optionally without the block pre-filter (the reference in tests).
fn fit_image_with(image: Rgba8Image, options: &TextureOptions, prefilter: bool) -> Rgba8Image {
    let size = options.fitted_size(image.width, image.height);
    resample(image, size, options.srgb, prefilter)
}

/// Resamples `image` to `(w, h)` (see [`fit_image`]).
fn resample(image: Rgba8Image, (w, h): (u32, u32), srgb: bool, prefilter: bool) -> Rgba8Image {
    if (w, h) == (image.width, image.height) {
        return image;
    }
    let expected = image.width as usize * image.height as usize * 4;
    if image.pixels.len() != expected {
        // Malformed input is left for the upload to reject with a clear error.
        return image;
    }
    let factor = if prefilter {
        prefilter_factor((image.width, image.height), (w, h))
    } else {
        1
    };
    if srgb {
        let lut: Vec<f32> = (0..=255u8)
            .map(|v| srgb_to_linear([v, 0, 0, 0]).x)
            .collect();
        let (bw, bh, floats) = box_shrink(&image, factor, |p| {
            let a = f32::from(p[3]) / 255.0;
            [
                lut[usize::from(p[0])] * a,
                lut[usize::from(p[1])] * a,
                lut[usize::from(p[2])] * a,
                a,
            ]
        });
        let Some(buffer) = ImageBuffer::<Rgba<f32>, Vec<f32>>::from_raw(bw, bh, floats) else {
            return image;
        };
        let small = imageops::resize(&buffer, w, h, imageops::FilterType::Triangle);
        let pixels = small
            .into_raw()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let a = p[3].clamp(0.0, 1.0);
                let un = |c: f32| if a > 1e-6 { c / a } else { 0.0 };
                let enc = |c: f32| (linear_to_srgb(un(c)) * 255.0).round() as u8;
                [enc(p[0]), enc(p[1]), enc(p[2]), (a * 255.0).round() as u8]
            })
            .collect();
        Rgba8Image {
            width: w,
            height: h,
            pixels,
        }
    } else {
        let (bw, bh, pixels) = if factor > 1 {
            let (bw, bh, floats) = box_shrink(&image, factor, |p| p.map(f32::from));
            let bytes = floats
                .iter()
                .map(|&v| v.round().clamp(0.0, 255.0) as u8)
                .collect();
            (bw, bh, bytes)
        } else {
            (image.width, image.height, image.pixels)
        };
        let Some(buffer) = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(bw, bh, pixels) else {
            return Rgba8Image {
                width: 0,
                height: 0,
                pixels: Vec::new(),
            };
        };
        let small = imageops::resize(&buffer, w, h, imageops::FilterType::Triangle);
        Rgba8Image {
            width: w,
            height: h,
            pixels: small.into_raw(),
        }
    }
}

/// The largest whole block size that keeps a `src` image at least twice `dst` on both
/// axes (1: no pre-filter).
fn prefilter_factor(src: (u32, u32), dst: (u32, u32)) -> u32 {
    let axis = |s: u32, d: u32| s / d.max(1).saturating_mul(2);
    axis(src.0, dst.0).min(axis(src.1, dst.1)).max(1)
}

/// Averages `k × k` blocks of `image` (blocks at the right and bottom edges average the
/// texels they cover) after mapping every texel through `texel`, row by row, so only the
/// reduced image and one row of accumulators are ever allocated. Returns its size and
/// interleaved RGBA values.
fn box_shrink(
    image: &Rgba8Image,
    k: u32,
    texel: impl Fn(&[u8; 4]) -> [f32; 4],
) -> (u32, u32, Vec<f32>) {
    let k = k.max(1) as usize;
    let (width, height) = (image.width as usize, image.height as usize);
    let (bw, bh) = (width.div_ceil(k), height.div_ceil(k));
    let mut out = Vec::with_capacity(bw * bh * 4);
    let mut row = vec![0f64; bw * 4];
    let texels = image.pixels.as_chunks::<4>().0;
    for by in 0..bh {
        row.fill(0.0);
        let rows = (by * k..((by + 1) * k).min(height)).len();
        for y in by * k..by * k + rows {
            for (x, p) in texels[y * width..(y + 1) * width].iter().enumerate() {
                let t = texel(p);
                let o = (x / k) * 4;
                for c in 0..4 {
                    row[o + c] += f64::from(t[c]);
                }
            }
        }
        for bx in 0..bw {
            let cols = (bx * k..((bx + 1) * k).min(width)).len();
            let n = (rows * cols) as f64;
            out.extend(row[bx * 4..bx * 4 + 4].iter().map(|&v| (v / n) as f32));
        }
    }
    (bw as u32, bh as u32, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Rgba8Image {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend(f(x, y));
            }
        }
        Rgba8Image {
            width: w,
            height: h,
            pixels,
        }
    }

    #[test]
    fn sizes_fit_keeping_the_aspect_ratio() {
        let o = TextureOptions {
            max_size: Some(256),
            ..TextureOptions::COLOR
        };
        assert_eq!(o.fitted_size(1024, 512), (256, 128));
        assert_eq!(o.fitted_size(100, 300), (85, 256));
        assert_eq!(o.fitted_size(200, 100), (200, 100));
        assert_eq!(o.fitted_size(4096, 2), (256, 1));
        let unlimited = TextureOptions {
            max_size: Some(0),
            ..o
        };
        assert_eq!(unlimited.fitted_size(9000, 3), (9000, 3));
    }

    #[test]
    fn colour_is_averaged_in_linear_light() {
        // A black and white checker averages to mid grey in linear light: sRGB ~188, not 128.
        let checker = image(64, 64, |x, y| {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            [v, v, v, 255]
        });
        let o = TextureOptions {
            max_size: Some(8),
            ..TextureOptions::COLOR
        };
        let small = fit_image(checker.clone(), &o);
        assert_eq!((small.width, small.height), (8, 8));
        let v = small.pixels[4 * 27];
        assert!((180..=196).contains(&v), "linear-light average, got {v}");
        assert_eq!(small.pixels[4 * 27 + 3], 255);
        // Data maps keep the arithmetic mean of their stored values.
        let data = fit_image(checker, &TextureOptions { srgb: false, ..o });
        let v = data.pixels[4 * 27];
        assert!((120..=135).contains(&v), "stored-value average, got {v}");
    }

    #[test]
    fn transparent_texels_do_not_bleed_colour() {
        // Opaque red next to fully transparent green: the result stays red.
        let img = image(16, 16, |x, _| {
            if x < 8 {
                [255, 0, 0, 255]
            } else {
                [0, 255, 0, 0]
            }
        });
        let o = TextureOptions {
            max_size: Some(2),
            ..TextureOptions::COLOR
        };
        let small = fit_image(img, &o);
        let p = &small.pixels[0..4];
        assert!(p[0] > 200 && p[1] < 30, "{p:?}");
    }

    /// Big reductions average blocks first: the working copy shrinks with the factor and
    /// the result matches filtering the whole image within rounding.
    #[test]
    fn big_reductions_prefilter_blocks() {
        assert_eq!(prefilter_factor((8192, 8192), (1024, 1024)), 4);
        assert_eq!(prefilter_factor((2000, 1000), (1024, 512)), 1);
        assert_eq!(prefilter_factor((4096, 2), (256, 1)), 1);
        assert_eq!(prefilter_factor((4096, 4096), (1, 1)), 2048);
        let gradient = image(1000, 600, |x, y| {
            [
                (x * 255 / 999) as u8,
                (y * 255 / 599) as u8,
                ((x + y) % 256) as u8,
                if (x / 50 + y / 50) % 2 == 0 { 255 } else { 128 },
            ]
        });
        for srgb in [true, false] {
            let o = TextureOptions {
                srgb,
                max_size: Some(100),
                mipmaps: true,
                compression: BlockCompression::None,
            };
            assert!(prefilter_factor((1000, 600), o.fitted_size(1000, 600)) > 1);
            let fast = fit_image(gradient.clone(), &o);
            let reference = fit_image_with(gradient.clone(), &o, false);
            assert_eq!((fast.width, fast.height), (100, 60));
            assert_eq!((reference.width, reference.height), (100, 60));
            // Smooth channels agree closely; the checker of alpha (and the wrapping blue
            // channel) differs only along its edges.
            let max_rg = fast
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(reference.pixels.as_chunks::<4>().0)
                .map(|(a, b)| a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])))
                .max()
                .unwrap();
            assert!(max_rg <= 3, "srgb={srgb}: off by {max_rg}");
        }
        // Edges that do not divide by the block size are averaged over what they cover.
        let odd = image(
            37,
            9,
            |x, _| if x == 36 { [255; 4] } else { [0, 0, 0, 255] },
        );
        let (bw, bh, v) = box_shrink(&odd, 4, |p| p.map(f32::from));
        assert_eq!((bw, bh), (10, 3));
        assert_eq!(v[9 * 4], 255.0, "the last column alone");
        assert_eq!(v[8 * 4], 0.0);
    }

    #[test]
    fn fitting_images_are_untouched_and_bad_input_passes_through() {
        let img = image(4, 4, |_, _| [1, 2, 3, 4]);
        let o = TextureOptions {
            max_size: Some(8),
            ..TextureOptions::DATA
        };
        assert_eq!(fit_image(img.clone(), &o), img);
        let broken = Rgba8Image {
            width: 64,
            height: 64,
            pixels: vec![0; 3],
        };
        let small = TextureOptions {
            max_size: Some(8),
            ..o
        };
        assert_eq!(fit_image(broken.clone(), &small), broken);
    }
}
