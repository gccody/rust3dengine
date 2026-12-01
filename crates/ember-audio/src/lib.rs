//! # ember-audio
//!
//! Audio playback and spatial sound for Ember, built on `kira`.
//!
//! [`Audio`] owns decoded clips (keyed by asset path), a single listener and
//! the set of playing *voices*. Spatial voices each get their own kira spatial
//! track positioned in the world, so volume attenuation and panning follow the
//! emitting entity and the listener.
//!
//! When no audio device is available (CI, headless servers) [`Audio::new`]
//! falls back to kira's mock backend: every API keeps working and voices are
//! tracked logically (one-shot voices finish after their clip duration), so
//! game logic and tests behave identically with and without sound hardware.
//!
//! The number of audible voices is capped at [`MAX_VOICES`]. Sounds started
//! beyond the cap (or when the backend runs out of resources) become
//! *virtual* voices: silent, but tracked like any other voice, so a busy
//! scene (a shooter firing ten times a second next to a dozen enemies) never
//! turns a sound into a gameplay error.

use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::time::Duration;

use glam::{Quat, Vec3};
use kira::backend::Backend;
use kira::backend::mock::{MockBackend, MockBackendSettings};
use kira::listener::ListenerHandle;
use kira::sound::PlaybackState;
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::track::{
    MainTrackBuilder, SpatialTrackBuilder, SpatialTrackDistances, SpatialTrackHandle,
};
use kira::{AudioManager, AudioManagerSettings, Capacities, Decibels, DefaultBackend, Tween};

/// Maximum number of simultaneously audible voices; further sounds play as
/// silent virtual voices.
pub const MAX_VOICES: usize = 256;

/// Manager settings with room for [`MAX_VOICES`] spatial and non-spatial
/// voices (kira's defaults allow only 128 of each).
fn manager_settings<B: Backend>() -> AudioManagerSettings<B>
where
    B::Settings: Default,
{
    AudioManagerSettings {
        capacities: Capacities {
            sub_track_capacity: MAX_VOICES + 16,
            ..Capacities::default()
        },
        main_track_builder: MainTrackBuilder::new().sound_capacity(MAX_VOICES + 16),
        ..AudioManagerSettings::default()
    }
}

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
}

/// Identifies a playing sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VoiceId(pub u64);

/// Parameters for starting playback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayParams {
    /// Linear volume (1 = unchanged).
    pub volume: f32,
    /// Playback rate (1 = unchanged; affects pitch).
    pub pitch: f32,
    /// Loop forever.
    pub looping: bool,
    /// World position for spatial playback; `None` plays non-spatially.
    pub position: Option<Vec3>,
    /// Distance beyond which a spatial voice is silent.
    pub max_distance: f32,
}

impl Default for PlayParams {
    fn default() -> Self {
        Self {
            volume: 1.0,
            pitch: 1.0,
            looping: false,
            position: None,
            max_distance: 50.0,
        }
    }
}

/// Lowest playback rate accepted by [`Audio::set_voice_pitch`].
pub const MIN_PITCH: f32 = 0.05;
/// Highest playback rate accepted by [`Audio::set_voice_pitch`].
pub const MAX_PITCH: f32 = 8.0;

/// A decoded sound clip, produced by [`decode_clip`] and cached with
/// [`Audio::insert_clip`]. Decoding is the expensive part of loading a sound
/// and needs no audio device, so loaders run it off the main thread.
#[derive(Clone)]
pub struct DecodedClip(StaticSoundData);

impl std::fmt::Debug for DecodedClip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedClip")
            .field("duration", &self.0.duration())
            .finish()
    }
}

/// Decodes a clip (wav, ogg, mp3, flac). Thread-safe.
pub fn decode_clip(path: &str, bytes: Vec<u8>) -> Result<DecodedClip, AudioError> {
    StaticSoundData::from_cursor(Cursor::new(bytes))
        .map(DecodedClip)
        .map_err(|e| AudioError::Decode {
            path: path.to_string(),
            message: e.to_string(),
        })
}

/// Converts linear amplitude to decibels (silence below -60 dB).
pub fn linear_to_db(volume: f32) -> f32 {
    if !volume.is_finite() || volume <= 0.001 {
        Decibels::SILENCE.0
    } else {
        (20.0 * volume.log10()).max(Decibels::SILENCE.0)
    }
}

struct Voice {
    sound: Option<StaticSoundHandle>,
    paused: bool,
    track: Option<SpatialTrackHandle>,
    looping: bool,
    remaining: f64,
    path: String,
    /// Current playback rate (see [`Audio::set_voice_pitch`]).
    pitch: f32,
}

trait Driver: Send {
    fn add_listener(&mut self, position: Vec3, rotation: Quat) -> Option<ListenerHandle>;
    fn play_main(&mut self, data: StaticSoundData) -> Result<StaticSoundHandle, String>;
    fn add_spatial(
        &mut self,
        listener: &ListenerHandle,
        position: Vec3,
        max_distance: f32,
    ) -> Result<SpatialTrackHandle, String>;
    fn set_master_volume(&mut self, db: f32);
    fn is_device(&self) -> bool;
    /// Lets the backend reclaim finished and dropped resources.
    fn maintain(&mut self);
}

struct KiraDriver<B: Backend> {
    manager: AudioManager<B>,
    device: bool,
    /// Drives the renderer of backends without an audio thread (the mock
    /// backend): without it, finished sounds and dropped tracks are never
    /// freed and the resource capacity eventually runs out.
    pump: Option<fn(&mut AudioManager<B>)>,
}

fn pump_mock(manager: &mut AudioManager<MockBackend>) {
    let backend = manager.backend_mut();
    // Apply queued commands (new sounds, stops), render one short block so
    // stopped sounds reach their end, then remove the finished sounds and,
    // in a second pass, their now empty spatial tracks.
    backend.on_start_processing();
    backend.process();
    backend.on_start_processing();
    backend.on_start_processing();
}

impl<B: Backend> Driver for KiraDriver<B>
where
    AudioManager<B>: Send,
{
    fn add_listener(&mut self, position: Vec3, rotation: Quat) -> Option<ListenerHandle> {
        self.manager.add_listener(position, rotation).ok()
    }

    fn play_main(&mut self, data: StaticSoundData) -> Result<StaticSoundHandle, String> {
        self.manager.play(data).map_err(|e| e.to_string())
    }

    fn add_spatial(
        &mut self,
        listener: &ListenerHandle,
        position: Vec3,
        max_distance: f32,
    ) -> Result<SpatialTrackHandle, String> {
        let builder = SpatialTrackBuilder::new()
            .distances(SpatialTrackDistances {
                min_distance: 1.0,
                max_distance: max_distance.max(1.01),
            })
            .persist_until_sounds_finish(true);
        self.manager
            .add_spatial_sub_track(listener, position, builder)
            .map_err(|e| e.to_string())
    }

    fn set_master_volume(&mut self, db: f32) {
        self.manager
            .main_track()
            .set_volume(Decibels(db), Tween::default());
    }

    fn is_device(&self) -> bool {
        self.device
    }

    fn maintain(&mut self) {
        if let Some(pump) = self.pump {
            pump(&mut self.manager);
        }
    }
}

/// The audio system.
pub struct Audio {
    driver: Option<Box<dyn Driver>>,
    listener: Option<ListenerHandle>,
    clips: HashMap<String, StaticSoundData>,
    voices: BTreeMap<VoiceId, Voice>,
    next_voice: u64,
    master_volume: f32,
    listener_volume: f32,
    dropped_voices: u64,
}

impl std::fmt::Debug for Audio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audio")
            .field("device", &self.has_device())
            .field("clips", &self.clips.len())
            .field("voices", &self.voices.len())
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
        match AudioManager::<DefaultBackend>::new(manager_settings()) {
            Ok(manager) => Self::with_driver(Box::new(KiraDriver {
                manager,
                device: true,
                pump: None,
            })),
            Err(err) => {
                log::warn!("no audio device available ({err}); audio is silent");
                Self::silent()
            }
        }
    }

    /// Silent audio that never touches a device (tests, headless tools).
    pub fn silent() -> Self {
        // A realistic sample rate keeps rendering cheap: the mock's default
        // of 1 Hz makes kira resample every clip thousands of times over.
        let settings = AudioManagerSettings {
            backend_settings: MockBackendSettings {
                sample_rate: 48_000,
            },
            ..manager_settings()
        };
        match AudioManager::<MockBackend>::new(settings) {
            Ok(manager) => Self::with_driver(Box::new(KiraDriver {
                manager,
                device: false,
                pump: Some(pump_mock),
            })),
            Err(err) => {
                // The mock backend does not fail in practice; degrade to a
                // purely logical audio system rather than aborting.
                log::error!("audio mock backend failed ({err:?}); audio disabled");
                Self::from_parts(None, None)
            }
        }
    }

    fn with_driver(mut driver: Box<dyn Driver>) -> Self {
        let listener = driver.add_listener(Vec3::ZERO, Quat::IDENTITY);
        Self::from_parts(Some(driver), listener)
    }

    fn from_parts(driver: Option<Box<dyn Driver>>, listener: Option<ListenerHandle>) -> Self {
        Self {
            driver,
            listener,
            clips: HashMap::new(),
            voices: BTreeMap::new(),
            next_voice: 1,
            master_volume: 1.0,
            listener_volume: 1.0,
            dropped_voices: 0,
        }
    }

    /// `true` when sound is actually output to a device.
    pub fn has_device(&self) -> bool {
        self.driver.as_ref().is_some_and(|d| d.is_device())
    }

    /// Decodes and caches a clip (wav, ogg, mp3, flac) under `path`.
    pub fn load_clip(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), AudioError> {
        let clip = decode_clip(path, bytes)?;
        self.insert_clip(path, clip);
        Ok(())
    }

    /// Caches a clip decoded with [`decode_clip`] (possibly on another
    /// thread) under `path`, replacing any clip of that name.
    pub fn insert_clip(&mut self, path: &str, clip: DecodedClip) {
        self.clips.insert(path.to_string(), clip.0);
    }

    /// Returns `true` if the clip is loaded.
    pub fn has_clip(&self, path: &str) -> bool {
        self.clips.contains_key(path)
    }

    /// Duration of a loaded clip.
    pub fn clip_duration(&self, path: &str) -> Option<Duration> {
        self.clips.get(path).map(|c| c.duration())
    }

    /// Paths of every loaded clip, sorted.
    pub fn clip_paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self.clips.keys().cloned().collect();
        v.sort();
        v
    }

    /// Forgets a clip (playing voices continue).
    pub fn unload_clip(&mut self, path: &str) {
        self.clips.remove(path);
    }

    /// Starts playing a loaded clip.
    pub fn play(&mut self, path: &str, params: PlayParams) -> Result<VoiceId, AudioError> {
        let clip = self
            .clips
            .get(path)
            .ok_or_else(|| AudioError::UnknownClip(path.to_string()))?;
        let pitch = if params.pitch.is_finite() && params.pitch > 0.0 {
            params.pitch
        } else {
            1.0
        };
        let mut data = clip
            .volume(Decibels(linear_to_db(params.volume)))
            .playback_rate(f64::from(pitch));
        if params.looping {
            data = data.loop_region(..);
        }
        let remaining = clip.duration().as_secs_f64() / f64::from(pitch);
        let audible = self.voices.values().filter(|v| v.sound.is_some()).count();
        let started = match (&mut self.driver, params.position, &self.listener) {
            (None, _, _) => Ok((None, None)),
            // Over the voice cap: track the sound as a silent virtual voice.
            _ if audible >= MAX_VOICES => Err("voice limit reached".to_string()),
            (Some(driver), Some(pos), Some(listener)) => driver
                .add_spatial(listener, pos, params.max_distance)
                .and_then(|mut track| {
                    track
                        .play(data)
                        .map(|sound| (Some(sound), Some(track)))
                        .map_err(|e| e.to_string())
                }),
            (Some(driver), _, _) => driver.play_main(data).map(|sound| (Some(sound), None)),
        };
        let (sound, track) = started.unwrap_or_else(|message| {
            self.dropped_voices += 1;
            if self.dropped_voices == 1 || self.dropped_voices.is_multiple_of(256) {
                log::warn!(
                    "`{path}` plays silently: {message} ({} sounds dropped so far)",
                    self.dropped_voices
                );
            }
            (None, None)
        });
        let id = VoiceId(self.next_voice);
        self.next_voice += 1;
        self.voices.insert(
            id,
            Voice {
                sound,
                paused: false,
                track,
                looping: params.looping,
                remaining,
                path: path.to_string(),
                pitch,
            },
        );
        Ok(id)
    }

    /// Stops a voice (no-op if it already finished).
    pub fn stop(&mut self, voice: VoiceId) {
        if let Some(mut v) = self.voices.remove(&voice)
            && let Some(s) = &mut v.sound
        {
            s.stop(Tween::default());
        }
    }

    /// Stops every voice.
    pub fn stop_all(&mut self) {
        for (_, mut v) in std::mem::take(&mut self.voices) {
            if let Some(s) = &mut v.sound {
                s.stop(Tween::default());
            }
        }
    }

    /// Pauses a voice.
    pub fn pause(&mut self, voice: VoiceId) {
        if let Some(v) = self.voices.get_mut(&voice) {
            v.paused = true;
            if let Some(s) = &mut v.sound {
                s.pause(Tween::default());
            }
        }
    }

    /// Resumes a paused voice.
    pub fn resume(&mut self, voice: VoiceId) {
        if let Some(v) = self.voices.get_mut(&voice) {
            v.paused = false;
            if let Some(s) = &mut v.sound {
                s.resume(Tween::default());
            }
        }
    }

    /// Sets the linear volume of a voice.
    pub fn set_voice_volume(&mut self, voice: VoiceId, volume: f32) {
        if let Some(s) = self.voices.get_mut(&voice).and_then(|v| v.sound.as_mut()) {
            s.set_volume(Decibels(linear_to_db(volume)), Tween::default());
        }
    }

    /// Changes the playback rate (pitch) of a playing voice, e.g. an engine
    /// loop following the RPM. Non-finite or non-positive rates are ignored
    /// and the rate is clamped to [`MIN_PITCH`]..=[`MAX_PITCH`]. The
    /// remaining time of one-shot voices is rescaled so they still expire
    /// when the clip ends.
    pub fn set_voice_pitch(&mut self, voice: VoiceId, pitch: f32) {
        if !(pitch.is_finite() && pitch > 0.0) {
            return;
        }
        let pitch = pitch.clamp(MIN_PITCH, MAX_PITCH);
        if let Some(v) = self.voices.get_mut(&voice) {
            v.remaining *= f64::from(v.pitch) / f64::from(pitch);
            v.pitch = pitch;
            if let Some(s) = &mut v.sound {
                s.set_playback_rate(f64::from(pitch), Tween::default());
            }
        }
    }

    /// Playback rate of a live voice.
    pub fn voice_pitch(&self, voice: VoiceId) -> Option<f32> {
        self.voices.get(&voice).map(|v| v.pitch)
    }

    /// Moves a spatial voice.
    pub fn set_voice_position(&mut self, voice: VoiceId, position: Vec3) {
        if let Some(track) = self.voices.get_mut(&voice).and_then(|v| v.track.as_mut()) {
            track.set_position(position, Tween::default());
        }
    }

    /// Returns `true` if the voice is paused.
    pub fn is_paused(&self, voice: VoiceId) -> bool {
        self.voices.get(&voice).is_some_and(|v| v.paused)
    }

    /// Returns `true` while the voice is playing (or paused).
    pub fn is_playing(&self, voice: VoiceId) -> bool {
        self.voices.contains_key(&voice)
    }

    /// Clip path of a live voice.
    pub fn voice_clip(&self, voice: VoiceId) -> Option<&str> {
        self.voices.get(&voice).map(|v| v.path.as_str())
    }

    /// Number of live voices (including silent virtual ones).
    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }

    /// How many sounds were started as silent virtual voices because the
    /// voice limit or the backend's resources were exhausted.
    pub fn dropped_voice_count(&self) -> u64 {
        self.dropped_voices
    }

    /// Moves the listener.
    pub fn set_listener(&mut self, position: Vec3, rotation: Quat) {
        if let Some(l) = &mut self.listener {
            l.set_position(position, Tween::default());
            l.set_orientation(rotation, Tween::default());
        }
    }

    /// Sets the master linear volume (the game-controlled factor).
    pub fn set_master_volume(&mut self, volume: f32) {
        self.master_volume = if volume.is_finite() {
            volume.max(0.0)
        } else {
            1.0
        };
        self.apply_volume();
    }

    /// Master linear volume.
    pub fn master_volume(&self) -> f32 {
        self.master_volume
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
            self.apply_volume();
        }
    }

    /// Listener linear volume.
    pub fn listener_volume(&self) -> f32 {
        self.listener_volume
    }

    /// The effective output volume (`master × listener`).
    pub fn output_volume(&self) -> f32 {
        self.master_volume * self.listener_volume
    }

    fn apply_volume(&mut self) {
        let db = linear_to_db(self.output_volume());
        if let Some(d) = &mut self.driver {
            d.set_master_volume(db);
        }
    }

    /// Advances bookkeeping by `dt` seconds and forgets finished voices.
    pub fn update(&mut self, dt: f64) {
        let device = self.has_device();
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        self.voices.retain(|_, v| match (&v.sound, device) {
            (Some(s), true) => s.state() != PlaybackState::Stopped,
            // Virtual voices on a device finish by their duration, too.
            _ => {
                if v.looping || v.paused {
                    return true;
                }
                v.remaining -= dt;
                if v.remaining > 0.0 {
                    return true;
                }
                // Without a device the backend's sound is still "playing":
                // stop it so the mock can free its resources.
                if let Some(s) = &mut v.sound {
                    s.stop(Tween {
                        duration: Duration::ZERO,
                        ..Tween::default()
                    });
                }
                false
            }
        });
        // After dropping finished voices, so their resources are reclaimed now.
        if let Some(d) = &mut self.driver {
            d.maintain();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a mono 16-bit PCM WAV file in memory.
    fn wav(seconds: f32, sample_rate: u32) -> Vec<u8> {
        let samples = (seconds * sample_rate as f32) as u32;
        let data_len = samples * 2;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&sample_rate.to_le_bytes());
        b.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..samples {
            let t = i as f32 / sample_rate as f32;
            let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            b.extend_from_slice(&s.to_le_bytes());
        }
        b
    }

    #[test]
    fn db_conversion() {
        assert_eq!(linear_to_db(1.0), 0.0);
        assert!((linear_to_db(0.5) + 6.0206).abs() < 1e-3);
        assert_eq!(linear_to_db(0.0), -60.0);
        assert_eq!(linear_to_db(-1.0), -60.0);
        assert_eq!(linear_to_db(f32::NAN), -60.0);
        assert!(linear_to_db(2.0) > 0.0);
    }

    #[test]
    fn load_and_decode() {
        let mut a = Audio::silent();
        assert!(!a.has_device());
        a.load_clip("sfx/beep.wav", wav(0.5, 22050)).unwrap();
        assert!(a.has_clip("sfx/beep.wav"));
        let d = a.clip_duration("sfx/beep.wav").unwrap();
        assert!((d.as_secs_f64() - 0.5).abs() < 0.01, "{d:?}");
        let err = a.load_clip("bad.wav", b"not audio".to_vec()).unwrap_err();
        assert!(matches!(err, AudioError::Decode { .. }));
        assert!(!a.has_clip("bad.wav"));
        a.unload_clip("sfx/beep.wav");
        assert!(!a.has_clip("sfx/beep.wav"));
    }

    #[test]
    fn play_unknown_clip_fails() {
        let mut a = Audio::silent();
        assert_eq!(
            a.play("missing.wav", PlayParams::default()),
            Err(AudioError::UnknownClip("missing.wav".into()))
        );
    }

    #[test]
    fn busy_scenes_never_run_out_of_voices() {
        let mut a = Audio::silent();
        a.load_clip("shot", wav(0.2, 8000)).unwrap();
        // Far more simultaneous spatial and plain sounds than the cap.
        for i in 0..(MAX_VOICES * 2) {
            let params = PlayParams {
                position: (i % 2 == 0).then_some(Vec3::new(i as f32, 0.0, 0.0)),
                ..PlayParams::default()
            };
            a.play("shot", params).unwrap();
        }
        assert_eq!(a.voice_count(), MAX_VOICES * 2, "every voice is tracked");
        assert!(a.dropped_voice_count() >= MAX_VOICES as u64);
        // Once they finish, the backend resources are reclaimed and new
        // sounds are audible again (thousands of shots over a long game).
        for _ in 0..20 {
            a.update(0.25);
            let dropped = a.dropped_voice_count();
            for _ in 0..200 {
                a.play(
                    "shot",
                    PlayParams {
                        position: Some(Vec3::ONE),
                        ..PlayParams::default()
                    },
                )
                .unwrap();
            }
            assert_eq!(a.dropped_voice_count(), dropped, "resources were reclaimed");
        }
    }

    #[test]
    fn one_shot_voices_finish() {
        let mut a = Audio::silent();
        a.load_clip("beep", wav(0.25, 8000)).unwrap();
        let v = a.play("beep", PlayParams::default()).unwrap();
        assert!(a.is_playing(v));
        assert_eq!(a.voice_clip(v), Some("beep"));
        a.update(0.1);
        assert!(a.is_playing(v));
        a.update(0.2);
        assert!(!a.is_playing(v));
        assert_eq!(a.voice_count(), 0);
    }

    #[test]
    fn pitch_scales_duration() {
        let mut a = Audio::silent();
        a.load_clip("beep", wav(0.4, 8000)).unwrap();
        let v = a
            .play(
                "beep",
                PlayParams {
                    pitch: 2.0,
                    ..PlayParams::default()
                },
            )
            .unwrap();
        a.update(0.25);
        assert!(!a.is_playing(v), "double speed finishes in 0.2s");
    }

    #[test]
    fn voice_pitch_changes_while_playing() {
        let mut a = Audio::silent();
        a.load_clip("beep", wav(0.4, 8000)).unwrap();
        let v = a.play("beep", PlayParams::default()).unwrap();
        assert_eq!(a.voice_pitch(v), Some(1.0));
        a.update(0.1);
        // 0.3 s of clip left; at double speed that is 0.15 s.
        a.set_voice_pitch(v, 2.0);
        assert_eq!(a.voice_pitch(v), Some(2.0));
        a.update(0.1);
        assert!(a.is_playing(v));
        a.update(0.1);
        assert!(!a.is_playing(v), "rescaled remaining time expired");

        let looped = a
            .play(
                "beep",
                PlayParams {
                    looping: true,
                    ..PlayParams::default()
                },
            )
            .unwrap();
        a.set_voice_pitch(looped, f32::NAN);
        a.set_voice_pitch(looped, -1.0);
        assert_eq!(a.voice_pitch(looped), Some(1.0), "invalid rates ignored");
        a.set_voice_pitch(looped, 100.0);
        assert_eq!(a.voice_pitch(looped), Some(MAX_PITCH));
        a.set_voice_pitch(looped, 0.001);
        assert_eq!(a.voice_pitch(looped), Some(MIN_PITCH));
        a.set_voice_pitch(VoiceId(999), 2.0); // unknown voices are ignored
        assert_eq!(a.voice_pitch(VoiceId(999)), None);
    }

    #[test]
    fn looping_spatial_voice_lives_until_stopped() {
        let mut a = Audio::silent();
        a.load_clip("hum", wav(0.1, 8000)).unwrap();
        let v = a
            .play(
                "hum",
                PlayParams {
                    looping: true,
                    position: Some(Vec3::new(3.0, 0.0, 0.0)),
                    volume: 0.5,
                    ..PlayParams::default()
                },
            )
            .unwrap();
        a.update(5.0);
        assert!(a.is_playing(v));
        a.set_voice_position(v, Vec3::new(-3.0, 0.0, 1.0));
        a.set_voice_volume(v, 0.2);
        a.set_listener(Vec3::new(0.0, 1.0, 0.0), Quat::from_rotation_y(1.0));
        a.pause(v);
        a.resume(v);
        a.stop(v);
        assert!(!a.is_playing(v));
        a.stop(v); // idempotent
    }

    #[test]
    fn stop_all_and_master_volume() {
        let mut a = Audio::silent();
        a.load_clip("beep", wav(1.0, 8000)).unwrap();
        let ids: Vec<_> = (0..5)
            .map(|_| a.play("beep", PlayParams::default()).unwrap())
            .collect();
        assert_eq!(a.voice_count(), 5);
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            5
        );
        a.set_master_volume(0.5);
        assert_eq!(a.master_volume(), 0.5);
        a.set_master_volume(-1.0);
        assert_eq!(a.master_volume(), 0.0);
        a.set_master_volume(0.5);
        a.set_listener_volume(0.5);
        assert_eq!(a.output_volume(), 0.25);
        a.set_listener_volume(f32::NAN);
        assert_eq!(a.listener_volume(), 1.0);
        a.stop_all();
        assert_eq!(a.voice_count(), 0);
    }

    #[test]
    fn paused_voices_do_not_expire() {
        let mut a = Audio::silent();
        a.load_clip("beep", wav(0.1, 8000)).unwrap();
        let v = a.play("beep", PlayParams::default()).unwrap();
        a.pause(v);
        assert!(a.is_paused(v));
        a.update(1.0);
        assert!(a.is_playing(v), "paused voices are kept");
        a.resume(v);
        assert!(!a.is_paused(v));
        a.update(1.0);
        assert!(!a.is_playing(v));
    }

    #[test]
    fn invalid_params_are_sanitized() {
        let mut a = Audio::silent();
        a.load_clip("beep", wav(0.1, 8000)).unwrap();
        let v = a
            .play(
                "beep",
                PlayParams {
                    pitch: f32::NAN,
                    volume: f32::INFINITY,
                    max_distance: -5.0,
                    position: Some(Vec3::ZERO),
                    ..PlayParams::default()
                },
            )
            .unwrap();
        assert!(a.is_playing(v));
        a.update(f64::NAN);
        assert!(a.is_playing(v));
    }
}
