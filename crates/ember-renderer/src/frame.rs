//! Per-frame scene description handed to [`crate::Renderer::render`], plus resource handles
//! and material parameters.
//!
//! The renderer is decoupled from the ECS: each frame the runtime extracts cameras, lights and
//! draw items into a [`FrameDesc`]. Nothing here is retained between frames.

use glam::{Mat4, Vec2, Vec3, Vec4};

use crate::settings::RenderSettings;

/// Handle to a GPU mesh created with [`crate::Renderer::create_mesh`].
///
/// Handles are generational: using a handle after [`crate::Renderer::destroy_mesh`] is safe
/// (the draw is skipped) even if the slot was reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshHandle {
    pub(crate) index: u32,
    pub(crate) generation: u32,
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
        }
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

    /// Key of the material bind group: the texture set plus the bit patterns of the UV
    /// transform rows (identical transforms share a bind group).
    pub(crate) fn material_key(&self) -> MaterialKey {
        MaterialKey {
            textures: self.texture_key(),
            uv: self.uv_transforms.map(|t| {
                let [a, b] = t.rows();
                [a[0], a[1], a[2], b[0], b[1], b[2]].map(f32::to_bits)
            }),
        }
    }
}

/// Identifies one material bind group (textures and UV transforms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MaterialKey {
    pub textures: [Option<TextureHandle>; 5],
    pub uv: [[u32; 6]; 5],
}

/// Perspective camera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraDesc {
    /// World-to-view matrix (right-handed, camera looks down -Z).
    pub view: Mat4,
    /// Camera position in world space (used for specular lighting).
    pub position: Vec3,
    /// Vertical field of view in radians.
    pub fov_y_radians: f32,
    /// Near clip distance (> 0).
    pub near: f32,
    /// Far clip distance (> near).
    pub far: f32,
}

impl CameraDesc {
    /// Camera at `eye` looking at `target` with +Y up.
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
        }
    }

    /// Near/far/fov sanitized so projection math never produces NaN or infinities.
    #[must_use]
    pub(crate) fn sanitized(&self) -> (f32, f32, f32) {
        let near = if self.near.is_finite() && self.near > 1e-4 {
            self.near
        } else {
            1e-4
        };
        let far = if self.far.is_finite() && self.far > near * 1.001 {
            self.far
        } else {
            near * 1000.0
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
        glam::camera::rh::proj::directx::perspective(fov, aspect, far, near)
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

/// The single directional light ("sun").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLightDesc {
    /// Direction the light travels (from the light towards the scene). Need not be normalized.
    pub direction: Vec3,
    /// Linear RGB color.
    pub color: Vec3,
    /// Illuminance multiplier (with exposure 1.0, values around 2-5 look like daylight).
    pub intensity: f32,
    /// Renders cascaded shadow maps for this light (if enabled in the settings).
    pub cast_shadows: bool,
}

impl Default for DirectionalLightDesc {
    fn default() -> Self {
        Self {
            direction: Vec3::new(-0.4, -1.0, -0.3),
            color: Vec3::ONE,
            intensity: 3.0,
            cast_shadows: true,
        }
    }
}

/// Unshadowed point light with smooth range attenuation.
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
    /// Skinning / morph-target inputs (`None` renders the mesh in its bind pose).
    pub deform: Option<Deform>,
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

/// Everything needed to render one view of the scene.
#[derive(Clone, Copy, Debug)]
pub struct FrameDesc<'a> {
    /// The camera.
    pub camera: CameraDesc,
    /// Optional directional light.
    pub sun: Option<DirectionalLightDesc>,
    /// Point lights (the most relevant [`crate::MAX_POINT_LIGHTS`] are used).
    pub point_lights: &'a [PointLightDesc],
    /// Mesh draws.
    pub draws: &'a [DrawItem],
    /// Debug lines.
    pub debug_lines: &'a [DebugLine],
    /// Render settings.
    pub settings: &'a RenderSettings,
    /// Joint palettes of skinned draws (see [`Deform`]).
    pub joint_matrices: &'a [Mat4],
    /// Morph-target weights of morphed draws (see [`Deform`]).
    pub morph_weights: &'a [f32],
}

impl<'a> FrameDesc<'a> {
    /// A frame with only a camera and settings (no lights, draws or lines).
    #[must_use]
    pub fn new(camera: CameraDesc, settings: &'a RenderSettings) -> Self {
        Self {
            camera,
            sun: None,
            point_lights: &[],
            draws: &[],
            debug_lines: &[],
            settings,
            joint_matrices: &[],
            morph_weights: &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        let p = cam.projection(0.0);
        assert!(p.to_cols_array().iter().all(|v| v.is_finite()));
        let (near, far, _) = cam.sanitized();
        assert!(near > 0.0 && far > near);
    }

    #[test]
    fn look_at_straight_down_is_valid() {
        let cam = CameraDesc::look_at(Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO, 1.0, 0.1, 50.0);
        assert!(cam.view.to_cols_array().iter().all(|v| v.is_finite()));
        let p = cam.view.transform_point3(Vec3::ZERO);
        assert!((p - Vec3::new(0.0, 0.0, -10.0)).length() < 1e-4);
    }
}
