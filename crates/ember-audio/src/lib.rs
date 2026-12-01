//! # ember-audio
//!
//! Audio playback, mixing and spatial sound for Ember, built on `kira`.
//!
//! [`Audio`] owns the clip cache, a listener, a tree of mixer buses and the
//! set of playing *voices*:
//!
//! * **Clips** ([`clip`]) are decoded into memory when short and *streamed*
//!   from disk when long (music, ambience), chosen by duration or forced per
//!   source, so a soundtrack costs a few hundred kilobytes instead of tens
//!   of megabytes. The cache is cleared on scene changes except for clips
//!   still playing or pinned with [`Audio::set_clip_keep_loaded`].
//! * **Buses** ([`bus`]) — `master`, `music`, `sfx`, `voice`, `ui` plus
//!   project buses — each have a volume (linear or dB, with fades), mute,
//!   pausability and a fixed effect chain ([`effects`]).
//! * **Voices** ([`voice`]) carry a priority; past the voice limit the
//!   lowest-priority, oldest voice is stolen. Voices fade in and out, pause
//!   with their bus when the game pauses and resume at the same position.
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
pub use effects::{EffectKind, ParamSpec};
pub use spatial::{Attenuation, Cone, Rolloff};
pub use state::AudioState;

use crate::bus::{BUILTIN_BUSES, MASTER, valid_bus_name};
use crate::clip::Clip;
use crate::driver::Driver;
use crate::spatial::VelocityTracker;
use crate::voice::Voice;

/// Hard upper bound of simultaneously audible voices.
pub const MAX_VOICES: usize = 256;
/// Smallest configurable voice limit.
pub const MIN_VOICES: usize = 8;
/// Most buses (built-in and project) a game can have.
pub const MAX_BUSES: usize = 40;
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
}

/// Identifies a playing sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VoiceId(pub u64);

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
            attenuation: Attenuation::default(),
            cone: Cone::default(),
            doppler: 0.0,
            persistent: false,
            owner: None,
        }
    }
}

/// Lowest playback rate accepted by [`Audio::set_voice_pitch`].
pub const MIN_PITCH: f32 = 0.05;
/// Highest playback rate accepted by [`Audio::set_voice_pitch`].
pub const MAX_PITCH: f32 = 8.0;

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
    /// Built-in bus overrides and project buses.
    pub buses: Vec<BusConfig>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            max_voices: MAX_VOICES,
            stream_min_seconds: 10.0,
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
    pub(crate) clips: BTreeMap<String, Clip>,
    pub(crate) clip_limits: BTreeMap<String, u32>,
    pub(crate) voices: BTreeMap<VoiceId, Voice>,
    pub(crate) buses: Vec<bus::Bus>,
    pub(crate) next_voice: u64,
    pub(crate) listener_volume: f32,
    pub(crate) game_paused: bool,
    pub(crate) max_voices: usize,
    pub(crate) stream_min_seconds: f64,
    pub(crate) music: Option<VoiceId>,
    pub(crate) dropped_voices: u64,
    pub(crate) stolen_voices: u64,
    pub(crate) recycled_voices: u64,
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
            clips: BTreeMap::new(),
            clip_limits: BTreeMap::new(),
            voices: BTreeMap::new(),
            buses: Vec::new(),
            next_voice: 1,
            listener_volume: 1.0,
            game_paused: false,
            max_voices: MAX_VOICES,
            stream_min_seconds: 10.0,
            music: None,
            dropped_voices: 0,
            stolen_voices: 0,
            recycled_voices: 0,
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

    /// Listener velocity estimated from its motion (used for doppler).
    pub fn listener_velocity(&self) -> Vec3 {
        self.listener_velocity.velocity()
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
    /// *real* time and forgets finished voices. Voices on paused buses (and
    /// paused voices) do not advance.
    pub fn update(&mut self, dt: f64) {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let listener_dt = if self.game_paused { 0.0 } else { dt };
        self.listener_velocity
            .update(self.listener_position, listener_dt);
        self.update_buses(dt);
        self.update_voices(dt);
        // After dropping finished voices, so their resources are reclaimed now.
        if let Some(d) = &mut self.driver {
            d.maintain();
        }
    }
}

impl Audio {
    /// Decodes and caches a clip from encoded bytes (wav, ogg, mp3, flac),
    /// streaming it if it is long (see [`LoadMode::Auto`]).
    pub fn load_clip(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), AudioError> {
        self.load_clip_from(path, ClipSource::Bytes(bytes), LoadMode::Auto)
    }

    /// Loads a clip from a source with an explicit mode. Loading a path that
    /// is already cached replaces the entry (voices keep playing their data).
    pub fn load_clip_from(
        &mut self,
        path: &str,
        source: ClipSource,
        mode: LoadMode,
    ) -> Result<(), AudioError> {
        let keep = self.clips.get(path).is_some_and(|c| c.keep_loaded);
        let mut clip = clip::load(path, source, mode, self.stream_min_seconds)?;
        clip.keep_loaded = keep;
        self.clips.insert(path.to_string(), clip);
        Ok(())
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
            self.clip_limits.insert(path.to_string(), max);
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

    /// Estimated audio memory: the clip cache plus the decode buffers of
    /// playing streams ([`clip::STREAM_VOICE_BYTES`] each).
    pub fn resident_bytes(&self) -> usize {
        let streams = self
            .voices
            .values()
            .filter(|v| v.streamed && v.sound.is_some())
            .count();
        self.clip_cache_bytes() + streams * clip::STREAM_VOICE_BYTES
    }
}

#[cfg(test)]
mod tests;
