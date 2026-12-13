//! Per-frame scene description handed to [`crate::Renderer::render`], plus resource handles
//! and material parameters.
//!
//! The renderer is decoupled from the ECS: each frame the runtime extracts cameras, lights and
//! draw items into a [`FrameDesc`]. Nothing here is retained between frames.

use glam::{Affine3A, Mat3, Mat4, Quat, Vec2, Vec3, Vec4};

use crate::effects::{ReflectionProbeDesc, StylizedShading};
use crate::settings::{ColorGradingSettings, DepthOfFieldSettings, RenderSettings};

/// Handle to a GPU mesh created with [`crate::Renderer::create_mesh`].
///
/// Handles are generational: using a handle after [`crate::Renderer::destroy_mesh`] is safe
/// (the draw is skipped) even if the slot was reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

impl MeshHandle {
    /// A handle no mesh ever has: draws of it are skipped. Hosts that keep their draw list
    /// between frames ([`DrawChanges`]) put such draws where they removed draws in place,
    /// instead of shifting every later draw (which would change them all).
    pub const NONE: Self = Self {
        index: u32::MAX,
        generation: u32::MAX,
    };
}

/// Handle to a GPU texture created by the renderer. Generational like [`MeshHandle`];
/// a stale handle falls back to the default texture for its material slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextureHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

/// How a material's alpha (base color alpha times base color texture alpha) is used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AlphaMode {
    /// Alpha is ignored; the surface is fully opaque.
    #[default]
    Opaque,
    /// Alpha test: fragments with alpha below the cutoff are discarded. Rendered with the
    /// opaque geometry, casts (cut-out) shadows and receives SSAO.
    Mask(f32),
    /// Alpha blending: rendered after opaque geometry and the sky, sorted back to front,
    /// depth tested without depth writes. Casts no shadow and is not part of SSAO.
    Blend,
}

impl AlphaMode {
    /// glTF's default alpha cutoff for [`AlphaMode::Mask`].
    pub const DEFAULT_CUTOFF: f32 = 0.5;

    /// Shader id: 0 opaque, 1 mask, 2 blend.
    pub(crate) fn shader_id(self) -> f32 {
        match self {
            Self::Opaque => 0.0,
            Self::Mask(_) => 1.0,
            Self::Blend => 2.0,
        }
    }

    /// Sanitized cutoff (only meaningful for [`AlphaMode::Mask`]).
    pub(crate) fn cutoff(self) -> f32 {
        match self {
            Self::Mask(c) if c.is_finite() => c.clamp(0.0, 1.0),
            Self::Mask(_) => Self::DEFAULT_CUTOFF,
            _ => 0.0,
        }
    }
}

/// A texture-coordinate transform (glTF `KHR_texture_transform`): `uv' = T · R · S · uv`
/// with the offset `T`, a counter-clockwise rotation `R` (radians) and the scale `S`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UvTransform {
    /// UV offset.
    pub offset: Vec2,
    /// Rotation in radians (counter-clockwise in UV space).
    pub rotation: f32,
    /// UV scale.
    pub scale: Vec2,
}

impl Default for UvTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl UvTransform {
    /// The identity transform.
    pub const IDENTITY: Self = Self {
        offset: Vec2::ZERO,
        rotation: 0.0,
        scale: Vec2::ONE,
    };

    /// Returns `true` for the identity transform.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    /// The two rows of the 2×3 affine matrix (non-finite components fall back to the
    /// identity's).
    #[must_use]
    pub fn rows(&self) -> [[f32; 3]; 2] {
        let finite2 = |v: Vec2, fallback: Vec2| if v.is_finite() { v } else { fallback };
        let offset = finite2(self.offset, Vec2::ZERO);
        let scale = finite2(self.scale, Vec2::ONE);
        let rotation = if self.rotation.is_finite() {
            self.rotation
        } else {
            0.0
        };
        let (sin, cos) = rotation.sin_cos();
        [
            [cos * scale.x, sin * scale.y, offset.x],
            [-sin * scale.x, cos * scale.y, offset.y],
        ]
    }

    /// Applies the transform to a texture coordinate.
    #[must_use]
    pub fn apply(&self, uv: Vec2) -> Vec2 {
        let [r0, r1] = self.rows();
        Vec2::new(
            r0[0] * uv.x + r0[1] * uv.y + r0[2],
            r1[0] * uv.x + r1[1] * uv.y + r1[2],
        )
    }
}

/// Texture filtering of a material's textures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextureFilter {
    /// Trilinear filtering with 8× anisotropy (smooth; the default).
    #[default]
    Linear,
    /// Nearest-neighbour texels with nearest mip selection (crisp pixel art).
    Nearest,
}

/// Texture-coordinate wrapping outside `0..1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextureWrap {
    /// Tile the texture (the default).
    #[default]
    Repeat,
    /// Clamp to the edge texels.
    Clamp,
    /// Tile with every other repetition mirrored.
    Mirror,
}

/// Sampler state of a material's textures (material-wide in
/// [`MaterialParams::sampler`], per texture in [`MaterialParams::texture_samplers`]).
/// Samplers are created once per distinct value and shared by every material using it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SamplerOptions {
    /// Minification/magnification filter.
    pub filter: TextureFilter,
    /// Wrapping along U.
    pub wrap_u: TextureWrap,
    /// Wrapping along V.
    pub wrap_v: TextureWrap,
}

impl SamplerOptions {
    /// Bits a sampler packs into ([`Self::bits`]).
    const BITS: u32 = 5;

    /// The options packed into the low five bits, so a material key holds the samplers of
    /// its five slots in one word (hashed once per draw instead of fifteen enums).
    #[must_use]
    pub(crate) fn bits(self) -> u32 {
        let wrap = |w: TextureWrap| match w {
            TextureWrap::Repeat => 0,
            TextureWrap::Clamp => 1,
            TextureWrap::Mirror => 2,
        };
        u32::from(self.filter == TextureFilter::Nearest)
            | wrap(self.wrap_u) << 1
            | wrap(self.wrap_v) << 3
    }

    /// The options of [`Self::bits`] (higher bits are ignored).
    #[must_use]
    pub(crate) fn from_bits(bits: u32) -> Self {
        let wrap = |w: u32| match w & 3 {
            1 => TextureWrap::Clamp,
            2 => TextureWrap::Mirror,
            _ => TextureWrap::Repeat,
        };
        Self {
            filter: if bits & 1 == 1 {
                TextureFilter::Nearest
            } else {
                TextureFilter::Linear
            },
            wrap_u: wrap(bits >> 1),
            wrap_v: wrap(bits >> 3),
        }
    }
}

/// PBR metallic-roughness material parameters, passed inline with every draw.
///
/// Factors multiply the corresponding texture values exactly as in glTF 2.0.
/// Color factors are linear RGB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialParams {
    /// Linear base color factor (RGBA). Alpha is used according to [`Self::alpha_mode`].
    pub base_color: Vec4,
    /// Metalness factor in `[0, 1]`.
    pub metallic: f32,
    /// Perceptual roughness factor in `[0, 1]`.
    pub roughness: f32,
    /// Linear emissive color factor.
    pub emissive: Vec3,
    /// Emissive multiplier (`KHR_materials_emissive_strength`).
    pub emissive_strength: f32,
    /// Scale applied to the X/Y components of the tangent-space normal map.
    pub normal_scale: f32,
    /// Strength of the occlusion texture in `[0, 1]`.
    pub occlusion_strength: f32,
    /// sRGB base color texture (RGB) with alpha.
    pub base_color_texture: Option<TextureHandle>,
    /// Linear texture: roughness in G, metalness in B.
    pub metallic_roughness_texture: Option<TextureHandle>,
    /// Linear tangent-space normal map (OpenGL convention, +Y up).
    pub normal_texture: Option<TextureHandle>,
    /// Linear ambient occlusion texture (R channel).
    pub occlusion_texture: Option<TextureHandle>,
    /// sRGB emissive texture.
    pub emissive_texture: Option<TextureHandle>,
    /// Disables back-face culling and lights back faces with flipped normals.
    pub double_sided: bool,
    /// Opaque, alpha-tested or alpha-blended.
    pub alpha_mode: AlphaMode,
    /// Texture-coordinate transform of each texture, in the order base color,
    /// metallic-roughness, normal, occlusion, emissive (`KHR_texture_transform`).
    pub uv_transforms: [UvTransform; 5],
    /// Material-wide tiling/offset/rotation, applied after each slot's transform (so a
    /// material can tile a glTF texture that has its own `KHR_texture_transform`).
    pub uv_transform: UvTransform,
    /// Filtering and wrapping of the material's textures.
    pub sampler: SamplerOptions,
    /// Per-texture filtering and wrapping, in the order of [`Self::uv_transforms`]; `None`
    /// uses [`Self::sampler`]. glTF imports fill these from the model's samplers.
    pub texture_samplers: [Option<SamplerOptions>; 5],
    /// Toon bands, rim light and outline (plain PBR by default).
    pub stylized: StylizedShading,
    /// Clearcoat, sheen and specular layers (none by default).
    pub layers: MaterialLayers,
    /// The textures are an atlas of equal cells that the mesh's UVs address cell by cell,
    /// repeating within a cell (see [`TextureAtlas`]); `None`: plain texture coordinates.
    pub atlas: Option<TextureAtlas>,
    /// A custom material shader and its parameters (`None`: the built-in shading). A
    /// destroyed or failed shader falls back to the built-in shading.
    pub custom: Option<crate::custom_shader::CustomShading>,
}

impl Default for MaterialParams {
    /// White dielectric with roughness 0.5.
    fn default() -> Self {
        Self {
            base_color: Vec4::ONE,
            metallic: 0.0,
            roughness: 0.5,
            emissive: Vec3::ZERO,
            emissive_strength: 1.0,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
            double_sided: false,
            alpha_mode: AlphaMode::Opaque,
            uv_transforms: [UvTransform::IDENTITY; 5],
            uv_transform: UvTransform::IDENTITY,
            sampler: SamplerOptions::default(),
            texture_samplers: [None; 5],
            stylized: StylizedShading::default(),
            layers: MaterialLayers::default(),
            atlas: None,
            custom: None,
        }
    }
}

/// A texture atlas of `columns` x `rows` equal cells that mesh UVs address cell by cell, so
/// one face can repeat a cell's texture across it: a greedy-meshed voxel face of 5 x 3
/// blocks is one quad, not fifteen, and still shows fifteen block textures.
///
/// A UV's whole part divided by [`TextureAtlas::SPAN`] picks the cell (`u` its column, `v`
/// its row, from the top left) and the rest is the position within it in repeats: `(2 *
/// 1024 + 3.5, 1 * 1024 + 0.25)` is a quarter down and halfway across a repeat of the cell
/// in column 2, row 1. Positions run from 0 to `SPAN - 1` (a quad spanning more repeats is
/// split; half a repeat beyond either end is still read as the same cell), and an
/// atlas has at most [`TextureAtlas::MAX_CELLS`] cells a side: UVs stay small enough for
/// `f32` to place texels exactly. Each repeat shows the cell's texture without its `inset` margin (the
/// padding atlases keep around a texture so mipmaps do not bleed between cells). Sampling
/// uses the gradients of the unwrapped position, so the repeats' seams pick the same mip
/// level as their neighbours. The UV transforms do not apply to an atlas material.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextureAtlas {
    /// Cells across.
    pub columns: u32,
    /// Cells down.
    pub rows: u32,
    /// The margin around each cell's texture, as a fraction of the cell (0 to just under
    /// 0.5).
    pub inset: f32,
}

impl TextureAtlas {
    /// How far apart cells are in UV units: positions within a cell stay below it.
    pub const SPAN: f32 = 1024.0;
    /// The most cells along each side (UVs up to `64 * 1024` still resolve 1/128 repeat).
    pub const MAX_CELLS: u32 = 64;

    /// The atlas with its sizes kept to `1..=MAX_CELLS` cells and its inset to
    /// `[0, 0.49]` (non-finite: 0).
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            columns: self.columns.clamp(1, Self::MAX_CELLS),
            rows: self.rows.clamp(1, Self::MAX_CELLS),
            inset: if self.inset.is_finite() {
                self.inset.clamp(0.0, 0.49)
            } else {
                0.0
            },
        }
    }

    /// The UV of position `local` (in repeats) within cell (`column`, `row`).
    #[must_use]
    pub fn uv(column: u32, row: u32, local: Vec2) -> Vec2 {
        Vec2::new(column as f32, row as f32) * Self::SPAN + local
    }
}

/// Clearcoat, sheen and specular layers of a material, glTF's `KHR_materials_clearcoat`,
/// `KHR_materials_sheen`, `KHR_materials_specular` and `KHR_materials_ior` (factors only).
/// The default is the core glTF material: no coat, no sheen, a dielectric reflecting 4 %
/// head-on (IOR 1.5). Shaded by the forward pass and the area lights (`mesh.wgsl`,
/// `area.wgsl`): the coat is a second GGX lobe with a fixed 4 % Fresnel that dims the
/// layers under it, the sheen a Charlie lobe (Estevez and Kulla) with Neubelt's visibility.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialLayers {
    /// Clearcoat strength in `[0, 1]`.
    pub clearcoat: f32,
    /// Perceptual roughness of the clearcoat in `[0, 1]`.
    pub clearcoat_roughness: f32,
    /// Linear sheen color (black: no sheen).
    pub sheen_color: Vec3,
    /// Perceptual roughness of the sheen in `[0, 1]`.
    pub sheen_roughness: f32,
    /// Strength of a dielectric's reflection in `[0, 1]`.
    pub specular: f32,
    /// Linear tint of a dielectric's head-on reflection.
    pub specular_color: Vec3,
    /// Index of refraction of a dielectric (`[1, 5]`).
    pub ior: f32,
}

impl Default for MaterialLayers {
    fn default() -> Self {
        Self {
            clearcoat: 0.0,
            clearcoat_roughness: 0.0,
            sheen_color: Vec3::ZERO,
            sheen_roughness: 0.0,
            specular: 1.0,
            specular_color: Vec3::ONE,
            ior: 1.5,
        }
    }
}

impl MaterialLayers {
    /// The layers as the shader reads them (`DrawData::coat`, `sheen`, `specular`):
    /// clearcoat, clearcoat roughness, sheen roughness; the sheen color; the dielectric's
    /// head-on reflectance `((ior − 1) / (ior + 1))² × specular_color` (at most 1) and the
    /// specular strength. Non-finite values fall back to the defaults and everything is
    /// clamped to its range, so the shader never sees NaN.
    #[must_use]
    pub fn packed(&self) -> [[f32; 4]; 3] {
        let unit = |v: f32, fallback: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        let color = |c: Vec3, fallback: Vec3, hi: f32| {
            if c.is_finite() {
                c.clamp(Vec3::ZERO, Vec3::splat(hi))
            } else {
                fallback
            }
        };
        let ior = if self.ior.is_finite() {
            self.ior.clamp(1.0, 5.0)
        } else {
            1.5
        };
        let r = (ior - 1.0) / (ior + 1.0);
        let f0 = (color(self.specular_color, Vec3::ONE, 10.0) * (r * r)).min(Vec3::ONE);
        let sheen = color(self.sheen_color, Vec3::ZERO, 1.0);
        [
            [
                unit(self.clearcoat, 0.0),
                unit(self.clearcoat_roughness, 0.0),
                unit(self.sheen_roughness, 0.0),
                0.0,
            ],
            [sheen.x, sheen.y, sheen.z, 0.0],
            [f0.x, f0.y, f0.z, unit(self.specular, 1.0)],
        ]
    }
}

impl MaterialParams {
    /// Convenience constructor for an untextured material.
    #[must_use]
    pub fn color(base_color: Vec4, metallic: f32, roughness: f32) -> Self {
        Self {
            base_color,
            metallic,
            roughness,
            ..Self::default()
        }
    }

    pub(crate) fn texture_key(&self) -> [Option<TextureHandle>; 5] {
        [
            self.base_color_texture,
            self.metallic_roughness_texture,
            self.normal_texture,
            self.occlusion_texture,
            self.emissive_texture,
        ]
    }

    /// The sampler of each texture slot: its own, else the material's.
    #[must_use]
    pub fn slot_samplers(&self) -> [SamplerOptions; 5] {
        self.texture_samplers.map(|s| s.unwrap_or(self.sampler))
    }

    /// Key of the material bind group: the texture set, the samplers and the bit patterns of
    /// the UV transform rows (identical transforms share a bind group).
    pub(crate) fn material_key(&self) -> MaterialKey {
        MaterialKey {
            textures: self.texture_key(),
            samplers: self
                .slot_samplers()
                .iter()
                .enumerate()
                .fold(0, |acc, (i, o)| {
                    acc | o.bits() << (i as u32 * SamplerOptions::BITS)
                }),
            uv: self
                .slot_uv_rows()
                .map(|[a, b]| [a[0], a[1], a[2], b[0], b[1], b[2]].map(f32::to_bits)),
            atlas: self
                .atlas
                .map(|a| {
                    let a = a.sanitized();
                    [a.columns, a.rows, a.inset.to_bits()]
                })
                .unwrap_or_default(),
            shader_textures: None,
        }
    }

    /// The final affine UV transform of each texture slot: the slot's transform followed by
    /// the material-wide one.
    #[must_use]
    pub fn slot_uv_rows(&self) -> [[[f32; 3]; 2]; 5] {
        let m = self.uv_transform.rows();
        self.uv_transforms.map(|t| {
            let s = t.rows();
            let row = |r: [f32; 3]| {
                [
                    r[0] * s[0][0] + r[1] * s[1][0],
                    r[0] * s[0][1] + r[1] * s[1][1],
                    r[0] * s[0][2] + r[1] * s[1][2] + r[2],
                ]
            };
            [row(m[0]), row(m[1])]
        })
    }
}

/// Identifies one material bind group (textures and UV transforms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MaterialKey {
    pub textures: [Option<TextureHandle>; 5],
    /// The five slot samplers, [`SamplerOptions::bits`] each, slot `i` at bit `5 i`.
    pub samplers: u32,
    pub uv: [[u32; 6]; 5],
    /// [`TextureAtlas`] columns, rows and inset bits (zero: no atlas).
    pub atlas: [u32; 3],
    /// A custom shader's own textures: the group then has the textured layout.
    pub shader_textures: Option<ShaderTextureKey>,
}

/// The shader-texture part of a [`MaterialKey`] (custom shaders with `// @texture`s on a
/// device with the slots).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ShaderTextureKey {
    /// In declaration order; slots past the shader's declarations are `None`.
    pub textures: [Option<TextureHandle>; crate::custom_shader::MAX_SHADER_TEXTURES],
    /// Bit `i`: slot `i` is a normal map (unassigned, it binds the flat normal).
    pub normal: u8,
    /// [`SamplerOptions::bits`] of the material-wide sampler, which they use.
    pub sampler: u32,
}

impl MaterialKey {
    /// Whether the group binds `texture` (in a material slot or as a shader texture).
    pub(crate) fn uses_texture(&self, texture: TextureHandle) -> bool {
        self.textures.contains(&Some(texture))
            || self
                .shader_textures
                .is_some_and(|extra| extra.textures.contains(&Some(texture)))
    }

    /// The sampler of each texture slot.
    pub(crate) fn slot_samplers(&self) -> [SamplerOptions; 5] {
        std::array::from_fn(|i| {
            SamplerOptions::from_bits(self.samplers >> (i as u32 * SamplerOptions::BITS))
        })
    }
}

/// A perspective or orthographic camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraDesc {
    /// World-to-view matrix (right-handed, camera looks down -Z).
    pub view: Mat4,
    /// Camera position in world space (used for specular lighting).
    pub position: Vec3,
    /// Vertical field of view in radians (perspective cameras).
    pub fov_y_radians: f32,
    /// Near clip distance (> 0). Orthographic cameras may use a negative
    /// near plane to also draw what lies behind the eye (an editor top view
    /// keeps its eye at the orbit position, so lighting distances stay
    /// right, yet must not clip tall objects).
    pub near: f32,
    /// Far clip distance (> near).
    pub far: f32,
    /// `Some(half height)` makes the camera orthographic: the view shows
    /// `2 × half height` world units vertically (the width follows the aspect ratio).
    pub ortho_half_height: Option<f32>,
    /// Per-camera exposure offset in stops (EV), added to the settings' compensation.
    pub exposure_compensation: f32,
    /// Per-camera color grading that replaces [`RenderSettings::grading`] for this view.
    pub grading: Option<ColorGradingSettings>,
    /// Per-camera depth of field that replaces [`RenderSettings::depth_of_field`].
    pub depth_of_field: Option<DepthOfFieldSettings>,
}

impl CameraDesc {
    /// Orthographic camera at `eye` looking at `target`, showing `2 × half_height` world
    /// units vertically.
    #[must_use]
    pub fn orthographic(eye: Vec3, target: Vec3, half_height: f32, near: f32, far: f32) -> Self {
        Self {
            ortho_half_height: Some(half_height),
            ..Self::look_at(eye, target, std::f32::consts::FRAC_PI_3, near, far)
        }
    }

    /// Sanitized orthographic half height (`None` for perspective cameras).
    #[must_use]
    pub fn ortho_half_extent(&self) -> Option<f32> {
        self.ortho_half_height.map(|h| {
            if h.is_finite() && h > 1e-4 {
                h.min(1e6)
            } else {
                1.0
            }
        })
    }

    /// Perspective camera at `eye` looking at `target` with +Y up.
    #[must_use]
    pub fn look_at(eye: Vec3, target: Vec3, fov_y_radians: f32, near: f32, far: f32) -> Self {
        let up = if (target - eye)
            .normalize_or_zero()
            .cross(Vec3::Y)
            .length_squared()
            < 1e-6
        {
            Vec3::Z
        } else {
            Vec3::Y
        };
        Self {
            view: glam::camera::rh::view::look_at_mat4(eye, target, up),
            position: eye,
            fov_y_radians,
            near,
            far,
            ortho_half_height: None,
            exposure_compensation: 0.0,
            grading: None,
            depth_of_field: None,
        }
    }

    /// Near/far/fov sanitized so projection math never produces NaN or infinities.
    #[must_use]
    pub(crate) fn sanitized(&self) -> (f32, f32, f32) {
        let ortho = self.ortho_half_height.is_some();
        let near = if self.near.is_finite() && (self.near > 1e-4 || (ortho && self.near > -1e7)) {
            self.near
        } else {
            1e-4
        };
        let span = near.abs().max(1e-4);
        let far = if self.far.is_finite() && self.far > near + span * 1e-3 {
            self.far
        } else {
            near + span * 999.0
        };
        let fov = if self.fov_y_radians.is_finite() {
            self.fov_y_radians.clamp(0.01, 3.1)
        } else {
            std::f32::consts::FRAC_PI_3
        };
        (near, far, fov)
    }

    /// Reversed-Z projection matrix (near plane maps to depth 1, far plane to 0).
    #[must_use]
    pub fn projection(&self, aspect: f32) -> Mat4 {
        let (near, far, fov) = self.sanitized();
        let aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            1.0
        };
        match self.ortho_half_extent() {
            Some(h) => {
                let w = h * aspect;
                glam::camera::rh::proj::directx::orthographic(-w, w, -h, h, far, near)
            }
            None => glam::camera::rh::proj::directx::perspective(fov, aspect, far, near),
        }
    }
}

impl Default for CameraDesc {
    fn default() -> Self {
        Self::look_at(
            Vec3::new(0.0, 2.0, 5.0),
            Vec3::ZERO,
            std::f32::consts::FRAC_PI_3,
            0.1,
            500.0,
        )
    }
}

/// A directional light ("sun"). The primary one ([`FrameDesc::sun`]) can cast cascaded
/// shadows; additional ones ([`FrameDesc::directional_lights`]) are unshadowed.
///
/// `intensity` is an illuminance: a white Lambertian surface facing the light reflects
/// `intensity / π` (with exposure 1.0, values around 2-5 look like daylight).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLightDesc {
    /// Direction the light travels (from the light towards the scene). Need not be normalized.
    pub direction: Vec3,
    /// Linear RGB color.
    pub color: Vec3,
    /// Illuminance multiplier.
    pub intensity: f32,
    /// Renders cascaded shadow maps for this light (primary sun only, if enabled in the
    /// settings).
    pub cast_shadows: bool,
    /// A cookie tiled over the world (cloud shadows); primary sun only.
    pub cookie: Option<SunCookie>,
}

impl Default for DirectionalLightDesc {
    fn default() -> Self {
        Self {
            direction: Vec3::new(-0.4, -1.0, -0.3),
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
            cookie: None,
        }
    }
}

/// A light texture (IES profile or cookie): its index in the list last given to
/// [`crate::Renderer::set_light_textures`]. An index past that list is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LightTextureId(pub u32);

/// A cookie the primary sun projects along its direction, repeated every `size` metres
/// (Unity's directional cookie): cloud shadows, a canopy of leaves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunCookie {
    /// The cookie texture.
    pub texture: LightTextureId,
    /// World size of one repeat of the image, in metres.
    pub size: f32,
    /// A point of the light; moving it scrolls the cookie (drifting clouds).
    pub origin: Vec3,
    /// The light's rotation: its local X and Y axes are the image's right and up.
    pub rotation: Quat,
}

/// Point light with inverse-square falloff and a smooth window reaching zero at `range`.
///
/// `intensity` is a luminous intensity: the illuminance at distance `d` (well inside the
/// range) is `intensity / d²`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointLightDesc {
    /// World-space position.
    pub position: Vec3,
    /// Linear RGB color.
    pub color: Vec3,
    /// Luminous intensity multiplier (inverse-square falloff).
    pub intensity: f32,
    /// Distance at which the light's contribution reaches zero.
    pub range: f32,
    /// Requests a shadow map (six atlas tiles) within the frame's local shadow budget.
    pub cast_shadows: bool,
    /// The light's rotation, which orients its IES profile: the profile's nadir (0°
    /// vertical) points along local −Y and its 0° horizontal angle along local +X.
    pub rotation: Quat,
    /// An IES profile shaping the light (see [`crate::ies`]); `intensity` is its peak.
    pub profile: Option<LightTextureId>,
}

impl Default for PointLightDesc {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            color: Vec3::ONE,
            intensity: 10.0,
            range: 10.0,
            cast_shadows: false,
            rotation: Quat::IDENTITY,
            profile: None,
        }
    }
}

/// Spot light: a point light restricted to a cone, with a smooth falloff between the inner
/// and outer cone angles. `intensity` is the luminous intensity along the axis, so
/// narrowing the cone does not concentrate the light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpotLightDesc {
    /// World-space position (apex of the cone).
    pub position: Vec3,
    /// Direction the light shines (cone axis). Need not be normalized.
    pub direction: Vec3,
    /// Linear RGB color.
    pub color: Vec3,
    /// Luminous intensity multiplier (inverse-square falloff).
    pub intensity: f32,
    /// Distance at which the light's contribution reaches zero.
    pub range: f32,
    /// Angle between the axis and the edge of the fully lit core, in radians.
    pub inner_angle: f32,
    /// Angle between the axis and the cone's edge (the light reaches zero), in radians,
    /// clamped to `0.001..=89°`.
    pub outer_angle: f32,
    /// Requests a shadow map (one atlas tile) within the frame's local shadow budget.
    pub cast_shadows: bool,
    /// The light's rotation, which turns its cookie and IES profile around the axis:
    /// local +X is the cookie's right and the profile's 0° horizontal angle (the profile's
    /// nadir is `direction`).
    pub rotation: Quat,
    /// An IES profile shaping the light inside its cone; `intensity` is its peak.
    pub profile: Option<LightTextureId>,
    /// An image projected through the cone (a gobo): it fills the cone's square around
    /// the outer angle.
    pub cookie: Option<LightTextureId>,
}

impl Default for SpotLightDesc {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            direction: Vec3::NEG_Y,
            color: Vec3::ONE,
            intensity: 20.0,
            range: 15.0,
            inner_angle: 20f32.to_radians(),
            outer_angle: 30f32.to_radians(),
            cast_shadows: true,
            rotation: Quat::IDENTITY,
            profile: None,
            cookie: None,
        }
    }
}

impl SpotLightDesc {
    /// Largest supported outer cone angle (radians).
    pub const MAX_ANGLE: f32 = 89.0 * std::f32::consts::PI / 180.0;

    /// Sanitized `(inner, outer)` cone angles in radians with `0 <= inner <= outer`.
    #[must_use]
    pub fn cone_angles(&self) -> (f32, f32) {
        let outer = if self.outer_angle.is_finite() {
            self.outer_angle.clamp(0.001, Self::MAX_ANGLE)
        } else {
            30f32.to_radians()
        };
        let inner = if self.inner_angle.is_finite() {
            self.inner_angle.clamp(0.0, outer)
        } else {
            outer * 0.75
        };
        (inner, outer)
    }
}

/// What the renderer outputs: the lit image or one of the debug visualisations used by the
/// editor viewport and screenshot automation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DebugView {
    /// The final lit, post-processed image.
    #[default]
    Lit,
    /// Base color (albedo) only: no lighting, fog or post-processing.
    Unlit,
    /// Full lighting on a neutral grey material (textures and colors ignored).
    LightingOnly,
    /// Only the indirect diffuse light (baked irradiance volumes, or the sky where none
    /// covers the surface) on the neutral grey material: where global illumination lands.
    IndirectLighting,
    /// Only the reflected surroundings (reflection probes, screen-space reflections, sky)
    /// as each material picks them up.
    Reflections,
    /// World-space shading normals mapped to colors (`n × 0.5 + 0.5`).
    Normals,
    /// Perceptual roughness as greyscale.
    Roughness,
    /// Metalness as greyscale.
    Metallic,
    /// Combined ambient occlusion (SSAO and occlusion textures) as greyscale.
    AmbientOcclusion,
    /// The lit image with every triangle edge drawn on top.
    Wireframe,
    /// How many surfaces were drawn into each pixel (heat map: blue 1, green 4, red 8+).
    Overdraw,
    /// How many point and spot lights reach each pixel (heat map: blue 1, green 4, red 8+).
    LightComplexity,
    /// A checker of lightmap texels on lightmapped surfaces (dark red: no lightmap), to
    /// judge texel density.
    LightmapDensity,
    /// The exposed image in bands of stops from middle grey (a camera's false colour:
    /// cold under-exposed, green middle grey, warm highlights, red clipping), to judge
    /// exposure and the brightness of lights.
    FalseColor,
}

impl DebugView {
    /// Every view. New views are appended, so an index into this list (the editor stores
    /// one per project) keeps naming the same view.
    pub const ALL: [Self; 14] = [
        Self::Lit,
        Self::Unlit,
        Self::LightingOnly,
        Self::Normals,
        Self::Roughness,
        Self::Metallic,
        Self::AmbientOcclusion,
        Self::Wireframe,
        Self::Overdraw,
        Self::LightComplexity,
        Self::IndirectLighting,
        Self::Reflections,
        Self::LightmapDensity,
        Self::FalseColor,
    ];

    /// Snake-case name used by RPC and the editor (`"lit"`, `"normals"`, ...).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Lit => "lit",
            Self::Unlit => "unlit",
            Self::LightingOnly => "lighting_only",
            Self::IndirectLighting => "indirect_lighting",
            Self::Reflections => "reflections",
            Self::Normals => "normals",
            Self::Roughness => "roughness",
            Self::Metallic => "metallic",
            Self::AmbientOcclusion => "ambient_occlusion",
            Self::Wireframe => "wireframe",
            Self::Overdraw => "overdraw",
            Self::LightComplexity => "light_complexity",
            Self::LightmapDensity => "lightmap_density",
            Self::FalseColor => "false_color",
        }
    }

    /// Parses a name produced by [`Self::name`].
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.name() == name)
    }

    /// Shader-side identifier (the `VIEW_*` constants of `mesh.wgsl` and `tonemap.wgsl`).
    /// Fixed per view, independent of the menu order of [`Self::ALL`].
    pub(crate) fn shader_id(self) -> u32 {
        match self {
            Self::Lit => 0,
            Self::Unlit => 1,
            Self::LightingOnly => 2,
            Self::Normals => 3,
            Self::Roughness => 4,
            Self::Metallic => 5,
            Self::AmbientOcclusion => 6,
            Self::Wireframe => 7,
            Self::Overdraw => 8,
            Self::LightComplexity => 9,
            Self::IndirectLighting => 10,
            Self::Reflections => 11,
            Self::LightmapDensity => 12,
            Self::FalseColor => 13,
        }
    }

    /// Views that show raw data: no lighting, fog or post-processing (values are written
    /// so they display unchanged).
    #[must_use]
    pub fn is_data_view(self) -> bool {
        matches!(
            self,
            Self::Unlit
                | Self::Normals
                | Self::Roughness
                | Self::Metallic
                | Self::AmbientOcclusion
                | Self::Overdraw
                | Self::LightComplexity
                | Self::LightmapDensity
        )
    }
}

/// One matrix of a joint palette ([`FrameDesc::joint_matrices`]): an affine transform
/// stored as the top three rows of its 4×4 matrix, the layout the skinning shader reads.
///
/// The bottom row of a palette matrix is always `(0, 0, 0, 1)` (skinning moves points, it
/// does not project them), so it is not stored: 48 bytes a joint instead of 64. A crowd's
/// palette is written by the host, read for culling and uploaded every frame (120,000
/// joints for 5000 skinned characters), and each of those is bound by memory traffic,
/// the upload by the bus to the GPU.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct JointMatrix {
    /// Rows 0–2 of the matrix: `rows[r][c]` is the entry in row `r`, column `c`, so
    /// `rows[r][3]` is the translation's component `r`.
    pub rows: [[f32; 4]; 3],
}

impl JointMatrix {
    /// The identity (the bind pose of a joint).
    pub const IDENTITY: Self = Self {
        rows: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ],
    };

    /// The top three rows of `m` (its bottom row is dropped).
    #[must_use]
    pub fn from_mat4(m: &Mat4) -> Self {
        Self {
            rows: [
                m.row(0).to_array(),
                m.row(1).to_array(),
                m.row(2).to_array(),
            ],
        }
    }

    /// The affine transform `a`.
    #[must_use]
    pub fn from_affine(a: &Affine3A) -> Self {
        let (m, t) = (a.matrix3, a.translation);
        Self {
            rows: [
                [m.x_axis.x, m.y_axis.x, m.z_axis.x, t.x],
                [m.x_axis.y, m.y_axis.y, m.z_axis.y, t.y],
                [m.x_axis.z, m.y_axis.z, m.z_axis.z, t.z],
            ],
        }
    }

    /// The full matrix, bottom row `(0, 0, 0, 1)`.
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 {
        let [r0, r1, r2] = self.rows.map(Vec4::from_array);
        Mat4::from_cols(r0, r1, r2, Vec4::W).transpose()
    }

    /// The linear part (rotation, scale and shear) without the translation.
    #[must_use]
    pub fn matrix3(&self) -> Mat3 {
        let [r0, r1, r2] = self.rows.map(|r| Vec3::new(r[0], r[1], r[2]));
        Mat3::from_cols(r0, r1, r2).transpose()
    }

    /// Whether every entry is finite.
    #[must_use]
    pub fn is_finite(&self) -> bool {
        self.rows.iter().flatten().all(|v| v.is_finite())
    }
}

impl Default for JointMatrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl From<Mat4> for JointMatrix {
    fn from(m: Mat4) -> Self {
        Self::from_mat4(&m)
    }
}

/// Deformation inputs of a skinned and/or morphed draw: ranges of
/// [`FrameDesc::joint_matrices`] and [`FrameDesc::morph_weights`].
///
/// The joint matrices of a skinned mesh are its palette *relative to the mesh*:
/// `inverse(mesh_world) · joint_world · inverse_bind`, so the bind pose is the identity and the
/// draw's `transform` still places the mesh in the world. Ranges outside the slices, or
/// non-finite matrices, make the draw render undeformed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Deform {
    /// First joint matrix of this draw.
    pub joint_offset: u32,
    /// Number of joint matrices (0 for meshes that are only morphed).
    pub joint_count: u32,
    /// First morph-target weight of this draw.
    pub weight_offset: u32,
    /// Number of morph-target weights (missing ones count as zero).
    pub weight_count: u32,
}

/// One mesh instance to draw this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawItem {
    /// Mesh to draw.
    pub mesh: MeshHandle,
    /// Material parameters for this draw.
    pub material: MaterialParams,
    /// Object-to-world transform.
    pub transform: Mat4,
    /// Whether this draw is rendered into the sun's shadow map.
    pub cast_shadows: bool,
    /// Shadow casting skips the faces turned away from the light (Godot's default "On"
    /// shadow mode), unless the material is double sided: an open-topped mesh then casts
    /// no shadow through its open side. `false` (the default for hand-built frames) casts
    /// from both faces, so a single-sided plane still shadows from either side. Closed
    /// meshes cast the same silhouette either way; alpha-masked casters and draws whose
    /// joints mix mirrored and unmirrored transforms always cast from both faces.
    pub single_sided_shadows: bool,
    /// Decal layers this surface is on (bit `i` = layer `i + 1`, [`DECAL_LAYER_COUNT`]
    /// layers): a decal paints it only when the decal's [`DecalDesc::cull_mask`] shares a
    /// layer with it. [`DEFAULT_DECAL_LAYERS`] is layer 1; 0 receives no decals.
    pub decal_layers: u8,
    /// Skinning / morph-target inputs (`None` renders the mesh in its bind pose).
    pub deform: Option<Deform>,
    /// Level-of-detail cross-fade (dithered): `0` draws the whole surface; `t` in `(0, 1)`
    /// draws only the pixels whose screen-space dither value is below `t`, and `-t` the
    /// others, so a level fading in at `t` and one fading out at `-t` cover every pixel
    /// exactly once. Fading draws render as alpha-tested (depth prepass and shadows
    /// included). Non-finite values and values beyond ±1 draw the whole surface. Captures
    /// (reflection probes, irradiance bakes and surface captures) draw every surface
    /// whole: they pick their own level (see [`Self::lod`]).
    pub fade: f32,
    /// Which views draw it: [`DrawLod::ALL`] for ordinary draws; the levels of an object
    /// with levels of detail tell captures at which distances they are drawn.
    pub lod: DrawLod,
    /// The mesh's baked lightmap ([`crate::Renderer::set_lightmaps`]): its diffuse ambient
    /// light then comes from the lightmap instead of volumes, probes and sky. `mesh` must be
    /// the [`crate::LightmapDraw::mesh`] the lightmap was uploaded with. Ignored for
    /// deformed draws.
    pub lightmap: Option<DrawLightmap>,
}

/// Where a draw's lightmap is ([`crate::LightmapDraw::lightmap`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DrawLightmap {
    /// Index of the mesh's first vertex in the uploaded lightmap UVs.
    pub first_uv: u32,
    /// Index of the first texel of its page.
    pub first_texel: u32,
    /// Width and height of its page.
    pub page_size: u32,
}

/// Which views draw a [`DrawItem`] (see [`DrawItem::lod`]).
///
/// The host chooses an object's level of detail for the camera it renders, but reflection
/// probe faces and irradiance captures see the scene from elsewhere: a probe far from the
/// camera would capture coarse levels, one next to an object fine ones, and objects culled
/// for the camera would be missing. So the host emits every level of such an object, marks
/// the one its camera chose as [`Self::main`] and gives each the range of distances from a
/// capture point at which it is drawn (its screen-size thresholds as seen by a 90° cube
/// face). The view the frame is rendered for draws only `main` draws, and only those cast
/// shadows (in captures too, whose shadow maps are shared by all their faces); captures
/// draw the draws whose range holds their capture point, `main` or not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawLod {
    /// Drawn by the frame's own view and casts shadows. `false`: only captures draw it.
    pub main: bool,
    /// World-space point captures measure their distance to (the centre of the object's
    /// bounding sphere).
    pub center: Vec3,
    /// Captures closer than this to [`Self::center`] do not draw it (metres).
    pub near: f32,
    /// Captures this far or farther from [`Self::center`] do not draw it (metres;
    /// infinite: no limit).
    pub far: f32,
}

impl DrawLod {
    /// Drawn by every view (ordinary draws).
    pub const ALL: Self = Self {
        main: true,
        center: Vec3::ZERO,
        near: 0.0,
        far: f32::INFINITY,
    };

    /// Whether a capture at `eye` draws it. Non-finite positions or bounds draw it, so bad
    /// input never loses geometry.
    #[must_use]
    pub fn captured_from(&self, eye: Vec3) -> bool {
        if self.near <= 0.0 && self.far == f32::INFINITY {
            return true;
        }
        let d = self.center.distance(eye);
        if !d.is_finite() || self.near.is_nan() || self.far.is_nan() {
            return true;
        }
        d >= self.near && d < self.far
    }

    /// Whether a capture at some point of the box `lo..=hi` may draw it (see
    /// [`Self::captured_from`]; conservative: the distances to the box's nearest and
    /// farthest points). A box of one point is [`Self::captured_from`] that point.
    #[must_use]
    pub fn captured_within(&self, lo: Vec3, hi: Vec3) -> bool {
        if self.near <= 0.0 && self.far == f32::INFINITY {
            return true;
        }
        if lo == hi {
            return self.captured_from(lo);
        }
        let nearest = self.center.clamp(lo, hi).distance(self.center);
        let corner = Vec3::select((self.center - lo).cmpgt(hi - self.center), lo, hi);
        let farthest = corner.distance(self.center);
        if !nearest.is_finite() || !farthest.is_finite() || self.near.is_nan() || self.far.is_nan()
        {
            return true;
        }
        self.near <= farthest && nearest < self.far
    }
}

impl Default for DrawLod {
    fn default() -> Self {
        Self::ALL
    }
}

/// The [`DrawItem::fade`] a draw is rendered with: `0` (no dithering) unless `fade` is
/// finite and strictly between -1 and 1, and at least 1/256 away from 0 (so a fade that
/// just started still dithers).
#[must_use]
pub fn sanitized_fade(fade: f32) -> f32 {
    if !fade.is_finite() || fade == 0.0 || fade.abs() >= 1.0 {
        return 0.0;
    }
    fade.signum() * fade.abs().max(1.0 / 256.0)
}

/// One instance of an [`InstanceBatch`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshInstance {
    /// Object-to-world transform (non-finite ones are skipped). Instances are expected to
    /// keep the winding (positive determinant): the batch is drawn with one culling mode.
    pub transform: Mat4,
    /// Multiplies the batch material's base colour, alpha included (clamped to 0–1;
    /// non-finite components count as 1).
    pub color: Vec4,
}

/// Many instances of one mesh with one material (mesh particles): drawn with one instanced
/// call per pass, culled and shadow-cast as one object (the bounds of all its instances),
/// their per-instance data written straight into the draw buffer. Instances are not sorted
/// among themselves (alpha-blended ones overlap in submission order), cast no outlines and
/// receive the material's custom shader like any draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstanceBatch {
    /// The mesh.
    pub mesh: MeshHandle,
    /// The material every instance shares (tinted per instance).
    pub material: MaterialParams,
    /// Whether the instances cast shadows.
    pub cast_shadows: bool,
    /// Decal layers of the instances (see [`DrawItem::decal_layers`]).
    pub decal_layers: u8,
    /// First instance in [`FrameDesc::mesh_instances`].
    pub first: u32,
    /// Number of instances (ranges are clipped to the slice).
    pub count: u32,
}

/// Number of decal layers ([`DrawItem::decal_layers`], [`DecalDesc::cull_mask`]): the
/// prepass stores a surface's layers next to its normal, in one 8-bit field.
pub const DECAL_LAYER_COUNT: u32 = 8;

/// The decal layers of a draw that does not choose them: layer 1.
pub const DEFAULT_DECAL_LAYERS: u8 = 1;

/// Which of a frame's [draws](FrameDesc::draws) are the same as in an earlier frame, so
/// the renderer reuses what it derived from them (world bounds, packed draw data, sort
/// keys, shadow-cache hashes and the uploaded draw buffer) instead of preparing every draw
/// again. A level of 20,000 static props then costs nothing to prepare for a still
/// camera (the culled lists stand), and a frame that changes a few of them under a still
/// camera culls only those, not 20,000 matrix inverses, material comparisons, culling
/// tests and a 7 MB upload.
///
/// A host that keeps its draw list between frames numbers each list it hands over
/// (`revision`) and says how it differs from one handed over before (`base`). The renderer
/// reuses its work only when the frame it prepared last was exactly `base` (or this very
/// revision again, e.g. the same extraction prepared for a second target); any other frame
/// prepared in between (a probe capture, a frame without changes) makes it prepare every
/// draw, which is always correct. Draws that are deformed or use a custom shader are
/// prepared again every frame whatever the hint says.
///
/// Draws added to the list go to its end (from `kept` on) or into the place of draws that
/// were removed; removed draws become draws of [`MeshHandle::NONE`] (reported as changed)
/// rather than shifting the draws after them, so one spawned or despawned object changes
/// only its own draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawChanges<'a> {
    /// Names this frame's draw list; unique per renderer for each list that differs.
    pub revision: u64,
    /// The list this one was derived from (`None`: nothing is known to be the same).
    pub base: Option<u64>,
    /// Draws below this index are the base list's draw at the same index, except those in
    /// `changed`; the base list had at least this many. Draws from here on are new.
    pub kept: u32,
    /// Ascending indices below `kept` whose draw differs from the base list's.
    pub changed: &'a [u32],
}

/// A world-space debug line segment, drawn after tonemapping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebugLine {
    /// Start point.
    pub a: Vec3,
    /// End point.
    pub b: Vec3,
    /// Linear RGBA color (alpha blended).
    pub color: Vec4,
    /// When true the line is hidden behind scene geometry; otherwise it is always visible.
    pub depth_test: bool,
}

/// A translucent debug triangle (an editor overlay such as a navmesh fill), drawn after the
/// image like [`DebugLine`]s and always hidden behind scene geometry; it writes no depth, so
/// the lines and other triangles over it stay visible.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebugTriangle {
    /// Corners (either winding; both faces draw).
    pub points: [Vec3; 3],
    /// Linear RGBA color (alpha blended).
    pub color: Vec4,
}

/// Everything needed to render one view of the scene.
#[derive(Clone, Copy, Debug)]
pub struct FrameDesc<'a> {
    /// The camera.
    pub camera: CameraDesc,
    /// The primary directional light (the only one that can cast cascaded shadows).
    pub sun: Option<DirectionalLightDesc>,
    /// Additional unshadowed directional lights (the first
    /// [`crate::MAX_DIRECTIONAL_LIGHTS`] are used).
    pub directional_lights: &'a [DirectionalLightDesc],
    /// Point lights (the most relevant [`crate::MAX_POINT_LIGHTS`] are used).
    pub point_lights: &'a [PointLightDesc],
    /// Spot lights (the most relevant [`crate::MAX_SPOT_LIGHTS`] are used).
    pub spot_lights: &'a [SpotLightDesc],
    /// Mesh draws.
    pub draws: &'a [DrawItem],
    /// Which draws equal an earlier frame's (`None`: prepare every draw).
    pub draw_changes: Option<DrawChanges<'a>>,
    /// Debug lines.
    pub debug_lines: &'a [DebugLine],
    /// Depth-tested debug triangles, drawn under the debug lines.
    pub debug_triangles: &'a [DebugTriangle],
    /// Render settings.
    pub settings: &'a RenderSettings,
    /// Joint palettes of skinned draws (see [`Deform`]).
    pub joint_matrices: &'a [JointMatrix],
    /// Morph-target weights of morphed draws (see [`Deform`]).
    pub morph_weights: &'a [f32],
    /// Lit image or debug visualisation.
    pub debug_view: DebugView,
    /// Seconds since the previous frame of this view, used by eye adaptation. Zero (or
    /// anything not finite and positive) adapts instantly, as screenshots need.
    pub delta_time: f32,
    /// Particle systems drawn as camera-facing billboards (see [`crate::particles`]).
    pub particle_batches: &'a [crate::particles::ParticleBatch],
    /// The particles the batches refer to.
    pub particles: &'a [crate::particles::ParticleInstance],
    /// Particle emitters simulated on the GPU (see [`crate::gpu_particles`]).
    pub gpu_particles: &'a [crate::gpu_particles::GpuParticleEmitter],
    /// The particles born this frame in the GPU emitters' pools.
    pub gpu_particle_spawns: &'a [crate::gpu_particles::GpuParticleSpawn],
    /// Particle trails and ribbons drawn as camera-facing strips (see [`crate::trails`]).
    pub trail_batches: &'a [crate::trails::TrailBatch],
    /// The strips the trail batches refer to.
    pub trail_strips: &'a [crate::trails::TrailStrip],
    /// The points the strips refer to.
    pub trail_points: &'a [crate::trails::TrailPoint],
    /// Instanced mesh draws (mesh particles); at most [`crate::MAX_FRAME_MESH_INSTANCES`]
    /// instances per frame are drawn.
    pub instance_batches: &'a [InstanceBatch],
    /// The instances the batches refer to.
    pub mesh_instances: &'a [MeshInstance],
    /// Reflection probe volumes (the most relevant
    /// [`crate::RenderSettings::max_reflection_probes`] are shaded; outside every volume
    /// the sky lights the scene).
    pub reflection_probes: &'a [ReflectionProbeDesc],
    /// Seconds since the game (or preview) started, read by custom material shaders
    /// (`VertexInput::time`): wind, pulses, scrolling. Non-finite values read as 0.
    pub time: f32,
    /// Projected box decals (at most [`crate::MAX_DECALS`] are drawn).
    pub decals: &'a [DecalDesc],
    /// Baked irradiance volumes (the most relevant [`crate::lighting::MAX_FRAME_VOLUMES`]
    /// are shaded; outside every volume the sky and reflection probes light the scene).
    pub irradiance_volumes: &'a [crate::lighting::IrradianceVolumeDesc],
    /// Rectangle and disc area lights (the most relevant
    /// [`crate::lighting::MAX_AREA_LIGHTS`] are shaded).
    pub area_lights: &'a [crate::lighting::AreaLightDesc],
}

/// A projected box decal: the unit box `[-0.5, 0.5]³` placed by `transform` (its scale is
/// the decal's size) projects along its local -Z onto every opaque surface inside it.
/// Texture `u` runs along local +X and `v` down local +Y.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecalDesc {
    /// Box to world. Degenerate or non-finite transforms are skipped; a mirrored one is
    /// drawn unmirrored along X.
    pub transform: Mat4,
    /// Linear colour (multiplied with the texture) and opacity.
    pub color: Vec4,
    /// Colour and alpha (sRGB) texture; `None`: a solid `color`.
    pub texture: Option<TextureHandle>,
    /// Tangent-space normal map (linear, OpenGL convention); `None`: the decal keeps the
    /// surface's normals.
    pub normal_texture: Option<TextureHandle>,
    /// Strength of the normal map (0–8).
    pub normal_strength: f32,
    /// Cosine of the angle between the surface and the projection below which the decal
    /// fades out (over the next 0.25): 0.1 fades on surfaces steeper than about 84°.
    pub angle_fade: f32,
    /// Fraction of the box depth over which the decal fades out at both ends (0–1).
    pub depth_fade: f32,
    /// Whether the decal changes the surface colour (`false`: normals only, e.g. dents).
    pub affect_color: bool,
    /// Whether the decal replaces the surface's roughness and metalness with
    /// [`Self::roughness`] and [`Self::metallic`] (weighted by its coverage).
    pub affect_surface: bool,
    /// Roughness painted when [`Self::affect_surface`] is on (0–1).
    pub roughness: f32,
    /// Metalness painted when [`Self::affect_surface`] is on (0–1).
    pub metallic: f32,
    /// Roughness (G) and metalness (B) map (linear, the glTF layout) multiplying
    /// [`Self::roughness`] and [`Self::metallic`]; `None`: the constants alone.
    pub surface_texture: Option<TextureHandle>,
    /// Linear emission (strength included, 0–1000 per channel), multiplied with the
    /// emission texture (else the colour texture) and the coverage and added to the
    /// surface's own emission.
    pub emission: Vec3,
    /// Emission colour map (sRGB); `None`: emission takes the colour texture's colour.
    pub emission_texture: Option<TextureHandle>,
    /// Draw order: higher values are layered on top; equal values keep submission order.
    pub sort: i32,
    /// Decal layers the decal paints (bit `i` = layer `i + 1`): only surfaces whose
    /// [`DrawItem::decal_layers`] share one of them receive it. All bits by default.
    pub cull_mask: u8,
}

impl Default for DecalDesc {
    fn default() -> Self {
        Self {
            transform: Mat4::IDENTITY,
            color: Vec4::ONE,
            texture: None,
            normal_texture: None,
            normal_strength: 1.0,
            angle_fade: 0.1,
            depth_fade: 0.1,
            affect_color: true,
            affect_surface: false,
            roughness: 0.5,
            metallic: 0.0,
            surface_texture: None,
            emission: Vec3::ZERO,
            emission_texture: None,
            sort: 0,
            cull_mask: u8::MAX,
        }
    }
}

impl<'a> FrameDesc<'a> {
    /// A frame with only a camera and settings (no lights, draws or lines).
    #[must_use]
    pub fn new(camera: CameraDesc, settings: &'a RenderSettings) -> Self {
        Self {
            camera,
            sun: None,
            directional_lights: &[],
            point_lights: &[],
            spot_lights: &[],
            draws: &[],
            draw_changes: None,
            debug_lines: &[],
            debug_triangles: &[],
            settings,
            joint_matrices: &[],
            morph_weights: &[],
            debug_view: DebugView::Lit,
            delta_time: 0.0,
            particle_batches: &[],
            particles: &[],
            gpu_particles: &[],
            gpu_particle_spawns: &[],
            trail_batches: &[],
            trail_strips: &[],
            trail_points: &[],
            instance_batches: &[],
            mesh_instances: &[],
            reflection_probes: &[],
            time: 0.0,
            decals: &[],
            irradiance_volumes: &[],
            area_lights: &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_lod_ranges_hold_the_capture_points_between_near_and_far() {
        let lod = DrawLod {
            main: false,
            center: Vec3::new(1.0, 0.0, 0.0),
            near: 2.0,
            far: 5.0,
        };
        assert!(!lod.captured_from(Vec3::new(2.0, 0.0, 0.0)), "too close");
        assert!(lod.captured_from(Vec3::new(3.0, 0.0, 0.0)), "at near");
        assert!(lod.captured_from(Vec3::new(1.0, 4.0, 0.0)));
        assert!(!lod.captured_from(Vec3::new(6.0, 0.0, 0.0)), "at far");
        // Bad input draws it rather than losing geometry.
        assert!(lod.captured_from(Vec3::splat(f32::NAN)));
        assert!(
            DrawLod {
                near: f32::NAN,
                ..lod
            }
            .captured_from(Vec3::ZERO)
        );
        // Ordinary draws are captured from anywhere.
        assert!(DrawLod::ALL.captured_from(Vec3::splat(1e30)));
        assert!(DrawLod::default().captured_within(Vec3::ZERO, Vec3::ONE));
        // Never captured.
        let never = DrawLod {
            near: f32::INFINITY,
            far: f32::INFINITY,
            ..lod
        };
        assert!(!never.captured_from(lod.center));
    }

    #[test]
    fn draw_lod_boxes_test_their_nearest_and_farthest_points() {
        let lod = DrawLod {
            main: false,
            center: Vec3::ZERO,
            near: 2.0,
            far: 5.0,
        };
        // A point box is a point.
        let p = Vec3::new(3.0, 0.0, 0.0);
        assert_eq!(lod.captured_within(p, p), lod.captured_from(p));
        // Wholly inside the near distance, wholly beyond the far one, then straddling.
        assert!(!lod.captured_within(Vec3::splat(-1.0), Vec3::splat(1.0)));
        assert!(!lod.captured_within(Vec3::splat(6.0), Vec3::splat(8.0)));
        assert!(lod.captured_within(Vec3::splat(-1.0), Vec3::new(4.0, 1.0, 1.0)));
        assert!(lod.captured_within(Vec3::new(1.0, -1.0, -1.0), Vec3::new(9.0, 1.0, 1.0)));
        // Any point of a box that is captured makes the box captured.
        let (lo, hi) = (Vec3::new(-3.0, 0.5, -2.0), Vec3::new(1.5, 4.0, 2.5));
        for i in 0..1000 {
            let t = Vec3::new(
                (i % 10) as f32 / 9.0,
                (i / 10 % 10) as f32 / 9.0,
                (i / 100) as f32 / 9.0,
            );
            let eye = lo + (hi - lo) * t;
            if lod.captured_from(eye) {
                assert!(lod.captured_within(lo, hi), "{eye}");
            }
        }
    }

    #[test]
    fn joint_matrices_keep_the_affine_part() {
        let m = Mat4::from_scale_rotation_translation(
            Vec3::new(1.0, 2.0, -0.5),
            Quat::from_euler(glam::EulerRot::XYZ, 0.3, -1.1, 2.0),
            Vec3::new(4.0, -5.0, 6.0),
        );
        let j = JointMatrix::from_mat4(&m);
        assert_eq!(j.to_mat4(), m);
        assert_eq!(j.matrix3(), Mat3::from_mat4(m));
        assert_eq!(JointMatrix::from_affine(&Affine3A::from_mat4(m)), j);
        // Rows: the translation is the last column.
        assert_eq!([j.rows[0][3], j.rows[1][3], j.rows[2][3]], [4.0, -5.0, 6.0]);
        let p = Vec3::new(0.7, -0.2, 1.5);
        let rows = j.rows.map(Vec4::from_array);
        let moved = Vec3::new(
            rows[0].dot(p.extend(1.0)),
            rows[1].dot(p.extend(1.0)),
            rows[2].dot(p.extend(1.0)),
        );
        assert!(moved.abs_diff_eq(m.transform_point3(p), 1e-5));
        assert_eq!(JointMatrix::IDENTITY.to_mat4(), Mat4::IDENTITY);
        assert_eq!(JointMatrix::default(), JointMatrix::from(Mat4::IDENTITY));
        assert_eq!(size_of::<JointMatrix>(), 48);
        assert!(j.is_finite());
        let mut bad = j;
        bad.rows[2][1] = f32::NAN;
        assert!(!bad.is_finite());
    }

    #[test]
    fn material_default_is_white_dielectric() {
        let m = MaterialParams::default();
        assert_eq!(m.base_color, Vec4::ONE);
        assert_eq!(m.metallic, 0.0);
        assert_eq!(m.roughness, 0.5);
        assert_eq!(m.texture_key(), [None; 5]);
        assert!(!m.double_sided);
    }

    #[test]
    fn texture_atlases_are_sanitized_keyed_and_uploaded() {
        // Cell (2, 1), a quarter across and half down a repeat.
        assert_eq!(
            TextureAtlas::uv(2, 1, Vec2::new(3.25, 0.5)),
            Vec2::new(2.0 * 1024.0 + 3.25, 1024.0 + 0.5)
        );
        let bad = TextureAtlas {
            columns: 0,
            rows: 1_000_000,
            inset: f32::NAN,
        }
        .sanitized();
        assert_eq!(
            (bad.columns, bad.rows, bad.inset),
            (1, TextureAtlas::MAX_CELLS, 0.0)
        );
        let wide = TextureAtlas {
            columns: 4,
            rows: 4,
            inset: 3.0,
        };
        assert_eq!(wide.sanitized().inset, 0.49);
        // An atlas is part of the material key (and with it the bind group's uniforms).
        let plain = MaterialParams::default();
        let mut atlas = MaterialParams {
            atlas: Some(TextureAtlas {
                columns: 4,
                rows: 2,
                inset: 0.25,
            }),
            ..MaterialParams::default()
        };
        assert_ne!(plain.material_key(), atlas.material_key());
        let rows = crate::uniforms::UvTransformUniform::new(&atlas).rows;
        assert_eq!([rows[0][3], rows[1][3], rows[2][3]], [4.0, 2.0, 0.25]);
        let rows = crate::uniforms::UvTransformUniform::new(&plain).rows;
        assert_eq!([rows[0][3], rows[1][3], rows[2][3]], [0.0; 3]);
        // Out-of-range atlases upload their sanitized sizes.
        atlas.atlas = Some(bad);
        let rows = crate::uniforms::UvTransformUniform::new(&atlas).rows;
        assert_eq!([rows[0][3], rows[1][3]], [1.0, 64.0]);
    }

    #[test]
    fn uv_transforms_follow_khr_texture_transform() {
        let id = UvTransform::default();
        assert!(id.is_identity());
        assert_eq!(id.apply(Vec2::new(0.3, 0.7)), Vec2::new(0.3, 0.7));
        // Scale, then rotate 90° counter-clockwise, then offset (the extension's order).
        let t = UvTransform {
            offset: Vec2::new(0.5, 0.0),
            rotation: std::f32::consts::FRAC_PI_2,
            scale: Vec2::new(2.0, 1.0),
        };
        let uv = t.apply(Vec2::new(1.0, 0.0));
        assert!(uv.abs_diff_eq(Vec2::new(0.5, -2.0), 1e-6), "{uv}");
        // Garbage components fall back to the identity's.
        let bad = UvTransform {
            offset: Vec2::NAN,
            rotation: f32::INFINITY,
            scale: Vec2::new(f32::NAN, 1.0),
        };
        assert_eq!(bad.rows(), id.rows());
        // Equal transforms share a material key; different ones do not.
        let mut a = MaterialParams::default();
        let b = MaterialParams::default();
        assert_eq!(a.material_key(), b.material_key());
        a.uv_transforms[0] = t;
        assert_ne!(a.material_key(), b.material_key());
        // The material-wide transform applies after the slot's: 2 · (uv + (0.5, 0)).
        let mut m = MaterialParams::default();
        m.uv_transforms[0] = UvTransform {
            offset: Vec2::new(0.5, 0.0),
            ..UvTransform::IDENTITY
        };
        m.uv_transform = UvTransform {
            scale: Vec2::splat(2.0),
            ..UvTransform::IDENTITY
        };
        let rows = m.slot_uv_rows();
        assert_eq!(rows[0], [[2.0, 0.0, 1.0], [0.0, 2.0, 0.0]]);
        assert_eq!(rows[1], [[2.0, 0.0, 0.0], [0.0, 2.0, 0.0]]);
        assert_ne!(m.material_key(), b.material_key());
        // Sampler options are part of the key too, per slot.
        let mut s = MaterialParams::default();
        s.sampler.filter = TextureFilter::Nearest;
        assert_ne!(s.material_key(), b.material_key());
        assert_eq!(s.slot_samplers()[3].filter, TextureFilter::Nearest);
        let mut t = MaterialParams::default();
        t.texture_samplers[2] = Some(SamplerOptions {
            wrap_u: TextureWrap::Clamp,
            ..SamplerOptions::default()
        });
        assert_ne!(t.material_key(), b.material_key());
        assert_eq!(t.slot_samplers()[2].wrap_u, TextureWrap::Clamp);
        assert_eq!(t.slot_samplers()[1], SamplerOptions::default());
        // A slot sampler equal to the material's shares its bind group.
        let mut u = MaterialParams::default();
        u.texture_samplers[0] = Some(SamplerOptions::default());
        assert_eq!(u.material_key(), b.material_key());
        // The key packs every slot's sampler and unpacks it unchanged.
        let v = MaterialParams {
            texture_samplers: [
                Some(SamplerOptions {
                    filter: TextureFilter::Nearest,
                    wrap_u: TextureWrap::Mirror,
                    wrap_v: TextureWrap::Clamp,
                }),
                None,
                Some(SamplerOptions {
                    wrap_v: TextureWrap::Mirror,
                    ..SamplerOptions::default()
                }),
                None,
                Some(SamplerOptions {
                    filter: TextureFilter::Nearest,
                    wrap_u: TextureWrap::Clamp,
                    wrap_v: TextureWrap::Repeat,
                }),
            ],
            sampler: SamplerOptions {
                wrap_u: TextureWrap::Clamp,
                ..SamplerOptions::default()
            },
            ..MaterialParams::default()
        };
        assert_eq!(v.material_key().slot_samplers(), v.slot_samplers());
    }

    #[test]
    fn reversed_z_projection() {
        let cam = CameraDesc::look_at(Vec3::ZERO, Vec3::NEG_Z, 1.0, 0.5, 100.0);
        let p = cam.projection(16.0 / 9.0);
        let near = p.project_point3(Vec3::new(0.0, 0.0, -0.5));
        let far = p.project_point3(Vec3::new(0.0, 0.0, -100.0));
        assert!(
            (near.z - 1.0).abs() < 1e-5,
            "near maps to 1, got {}",
            near.z
        );
        assert!(far.z.abs() < 1e-5, "far maps to 0, got {}", far.z);
    }

    #[test]
    fn camera_sanitizes_garbage() {
        let cam = CameraDesc {
            view: Mat4::IDENTITY,
            position: Vec3::ZERO,
            fov_y_radians: f32::NAN,
            near: -1.0,
            far: -5.0,
            ortho_half_height: None,
            exposure_compensation: 0.0,
            grading: None,
            depth_of_field: None,
        };
        let p = cam.projection(0.0);
        assert!(p.to_cols_array().iter().all(|v| v.is_finite()));
        let (near, far, _) = cam.sanitized();
        assert!(near > 0.0 && far > near);
        // Garbage orthographic sizes fall back to a unit half height.
        let ortho = CameraDesc {
            ortho_half_height: Some(f32::NAN),
            ..cam
        };
        assert_eq!(ortho.ortho_half_extent(), Some(1.0));
        assert!(ortho.projection(f32::NAN).is_finite());
        // Orthographic cameras keep a negative near plane (they draw what
        // is behind the eye); perspective ones never do.
        let behind = CameraDesc {
            near: -50.0,
            far: 100.0,
            ortho_half_height: Some(5.0),
            ..cam
        };
        assert_eq!(behind.sanitized().0, -50.0);
        let p = behind.projection(1.0);
        let z = |d: f32| p.project_point3(Vec3::new(0.0, 0.0, -d)).z;
        assert!((z(-50.0) - 1.0).abs() < 1e-5 && z(100.0).abs() < 1e-5);
        assert!(z(-10.0) > z(0.0) && z(0.0) > z(10.0), "reversed Z");
        let persp = CameraDesc {
            near: -50.0,
            far: 100.0,
            ..cam
        };
        assert!(persp.sanitized().0 > 0.0);
    }

    #[test]
    fn orthographic_projection_is_reversed_z_and_sized() {
        let cam = CameraDesc::orthographic(Vec3::ZERO, Vec3::NEG_Z, 5.0, 1.0, 101.0);
        let p = cam.projection(2.0);
        let near = p.project_point3(Vec3::new(0.0, 0.0, -1.0));
        let far = p.project_point3(Vec3::new(0.0, 0.0, -101.0));
        assert!((near.z - 1.0).abs() < 1e-5 && far.z.abs() < 1e-5);
        // Half height 5 → y = 5 maps to the top edge; the width follows the aspect.
        let top_right = p.project_point3(Vec3::new(10.0, 5.0, -50.0));
        assert!(top_right.truncate().abs_diff_eq(Vec2::ONE, 1e-5));
        // Parallel projection: the same point at another depth lands on the same pixel.
        let deep = p.project_point3(Vec3::new(10.0, 5.0, -90.0));
        assert!(deep.truncate().abs_diff_eq(top_right.truncate(), 1e-5));
    }

    #[test]
    fn spot_cone_angles_are_sanitized() {
        let spot = SpotLightDesc {
            inner_angle: 1.0,
            outer_angle: 0.5,
            ..SpotLightDesc::default()
        };
        assert_eq!(spot.cone_angles(), (0.5, 0.5), "inner never exceeds outer");
        let wide = SpotLightDesc {
            inner_angle: f32::NAN,
            outer_angle: 3.0,
            ..SpotLightDesc::default()
        };
        let (inner, outer) = wide.cone_angles();
        assert_eq!(outer, SpotLightDesc::MAX_ANGLE);
        assert!((inner - outer * 0.75).abs() < 1e-6);
    }

    #[test]
    fn debug_view_names_round_trip() {
        let mut ids = std::collections::BTreeSet::new();
        for v in DebugView::ALL {
            assert_eq!(DebugView::from_name(v.name()), Some(v));
            assert!(ids.insert(v.shader_id()), "{v:?} has its own shader id");
        }
        assert_eq!(ids.len(), DebugView::ALL.len());
        assert!(
            !DebugView::IndirectLighting.is_data_view() && !DebugView::Reflections.is_data_view()
        );
        assert_eq!(DebugView::from_name("bogus"), None);
        assert!(!DebugView::Lit.is_data_view() && !DebugView::Wireframe.is_data_view());
        assert!(DebugView::Normals.is_data_view());
    }

    #[test]
    fn look_at_straight_down_is_valid() {
        let cam = CameraDesc::look_at(Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO, 1.0, 0.1, 50.0);
        assert!(cam.view.to_cols_array().iter().all(|v| v.is_finite()));
        let p = cam.view.transform_point3(Vec3::ZERO);
        assert!((p - Vec3::new(0.0, 0.0, -10.0)).length() < 1e-4);
    }
}
