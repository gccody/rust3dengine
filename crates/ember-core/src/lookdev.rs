//! Look-development data: the spot light component, light profiles and cookies, per-material texture transforms and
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

/// Camera EV100 that a scene exposure of 0 EV stands for: a sunny day ("sunny 16").
///
/// Ember's light units are physical units scaled to this reference, so scenes keep small,
/// readable numbers (a sun of 3) while every value has a physical meaning: at exposure 0 the
/// renderer applies the photographic exposure `1 / (1.2 × 2^15)` to physical lux and candela,
/// which is the same as applying exposure 1 to Ember units of [`PHYSICAL_PER_UNIT`] lux or
/// candela each.
pub const REFERENCE_EV100: f32 = 15.0;

/// Lux (directional lights: illuminance) or candela (point and spot lights: luminous
/// intensity) per unit of Ember light intensity: `1.2 × 2^15`. The default sun of 3 units is
/// about 118,000 lux, a bright summer sun.
pub const PHYSICAL_PER_UNIT: f32 = 39_321.6;

/// Largest exposure magnitude in stops accepted for scenes and scripts.
pub const MAX_EXPOSURE_EV: f32 = 16.0;

/// The physical value (lux or candela) of an Ember light intensity.
pub fn physical_from_intensity(intensity: f32) -> f32 {
    intensity * PHYSICAL_PER_UNIT
}

/// The Ember light intensity of a physical value (lux or candela).
pub fn intensity_from_physical(physical: f32) -> f32 {
    physical / PHYSICAL_PER_UNIT
}

/// The camera EV100 a scene exposure (in stops, brighter when positive) corresponds to:
/// exposure 0 is EV100 15, +8 (an interior) is EV100 7.
pub fn ev100_of_exposure(exposure_ev: f32) -> f32 {
    REFERENCE_EV100 - exposure_ev
}

/// The scene exposure (stops) of a camera EV100.
pub fn exposure_of_ev100(ev100: f32) -> f32 {
    REFERENCE_EV100 - ev100
}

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

/// An IES photometric profile shaping the point or spot light on the same entity, the
/// way a real luminaire spreads its light (a downlight's cone, a wall washer's fan). The
/// light's intensity stays its peak: the profile only shapes it. Points aim the profile's
/// nadir (0°) along the entity's local −Y, spots along their axis; the entity's rotation
/// turns asymmetric profiles.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightProfile {
    /// The `.ies` file (project path); empty for none.
    pub ies: String,
}

impl LightProfile {
    /// The profile file, normalised; `None` when empty or invalid.
    #[must_use]
    pub fn file(&self) -> Option<String> {
        (!self.ies.trim().is_empty())
            .then(|| normalize_path(&self.ies).ok())
            .flatten()
    }
}

/// Default world size of a directional light's cookie, in metres.
pub const DEFAULT_COOKIE_SIZE: f32 = 10.0;

/// An image projected by the spot light on the same entity (a gobo: a window frame,
/// leaves) or tiled under the directional light on it (cloud shadows). Colours tint the
/// light; alpha masks it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightCookie {
    /// The image (project path, PNG or JPEG); empty for none.
    pub texture: String,
    /// Directional lights: world size of one repeat of the image, in metres. Moving the
    /// light's entity scrolls it (drifting clouds).
    pub size: f32,
}

impl Default for LightCookie {
    fn default() -> Self {
        Self {
            texture: String::new(),
            size: DEFAULT_COOKIE_SIZE,
        }
    }
}

impl LightCookie {
    /// The image file, normalised; `None` when empty or invalid.
    #[must_use]
    pub fn file(&self) -> Option<String> {
        (!self.texture.trim().is_empty())
            .then(|| normalize_path(&self.texture).ok())
            .flatten()
    }

    /// [`Self::size`] made usable (finite, 0.01–100 000 m).
    #[must_use]
    pub fn size_clamped(&self) -> f32 {
        if self.size.is_finite() {
            self.size.clamp(0.01, 100_000.0)
        } else {
            DEFAULT_COOKIE_SIZE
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

/// Filtering and wrapping of one texture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct TextureSampling {
    /// Filtering between texels.
    pub filter: TextureFilter,
    /// Wrapping along U.
    pub wrap_u: TextureWrap,
    /// Wrapping along V.
    pub wrap_v: TextureWrap,
}

/// The texture slots' own samplers of a material (an imported model's textures can
/// differ: a pixel-art albedo next to a smooth normal map, a clamped decal texture next to
/// a tiling one). `None` uses the material's `filter` and `wrap_u`/`wrap_v`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextureSamplers {
    /// Base color texture.
    pub base_color: Option<TextureSampling>,
    /// Metallic-roughness texture.
    pub metallic_roughness: Option<TextureSampling>,
    /// Normal map.
    pub normal: Option<TextureSampling>,
    /// Occlusion texture.
    pub occlusion: Option<TextureSampling>,
    /// Emissive texture.
    pub emissive: Option<TextureSampling>,
}

impl TextureSamplers {
    /// The five samplers in renderer slot order (base color, metallic-roughness, normal,
    /// occlusion, emissive).
    pub fn slots(&self) -> [Option<TextureSampling>; 5] {
        [
            self.base_color,
            self.metallic_roughness,
            self.normal,
            self.occlusion,
            self.emissive,
        ]
    }

    /// Mutable access to slot `slot` (renderer slot order); `None` past the last.
    pub fn slot_mut(&mut self, slot: usize) -> Option<&mut Option<TextureSampling>> {
        match slot {
            0 => Some(&mut self.base_color),
            1 => Some(&mut self.metallic_roughness),
            2 => Some(&mut self.normal),
            3 => Some(&mut self.occlusion),
            4 => Some(&mut self.emissive),
            _ => None,
        }
    }

    /// Whether no slot has its own sampler (the material's applies to every texture).
    pub fn is_empty(&self) -> bool {
        self.slots().iter().all(Option::is_none)
    }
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

/// A procedural gradient sky with its own colours, the sky of a scene without an HDRI
/// environment map (Godot's `ProceduralSkyMaterial` without the sun disk).
///
/// Above the horizon the colour goes from `horizon` to `top`, below it from
/// `ground_horizon` to `ground_bottom`; the curves shape the transitions as in Godot: with
/// `c` the elevation angle as a fraction of 90°, the blend is `1 - (1 - c)^(1/curve)`, so
/// small curves keep the horizon colour in a thin band and spread the top colour over
/// most of the dome. Colours are linear RGB (convert sRGB values from other tools); the
/// sky lights the scene like an HDRI would (ambient light and reflections).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkyGradient {
    /// Linear RGB colour straight up.
    pub top: Vec3,
    /// Linear RGB colour at the horizon, seen from above.
    pub horizon: Vec3,
    /// Shape of the sky transition (0.001–1; Godot's `sky_curve`).
    pub curve: f32,
    /// Linear RGB colour at the horizon, seen from below.
    pub ground_horizon: Vec3,
    /// Linear RGB colour straight down.
    pub ground_bottom: Vec3,
    /// Shape of the ground transition (0.001–1; Godot's `ground_curve`).
    pub ground_curve: f32,
    /// Brightness multiplier of the whole gradient.
    pub energy: f32,
}

impl Default for SkyGradient {
    /// Godot's `ProceduralSkyMaterial` defaults, in linear RGB.
    fn default() -> Self {
        Self {
            top: Vec3::new(0.122, 0.174, 0.263),
            horizon: Vec3::new(0.375, 0.388, 0.408),
            curve: 0.15,
            ground_horizon: Vec3::new(0.375, 0.388, 0.408),
            ground_bottom: Vec3::new(0.033, 0.024, 0.016),
            ground_curve: 0.02,
            energy: 1.0,
        }
    }
}

impl SkyGradient {
    /// The gradient with every value finite and in range (colours in 0–10000, curves in
    /// 0.001–1, energy in 0–1000); invalid values fall back to the defaults.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let d = Self::default();
        let color = |c: Vec3, fallback: Vec3| {
            if c.is_finite() {
                c.clamp(Vec3::ZERO, Vec3::splat(1.0e4))
            } else {
                fallback
            }
        };
        let num = |v: f32, fallback: f32, min: f32, max: f32| {
            if v.is_finite() {
                v.clamp(min, max)
            } else {
                fallback
            }
        };
        Self {
            top: color(self.top, d.top),
            horizon: color(self.horizon, d.horizon),
            curve: num(self.curve, d.curve, 0.001, 1.0),
            ground_horizon: color(self.ground_horizon, d.ground_horizon),
            ground_bottom: color(self.ground_bottom, d.ground_bottom),
            ground_curve: num(self.ground_curve, d.ground_curve, 0.001, 1.0),
            energy: num(self.energy, d.energy, 0.0, 1000.0),
        }
    }

    /// The gradient of one sky colour (the "Sky colour" mode): `sky` straight
    /// up, a paler band of it at the horizon, and a ground that follows it
    /// (a darker, warmer shade of the horizon), at brightness `energy`.
    #[must_use]
    pub fn from_sky_color(sky: Vec3, energy: f32) -> Self {
        let sky = if sky.is_finite() {
            sky.clamp(Vec3::ZERO, Vec3::splat(1.0e4))
        } else {
            Self::default().top
        };
        let horizon = sky.lerp(Vec3::splat(sky.max_element()), 0.65);
        let d = Self::default();
        Self {
            top: sky,
            horizon,
            curve: d.curve,
            ground_horizon: horizon * 0.6,
            ground_bottom: horizon * Vec3::new(0.3, 0.27, 0.23),
            ground_curve: d.ground_curve,
            energy,
        }
    }

    /// Whether this gradient is the one [`Self::from_sky_color`] makes of its
    /// top colour (shown as the simple "Sky colour" mode).
    #[must_use]
    pub fn is_sky_color(&self) -> bool {
        *self == Self::from_sky_color(self.top, self.energy)
    }

    /// Linear radiance of the (sanitized) sky in the unit direction `dir` (Y up).
    #[must_use]
    pub fn radiance(&self, dir: Vec3) -> Vec3 {
        let half_pi = std::f32::consts::FRAC_PI_2;
        let angle = dir.y.clamp(-1.0, 1.0).acos();
        let blend = |c: f32, curve: f32| {
            let curve = curve.max(0.001);
            (1.0 - (1.0 - c).max(0.0).powf(1.0 / curve)).clamp(0.0, 1.0)
        };
        let color = if angle <= half_pi {
            let c = 1.0 - angle / half_pi;
            self.horizon.lerp(self.top, blend(c, self.curve))
        } else {
            let c = (angle - half_pi) / half_pi;
            self.ground_horizon
                .lerp(self.ground_bottom, blend(c, self.ground_curve))
        };
        color * self.energy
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
///
/// The camera meters the scene and exposes its average luminance as middle grey, like
/// Unreal's and Unity's auto exposure. The scene's exposure (`exposure_ev`, with the
/// grading's and the camera's compensation) then works as an *exposure compensation* on
/// top of the metered exposure, and the result is held between two absolute camera
/// exposures, [`Self::min_ev100`] and [`Self::max_ev100`] (EV100, the camera scale where
/// 15 is a sunny day: see [`REFERENCE_EV100`]). The limits are what keep a night a night:
/// metering a moonlit scene alone would expose it like day, so its preset holds the camera
/// within a couple of stops of the night's own exposure ([`Self::around`]).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoExposureSettings {
    /// Enable eye adaptation.
    pub enabled: bool,
    /// Lowest camera EV100 the adaptation may reach: how far it brightens a dark view
    /// (a lower value brightens more).
    pub min_ev100: f32,
    /// Highest camera EV100 the adaptation may reach: how far it darkens a bright view.
    pub max_ev100: f32,
    /// Adaptation rate towards brighter scenes (1/s).
    pub speed_up: f32,
    /// Adaptation rate towards darker scenes (1/s).
    pub speed_down: f32,
    /// The metering limits of scenes saved before they were absolute EV100 (`min_ev`:
    /// metered EV relative to the reference, whatever the scene's exposure), converted by
    /// [`crate::scene::EnvironmentSettings::migrate_legacy_exposure`]. Never saved.
    #[serde(rename = "min_ev", skip_serializing)]
    pub legacy_min_ev: Option<f32>,
    /// See [`Self::legacy_min_ev`] (`max_ev`).
    #[serde(rename = "max_ev", skip_serializing)]
    pub legacy_max_ev: Option<f32>,
}

/// Stops the adaptation of [`AutoExposureSettings::around`] may brighten or darken the
/// camera from a scene's own exposure.
pub const AUTO_EXPOSURE_REACH: f32 = 2.0;

impl Default for AutoExposureSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            min_ev100: 10.0,
            max_ev100: 17.0,
            speed_up: 3.0,
            speed_down: 1.0,
            legacy_min_ev: None,
            legacy_max_ev: None,
        }
    }
}

impl AutoExposureSettings {
    /// Limits [`AUTO_EXPOSURE_REACH`] stops either side of the camera EV100 of a scene
    /// exposure of `exposure_ev` stops: adaptation follows a dark corner or a bright window
    /// but never turns the scene into another time of day.
    #[must_use]
    pub fn around(self, exposure_ev: f32) -> Self {
        let ev = if exposure_ev.is_finite() {
            exposure_ev
        } else {
            0.0
        };
        let camera = ev100_of_exposure(ev);
        Self {
            min_ev100: camera - AUTO_EXPOSURE_REACH,
            max_ev100: camera + AUTO_EXPOSURE_REACH,
            ..self
        }
    }

    /// Converts limits saved relative to the reference ([`Self::legacy_min_ev`]) into
    /// absolute EV100 for a scene exposure of `exposure_ev` stops: the same camera
    /// exposures as before. Returns whether anything was converted.
    pub fn migrate_legacy(&mut self, exposure_ev: f32) -> bool {
        let ev = if exposure_ev.is_finite() {
            exposure_ev
        } else {
            0.0
        };
        let mut migrated = false;
        if let Some(min) = self.legacy_min_ev.take() {
            self.min_ev100 = REFERENCE_EV100 + min - ev;
            migrated = true;
        }
        if let Some(max) = self.legacy_max_ev.take() {
            self.max_ev100 = REFERENCE_EV100 + max - ev;
            migrated = true;
        }
        migrated
    }
}

/// Per-parameter overrides layered on top of a mesh renderer's material, whichever it is (a
/// `.material.ron` asset, a glTF model's own material or the inline one).
///
/// Artists tweak one value of an extracted or imported material (a little more roughness,
/// a stronger glow) without replacing it, so its textures stay. Each `Some` field replaces
/// that parameter of the base material; texture factors keep multiplying their textures as
/// in glTF (a roughness override of 0.8 with a roughness map scales the map). Every field
/// defaults to `None`, so scenes written before overrides existed load unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaterialOverrides {
    /// Metalness factor in `[0, 1]`.
    pub metallic: Option<f32>,
    /// Perceptual roughness factor in `[0, 1]`.
    pub roughness: Option<f32>,
    /// Linear emissive color.
    pub emissive: Option<Vec3>,
    /// Emissive multiplier (HDR).
    pub emissive_strength: Option<f32>,
    /// Normal map strength.
    pub normal_scale: Option<f32>,
    /// Occlusion texture strength (0–1).
    pub occlusion_strength: Option<f32>,
    /// Material-wide UV tiling, offset and rotation.
    pub uv_transform: Option<UvTransform>,
}

impl MaterialOverrides {
    /// Whether no parameter is overridden.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Number of overridden parameters.
    pub fn count(&self) -> usize {
        [
            self.metallic.is_some(),
            self.roughness.is_some(),
            self.emissive.is_some(),
            self.emissive_strength.is_some(),
            self.normal_scale.is_some(),
            self.occlusion_strength.is_some(),
            self.uv_transform.is_some(),
        ]
        .into_iter()
        .filter(|x| *x)
        .count()
    }

    /// Replaces the overridden parameters of `m` (textures are kept). Non-finite values are
    /// ignored and factors are clamped to their valid ranges.
    pub fn apply(&self, m: &mut Material) {
        let unit = |v: Option<f32>| v.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 1.0));
        let positive = |v: Option<f32>| v.filter(|x| x.is_finite()).map(|x| x.max(0.0));
        if let Some(v) = unit(self.metallic) {
            m.metallic = v;
        }
        if let Some(v) = unit(self.roughness) {
            m.roughness = v;
        }
        if let Some(v) = self.emissive.filter(|e| e.is_finite()) {
            m.emissive = v.max(Vec3::ZERO);
        }
        if let Some(v) = positive(self.emissive_strength) {
            m.emissive_strength = v;
        }
        if let Some(v) = self.normal_scale.filter(|x| x.is_finite()) {
            m.normal_scale = v;
        }
        if let Some(v) = unit(self.occlusion_strength) {
            m.occlusion_strength = v;
        }
        if let Some(t) = self
            .uv_transform
            .filter(|t| t.scale.is_finite() && t.offset.is_finite() && t.rotation.is_finite())
        {
            m.uv_transform = t;
        }
    }
}

/// The material an entity renders with when its base material is not its inline one (a
/// material asset or a glTF model's own material): the base with `overrides` applied, then
/// tinted by the inline material (`base_color` multiplies, `emissive × emissive_strength` is
/// added, a non-opaque `alpha_mode` replaces the base's so a model can be faded out).
///
/// The emissive result is premultiplied (`emissive_strength` 1) so the inline emissive is
/// never scaled by the base's strength. The runtime renders exactly this, and the editor
/// shows it as the effective values.
pub fn layer_material(
    base: &Material,
    inline: &Material,
    overrides: &MaterialOverrides,
) -> Material {
    let mut m = base.clone();
    overrides.apply(&mut m);
    m.base_color *= inline.base_color;
    m.emissive = m.emissive * m.emissive_strength + inline.emissive * inline.emissive_strength;
    m.emissive_strength = 1.0;
    if inline.alpha_mode != crate::components::AlphaMode::Opaque {
        m.alpha_mode = inline.alpha_mode;
    }
    // The base's shader, else the inline one; the inline parameter values and textures win
    // (scripts animate and swap them on the entity).
    if m.shader.is_none() {
        m.shader.clone_from(&inline.shader);
    }
    for (name, value) in &inline.shader_params {
        if m.shader_params.contains_key(name)
            || m.shader_params.len() < crate::material_shader::MAX_SHADER_PARAMS
        {
            m.shader_params.insert(name.clone(), *value);
        }
    }
    for (name, path) in &inline.shader_textures {
        if m.shader_textures.contains_key(name)
            || m.shader_textures.len() < crate::material_shader::MAX_SHADER_TEXTURES
        {
            m.shader_textures.insert(name.clone(), path.clone());
        }
    }
    m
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
    /// The shader reference inside the material is invalid.
    #[error("invalid shader `{0}` in material asset (expected builtin:<name> or a .wgsl path)")]
    BadShader(String),
    /// The parent of a material instance is not a material asset path.
    #[error("invalid parent `{0}` in material asset (expected a .material.ron path)")]
    BadParent(String),
    /// The file could not be read.
    #[error("{0}")]
    Read(String),
}

/// Most fields a material instance may list as overridden.
pub const MAX_MATERIAL_OVERRIDES: usize = 64;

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
    if let Some(shader) = material.shader.as_mut() {
        *shader = crate::material_shader::parse_shader_ref(shader)
            .map_err(|_| MaterialAssetError::BadShader(shader.clone()))?
            .to_reference();
    }
    crate::material_shader::sanitize_params(&mut material.shader_params);
    crate::material_shader::sanitize_textures(&mut material.shader_textures);
    if let Some(parent) = material.parent.as_mut() {
        *parent =
            material_path(parent).map_err(|_| MaterialAssetError::BadParent(parent.clone()))?;
    }
    // Override names are field (or field entry) names: short, and bounded in number.
    material
        .overrides
        .retain(|f| crate::material_instance::valid_field_name(f));
    while material.overrides.len() > MAX_MATERIAL_OVERRIDES {
        material.overrides.pop_last();
    }
    // Exposed parameters: valid fields, each once, short names, bounded in number.
    let mut seen = std::collections::BTreeSet::new();
    material.parameters.retain(|p| {
        crate::material_instance::valid_field_name(&p.field) && seen.insert(p.field.clone())
    });
    material
        .parameters
        .truncate(crate::material_instance::MAX_MATERIAL_PARAMETERS);
    for p in &mut material.parameters {
        for text in [&mut p.name, &mut p.group] {
            if text.chars().count() > 64 {
                *text = text.chars().take(64).collect();
            }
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
    fn light_profiles_and_cookies_name_valid_files() {
        assert_eq!(LightProfile::default().file(), None);
        let p = LightProfile {
            ies: "lights/./down.ies".into(),
        };
        assert_eq!(p.file().as_deref(), Some("lights/down.ies"));
        assert_eq!(
            LightProfile {
                ies: "../x.ies".into()
            }
            .file(),
            None
        );
        let mut c = LightCookie::default();
        assert_eq!((c.file(), c.size_clamped()), (None, DEFAULT_COOKIE_SIZE));
        c.texture = "gobo.png".into();
        c.size = f32::NAN;
        assert_eq!(c.file().as_deref(), Some("gobo.png"));
        assert_eq!(c.size_clamped(), DEFAULT_COOKIE_SIZE);
        c.size = -3.0;
        assert_eq!(c.size_clamped(), 0.01);
        // Old scenes without the components' fields still load.
        let c: LightCookie = ron::from_str("(texture: \"a.png\")").unwrap();
        assert_eq!(c.size, DEFAULT_COOKIE_SIZE);
    }

    #[test]
    fn sky_gradient_follows_godots_curves() {
        let sky = SkyGradient {
            top: Vec3::new(0.0, 0.0, 1.0),
            horizon: Vec3::new(1.0, 0.0, 0.0),
            ground_horizon: Vec3::new(0.0, 1.0, 0.0),
            ground_bottom: Vec3::ZERO,
            ..SkyGradient::default()
        };
        assert!((sky.radiance(Vec3::Y) - sky.top).length() < 1e-5);
        assert!((sky.radiance(Vec3::X) - sky.horizon).length() < 1e-5);
        assert!((sky.radiance(-Vec3::Y) - sky.ground_bottom).length() < 1e-5);
        // A curve of 0.15 is mostly top colour already 30 degrees up.
        let up30 = sky.radiance(Vec3::new(0.866, 0.5, 0.0));
        assert!(up30.z > 0.9, "{up30}");
        // Just below the horizon the ground horizon colour shows.
        let down = sky.radiance(Vec3::new(1.0, -0.001, 0.0).normalize());
        assert!(down.y > 0.9, "{down}");
        let doubled = SkyGradient { energy: 2.0, ..sky };
        assert!((doubled.radiance(Vec3::Y) - 2.0 * sky.top).length() < 1e-5);
    }

    #[test]
    fn one_sky_colour_makes_a_whole_sky() {
        let blue = Vec3::new(0.1, 0.25, 0.7);
        let g = SkyGradient::from_sky_color(blue, 1.0);
        assert!(g.is_sky_color());
        assert_eq!(g.radiance(Vec3::Y), blue);
        // The horizon is paler (less saturated), the ground darker and warmer.
        let spread = |c: Vec3| c.max_element() - c.min_element();
        assert!(spread(g.horizon) < spread(blue));
        let ground = g.radiance(Vec3::NEG_Y);
        assert!(ground.length() < g.horizon.length() * 0.5);
        assert!(
            ground.x / ground.z > g.horizon.x / g.horizon.z,
            "warmer: {ground}"
        );
        // Editing one colour of the gradient makes it a custom gradient.
        let custom = SkyGradient {
            horizon: Vec3::ONE,
            ..g
        };
        assert!(!custom.is_sky_color());
        assert!(SkyGradient::from_sky_color(Vec3::NAN, 1.0).top.is_finite());
    }

    #[test]
    fn sky_gradient_sanitizes_garbage() {
        let bad = SkyGradient {
            top: Vec3::new(f32::NAN, 0.0, 0.0),
            horizon: Vec3::new(-1.0, 2.0, 0.5),
            curve: 0.0,
            ground_curve: f32::INFINITY,
            energy: -3.0,
            ..SkyGradient::default()
        }
        .sanitized();
        let d = SkyGradient::default();
        assert_eq!(bad.top, d.top);
        assert_eq!(bad.horizon, Vec3::new(0.0, 2.0, 0.5));
        assert_eq!(bad.curve, 0.001);
        assert_eq!(bad.ground_curve, d.ground_curve);
        assert_eq!(bad.energy, 0.0);
        assert_eq!(d.sanitized(), d);
        assert!(
            bad.radiance(Vec3::new(0.3, 0.2, 0.1).normalize())
                .is_finite()
        );
    }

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
        let mut samplers = TextureSamplers::default();
        assert!(samplers.is_empty());
        let pixel = TextureSampling {
            filter: TextureFilter::Nearest,
            ..TextureSampling::default()
        };
        *samplers.slot_mut(3).unwrap() = Some(pixel);
        assert!(samplers.slot_mut(5).is_none());
        assert!(!samplers.is_empty());
        assert_eq!(samplers.slots(), [None, None, None, Some(pixel), None]);
        assert_eq!(samplers.occlusion, Some(pixel));
    }

    #[test]
    fn overrides_replace_parameters_and_keep_textures() {
        let base = Material {
            roughness: 0.9,
            metallic: 1.0,
            base_color_texture: Some("t/albedo.png".into()),
            metallic_roughness_texture: Some("t/mr.png".into()),
            emissive: Vec3::new(1.0, 0.5, 0.0),
            emissive_strength: 2.0,
            ..Material::default()
        };
        let o = MaterialOverrides {
            roughness: Some(0.25),
            emissive_strength: Some(5.0),
            uv_transform: Some(UvTransform {
                scale: Vec2::splat(4.0),
                ..UvTransform::default()
            }),
            ..MaterialOverrides::default()
        };
        assert_eq!(o.count(), 3);
        let mut m = base.clone();
        o.apply(&mut m);
        assert_eq!(m.roughness, 0.25);
        assert_eq!(m.metallic, 1.0, "not overridden");
        assert_eq!(m.emissive_strength, 5.0);
        assert_eq!(m.uv_transform.scale, Vec2::splat(4.0));
        assert_eq!(
            m.base_color_texture, base.base_color_texture,
            "textures kept"
        );
        assert_eq!(
            m.metallic_roughness_texture,
            base.metallic_roughness_texture
        );
        // Bad values are ignored or clamped.
        let bad = MaterialOverrides {
            roughness: Some(f32::NAN),
            metallic: Some(7.0),
            emissive: Some(Vec3::splat(f32::INFINITY)),
            emissive_strength: Some(-1.0),
            ..MaterialOverrides::default()
        };
        let mut m = base.clone();
        bad.apply(&mut m);
        assert_eq!(m.roughness, 0.9);
        assert_eq!(m.metallic, 1.0);
        assert_eq!(m.emissive, base.emissive);
        assert_eq!(m.emissive_strength, 0.0);
        assert!(MaterialOverrides::default().is_empty());
        // Old documents without the field and partial ones load.
        let o: MaterialOverrides = ron::from_str("(roughness: Some(0.5))").unwrap();
        assert_eq!(o.roughness, Some(0.5));
        assert_eq!(o.metallic, None);
    }

    #[test]
    fn layering_overrides_then_tints() {
        let base = Material {
            base_color: glam::Vec4::new(0.5, 0.5, 0.5, 1.0),
            emissive: Vec3::new(1.0, 0.0, 0.0),
            emissive_strength: 3.0,
            roughness: 0.8,
            normal_texture: Some("n.png".into()),
            ..Material::default()
        };
        let inline = Material {
            base_color: glam::Vec4::new(1.0, 0.5, 1.0, 1.0),
            emissive: Vec3::new(0.0, 1.0, 0.0),
            emissive_strength: 2.0,
            alpha_mode: crate::components::AlphaMode::Blend,
            roughness: 0.1, // ignored: only tint fields apply
            ..Material::default()
        };
        let o = MaterialOverrides {
            emissive_strength: Some(1.0),
            ..MaterialOverrides::default()
        };
        let m = layer_material(&base, &inline, &o);
        assert_eq!(m.base_color, glam::Vec4::new(0.5, 0.25, 0.5, 1.0));
        assert_eq!(
            m.emissive,
            Vec3::new(1.0, 2.0, 0.0),
            "override, then inline added"
        );
        assert_eq!(m.emissive_strength, 1.0);
        assert_eq!(m.roughness, 0.8);
        assert_eq!(m.alpha_mode, crate::components::AlphaMode::Blend);
        assert_eq!(m.normal_texture.as_deref(), Some("n.png"));
    }

    #[test]
    fn light_units_match_the_photographic_exposure() {
        // Exposure 0 EV (Ember units, multiplier 1) must equal physical units at EV100 15
        // with the standard saturation-based exposure 1 / (1.2 * 2^EV100).
        let photographic = 1.0 / (1.2 * 2f32.powf(REFERENCE_EV100));
        let lux = 100_000.0;
        let ember = intensity_from_physical(lux);
        assert!((ember - lux * photographic).abs() < 1e-5, "{ember}");
        assert!((physical_from_intensity(ember) - lux).abs() < 0.1);
        // The default sun is a bright summer sun.
        let sun = physical_from_intensity(crate::DirectionalLight::default().intensity);
        assert!((100_000.0..130_000.0).contains(&sun), "{sun}");
        assert_eq!(ev100_of_exposure(0.0), 15.0);
        assert_eq!(ev100_of_exposure(8.0), 7.0);
        assert_eq!(exposure_of_ev100(ev100_of_exposure(-2.5)), -2.5);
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
        assert!(a.enabled && a.max_ev100 > a.min_ev100);
        // Relative limits of older scenes become the same camera EV100 limits.
        let mut old: AutoExposureSettings =
            serde_json::from_str(r#"{"enabled":true,"min_ev":-5.0,"max_ev":5.0}"#).unwrap();
        assert!(old.migrate_legacy(2.0));
        assert_eq!((old.min_ev100, old.max_ev100), (8.0, 18.0));
        assert!(!old.migrate_legacy(2.0), "once");
        let saved = serde_json::to_value(old).unwrap();
        assert!(saved.get("min_ev").is_none() && saved.get("min_ev100").is_some());
        // A night's limits stay near its exposure.
        let night = AutoExposureSettings::default().around(2.0);
        assert_eq!((night.min_ev100, night.max_ev100), (11.0, 15.0));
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
    fn material_assets_carry_shaders_and_layering_merges_parameters() {
        let mut m = Material {
            shader: Some("builtin:dissolve".into()),
            ..Material::default()
        };
        m.shader_params
            .insert("amount".into(), glam::Vec4::new(0.25, 0.0, 0.0, 0.0));
        let text = material_to_ron(&m).unwrap();
        assert_eq!(parse_material(&text).unwrap(), m);
        let parsed = parse_material(
            "(shader: \"shaders/./water.wgsl\", shader_params: {\"speed\": (1.0, 2.0, 3.0, 4.0), \"bad name\": (1.0, 1.0, 1.0, 1.0)})",
        )
        .unwrap();
        assert_eq!(parsed.shader.as_deref(), Some("shaders/water.wgsl"));
        assert_eq!(parsed.shader_params.len(), 1, "invalid names are dropped");
        assert!(matches!(
            parse_material("(shader: \"../escape.wgsl\")"),
            Err(MaterialAssetError::BadShader(_))
        ));

        // The asset's shader with the entity's parameter values on top.
        let mut inline = Material::default();
        inline
            .shader_params
            .insert("amount".into(), glam::Vec4::splat(0.75));
        let layered = layer_material(&m, &inline, &MaterialOverrides::default());
        assert_eq!(layered.shader.as_deref(), Some("builtin:dissolve"));
        assert_eq!(layered.shader_params["amount"], glam::Vec4::splat(0.75));
        // Shader textures round-trip, are sanitized and the entity's win when layered.
        let mut textured = m.clone();
        textured
            .shader_textures
            .insert("detail".into(), "textures/rock.png".into());
        let text = material_to_ron(&textured).unwrap();
        assert_eq!(parse_material(&text).unwrap(), textured);
        assert!(
            !material_to_ron(&m).unwrap().contains("shader_textures"),
            "empty tables are not written"
        );
        let parsed = parse_material(
            "(shader_textures: {\"detail\": \"t/./a.png\", \"escape\": \"../b.png\"})",
        )
        .unwrap();
        assert_eq!(parsed.shader_textures.len(), 1);
        assert_eq!(parsed.shader_textures["detail"], "t/a.png");
        inline
            .shader_textures
            .insert("detail".into(), "textures/moss.png".into());
        let layered = layer_material(&textured, &inline, &MaterialOverrides::default());
        assert_eq!(layered.shader_textures["detail"], "textures/moss.png");
        // A base without a shader takes the entity's.
        inline.shader = Some("builtin:wind".into());
        let layered = layer_material(&Material::default(), &inline, &MaterialOverrides::default());
        assert_eq!(layered.shader.as_deref(), Some("builtin:wind"));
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
        // Without per-texture samplers nothing is written for them; with one it round-trips
        // and only that slot changes.
        assert!(!text.contains("texture_samplers"), "{text}");
        let mut own = m.clone();
        own.texture_samplers.normal = Some(TextureSampling {
            wrap_v: TextureWrap::Clamp,
            ..TextureSampling::default()
        });
        let text = material_to_ron(&own).unwrap();
        assert!(text.contains("texture_samplers"));
        assert_eq!(parse_material(&text).unwrap(), own);
        let slots = own.slot_samplings();
        assert_eq!(slots[0], m.sampling());
        assert_eq!(slots[2].filter, TextureFilter::Linear);
        assert_eq!(slots[2].wrap_v, TextureWrap::Clamp);
        let partial =
            parse_material("(texture_samplers: (emissive: Some((filter: Nearest))))").unwrap();
        assert_eq!(
            partial.texture_samplers.emissive,
            Some(TextureSampling {
                filter: TextureFilter::Nearest,
                ..TextureSampling::default()
            })
        );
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
