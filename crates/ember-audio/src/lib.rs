//! # ember-audio
//!
//! Audio playback, mixing and spatial sound for Ember, built on `kira`.
//!
//! [`Audio`] owns the clip cache, a listener, a tree of mixer buses and the
//! set of playing *voices*:
//!
//! * **Clips** ([`clip`]) are decoded into memory when short and *streamed*
//!   from disk when long (music, ambience), chosen by duration or forced per
//!   source. Streams are probed and validated once at load and decoded by
//!   Ember's own decoder ([`decoder`]) on kira's decode threads; the number
//!   of concurrent streams is capped. The cache is cleared on scene changes
//!   except for clips still playing or pinned with
//!   [`Audio::set_clip_keep_loaded`].
//! * **Buses** ([`bus`]) — `master`, `music`, `sfx`, `voice`, `ui` plus
//!   project buses — each have a volume (linear or dB, with fades), mute,
//!   pausability and effects that only cost CPU while enabled ([`effects`]).
//! * **Voices** ([`voice`]) carry a priority; past the voice limit the least
//!   important voices become *virtual* (silent but tracked) and come back
//!   when a slot frees up. Voices fade in and out, pause with their bus when
//!   the game pauses and resume at the same position.
//! * **3D** ([`spatial`]): distance attenuation models, directional cones
//!   and doppler computed per frame from listener and emitter motion.
//!
//! When no audio device is available (CI, headless servers) [`Audio::new`]
//! falls back to kira's mock backend: the whole mixer graph still runs and
//! every voice is also tracked *logically* (position, fades, gains), so game
//! logic, tests and the `audio.state` report behave identically with and
//! without sound hardware.

pub mod bus;
pub mod clip;
pub mod decoder;
mod driver;
pub mod effects;
pub mod spatial;
pub mod state;
pub mod voice;

use std::collections::BTreeMap;
use std::time::Duration;

use glam::{Quat, Vec3};
use kira::listener::ListenerHandle;
use kira::{Decibels, Tween};

pub use bus::{BusConfig, EffectConfig};
pub use clip::{ClipSource, LoadMode};
pub use decoder::{AudioFormat, StreamError};
pub use effects::{EffectKind, ParamSpec};
pub use spatial::{Attenuation, Cone, Rolloff};
pub use state::AudioState;
pub use voice::InstancePolicy;

use crate::bus::{BUILTIN_BUSES, MASTER, valid_bus_name};
use crate::clip::Clip;
use crate::driver::Driver;
use crate::spatial::VelocityTracker;
use crate::voice::{InstanceLimit, Voice};

/// Hard upper bound of simultaneously audible voices.
pub const MAX_VOICES: usize = 256;
/// Smallest configurable voice limit.
pub const MIN_VOICES: usize = 8;
/// Most buses (built-in and project) a game can have.
pub const MAX_BUSES: usize = 40;
/// Default limit of concurrently streaming voices (each runs a decode
/// thread).
pub const DEFAULT_MAX_STREAMS: usize = 16;
/// Highest configurable stream limit.
pub const MAX_STREAMS: usize = 64;
/// Most clips with an instance limit ([`Audio::set_clip_max_instances`]).
pub const MAX_CLIP_LIMITS: usize = 4096;

/// Errors produced by the audio system.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AudioError {
    /// The clip has not been loaded.
    #[error("audio clip `{0}` is not loaded")]
    UnknownClip(String),
    /// The clip could not be decoded.
    #[error("cannot decode audio clip `{path}`: {message}")]
    Decode {
        /// Asset path.
        path: String,
        /// Decoder message.
        message: String,
    },
    /// The backend refused to play the sound (resource limits).
    #[error("cannot play `{path}`: {message}")]
    Playback {
        /// Asset path.
        path: String,
        /// Backend message.
        message: String,
    },
    /// No bus has this name.
    #[error("unknown audio bus `{name}` (buses: {known})")]
    UnknownBus {
        /// Requested name.
        name: String,
        /// Existing bus names.
        known: String,
    },
    /// A bus could not be created.
    #[error("invalid audio bus `{name}`: {message}")]
    InvalidBus {
        /// Bus name.
        name: String,
        /// What is wrong.
        message: String,
    },
    /// No effect has this name.
    #[error("unknown audio effect `{name}` (effects: {known})")]
    UnknownEffect {
        /// Requested name.
        name: String,
        /// Valid effect names.
        known: String,
    },
    /// The effect has no such parameter.
    #[error("effect `{effect}` has no parameter `{param}` (parameters: {known})")]
    UnknownParam {
        /// Effect name.
        effect: String,
        /// Requested parameter.
        param: String,
        /// Valid parameters.
        known: String,
    },
    /// A numeric argument is not finite or out of its domain.
    #[error("{what} must be a finite, valid number, got {value}")]
    InvalidValue {
        /// What the value is.
        what: String,
        /// The rejected value.
        value: String,
    },
    /// The clip cannot be unloaded while voices use it.
    #[error("audio clip `{path}` is used by {voices} playing voice(s)")]
    ClipInUse {
        /// Asset path.
        path: String,
        /// Voices using it.
        voices: usize,
    },
    /// The operation needs a spatial voice.
    #[error("voice {0} is not spatial")]
    NotSpatial(u64),
    /// Too many voices (real and virtual) are alive.
    #[error(
        "too many sounds playing (at most {limit} voices, including silent ones); is a script starting sounds every frame?"
    )]
    VoiceLimit {
        /// The voice cap.
        limit: usize,
    },
}

/// Identifies a playing sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VoiceId(pub u64);

impl VoiceId {
    /// A voice that never plays (returned when an instance limit refuses a
    /// sound); every operation on it is a no-op.
    pub const NONE: VoiceId = VoiceId(0);
}

/// Parameters for starting playback.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayParams {
    /// Linear volume (1 = unchanged, clamped to 0..=4).
    pub volume: f32,
    /// Playback rate (1 = unchanged; affects pitch).
    pub pitch: f32,
    /// Loop forever.
    pub looping: bool,
    /// World position for spatial playback; `None` plays non-spatially.
    pub position: Option<Vec3>,
    /// Facing direction of a spatial voice (for its cone).
    pub direction: Vec3,
    /// Bus to play on (`sfx` when empty).
    pub bus: String,
    /// Priority (-1000..=1000, higher wins when voices run out).
    pub priority: i32,
    /// Fade-in time in seconds.
    pub fade_in: f32,
    /// Most simultaneous voices of this clip (0 = the clip's limit, see
    /// [`Audio::set_clip_max_instances`]).
    pub max_instances: u32,
    /// What happens past `max_instances`.
    pub instance_policy: InstancePolicy,
    /// Distance attenuation of a spatial voice.
    pub attenuation: Attenuation,
    /// Directivity cone of a spatial voice.
    pub cone: Cone,
    /// Doppler strength of a spatial voice (0 = off, 1 = physical).
    pub doppler: f32,
    /// Keep playing across scene changes.
    pub persistent: bool,
    /// Owner tag shown in state reports (the runtime stores the entity id).
    pub owner: Option<u64>,
    /// Where in the clip to start, in seconds (clamped to the clip; negative or not finite:
    /// the beginning). The editor's timeline uses it to join a sequence's sounds part-way
    /// through and to play short scrub grains from the playhead.
    pub start: f64,
}

impl Default for PlayParams {
    fn default() -> Self {
        Self {
            volume: 1.0,
            pitch: 1.0,
            looping: false,
            position: None,
            direction: Vec3::NEG_Z,
            bus: String::new(),
            priority: 0,
            fade_in: 0.0,
            max_instances: 0,
            instance_policy: InstancePolicy::RecycleOldest,
            attenuation: Attenuation::default(),
            cone: Cone::default(),
            doppler: 0.0,
            persistent: false,
            owner: None,
            start: 0.0,
        }
    }
}

/// Lowest playback rate accepted by [`Audio::set_voice_pitch`].
pub const MIN_PITCH: f32 = 0.05;
/// Highest playback rate accepted by [`Audio::set_voice_pitch`].
pub const MAX_PITCH: f32 = 8.0;

/// A sound clip decoded (or, for long clips, probed and validated for
/// streaming) by [`decode_clip`] and cached with [`Audio::insert_clip`].
/// Decoding is the expensive part of loading a sound and needs no audio
/// device, so loaders run it off the main thread.
pub struct DecodedClip(Clip);

impl DecodedClip {
    /// How long the clip plays.
    pub fn duration(&self) -> Duration {
        clip::duration_of(&self.0)
    }
}

impl std::fmt::Debug for DecodedClip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedClip")
            .field("duration", &self.0.duration)
            .field("streamed", &self.0.streamed())
            .finish()
    }
}

/// Decodes a clip (wav, ogg, mp3, flac) from encoded bytes. Thread-safe.
/// Clips at least `stream_min_seconds` long (see
/// [`AudioConfig::stream_min_seconds`]) are validated and kept encoded for
/// streaming instead, as [`Audio::load_clip`] does.
pub fn decode_clip(
    path: &str,
    bytes: Vec<u8>,
    stream_min_seconds: f64,
) -> Result<DecodedClip, AudioError> {
    clip::load(
        path,
        ClipSource::Bytes(bytes),
        LoadMode::Auto,
        stream_min_seconds,
    )
    .map(DecodedClip)
}

/// Converts linear amplitude to decibels (silence, -60 dB, at or below
/// 0.001).
pub fn linear_to_db(volume: f32) -> f32 {
    if !volume.is_finite() || volume <= 0.001 {
        Decibels::SILENCE.0
    } else {
        (20.0 * volume.log10()).max(Decibels::SILENCE.0)
    }
}

/// Converts decibels to linear amplitude (0 at or below -60 dB).
pub fn db_to_linear(db: f32) -> f32 {
    if db.is_nan() || db <= Decibels::SILENCE.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// A volume that can fade over time. Fades interpolate in decibels, like
/// kira's tweens, so the logical value matches what is heard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Ramp {
    from: f32,
    to: f32,
    elapsed: f32,
    duration: f32,
}

impl Ramp {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            elapsed: 0.0,
            duration: 0.0,
        }
    }

    pub(crate) fn value(&self) -> f32 {
        if self.duration <= 0.0 || self.elapsed >= self.duration {
            return self.to;
        }
        let t = self.elapsed / self.duration;
        let (a, b) = (linear_to_db(self.from), linear_to_db(self.to));
        db_to_linear(a + (b - a) * t)
    }

    pub(crate) fn target(&self) -> f32 {
        self.to
    }

    pub(crate) fn start(&mut self, to: f32, duration: f32) {
        self.from = self.value();
        self.to = to;
        self.elapsed = 0.0;
        self.duration = duration.max(0.0);
    }

    pub(crate) fn advance(&mut self, dt: f32) {
        if self.elapsed < self.duration {
            self.elapsed += dt;
        }
    }
}

/// Audio system configuration (from the project manifest).
#[derive(Clone, Debug, PartialEq)]
pub struct AudioConfig {
    /// Maximum audible voices ([`MIN_VOICES`]..=[`MAX_VOICES`]).
    pub max_voices: usize,
    /// Clips at least this long (seconds) stream in [`LoadMode::Auto`].
    pub stream_min_seconds: f64,
    /// Most voices streaming at once (1..=[`MAX_STREAMS`]); further streams
    /// steal or start virtual like voices past `max_voices`.
    pub max_streams: usize,
    /// Built-in bus overrides and project buses.
    pub buses: Vec<BusConfig>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            max_voices: MAX_VOICES,
            stream_min_seconds: 10.0,
            max_streams: DEFAULT_MAX_STREAMS,
            buses: Vec::new(),
        }
    }
}

/// The audio system.
pub struct Audio {
    pub(crate) driver: Option<Box<dyn Driver>>,
    pub(crate) listener: Option<ListenerHandle>,
    pub(crate) listener_position: Vec3,
    pub(crate) listener_velocity: VelocityTracker,
    pub(crate) listener_velocity_override: Option<Vec3>,
    pub(crate) clips: BTreeMap<String, Clip>,
    pub(crate) clip_limits: BTreeMap<String, InstanceLimit>,
    pub(crate) voices: BTreeMap<VoiceId, Voice>,
    pub(crate) buses: Vec<bus::Bus>,
    pub(crate) next_voice: u64,
    pub(crate) listener_volume: f32,
    pub(crate) game_paused: bool,
    pub(crate) max_voices: usize,
    pub(crate) max_streams: usize,
    pub(crate) stream_min_seconds: f64,
    pub(crate) music: Option<VoiceId>,
    pub(crate) dropped_voices: u64,
    pub(crate) stolen_voices: u64,
    pub(crate) recycled_voices: u64,
    pub(crate) virtualized_voices: u64,
    pub(crate) promoted_voices: u64,
    pub(crate) refused_voices: u64,
    pub(crate) errors: Vec<String>,
    /// The sounds started since recording began ([`Audio::record_starts`]).
    pub(crate) started: Option<std::collections::VecDeque<StartedVoice>>,
}

/// Most started sounds [`Audio::record_starts`] keeps (the oldest are
/// forgotten first).
pub const MAX_RECORDED_STARTS: usize = 256;

/// A sound as it was started, recorded for tools that report what a game
/// plays (see [`Audio::record_starts`]): a short sound may have finished,
/// and its voice be gone, before anyone looks.
#[derive(Clone, Debug, PartialEq)]
pub struct StartedVoice {
    /// The voice it got.
    pub id: VoiceId,
    /// The clip's path.
    pub clip: String,
    /// The bus it plays on.
    pub bus: String,
    /// Positioned in the world.
    pub spatial: bool,
    /// Loops until stopped.
    pub looping: bool,
    /// Owner tag (the runtime stores the entity id).
    pub owner: Option<u64>,
    /// The volume it was started at (after any fade-in).
    pub volume: f32,
}

impl std::fmt::Debug for Audio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audio")
            .field("device", &self.has_device())
            .field("clips", &self.clips.len())
            .field("voices", &self.voices.len())
            .field("buses", &self.buses.len())
            .finish()
    }
}

impl Default for Audio {
    fn default() -> Self {
        Self::new()
    }
}

impl Audio {
    /// Opens the default audio device, falling back to silent (mock) output
    /// if none is available.
    pub fn new() -> Self {
        match driver::device() {
            Ok(d) => Self::with_driver(Some(d)),
            Err(err) => {
                log::warn!("no audio device available ({err}); audio is silent");
                Self::silent()
            }
        }
    }

    /// A device stand-in for tests: kira's mock backend renders `dt` seconds
    /// of audio in every [`Audio::update`] and the audio system trusts
    /// kira's playback state exactly as it does on real hardware (real stop
    /// fades, real end of sounds, stall detection), so device-only code paths
    /// run in CI. [`Audio::has_device`] reports `true`.
    pub fn simulated_device() -> Self {
        match driver::simulated() {
            Ok(d) => Self::with_driver(Some(d)),
            Err(err) => {
                log::error!("audio mock backend failed ({err}); audio disabled");
                Self::with_driver(None)
            }
        }
    }

    /// Silent audio that never touches a device (tests, headless tools).
    pub fn silent() -> Self {
        match driver::mock() {
            Ok(d) => Self::with_driver(Some(d)),
            Err(err) => {
                // The mock backend does not fail in practice; degrade to a
                // purely logical audio system rather than aborting.
                log::error!("audio mock backend failed ({err}); audio disabled");
                Self::with_driver(None)
            }
        }
    }

    fn with_driver(mut driver: Option<Box<dyn Driver>>) -> Self {
        let listener = driver
            .as_mut()
            .and_then(|d| d.add_listener(Vec3::ZERO, Quat::IDENTITY));
        let mut audio = Self {
            driver,
            listener,
            listener_position: Vec3::ZERO,
            listener_velocity: VelocityTracker::default(),
            listener_velocity_override: None,
            clips: BTreeMap::new(),
            clip_limits: BTreeMap::new(),
            voices: BTreeMap::new(),
            buses: Vec::new(),
            next_voice: 1,
            listener_volume: 1.0,
            game_paused: false,
            max_voices: MAX_VOICES,
            max_streams: DEFAULT_MAX_STREAMS,
            stream_min_seconds: 10.0,
            music: None,
            dropped_voices: 0,
            stolen_voices: 0,
            recycled_voices: 0,
            virtualized_voices: 0,
            promoted_voices: 0,
            refused_voices: 0,
            errors: Vec::new(),
            started: None,
        };
        audio.reset_buses(&BTreeMap::new());
        audio
    }

    /// `true` when sound is actually output to a device.
    pub fn has_device(&self) -> bool {
        self.driver.as_ref().is_some_and(|d| d.is_device())
    }

    /// Applies a configuration: voice limit, streaming threshold, built-in
    /// bus settings and project buses. Returns human-readable warnings for
    /// entries that were invalid and skipped or corrected (nothing fails).
    ///
    /// Without playing voices the bus graph is rebuilt from scratch, so bus
    /// delay times take effect; with playing voices existing buses are
    /// updated in place and new buses added.
    pub fn configure(&mut self, config: &AudioConfig) -> Vec<String> {
        let mut warnings = Vec::new();
        self.max_voices = config.max_voices.clamp(MIN_VOICES, MAX_VOICES);
        if config.max_voices != self.max_voices {
            warnings.push(format!(
                "audio.max_voices {} clamped to {}",
                config.max_voices, self.max_voices
            ));
        }
        self.max_streams = config.max_streams.clamp(1, MAX_STREAMS);
        if config.max_streams != self.max_streams {
            warnings.push(format!(
                "audio.max_streams {} clamped to {}",
                config.max_streams, self.max_streams
            ));
        }
        self.stream_min_seconds =
            if config.stream_min_seconds.is_finite() && config.stream_min_seconds >= 0.0 {
                config.stream_min_seconds
            } else {
                warnings.push(format!(
                    "audio.stream_min_seconds {} is invalid; using 10",
                    config.stream_min_seconds
                ));
                10.0
            };

        // Validate names and drop duplicates.
        let mut seen = std::collections::BTreeSet::new();
        let mut entries: Vec<&BusConfig> = Vec::new();
        for b in &config.buses {
            if !valid_bus_name(&b.name) {
                warnings.push(format!(
                    "audio bus name `{}` is invalid (use 1-32 characters of a-z, 0-9, _); skipped",
                    b.name
                ));
            } else if !seen.insert(b.name.as_str()) {
                warnings.push(format!(
                    "audio bus `{}` is declared twice; later entry skipped",
                    b.name
                ));
            } else {
                entries.push(b);
            }
        }
        let is_builtin = |n: &str| BUILTIN_BUSES.iter().any(|(b, _)| *b == n);

        if self.voices.is_empty() {
            let delays = entries
                .iter()
                .filter(|b| is_builtin(&b.name))
                .map(|b| (b.name.clone(), b.delay_time))
                .collect();
            self.reset_buses(&delays);
        }

        // Built-ins first, then project buses with their parent resolved,
        // in dependency order (parents before children).
        let mut pending: Vec<&BusConfig> = Vec::new();
        for b in &entries {
            if is_builtin(&b.name) {
                if b.parent
                    .as_deref()
                    .is_some_and(|p| p != MASTER && b.name != MASTER)
                {
                    warnings.push(format!(
                        "built-in bus `{}` always feeds `master`; parent ignored",
                        b.name
                    ));
                }
                if let Ok(i) = self.bus_index(&b.name) {
                    self.apply_bus_config(i, b, &mut warnings);
                }
            } else {
                pending.push(b);
            }
        }
        while !pending.is_empty() {
            let before = pending.len();
            let mut rest = Vec::new();
            for b in pending {
                let parent = b
                    .parent
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .unwrap_or(MASTER);
                let declared = entries.iter().any(|e| e.name == parent);
                match self.bus_index(parent) {
                    Ok(p) => self.add_configured_bus(b, p, &mut warnings),
                    Err(_) if declared && parent != b.name => rest.push(b),
                    Err(_) => {
                        warnings.push(format!(
                            "audio bus `{}`: parent `{parent}` does not exist; routed to `master`",
                            b.name
                        ));
                        self.add_configured_bus(b, 0, &mut warnings);
                    }
                }
            }
            if rest.len() == before {
                // Only cycles are left.
                for b in rest {
                    warnings.push(format!(
                        "audio bus `{}`: parent chain forms a cycle; routed to `master`",
                        b.name
                    ));
                    self.add_configured_bus(b, 0, &mut warnings);
                }
                break;
            }
            pending = rest;
        }
        for w in &warnings {
            log::warn!("{w}");
        }
        warnings
    }

    fn add_configured_bus(&mut self, b: &BusConfig, parent: usize, warnings: &mut Vec<String>) {
        let index = match self.bus_index(&b.name) {
            Ok(i) => {
                if self.buses[i].parent != Some(parent) {
                    warnings.push(format!(
                        "audio bus `{}` already exists with another parent; parent unchanged until the next restart",
                        b.name
                    ));
                }
                i
            }
            Err(_) => match self.create_bus(
                &b.name,
                Some(parent),
                b.pausable.unwrap_or(true),
                b.delay_time,
                false,
            ) {
                Ok(i) => i,
                Err(e) => {
                    warnings.push(e.to_string());
                    return;
                }
            },
        };
        self.apply_bus_config(index, b, warnings);
    }

    fn apply_bus_config(&mut self, index: usize, b: &BusConfig, warnings: &mut Vec<String>) {
        let name = self.buses[index].name.clone();
        let (lo, hi) = effects::DELAY_TIME_RANGE;
        if !(b.delay_time.is_finite() && (lo..=hi).contains(&b.delay_time)) {
            warnings.push(format!(
                "audio bus `{name}`: delay_time {} is outside {lo}..={hi} s; clamped",
                b.delay_time
            ));
        } else if (b.delay_time - self.buses[index].effects.delay_time()).abs() > 1.0e-4 {
            warnings.push(format!(
                "audio bus `{name}`: delay_time changes apply when no sound is playing during configuration"
            ));
        }
        if let Some(p) = b.pausable
            && let Err(e) = self.set_bus_pausable(&name, p)
        {
            warnings.push(e.to_string());
        }
        if let Err(e) = self.set_bus_volume(&name, b.volume) {
            warnings.push(format!("audio bus `{name}`: {e}; volume unchanged"));
        }
        if let Err(e) = self.set_bus_muted(&name, b.muted) {
            warnings.push(e.to_string());
        }
        for effect in &b.effects {
            if let Err(e) = self.add_bus_effect(&name, &effect.kind) {
                warnings.push(format!("audio bus `{name}`: {e}"));
                continue;
            }
            for (param, value) in &effect.params {
                if let Err(e) = self.set_bus_effect_param(&name, &effect.kind, param, *value) {
                    warnings.push(format!("audio bus `{name}`: {e}"));
                }
            }
        }
    }

    /// Moves the listener.
    pub fn set_listener(&mut self, position: Vec3, rotation: Quat) {
        if !position.is_finite() || !rotation.is_finite() {
            return;
        }
        self.listener_position = position;
        if let Some(l) = &mut self.listener {
            l.set_position(position, Tween::default());
            l.set_orientation(rotation, Tween::default());
        }
    }

    /// Listener position.
    pub fn listener_position(&self) -> Vec3 {
        self.listener_position
    }

    /// Listener velocity used for doppler: the one supplied with
    /// [`Audio::set_listener_velocity`], else estimated from its motion.
    pub fn listener_velocity(&self) -> Vec3 {
        self.listener_velocity_override
            .unwrap_or_else(|| self.listener_velocity.velocity())
    }

    /// Supplies the listener's velocity (from physics); `None` returns to
    /// estimating it from the listener's motion. Non-finite values are
    /// ignored.
    pub fn set_listener_velocity(&mut self, velocity: Option<Vec3>) {
        if velocity.is_none_or(|v| v.is_finite()) {
            self.listener_velocity_override = velocity;
        }
    }

    /// Sets the master linear volume (the `master` bus; the game-controlled
    /// factor). Non-finite values reset it to 1, negative ones to 0.
    pub fn set_master_volume(&mut self, volume: f32) {
        let v = if volume.is_finite() {
            volume.max(0.0)
        } else {
            1.0
        };
        if let Err(e) = self.set_bus_volume(MASTER, v) {
            log::error!("cannot set the master volume: {e}");
        }
    }

    /// Master linear volume.
    pub fn master_volume(&self) -> f32 {
        self.bus_volume(MASTER).unwrap_or(1.0)
    }

    /// Sets the listener's linear volume (from the `AudioListener`
    /// component). The output volume is `master × listener`.
    pub fn set_listener_volume(&mut self, volume: f32) {
        let v = if volume.is_finite() {
            volume.max(0.0)
        } else {
            1.0
        };
        if (v - self.listener_volume).abs() > f32::EPSILON {
            self.listener_volume = v;
            if let Some(d) = &mut self.driver {
                d.main_track()
                    .set_volume(Decibels(linear_to_db(v)), Tween::default());
            }
        }
    }

    /// Listener linear volume.
    pub fn listener_volume(&self) -> f32 {
        self.listener_volume
    }

    /// The effective output volume (`master × listener`).
    pub fn output_volume(&self) -> f32 {
        self.master_volume() * self.listener_volume
    }

    /// Advances fades, timers, spatial gains and doppler by `dt` seconds of
    /// *real* time, forgets finished voices and rebalances real and virtual
    /// voices. Voices on paused buses (and paused voices) do not advance.
    /// Long hitches are not clamped short (up to a minute), so the logical
    /// clock stays in step with what a device played meanwhile.
    pub fn update(&mut self, dt: f64) {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 60.0) as f32
        } else {
            0.0
        };
        let listener_dt = if self.game_paused { 0.0 } else { dt };
        self.listener_velocity
            .update(self.listener_position, listener_dt);
        self.update_buses(dt);
        // Let backends without an audio thread render the elapsed time first,
        // so voices below see the playback state it produced.
        if let Some(d) = &mut self.driver {
            d.maintain(dt);
        }
        self.update_voices(dt);
    }
}

impl Audio {
    /// Decodes and caches a clip from encoded bytes (wav, ogg, mp3, flac),
    /// streaming it if it is long (see [`LoadMode::Auto`]).
    pub fn load_clip(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), AudioError> {
        self.load_clip_from(path, ClipSource::Bytes(bytes), LoadMode::Auto)
    }

    /// Loads a clip from a source with an explicit mode. Loading a path that
    /// is already cached replaces the entry, unless voices still play it
    /// ([`AudioError::ClipInUse`]).
    pub fn load_clip_from(
        &mut self,
        path: &str,
        source: ClipSource,
        mode: LoadMode,
    ) -> Result<(), AudioError> {
        let voices = self.clip_voice_count(path);
        if voices > 0 {
            // Replacing it would leave the old data alive but uncounted.
            return Err(AudioError::ClipInUse {
                path: path.to_string(),
                voices,
            });
        }
        let keep = self.clips.get(path).is_some_and(|c| c.keep_loaded);
        let mut clip = clip::load(path, source, mode, self.stream_min_seconds)?;
        clip.keep_loaded = keep;
        self.clips.insert(path.to_string(), clip);
        Ok(())
    }

    /// Caches a clip prepared with [`decode_clip`] (possibly on another
    /// thread) under `path`. Like [`Audio::load_clip_from`] it replaces an
    /// existing entry (keeping its pin) unless voices still play it.
    pub fn insert_clip(&mut self, path: &str, clip: DecodedClip) -> Result<(), AudioError> {
        let voices = self.clip_voice_count(path);
        if voices > 0 {
            return Err(AudioError::ClipInUse {
                path: path.to_string(),
                voices,
            });
        }
        let mut clip = clip.0;
        clip.keep_loaded = self.clips.get(path).is_some_and(|c| c.keep_loaded);
        self.clips.insert(path.to_string(), clip);
        Ok(())
    }

    /// Clip length from which [`LoadMode::Auto`] streams instead of decoding
    /// (pass it to [`decode_clip`]).
    pub fn stream_min_seconds(&self) -> f64 {
        self.stream_min_seconds
    }

    /// `true` if a loaded clip is pinned with [`Audio::set_clip_keep_loaded`].
    pub fn is_clip_kept_loaded(&self, path: &str) -> bool {
        self.clips.get(path).is_some_and(|c| c.keep_loaded)
    }

    /// Returns `true` if the clip is loaded.
    pub fn has_clip(&self, path: &str) -> bool {
        self.clips.contains_key(path)
    }

    /// Duration of a loaded clip.
    pub fn clip_duration(&self, path: &str) -> Option<Duration> {
        self.clips.get(path).map(clip::duration_of)
    }

    /// `Some(true)` if a loaded clip is streamed, `Some(false)` if decoded.
    pub fn is_clip_streamed(&self, path: &str) -> Option<bool> {
        self.clips.get(path).map(Clip::streamed)
    }

    /// Voices currently playing a clip.
    pub fn clip_voice_count(&self, path: &str) -> usize {
        self.voices.values().filter(|v| v.clip == path).count()
    }

    /// Forgets a clip. Fails if it is not loaded or voices still play it
    /// (stop them first); this keeps the memory accounting honest.
    pub fn unload_clip(&mut self, path: &str) -> Result<(), AudioError> {
        if !self.clips.contains_key(path) {
            return Err(AudioError::UnknownClip(path.to_string()));
        }
        let voices = self.clip_voice_count(path);
        if voices > 0 {
            return Err(AudioError::ClipInUse {
                path: path.to_string(),
                voices,
            });
        }
        self.clips.remove(path);
        Ok(())
    }

    /// Unloads every clip that no voice plays and that is not pinned with
    /// [`Audio::set_clip_keep_loaded`]. Returns the unloaded paths (sorted).
    pub fn unload_unused_clips(&mut self) -> Vec<String> {
        let in_use: std::collections::BTreeSet<&str> =
            self.voices.values().map(|v| v.clip.as_str()).collect();
        let doomed: Vec<String> = self
            .clips
            .iter()
            .filter(|(path, clip)| !clip.keep_loaded && !in_use.contains(path.as_str()))
            .map(|(path, _)| path.clone())
            .collect();
        for path in &doomed {
            self.clips.remove(path);
        }
        doomed
    }

    /// Pins a loaded clip so scene changes do not unload it.
    pub fn set_clip_keep_loaded(&mut self, path: &str, keep: bool) -> Result<(), AudioError> {
        let clip = self
            .clips
            .get_mut(path)
            .ok_or_else(|| AudioError::UnknownClip(path.to_string()))?;
        clip.keep_loaded = keep;
        Ok(())
    }

    /// Caps simultaneous voices of a clip (0 = unlimited). Starting one more
    /// recycles the oldest instance. The limit survives unloading; at most
    /// [`MAX_CLIP_LIMITS`] clips can have one.
    pub fn set_clip_max_instances(&mut self, path: &str, max: u32) -> Result<(), AudioError> {
        self.set_clip_instance_limit(path, max, InstancePolicy::RecycleOldest)
    }

    /// Caps simultaneous voices of a clip with an explicit policy for the
    /// sound that would exceed it (0 = unlimited).
    pub fn set_clip_instance_limit(
        &mut self,
        path: &str,
        max: u32,
        policy: InstancePolicy,
    ) -> Result<(), AudioError> {
        if max == 0 {
            self.clip_limits.remove(path);
        } else if self.clip_limits.len() >= MAX_CLIP_LIMITS && !self.clip_limits.contains_key(path)
        {
            return Err(AudioError::InvalidValue {
                what: format!(
                    "instance limit for `{path}` (at most {MAX_CLIP_LIMITS} clips can have one)"
                ),
                value: max.to_string(),
            });
        } else {
            self.clip_limits
                .insert(path.to_string(), InstanceLimit { max, policy });
        }
        Ok(())
    }

    /// Loaded clip paths, sorted.
    pub fn loaded_clips(&self) -> Vec<String> {
        self.clips.keys().cloned().collect()
    }

    /// Bytes held by the clip cache (decoded frames and in-memory encoded
    /// streams; file-backed streams hold none).
    pub fn clip_cache_bytes(&self) -> usize {
        self.clips.values().map(Clip::resident_bytes).sum()
    }

    /// Estimated audio memory: the clip cache plus every playing stream's
    /// measured per-format footprint ([`AudioFormat::stream_bytes`]).
    pub fn resident_bytes(&self) -> usize {
        let streams: usize = self
            .voices
            .values()
            .filter(|v| v.streamed && v.sound.is_some())
            .filter_map(|v| self.clips.get(&v.clip)?.stream_format())
            .map(AudioFormat::stream_bytes)
            .sum();
        self.clip_cache_bytes() + streams
    }

    /// The configured stream limit.
    pub fn max_streams(&self) -> usize {
        self.max_streams
    }
}

#[cfg(test)]
mod tests;
