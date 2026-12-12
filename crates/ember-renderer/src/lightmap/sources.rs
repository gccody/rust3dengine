//! What a lightmap bake reads besides plain geometry: the lights (with their IES profiles,
//! cookies and area shapes), alpha-tested cut-outs and levels of detail.
//!
//! The bake only stores *indirect* light (lights stay real time, see [`super::bake`]), but
//! the light that bounces is the light the forward shader draws: a spot light behind a
//! gobo throws its pattern on the floor, and that pattern is what the walls around it
//! pick up. So the bake evaluates lights the way `mesh.wgsl` does: profiles by the same
//! angles, cookies by the same projection, area lights with the same window, and
//! alpha-tested surfaces only block light where the shader keeps their texels.
//!
//! Levels of detail are baked per level ([`BakeLod`]): every other object sees an
//! entity's full-detail mesh, while the texels of a coarser level see that level instead
//! of the full-detail one (which would otherwise enclose them and leave them dark).

use std::collections::HashMap;
use std::f32::consts::PI;
use std::sync::Arc;

use glam::{Vec2, Vec3, Vec4};

use crate::frame::{
    DirectionalLightDesc, FrameDesc, LightTextureId, PointLightDesc, SpotLightDesc, UvTransform,
};
use crate::ies::{IesProfile, LIGHT_TEXTURE_SIZE, cookie_texels};
use crate::image_data::Rgba8Image;
use crate::lighting::{AreaLightDesc, AreaLightShape};
use crate::renderer::LightTexture;

/// Largest side of an [`AlphaMask`] (bigger images are sampled down to it).
pub const MAX_MASK_SIZE: u32 = 1024;

/// One level of detail of an object: meshes that stand for the same object share `group`
/// (the host's object id), and `level` 0 is the full-detail mesh.
///
/// Rays from the texels of level `n` of a group see level `n` of that group and level 0
/// of every other group; every other ray sees level 0 only. Meshes without a `BakeLod`
/// are seen by every ray.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BakeLod {
    /// The object the levels belong to.
    pub group: u64,
    /// The level (0: full detail).
    pub level: u32,
}

/// Whether a ray cast from a texel of `view` sees a mesh of `mesh` (see [`BakeLod`]).
#[must_use]
pub fn lod_visible(view: Option<BakeLod>, mesh: Option<BakeLod>) -> bool {
    match (view, mesh) {
        (_, None) => true,
        (Some(v), Some(m)) if v.group == m.group => v.level == m.level,
        (_, Some(m)) => m.level == 0,
    }
}

/// The coverage of an alpha-tested surface: base colour alpha (texture × factor) by its
/// first UV set, against the material's cutoff, as `mesh.wgsl` discards texels. Rays pass
/// through the texels it does not cover.
#[derive(Clone, Debug, PartialEq)]
pub struct AlphaMask {
    width: u32,
    height: u32,
    /// Alpha × the base colour's alpha factor, row-major, top row first.
    alpha: Vec<u8>,
    /// Coverage below this (0–255 scale) is cut out.
    cutoff: f32,
    /// The UV transforms the base colour texture is read with, applied in order.
    transforms: Vec<[[f32; 3]; 2]>,
}

impl AlphaMask {
    /// The mask of a surface whose base colour texture is `image` (`None`: no texture,
    /// coverage is `factor` everywhere), alpha factor `factor` and cutoff `cutoff`, reading
    /// the texture through `transforms` (applied in order; the slot's, then the
    /// material's). Images larger than [`MAX_MASK_SIZE`] are sampled down to it.
    #[must_use]
    pub fn new(
        image: Option<&Rgba8Image>,
        factor: f32,
        cutoff: f32,
        transforms: &[UvTransform],
    ) -> Self {
        let factor = if factor.is_finite() {
            factor.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let cutoff = if cutoff.is_finite() {
            cutoff.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let usable = image.filter(|i| {
            i.width > 0
                && i.height > 0
                && i.pixels.len() as u64 >= u64::from(i.width) * u64::from(i.height) * 4
        });
        let (width, height, alpha) = match usable {
            None => (1, 1, vec![(factor * 255.0).round() as u8]),
            Some(image) => {
                let (w, h) = (
                    image.width.min(MAX_MASK_SIZE),
                    image.height.min(MAX_MASK_SIZE),
                );
                let mut alpha = Vec::with_capacity((w * h) as usize);
                for y in 0..h {
                    let sy = (u64::from(y) * u64::from(image.height) / u64::from(h)) as usize;
                    for x in 0..w {
                        let sx = (u64::from(x) * u64::from(image.width) / u64::from(w)) as usize;
                        let a = image.pixels[(sy * image.width as usize + sx) * 4 + 3];
                        alpha.push((f32::from(a) * factor).round() as u8);
                    }
                }
                (w, h, alpha)
            }
        };
        Self {
            width,
            height,
            alpha,
            cutoff: cutoff * 255.0,
            transforms: transforms
                .iter()
                .filter(|t| !t.is_identity())
                .map(UvTransform::rows)
                .collect(),
        }
    }

    /// A surface rays always pass (alpha-blended materials cast no shadow).
    #[must_use]
    pub fn clear() -> Self {
        Self::new(None, 0.0, 1.0, &[])
    }

    /// Whether the surface is kept at texture coordinate `uv` (nearest texel, repeating).
    #[must_use]
    pub fn covered(&self, uv: Vec2) -> bool {
        let mut uv = uv;
        for [r0, r1] in &self.transforms {
            uv = Vec2::new(
                r0[0] * uv.x + r0[1] * uv.y + r0[2],
                r1[0] * uv.x + r1[1] * uv.y + r1[2],
            );
        }
        if !uv.is_finite() {
            return true;
        }
        let f = uv - uv.floor();
        let x = ((f.x * self.width as f32) as u32).min(self.width - 1);
        let y = ((f.y * self.height as f32) as u32).min(self.height - 1);
        f32::from(self.alpha[(y * self.width + x) as usize]) >= self.cutoff
    }
}

/// A light texture image as the bake samples it: linear colour times alpha, at the
/// resolution the GPU holds ([`LIGHT_TEXTURE_SIZE`]²), bilinear.
#[derive(Clone, Debug, PartialEq)]
pub struct CookieImage {
    texels: Vec<Vec3>,
}

impl CookieImage {
    /// The image as a cookie (see [`cookie_texels`]).
    #[must_use]
    pub fn new(image: &Rgba8Image) -> Self {
        let raw = cookie_texels(image);
        let texels = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|t| {
                Vec3::new(
                    half::f16::from_bits(t[0]).to_f32(),
                    half::f16::from_bits(t[1]).to_f32(),
                    half::f16::from_bits(t[2]).to_f32(),
                )
            })
            .collect();
        Self { texels }
    }

    /// Bilinear sample at `uv` (clamped to the edges, as the light texture sampler).
    #[must_use]
    pub fn sample(&self, uv: Vec2) -> Vec3 {
        let n = LIGHT_TEXTURE_SIZE as usize;
        if self.texels.len() < n * n || !uv.is_finite() {
            return Vec3::ONE;
        }
        let p = (uv.clamp(Vec2::ZERO, Vec2::ONE) * n as f32 - 0.5).max(Vec2::ZERO);
        let (x0, y0) = ((p.x as usize).min(n - 1), (p.y as usize).min(n - 1));
        let (x1, y1) = ((x0 + 1).min(n - 1), (y0 + 1).min(n - 1));
        let (tx, ty) = (p.x.fract(), p.y.fract());
        let at = |x: usize, y: usize| self.texels[y * n + x];
        let top = at(x0, y0).lerp(at(x1, y0), tx);
        let bottom = at(x0, y1).lerp(at(x1, y1), tx);
        top.lerp(bottom, ty)
    }
}

/// An IES profile oriented in the world (`cone_attenuation` in `mesh.wgsl`).
#[derive(Clone, Debug, PartialEq)]
pub struct BakeProfile {
    /// The profile.
    pub profile: Arc<IesProfile>,
    /// Unit direction of the profile's nadir (0° vertical).
    pub nadir: Vec3,
    /// Unit direction of its 0° horizontal angle (square to `nadir`).
    pub right: Vec3,
}

impl BakeProfile {
    /// Relative intensity (0–1) towards unit direction `d` from the light.
    #[must_use]
    pub fn factor(&self, d: Vec3) -> f32 {
        let up = self.right.cross(self.nadir);
        let theta = self.nadir.dot(d).clamp(-1.0, 1.0).acos().to_degrees();
        let phi = d
            .dot(up)
            .atan2(d.dot(self.right))
            .to_degrees()
            .rem_euclid(360.0);
        self.profile.sample(theta, phi)
    }
}

/// A spot light's cookie in the world (`light_cookie` in `mesh.wgsl`).
#[derive(Clone, Debug, PartialEq)]
pub struct SpotCookie {
    /// The image.
    pub image: Arc<CookieImage>,
    /// Unit cone axis.
    pub axis: Vec3,
    /// Unit right axis of the image (square to `axis`).
    pub right: Vec3,
    /// `1 / tan(outer angle)`.
    pub inv_tan: f32,
}

impl SpotCookie {
    /// The colour let through towards unit direction `d` from the light.
    #[must_use]
    pub fn color(&self, d: Vec3) -> Vec3 {
        let up = self.right.cross(self.axis);
        let z = d.dot(self.axis);
        if z <= 1e-4 {
            return Vec3::ZERO;
        }
        let uv = Vec2::new(d.dot(self.right), -d.dot(up)) / z * self.inv_tan * 0.5 + 0.5;
        self.image.sample(uv)
    }
}

/// The primary sun's cookie in the world (`sun_cookie` in `mesh.wgsl`).
#[derive(Clone, Debug, PartialEq)]
pub struct SunCookieMap {
    /// The image.
    pub image: Arc<CookieImage>,
    /// `u = dot(p, u_row.xyz) + u_row.w`.
    pub u_row: Vec4,
    /// `v = dot(p, v_row.xyz) + v_row.w`.
    pub v_row: Vec4,
}

impl SunCookieMap {
    /// The colour let through at world point `p` (the image repeats).
    #[must_use]
    pub fn color(&self, p: Vec3) -> Vec3 {
        let uv = Vec2::new(
            p.dot(self.u_row.truncate()) + self.u_row.w,
            p.dot(self.v_row.truncate()) + self.v_row.w,
        );
        self.image.sample(uv - uv.floor())
    }
}

/// An area light as the bake samples it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BakeAreaLight {
    /// Centre.
    pub position: Vec3,
    /// Unit width axis.
    pub right: Vec3,
    /// Unit height axis.
    pub up: Vec3,
    /// Half width and half height.
    pub half: Vec2,
    /// An ellipse inscribed in the rectangle.
    pub disc: bool,
    /// Emitted radiance (colour × intensity / area).
    pub radiance: Vec3,
    /// Emits from both faces (otherwise from the `right × up` side only).
    pub two_sided: bool,
    /// Distance from the shape where the light reaches zero.
    pub range: f32,
}

impl BakeAreaLight {
    /// The area light of `desc` (`None` for a light that emits nothing or is malformed).
    #[must_use]
    pub fn new(desc: &AreaLightDesc) -> Option<Self> {
        let color = super::bake::light_color(desc.color, desc.intensity)?;
        let area = desc.area();
        if !(desc.position.is_finite()
            && desc.right.is_finite()
            && desc.up.is_finite()
            && area.is_finite()
            && area > 1e-6
            && desc.range.is_finite()
            && desc.range > 0.0)
        {
            return None;
        }
        let right = desc.right.try_normalize()?;
        let up = (desc.up - right * desc.up.dot(right)).try_normalize()?;
        Some(Self {
            position: desc.position,
            right,
            up,
            half: Vec2::new(desc.width, desc.height) * 0.5,
            disc: desc.shape == AreaLightShape::Disc,
            radiance: color / area,
            two_sided: desc.two_sided,
            range: desc.range,
        })
    }

    /// Unit normal of the emitting face.
    #[must_use]
    pub fn normal(&self) -> Vec3 {
        self.right.cross(self.up)
    }

    /// Surface area.
    #[must_use]
    pub fn area(&self) -> f32 {
        let a = 4.0 * self.half.x * self.half.y;
        if self.disc { a * PI / 4.0 } else { a }
    }

    /// The point of the shape for the unit square sample `r` (uniform over the area).
    #[must_use]
    pub fn point(&self, r: Vec2) -> Vec3 {
        let local = if self.disc {
            let radius = r.x.sqrt();
            let angle = 2.0 * PI * r.y;
            Vec2::new(angle.cos(), angle.sin()) * radius * self.half
        } else {
            (r * 2.0 - 1.0) * self.half
        };
        self.position + self.right * local.x + self.up * local.y
    }

    /// The shader's range window at `p` (`area_window` in `area.wgsl`): distance to the
    /// shape, fading to zero at `range`.
    #[must_use]
    pub fn window(&self, p: Vec3) -> f32 {
        let n = self.normal();
        let rel = p - self.position;
        let on_plane = rel - n * rel.dot(n);
        let mut local = Vec2::new(on_plane.dot(self.right), on_plane.dot(self.up));
        if self.disc {
            let e = local / self.half.max(Vec2::splat(1e-6));
            if e.length_squared() > 1.0 {
                local *= 1.0 / e.length();
            }
        } else {
            local = local.clamp(-self.half, self.half);
        }
        let nearest = self.position + self.right * local.x + self.up * local.y;
        let r = p.distance(nearest) / self.range.max(1e-4);
        let w = (1.0 - r * r * r * r).clamp(0.0, 1.0);
        w * w
    }
}

/// A light as the bake sees it: colour already multiplied by intensity, as the forward
/// shader receives it.
#[derive(Clone, Debug, PartialEq)]
pub enum BakeLight {
    /// Parallel light travelling along `direction` (unit).
    Directional {
        /// Direction the light travels.
        direction: Vec3,
        /// Illuminance (RGB).
        color: Vec3,
        /// A cookie projected along the direction (the primary sun's).
        cookie: Option<SunCookieMap>,
    },
    /// A point light (inverse-square falloff windowed to `range`).
    Point {
        /// Position.
        position: Vec3,
        /// Intensity (RGB).
        color: Vec3,
        /// Distance where the light reaches zero.
        range: f32,
        /// An IES profile shaping it.
        profile: Option<BakeProfile>,
    },
    /// A spot light: a point light inside a cone.
    Spot {
        /// Position.
        position: Vec3,
        /// Unit cone axis.
        direction: Vec3,
        /// Intensity along the axis (RGB).
        color: Vec3,
        /// Distance where the light reaches zero.
        range: f32,
        /// `1 / (cos inner − cos outer)`.
        cone_scale: f32,
        /// `−cos outer × cone_scale`.
        cone_offset: f32,
        /// An IES profile shaping it inside the cone.
        profile: Option<BakeProfile>,
        /// A cookie projected through the cone.
        cookie: Option<SpotCookie>,
    },
    /// A rectangle or disc light.
    Area(BakeAreaLight),
}

impl BakeLight {
    /// The lights of a frame: the sun, the other directional lights, point, spot and area
    /// lights (invalid ones dropped, like the forward shader's), without light textures.
    #[must_use]
    pub fn from_frame(frame: &FrameDesc<'_>) -> Vec<Self> {
        Self::from_frame_with_textures(frame, &[])
    }

    /// [`Self::from_frame`] with the frame's light textures: a [`LightTextureId`] indexes
    /// `textures`, as it indexes the list given to
    /// [`crate::Renderer::set_light_textures`] (ids past it, or of the wrong kind, are
    /// ignored).
    #[must_use]
    pub fn from_frame_with_textures(frame: &FrameDesc<'_>, textures: &[LightTexture]) -> Vec<Self> {
        let mut cookies: HashMap<u32, Arc<CookieImage>> = HashMap::new();
        let mut profiles: HashMap<u32, Arc<IesProfile>> = HashMap::new();
        let mut cookie = |id: LightTextureId| -> Option<Arc<CookieImage>> {
            if let Some(c) = cookies.get(&id.0) {
                return Some(Arc::clone(c));
            }
            let LightTexture::Cookie(image) = textures.get(id.0 as usize)? else {
                return None;
            };
            let c = Arc::new(CookieImage::new(image));
            cookies.insert(id.0, Arc::clone(&c));
            Some(c)
        };
        let mut profile = |id: LightTextureId| -> Option<Arc<IesProfile>> {
            if let Some(p) = profiles.get(&id.0) {
                return Some(Arc::clone(p));
            }
            let LightTexture::Profile(p) = textures.get(id.0 as usize)? else {
                return None;
            };
            let p = Arc::new(p.clone());
            profiles.insert(id.0, Arc::clone(&p));
            Some(p)
        };
        let count = textures.len() as u32;
        let mut out = Vec::new();
        let mut directional = |l: &DirectionalLightDesc, primary: bool| {
            let color = super::bake::light_color(l.color, l.intensity)?;
            let direction = l.direction.try_normalize()?;
            // Only the primary sun projects its cookie (as in the forward shader).
            let cookie = l
                .cookie
                .as_ref()
                .filter(|_| primary)
                .and_then(|c| {
                    let (u, v) = crate::lights::sun_cookie_rows(c, direction, count)?;
                    Some((cookie(c.texture)?, u, v))
                })
                .map(|(image, u, v)| SunCookieMap {
                    image,
                    u_row: Vec4::from_array(u),
                    v_row: Vec4::from_array(v),
                });
            Some(Self::Directional {
                direction,
                color,
                cookie,
            })
        };
        out.extend(frame.sun.as_ref().and_then(|l| directional(l, true)));
        out.extend(
            frame
                .directional_lights
                .iter()
                .filter_map(|l| directional(l, false)),
        );
        for l in frame.point_lights {
            let l: &PointLightDesc = l;
            let Some(color) = super::bake::light_color(l.color, l.intensity) else {
                continue;
            };
            if !(l.position.is_finite() && l.range.is_finite() && l.range > 0.0) {
                continue;
            }
            let profile = l.profile.and_then(&mut profile).map(|p| {
                let (nadir, right) = crate::lights::light_basis(l.rotation, Vec3::NEG_Y);
                BakeProfile {
                    profile: p,
                    nadir,
                    right,
                }
            });
            out.push(Self::Point {
                position: l.position,
                color,
                range: l.range,
                profile,
            });
        }
        for l in frame.spot_lights {
            let l: &SpotLightDesc = l;
            let Some(color) = super::bake::light_color(l.color, l.intensity) else {
                continue;
            };
            let Some(direction) = l.direction.try_normalize() else {
                continue;
            };
            if !(l.position.is_finite() && l.range.is_finite() && l.range > 0.0) {
                continue;
            }
            let (inner, outer) = l.cone_angles();
            let scale = 1.0 / (inner.cos() - outer.cos()).max(1e-4);
            let right = crate::lights::spot_right(l.rotation, direction);
            out.push(Self::Spot {
                position: l.position,
                direction,
                color,
                range: l.range,
                cone_scale: scale,
                cone_offset: -outer.cos() * scale,
                profile: l.profile.and_then(&mut profile).map(|p| BakeProfile {
                    profile: p,
                    nadir: direction,
                    right,
                }),
                cookie: l.cookie.and_then(&mut cookie).map(|image| SpotCookie {
                    image,
                    axis: direction,
                    right,
                    inv_tan: 1.0 / outer.tan().max(1e-4),
                }),
            });
        }
        out.extend(
            frame
                .area_lights
                .iter()
                .filter_map(BakeAreaLight::new)
                .map(Self::Area),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Quat;

    /// A round downlight: full intensity to 30°, half at 45°, dark from 60°.
    const DOWNLIGHT: &str = "IESNA:LM-63-2002\n[TEST] downlight\n[MANUFAC] Ember\nTILT=NONE\n\
        1 1000 2 5 1 1 2 0.1 0.1 0\n1 1 50\n0 30 45 60 90\n0\n400 400 200 0 0\n";

    fn image(w: u32, h: u32, alpha: impl Fn(u32, u32) -> u8) -> Rgba8Image {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend([255, 255, 255, alpha(x, y)]);
            }
        }
        Rgba8Image {
            width: w,
            height: h,
            pixels,
        }
    }

    #[test]
    fn lod_levels_see_themselves_and_everyone_else_full_detail() {
        let a0 = Some(BakeLod { group: 1, level: 0 });
        let a1 = Some(BakeLod { group: 1, level: 1 });
        let b0 = Some(BakeLod { group: 2, level: 0 });
        let b1 = Some(BakeLod { group: 2, level: 1 });
        // Plain rays and plain meshes see full detail.
        assert!(lod_visible(None, None));
        assert!(lod_visible(None, a0));
        assert!(!lod_visible(None, a1));
        assert!(lod_visible(a1, None));
        // A coarse level sees itself, not its own full detail, and others at full detail.
        assert!(lod_visible(a1, a1));
        assert!(!lod_visible(a1, a0));
        assert!(lod_visible(a1, b0));
        assert!(!lod_visible(a1, b1));
        assert!(lod_visible(a0, a0) && !lod_visible(a0, a1));
    }

    #[test]
    fn alpha_masks_cut_where_the_shader_discards() {
        // Left half transparent.
        let img = image(8, 4, |x, _| if x < 4 { 0 } else { 255 });
        let m = AlphaMask::new(Some(&img), 1.0, 0.5, &[]);
        assert!(!m.covered(Vec2::new(0.2, 0.5)));
        assert!(m.covered(Vec2::new(0.7, 0.5)));
        // Repeats outside 0..1.
        assert!(!m.covered(Vec2::new(1.2, 3.5)));
        assert!(m.covered(Vec2::new(-0.3, 0.5)));
        // The alpha factor scales coverage.
        let faded = AlphaMask::new(Some(&img), 0.4, 0.5, &[]);
        assert!(!faded.covered(Vec2::new(0.7, 0.5)));
        // No texture: the factor alone.
        assert!(AlphaMask::new(None, 0.6, 0.5, &[]).covered(Vec2::ZERO));
        assert!(!AlphaMask::clear().covered(Vec2::new(0.3, 0.3)));
        // UV transforms: offset by half a tile swaps the halves.
        let shifted = AlphaMask::new(
            Some(&img),
            1.0,
            0.5,
            &[UvTransform {
                offset: Vec2::new(0.5, 0.0),
                ..UvTransform::IDENTITY
            }],
        );
        assert!(shifted.covered(Vec2::new(0.2, 0.5)));
        assert!(!shifted.covered(Vec2::new(0.7, 0.5)));
        // Huge images are sampled down.
        let big = image(4096, 2, |x, _| if x < 2048 { 0 } else { 255 });
        let m = AlphaMask::new(Some(&big), 1.0, 0.5, &[]);
        assert_eq!(m.width, MAX_MASK_SIZE);
        assert!(!m.covered(Vec2::new(0.25, 0.5)) && m.covered(Vec2::new(0.75, 0.5)));
    }

    #[test]
    fn area_lights_sample_their_shape_and_window_like_the_shader() {
        let desc = AreaLightDesc {
            position: Vec3::new(0.0, 3.0, 0.0),
            right: Vec3::X,
            up: Vec3::Z,
            width: 2.0,
            height: 1.0,
            shape: AreaLightShape::Rectangle,
            color: Vec3::ONE,
            intensity: 4.0,
            two_sided: false,
            range: 10.0,
            cast_shadows: false,
        };
        let l = BakeAreaLight::new(&desc).unwrap();
        // X × Z = −Y: it faces down.
        assert!((l.normal() - Vec3::NEG_Y).length() < 1e-6);
        assert!((l.area() - 2.0).abs() < 1e-6);
        assert!((l.radiance - Vec3::splat(2.0)).length() < 1e-6);
        for r in [Vec2::ZERO, Vec2::ONE, Vec2::new(0.3, 0.9)] {
            let p = l.point(r) - l.position;
            assert!(p.x.abs() <= 1.0 + 1e-6 && p.z.abs() <= 0.5 + 1e-6 && p.y.abs() < 1e-6);
        }
        // The window: 1 on the light, 0 at range from the shape's edge.
        assert!((l.window(Vec3::new(0.5, 3.0, 0.2)) - 1.0).abs() < 1e-6);
        assert!(l.window(Vec3::new(11.0, 3.0, 0.0)) < 1e-6);
        assert!(l.window(Vec3::new(0.0, -6.0, 0.0)) > 0.0);
        let disc = BakeAreaLight::new(&AreaLightDesc {
            shape: AreaLightShape::Disc,
            ..desc
        })
        .unwrap();
        assert!((disc.area() - PI / 2.0).abs() < 1e-5);
        for r in [Vec2::ONE, Vec2::new(0.99, 0.13)] {
            let p = disc.point(r) - disc.position;
            assert!((p.x).powi(2) + (p.z / 0.5).powi(2) <= 1.0 + 1e-4);
        }
        // Lights that emit nothing are dropped.
        assert!(
            BakeAreaLight::new(&AreaLightDesc {
                intensity: 0.0,
                ..desc
            })
            .is_none()
        );
        assert!(BakeAreaLight::new(&AreaLightDesc { width: 0.0, ..desc }).is_none());
    }

    #[test]
    fn frames_resolve_profiles_and_cookies_by_texture_id() {
        use crate::frame::{CameraDesc, SunCookie};
        use crate::settings::RenderSettings;
        let settings = RenderSettings::default();
        let camera = CameraDesc::look_at(Vec3::Z, Vec3::ZERO, 1.0, 0.1, 10.0);
        // Black on the left half of the image, white on the right.
        let mut pixels = Vec::new();
        for _y in 0..4 {
            for x in 0..4 {
                let c = if x < 2 { 0 } else { 255 };
                pixels.extend([c, c, c, 255]);
            }
        }
        let gobo = Rgba8Image {
            width: 4,
            height: 4,
            pixels,
        };
        let profile = IesProfile::parse(DOWNLIGHT.as_bytes()).unwrap();
        let textures = [LightTexture::Cookie(gobo), LightTexture::Profile(profile)];
        let spots = [SpotLightDesc {
            position: Vec3::Y * 4.0,
            direction: Vec3::NEG_Y,
            color: Vec3::ONE,
            intensity: 10.0,
            range: 20.0,
            inner_angle: 0.3,
            outer_angle: 0.6,
            cast_shadows: false,
            rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            profile: Some(LightTextureId(1)),
            cookie: Some(LightTextureId(0)),
        }];
        let points = [PointLightDesc {
            position: Vec3::ZERO,
            color: Vec3::ONE,
            intensity: 1.0,
            range: 5.0,
            cast_shadows: false,
            rotation: Quat::IDENTITY,
            // The wrong kind: ignored.
            profile: Some(LightTextureId(0)),
        }];
        let sun = DirectionalLightDesc {
            direction: Vec3::NEG_Y,
            color: Vec3::ONE,
            intensity: 2.0,
            cast_shadows: false,
            cookie: Some(SunCookie {
                texture: LightTextureId(0),
                size: 4.0,
                origin: Vec3::ZERO,
                rotation: Quat::IDENTITY,
            }),
        };
        let frame = FrameDesc {
            sun: Some(sun),
            spot_lights: &spots,
            point_lights: &points,
            ..FrameDesc::new(camera, &settings)
        };
        let lights = BakeLight::from_frame_with_textures(&frame, &textures);
        assert_eq!(lights.len(), 3);
        let BakeLight::Directional {
            cookie: Some(sun_cookie),
            ..
        } = &lights[0]
        else {
            panic!("{:?}", lights[0]);
        };
        let BakeLight::Point { profile: None, .. } = &lights[1] else {
            panic!("{:?}", lights[1]);
        };
        let BakeLight::Spot {
            profile: Some(p),
            cookie: Some(c),
            ..
        } = &lights[2]
        else {
            panic!("{:?}", lights[2]);
        };
        // The sun cookie repeats every 4 m and its two halves differ.
        let a = sun_cookie.color(Vec3::new(0.5, 0.0, 0.5));
        assert!((a - sun_cookie.color(Vec3::new(4.5, 0.0, 4.5))).length() < 1e-3);
        let b = sun_cookie.color(Vec3::new(2.5, 0.0, 0.5));
        assert!((a - b).length() > 0.5, "{a} {b}");
        // The spot cookie: the two sides of the cone differ, straight down is between.
        let left = c.color((Vec3::NEG_Y + c.right * 0.3).normalize());
        let right = c.color((Vec3::NEG_Y - c.right * 0.3).normalize());
        assert!((left - right).length() > 0.5, "{left} {right}");
        assert_eq!(c.color(Vec3::Y), Vec3::ZERO);
        // The profile is brightest down its nadir.
        assert!(p.factor(Vec3::NEG_Y) > 0.99);
        assert!(p.factor(Vec3::Y) < 0.01);
        // Without textures, the same frame has plain lights.
        let plain = BakeLight::from_frame(&frame);
        assert!(matches!(
            &plain[0],
            BakeLight::Directional { cookie: None, .. }
        ));
        assert!(matches!(
            &plain[2],
            BakeLight::Spot {
                profile: None,
                cookie: None,
                ..
            }
        ));
    }
}
