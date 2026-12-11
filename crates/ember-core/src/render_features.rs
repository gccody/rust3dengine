//! Scene-side data of the stylised and lens rendering features: stylised material shading,
//! camera depth of field, reflection probes, post-process volumes and color grading
//! presets/profiles.
//!
//! These live apart from `components.rs` because they are pure render data with their own
//! math (volume weights, grading blends) that is tested here, without a GPU. The runtime
//! maps them onto the renderer's types; the renderer itself never sees the ECS.
//!
//! * [`StylizedShading`] (on [`crate::components::Material`]) turns a PBR material into a
//!   toon material (banded light, hard highlight), adds a fresnel rim light and an
//!   inverted-hull outline.
//! * [`MaterialLayers`] (on [`crate::components::Material`]) adds a clearcoat (car paint,
//!   varnish), a sheen (velvet, cloth) and the dielectric's reflectance (specular strength
//!   and tint, index of refraction), glTF's `KHR_materials_clearcoat`, `_sheen`, `_specular`
//!   and `_ior`.
//! * [`DepthOfField`] (on [`crate::components::Camera`]) is a thin-lens blur.
//! * A [`ReflectionProbe`] entity captures its surroundings into a cubemap (when the scene
//!   loads, when the probe moves, or on request; [`ProbeUpdate`] adds recaptures when its
//!   contents change or all the time, a few cube faces per frame) and replaces the sky's
//!   reflections inside its box, optionally box projected so reflections line up with the
//!   room's walls.
//! * A [`PostProcessVolume`] entity overrides the color grading while the camera is inside
//!   its box (or everywhere, when global), fading in over a blend distance; overlapping
//!   volumes are applied in priority order. Gradings can be saved and loaded as
//!   `.grading.ron` profiles and started from built-in [`GradingPreset`]s.

use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};

use crate::lookdev::ColorGradingSettings;

/// File suffix of saved color grading profiles.
pub const GRADING_PROFILE_EXTENSION: &str = ".grading.ron";
/// Largest number of toon bands.
pub const MAX_TOON_BANDS: u32 = 16;
/// Largest outline width in pixels.
pub const MAX_OUTLINE_WIDTH: f32 = 32.0;
/// Reflection probe capture resolutions (cube face edge in texels).
pub const PROBE_RESOLUTIONS: [u32; 5] = [32, 64, 128, 256, 512];
/// Largest extent of a probe or volume box (world units).
pub const MAX_VOLUME_SIZE: f32 = 100_000.0;

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

fn finite_vec(v: Vec3, fallback: Vec3) -> Vec3 {
    if v.is_finite() { v } else { fallback }
}

/// Stylised (non-photorealistic) shading options of a material. The default is plain PBR.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StylizedShading {
    /// Toon shading: the number of lit bands of the light ramp (`0` = PBR shading).
    pub toon_bands: u32,
    /// Softness of the band edges (0 hard … 1 smooth).
    pub band_smoothness: f32,
    /// Strength of the hard toon highlight (0 = none).
    pub toon_specular: f32,
    /// Rim (fresnel) light color.
    pub rim_color: Vec3,
    /// Rim light strength (0 = off).
    pub rim_strength: f32,
    /// Rim falloff: higher values keep the rim closer to the silhouette.
    pub rim_power: f32,
    /// Outline width in pixels (0 = no outline): an inverted hull on closed opaque
    /// meshes, a screen-space outline on open meshes and masked or blended materials.
    pub outline_width: f32,
    /// Outline color.
    pub outline_color: Vec3,
}

impl Default for StylizedShading {
    fn default() -> Self {
        Self {
            toon_bands: 0,
            band_smoothness: 0.05,
            toon_specular: 0.0,
            rim_color: Vec3::ONE,
            rim_strength: 0.0,
            rim_power: 3.0,
            outline_width: 0.0,
            outline_color: Vec3::ZERO,
        }
    }
}

impl StylizedShading {
    /// A copy with every value finite and inside its range.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            toon_bands: self.toon_bands.min(MAX_TOON_BANDS),
            band_smoothness: finite_or(self.band_smoothness, 0.05).clamp(0.0, 1.0),
            toon_specular: finite_or(self.toon_specular, 0.0).clamp(0.0, 16.0),
            rim_color: finite_vec(self.rim_color, Vec3::ONE).clamp(Vec3::ZERO, Vec3::splat(64.0)),
            rim_strength: finite_or(self.rim_strength, 0.0).clamp(0.0, 64.0),
            rim_power: finite_or(self.rim_power, 3.0).clamp(0.1, 64.0),
            outline_width: finite_or(self.outline_width, 0.0).clamp(0.0, MAX_OUTLINE_WIDTH),
            outline_color: finite_vec(self.outline_color, Vec3::ZERO)
                .clamp(Vec3::ZERO, Vec3::splat(64.0)),
        }
    }

    /// Whether anything differs from plain PBR shading.
    #[must_use]
    pub fn is_active(&self) -> bool {
        let s = self.sanitized();
        s.toon_bands > 0 || s.rim_strength > 0.0 || s.outline_width > 0.0
    }
}

/// Clearcoat, sheen and specular layers of a material: glTF's `KHR_materials_clearcoat`,
/// `KHR_materials_sheen`, `KHR_materials_specular` and `KHR_materials_ior` (their factors;
/// the extensions' textures are not read). The default is the core glTF material: no coat,
/// no sheen, a dielectric that reflects 4 % head-on (index of refraction 1.5).
///
/// * The **clearcoat** is a thin glossy dielectric layer on top of the material (car paint,
///   lacquered wood, varnish): a second, sharper highlight and reflection that darkens what
///   is under it where it reflects.
/// * **Sheen** is the soft glow of fibres at grazing angles (velvet, cloth, dust).
/// * **Specular** scales (and tints) the reflection of non-metals, and the **IOR** sets
///   how strong it is head-on (1.5: 4 %, water 1.33: 2 %, diamond 2.4: 17 %).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaterialLayers {
    /// Clearcoat strength (0 = none, 1 = a full coat).
    pub clearcoat: f32,
    /// Perceptual roughness of the clearcoat (0 mirror … 1 rough).
    pub clearcoat_roughness: f32,
    /// Linear sheen color (black = no sheen).
    pub sheen_color: Vec3,
    /// Perceptual roughness of the sheen (low: a thin rim at grazing angles, high: broad).
    pub sheen_roughness: f32,
    /// Strength of a non-metal's reflection (0 = none, 1 = as its IOR says).
    pub specular: f32,
    /// Linear tint of a non-metal's head-on reflection.
    pub specular_color: Vec3,
    /// Index of refraction of a non-metal (1–5; 1.5 is typical).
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
            ior: DEFAULT_IOR,
        }
    }
}

/// glTF's default index of refraction (4 % reflectance head-on).
pub const DEFAULT_IOR: f32 = 1.5;

impl MaterialLayers {
    /// A copy with every value finite and inside its range.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            clearcoat: finite_or(self.clearcoat, 0.0).clamp(0.0, 1.0),
            clearcoat_roughness: finite_or(self.clearcoat_roughness, 0.0).clamp(0.0, 1.0),
            sheen_color: finite_vec(self.sheen_color, Vec3::ZERO).clamp(Vec3::ZERO, Vec3::ONE),
            sheen_roughness: finite_or(self.sheen_roughness, 0.0).clamp(0.0, 1.0),
            specular: finite_or(self.specular, 1.0).clamp(0.0, 1.0),
            specular_color: finite_vec(self.specular_color, Vec3::ONE)
                .clamp(Vec3::ZERO, Vec3::splat(10.0)),
            ior: finite_or(self.ior, DEFAULT_IOR).clamp(1.0, 5.0),
        }
    }

    /// Whether this is the plain glTF material (what scenes and materials leave unwritten).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Depth-of-field sample count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DofQuality {
    /// 16 samples per pixel.
    Low,
    /// 32 samples per pixel.
    #[default]
    Medium,
    /// 64 samples per pixel.
    High,
}

impl DofQuality {
    /// Every quality level, lowest first.
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }
}

/// Thin-lens depth of field of a camera: points away from the focus distance blur, more
/// with a wider aperture (smaller f-number). The lens model takes world units as metres;
/// with the defaults and a 60° field of view the blur stays under half a pixel, so focus
/// closer, open the aperture or narrow the view for a visible effect.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DepthOfField {
    /// Blur the image outside the focus plane.
    pub enabled: bool,
    /// Distance from the camera that is in perfect focus (world units, taken as metres).
    pub focus_distance: f32,
    /// Aperture as an f-number (1.4 strong blur … 22 nearly none).
    pub f_stop: f32,
    /// Largest blur radius in pixels at 1080 lines (scales with the view height).
    pub max_blur: f32,
    /// Samples per pixel.
    pub quality: DofQuality,
}

impl Default for DepthOfField {
    fn default() -> Self {
        Self {
            enabled: false,
            focus_distance: 10.0,
            f_stop: 2.8,
            max_blur: 12.0,
            quality: DofQuality::Medium,
        }
    }
}

/// When a reflection probe is captured again, beyond its first capture, a move or resize,
/// and *Bake Reflection Probes* (which every mode does).
///
/// The dynamic modes refresh a probe a few cube faces per frame
/// ([`ReflectionProbe::faces_per_frame`]); the probe shows its previous capture until all
/// six faces of a refresh are done. All dynamic probes of a view share a budget of faces
/// per frame ([`ReflectionProbeSettings::face_budget`], six by default: one capture's
/// worth), served in turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProbeUpdate {
    /// No other recaptures: the cheapest, for surroundings that do not change.
    #[default]
    Static,
    /// Recaptured when something it would show changes: a mesh or a point, spot or area
    /// light inside its box (grown by the blend distance) moves, changes, appears or
    /// disappears, a directional light changes, or any entity is despawned. Changes
    /// outside the box are not seen; use [`Self::Realtime`] for those.
    OnChange,
    /// Recaptured all the time: a refresh starts as soon as the last one is done.
    Realtime,
}

impl ProbeUpdate {
    /// Every mode, in menu order.
    pub const ALL: [Self; 3] = [Self::Static, Self::OnChange, Self::Realtime];

    /// Display label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Static => "Static",
            Self::OnChange => "On Change",
            Self::Realtime => "Realtime",
        }
    }
}

/// A reflection probe: captures the scene around the entity into a cubemap and uses it,
/// instead of the sky, for the reflections and ambient light of surfaces inside its box.
///
/// The box is centred on the entity and follows its rotation and scale. The capture is
/// taken from the entity's position when the scene loads, when the probe moves or its
/// resolution changes, and when the editor's *Bake Reflection Probes* runs (after editing
/// the surroundings); [`Self::update`] adds recaptures when its contents change or all the
/// time.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReflectionProbe {
    /// Full size of the influence box in local units.
    pub size: Vec3,
    /// Parallax-correct reflections against the box (right for rooms whose walls match the
    /// box); off treats the captured surroundings as infinitely far away (open areas).
    pub box_projection: bool,
    /// Distance inside the box over which the probe fades in (0 = hard edge).
    pub blend_distance: f32,
    /// Brightness multiplier of the captured light.
    pub intensity: f32,
    /// Cube face resolution of the capture (see [`PROBE_RESOLUTIONS`]).
    pub resolution: u32,
    /// Overlapping probes: higher priority wins (then the smaller box).
    pub priority: i32,
    /// When the probe is captured again (see [`ProbeUpdate`]).
    pub update: ProbeUpdate,
    /// Cube faces a dynamic refresh renders per frame (1–6, see
    /// [`Self::faces_per_frame_clamped`]): 1 spreads a refresh over six frames, 6 refreshes
    /// within one frame.
    pub faces_per_frame: u32,
}

impl Default for ReflectionProbe {
    fn default() -> Self {
        Self {
            size: Vec3::splat(10.0),
            box_projection: true,
            blend_distance: 1.0,
            intensity: 1.0,
            resolution: 128,
            priority: 0,
            update: ProbeUpdate::Static,
            faces_per_frame: 1,
        }
    }
}

impl ReflectionProbe {
    /// The box size with non-finite or negative components replaced, clamped to
    /// `0.01..=MAX_VOLUME_SIZE`.
    #[must_use]
    pub fn size_clamped(&self) -> Vec3 {
        clamp_size(self.size)
    }

    /// The resolution rounded to the nearest supported one.
    #[must_use]
    pub fn resolution_clamped(&self) -> u32 {
        nearest_resolution(self.resolution)
    }

    /// Faces per frame of a dynamic refresh, clamped to `1..=6`.
    #[must_use]
    pub fn faces_per_frame_clamped(&self) -> u32 {
        self.faces_per_frame.clamp(1, 6)
    }
}

/// Per component: non-finite → 10, negative → its magnitude, clamped to
/// `0.01..=MAX_VOLUME_SIZE`.
fn clamp_size(size: Vec3) -> Vec3 {
    Vec3::from_array(size.to_array().map(|c| finite_or(c, 10.0)))
        .abs()
        .clamp(Vec3::splat(0.01), Vec3::splat(MAX_VOLUME_SIZE))
}

/// The supported probe resolution closest to `resolution`.
#[must_use]
pub fn nearest_resolution(resolution: u32) -> u32 {
    PROBE_RESOLUTIONS
        .iter()
        .copied()
        .min_by_key(|r| r.abs_diff(resolution))
        .unwrap_or(128)
}

/// Most reflection probes a frame can shade ([`ReflectionProbeSettings::max_per_frame`]).
pub const MAX_FRAME_PROBES: u32 = 8;
/// Largest [`ReflectionProbeSettings::face_budget`] (four captures' worth).
pub const MAX_PROBE_FACE_BUDGET: u32 = 24;

/// Scene-wide budgets of the reflection probes: how many a frame shades, and how much of
/// a frame their dynamic refreshes ([`ProbeUpdate`]) may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct ReflectionProbeSettings {
    /// Probes shaded per frame (`1..=`[`MAX_FRAME_PROBES`]): the most relevant visible
    /// ones (priority, then distance from the camera, then size). More lets more
    /// overlapping or nearby probes blend; each costs the lit pixels inside its box a
    /// cubemap lookup and the GPU about 1.1 MB.
    pub max_per_frame: u32,
    /// Cube faces the dynamic probes of a live view render per frame together
    /// (`0..=`[`MAX_PROBE_FACE_BUDGET`]; six is one whole capture), served in turn. Each
    /// face costs about a sixth of a capture; 0 pauses the dynamic refreshes (screenshots
    /// still refresh due probes whole).
    pub face_budget: u32,
}

impl Default for ReflectionProbeSettings {
    fn default() -> Self {
        Self {
            max_per_frame: 4,
            face_budget: 6,
        }
    }
}

impl ReflectionProbeSettings {
    /// [`Self::max_per_frame`] clamped to `1..=`[`MAX_FRAME_PROBES`].
    #[must_use]
    pub fn max_per_frame_clamped(&self) -> u32 {
        self.max_per_frame.clamp(1, MAX_FRAME_PROBES)
    }

    /// [`Self::face_budget`] clamped to `0..=`[`MAX_PROBE_FACE_BUDGET`].
    #[must_use]
    pub fn face_budget_clamped(&self) -> u32 {
        self.face_budget.min(MAX_PROBE_FACE_BUDGET)
    }
}

/// One field of [`ColorGradingSettings`] (see [`GradingOverrides`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GradingField {
    /// `exposure_compensation`.
    ExposureCompensation,
    /// `temperature`.
    Temperature,
    /// `tint`.
    Tint,
    /// `contrast`.
    Contrast,
    /// `saturation`.
    Saturation,
    /// `lift`.
    Lift,
    /// `gamma`.
    Gamma,
    /// `gain`.
    Gain,
    /// `lut_strength`.
    LutStrength,
    /// `vignette_intensity`.
    VignetteIntensity,
    /// `vignette_smoothness`.
    VignetteSmoothness,
    /// `chromatic_aberration`.
    ChromaticAberration,
    /// `grain_intensity`.
    GrainIntensity,
}

impl GradingField {
    /// Every field, in inspector order.
    pub const ALL: [Self; 13] = [
        Self::ExposureCompensation,
        Self::Temperature,
        Self::Tint,
        Self::Contrast,
        Self::Saturation,
        Self::Lift,
        Self::Gamma,
        Self::Gain,
        Self::LutStrength,
        Self::VignetteIntensity,
        Self::VignetteSmoothness,
        Self::ChromaticAberration,
        Self::GrainIntensity,
    ];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::ExposureCompensation => "Exposure",
            Self::Temperature => "Temperature",
            Self::Tint => "Tint",
            Self::Contrast => "Contrast",
            Self::Saturation => "Saturation",
            Self::Lift => "Lift",
            Self::Gamma => "Gamma",
            Self::Gain => "Gain",
            Self::LutStrength => "LUT strength",
            Self::VignetteIntensity => "Vignette",
            Self::VignetteSmoothness => "Vignette softness",
            Self::ChromaticAberration => "Chromatic aberration",
            Self::GrainIntensity => "Film grain",
        }
    }

    /// The serialized field name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::ExposureCompensation => "exposure_compensation",
            Self::Temperature => "temperature",
            Self::Tint => "tint",
            Self::Contrast => "contrast",
            Self::Saturation => "saturation",
            Self::Lift => "lift",
            Self::Gamma => "gamma",
            Self::Gain => "gain",
            Self::LutStrength => "lut_strength",
            Self::VignetteIntensity => "vignette_intensity",
            Self::VignetteSmoothness => "vignette_smoothness",
            Self::ChromaticAberration => "chromatic_aberration",
            Self::GrainIntensity => "grain_intensity",
        }
    }
}

/// Which grading fields a post-process volume overrides. Like the per-property override
/// checkboxes of Unity and Unreal volumes: a volume blends only the fields it overrides
/// and leaves the others to the scene (and to lower-priority volumes), so a local
/// vignette-only volume layers on top of the base look instead of resetting it. Every
/// field defaults to `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GradingOverrides {
    /// Blend `exposure_compensation`.
    pub exposure_compensation: bool,
    /// Blend `temperature`.
    pub temperature: bool,
    /// Blend `tint`.
    pub tint: bool,
    /// Blend `contrast`.
    pub contrast: bool,
    /// Blend `saturation`.
    pub saturation: bool,
    /// Blend `lift`.
    pub lift: bool,
    /// Blend `gamma`.
    pub gamma: bool,
    /// Blend `gain`.
    pub gain: bool,
    /// Blend `lut_strength`.
    pub lut_strength: bool,
    /// Blend `vignette_intensity`.
    pub vignette_intensity: bool,
    /// Blend `vignette_smoothness`.
    pub vignette_smoothness: bool,
    /// Blend `chromatic_aberration`.
    pub chromatic_aberration: bool,
    /// Blend `grain_intensity`.
    pub grain_intensity: bool,
}

impl GradingOverrides {
    /// Every field overridden (a complete look, e.g. a preset or a profile).
    #[must_use]
    pub const fn all() -> Self {
        Self {
            exposure_compensation: true,
            temperature: true,
            tint: true,
            contrast: true,
            saturation: true,
            lift: true,
            gamma: true,
            gain: true,
            lut_strength: true,
            vignette_intensity: true,
            vignette_smoothness: true,
            chromatic_aberration: true,
            grain_intensity: true,
        }
    }

    /// Whether any field is overridden.
    #[must_use]
    pub fn any(&self) -> bool {
        self.exposure_compensation
            || self.temperature
            || self.tint
            || self.contrast
            || self.saturation
            || self.lift
            || self.gamma
            || self.gain
            || self.lut_strength
            || self.vignette_intensity
            || self.vignette_smoothness
            || self.chromatic_aberration
            || self.grain_intensity
    }

    /// Whether `field` is overridden.
    #[must_use]
    pub fn get(&self, field: GradingField) -> bool {
        match field {
            GradingField::ExposureCompensation => self.exposure_compensation,
            GradingField::Temperature => self.temperature,
            GradingField::Tint => self.tint,
            GradingField::Contrast => self.contrast,
            GradingField::Saturation => self.saturation,
            GradingField::Lift => self.lift,
            GradingField::Gamma => self.gamma,
            GradingField::Gain => self.gain,
            GradingField::LutStrength => self.lut_strength,
            GradingField::VignetteIntensity => self.vignette_intensity,
            GradingField::VignetteSmoothness => self.vignette_smoothness,
            GradingField::ChromaticAberration => self.chromatic_aberration,
            GradingField::GrainIntensity => self.grain_intensity,
        }
    }

    /// Sets whether `field` is overridden.
    pub fn set(&mut self, field: GradingField, on: bool) {
        *match field {
            GradingField::ExposureCompensation => &mut self.exposure_compensation,
            GradingField::Temperature => &mut self.temperature,
            GradingField::Tint => &mut self.tint,
            GradingField::Contrast => &mut self.contrast,
            GradingField::Saturation => &mut self.saturation,
            GradingField::Lift => &mut self.lift,
            GradingField::Gamma => &mut self.gamma,
            GradingField::Gain => &mut self.gain,
            GradingField::LutStrength => &mut self.lut_strength,
            GradingField::VignetteIntensity => &mut self.vignette_intensity,
            GradingField::VignetteSmoothness => &mut self.vignette_smoothness,
            GradingField::ChromaticAberration => &mut self.chromatic_aberration,
            GradingField::GrainIntensity => &mut self.grain_intensity,
        } = on;
    }

    /// The fields in which `a` and `b` differ.
    #[must_use]
    pub fn changed(a: &ColorGradingSettings, b: &ColorGradingSettings) -> Self {
        Self {
            exposure_compensation: a.exposure_compensation != b.exposure_compensation,
            temperature: a.temperature != b.temperature,
            tint: a.tint != b.tint,
            contrast: a.contrast != b.contrast,
            saturation: a.saturation != b.saturation,
            lift: a.lift != b.lift,
            gamma: a.gamma != b.gamma,
            gain: a.gain != b.gain,
            lut_strength: a.lut_strength != b.lut_strength,
            vignette_intensity: a.vignette_intensity != b.vignette_intensity,
            vignette_smoothness: a.vignette_smoothness != b.vignette_smoothness,
            chromatic_aberration: a.chromatic_aberration != b.chromatic_aberration,
            grain_intensity: a.grain_intensity != b.grain_intensity,
        }
    }

    /// `self` with every field of `other` added.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let mut out = self;
        for field in GradingField::ALL {
            if other.get(field) {
                out.set(field, true);
            }
        }
        out
    }
}

/// Like [`lerp_grading`], but only the fields in `overrides` move towards `b`; the others
/// keep `a`'s values.
#[must_use]
pub fn lerp_grading_masked(
    a: &ColorGradingSettings,
    b: &ColorGradingSettings,
    t: f32,
    overrides: &GradingOverrides,
) -> ColorGradingSettings {
    let blended = lerp_grading(a, b, t);
    ColorGradingSettings {
        exposure_compensation: if overrides.exposure_compensation {
            blended.exposure_compensation
        } else {
            a.exposure_compensation
        },
        temperature: if overrides.temperature {
            blended.temperature
        } else {
            a.temperature
        },
        tint: if overrides.tint { blended.tint } else { a.tint },
        contrast: if overrides.contrast {
            blended.contrast
        } else {
            a.contrast
        },
        saturation: if overrides.saturation {
            blended.saturation
        } else {
            a.saturation
        },
        lift: if overrides.lift { blended.lift } else { a.lift },
        gamma: if overrides.gamma {
            blended.gamma
        } else {
            a.gamma
        },
        gain: if overrides.gain { blended.gain } else { a.gain },
        lut_strength: if overrides.lut_strength {
            blended.lut_strength
        } else {
            a.lut_strength
        },
        vignette_intensity: if overrides.vignette_intensity {
            blended.vignette_intensity
        } else {
            a.vignette_intensity
        },
        vignette_smoothness: if overrides.vignette_smoothness {
            blended.vignette_smoothness
        } else {
            a.vignette_smoothness
        },
        chromatic_aberration: if overrides.chromatic_aberration {
            blended.chromatic_aberration
        } else {
            a.chromatic_aberration
        },
        grain_intensity: if overrides.grain_intensity {
            blended.grain_intensity
        } else {
            a.grain_intensity
        },
    }
}

/// A post-process volume: overrides color grading fields while the camera is inside its
/// box (or everywhere when `global`). Volumes are applied in ascending priority (ties by
/// entity id) on top of the scene's grading, each blending the fields it `overrides`
/// towards its own grading by `weight` times its influence: 1 inside the box, fading to 0
/// over `blend_distance` outside it. Fields it does not override keep the value from the
/// scene and the volumes below it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostProcessVolume {
    /// Applies everywhere, ignoring the box.
    pub global: bool,
    /// Full size of the box in local units (centred on the entity).
    pub size: Vec3,
    /// Distance outside the box over which the volume fades out.
    pub blend_distance: f32,
    /// Application order: higher priorities are applied later (on top).
    pub priority: i32,
    /// Strength of the volume (0–1).
    pub weight: f32,
    /// The grading this volume blends towards (only its overridden fields matter).
    pub grading: ColorGradingSettings,
    /// The grading fields this volume overrides (none by default).
    pub overrides: GradingOverrides,
}

impl Default for PostProcessVolume {
    fn default() -> Self {
        Self {
            global: false,
            size: Vec3::splat(10.0),
            blend_distance: 2.0,
            priority: 0,
            weight: 1.0,
            grading: ColorGradingSettings::default(),
            overrides: GradingOverrides::default(),
        }
    }
}

impl PostProcessVolume {
    /// The box size with every component finite, positive and bounded.
    #[must_use]
    pub fn size_clamped(&self) -> Vec3 {
        clamp_size(self.size)
    }

    /// Influence of the volume at `point` given the entity's world matrix: `weight` inside
    /// the box, fading linearly to 0 at `blend_distance` (world units) outside it.
    #[must_use]
    pub fn influence(&self, world: &Mat4, point: Vec3) -> f32 {
        let weight = finite_or(self.weight, 0.0).clamp(0.0, 1.0);
        if self.global {
            return weight;
        }
        if !world.is_finite() || !point.is_finite() || world.determinant().abs() < 1e-12 {
            return 0.0;
        }
        let half = clamp_size(self.size) * 0.5;
        let local = world.inverse().transform_point3(point);
        let closest = local.clamp(-half, half);
        let distance = world.transform_point3(closest).distance(point);
        let blend = finite_or(self.blend_distance, 0.0).clamp(0.0, MAX_VOLUME_SIZE);
        if distance <= 1e-6 {
            weight
        } else if blend <= 1e-6 {
            0.0
        } else {
            weight * (1.0 - distance / blend).clamp(0.0, 1.0)
        }
    }
}

/// Blends `base` through `volumes` (`(priority, entity order key, volume, world matrix)`
/// in any order) as seen from `point`, each volume moving only the fields it overrides.
/// Returns `None` when no volume with an override has influence there.
#[must_use]
pub fn resolve_post_volumes(
    base: &ColorGradingSettings,
    volumes: &[(i32, u64, PostProcessVolume, Mat4)],
    point: Vec3,
) -> Option<ColorGradingSettings> {
    let mut order: Vec<&(i32, u64, PostProcessVolume, Mat4)> = volumes.iter().collect();
    order.sort_by_key(|(priority, key, _, _)| (*priority, *key));
    let mut result = *base;
    let mut touched = false;
    for (_, _, volume, world) in order {
        if !volume.overrides.any() {
            continue;
        }
        let t = volume.influence(world, point);
        if t > 0.0 {
            result = lerp_grading_masked(&result, &volume.grading, t, &volume.overrides);
            touched = true;
        }
    }
    touched.then_some(result)
}

/// Component-wise linear blend of two gradings (`t` clamped to 0–1, non-finite values of
/// either side fall back to the other side).
#[must_use]
pub fn lerp_grading(
    a: &ColorGradingSettings,
    b: &ColorGradingSettings,
    t: f32,
) -> ColorGradingSettings {
    let t = finite_or(t, 0.0).clamp(0.0, 1.0);
    let f = |x: f32, y: f32| {
        let (x, y) = (finite_or(x, y), finite_or(y, x));
        x + (y - x) * t
    };
    let v = |x: Vec3, y: Vec3| Vec3::new(f(x.x, y.x), f(x.y, y.y), f(x.z, y.z));
    ColorGradingSettings {
        exposure_compensation: f(a.exposure_compensation, b.exposure_compensation),
        temperature: f(a.temperature, b.temperature),
        tint: f(a.tint, b.tint),
        contrast: f(a.contrast, b.contrast),
        saturation: f(a.saturation, b.saturation),
        lift: v(a.lift, b.lift),
        gamma: v(a.gamma, b.gamma),
        gain: v(a.gain, b.gain),
        lut_strength: f(a.lut_strength, b.lut_strength),
        vignette_intensity: f(a.vignette_intensity, b.vignette_intensity),
        vignette_smoothness: f(a.vignette_smoothness, b.vignette_smoothness),
        chromatic_aberration: f(a.chromatic_aberration, b.chromatic_aberration),
        grain_intensity: f(a.grain_intensity, b.grain_intensity),
    }
}

/// Built-in color grading looks, a starting point for scenes, cameras and volumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GradingPreset {
    /// No grading.
    Neutral,
    /// Golden-hour warmth.
    Warm,
    /// Cold, blue night or overcast look.
    Cool,
    /// High-contrast black and white.
    Noir,
    /// Saturated, punchy colors.
    Vibrant,
    /// Desaturated, contrasty bleach bypass.
    BleachBypass,
    /// Teal shadows, warm highlights, soft vignette.
    Cinematic,
    /// Faded, warm, grainy film.
    Vintage,
}

impl GradingPreset {
    /// Every preset.
    pub const ALL: [Self; 8] = [
        Self::Neutral,
        Self::Warm,
        Self::Cool,
        Self::Noir,
        Self::Vibrant,
        Self::BleachBypass,
        Self::Cinematic,
        Self::Vintage,
    ];

    /// Display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Neutral => "Neutral",
            Self::Warm => "Warm",
            Self::Cool => "Cool",
            Self::Noir => "Noir",
            Self::Vibrant => "Vibrant",
            Self::BleachBypass => "Bleach bypass",
            Self::Cinematic => "Cinematic",
            Self::Vintage => "Vintage",
        }
    }

    /// The preset with the given (case-insensitive) label or variant name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let key: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        Self::ALL.into_iter().find(|p| {
            p.label()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase()
                == key
        })
    }

    /// The grading of this preset.
    #[must_use]
    pub fn grading(self) -> ColorGradingSettings {
        let neutral = ColorGradingSettings::default();
        match self {
            Self::Neutral => neutral,
            Self::Warm => ColorGradingSettings {
                temperature: 30.0,
                tint: 5.0,
                saturation: 1.1,
                gain: Vec3::new(1.04, 1.0, 0.94),
                vignette_intensity: 0.15,
                ..neutral
            },
            Self::Cool => ColorGradingSettings {
                temperature: -30.0,
                saturation: 0.9,
                lift: Vec3::new(0.0, 0.01, 0.03),
                gain: Vec3::new(0.94, 0.98, 1.05),
                ..neutral
            },
            Self::Noir => ColorGradingSettings {
                saturation: 0.0,
                contrast: 1.35,
                vignette_intensity: 0.45,
                vignette_smoothness: 0.6,
                grain_intensity: 0.12,
                ..neutral
            },
            Self::Vibrant => ColorGradingSettings {
                saturation: 1.35,
                contrast: 1.1,
                ..neutral
            },
            Self::BleachBypass => ColorGradingSettings {
                saturation: 0.45,
                contrast: 1.3,
                gain: Vec3::splat(1.05),
                ..neutral
            },
            Self::Cinematic => ColorGradingSettings {
                contrast: 1.12,
                saturation: 0.95,
                lift: Vec3::new(-0.01, 0.015, 0.03),
                gain: Vec3::new(1.05, 1.0, 0.93),
                vignette_intensity: 0.25,
                vignette_smoothness: 0.55,
                ..neutral
            },
            Self::Vintage => ColorGradingSettings {
                temperature: 15.0,
                contrast: 0.88,
                saturation: 0.75,
                lift: Vec3::new(0.05, 0.04, 0.02),
                gain: Vec3::new(1.0, 0.97, 0.9),
                vignette_intensity: 0.3,
                grain_intensity: 0.2,
                ..neutral
            },
        }
    }
}

/// Errors of grading profile files.
#[derive(Debug, thiserror::Error)]
pub enum GradingProfileError {
    /// The file could not be read or written.
    #[error("grading profile I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The file is not a valid grading profile.
    #[error("invalid grading profile: {0}")]
    Parse(String),
    /// The text is larger than [`MAX_GRADING_PROFILE_BYTES`].
    #[error("grading profile is too large")]
    TooLarge,
}

/// Largest grading profile accepted.
pub const MAX_GRADING_PROFILE_BYTES: usize = 64 * 1024;

/// Serializes a grading into profile text (RON).
pub fn grading_profile_to_string(
    grading: &ColorGradingSettings,
) -> Result<String, GradingProfileError> {
    ron::ser::to_string_pretty(grading, ron::ser::PrettyConfig::default())
        .map_err(|e| GradingProfileError::Parse(e.to_string()))
}

/// Parses profile text (missing fields take their neutral defaults).
pub fn grading_profile_from_str(text: &str) -> Result<ColorGradingSettings, GradingProfileError> {
    if text.len() > MAX_GRADING_PROFILE_BYTES {
        return Err(GradingProfileError::TooLarge);
    }
    ron::from_str(text).map_err(|e| GradingProfileError::Parse(e.to_string()))
}

/// Writes a grading profile atomically.
pub fn save_grading_profile(
    path: &std::path::Path,
    grading: &ColorGradingSettings,
) -> Result<(), GradingProfileError> {
    let text = grading_profile_to_string(grading)?;
    crate::fsutil::atomic_write(path, text.as_bytes())?;
    Ok(())
}

/// Whether `path` names a grading profile (by its suffix).
#[must_use]
pub fn is_grading_profile(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(GRADING_PROFILE_EXTENSION) && lower.len() > GRADING_PROFILE_EXTENSION.len()
}

#[cfg(test)]
mod tests {
    use glam::Quat;

    use super::*;

    #[test]
    fn material_layers_are_sanitized_and_only_written_when_set() {
        let bad = MaterialLayers {
            clearcoat: 3.0,
            clearcoat_roughness: f32::NAN,
            sheen_color: Vec3::splat(-1.0),
            sheen_roughness: f32::INFINITY,
            specular: -2.0,
            specular_color: Vec3::NAN,
            ior: 0.2,
        }
        .sanitized();
        assert_eq!(bad.clearcoat, 1.0);
        assert_eq!(bad.clearcoat_roughness, 0.0);
        assert_eq!(bad.sheen_color, Vec3::ZERO);
        assert_eq!(bad.sheen_roughness, 0.0);
        assert_eq!(bad.specular, 0.0);
        assert_eq!(bad.specular_color, Vec3::ONE);
        assert_eq!(bad.ior, 1.0);

        // Materials without layers keep their files; older files load with none.
        let plain = crate::components::Material::default();
        let text = ron::to_string(&plain).unwrap();
        assert!(!text.contains("layers"), "{text}");
        let back: crate::components::Material = ron::from_str(&text).unwrap();
        assert!(back.layers.is_default());
        let coated = crate::components::Material {
            layers: MaterialLayers {
                clearcoat: 1.0,
                ..MaterialLayers::default()
            },
            ..plain
        };
        let text = ron::to_string(&coated).unwrap();
        assert!(text.contains("clearcoat"), "{text}");
        let back: crate::components::Material = ron::from_str(&text).unwrap();
        assert_eq!(back.layers.clearcoat, 1.0);
        // A partial layers block fills the rest with defaults.
        let partial: MaterialLayers = ron::from_str("(sheen_color: (1.0, 0.0, 0.0))").unwrap();
        assert_eq!(partial.ior, DEFAULT_IOR);
        assert_eq!(partial.sheen_color, Vec3::X);
    }

    #[test]
    fn stylized_shading_is_sanitized() {
        let s = StylizedShading {
            toon_bands: 500,
            band_smoothness: f32::NAN,
            rim_color: Vec3::new(f32::INFINITY, -1.0, 2.0),
            rim_power: -3.0,
            outline_width: 1e9,
            ..StylizedShading::default()
        }
        .sanitized();
        assert_eq!(s.toon_bands, MAX_TOON_BANDS);
        assert_eq!(s.band_smoothness, 0.05);
        assert_eq!(
            s.rim_color,
            Vec3::ONE,
            "a non-finite color falls back whole"
        );
        assert_eq!(s.rim_power, 0.1);
        assert_eq!(s.outline_width, MAX_OUTLINE_WIDTH);
        assert!(!StylizedShading::default().is_active());
        assert!(
            StylizedShading {
                outline_width: 2.0,
                ..StylizedShading::default()
            }
            .is_active()
        );
    }

    #[test]
    fn components_round_trip_and_default_missing_fields() {
        let probe: ReflectionProbe = ron::from_str("(resolution: 64)").unwrap();
        assert_eq!(probe.resolution, 64);
        assert_eq!(probe.size, Vec3::splat(10.0));
        let volume: PostProcessVolume = ron::from_str("(global: true)").unwrap();
        assert!(volume.global);
        assert_eq!(volume.weight, 1.0);
        let dof: DepthOfField = ron::from_str("(enabled: true, quality: High)").unwrap();
        assert!(dof.enabled && dof.quality == DofQuality::High);
        let text = ron::to_string(&StylizedShading::default()).unwrap();
        assert_eq!(
            ron::from_str::<StylizedShading>(&text).unwrap(),
            StylizedShading::default()
        );
    }

    #[test]
    fn probe_resolutions_snap() {
        assert_eq!(nearest_resolution(0), 32);
        assert_eq!(nearest_resolution(100), 128);
        assert_eq!(nearest_resolution(9999), 512);
        let p = ReflectionProbe {
            size: Vec3::new(f32::NAN, -4.0, 0.0),
            ..ReflectionProbe::default()
        };
        assert_eq!(p.size_clamped(), Vec3::new(10.0, 4.0, 0.01));
    }

    #[test]
    fn probe_update_modes_default_to_static_and_clamp_their_faces() {
        // Scenes written before the update modes load as static probes.
        let old: ReflectionProbe =
            ron::from_str("(size: (4.0, 3.0, 4.0), resolution: 64)").unwrap();
        assert_eq!(old.update, ProbeUpdate::Static);
        assert_eq!(old.faces_per_frame_clamped(), 1);
        for (faces, clamped) in [(0, 1), (3, 3), (6, 6), (99, 6)] {
            let p = ReflectionProbe {
                faces_per_frame: faces,
                ..ReflectionProbe::default()
            };
            assert_eq!(p.faces_per_frame_clamped(), clamped);
        }
        let p = ReflectionProbe {
            update: ProbeUpdate::Realtime,
            faces_per_frame: 2,
            ..ReflectionProbe::default()
        };
        let text = ron::to_string(&p).unwrap();
        assert_eq!(ron::from_str::<ReflectionProbe>(&text).unwrap(), p);
        assert_eq!(
            ProbeUpdate::ALL.map(ProbeUpdate::label),
            ["Static", "On Change", "Realtime"]
        );
    }

    #[test]
    fn volume_influence_fades_outside_the_box() {
        let v = PostProcessVolume {
            size: Vec3::splat(2.0),
            blend_distance: 4.0,
            weight: 0.8,
            ..PostProcessVolume::default()
        };
        let world = Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0));
        assert_eq!(v.influence(&world, Vec3::new(10.5, 0.0, 0.0)), 0.8);
        // 2 m outside the +X face: halfway through the blend.
        let half = v.influence(&world, Vec3::new(13.0, 0.0, 0.0));
        assert!((half - 0.4).abs() < 1e-5, "{half}");
        assert_eq!(v.influence(&world, Vec3::new(20.0, 0.0, 0.0)), 0.0);
        // Rotation and scale of the entity apply to the box.
        let rotated = Mat4::from_scale_rotation_translation(
            Vec3::new(4.0, 1.0, 1.0),
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            Vec3::ZERO,
        );
        assert_eq!(v.influence(&rotated, Vec3::new(0.0, 0.0, 3.5)), 0.8);
        assert_eq!(v.influence(&rotated, Vec3::new(3.5, 0.0, 0.0)), 0.8 * 0.375);
        // Hard edges, global volumes and garbage.
        let hard = PostProcessVolume {
            blend_distance: 0.0,
            ..v
        };
        assert_eq!(hard.influence(&world, Vec3::new(11.5, 0.0, 0.0)), 0.0);
        let global = PostProcessVolume { global: true, ..v };
        assert_eq!(global.influence(&world, Vec3::splat(1e6)), 0.8);
        assert_eq!(v.influence(&Mat4::from_scale(Vec3::ZERO), Vec3::ZERO), 0.0);
        assert_eq!(v.influence(&world, Vec3::NAN), 0.0);
        let nan_weight = PostProcessVolume {
            weight: f32::NAN,
            ..global
        };
        assert_eq!(nan_weight.influence(&world, Vec3::ZERO), 0.0);
    }

    #[test]
    fn volumes_blend_in_priority_order() {
        let base = ColorGradingSettings::default();
        let warm = PostProcessVolume {
            global: true,
            weight: 1.0,
            priority: 1,
            grading: GradingPreset::Warm.grading(),
            overrides: GradingOverrides::all(),
            ..PostProcessVolume::default()
        };
        let noir = PostProcessVolume {
            global: true,
            weight: 0.5,
            priority: 2,
            grading: GradingPreset::Noir.grading(),
            overrides: GradingOverrides::all(),
            ..PostProcessVolume::default()
        };
        let id = Mat4::IDENTITY;
        // Warm first, then half-way to noir, whatever the input order.
        let a =
            resolve_post_volumes(&base, &[(2, 1, noir, id), (1, 2, warm, id)], Vec3::ZERO).unwrap();
        let b =
            resolve_post_volumes(&base, &[(1, 2, warm, id), (2, 1, noir, id)], Vec3::ZERO).unwrap();
        assert_eq!(a, b);
        assert!((a.saturation - 0.55).abs() < 1e-5, "{}", a.saturation);
        assert!((a.temperature - 15.0).abs() < 1e-4);
        // Nothing in range: no override.
        let local = PostProcessVolume {
            global: false,
            ..warm
        };
        let far = Mat4::from_translation(Vec3::splat(100.0));
        assert!(resolve_post_volumes(&base, &[(0, 0, local, far)], Vec3::ZERO).is_none());
        assert!(resolve_post_volumes(&base, &[], Vec3::ZERO).is_none());
        // A volume that overrides nothing changes nothing.
        let inert = PostProcessVolume {
            overrides: GradingOverrides::default(),
            ..warm
        };
        assert!(resolve_post_volumes(&base, &[(0, 0, inert, id)], Vec3::ZERO).is_none());
    }

    /// Before per-field overrides, a local vignette-only volume blended every field and
    /// reset the scene's temperature and lift/gamma/gain to neutral inside its box.
    #[test]
    fn a_vignette_only_volume_keeps_the_rest_of_the_look() {
        let base = GradingPreset::Cinematic.grading();
        let mut overrides = GradingOverrides::default();
        overrides.set(GradingField::VignetteIntensity, true);
        let vignette = PostProcessVolume {
            weight: 1.0,
            grading: ColorGradingSettings {
                vignette_intensity: 0.8,
                ..ColorGradingSettings::default()
            },
            overrides,
            ..PostProcessVolume::default()
        };
        let graded =
            resolve_post_volumes(&base, &[(0, 0, vignette, Mat4::IDENTITY)], Vec3::ZERO).unwrap();
        assert_eq!(graded.vignette_intensity, 0.8);
        assert_eq!(
            ColorGradingSettings {
                vignette_intensity: base.vignette_intensity,
                ..graded
            },
            base,
            "every other field keeps the scene's value"
        );
        // Layering: a lower-priority warm volume's temperature survives the vignette one.
        let mut warm_only = GradingOverrides::default();
        warm_only.set(GradingField::Temperature, true);
        let warm = PostProcessVolume {
            global: true,
            priority: -1,
            grading: ColorGradingSettings {
                temperature: 40.0,
                ..ColorGradingSettings::default()
            },
            overrides: warm_only,
            ..PostProcessVolume::default()
        };
        let layered = resolve_post_volumes(
            &base,
            &[
                (0, 0, vignette, Mat4::IDENTITY),
                (-1, 1, warm, Mat4::IDENTITY),
            ],
            Vec3::ZERO,
        )
        .unwrap();
        assert_eq!(
            (layered.temperature, layered.vignette_intensity),
            (40.0, 0.8)
        );
        assert_eq!(layered.gain, base.gain);
    }

    #[test]
    fn grading_overrides_cover_every_field_and_round_trip() {
        let mut o = GradingOverrides::default();
        assert!(!o.any());
        for field in GradingField::ALL {
            assert!(!o.get(field));
            o.set(field, true);
            assert!(o.get(field), "{}", field.name());
        }
        assert_eq!(o, GradingOverrides::all());
        // Every field of the grading has a flag: changing each one is detected.
        let a = ColorGradingSettings::default();
        let b = GradingPreset::Vintage.grading();
        let changed = GradingOverrides::changed(&a, &b);
        assert!(changed.any() && changed.vignette_intensity && !changed.chromatic_aberration);
        assert_eq!(
            GradingOverrides::changed(&a, &a),
            GradingOverrides::default()
        );
        assert_eq!(
            changed.union(GradingOverrides::all()),
            GradingOverrides::all()
        );
        // Partial RON: unspecified flags are off.
        let parsed: GradingOverrides = ron::from_str("(temperature: true)").unwrap();
        assert!(parsed.temperature && !parsed.tint);
        let names: std::collections::HashSet<_> =
            GradingField::ALL.iter().map(|f| f.name()).collect();
        assert_eq!(names.len(), GradingField::ALL.len());
        let json = serde_json::to_value(GradingOverrides::all()).unwrap();
        assert_eq!(json.as_object().unwrap().len(), GradingField::ALL.len());
        for name in names {
            assert_eq!(json[name], true, "{name}");
        }
    }

    #[test]
    fn grading_lerp_handles_garbage() {
        let a = ColorGradingSettings {
            contrast: f32::NAN,
            ..ColorGradingSettings::default()
        };
        let b = GradingPreset::Noir.grading();
        let mid = lerp_grading(&a, &b, 0.5);
        assert_eq!(mid.contrast, b.contrast, "a NaN side takes the other side");
        assert_eq!(mid.saturation, 0.5);
        assert_eq!(lerp_grading(&a, &b, f32::NAN).saturation, 1.0);
        assert_eq!(lerp_grading(&a, &b, 7.0).saturation, 0.0);
    }

    #[test]
    fn presets_and_profiles() {
        for preset in GradingPreset::ALL {
            assert_eq!(GradingPreset::from_name(preset.label()), Some(preset));
            let g = preset.grading();
            let text = grading_profile_to_string(&g).unwrap();
            assert_eq!(grading_profile_from_str(&text).unwrap(), g);
        }
        assert_eq!(
            GradingPreset::from_name("bleach-bypass"),
            Some(GradingPreset::BleachBypass)
        );
        assert_eq!(GradingPreset::from_name("sepia"), None);
        assert_eq!(
            GradingPreset::Neutral.grading(),
            ColorGradingSettings::default()
        );
        assert!(grading_profile_from_str("(contrast: \"high\")").is_err());
        assert!(matches!(
            grading_profile_from_str(&" ".repeat(MAX_GRADING_PROFILE_BYTES + 1)),
            Err(GradingProfileError::TooLarge)
        ));
        assert!(is_grading_profile("looks/dusk.grading.ron"));
        assert!(!is_grading_profile(".grading.ron"));
        assert!(!is_grading_profile("dusk.ron"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dusk.grading.ron");
        save_grading_profile(&path, &GradingPreset::Cinematic.grading()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            grading_profile_from_str(&text).unwrap(),
            GradingPreset::Cinematic.grading()
        );
    }
}
