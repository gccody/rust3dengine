//! User-facing render settings. These are serialized into scene files, so every struct uses
//! `#[serde(default)]`: missing fields fall back to defaults and old scenes keep loading.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::lighting::{
    ScreenSpaceGiSettings, ScreenSpaceReflectionSettings, VolumetricFogSettings,
};

/// Tonemapping operator applied when converting the HDR scene to display range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tonemapper {
    /// Stephen Hill's fitted ACES (RRT + ODT) curve.
    #[default]
    Aces,
    /// Troy Sobotka's AgX base look (polynomial sigmoid approximation).
    AgX,
    /// No tonemapping: exposure-scaled values are clamped to `[0, 1]`.
    None,
    /// The ACES curve on each pixel's brightest channel, the colour scaled with it (see
    /// [`crate::color::hue_preserving_tonemap`]): bright saturated colours keep their hue.
    HuePreserving,
    /// Tomasz Stachowiak's Tony McMapface (a 48³ LUT, see [`crate::color::tony_mc_mapface`]):
    /// neutral, close to linear below middle grey, bright saturated colours desaturate
    /// smoothly towards white without hue skews. Bevy's default.
    TonyMcMapface,
}

impl Tonemapper {
    /// Shader-side identifier.
    #[must_use]
    pub(crate) fn shader_id(self) -> u32 {
        match self {
            Self::Aces => 0,
            Self::AgX => 1,
            Self::None => 2,
            Self::HuePreserving => 4,
            Self::TonyMcMapface => 5,
        }
    }
}

/// Bloom configuration (threshold + dual-filter downsample/upsample chain).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BloomSettings {
    /// Enables the bloom passes.
    pub enabled: bool,
    /// Luminance (after exposure) above which pixels start to bloom.
    pub threshold: f32,
    /// Soft-knee width as a fraction of `threshold` (0 = hard cut).
    pub knee: f32,
    /// Strength of the bloom added to the image.
    pub intensity: f32,
    /// Upsample tent filter radius in texels (larger = wider glow).
    pub radius: f32,
    /// How much each coarser (wider) level of the blur chain adds relative to the finer
    /// one, clamped to 0.25–2: below 1 a tight halo, above 1 a wide haze. The glow is
    /// normalized so its total stays the same.
    pub spread: f32,
    /// Strength of the lens dirt texture ([`crate::Renderer::set_lens_dirt`]) multiplying
    /// the glow: the glow becomes `glow × (1 + dirt × dirt_intensity)`.
    pub dirt_intensity: f32,
}

impl Default for BloomSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 1.0,
            knee: 0.5,
            intensity: 0.25,
            radius: 1.0,
            spread: 1.0,
            dirt_intensity: 1.0,
        }
    }
}

/// Screen-space ambient occlusion configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SsaoSettings {
    /// Enables SSAO.
    pub enabled: bool,
    /// Sampling radius in world (view-space) units.
    pub radius: f32,
    /// Occlusion strength: the AO term is raised to this power (1 = physically plausible,
    /// larger values darken contact areas more).
    pub intensity: f32,
    /// Depth bias in world units to avoid self-occlusion on flat surfaces.
    pub bias: f32,
    /// Fraction of the occlusion also applied to direct (sun, point and spot) lighting
    /// (`0..=1`; 0 is physically correct, a little helps objects feel grounded).
    pub direct_lighting_strength: f32,
    /// Samples per pixel, clamped to `4..=32`.
    pub samples: u32,
}

impl Default for SsaoSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            radius: 0.5,
            intensity: 1.0,
            bias: 0.025,
            direct_lighting_strength: 0.25,
            samples: 16,
        }
    }
}

/// Directional light cascaded shadow map configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShadowSettings {
    /// Enables sun shadows.
    pub enabled: bool,
    /// Number of cascades, clamped to `1..=4`.
    pub cascades: u32,
    /// Resolution of each cascade (square), clamped to `256..=8192` and the device limit.
    pub resolution: u32,
    /// PCF filter radius in shadow-map texels.
    pub pcf_radius: f32,
    /// Distance from the camera after which no shadows are rendered.
    pub max_distance: f32,
    /// Constant depth bias in units of shadow-map texels.
    pub depth_bias: f32,
    /// Receiver offset along the surface normal in units of shadow-map texels.
    pub normal_bias: f32,
    /// Blend between logarithmic (1.0) and uniform (0.0) cascade split distribution.
    pub split_lambda: f32,
    /// Enables shadow maps for point and spot lights with `cast_shadows`.
    pub local_shadows: bool,
    /// Per-frame budget of shadowed local lights (the most important ones get shadows,
    /// the others stay unshadowed), clamped to `0..=32`.
    pub max_local_shadows: u32,
    /// Edge length of the local-light shadow atlas, clamped to `512..=8192` and the device
    /// limit. Allocated only while a shadowed local light is visible.
    pub local_atlas_resolution: u32,
    /// Edge length of the largest atlas tile (a spot light uses one tile, a point light six),
    /// clamped to `64..=local_atlas_resolution`. Lights that cover less of the screen get
    /// tiles of half or a quarter of this edge (never below 64 texels).
    pub local_tile_resolution: u32,
}

impl Default for ShadowSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            cascades: 4,
            resolution: 2048,
            pcf_radius: 1.5,
            max_distance: 100.0,
            depth_bias: 1.0,
            normal_bias: 1.5,
            split_lambda: 0.8,
            local_shadows: true,
            max_local_shadows: 8,
            local_atlas_resolution: 4096,
            local_tile_resolution: 512,
        }
    }
}

impl ShadowSettings {
    /// Cascade count clamped to the supported range.
    #[must_use]
    pub fn cascade_count(&self) -> u32 {
        self.cascades.clamp(1, crate::shadow::MAX_CASCADES as u32)
    }

    /// Resolution clamped to the supported range (not yet to device limits).
    #[must_use]
    pub fn clamped_resolution(&self) -> u32 {
        self.resolution.clamp(256, 8192)
    }

    /// `(atlas edge, largest tile edge)` of the local-light shadow atlas, clamped to the
    /// supported ranges and to `max_dimension` (the device's texture limit).
    #[must_use]
    pub fn local_atlas_layout(&self, max_dimension: u32) -> (u32, u32) {
        let atlas = self
            .local_atlas_resolution
            .clamp(512, 8192)
            .min(max_dimension.max(512));
        (atlas, self.local_tile_resolution.clamp(64, atlas))
    }

    /// Local shadow budget clamped to the supported range.
    #[must_use]
    pub fn local_shadow_budget(&self) -> u32 {
        self.max_local_shadows.min(32)
    }
}

/// Distance fog falloff curve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FogMode {
    /// Fog grows linearly from `start` (0 %) to `end` (100 %).
    Linear,
    /// Exponential falloff: `1 - exp(-density · (d - start))`.
    #[default]
    Exponential,
    /// Squared exponential falloff: `1 - exp(-(density · (d - start))²)` (clear near the
    /// camera, then thickening quickly).
    ExponentialSquared,
}

impl FogMode {
    /// Shader-side identifier.
    #[must_use]
    pub(crate) fn shader_id(self) -> f32 {
        match self {
            Self::Linear => 0.0,
            Self::Exponential => 1.0,
            Self::ExponentialSquared => 2.0,
        }
    }
}

/// Distance and height fog, applied to every surface in the forward pass and to the sky.
///
/// The fog amount at a surface combines the distance term (see [`FogMode`]) and, with
/// `height_fog`, an exponential height fog whose optical depth is integrated analytically
/// along the view ray. The sky receives the height fog integrated to infinity (so the horizon
/// is foggy and the zenith clears) plus `sky_amount` times the distance fog at infinity.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FogSettings {
    /// Enables fog.
    pub enabled: bool,
    /// Distance falloff curve.
    pub mode: FogMode,
    /// Linear RGB fog color (multiplied by the sky tint blend, see `sky_tint`).
    pub color: Vec3,
    /// Density per world unit for the exponential modes.
    pub density: f32,
    /// Distance from the camera where fog starts (all modes).
    pub start: f32,
    /// Distance where linear fog reaches full opacity.
    pub end: f32,
    /// Adds exponential height fog (denser near `height`, thinning above it).
    pub height_fog: bool,
    /// World height of the height fog's reference density.
    pub height: f32,
    /// Height fog density per world unit at `height`.
    pub height_density: f32,
    /// How quickly height fog thins with altitude (per world unit, > 0).
    pub height_falloff: f32,
    /// Blend of the fog color towards the environment's color in the view direction
    /// (0 = flat `color`, 1 = sky colored fog).
    pub sky_tint: f32,
    /// Strength of the in-scattered glow around the primary directional light.
    pub sun_scattering: f32,
    /// Upper bound of the fog opacity (`0..=1`).
    pub max_opacity: f32,
    /// Fraction of the distance fog applied to the sky (`0..=1`). Height fog always
    /// applies to the sky.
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

/// Color grading and lens effects of the final image (all neutral by default).
///
/// Order in the tonemap pass: exposure compensation, white balance, contrast and saturation
/// on scene-linear values; then tonemapping; then lift/gamma/gain on display-linear values,
/// the optional 3D LUT on sRGB-encoded values, vignette and film grain. Chromatic aberration
/// offsets the red and blue HDR samples before everything else.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorGradingSettings {
    /// Exposure offset in stops (EV), applied on top of `RenderSettings::exposure`.
    pub exposure_compensation: f32,
    /// White balance temperature shift in `-100..=100` (negative = cooler/bluer, positive =
    /// warmer). The scene is adapted from a correspondingly shifted white point to D65.
    pub temperature: f32,
    /// White balance tint in `-100..=100` (negative = green, positive = magenta).
    pub tint: f32,
    /// Contrast around middle grey (0.18) in log space (1 = neutral).
    pub contrast: f32,
    /// Saturation (0 = greyscale, 1 = neutral, 2 = doubled).
    pub saturation: f32,
    /// Lift: raises the shadows per channel (0 = neutral).
    pub lift: Vec3,
    /// Gamma: mid-tone power per channel (1 = neutral, larger brightens).
    pub gamma: Vec3,
    /// Gain: highlight multiplier per channel (1 = neutral).
    pub gain: Vec3,
    /// Blend of the color LUT set with [`crate::Renderer::set_color_lut`] (`0..=1`).
    pub lut_strength: f32,
    /// Darkening of the image corners (`0..=1`).
    pub vignette_intensity: f32,
    /// Width of the vignette's falloff (`0.01..=1`, larger = softer and wider).
    pub vignette_smoothness: f32,
    /// Lateral chromatic aberration strength (`0..=1`; 1 shifts red/blue by 1 % of the
    /// screen at the corners).
    pub chromatic_aberration: f32,
    /// Animated film grain strength (`0..=1`).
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

/// Automatic exposure (eye adaptation) from a luminance histogram of the HDR image.
///
/// The metered EV is `log2(average luminance / 0.18)` over the histogram between
/// `low_percent` and `high_percent` (center weighted). The image is multiplied by `2^-EV`
/// on top of the fixed exposure `E` (the manual exposure and compensations, in stops), so
/// the fixed exposure works as a compensation; the EV is clamped so that the exposure the
/// camera ends up with, `E − EV`, stays between `−max_ev` and `−min_ev` stops: the image is
/// never brightened by more than `2^-min_ev` nor darkened by more than `2^-max_ev`
/// whatever the fixed exposure (a host maps these to absolute camera EV100 limits). The EV
/// adapts towards its target at `speed_up` (getting brighter) or `speed_down` stops per
/// second (exponential approach).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoExposureSettings {
    /// Enables eye adaptation.
    pub enabled: bool,
    /// Lowest camera EV relative to the exposure reference (limits how much dark scenes
    /// are brightened: at most `2^-min_ev`).
    pub min_ev: f32,
    /// Highest camera EV relative to the exposure reference (limits how much bright scenes
    /// are darkened: at most `2^-max_ev`).
    pub max_ev: f32,
    /// Adaptation rate towards a brighter scene (1/s).
    pub speed_up: f32,
    /// Adaptation rate towards a darker scene (1/s).
    pub speed_down: f32,
    /// Darkest fraction of the histogram ignored by the meter (`0..1`).
    pub low_percent: f32,
    /// Brightest fraction kept (`low_percent..=1`); the rest is ignored.
    pub high_percent: f32,
}

impl Default for AutoExposureSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            min_ev: -5.0,
            max_ev: 5.0,
            speed_up: 3.0,
            speed_down: 1.0,
            low_percent: 0.1,
            high_percent: 0.9,
        }
    }
}

/// Sample count of the depth-of-field gather.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DofQuality {
    /// 16 samples per pixel (fast; visible noise on large blurs).
    Low,
    /// 32 samples per pixel.
    #[default]
    Medium,
    /// 64 samples per pixel (smooth bokeh for hero shots).
    High,
}

impl DofQuality {
    /// Gather samples per pixel.
    #[must_use]
    pub fn samples(self) -> u32 {
        match self {
            Self::Low => 16,
            Self::Medium => 32,
            Self::High => 64,
        }
    }
}

/// Thin-lens depth of field.
///
/// The circle of confusion follows a physical lens on a 24 mm tall sensor whose focal length
/// matches the camera's vertical field of view: lower `f_stop` values (wider apertures) and
/// closer focus blur more. The blur radius is limited to `max_blur` pixels of a 1080-pixel
/// tall image (scaled with the view height, so a viewport and a screenshot look alike).
/// World units are taken as metres. Like a real wide-angle lens, the defaults barely blur:
/// at a 60° field of view the radius approaches ~0.35 px towards infinity at 1080 lines.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DepthOfFieldSettings {
    /// Enables the depth-of-field pass.
    pub enabled: bool,
    /// Distance from the camera that is perfectly sharp (world units, taken as metres).
    pub focus_distance: f32,
    /// Aperture as an f-number (`0.7..=64`; 1.4 is very shallow, 16 nearly everything sharp).
    pub f_stop: f32,
    /// Largest blur radius in pixels at 1080 lines (`0..=64`).
    pub max_blur: f32,
    /// Gather quality.
    pub quality: DofQuality,
}

impl Default for DepthOfFieldSettings {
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

/// Height of the sensor the depth of field models (full-frame 35 mm film).
const SENSOR_HEIGHT: f32 = 0.024;

impl DepthOfFieldSettings {
    /// `(scale, focus, max radius)` of the circle of confusion in pixels for a view
    /// `height` pixels tall with vertical field of view `fov_y`: a point at distance `d`
    /// blurs with radius `clamp(scale · (d − focus) / d, −max, max)` (negative in front of
    /// the focus plane). Inputs are sanitized.
    #[must_use]
    pub fn coc_params(&self, fov_y: f32, height: u32) -> (f32, f32, f32) {
        let finite = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
        let fov = finite(fov_y, 1.0).clamp(0.01, 3.1);
        let focal = SENSOR_HEIGHT * 0.5 / (fov * 0.5).tan();
        let focus = finite(self.focus_distance, 10.0).clamp(focal * 1.01 + 1e-3, 1e6);
        let f_stop = finite(self.f_stop, 2.8).clamp(0.7, 64.0);
        let aperture = focal / f_stop;
        // Diameter on the sensor for d -> infinity is aperture * focal / (focus - focal);
        // halve it for a radius, convert sensor metres to pixels.
        let scale = 0.5 * aperture * focal / (focus - focal) / SENSOR_HEIGHT * height as f32;
        let max = finite(self.max_blur, 12.0).clamp(0.0, 64.0) * height as f32 / 1080.0;
        (scale, focus, max)
    }
}

/// Global per-view rendering settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderSettings {
    /// Linear exposure multiplier applied before tonemapping.
    pub exposure: f32,
    /// Tonemapping operator.
    pub tonemapper: Tonemapper,
    /// Multiplier for image-based (environment) lighting.
    pub ibl_intensity: f32,
    /// Brightness of the visible sky relative to `ibl_intensity` (the skybox is drawn at
    /// `ibl_intensity × sky_intensity`).
    pub sky_intensity: f32,
    /// Linear RGB tint of the environment (skybox and image-based lighting).
    pub sky_tint: Vec3,
    /// Linear RGB tint of the image-based (ambient) light only, on top of `sky_tint`: the
    /// visible sky and the fog's sky colour are unaffected. Lets a scene warm or cool the
    /// light the environment gives without recolouring the sky.
    pub ibl_tint: Vec3,
    /// Flat ambient light: a constant linear RGB radiance (colour × intensity, in the units
    /// of the light intensities, see `docs/renderer.md`) arriving from every direction, added
    /// to the diffuse and specular ambient light of every lit surface, particle and fog
    /// cell, like Bevy's `AmbientLight`. Zero (the default) adds nothing.
    pub ambient_light: Vec3,
    /// Rotation of the environment around +Y in radians (counter-clockwise seen from above).
    pub environment_rotation: f32,
    /// Draws the environment as background; otherwise `clear_color` is used.
    pub show_skybox: bool,
    /// Linear HDR background color used when `show_skybox` is false.
    pub clear_color: Vec3,
    /// Bloom settings.
    pub bloom: BloomSettings,
    /// SSAO settings.
    pub ssao: SsaoSettings,
    /// Shadow settings.
    pub shadows: ShadowSettings,
    /// Fast approximate anti-aliasing of the final image.
    pub fxaa: bool,
    /// Multisample anti-aliasing sample count: 1 (off), 2, 4 or 8. Counts the device does
    /// not support fall back to the next lower supported count.
    pub msaa_samples: u32,
    /// Distance and height fog.
    pub fog: FogSettings,
    /// Color grading and lens effects.
    pub grading: ColorGradingSettings,
    /// Eye adaptation.
    pub auto_exposure: AutoExposureSettings,
    /// Depth of field (cameras can override it, see `CameraDesc::depth_of_field`).
    pub depth_of_field: DepthOfFieldSettings,
    /// Volumetric fog with light shafts (off by default).
    pub volumetric_fog: VolumetricFogSettings,
    /// Screen-space reflections (off by default).
    pub ssr: ScreenSpaceReflectionSettings,
    /// Screen-space global illumination (off by default).
    pub ssgi: ScreenSpaceGiSettings,
    /// Reflection probes shaded per frame (clamped to
    /// `1..=`[`crate::effects::MAX_FRAME_PROBES`], default
    /// [`crate::effects::DEFAULT_FRAME_PROBES`]): the most relevant visible probes are kept
    /// (see [`crate::effects::select_probes`]). Each costs the lit fragments inside its box a
    /// cubemap lookup, and the probe atlas a slot of about 1.1 MB.
    pub max_reflection_probes: u32,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            exposure: 1.0,
            tonemapper: Tonemapper::Aces,
            ibl_intensity: 1.0,
            sky_intensity: 1.0,
            sky_tint: Vec3::ONE,
            ibl_tint: Vec3::ONE,
            ambient_light: Vec3::ZERO,
            environment_rotation: 0.0,
            show_skybox: true,
            clear_color: Vec3::new(0.05, 0.05, 0.06),
            bloom: BloomSettings::default(),
            ssao: SsaoSettings::default(),
            shadows: ShadowSettings::default(),
            fxaa: true,
            msaa_samples: 1,
            fog: FogSettings::default(),
            grading: ColorGradingSettings::default(),
            auto_exposure: AutoExposureSettings::default(),
            depth_of_field: DepthOfFieldSettings::default(),
            volumetric_fog: VolumetricFogSettings::default(),
            ssr: ScreenSpaceReflectionSettings::default(),
            ssgi: ScreenSpaceGiSettings::default(),
            max_reflection_probes: crate::effects::DEFAULT_FRAME_PROBES as u32,
        }
    }
}

impl RenderSettings {
    /// [`Self::max_reflection_probes`] clamped to `1..=`[`crate::effects::MAX_FRAME_PROBES`].
    #[must_use]
    pub fn reflection_probe_budget(&self) -> usize {
        (self.max_reflection_probes as usize).clamp(1, crate::effects::MAX_FRAME_PROBES)
    }

    /// MSAA sample count rounded down to a power of two in `1..=8`.
    #[must_use]
    pub fn msaa_sample_count(&self) -> u32 {
        match self.msaa_samples {
            0 | 1 => 1,
            2 | 3 => 2,
            4..=7 => 4,
            _ => 8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflection_probe_budget_is_clamped() {
        let budget = |max_reflection_probes| {
            RenderSettings {
                max_reflection_probes,
                ..RenderSettings::default()
            }
            .reflection_probe_budget()
        };
        assert_eq!(RenderSettings::default().reflection_probe_budget(), 4);
        assert_eq!(budget(0), 1);
        assert_eq!(budget(6), 6);
        assert_eq!(budget(u32::MAX), crate::effects::MAX_FRAME_PROBES);
    }

    #[test]
    fn serde_round_trip_preserves_everything() {
        let settings = RenderSettings {
            exposure: 1.7,
            tonemapper: Tonemapper::AgX,
            ibl_intensity: 0.3,
            sky_intensity: 0.5,
            sky_tint: Vec3::new(1.0, 0.9, 0.8),
            ibl_tint: Vec3::new(0.9, 0.8, 0.7),
            ambient_light: Vec3::new(0.01, 0.02, 0.03),
            environment_rotation: 1.25,
            show_skybox: false,
            clear_color: Vec3::new(0.1, 0.2, 0.3),
            bloom: BloomSettings {
                enabled: false,
                threshold: 2.0,
                knee: 0.1,
                intensity: 0.9,
                radius: 2.0,
                spread: 1.5,
                dirt_intensity: 0.5,
            },
            ssao: SsaoSettings {
                enabled: false,
                radius: 1.5,
                intensity: 2.0,
                bias: 0.1,
                direct_lighting_strength: 0.5,
                samples: 24,
            },
            shadows: ShadowSettings {
                enabled: false,
                cascades: 2,
                resolution: 1024,
                pcf_radius: 3.0,
                max_distance: 42.0,
                depth_bias: 0.5,
                normal_bias: 0.25,
                split_lambda: 0.5,
                local_shadows: false,
                max_local_shadows: 3,
                local_atlas_resolution: 2048,
                local_tile_resolution: 256,
            },
            fxaa: false,
            msaa_samples: 4,
            fog: FogSettings {
                enabled: true,
                mode: FogMode::Linear,
                color: Vec3::new(0.2, 0.3, 0.4),
                density: 0.1,
                start: 2.0,
                end: 30.0,
                height_fog: true,
                height: 1.5,
                height_density: 0.3,
                height_falloff: 0.7,
                sky_tint: 0.4,
                sun_scattering: 0.2,
                max_opacity: 0.9,
                sky_amount: 0.25,
            },
            grading: ColorGradingSettings {
                exposure_compensation: -1.0,
                temperature: 20.0,
                tint: -5.0,
                contrast: 1.2,
                saturation: 0.8,
                lift: Vec3::splat(0.01),
                gamma: Vec3::splat(1.1),
                gain: Vec3::splat(0.9),
                lut_strength: 0.5,
                vignette_intensity: 0.3,
                vignette_smoothness: 0.6,
                chromatic_aberration: 0.2,
                grain_intensity: 0.1,
            },
            auto_exposure: AutoExposureSettings {
                enabled: true,
                min_ev: -2.0,
                max_ev: 3.0,
                speed_up: 2.0,
                speed_down: 0.5,
                low_percent: 0.2,
                high_percent: 0.8,
            },
            depth_of_field: DepthOfFieldSettings {
                enabled: true,
                focus_distance: 4.0,
                f_stop: 1.8,
                max_blur: 20.0,
                quality: DofQuality::High,
            },
            volumetric_fog: VolumetricFogSettings {
                enabled: true,
                density: 0.05,
                height_falloff: 0.2,
                base_height: 1.0,
                albedo: Vec3::new(0.9, 0.8, 0.7),
                anisotropy: -0.2,
                distance: 32.0,
                sun_intensity: 2.0,
                local_light_intensity: 0.5,
                ambient_intensity: 0.25,
                quality: crate::lighting::LightingQuality::High,
                temporal: false,
            },
            ssr: ScreenSpaceReflectionSettings {
                enabled: true,
                quality: crate::lighting::LightingQuality::Low,
                intensity: 0.5,
                max_roughness: 0.3,
                max_distance: 12.0,
                thickness: 0.2,
            },
            ssgi: ScreenSpaceGiSettings {
                enabled: true,
                quality: crate::lighting::LightingQuality::High,
                intensity: 0.75,
                max_distance: 3.0,
                thickness: 0.25,
                temporal: false,
                denoise: false,
            },
            max_reflection_probes: 6,
        };
        let json = serde_json_like(&settings);
        let back: RenderSettings = serde_json_like_parse(&json);
        assert_eq!(settings, back);
    }

    #[test]
    fn missing_fields_use_defaults() {
        let partial: RenderSettings = serde_json_like_parse(r#"{"exposure": 2.0}"#);
        assert_eq!(partial.exposure, 2.0);
        assert_eq!(partial.bloom, BloomSettings::default());
        assert_eq!(partial.shadows, ShadowSettings::default());

        let nested: RenderSettings =
            serde_json_like_parse(r#"{"shadows": {"cascades": 9}, "tonemapper": "None"}"#);
        assert_eq!(nested.shadows.cascades, 9);
        assert_eq!(nested.shadows.cascade_count(), 4);
        assert_eq!(nested.shadows.resolution, 2048);
        assert_eq!(nested.tonemapper, Tonemapper::None);
    }

    #[test]
    fn clamping_helpers() {
        let mut s = ShadowSettings {
            cascades: 0,
            resolution: 1,
            ..ShadowSettings::default()
        };
        assert_eq!(s.cascade_count(), 1);
        assert_eq!(s.clamped_resolution(), 256);
        s.resolution = 100_000;
        assert_eq!(s.clamped_resolution(), 8192);
        assert_eq!(Tonemapper::Aces.shader_id(), 0);
        assert_eq!(Tonemapper::AgX.shader_id(), 1);
        assert_eq!(Tonemapper::None.shader_id(), 2);
        // 3 is the reflection probe capture pass-through.
        assert_eq!(Tonemapper::HuePreserving.shader_id(), 4);
        assert_eq!(Tonemapper::TonyMcMapface.shader_id(), 5);
        assert_eq!(FogMode::Linear.shader_id(), 0.0);
        assert_eq!(FogMode::ExponentialSquared.shader_id(), 2.0);
        let mut r = RenderSettings::default();
        for (requested, used) in [
            (0, 1),
            (1, 1),
            (2, 2),
            (3, 2),
            (4, 4),
            (7, 4),
            (8, 8),
            (64, 8),
        ] {
            r.msaa_samples = requested;
            assert_eq!(r.msaa_sample_count(), used);
        }
        assert_eq!(ShadowSettings::default().local_shadow_budget(), 8);
        let huge = ShadowSettings {
            max_local_shadows: 1000,
            ..ShadowSettings::default()
        };
        assert_eq!(huge.local_shadow_budget(), 32);
    }

    #[test]
    fn depth_of_field_follows_a_thin_lens() {
        let dof = DepthOfFieldSettings {
            enabled: true,
            focus_distance: 5.0,
            f_stop: 2.0,
            max_blur: 1000.0,
            quality: DofQuality::Low,
        };
        let fov = 2.0 * (0.012f32 / 0.05).atan(); // a 50 mm lens on the 24 mm sensor
        let (scale, focus, max) = dof.coc_params(fov, 1080);
        assert_eq!(focus, 5.0);
        assert_eq!(max, 64.0, "max blur clamps to 64 px at 1080 lines");
        // 50 mm f/2 focused at 5 m: infinity blurs by 0.5 · 25 mm · 50 mm / 4.95 m on the
        // 24 mm sensor, i.e. ≈ 5.7 px radius at 1080 lines.
        let expected = 0.5 * 0.025 * 0.05 / 4.95 / 0.024 * 1080.0;
        assert!((scale - expected).abs() < 1e-3, "{scale} vs {expected}");
        // Wider apertures and taller views blur more; garbage is sanitized.
        let wide = DepthOfFieldSettings { f_stop: 1.0, ..dof };
        assert!(wide.coc_params(fov, 1080).0 > scale);
        assert!(dof.coc_params(fov, 2160).0 > scale);
        let bad = DepthOfFieldSettings {
            focus_distance: f32::NAN,
            f_stop: -3.0,
            max_blur: f32::INFINITY,
            ..dof
        };
        let (s, f, m) = bad.coc_params(f32::NAN, 100);
        assert!(s.is_finite() && f.is_finite() && m.is_finite() && s > 0.0);
        assert_eq!(DofQuality::High.samples(), 64);
    }

    #[test]
    fn local_atlas_layout_is_bounded() {
        let s = ShadowSettings::default();
        assert_eq!(s.local_atlas_layout(16384), (4096, 512));
        // Device limit caps the atlas.
        assert_eq!(s.local_atlas_layout(2048), (2048, 512));
        // Tiny tiles are raised to the smallest tile.
        let tiny = ShadowSettings {
            local_tile_resolution: 1,
            ..ShadowSettings::default()
        };
        assert_eq!(tiny.local_atlas_layout(16384), (4096, 64));
        // Garbage sizes are clamped.
        let odd = ShadowSettings {
            local_atlas_resolution: 0,
            local_tile_resolution: 100_000,
            ..ShadowSettings::default()
        };
        assert_eq!(odd.local_atlas_layout(16384), (512, 512));
    }

    fn serde_json_like(value: &RenderSettings) -> String {
        let json = serde_json::to_string(value).expect("serialize json");
        // Scenes are stored as RON: make sure that format round-trips too.
        let ron_text = ron::to_string(value).expect("serialize ron");
        let from_ron: RenderSettings = ron::from_str(&ron_text).expect("parse ron");
        assert_eq!(&from_ron, value);
        json
    }

    fn serde_json_like_parse<T: for<'de> Deserialize<'de>>(s: &str) -> T {
        serde_json::from_str(s).expect("valid json")
    }
}
