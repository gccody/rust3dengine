//! Voices: playing sounds, their lifetime, stealing and per-voice control.
//!
//! A voice is one playing instance of a clip on a bus. Voices are tracked by
//! the audio system even without a device: each keeps a logical playback
//! position (advanced by real time unless the voice or its bus is paused),
//! so headless games and tests observe the same lifetimes as players hear.
//!
//! **Limits.** At most `max_voices` voices are audible. Starting one more
//! steals the voice with the lowest priority — the oldest among equals,
//! and voices already fading out first — if its priority is not higher than
//! the new sound's; otherwise the new sound becomes *virtual*: tracked and
//! timed but silent. A clip can also cap its own instances
//! (`max_instances`): one-shot pooling that recycles the oldest instance so
//! rapid fire never floods the mixer with one sound.

use glam::Vec3;
use kira::listener::ListenerHandle;
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::sound::streaming::{StreamingSoundData, StreamingSoundHandle};
use kira::sound::{FromFileError, PlaybackState};
use kira::track::{SpatialTrackBuilder, SpatialTrackHandle, TrackHandle};
use kira::{Decibels, PlaySoundError, Tween};

use crate::bus::{MAX_FADE, MAX_GAIN, MUSIC, SFX, tween};
use crate::clip::{Clip, ClipData};
use crate::spatial::{Attenuation, Cone, VelocityTracker, doppler_ratio};
use crate::{Audio, AudioError, MAX_PITCH, MIN_PITCH, PlayParams, Ramp, VoiceId, linear_to_db};

/// Highest and lowest accepted voice priority.
pub const PRIORITY_RANGE: (i32, i32) = (-1000, 1000);
/// Priority of music started with [`Audio::play_music`].
pub const MUSIC_PRIORITY: i32 = 900;
/// Fade used when a voice is stolen or recycled (seconds).
const STEAL_FADE: f32 = 0.005;
/// Extra time a one-shot may run past its logical end on a real device
/// before it is considered finished (device and game clocks drift).
const DEVICE_GRACE: f64 = 0.25;

/// A kira sound handle of either kind.
pub(crate) enum SoundHandle {
    Static(StaticSoundHandle),
    Stream(StreamingSoundHandle<FromFileError>),
}

impl SoundHandle {
    fn state(&self) -> PlaybackState {
        match self {
            Self::Static(h) => h.state(),
            Self::Stream(h) => h.state(),
        }
    }

    fn position(&self) -> f64 {
        match self {
            Self::Static(h) => h.position(),
            Self::Stream(h) => h.position(),
        }
    }

    fn pause(&mut self, t: Tween) {
        match self {
            Self::Static(h) => h.pause(t),
            Self::Stream(h) => h.pause(t),
        }
    }

    fn resume(&mut self, t: Tween) {
        match self {
            Self::Static(h) => h.resume(t),
            Self::Stream(h) => h.resume(t),
        }
    }

    pub(crate) fn stop(&mut self, t: Tween) {
        match self {
            Self::Static(h) => h.stop(t),
            Self::Stream(h) => h.stop(t),
        }
    }

    fn set_volume(&mut self, linear: f32, t: Tween) {
        let db = Decibels(linear_to_db(linear));
        match self {
            Self::Static(h) => h.set_volume(db, t),
            Self::Stream(h) => h.set_volume(db, t),
        }
    }

    fn set_rate(&mut self, rate: f32, t: Tween) {
        let rate = f64::from(rate);
        match self {
            Self::Static(h) => h.set_playback_rate(rate, t),
            Self::Stream(h) => h.set_playback_rate(rate, t),
        }
    }
}

enum Prepared {
    Static(StaticSoundData),
    Stream(StreamingSoundData<FromFileError>),
}

/// Tween for stopping a sound: a declicking fade on a real device, an
/// immediate stop on the mock backend (nothing is heard, and the mock only
/// renders a few milliseconds per frame, so faded-out sounds would hold
/// their resources for many frames).
fn stop_tween(device: bool, seconds: f32) -> Tween {
    if device {
        tween(seconds)
    } else {
        Tween {
            duration: std::time::Duration::ZERO,
            ..Tween::default()
        }
    }
}

fn play_error<E: std::fmt::Debug>(e: PlaySoundError<E>) -> String {
    match e {
        PlaySoundError::SoundLimitReached => "the bus is out of sound slots".to_string(),
        PlaySoundError::IntoSoundError(inner) => format!("cannot start the sound: {inner:?}"),
    }
}

fn stream_error(e: PlaySoundError<FromFileError>) -> String {
    match e {
        PlaySoundError::IntoSoundError(inner) => format!("cannot start the stream: {inner}"),
        other => play_error(other),
    }
}

fn prepare(clip: &Clip, volume: f32, rate: f32, looping: bool) -> Result<Prepared, String> {
    let db = Decibels(linear_to_db(volume));
    let rate = f64::from(rate);
    Ok(match &clip.data {
        ClipData::Static(d) => {
            let mut d = d.volume(db).playback_rate(rate);
            if looping {
                d = d.loop_region(..);
            }
            Prepared::Static(d)
        }
        ClipData::Stream(s) => {
            let mut d = s
                .open()
                .map_err(|e| e.to_string())?
                .volume(db)
                .playback_rate(rate);
            if looping {
                d = d.loop_region(..);
            }
            Prepared::Stream(d)
        }
    })
}

macro_rules! play_on {
    ($track:expr, $prepared:expr) => {
        match $prepared {
            Prepared::Static(d) => $track.play(d).map(SoundHandle::Static).map_err(play_error),
            Prepared::Stream(d) => $track
                .play(d)
                .map(SoundHandle::Stream)
                .map_err(stream_error),
        }
    };
}

/// Spatial state of a voice.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Spatial {
    pub(crate) position: Vec3,
    pub(crate) direction: Vec3,
    pub(crate) attenuation: Attenuation,
    pub(crate) cone: Cone,
    pub(crate) doppler: f32,
    pub(crate) velocity: VelocityTracker,
    /// Distance × cone gain last applied.
    pub(crate) gain: f32,
    /// Doppler ratio last applied.
    pub(crate) doppler_ratio: f32,
}

impl Spatial {
    fn compute_gain(&self, listener: Vec3) -> f32 {
        let to_listener = listener - self.position;
        self.attenuation.gain(to_listener.length()) * self.cone.gain(self.direction, to_listener)
    }
}

/// One playing sound.
pub(crate) struct Voice {
    pub(crate) clip: String,
    pub(crate) bus: usize,
    pub(crate) sound: Option<SoundHandle>,
    pub(crate) track: Option<SpatialTrackHandle>,
    pub(crate) spatial: Option<Spatial>,
    pub(crate) priority: i32,
    pub(crate) looping: bool,
    pub(crate) paused: bool,
    pub(crate) volume: Ramp,
    pub(crate) pitch: f32,
    pub(crate) rate: f32,
    pub(crate) position: f64,
    pub(crate) duration: f64,
    /// Seconds of fade-out left once [`Audio::stop_with_fade`] was called.
    pub(crate) stopping: Option<f32>,
    pub(crate) streamed: bool,
    pub(crate) persistent: bool,
    pub(crate) owner: Option<u64>,
}

impl Voice {
    fn spatial_gain(&self) -> f32 {
        self.spatial.map_or(1.0, |s| s.gain)
    }
}

fn sanitize_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, MAX_GAIN)
    } else {
        log::warn!("audio: non-finite voice volume {volume} replaced by 1");
        1.0
    }
}

fn sanitize_pitch(pitch: f32) -> f32 {
    if pitch.is_finite() && pitch > 0.0 {
        pitch.clamp(MIN_PITCH, MAX_PITCH)
    } else {
        log::warn!("audio: invalid pitch {pitch} replaced by 1");
        1.0
    }
}

fn check_seconds(what: &str, seconds: f32) -> Result<f32, AudioError> {
    if seconds.is_finite() && seconds >= 0.0 {
        Ok(seconds.min(MAX_FADE))
    } else {
        Err(AudioError::InvalidValue {
            what: what.to_string(),
            value: seconds.to_string(),
        })
    }
}

/// Starts a prepared sound on a bus track, optionally inside a new spatial
/// sub-track. Returns the sound and its spatial track.
fn start_on_bus(
    track: &mut TrackHandle,
    listener: Option<&ListenerHandle>,
    spatial: Option<&Spatial>,
    prepared: Prepared,
) -> Result<(SoundHandle, Option<SpatialTrackHandle>), String> {
    match (spatial, listener) {
        (Some(s), Some(listener)) => {
            let builder = SpatialTrackBuilder::new()
                .attenuation_function(None)
                .volume(Decibels(linear_to_db(s.gain)))
                .persist_until_sounds_finish(true)
                .sound_capacity(1)
                .sub_track_capacity(1);
            let mut spatial_track = track
                .add_spatial_sub_track(listener, s.position, builder)
                .map_err(|e| e.to_string())?;
            let sound = play_on!(spatial_track, prepared)?;
            Ok((sound, Some(spatial_track)))
        }
        _ => play_on!(track, prepared).map(|s| (s, None)),
    }
}

impl Audio {
    /// Starts playing a loaded clip and returns its voice.
    ///
    /// Out-of-range volumes and pitches are clamped and non-finite ones
    /// replaced (with a log warning); an unknown clip or bus or a non-finite
    /// position is an error. Past the voice limit the lowest-priority,
    /// oldest voice is stolen, or the new voice plays silently (virtual) if
    /// every audible voice outranks it.
    pub fn play(&mut self, path: &str, params: PlayParams) -> Result<VoiceId, AudioError> {
        let bus_name = if params.bus.is_empty() {
            SFX
        } else {
            params.bus.as_str()
        };
        let bus = self.bus_index(bus_name)?;
        if let Some(p) = params.position
            && !p.is_finite()
        {
            return Err(AudioError::InvalidValue {
                what: "position".into(),
                value: format!("{p}"),
            });
        }
        let clip = self
            .clips
            .get(path)
            .ok_or_else(|| AudioError::UnknownClip(path.to_string()))?;
        let duration = clip.duration;
        let streamed = clip.streamed();
        let volume = sanitize_volume(params.volume);
        let pitch = sanitize_pitch(params.pitch);
        let fade_in = if params.fade_in.is_finite() {
            params.fade_in.clamp(0.0, MAX_FADE)
        } else {
            0.0
        };
        let priority = params.priority.clamp(PRIORITY_RANGE.0, PRIORITY_RANGE.1);

        // One-shot pooling: recycle the oldest instances of this clip.
        let limit = if params.max_instances > 0 {
            params.max_instances
        } else {
            self.clip_limits.get(path).copied().unwrap_or(0)
        };
        if limit > 0 {
            let instances: Vec<VoiceId> = self
                .voices
                .iter()
                .filter(|(_, v)| v.clip == path && v.stopping.is_none())
                .map(|(id, _)| *id)
                .collect();
            let excess = (instances.len() + 1).saturating_sub(limit as usize);
            for id in instances.into_iter().take(excess) {
                self.kill(id, STEAL_FADE);
                self.recycled_voices += 1;
            }
        }

        // Voice limit: steal or go virtual.
        let audible = self.voices.values().filter(|v| v.sound.is_some()).count();
        let mut refusal = None;
        if audible >= self.max_voices && !self.steal_for(priority) {
            refusal = Some(format!(
                "all {} voices are busy with higher-priority sounds",
                self.max_voices
            ));
        }

        let spatial = params.position.map(|position| {
            let mut s = Spatial {
                position,
                direction: if params.direction.is_finite() {
                    params.direction
                } else {
                    Vec3::NEG_Z
                },
                attenuation: params.attenuation.sanitized(),
                cone: params.cone.sanitized(),
                doppler: if params.doppler.is_finite() {
                    params.doppler.clamp(0.0, 10.0)
                } else {
                    0.0
                },
                velocity: VelocityTracker::default(),
                gain: 1.0,
                doppler_ratio: 1.0,
            };
            s.velocity.update(position, 0.0);
            s.gain = s.compute_gain(self.listener_position);
            s
        });

        let started = match refusal {
            Some(reason) => Err(reason),
            None => {
                let initial = if fade_in > 0.0 { 0.0 } else { volume };
                let clip = self
                    .clips
                    .get(path)
                    .ok_or_else(|| AudioError::UnknownClip(path.to_string()))?;
                match self.buses.get_mut(bus).and_then(|b| b.track.as_mut()) {
                    Some(track) => prepare(clip, initial, pitch, params.looping).and_then(|p| {
                        start_on_bus(track, self.listener.as_ref(), spatial.as_ref(), p)
                    }),
                    None if self.driver.is_some() => Err("the bus has no audio track".into()),
                    None => Err(String::new()),
                }
            }
        };
        let (sound, track) = match started {
            Ok((mut sound, track)) => {
                if fade_in > 0.0 {
                    sound.set_volume(volume, tween(fade_in));
                }
                (Some(sound), track)
            }
            Err(message) => {
                if self.driver.is_some() {
                    self.dropped_voices += 1;
                    if self.dropped_voices == 1 || self.dropped_voices.is_multiple_of(256) {
                        log::warn!(
                            "`{path}` plays silently: {message} ({} sounds dropped so far)",
                            self.dropped_voices
                        );
                    }
                }
                (None, None)
            }
        };
        let mut ramp = Ramp::new(if fade_in > 0.0 { 0.0 } else { volume });
        if fade_in > 0.0 {
            ramp.start(volume, fade_in);
        }
        let id = VoiceId(self.next_voice);
        self.next_voice += 1;
        self.voices.insert(
            id,
            Voice {
                clip: path.to_string(),
                bus,
                sound,
                track,
                spatial,
                priority,
                looping: params.looping,
                paused: false,
                volume: ramp,
                pitch,
                rate: pitch,
                position: 0.0,
                duration,
                stopping: None,
                streamed,
                persistent: params.persistent,
                owner: params.owner,
            },
        );
        Ok(id)
    }

    /// Steals the weakest audible voice if it does not outrank `priority`.
    fn steal_for(&mut self, priority: i32) -> bool {
        let victim = self
            .voices
            .iter()
            .filter(|(_, v)| v.sound.is_some())
            .min_by_key(|(id, v)| (v.stopping.is_none(), v.priority, **id))
            .map(|(id, v)| (*id, v.stopping.is_some(), v.priority));
        match victim {
            Some((id, stopping, p)) if stopping || p <= priority => {
                self.kill(id, STEAL_FADE);
                self.stolen_voices += 1;
                true
            }
            _ => false,
        }
    }

    /// Removes a voice now, stopping its sound over `fade` seconds.
    pub(crate) fn kill(&mut self, voice: VoiceId, fade: f32) {
        let device = self.has_device();
        if let Some(mut v) = self.voices.remove(&voice)
            && let Some(s) = &mut v.sound
        {
            s.stop(stop_tween(device, fade));
        }
        if self.music == Some(voice) {
            self.music = None;
        }
    }

    /// Stops a voice (no-op if it already finished).
    pub fn stop(&mut self, voice: VoiceId) {
        self.kill(voice, 0.0);
    }

    /// Stops a voice, fading it out over `seconds`. The voice reports
    /// `is_playing() == false` immediately but keeps its slot until the fade
    /// ends (it is the first candidate for stealing).
    pub fn stop_with_fade(&mut self, voice: VoiceId, seconds: f32) -> Result<(), AudioError> {
        let seconds = check_seconds("fade time", seconds)?;
        if seconds <= 0.0 {
            self.stop(voice);
            return Ok(());
        }
        let device = self.has_device();
        if let Some(v) = self.voices.get_mut(&voice)
            && v.stopping.is_none()
        {
            v.stopping = Some(seconds);
            v.volume.start(0.0, seconds);
            if let Some(s) = &mut v.sound {
                s.stop(stop_tween(device, seconds));
            }
        }
        if self.music == Some(voice) {
            self.music = None;
        }
        Ok(())
    }

    /// Stops every voice, including persistent ones (editor stop).
    pub fn stop_all(&mut self) {
        let device = self.has_device();
        for (_, mut v) in std::mem::take(&mut self.voices) {
            if let Some(s) = &mut v.sound {
                s.stop(stop_tween(device, 0.0));
            }
        }
        self.music = None;
    }

    /// Stops every voice not marked persistent (scene changes). Returns how
    /// many were stopped.
    pub fn stop_scene_voices(&mut self) -> usize {
        let doomed: Vec<VoiceId> = self
            .voices
            .iter()
            .filter(|(_, v)| !v.persistent)
            .map(|(id, _)| *id)
            .collect();
        for id in &doomed {
            self.kill(*id, 0.0);
        }
        doomed.len()
    }

    /// Pauses a voice (it keeps its position).
    pub fn pause(&mut self, voice: VoiceId) {
        if let Some(v) = self.voices.get_mut(&voice)
            && !v.paused
        {
            v.paused = true;
            if let Some(s) = &mut v.sound {
                s.pause(Tween::default());
            }
        }
    }

    /// Resumes a paused voice.
    pub fn resume(&mut self, voice: VoiceId) {
        if let Some(v) = self.voices.get_mut(&voice)
            && v.paused
        {
            v.paused = false;
            if let Some(s) = &mut v.sound {
                s.resume(Tween::default());
            }
        }
    }

    /// Sets the linear volume of a voice immediately (non-finite values are
    /// ignored with a warning, others clamped to `0..=4`).
    pub fn set_voice_volume(&mut self, voice: VoiceId, volume: f32) {
        if !volume.is_finite() {
            log::warn!(
                "audio: ignoring non-finite volume {volume} for voice {}",
                voice.0
            );
            return;
        }
        // A zero-length fade cannot fail once the value is finite.
        let _ = self.fade_voice(voice, volume, 0.0);
    }

    /// Fades a voice's linear volume to `volume` over `seconds`.
    pub fn fade_voice(
        &mut self,
        voice: VoiceId,
        volume: f32,
        seconds: f32,
    ) -> Result<(), AudioError> {
        if !volume.is_finite() {
            return Err(AudioError::InvalidValue {
                what: "volume".into(),
                value: volume.to_string(),
            });
        }
        let seconds = check_seconds("fade time", seconds)?;
        let volume = volume.clamp(0.0, MAX_GAIN);
        if let Some(v) = self.voices.get_mut(&voice)
            && v.stopping.is_none()
        {
            v.volume.start(volume, seconds);
            if let Some(s) = &mut v.sound {
                s.set_volume(volume, tween(seconds));
            }
        }
        Ok(())
    }

    /// Current linear volume of a voice (follows fades).
    pub fn voice_volume(&self, voice: VoiceId) -> Option<f32> {
        self.voices.get(&voice).map(|v| v.volume.value())
    }

    /// Changes the playback rate (pitch) of a playing voice, e.g. an engine
    /// loop following the RPM. Non-finite or non-positive rates are ignored
    /// and the rate is clamped to [`MIN_PITCH`]..=[`MAX_PITCH`]; doppler
    /// shifts multiply it.
    pub fn set_voice_pitch(&mut self, voice: VoiceId, pitch: f32) {
        if !(pitch.is_finite() && pitch > 0.0) {
            return;
        }
        let pitch = pitch.clamp(MIN_PITCH, MAX_PITCH);
        if let Some(v) = self.voices.get_mut(&voice) {
            v.pitch = pitch;
            let ratio = v.spatial.map_or(1.0, |s| s.doppler_ratio);
            v.rate = (pitch * ratio).clamp(MIN_PITCH, MAX_PITCH);
            if let Some(s) = &mut v.sound {
                s.set_rate(v.rate, Tween::default());
            }
        }
    }

    /// Base playback rate of a live voice (without doppler).
    pub fn voice_pitch(&self, voice: VoiceId) -> Option<f32> {
        self.voices.get(&voice).map(|v| v.pitch)
    }

    /// Effective playback rate of a live voice (pitch × doppler).
    pub fn voice_rate(&self, voice: VoiceId) -> Option<f32> {
        self.voices.get(&voice).map(|v| v.rate)
    }

    /// Moves a spatial voice (non-finite positions are ignored).
    pub fn set_voice_position(&mut self, voice: VoiceId, position: Vec3) {
        if !position.is_finite() {
            return;
        }
        if let Some(v) = self.voices.get_mut(&voice)
            && let Some(s) = &mut v.spatial
        {
            s.position = position;
            if let Some(track) = &mut v.track {
                track.set_position(position, Tween::default());
            }
        }
    }

    /// World position of a spatial voice.
    pub fn voice_position(&self, voice: VoiceId) -> Option<Vec3> {
        self.voices.get(&voice)?.spatial.map(|s| s.position)
    }

    fn spatial_mut(&mut self, voice: VoiceId) -> Result<Option<&mut Spatial>, AudioError> {
        match self.voices.get_mut(&voice) {
            None => Ok(None),
            Some(v) => match &mut v.spatial {
                Some(s) => Ok(Some(s)),
                None => Err(AudioError::NotSpatial(voice.0)),
            },
        }
    }

    /// Sets the facing direction of a spatial voice (used by its cone).
    pub fn set_voice_direction(
        &mut self,
        voice: VoiceId,
        direction: Vec3,
    ) -> Result<(), AudioError> {
        if !direction.is_finite() {
            return Err(AudioError::InvalidValue {
                what: "direction".into(),
                value: format!("{direction}"),
            });
        }
        if let Some(s) = self.spatial_mut(voice)? {
            s.direction = direction;
        }
        Ok(())
    }

    /// Replaces the distance attenuation of a spatial voice.
    pub fn set_voice_attenuation(
        &mut self,
        voice: VoiceId,
        attenuation: Attenuation,
    ) -> Result<(), AudioError> {
        if let Some(s) = self.spatial_mut(voice)? {
            s.attenuation = attenuation.sanitized();
        }
        Ok(())
    }

    /// Replaces the directivity cone of a spatial voice.
    pub fn set_voice_cone(&mut self, voice: VoiceId, cone: Cone) -> Result<(), AudioError> {
        if let Some(s) = self.spatial_mut(voice)? {
            s.cone = cone.sanitized();
        }
        Ok(())
    }

    /// Sets the doppler strength of a spatial voice (0 = off, 1 = physical,
    /// at most 10).
    pub fn set_voice_doppler(&mut self, voice: VoiceId, factor: f32) -> Result<(), AudioError> {
        if !(factor.is_finite() && factor >= 0.0) {
            return Err(AudioError::InvalidValue {
                what: "doppler factor".into(),
                value: factor.to_string(),
            });
        }
        if let Some(s) = self.spatial_mut(voice)? {
            s.doppler = factor.min(10.0);
        }
        Ok(())
    }

    /// Distance × cone gain currently applied to a spatial voice.
    pub fn voice_spatial_gain(&self, voice: VoiceId) -> Option<f32> {
        self.voices.get(&voice)?.spatial.map(|s| s.gain)
    }

    /// Sets a voice's priority (clamped to [`PRIORITY_RANGE`]).
    pub fn set_voice_priority(&mut self, voice: VoiceId, priority: i32) {
        if let Some(v) = self.voices.get_mut(&voice) {
            v.priority = priority.clamp(PRIORITY_RANGE.0, PRIORITY_RANGE.1);
        }
    }

    /// Priority of a live voice.
    pub fn voice_priority(&self, voice: VoiceId) -> Option<i32> {
        self.voices.get(&voice).map(|v| v.priority)
    }

    /// Persistent voices survive [`Audio::stop_scene_voices`].
    pub fn set_voice_persistent(&mut self, voice: VoiceId, persistent: bool) {
        if let Some(v) = self.voices.get_mut(&voice) {
            v.persistent = persistent;
        }
    }

    /// Does a live voice survive scene changes?
    pub fn voice_persistent(&self, voice: VoiceId) -> Option<bool> {
        self.voices.get(&voice).map(|v| v.persistent)
    }

    /// Tags a voice with an owner id (the runtime stores the entity), shown
    /// in state reports.
    pub fn set_voice_owner(&mut self, voice: VoiceId, owner: Option<u64>) {
        if let Some(v) = self.voices.get_mut(&voice) {
            v.owner = owner;
        }
    }

    /// Playback position of a voice in seconds into the clip.
    pub fn voice_playback_position(&self, voice: VoiceId) -> Option<f64> {
        let v = self.voices.get(&voice)?;
        match (&v.sound, self.has_device()) {
            (Some(s), true) => Some(s.position()),
            _ => Some(v.position),
        }
    }

    /// Returns `true` if the voice is paused (by [`Audio::pause`]).
    pub fn is_paused(&self, voice: VoiceId) -> bool {
        self.voices.get(&voice).is_some_and(|v| v.paused)
    }

    /// Returns `true` while the voice is playing or paused (not once it was
    /// stopped, even while a stop fade is still audible).
    pub fn is_playing(&self, voice: VoiceId) -> bool {
        self.voices
            .get(&voice)
            .is_some_and(|v| v.stopping.is_none())
    }

    /// `true` if the voice is tracked but silent (over the voice limit).
    pub fn is_virtual(&self, voice: VoiceId) -> bool {
        self.voices.get(&voice).is_some_and(|v| v.sound.is_none())
    }

    /// Does a live voice loop?
    pub fn voice_looping(&self, voice: VoiceId) -> Option<bool> {
        self.voices.get(&voice).map(|v| v.looping)
    }

    /// Clip path of a live voice.
    pub fn voice_clip(&self, voice: VoiceId) -> Option<&str> {
        self.voices.get(&voice).map(|v| v.clip.as_str())
    }

    /// Bus name of a live voice.
    pub fn voice_bus(&self, voice: VoiceId) -> Option<&str> {
        let v = self.voices.get(&voice)?;
        self.buses.get(v.bus).map(|b| b.name.as_str())
    }

    /// Final linear gain of a voice: its volume × distance and cone gain ×
    /// every bus volume up to `master` × the listener volume.
    pub fn voice_output_gain(&self, voice: VoiceId) -> Option<f32> {
        let v = self.voices.get(&voice)?;
        Some(
            v.volume.value() * v.spatial_gain() * self.bus_chain_gain(v.bus) * self.listener_volume,
        )
    }

    /// Number of live voices (including silent virtual ones and voices
    /// fading out after a stop).
    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }

    /// Live voices in start order.
    pub fn voices(&self) -> Vec<VoiceId> {
        self.voices.keys().copied().collect()
    }

    /// Voices that currently produce sound (count against the limit).
    pub fn audible_voice_count(&self) -> usize {
        self.voices.values().filter(|v| v.sound.is_some()).count()
    }

    /// How many sounds were started as silent virtual voices because every
    /// voice was busy with higher-priority sounds or the backend refused.
    pub fn dropped_voice_count(&self) -> u64 {
        self.dropped_voices
    }

    /// How many voices were stolen by higher- or equal-priority sounds.
    pub fn stolen_voice_count(&self) -> u64 {
        self.stolen_voices
    }

    /// How many voices were recycled by per-clip instance limits.
    pub fn recycled_voice_count(&self) -> u64 {
        self.recycled_voices
    }

    /// Plays a clip as music: streamed (if it was loaded so), looping, on the
    /// `music` bus, persistent across scene changes. A previous music voice
    /// fades out over `fade` seconds while the new one fades in
    /// (a crossfade; 0 switches immediately).
    pub fn play_music(&mut self, path: &str, fade: f32) -> Result<VoiceId, AudioError> {
        let fade = check_seconds("crossfade time", fade)?;
        if !self.clips.contains_key(path) {
            return Err(AudioError::UnknownClip(path.to_string()));
        }
        if let Some(old) = self.music.take() {
            self.stop_with_fade(old, fade)?;
        }
        let id = self.play(
            path,
            PlayParams {
                bus: MUSIC.to_string(),
                looping: true,
                priority: MUSIC_PRIORITY,
                persistent: true,
                fade_in: fade,
                ..PlayParams::default()
            },
        )?;
        self.music = Some(id);
        Ok(id)
    }

    /// Fades out the current music over `fade` seconds.
    pub fn stop_music(&mut self, fade: f32) -> Result<(), AudioError> {
        let fade = check_seconds("fade time", fade)?;
        if let Some(old) = self.music.take() {
            self.stop_with_fade(old, fade)?;
        }
        Ok(())
    }

    /// The current music voice.
    pub fn music_voice(&self) -> Option<VoiceId> {
        self.music.filter(|v| self.is_playing(*v))
    }

    /// Per-frame voice bookkeeping (see [`Audio::update`]).
    pub(crate) fn update_voices(&mut self, dt: f32) {
        let device = self.has_device();
        let listener = self.listener_position;
        let listener_velocity = self.listener_velocity.velocity();
        let paused: Vec<bool> = (0..self.buses.len())
            .map(|i| self.bus_paused_at(i))
            .collect();
        let smoothing = tween(dt.clamp(0.0, 0.1));
        let mut finished = Vec::new();
        for (id, v) in &mut self.voices {
            let advancing = !v.paused && !paused.get(v.bus).copied().unwrap_or(false);
            let step = if advancing { dt } else { 0.0 };
            v.volume.advance(step);

            if let Some(s) = &mut v.spatial {
                s.velocity.update(s.position, step);
                let gain = s.compute_gain(listener);
                if (linear_to_db(gain) - linear_to_db(s.gain)).abs() > 0.05
                    && let Some(track) = &mut v.track
                {
                    track.set_volume(Decibels(linear_to_db(gain)), smoothing);
                }
                s.gain = gain;
                let ratio = if s.doppler > 0.0 && advancing {
                    doppler_ratio(
                        s.position,
                        s.velocity.velocity(),
                        listener,
                        listener_velocity,
                        s.doppler,
                    )
                } else {
                    1.0
                };
                s.doppler_ratio = ratio;
                let rate = (v.pitch * ratio).clamp(MIN_PITCH, MAX_PITCH);
                if (rate - v.rate).abs() > 1.0e-3 {
                    v.rate = rate;
                    if let Some(sound) = &mut v.sound {
                        sound.set_rate(rate, smoothing);
                    }
                }
            }

            if let Some(left) = &mut v.stopping {
                *left -= step;
                if *left <= 0.0 {
                    finished.push(*id);
                    continue;
                }
            }

            v.position += f64::from(step) * f64::from(v.rate);
            if v.looping {
                if v.duration > 0.0 {
                    v.position = v.position.rem_euclid(v.duration);
                }
                continue;
            }
            let real_stopped = device
                && v.sound
                    .as_ref()
                    .is_some_and(|s| s.state() == PlaybackState::Stopped);
            let grace = if device && v.sound.is_some() {
                DEVICE_GRACE
            } else {
                0.0
            };
            if real_stopped || v.position >= v.duration + grace {
                finished.push(*id);
            }
        }
        for id in finished {
            if let Some(mut v) = self.voices.remove(&id)
                && let Some(s) = &mut v.sound
            {
                // Without a device the backend's sound is still "playing":
                // stop it so the mock can free its resources.
                s.stop(stop_tween(false, 0.0));
            }
            if self.music == Some(id) {
                self.music = None;
            }
        }
    }
}
