//! How an image becomes a GPU texture: colour space, largest edge and mipmaps.
//!
//! Projects keep source art at full resolution and choose per texture what the game loads
//! (a 4K rock texture loaded at 1K on a small prop, a pixel-art sprite without mipmaps). The
//! renderer only sees these plain options; where they come from (`.import.ron` files next to
//! the images) is the runtime's business, so this crate stays free of project data.
//!
//! Downscaling runs on the CPU before upload ([`fit_image`]): colour images are filtered in
//! linear light (averaging sRGB-encoded values would darken every edge between bright and
//! dark texels), data images (normal, roughness and occlusion maps) on their stored values.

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
}

impl TextureOptions {
    /// sRGB colour with mipmaps at full size (base colour and emissive textures).
    pub const COLOR: Self = Self {
        srgb: true,
        max_size: None,
        mipmaps: true,
    };
    /// Linear data with mipmaps at full size (normal, metallic-roughness, occlusion).
    pub const DATA: Self = Self {
        srgb: false,
        max_size: None,
        mipmaps: true,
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
    let (w, h) = options.fitted_size(image.width, image.height);
    if (w, h) == (image.width, image.height) {
        return image;
    }
    let expected = image.width as usize * image.height as usize * 4;
    if image.pixels.len() != expected {
        // Malformed input is left for the upload to reject with a clear error.
        return image;
    }
    if options.srgb {
        let lut: Vec<f32> = (0..=255u8)
            .map(|v| srgb_to_linear([v, 0, 0, 0]).x)
            .collect();
        let floats: Vec<f32> = image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let a = f32::from(p[3]) / 255.0;
                [
                    lut[usize::from(p[0])] * a,
                    lut[usize::from(p[1])] * a,
                    lut[usize::from(p[2])] * a,
                    a,
                ]
            })
            .collect();
        let Some(buffer) =
            ImageBuffer::<Rgba<f32>, Vec<f32>>::from_raw(image.width, image.height, floats)
        else {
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
        let Some(buffer) =
            ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(image.width, image.height, image.pixels)
        else {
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
