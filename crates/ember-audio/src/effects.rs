//! Mixer bus effects.
//!
//! kira only accepts effects while a track is being built, but games want to
//! switch a low-pass on the music when the player dives underwater or add
//! reverb when entering a cave — and rebuilding a track would cut off every
//! sound playing through it. Every bus track is therefore built with five
//! effect *positions* in the fixed order `high_pass → low_pass → compressor
//! → delay → reverb`. A position is an empty bypass wrapper until its effect
//! is enabled, so an idle bus costs no effect processing at all; enabling
//! hands a freshly built effect to the audio thread (blending in from dry),
//! disabling blends it out and then releases it.
//!
//! Parameters are validated here against a static table ([`ParamSpec`]):
//! non-finite values are rejected and finite ones clamped to the documented
//! range, so a script can never push a filter into an unstable state.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kira::effect::compressor::{CompressorBuilder, CompressorHandle};
use kira::effect::delay::{DelayBuilder, DelayHandle};
use kira::effect::filter::{FilterBuilder, FilterHandle, FilterMode};
use kira::effect::reverb::{ReverbBuilder, ReverbHandle};
use kira::effect::{Effect, EffectBuilder};
use kira::info::Info;
use kira::track::TrackBuilder;
use kira::{Decibels, Frame, Mix, Tween};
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

/// A builder that effects can be added to (a bus track).
pub(crate) trait ChainTarget {
    fn add_built(&mut self, effect: Box<dyn Effect>);
}

impl ChainTarget for TrackBuilder {
    fn add_built(&mut self, effect: Box<dyn Effect>) {
        self.add_built_effect(effect);
    }
}

enum EffectHandle {
    Filter(FilterHandle),
    Compressor(CompressorHandle),
    Delay(DelayHandle),
    Reverb(ReverbHandle),
}

/// Messages between a [`Slot`] (game thread) and its [`Bypass`] (audio
/// thread). The audio thread only ever `try_lock`s, so it never blocks.
#[derive(Default)]
struct Exchange {
    /// A freshly built effect to start running.
    incoming: Option<Box<dyn Effect>>,
    /// Stop running the current effect.
    release: bool,
    /// An effect the audio thread stopped running, handed back so it is
    /// freed on the game thread rather than in the audio callback.
    outgoing: Option<Box<dyn Effect>>,
}

/// One effect position of a bus track. While the effect is disabled the
/// position holds no effect at all and costs nothing to process.
struct Bypass {
    exchange: Arc<Mutex<Exchange>>,
    inner: Option<Box<dyn Effect>>,
    sample_rate: u32,
    buffer_size: usize,
}

impl Effect for Bypass {
    fn init(&mut self, sample_rate: u32, internal_buffer_size: usize) {
        self.sample_rate = sample_rate;
        self.buffer_size = internal_buffer_size;
        if let Some(inner) = &mut self.inner {
            inner.init(sample_rate, internal_buffer_size);
        }
    }

    fn on_change_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
        if let Some(inner) = &mut self.inner {
            inner.on_change_sample_rate(sample_rate);
        }
    }

    fn on_start_processing(&mut self) {
        if let Ok(mut x) = self.exchange.try_lock()
            && x.outgoing.is_none()
        {
            if x.release {
                x.release = false;
                x.outgoing = self.inner.take();
            }
            if x.outgoing.is_none()
                && let Some(mut fresh) = x.incoming.take()
            {
                fresh.init(self.sample_rate, self.buffer_size);
                x.outgoing = self.inner.replace(fresh);
            }
        }
        if let Some(inner) = &mut self.inner {
            inner.on_start_processing();
        }
    }

    fn process(&mut self, input: &mut [Frame], dt: f64, info: &Info<'_>) {
        if let Some(inner) = &mut self.inner {
            inner.process(input, dt, info);
        }
    }
}

/// Seconds an effect keeps running after it was disabled: its mix tweens to
/// dry first, then it is released.
const RELEASE_AFTER: f32 = 0.1;

struct Slot {
    kind: EffectKind,
    enabled: bool,
    values: Vec<f32>,
    /// Handle of the effect currently running (or about to run).
    handle: Option<EffectHandle>,
    /// Link to the audio-thread position; `None` without a track.
    exchange: Option<Arc<Mutex<Exchange>>>,
    /// Countdown until a disabled effect is released.
    release_in: Option<f32>,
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

    /// Builds a kira effect with the current parameters and the given mix.
    fn build(&self, mix: Mix, delay_time: f32) -> (Box<dyn Effect>, EffectHandle) {
        let v = |name: &str| f64::from(self.value(name));
        match self.kind {
            EffectKind::HighPass | EffectKind::LowPass => {
                let mode = if self.kind == EffectKind::HighPass {
                    FilterMode::HighPass
                } else {
                    FilterMode::LowPass
                };
                let (e, h) = FilterBuilder::new()
                    .mode(mode)
                    .cutoff(v("cutoff"))
                    .resonance(v("resonance"))
                    .mix(mix)
                    .build();
                (e, EffectHandle::Filter(h))
            }
            EffectKind::Compressor => {
                let (e, h) = CompressorBuilder::new()
                    .threshold(v("threshold"))
                    .ratio(v("ratio"))
                    .attack_duration(Duration::from_secs_f64(v("attack")))
                    .release_duration(Duration::from_secs_f64(v("release")))
                    .makeup_gain(Decibels(self.value("makeup_gain")))
                    .mix(mix)
                    .build();
                (e, EffectHandle::Compressor(h))
            }
            EffectKind::Delay => {
                let (e, h) = DelayBuilder::new()
                    .delay_time(Duration::from_secs_f64(f64::from(delay_time)))
                    .feedback(Decibels(self.value("feedback")))
                    .mix(mix)
                    .build();
                (e, EffectHandle::Delay(h))
            }
            EffectKind::Reverb => {
                let (e, h) = ReverbBuilder::new()
                    .feedback(v("feedback"))
                    .damping(v("damping"))
                    .stereo_width(v("stereo_width"))
                    .mix(mix)
                    .build();
                (e, EffectHandle::Reverb(h))
            }
        }
    }

    /// Sends one parameter (or the mix) to the running kira effect.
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

/// The effect chain of one bus.
///
/// Only enabled effects run: disabled positions are empty [`Bypass`]
/// wrappers that cost nothing. Enabling an effect at runtime sends a freshly
/// built effect (starting fully dry, then tweening to its mix) to the audio
/// thread, so sounds playing through the bus are never interrupted and no
/// stale reverb tail from an earlier use leaks out. Disabling tweens the mix
/// to dry and releases the effect shortly after.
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
                    exchange: None,
                    release_in: None,
                })
                .collect(),
            delay_time,
        }
    }

    /// Echo time of the delay effect (seconds).
    pub(crate) fn delay_time(&self) -> f32 {
        self.delay_time
    }

    /// Adds the effect positions to a track builder; enabled effects start
    /// running immediately.
    pub(crate) fn install(&mut self, target: &mut dyn ChainTarget) {
        let delay_time = self.delay_time;
        for slot in &mut self.slots {
            let exchange = Arc::new(Mutex::new(Exchange::default()));
            let inner = if slot.enabled {
                let (effect, handle) = slot.build(slot.live_mix(), delay_time);
                slot.handle = Some(handle);
                Some(effect)
            } else {
                slot.handle = None;
                None
            };
            target.add_built(Box::new(Bypass {
                exchange: exchange.clone(),
                inner,
                sample_rate: 48_000,
                buffer_size: 128,
            }));
            slot.exchange = Some(exchange);
            slot.release_in = None;
        }
    }

    /// Drops the kira links (the track they belonged to is gone).
    pub(crate) fn detach(&mut self) {
        for slot in &mut self.slots {
            slot.handle = None;
            slot.exchange = None;
            slot.release_in = None;
        }
    }

    fn slot(&self, kind: EffectKind) -> &Slot {
        &self.slots[kind.index()]
    }

    fn slot_mut(&mut self, kind: EffectKind) -> &mut Slot {
        &mut self.slots[kind.index()]
    }

    /// Enables or disables an effect.
    pub(crate) fn set_enabled(&mut self, kind: EffectKind, enabled: bool) {
        let delay_time = self.delay_time;
        let slot = self.slot_mut(kind);
        if slot.enabled == enabled {
            return;
        }
        slot.enabled = enabled;
        if !enabled {
            slot.push("mix");
            if slot.handle.is_some() {
                slot.release_in = Some(RELEASE_AFTER);
            }
            return;
        }
        if slot.handle.is_some() && slot.release_in.take().is_some() {
            // Still running (disabled moments ago): just blend back in.
            slot.push("mix");
            return;
        }
        let Some(exchange) = slot.exchange.clone() else {
            return;
        };
        let (effect, handle) = slot.build(Mix::DRY, delay_time);
        match exchange.lock() {
            Ok(mut x) => {
                // A pending, never-started effect is simply replaced.
                x.incoming = Some(effect);
                x.release = false;
            }
            Err(_) => {
                log::error!(
                    "audio effect exchange poisoned; `{}` stays off",
                    kind.name()
                );
                return;
            }
        }
        slot.handle = Some(handle);
        slot.push("mix");
    }

    /// Is the effect enabled?
    pub(crate) fn is_enabled(&self, kind: EffectKind) -> bool {
        self.slot(kind).enabled
    }

    /// Number of effects currently running on the audio thread (enabled or
    /// still fading out).
    pub(crate) fn running(&self) -> usize {
        self.slots.iter().filter(|s| s.handle.is_some()).count()
    }

    /// Releases disabled effects whose fade-out finished and frees effects
    /// the audio thread handed back. Called every frame with real time.
    pub(crate) fn update(&mut self, dt: f32) {
        for slot in &mut self.slots {
            if let Some(left) = &mut slot.release_in {
                *left -= dt;
                if *left <= 0.0 {
                    slot.release_in = None;
                    slot.handle = None;
                    if let Some(x) = &slot.exchange
                        && let Ok(mut x) = x.lock()
                    {
                        x.release = true;
                        x.incoming = None;
                    }
                }
            }
            if let Some(x) = &slot.exchange
                && let Ok(mut x) = x.try_lock()
            {
                // Dropped here, on the game thread.
                drop(x.outgoing.take());
            }
        }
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
