//! Look-development data: the spot light component, per-material texture transforms and
//! samplers, fog, color grading and eye adaptation settings, and `.material.ron` assets.
//!
//! These types mirror the renderer's settings but live here because scenes, prefabs and
//! material files are plain data that headless tools, the editor and the runtime share
//! without a GPU (`ember-core` never depends on the renderer). Every struct is
//! `#[serde(default)]`, so files written before a field existed keep loading, and the editor
//! edits them generically through their JSON form. The runtime clamps and sanitizes every
//! value before it reaches the GPU.

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

use crate::assets::normalize_path;
use crate::components::Material;

/// Default color temperature of lights in Kelvin (close to white).
pub const DEFAULT_TEMPERATURE: f32 = 6500.0;

/// Cone-shaped light shining along the entity's forward (-Z) axis.
///
/// `intensity` is a luminous intensity (like [`crate::PointLight`]): the illuminance at
/// distance `d` along the axis is `intensity / d²`. Angles are measured from the axis.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpotLight {
    /// Linear RGB color (multiplied by the temperature color when `use_temperature`).
    pub color: Vec3,
    /// Luminous intensity multiplier (inverse-square falloff).
    pub intensity: f32,
    /// Distance at which the light fades to zero.
    pub range: f32,
    /// Angle from the axis to the edge of the fully lit core, in degrees.
    pub inner_angle: f32,
    /// Angle from the axis to the edge of the cone, in degrees (at most 89).
    pub outer_angle: f32,
    /// Request a shadow map (subject to the scene's local shadow budget).
    pub cast_shadows: bool,
    /// Tint the light by the black-body color of `temperature`.
    pub use_temperature: bool,
    /// Color temperature in Kelvin (1000–40000).
    pub temperature: f32,
}

impl Default for SpotLight {
    fn default() -> Self {
        Self {
            color: Vec3::ONE,
            intensity: 20.0,
            range: 15.0,
            inner_angle: 20.0,
            outer_angle: 30.0,
            cast_shadows: true,
            use_temperature: false,
            temperature: DEFAULT_TEMPERATURE,
        }
    }
}

/// Texture filtering of a material.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextureFilter {
    /// Trilinear, anisotropic filtering.
    #[default]
    Linear,
    /// Nearest texel (pixel art).
    Nearest,
}

/// Texture-coordinate wrapping of a material.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextureWrap {
    /// Tile.
    #[default]
    Repeat,
    /// Clamp to the edge.
    Clamp,
    /// Tile mirrored.
    Mirror,
}

/// A texture-coordinate transform: `uv' = offset + rotate(rotation) · (scale · uv)`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UvTransform {
    /// Tiling: texture repetitions per UV unit.
    pub scale: Vec2,
    /// Offset added after scaling and rotation.
    pub offset: Vec2,
    /// Counter-clockwise rotation in degrees.
    pub rotation: f32,
}

impl Default for UvTransform {
    fn default() -> Self {
        Self {
            scale: Vec2::ONE,
            offset: Vec2::ZERO,
            rotation: 0.0,
        }
    }
}

impl UvTransform {
    /// Whether this is the identity transform.
    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }

    /// The transform as a 2×3 affine matrix `[[a, b, tx], [c, d, ty]]`.
    pub fn matrix(&self) -> [[f32; 3]; 2] {
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let (sx, sy) = (self.scale.x, self.scale.y);
        [
            [cos * sx, sin * sy, self.offset.x],
            [-sin * sx, cos * sy, self.offset.y],
        ]
    }
}

/// Per-texture-slot UV transforms (applied before the material-wide transform).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextureTransforms {
    /// Base color texture.
    pub base_color: UvTransform,
    /// Metallic-roughness texture.
    pub metallic_roughness: UvTransform,
    /// Normal map.
    pub normal: UvTransform,
    /// Occlusion texture.
    pub occlusion: UvTransform,
    /// Emissive texture.
    pub emissive: UvTransform,
}

impl TextureTransforms {
    /// The five transforms in renderer slot order (base color, metallic-roughness, normal,
    /// occlusion, emissive).
    pub fn slots(&self) -> [UvTransform; 5] {
        [
            self.base_color,
            self.metallic_roughness,
            self.normal,
            self.occlusion,
            self.emissive,
        ]
    }
}

/// Distance fog falloff.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FogMode {
    /// Linear between `start` and `end`.
    Linear,
    /// `1 - exp(-density · (d - start))`.
    #[default]
    Exponential,
    /// `1 - exp(-(density · (d - start))²)`.
    ExponentialSquared,
}

/// Distance and height fog of a scene (see the renderer documentation for the math).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FogSettings {
    /// Enable fog.
    pub enabled: bool,
    /// Distance falloff.
    pub mode: FogMode,
    /// Linear RGB fog color.
    pub color: Vec3,
    /// Density per world unit (exponential modes).
    pub density: f32,
    /// Distance where fog starts.
    pub start: f32,
    /// Distance where linear fog is opaque.
    pub end: f32,
    /// Add exponential height fog.
    pub height_fog: bool,
    /// World height of the height fog's reference density.
    pub height: f32,
    /// Height fog density at `height`.
    pub height_density: f32,
    /// How fast height fog thins upwards.
    pub height_falloff: f32,
    /// Blend of the fog color towards the sky color (0–1).
    pub sky_tint: f32,
    /// Glow of the fog around the sun.
    pub sun_scattering: f32,
    /// Maximum fog opacity (0–1).
    pub max_opacity: f32,
    /// Fraction of the distance fog applied to the sky (0–1).
    pub sky_amount: f32,
}

impl Default for FogSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: FogMode::Exponential,
            color: Vec3::new(0.6, 0.65, 0.72),
            density: 0.02,
            start: 0.0,
            end: 100.0,
            height_fog: false,
            height: 0.0,
            height_density: 0.05,
            height_falloff: 0.2,
            sky_tint: 0.0,
            sun_scattering: 0.0,
            max_opacity: 1.0,
            sky_amount: 1.0,
        }
    }
}

/// Color grading and lens effects (neutral by default). The LUT texture itself is a scene
/// setting ([`crate::scene::EnvironmentSettings::color_lut`]); `lut_strength` blends it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorGradingSettings {
    /// Exposure offset in stops.
    pub exposure_compensation: f32,
    /// White balance temperature (-100 cool … 100 warm).
    pub temperature: f32,
    /// White balance tint (-100 green … 100 magenta).
    pub tint: f32,
    /// Contrast (1 = neutral).
    pub contrast: f32,
    /// Saturation (0 = grey, 1 = neutral).
    pub saturation: f32,
    /// Lift (shadows, 0 = neutral).
    pub lift: Vec3,
    /// Gamma (mid-tones, 1 = neutral).
    pub gamma: Vec3,
    /// Gain (highlights, 1 = neutral).
    pub gain: Vec3,
    /// Blend of the scene's color LUT (0–1).
    pub lut_strength: f32,
    /// Vignette darkening of the corners (0–1).
    pub vignette_intensity: f32,
    /// Vignette falloff width (0.01–1).
    pub vignette_smoothness: f32,
    /// Chromatic aberration (0–1).
    pub chromatic_aberration: f32,
    /// Film grain (0–1).
    pub grain_intensity: f32,
}

impl Default for ColorGradingSettings {
    fn default() -> Self {
        Self {
            exposure_compensation: 0.0,
            temperature: 0.0,
            tint: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            lift: Vec3::ZERO,
            gamma: Vec3::ONE,
            gain: Vec3::ONE,
            lut_strength: 1.0,
            vignette_intensity: 0.0,
            vignette_smoothness: 0.5,
            chromatic_aberration: 0.0,
            grain_intensity: 0.0,
        }
    }
}

/// Eye adaptation (automatic exposure).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoExposureSettings {
    /// Enable eye adaptation.
    pub enabled: bool,
    /// Lowest metered EV.
    pub min_ev: f32,
    /// Highest metered EV.
    pub max_ev: f32,
    /// Adaptation rate towards brighter scenes (1/s).
    pub speed_up: f32,
    /// Adaptation rate towards darker scenes (1/s).
    pub speed_down: f32,
}

impl Default for AutoExposureSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            min_ev: -5.0,
            max_ev: 5.0,
            speed_up: 3.0,
            speed_down: 1.0,
        }
    }
}

/// File suffix of material assets.
pub const MATERIAL_EXTENSION: &str = ".material.ron";
/// Largest material asset accepted (bytes).
pub const MAX_MATERIAL_BYTES: usize = 1 << 20;

/// Errors reading or writing a material asset.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum MaterialAssetError {
    /// The path does not name a `.material.ron` file inside the project.
    #[error(
        "`{0}` is not a valid material asset path (expected a project path ending in .material.ron)"
    )]
    BadPath(String),
    /// The file is larger than [`MAX_MATERIAL_BYTES`].
    #[error("material asset is {0} bytes, more than the {MAX_MATERIAL_BYTES} allowed")]
    TooLarge(usize),
    /// The text is not a valid material.
    #[error("invalid material asset: {0}")]
    Parse(String),
    /// A texture path inside the material is invalid.
    #[error("invalid texture path `{0}` in material asset")]
    BadTexture(String),
}

/// Validates and normalizes a material asset path.
pub fn material_path(path: &str) -> Result<String, MaterialAssetError> {
    let normalized = normalize_path(path).map_err(|_| MaterialAssetError::BadPath(path.into()))?;
    let file = normalized.rsplit('/').next().unwrap_or("");
    if !file.to_ascii_lowercase().ends_with(MATERIAL_EXTENSION)
        || file.len() <= MATERIAL_EXTENSION.len()
    {
        return Err(MaterialAssetError::BadPath(path.into()));
    }
    Ok(normalized)
}

/// Parses a `.material.ron` document (every [`Material`] field is optional). Texture paths
/// are validated and normalized.
pub fn parse_material(text: &str) -> Result<Material, MaterialAssetError> {
    if text.len() > MAX_MATERIAL_BYTES {
        return Err(MaterialAssetError::TooLarge(text.len()));
    }
    let mut material: Material = ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|e| MaterialAssetError::Parse(e.to_string()))?;
    for slot in [
        &mut material.base_color_texture,
        &mut material.metallic_roughness_texture,
        &mut material.normal_texture,
        &mut material.occlusion_texture,
        &mut material.emissive_texture,
    ] {
        if let Some(p) = slot.as_mut() {
            *p = normalize_path(p).map_err(|_| MaterialAssetError::BadTexture(p.clone()))?;
        }
    }
    Ok(material)
}

/// Serializes a material as a pretty `.material.ron` document.
pub fn material_to_ron(material: &Material) -> Result<String, MaterialAssetError> {
    let config = ron::ser::PrettyConfig::default()
        .struct_names(false)
        .indentor("  ".to_string())
        .extensions(ron::extensions::Extensions::IMPLICIT_SOME);
    ron::ser::to_string_pretty(material, config)
        .map_err(|e| MaterialAssetError::Parse(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spot_light_defaults_and_serde() {
        let s = SpotLight::default();
        assert!(s.inner_angle < s.outer_angle && s.cast_shadows);
        let back: SpotLight = ron::from_str(&ron::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        let partial: SpotLight = ron::from_str("(intensity: 5.0)").unwrap();
        assert_eq!(partial.intensity, 5.0);
        assert_eq!(partial.range, 15.0);
    }

    #[test]
    fn uv_transforms_compose() {
        let id = UvTransform::default();
        assert!(id.is_identity());
        assert_eq!(id.matrix(), [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        let tile = UvTransform {
            scale: Vec2::new(2.0, 3.0),
            offset: Vec2::new(0.5, 0.25),
            ..UvTransform::default()
        };
        // Scale first, then offset.
        assert_eq!(tile.matrix(), [[2.0, 0.0, 0.5], [0.0, 3.0, 0.25]]);
        let rot = UvTransform {
            rotation: 90.0,
            ..UvTransform::default()
        };
        let m = rot.matrix();
        assert!((m[0][1] - 1.0).abs() < 1e-6 && (m[1][0] + 1.0).abs() < 1e-6);
        assert_eq!(TextureTransforms::default().slots(), [id; 5]);
    }

    #[test]
    fn settings_are_backward_compatible() {
        let fog: FogSettings = ron::from_str("(enabled: true)").unwrap();
        assert!(fog.enabled);
        assert_eq!(fog.mode, FogMode::Exponential);
        let g: ColorGradingSettings = ron::from_str("(lut_strength: 0.5)").unwrap();
        assert_eq!(g.lut_strength, 0.5);
        assert_eq!(g.saturation, 1.0);
        let a: AutoExposureSettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert!(a.enabled && a.max_ev > a.min_ev);
    }

    #[test]
    fn material_paths_are_validated() {
        assert_eq!(
            material_path("materials\\stone.material.ron").unwrap(),
            "materials/stone.material.ron"
        );
        for bad in [
            "",
            "../x.material.ron",
            "/abs.material.ron",
            "stone.ron",
            ".material.ron",
            "a.png",
        ] {
            assert!(material_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn material_assets_round_trip_and_reject_garbage() {
        let m = Material {
            base_color: glam::Vec4::new(0.5, 0.25, 1.0, 1.0),
            roughness: 0.2,
            base_color_texture: Some("textures/stone.png".into()),
            uv_transform: UvTransform {
                scale: Vec2::splat(4.0),
                ..UvTransform::default()
            },
            filter: TextureFilter::Nearest,
            wrap_u: TextureWrap::Mirror,
            ..Material::default()
        };
        let text = material_to_ron(&m).unwrap();
        assert_eq!(parse_material(&text).unwrap(), m);
        // Sparse files use defaults; texture paths are normalized.
        let sparse = parse_material("(roughness: 0.9, normal_texture: \"a/./n.png\")").unwrap();
        assert_eq!(sparse.roughness, 0.9);
        assert_eq!(sparse.normal_texture.as_deref(), Some("a/n.png"));
        assert!(matches!(
            parse_material("(normal_texture: \"../../etc/passwd\")"),
            Err(MaterialAssetError::BadTexture(_))
        ));
        assert!(matches!(
            parse_material("(roughness: \"x\")"),
            Err(MaterialAssetError::Parse(_))
        ));
        let huge = " ".repeat(MAX_MATERIAL_BYTES + 1);
        assert!(matches!(
            parse_material(&huge),
            Err(MaterialAssetError::TooLarge(_))
        ));
    }
}
