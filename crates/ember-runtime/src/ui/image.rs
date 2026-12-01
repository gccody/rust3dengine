//! Images for the game UI: decoding and caching texture assets, and the geometry of an image
//! element (simple, 9-sliced, preserve-aspect, horizontal/vertical/radial fills, UV rects and
//! rounded corners).
//!
//! Geometry is built in element space (canvas units) as triangles with UVs; the draw pass maps
//! the vertices to the screen (so rotation, scale and world-space canvases need nothing
//! special) and batches consecutive meshes that share a texture and clip rect.
//!
//! Image files are untrusted: the file size, the dimensions and the decoder's allocations are
//! bounded, and the cache is bounded in bytes.

use std::collections::BTreeMap;
use std::sync::Arc;

use ember_core::assets::{AssetSource, normalize_path};
use ember_core::glam::{Vec2, Vec4};
use ember_core::ui::{UiFillMethod, UiFillOrigin, UiImage};

use super::layout::Rect2;

/// Largest accepted image file.
pub const MAX_IMAGE_FILE_BYTES: usize = 32 << 20;
/// Largest accepted width or height.
pub const MAX_IMAGE_DIM: u32 = 8192;
/// Decoded bytes kept in the cache before it is flushed.
pub const MAX_CACHED_IMAGE_BYTES: usize = 512 << 20;

// Decoded RGBA8 pixels (display/sRGB space, straight alpha) of an image asset.
struct UiImageData {
    key: String,
    generation: u64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// A decoded image shared between the game state and the HUD renderer. Cheap to clone;
/// two textures are equal when they come from the same load of the same asset.
#[derive(Clone)]
pub struct UiTexture(Arc<UiImageData>);

impl UiTexture {
    /// Wraps decoded pixels (`rgba.len()` must be `width * height * 4`).
    pub fn from_rgba(
        key: &str,
        generation: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Option<Self> {
        (rgba.len() == width as usize * height as usize * 4 && width > 0 && height > 0).then(|| {
            Self(Arc::new(UiImageData {
                key: key.to_string(),
                generation,
                width,
                height,
                rgba,
            }))
        })
    }

    /// Asset path.
    pub fn key(&self) -> &str {
        &self.0.key
    }

    /// Load generation (changes when the asset is reloaded).
    pub fn generation(&self) -> u64 {
        self.0.generation
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.0.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.0.height
    }

    /// Size in pixels.
    pub fn size(&self) -> Vec2 {
        Vec2::new(self.0.width as f32, self.0.height as f32)
    }

    /// RGBA8 pixels, rows top to bottom.
    pub fn rgba(&self) -> &[u8] {
        &self.0.rgba
    }
}

impl PartialEq for UiTexture {
    fn eq(&self, other: &Self) -> bool {
        self.0.key == other.0.key && self.0.generation == other.0.generation
    }
}

impl std::fmt::Debug for UiTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiTexture")
            .field("key", &self.0.key)
            .field("size", &(self.0.width, self.0.height))
            .finish()
    }
}

/// Decodes PNG/JPEG bytes with bounded dimensions and allocations.
pub fn decode_image(key: &str, generation: u64, bytes: &[u8]) -> Result<UiTexture, String> {
    if bytes.len() > MAX_IMAGE_FILE_BYTES {
        return Err(format!(
            "{key}: image file is larger than {} MiB",
            MAX_IMAGE_FILE_BYTES >> 20
        ));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("{key}: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("{key}: cannot decode image ({e})"))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    UiTexture::from_rgba(key, generation, w, h, img.into_raw())
        .ok_or_else(|| format!("{key}: empty image"))
}

/// Images loaded from a game's assets, by path.
#[derive(Default)]
pub struct UiImages {
    loaded: BTreeMap<String, Option<UiTexture>>,
    errors: Vec<String>,
    generation: u64,
    bytes: usize,
}

impl std::fmt::Debug for UiImages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiImages")
            .field("loaded", &self.loaded.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl UiImages {
    /// The image at `path` (loaded on first use); `None` (reported once through
    /// [`UiImages::take_errors`]) when it cannot be loaded.
    pub fn get(&mut self, assets: &dyn AssetSource, path: &str) -> Option<UiTexture> {
        if path.is_empty() {
            return None;
        }
        if let Some(t) = self.loaded.get(path) {
            return t.clone();
        }
        if self.bytes > MAX_CACHED_IMAGE_BYTES {
            self.clear();
        }
        self.generation += 1;
        let result = normalize_path(path)
            .map_err(|e| format!("{path}: {e}"))
            .and_then(|p| assets.read(&p).map_err(|e| format!("{path}: {e}")))
            .and_then(|b| decode_image(path, self.generation, &b));
        let tex = match result {
            Ok(t) => {
                self.bytes += t.rgba().len();
                Some(t)
            }
            Err(e) => {
                self.errors.push(e);
                None
            }
        };
        self.loaded.insert(path.to_string(), tex.clone());
        tex
    }

    /// Load errors since the last call.
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Forgets every image (they reload on next use, with a new generation).
    pub fn clear(&mut self) {
        self.loaded.clear();
        self.bytes = 0;
    }
}

/// Triangles in element space with texture coordinates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    /// Vertex positions (canvas units).
    pub pos: Vec<Vec2>,
    /// Texture coordinates (0..1, top-left origin).
    pub uv: Vec<Vec2>,
    /// Triangle indices.
    pub indices: Vec<u32>,
}

impl Geometry {
    fn vertex(&mut self, p: Vec2, uv: Vec2) -> u32 {
        self.pos.push(p);
        self.uv.push(uv);
        (self.pos.len() - 1) as u32
    }

    /// Adds a rectangle with a UV rectangle.
    pub fn quad(&mut self, r: Rect2, uv: Rect2) {
        let s = r.size();
        if s.x <= 0.0 || s.y <= 0.0 {
            return;
        }
        let c = r.corners();
        let u = uv.corners();
        let i: Vec<u32> = (0..4).map(|k| self.vertex(c[k], u[k])).collect();
        self.indices
            .extend_from_slice(&[i[0], i[1], i[2], i[0], i[2], i[3]]);
    }

    /// Adds a convex polygon as a fan around `center`, with UVs mapped linearly from `r` to
    /// `uv`.
    fn fan(&mut self, center: Vec2, ring: &[Vec2], closed: bool, r: Rect2, uv: Rect2) {
        if ring.len() < 2 {
            return;
        }
        let map = |p: Vec2| -> Vec2 {
            let s = r.size().max(Vec2::splat(1e-6));
            uv.at((p - r.min) / s)
        };
        let c = self.vertex(center, map(center));
        let first = self.pos.len() as u32;
        for p in ring {
            self.vertex(*p, map(*p));
        }
        let n = ring.len() as u32;
        let segments = if closed { n } else { n - 1 };
        for k in 0..segments {
            self.indices
                .extend_from_slice(&[c, first + k, first + (k + 1) % n]);
        }
    }

    /// Total area of the triangles (for tests).
    pub fn area(&self) -> f32 {
        self.indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| {
                let (a, b, c) = (
                    self.pos[t[0] as usize],
                    self.pos[t[1] as usize],
                    self.pos[t[2] as usize],
                );
                ((b - a).perp_dot(c - a) * 0.5).abs()
            })
            .sum()
    }
}

/// The UV rectangle of an image's `uv_rect` (x, y, width, height).
pub fn uv_rect(img: &UiImage) -> Rect2 {
    let v = img.uv_rect;
    if !v.is_finite() {
        return Rect2::from_min_size(Vec2::ZERO, Vec2::ONE);
    }
    Rect2 {
        min: Vec2::new(v.x, v.y),
        max: Vec2::new(v.x + v.z, v.y + v.w),
    }
}

/// The rect an image actually covers inside `rect` (aspect-fitted with `preserve_aspect`).
pub fn draw_rect(rect: Rect2, img: &UiImage, tex: Option<Vec2>) -> Rect2 {
    let Some(tex) = tex.filter(|_| img.preserve_aspect) else {
        return rect;
    };
    let uv = uv_rect(img).size().abs();
    let native = tex * uv;
    if native.x <= 0.0 || native.y <= 0.0 {
        return rect;
    }
    let s = rect.size();
    let k = (s.x / native.x).min(s.y / native.y);
    let size = native * k;
    Rect2::from_min_size(rect.center() - size * 0.5, size)
}

/// The geometry of an image element with rect `rect` (canvas units) whose texture is `tex`
/// pixels (`None` for solid rects).
pub fn image_geometry(rect: Rect2, img: &UiImage, tex: Option<Vec2>) -> Geometry {
    let mut g = Geometry::default();
    let r = draw_rect(rect, img, tex);
    let uv = uv_rect(img);
    let amount = if img.fill_amount.is_finite() {
        img.fill_amount.clamp(0.0, 1.0)
    } else {
        1.0
    };
    match img.fill_method {
        UiFillMethod::None => {
            let border = img.slice_border;
            if let Some(tex) = tex
                && border.is_finite()
                && border.max_element() > 0.0
            {
                nine_slice(&mut g, r, uv, img, tex);
            } else if img.corner_radius > 0.0 && img.corner_radius.is_finite() && tex.is_none() {
                rounded(&mut g, r, img.corner_radius);
            } else {
                g.quad(r, uv);
            }
        }
        UiFillMethod::Horizontal => {
            let (w, uw) = (r.size().x * amount, uv.size().x * amount);
            let (pr, ur) = match img.fill_origin {
                UiFillOrigin::Start => (
                    Rect2 {
                        min: r.min,
                        max: Vec2::new(r.min.x + w, r.max.y),
                    },
                    Rect2 {
                        min: uv.min,
                        max: Vec2::new(uv.min.x + uw, uv.max.y),
                    },
                ),
                UiFillOrigin::End => (
                    Rect2 {
                        min: Vec2::new(r.max.x - w, r.min.y),
                        max: r.max,
                    },
                    Rect2 {
                        min: Vec2::new(uv.max.x - uw, uv.min.y),
                        max: uv.max,
                    },
                ),
            };
            g.quad(pr, ur);
        }
        UiFillMethod::Vertical => {
            let (h, uh) = (r.size().y * amount, uv.size().y * amount);
            let (pr, ur) = match img.fill_origin {
                // From the bottom.
                UiFillOrigin::Start => (
                    Rect2 {
                        min: Vec2::new(r.min.x, r.max.y - h),
                        max: r.max,
                    },
                    Rect2 {
                        min: Vec2::new(uv.min.x, uv.max.y - uh),
                        max: uv.max,
                    },
                ),
                UiFillOrigin::End => (
                    Rect2 {
                        min: r.min,
                        max: Vec2::new(r.max.x, r.min.y + h),
                    },
                    Rect2 {
                        min: uv.min,
                        max: Vec2::new(uv.max.x, uv.min.y + uh),
                    },
                ),
            };
            g.quad(pr, ur);
        }
        UiFillMethod::Radial => radial(&mut g, r, uv, img, amount),
    }
    g
}

fn nine_slice(g: &mut Geometry, r: Rect2, uv: Rect2, img: &UiImage, tex: Vec2) {
    let b = img.slice_border.max(Vec4::ZERO);
    let scale = if img.slice_scale.is_finite() && img.slice_scale > 0.0 {
        img.slice_scale
    } else {
        1.0
    };
    let size = r.size();
    // Borders in canvas units, shrunk proportionally when they do not fit.
    let (mut l, mut t, mut rr, mut bb) = (b.x * scale, b.y * scale, b.z * scale, b.w * scale);
    if l + rr > size.x && l + rr > 0.0 {
        let k = size.x / (l + rr);
        l *= k;
        rr *= k;
    }
    if t + bb > size.y && t + bb > 0.0 {
        let k = size.y / (t + bb);
        t *= k;
        bb *= k;
    }
    let us = uv.size() / tex.max(Vec2::ONE);
    let xs = [r.min.x, r.min.x + l, r.max.x - rr, r.max.x];
    let ys = [r.min.y, r.min.y + t, r.max.y - bb, r.max.y];
    let uxs = [
        uv.min.x,
        uv.min.x + b.x * us.x,
        uv.max.x - b.z * us.x,
        uv.max.x,
    ];
    let uys = [
        uv.min.y,
        uv.min.y + b.y * us.y,
        uv.max.y - b.w * us.y,
        uv.max.y,
    ];
    for row in 0..3 {
        for col in 0..3 {
            if row == 1 && col == 1 && !img.fill_center {
                continue;
            }
            g.quad(
                Rect2 {
                    min: Vec2::new(xs[col], ys[row]),
                    max: Vec2::new(xs[col + 1], ys[row + 1]),
                },
                Rect2 {
                    min: Vec2::new(uxs[col], uys[row]),
                    max: Vec2::new(uxs[col + 1], uys[row + 1]),
                },
            );
        }
    }
}

fn rounded(g: &mut Geometry, r: Rect2, radius: f32) {
    let s = r.size();
    let rad = radius.min(s.x * 0.5).min(s.y * 0.5);
    if rad <= 0.0 {
        g.quad(r, Rect2::from_min_size(Vec2::ZERO, Vec2::ONE));
        return;
    }
    const SEGMENTS: usize = 8;
    let centers = [
        (Vec2::new(r.max.x - rad, r.min.y + rad), -90f32),
        (Vec2::new(r.max.x - rad, r.max.y - rad), 0.0),
        (Vec2::new(r.min.x + rad, r.max.y - rad), 90.0),
        (Vec2::new(r.min.x + rad, r.min.y + rad), 180.0),
    ];
    let mut ring = Vec::with_capacity(4 * (SEGMENTS + 1));
    for (c, start) in centers {
        for k in 0..=SEGMENTS {
            let a = (start + 90.0 * k as f32 / SEGMENTS as f32).to_radians();
            ring.push(c + Vec2::new(a.cos(), a.sin()) * rad);
        }
    }
    g.fan(
        r.center(),
        &ring,
        true,
        r,
        Rect2::from_min_size(Vec2::ZERO, Vec2::ONE),
    );
}

/// Point where a ray from the centre of `r` at `angle` (radians, y down) leaves the rect.
fn rect_boundary(r: Rect2, angle: f32) -> Vec2 {
    let c = r.center();
    let h = r.size() * 0.5;
    let d = Vec2::new(angle.cos(), angle.sin());
    let tx = if d.x.abs() > 1e-9 {
        h.x / d.x.abs()
    } else {
        f32::INFINITY
    };
    let ty = if d.y.abs() > 1e-9 {
        h.y / d.y.abs()
    } else {
        f32::INFINITY
    };
    c + d * tx.min(ty)
}

fn radial(g: &mut Geometry, r: Rect2, uv: Rect2, img: &UiImage, amount: f32) {
    use std::f32::consts::{FRAC_PI_2, TAU};
    if amount <= 0.0 || r.size().min_element() <= 0.0 {
        return;
    }
    // Angles grow clockwise on screen (y down).
    let start = match img.fill_origin {
        UiFillOrigin::Start => -FRAC_PI_2,
        UiFillOrigin::End => FRAC_PI_2,
    };
    let dir = if img.fill_clockwise { 1.0 } else { -1.0 };
    let sweep = amount * TAU;
    let h = r.size() * 0.5;
    let corner = (h.y).atan2(h.x);
    // Directions where the boundary bends (corners), in [0, TAU).
    let bends = [
        corner,
        std::f32::consts::PI - corner,
        std::f32::consts::PI + corner,
        TAU - corner,
    ];
    let mut offsets: Vec<f32> = vec![0.0, sweep];
    for b in bends {
        // Offset along the sweep at which direction `b` is reached.
        let rel = ((b - start) * dir).rem_euclid(TAU);
        if rel > 1e-6 && rel < sweep - 1e-6 {
            offsets.push(rel);
        }
    }
    offsets.sort_by(f32::total_cmp);
    let ring: Vec<Vec2> = offsets
        .iter()
        .map(|o| rect_boundary(r, start + dir * o))
        .collect();
    g.fan(r.center(), &ring, false, r, uv);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(w: f32, h: f32) -> Rect2 {
        Rect2::from_min_size(Vec2::ZERO, Vec2::new(w, h))
    }

    #[test]
    fn simple_quad_and_uv_rect() {
        let img = UiImage {
            uv_rect: Vec4::new(0.5, 0.0, 0.5, 0.25),
            ..UiImage::default()
        };
        let g = image_geometry(rect(10.0, 20.0), &img, Some(Vec2::splat(64.0)));
        assert_eq!(g.indices.len(), 6);
        assert!((g.area() - 200.0).abs() < 1e-3);
        assert_eq!(g.uv[0], Vec2::new(0.5, 0.0));
        assert_eq!(g.uv[2], Vec2::new(1.0, 0.25));
    }

    #[test]
    fn nine_slice_keeps_corners_unscaled() {
        let img = UiImage {
            slice_border: Vec4::splat(8.0),
            ..UiImage::default()
        };
        let g = image_geometry(rect(200.0, 100.0), &img, Some(Vec2::splat(32.0)));
        assert_eq!(g.indices.len(), 9 * 6);
        // The top-left corner quad is exactly 8×8 units and maps to 8×8 texels.
        assert_eq!(g.pos[0], Vec2::ZERO);
        assert_eq!(g.pos[2], Vec2::splat(8.0));
        assert!((g.uv[2] - Vec2::splat(0.25)).length() < 1e-6);
        assert!((g.area() - 20_000.0).abs() < 1e-2);
        // Without the centre: 8 quads.
        let frame = UiImage {
            fill_center: false,
            ..img.clone()
        };
        let g = image_geometry(rect(200.0, 100.0), &frame, Some(Vec2::splat(32.0)));
        assert_eq!(g.indices.len(), 8 * 6);
        // Too small for the borders: they shrink proportionally.
        let g = image_geometry(rect(8.0, 8.0), &img, Some(Vec2::splat(32.0)));
        assert!((g.area() - 64.0).abs() < 1e-3);
        assert_eq!(g.pos[2], Vec2::splat(4.0));
    }

    #[test]
    fn linear_fills() {
        let mut img = UiImage {
            fill_method: UiFillMethod::Horizontal,
            fill_amount: 0.25,
            ..UiImage::default()
        };
        let g = image_geometry(rect(100.0, 10.0), &img, None);
        assert!((g.area() - 250.0).abs() < 1e-3);
        assert_eq!(g.pos[1].x, 25.0);
        assert_eq!(g.uv[1].x, 0.25);
        img.fill_origin = UiFillOrigin::End;
        let g = image_geometry(rect(100.0, 10.0), &img, None);
        assert_eq!(g.pos[0].x, 75.0);
        img.fill_method = UiFillMethod::Vertical;
        img.fill_origin = UiFillOrigin::Start;
        let g = image_geometry(rect(10.0, 100.0), &img, None);
        assert_eq!(g.pos[0].y, 75.0, "vertical fills grow from the bottom");
        img.fill_amount = 0.0;
        assert!(
            image_geometry(rect(10.0, 100.0), &img, None)
                .indices
                .is_empty()
        );
        img.fill_amount = f32::NAN;
        assert!((image_geometry(rect(10.0, 100.0), &img, None).area() - 1000.0).abs() < 1e-3);
    }

    #[test]
    fn radial_fill_area_is_proportional() {
        let mut img = UiImage {
            fill_method: UiFillMethod::Radial,
            ..UiImage::default()
        };
        // Angle-based like other engines: on a square, 0.8 of a turn misses a 72° wedge
        // whose area is 1250 + 843.75 units.
        for (amount, expected) in [
            (0.25, 0.25),
            (0.5, 0.5),
            (0.125, 0.125),
            (1.0, 1.0),
            (0.8, 0.790_625),
        ] {
            img.fill_amount = amount;
            let g = image_geometry(rect(100.0, 100.0), &img, None);
            assert!(
                (g.area() / 10_000.0 - expected).abs() < 1e-3,
                "amount {amount}: {}",
                g.area()
            );
        }
        // A quarter clockwise from the top covers the top-right quadrant.
        img.fill_amount = 0.25;
        let g = image_geometry(rect(100.0, 100.0), &img, None);
        let b = Rect2::bounding(&g.pos);
        assert!(
            (b.min - Vec2::new(50.0, 0.0)).length() < 1e-3
                && (b.max - Vec2::new(100.0, 50.0)).length() < 1e-3,
            "{b:?}"
        );
        img.fill_clockwise = false;
        let g = image_geometry(rect(100.0, 100.0), &img, None);
        assert!(Rect2::bounding(&g.pos).min.length() < 1e-3);
        img.fill_amount = 0.0;
        assert!(
            image_geometry(rect(100.0, 100.0), &img, None)
                .indices
                .is_empty()
        );
    }

    #[test]
    fn preserve_aspect_and_rounded_corners() {
        let img = UiImage {
            preserve_aspect: true,
            ..UiImage::default()
        };
        let r = draw_rect(rect(100.0, 50.0), &img, Some(Vec2::new(10.0, 10.0)));
        assert_eq!(
            r,
            Rect2 {
                min: Vec2::new(25.0, 0.0),
                max: Vec2::new(75.0, 50.0)
            }
        );
        let round = UiImage {
            corner_radius: 10.0,
            ..UiImage::default()
        };
        let g = image_geometry(rect(100.0, 50.0), &round, None);
        let expected = 100.0 * 50.0 - (4.0 - std::f32::consts::PI) * 100.0;
        assert!((g.area() - expected).abs() < 5.0, "{}", g.area());
    }

    #[test]
    fn decoding_is_bounded() {
        assert!(decode_image("x.png", 1, b"not an image").is_err());
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 4]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let t = decode_image("x.png", 7, &png).unwrap();
        assert_eq!((t.width(), t.height(), t.generation()), (3, 2, 7));
        assert_eq!(&t.rgba()[..4], &[1, 2, 3, 4]);
        assert!(UiTexture::from_rgba("x", 0, 2, 2, vec![0; 3]).is_none());
    }
}
