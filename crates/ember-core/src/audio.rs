//! Audio data shared by scenes and the project manifest.
//!
//! `ember-core` has no audio dependency, so these types are plain data: the
//! distance-attenuation model stored in [`crate::AudioSource`] components and
//! the mixer layout a project declares in `ember.project.ron`
//! ([`AudioProjectSettings`]). The runtime validates them and translates them
//! into `ember-audio` configuration when a game starts; invalid entries (an
//! unknown parent bus, a misspelled effect) are reported in the engine log
//! instead of failing the load, so a typo in the manifest never stops a game
//! from running.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// How a spatial sound gets quieter with distance from the listener.
///
/// `d` is the listener distance clamped to `min_distance..=max_distance`,
/// `r = (d - min) / (max - min)` and `f` the source's `rolloff_factor`.
/// Every model is 1 at or inside `min_distance` and silent at
/// `max_distance` (the amplitude models fade to silence over the last 10 %
/// of the range), so the engine can cull sounds beyond it without an
/// audible cut.
///
/// Scene files and JSON use the variant names like every other engine enum
/// (`Linear`, `Inverse`, `Exponential`; lowercase is accepted when reading),
/// scripts use the lowercase [`AudioRolloff::name`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioRolloff {
    /// Linear in decibels, `-60 dB * f * r`: the curve Ember used before
    /// attenuation models existed (kira's default), and still the default so
    /// existing games keep their mix.
    #[default]
    #[serde(alias = "linear_db")]
    LinearDb,
    /// `1 - f * r`: even loss of amplitude across the range (good for
    /// gameplay-critical cues that must stay readable).
    #[serde(alias = "linear")]
    Linear,
    /// `min / (min + f * (d - min))`: the natural "inverse distance" law;
    /// quieter at mid range than `LinearDb`.
    #[serde(alias = "inverse")]
    Inverse,
    /// `(d / min) ^ -f`: with `f = 1` the same curve as `Inverse`, with
    /// `f = 2` the steeper inverse-square law.
    #[serde(alias = "exponential")]
    Exponential,
}

impl AudioRolloff {
    /// Every model, in declaration order.
    pub const ALL: [AudioRolloff; 4] = [
        Self::LinearDb,
        Self::Linear,
        Self::Inverse,
        Self::Exponential,
    ];

    /// The snake_case name used in scene files and by scripts.
    pub fn name(self) -> &'static str {
        match self {
            Self::LinearDb => "linear_db",
            Self::Linear => "linear",
            Self::Inverse => "inverse",
            Self::Exponential => "exponential",
        }
    }

    /// Parses a model name (case-insensitive).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|m| m.name().eq_ignore_ascii_case(name))
    }
}

/// One effect on a mixer bus in the project manifest.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioEffectSettings {
    /// Effect kind: `low_pass`, `high_pass`, `compressor`, `delay` or
    /// `reverb`.
    pub kind: String,
    /// Parameter overrides by name (see `docs/audio.md` for each kind's
    /// parameters, units and ranges). Unspecified parameters keep their
    /// defaults.
    pub params: BTreeMap<String, f32>,
}

/// A mixer bus declared in the project manifest. Entries named after a
/// built-in bus (`master`, `music`, `sfx`, `voice`, `ui`) configure it;
/// any other name creates a project bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioBusSettings {
    /// Bus name: 1–32 characters of `a-z`, `0-9` and `_`.
    pub name: String,
    /// Parent bus the output is routed into (`master` when empty). Ignored
    /// for built-in buses, which always feed `master`.
    pub parent: String,
    /// Linear volume (1 = unchanged, 0 = silent, at most 4 ≈ +12 dB).
    pub volume: f32,
    /// Volume in decibels; overrides `volume` when set (0 dB = unchanged,
    /// -60 dB or less = silent, at most +12 dB).
    pub volume_db: Option<f32>,
    /// Start muted.
    pub muted: bool,
    /// Pause this bus while the game is paused (time scale 0 or the editor's
    /// pause). Built-in default: everything but `ui` and `master`.
    pub pausable: Option<bool>,
    /// Echo time of the bus's `delay` effect in seconds (0.01–4). Fixed when
    /// the bus is created; scripts can change the delay's feedback and mix.
    pub delay_time: f32,
    /// Effects enabled when the game starts (scripts can add more).
    pub effects: Vec<AudioEffectSettings>,
}

impl Default for AudioBusSettings {
    fn default() -> Self {
        Self {
            name: String::new(),
            parent: String::new(),
            volume: 1.0,
            volume_db: None,
            muted: false,
            pausable: None,
            delay_time: 0.35,
            effects: Vec::new(),
        }
    }
}

/// The `audio` section of the project manifest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioProjectSettings {
    /// Maximum simultaneously audible voices (8–256). Past the limit a new
    /// sound steals the lowest-priority, oldest voice.
    pub max_voices: u32,
    /// Clips at least this long (seconds) are streamed from disk instead of
    /// being decoded into memory, unless a source forces either mode.
    pub stream_min_seconds: f32,
    /// Most voices streaming at once (1–64). Each stream runs a decode
    /// thread and holds 0.4–1.8 MB; further streams wait virtual.
    pub max_streams: u32,
    /// Bus configuration (built-in overrides and project buses).
    pub buses: Vec<AudioBusSettings>,
}

impl Default for AudioProjectSettings {
    fn default() -> Self {
        Self {
            max_voices: 256,
            stream_min_seconds: 10.0,
            max_streams: 16,
            buses: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolloff_names_round_trip() {
        for m in AudioRolloff::ALL {
            assert_eq!(AudioRolloff::from_name(m.name()), Some(m));
        }
        assert_eq!(
            AudioRolloff::from_name("LINEAR"),
            Some(AudioRolloff::Linear)
        );
        assert_eq!(AudioRolloff::from_name("cubic"), None);
        assert_eq!(AudioRolloff::default(), AudioRolloff::LinearDb);
    }

    #[test]
    fn settings_parse_from_ron_with_defaults() {
        let text = r#"(
            max_voices: 64,
            buses: [
                (name: "ambience", parent: "sfx", volume_db: Some(-6.0), effects: [
                    (kind: "low_pass", params: {"cutoff": 800.0}),
                ]),
                (name: "ui", pausable: Some(false)),
            ],
        )"#;
        let s: AudioProjectSettings = ron::from_str(text).unwrap();
        assert_eq!(s.max_voices, 64);
        assert_eq!(s.stream_min_seconds, 10.0);
        assert_eq!(s.buses.len(), 2);
        let amb = &s.buses[0];
        assert_eq!(amb.parent, "sfx");
        assert_eq!(amb.volume, 1.0);
        assert_eq!(amb.volume_db, Some(-6.0));
        assert_eq!(amb.pausable, None);
        assert_eq!(amb.effects[0].kind, "low_pass");
        assert_eq!(amb.effects[0].params.get("cutoff"), Some(&800.0));
        assert_eq!(s.buses[1].pausable, Some(false));
        let empty: AudioProjectSettings = ron::from_str("()").unwrap();
        assert_eq!(empty, AudioProjectSettings::default());
    }
}
