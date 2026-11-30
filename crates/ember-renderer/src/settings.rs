//! User-facing render settings. These are serialized into scene files, so every struct uses
//! `#[serde(default)]`: missing fields fall back to defaults and old scenes keep loading.

use glam::Vec3;
use serde::{Deserialize, Serialize};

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
}

impl Tonemapper {
    /// Shader-side identifier.
    #[must_use]
    pub(crate) fn shader_id(self) -> u32 {
        match self {
            Self::Aces => 0,
            Self::AgX => 1,
            Self::None => 2,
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
}

impl Default for BloomSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 1.0,
            knee: 0.5,
            intensity: 0.25,
            radius: 1.0,
        }
    }
}

/// Screen-space ambient occlusion configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SsaoSettings {
    /// Enables SSAO.
    pub enabled: bool,
    /// Sampling hemisphere radius in world units.
    pub radius: f32,
    /// Occlusion strength multiplier (1 = physically plausible, >1 exaggerated).
    pub intensity: f32,
    /// Depth bias in world units to avoid self-occlusion on flat surfaces.
    pub bias: f32,
}

impl Default for SsaoSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            radius: 0.5,
            intensity: 1.0,
            bias: 0.025,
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
}

/// Global per-view rendering settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderSettings {
    /// Linear exposure multiplier applied before tonemapping.
    pub exposure: f32,
    /// Tonemapping operator.
    pub tonemapper: Tonemapper,
    /// Multiplier for image-based (environment) lighting and the skybox.
    pub ibl_intensity: f32,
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
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            exposure: 1.0,
            tonemapper: Tonemapper::Aces,
            ibl_intensity: 1.0,
            show_skybox: true,
            clear_color: Vec3::new(0.05, 0.05, 0.06),
            bloom: BloomSettings::default(),
            ssao: SsaoSettings::default(),
            shadows: ShadowSettings::default(),
            fxaa: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_round_trip_preserves_everything() {
        let settings = RenderSettings {
            exposure: 1.7,
            tonemapper: Tonemapper::AgX,
            ibl_intensity: 0.3,
            show_skybox: false,
            clear_color: Vec3::new(0.1, 0.2, 0.3),
            bloom: BloomSettings {
                enabled: false,
                threshold: 2.0,
                knee: 0.1,
                intensity: 0.9,
                radius: 2.0,
            },
            ssao: SsaoSettings {
                enabled: false,
                radius: 1.5,
                intensity: 2.0,
                bias: 0.1,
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
            },
            fxaa: false,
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
