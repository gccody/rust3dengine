//! Mixer bus effects.
//!
//! kira only accepts effects while a track is being built, but games want to
//! switch a low-pass on the music when the player dives underwater or add
//! reverb when entering a cave. Every bus therefore carries the complete,
//! fixed chain `high_pass → low_pass → compressor → delay → reverb`, built
//! once with the bus. "Adding" an effect blends its wet signal in (its `mix`
//! parameter), "removing" it tweens the mix back to fully dry, so effects can
//! come and go at any time without clicks and without rebuilding tracks
//! (which would cut off every sound playing through the bus).
//!
//! Parameters are validated here against a static table ([`ParamSpec`]):
//! non-finite values are rejected and finite ones clamped to the documented
//! range, so a script can never push a filter into an unstable state.

use std::time::Duration;

use kira::effect::compressor::{CompressorBuilder, CompressorHandle};
use kira::effect::delay::{DelayBuilder, DelayHandle};
use kira::effect::filter::{FilterBuilder, FilterHandle, FilterMode};
use kira::effect::reverb::{ReverbBuilder, ReverbHandle};
use kira::track::{MainTrackBuilder, TrackBuilder};
use kira::{Decibels, Mix, Tween};
use serde::Serialize;

/// Tween used when effects are enabled, disabled or retuned (long enough to
/// avoid zipper noise and clicks, short enough to feel immediate).
const EFFECT_TWEEN: Duration = Duration::from_millis(20);

/// Shortest and longest echo time of the per-bus delay (seconds).
pub const DELAY_TIME_RANGE: (f32, f32) = (0.01, 4.0);

/// The effects every bus offers, in processing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    /// Removes frequencies below `cutoff` (thin out rumble, radio voice).
    HighPass,
    /// Removes frequencies above `cutoff` (muffled, underwater, behind walls).
    LowPass,
    /// Evens out loudness above `threshold` (glue for busy SFX mixes).
    Compressor,
    /// Echo with a fixed time per bus (`delay_time` in the manifest).
    Delay,
    /// Room reverberation.
    Reverb,
}

/// One tunable parameter of an effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamSpec {
    /// Parameter name as used by scripts and the manifest.
    pub name: &'static str,
    /// Smallest accepted value (smaller finite values are clamped).
    pub min: f32,
    /// Largest accepted value (larger finite values are clamped).
    pub max: f32,
    /// Value a fresh bus starts with.
    pub default: f32,
    /// Unit, for documentation and error messages.
    pub unit: &'static str,
}

const fn p(name: &'static str, min: f32, max: f32, default: f32, unit: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        min,
        max,
        default,
        unit,
    }
}

const HIGH_PASS: &[ParamSpec] = &[
    p("cutoff", 20.0, 20_000.0, 200.0, "Hz"),
    p("resonance", 0.0, 1.0, 0.0, ""),
    p("mix", 0.0, 1.0, 1.0, ""),
];
const LOW_PASS: &[ParamSpec] = &[
    p("cutoff", 20.0, 20_000.0, 1500.0, "Hz"),
    p("resonance", 0.0, 1.0, 0.0, ""),
    p("mix", 0.0, 1.0, 1.0, ""),
];
const COMPRESSOR: &[ParamSpec] = &[
    p("threshold", -60.0, 0.0, -18.0, "dB"),
    p("ratio", 1.0, 20.0, 4.0, ":1"),
    p("attack", 0.0001, 1.0, 0.01, "s"),
    p("release", 0.001, 5.0, 0.15, "s"),
    p("makeup_gain", -24.0, 24.0, 0.0, "dB"),
    p("mix", 0.0, 1.0, 1.0, ""),
];
const DELAY: &[ParamSpec] = &[
    p("feedback", -60.0, 0.0, -6.0, "dB"),
    p("mix", 0.0, 1.0, 0.35, ""),
];
const REVERB: &[ParamSpec] = &[
    p("feedback", 0.0, 0.99, 0.85, ""),
    p("damping", 0.0, 1.0, 0.3, ""),
    p("stereo_width", 0.0, 1.0, 1.0, ""),
    p("mix", 0.0, 1.0, 0.3, ""),
];

impl EffectKind {
    /// Every effect in processing order.
    pub const ALL: [EffectKind; 5] = [
        Self::HighPass,
        Self::LowPass,
        Self::Compressor,
        Self::Delay,
        Self::Reverb,
    ];

    /// The snake_case name used by scripts and the manifest.
    pub fn name(self) -> &'static str {
        match self {
            Self::HighPass => "high_pass",
            Self::LowPass => "low_pass",
            Self::Compressor => "compressor",
            Self::Delay => "delay",
            Self::Reverb => "reverb",
        }
    }

    /// Parses an effect name (case-insensitive).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.name().eq_ignore_ascii_case(name))
    }

    /// The effect's parameters.
    pub fn params(self) -> &'static [ParamSpec] {
        match self {
            Self::HighPass => HIGH_PASS,
            Self::LowPass => LOW_PASS,
            Self::Compressor => COMPRESSOR,
            Self::Delay => DELAY,
            Self::Reverb => REVERB,
        }
    }

    /// Index of a parameter in [`EffectKind::params`].
    pub fn param_index(self, name: &str) -> Option<usize> {
        self.params().iter().position(|p| p.name == name)
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// A builder that effects can be added to (a bus track or the main track).
pub(crate) trait ChainTarget {
    fn add_filter(&mut self, builder: FilterBuilder) -> FilterHandle;
    fn add_compressor(&mut self, builder: CompressorBuilder) -> CompressorHandle;
    fn add_delay(&mut self, builder: DelayBuilder) -> DelayHandle;
    fn add_reverb(&mut self, builder: ReverbBuilder) -> ReverbHandle;
}

macro_rules! chain_target {
    ($ty:ty) => {
        impl ChainTarget for $ty {
            fn add_filter(&mut self, builder: FilterBuilder) -> FilterHandle {
                self.add_effect(builder)
            }
            fn add_compressor(&mut self, builder: CompressorBuilder) -> CompressorHandle {
                self.add_effect(builder)
            }
            fn add_delay(&mut self, builder: DelayBuilder) -> DelayHandle {
                self.add_effect(builder)
            }
            fn add_reverb(&mut self, builder: ReverbBuilder) -> ReverbHandle {
                self.add_effect(builder)
            }
        }
    };
}

chain_target!(TrackBuilder);
chain_target!(MainTrackBuilder);

enum EffectHandle {
    Filter(FilterHandle),
    Compressor(CompressorHandle),
    Delay(DelayHandle),
    Reverb(ReverbHandle),
}

struct Slot {
    kind: EffectKind,
    enabled: bool,
    values: Vec<f32>,
    handle: Option<EffectHandle>,
}

impl Slot {
    fn value(&self, name: &str) -> f32 {
        self.kind
            .param_index(name)
            .and_then(|i| self.values.get(i).copied())
            .unwrap_or(0.0)
    }

    /// The mix the kira effect should currently use.
    fn live_mix(&self) -> Mix {
        if self.enabled {
            Mix(self.value("mix"))
        } else {
            Mix::DRY
        }
    }

    /// Sends one parameter (or the mix) to the kira effect.
    fn push(&mut self, name: &str) {
        let tween = Tween {
            duration: EFFECT_TWEEN,
            ..Tween::default()
        };
        let mix = self.live_mix();
        let value = self.value(name);
        let v = f64::from(value);
        let secs = Duration::from_secs_f64(v.max(0.0));
        let Some(handle) = &mut self.handle else {
            return;
        };
        if name == "mix" {
            match handle {
                EffectHandle::Filter(h) => h.set_mix(mix, tween),
                EffectHandle::Compressor(h) => h.set_mix(mix, tween),
                EffectHandle::Delay(h) => h.set_mix(mix, tween),
                EffectHandle::Reverb(h) => h.set_mix(mix, tween),
            }
            return;
        }
        match (handle, name) {
            (EffectHandle::Filter(h), "cutoff") => h.set_cutoff(v, tween),
            (EffectHandle::Filter(h), "resonance") => h.set_resonance(v, tween),
            (EffectHandle::Compressor(h), "threshold") => h.set_threshold(v, tween),
            (EffectHandle::Compressor(h), "ratio") => h.set_ratio(v, tween),
            (EffectHandle::Compressor(h), "attack") => h.set_attack_duration(secs, tween),
            (EffectHandle::Compressor(h), "release") => h.set_release_duration(secs, tween),
            (EffectHandle::Compressor(h), "makeup_gain") => {
                h.set_makeup_gain(Decibels(value), tween);
            }
            (EffectHandle::Delay(h), "feedback") => h.set_feedback(Decibels(value), tween),
            (EffectHandle::Reverb(h), "feedback") => h.set_feedback(v, tween),
            (EffectHandle::Reverb(h), "damping") => h.set_damping(v, tween),
            (EffectHandle::Reverb(h), "stereo_width") => h.set_stereo_width(v, tween),
            _ => {}
        }
    }
}

/// The fixed effect chain of one bus.
pub(crate) struct EffectChain {
    slots: Vec<Slot>,
    delay_time: f32,
}

impl EffectChain {
    /// A chain with default parameters and every effect disabled.
    pub(crate) fn new(delay_time: f32) -> Self {
        let delay_time = if delay_time.is_finite() {
            delay_time.clamp(DELAY_TIME_RANGE.0, DELAY_TIME_RANGE.1)
        } else {
            0.35
        };
        Self {
            slots: EffectKind::ALL
                .into_iter()
                .map(|kind| Slot {
                    kind,
                    enabled: false,
                    values: kind.params().iter().map(|p| p.default).collect(),
                    handle: None,
                })
                .collect(),
            delay_time,
        }
    }

    /// Echo time of the delay effect (seconds).
    pub(crate) fn delay_time(&self) -> f32 {
        self.delay_time
    }

    /// Builds the kira effects into a track builder with the current
    /// parameters (disabled effects start fully dry).
    pub(crate) fn install(&mut self, target: &mut dyn ChainTarget) {
        let delay_time = Duration::from_secs_f64(f64::from(self.delay_time));
        for slot in &mut self.slots {
            let mix = slot.live_mix();
            let v = |name: &str| f64::from(slot.value(name));
            let handle = match slot.kind {
                EffectKind::HighPass | EffectKind::LowPass => {
                    let mode = if slot.kind == EffectKind::HighPass {
                        FilterMode::HighPass
                    } else {
                        FilterMode::LowPass
                    };
                    EffectHandle::Filter(
                        target.add_filter(
                            FilterBuilder::new()
                                .mode(mode)
                                .cutoff(v("cutoff"))
                                .resonance(v("resonance"))
                                .mix(mix),
                        ),
                    )
                }
                EffectKind::Compressor => EffectHandle::Compressor(
                    target.add_compressor(
                        CompressorBuilder::new()
                            .threshold(v("threshold"))
                            .ratio(v("ratio"))
                            .attack_duration(Duration::from_secs_f64(v("attack")))
                            .release_duration(Duration::from_secs_f64(v("release")))
                            .makeup_gain(Decibels(slot.value("makeup_gain")))
                            .mix(mix),
                    ),
                ),
                EffectKind::Delay => EffectHandle::Delay(
                    target.add_delay(
                        DelayBuilder::new()
                            .delay_time(delay_time)
                            .feedback(Decibels(slot.value("feedback")))
                            .mix(mix),
                    ),
                ),
                EffectKind::Reverb => EffectHandle::Reverb(
                    target.add_reverb(
                        ReverbBuilder::new()
                            .feedback(v("feedback"))
                            .damping(v("damping"))
                            .stereo_width(v("stereo_width"))
                            .mix(mix),
                    ),
                ),
            };
            slot.handle = Some(handle);
        }
    }

    /// Drops the kira handles (the track they belonged to is gone).
    pub(crate) fn detach(&mut self) {
        for slot in &mut self.slots {
            slot.handle = None;
        }
    }

    fn slot(&self, kind: EffectKind) -> &Slot {
        &self.slots[kind.index()]
    }

    fn slot_mut(&mut self, kind: EffectKind) -> &mut Slot {
        &mut self.slots[kind.index()]
    }

    /// Enables or disables an effect (blends its wet signal in or out).
    pub(crate) fn set_enabled(&mut self, kind: EffectKind, enabled: bool) {
        let slot = self.slot_mut(kind);
        if slot.enabled != enabled {
            slot.enabled = enabled;
            slot.push("mix");
        }
    }

    /// Is the effect enabled?
    pub(crate) fn is_enabled(&self, kind: EffectKind) -> bool {
        self.slot(kind).enabled
    }

    /// Sets a parameter. `value` must already be finite; it is clamped to the
    /// parameter's range. Returns the stored value, or `None` for an unknown
    /// parameter.
    pub(crate) fn set_param(&mut self, kind: EffectKind, name: &str, value: f32) -> Option<f32> {
        let index = kind.param_index(name)?;
        let spec = kind.params()[index];
        let clamped = value.clamp(spec.min, spec.max);
        let slot = self.slot_mut(kind);
        slot.values[index] = clamped;
        slot.push(spec.name);
        Some(clamped)
    }

    /// Current value of a parameter.
    pub(crate) fn param(&self, kind: EffectKind, name: &str) -> Option<f32> {
        let index = kind.param_index(name)?;
        self.slot(kind).values.get(index).copied()
    }

    /// Enabled effects with their parameters (for state reports).
    pub(crate) fn enabled(&self) -> impl Iterator<Item = (EffectKind, Vec<(&'static str, f32)>)> {
        self.slots.iter().filter(|s| s.enabled).map(|s| {
            (
                s.kind,
                s.kind
                    .params()
                    .iter()
                    .zip(&s.values)
                    .map(|(p, v)| (p.name, *v))
                    .collect(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_tables_are_consistent() {
        for kind in EffectKind::ALL {
            assert_eq!(EffectKind::from_name(kind.name()), Some(kind));
            assert!(kind.param_index("mix").is_some(), "{kind:?} has a mix");
            for spec in kind.params() {
                assert!(
                    spec.min <= spec.default && spec.default <= spec.max,
                    "{spec:?}"
                );
            }
        }
        assert_eq!(EffectKind::from_name("LOW_PASS"), Some(EffectKind::LowPass));
        assert_eq!(EffectKind::from_name("chorus"), None);
        assert_eq!(
            EffectKind::ALL[EffectKind::Reverb.index()],
            EffectKind::Reverb
        );
    }

    #[test]
    fn chain_enables_and_clamps_without_a_backend() {
        let mut chain = EffectChain::new(f32::NAN);
        assert_eq!(chain.delay_time(), 0.35);
        assert_eq!(EffectChain::new(100.0).delay_time(), DELAY_TIME_RANGE.1);
        assert!(!chain.is_enabled(EffectKind::LowPass));
        chain.set_enabled(EffectKind::LowPass, true);
        assert!(chain.is_enabled(EffectKind::LowPass));
        assert_eq!(
            chain.set_param(EffectKind::LowPass, "cutoff", 50_000.0),
            Some(20_000.0)
        );
        assert_eq!(chain.param(EffectKind::LowPass, "cutoff"), Some(20_000.0));
        assert_eq!(chain.set_param(EffectKind::LowPass, "drive", 1.0), None);
        assert_eq!(chain.param(EffectKind::Reverb, "nope"), None);
        let enabled: Vec<_> = chain.enabled().collect();
        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].0, EffectKind::LowPass);
        chain.set_enabled(EffectKind::LowPass, false);
        assert_eq!(chain.enabled().count(), 0);
        chain.detach();
    }
}
