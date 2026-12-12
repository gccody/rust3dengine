//! Voices: playing sounds, their lifetime, virtualization and per-voice
//! control.
//!
//! A voice is one playing instance of a clip on a bus. Every voice keeps a
//! logical playback position (advanced by real time unless the voice or its
//! bus is paused; on a device it follows kira's real position), so headless
//! games and tests observe the same lifetimes players hear.
//!
//! **Real and virtual voices.** At most `max_voices` voices produce sound
//! (*real* voices), and at most `max_streams` of them stream. Other voices
//! are *virtual*: tracked, timed and positioned, but silent, and they cost
//! no mixing. A voice is virtualized when
//!
//! * a more important sound needs its slot (*stolen*): the victim is the
//!   real voice with the lowest priority, then the lowest audibility
//!   (volume × distance/cone gain × bus gains), then the oldest — a voice
//!   that is fading out after a stop is preferred only among equal
//!   priorities and is stopped rather than virtualized;
//! * it becomes inaudible (beyond its maximum distance, faded or muted to
//!   silence).
//!
//! Every frame the most important virtual voices are *promoted* back to
//! real voices — resuming at their current logical position — as soon as a
//! slot is free or a clearly less important voice holds one. Voices are
//! capped at four times the voice limit: past that a new sound replaces the
//! weakest silent voice of the same or lower priority, or is refused with an
//! error when everything alive outranks it (a runaway script, not a busy
//! scene).
//!
//! A clip can also cap its own instances (`max_instances`): one-shot pooling
//! that either recycles the oldest instance or refuses the new one.

use glam::Vec3;
use kira::listener::ListenerHandle;
use kira::sound::PlaybackState;
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::sound::streaming::{StreamingSoundData, StreamingSoundHandle};
use kira::track::{SpatialTrackBuilder, SpatialTrackHandle, TrackHandle};
use kira::{Decibels, PlaySoundError, Tween};

use crate::bus::{MAX_FADE, MAX_GAIN, MUSIC, SFX, tween};
use crate::clip::{Clip, ClipData};
use crate::decoder::{StreamDecoder, StreamError};
use crate::spatial::{Attenuation, Cone, VelocityTracker, doppler_ratio};
use crate::{Audio, AudioError, MAX_PITCH, MIN_PITCH, PlayParams, Ramp, VoiceId, linear_to_db};

/// Highest and lowest accepted voice priority.
pub const PRIORITY_RANGE: (i32, i32) = (-1000, 1000);
/// Priority of music started with [`Audio::play_music`].
pub const MUSIC_PRIORITY: i32 = 900;
/// Audibility below which a voice gives up its real slot (about -66 dB).
pub const AUDIBLE_FLOOR: f32 = 0.0005;
/// Virtual voices allowed per voice of the limit.
pub const VIRTUAL_FACTOR: usize = 4;
/// A device voice whose playback position does not move for this long
/// while it should be playing is stopped as failed (seconds).
pub const STALL_LIMIT: f32 = 5.0;
/// Fade used when a voice is stolen or recycled (seconds).
const STEAL_FADE: f32 = 0.005;
/// Fade-in of a promoted voice (seconds).
const PROMOTE_FADE: f32 = 0.02;
/// A virtual voice must be this much more audible than the real voice it
/// would replace at equal priority (prevents voices trading places every
/// frame).
const PROMOTE_HYSTERESIS: f32 = 2.0;
/// Most virtual voices promoted per frame.
const MAX_PROMOTIONS: usize = 16;
/// One-shots with less than this left are not promoted (seconds).
const MIN_PROMOTE_REMAINING: f64 = 0.05;
/// Errors kept for [`Audio::take_errors`].
const MAX_PENDING_ERRORS: usize = 64;

/// What starting one more instance of a clip at its `max_instances` limit
/// does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstancePolicy {
    /// Stop the oldest instance (rapid fire stays responsive).
    #[default]
    RecycleOldest,
    /// Do not start the new instance ([`Audio::play`] returns
    /// [`VoiceId::NONE`]); footsteps and impacts that should not pile up.
    RefuseNew,
}

/// A per-clip instance limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InstanceLimit {
    pub(crate) max: u32,
    pub(crate) policy: InstancePolicy,
}

/// A kira sound handle of either kind.
pub(crate) enum SoundHandle {
    Static(StaticSoundHandle),
    Stream(StreamingSoundHandle<StreamError>),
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

    pub(crate) fn pause(&mut self, t: Tween) {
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

    /// An error the stream's decode thread reported.
    fn pop_error(&mut self) -> Option<StreamError> {
        match self {
            Self::Static(_) => None,
            Self::Stream(h) => h.pop_error(),
        }
    }
}

enum Prepared {
    Static(StaticSoundData),
    Stream(StreamingSoundData<StreamError>),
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

fn stream_error(e: PlaySoundError<StreamError>) -> String {
    match e {
        PlaySoundError::IntoSoundError(inner) => format!("cannot start the stream: {inner}"),
        other => play_error(other),
    }
}

fn prepare(clip: &Clip, volume: f32, rate: f32, looping: bool, start: f64) -> Prepared {
    let db = Decibels(linear_to_db(volume));
    let rate = f64::from(rate);
    let start = start.clamp(0.0, clip.duration.max(0.0));
    match &clip.data {
        ClipData::Static(d) => {
            let mut d = d.volume(db).playback_rate(rate).start_position(start);
            if looping {
                d = d.loop_region(..);
            }
            Prepared::Static(d)
        }
        ClipData::Stream { source, info } => {
            let mut d = StreamingSoundData::from_decoder(StreamDecoder::new(source.clone(), *info))
                .volume(db)
                .playback_rate(rate)
                .start_position(start);
            if looping {
                d = d.loop_region(..);
            }
            Prepared::Stream(d)
        }
    }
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
    /// Velocity supplied by the host (physics), preferred over the estimate.
    pub(crate) velocity_override: Option<Vec3>,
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

    fn velocity(&self) -> Vec3 {
        self.velocity_override
            .unwrap_or_else(|| self.velocity.velocity())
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
    /// Seconds a real device voice's position has not moved.
    stalled: f32,
}

impl Voice {
    fn spatial_gain(&self) -> f32 {
        self.spatial.map_or(1.0, |s| s.gain)
    }

    fn remaining(&self) -> f64 {
        if self.looping {
            f64::INFINITY
        } else {
            self.duration - self.position
        }
    }
}

/// Ranking of a voice for stealing (smaller = stolen first).
#[derive(Clone, Copy, Debug)]
struct Rank {
    priority: i32,
    stopping: bool,
    audibility: f32,
    id: VoiceId,
}

impl Rank {
    fn cmp_weakness(&self, other: &Self) -> std::cmp::Ordering {
        self.priority
            .cmp(&other.priority)
            .then((!self.stopping).cmp(&!other.stopping))
            .then(self.audibility.total_cmp(&other.audibility))
            .then(self.id.cmp(&other.id))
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

pub(crate) fn check_seconds(what: &str, seconds: f32) -> Result<f32, AudioError> {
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
    /// Most voices (real and virtual) tracked at once.
    pub fn voice_cap(&self) -> usize {
        self.max_voices * VIRTUAL_FACTOR
    }

    /// Audibility used for ranking: target volume × distance/cone gain × bus
    /// gains (0 for voices fading out).
    fn audibility(&self, v: &Voice) -> f32 {
        if v.stopping.is_some() {
            0.0
        } else {
            v.volume.target() * v.spatial_gain() * self.bus_chain_gain(v.bus)
        }
    }

    fn rank(&self, id: VoiceId, v: &Voice) -> Rank {
        Rank {
            priority: v.priority,
            stopping: v.stopping.is_some(),
            audibility: self.audibility(v),
            id,
        }
    }

    fn push_error(&mut self, message: String) {
        log::error!("{message}");
        if self.errors.len() < MAX_PENDING_ERRORS {
            self.errors.push(message);
        }
    }

    /// Errors the audio system ran into since the last call (failed streams,
    /// stalled voices); the runtime forwards them to the engine log.
    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Frees a real slot (and a stream slot when `stream`) for a sound of
    /// `priority` and `audibility`, stealing weaker voices if needed.
    /// `strict` (promotions) demands a clear audibility margin at equal
    /// priority. Returns whether the sound may play.
    fn make_room(
        &mut self,
        priority: i32,
        audibility: f32,
        stream: bool,
        exclude: Option<VoiceId>,
        strict: bool,
    ) -> bool {
        for _ in 0..3 {
            let real = self.voices.values().filter(|v| v.sound.is_some()).count();
            let real_streams = self
                .voices
                .values()
                .filter(|v| v.sound.is_some() && v.streamed)
                .count();
            let need_stream = stream && real_streams >= self.max_streams;
            if real < self.max_voices && !need_stream {
                return true;
            }
            let victim = self
                .voices
                .iter()
                .filter(|(id, v)| {
                    v.sound.is_some() && Some(**id) != exclude && (!need_stream || v.streamed)
                })
                .map(|(id, v)| self.rank(*id, v))
                .min_by(Rank::cmp_weakness);
            let Some(victim) = victim else {
                return false;
            };
            let steal = if victim.stopping {
                victim.priority <= priority
            } else if victim.priority != priority {
                victim.priority < priority
            } else if strict {
                victim.audibility * PROMOTE_HYSTERESIS < audibility
            } else {
                victim.audibility <= audibility
            };
            if !steal {
                return false;
            }
            self.stolen_voices += 1;
            if victim.stopping {
                self.kill(victim.id, STEAL_FADE);
            } else {
                self.virtualize(victim.id);
            }
        }
        false
    }

    /// Turns a real voice into a virtual one (it keeps its position).
    fn virtualize(&mut self, id: VoiceId) {
        let device = self.has_device();
        if let Some(v) = self.voices.get_mut(&id)
            && let Some(mut sound) = v.sound.take()
        {
            if device {
                v.position = sound.position();
            }
            sound.stop(stop_tween(device, STEAL_FADE));
            v.track = None;
            v.stalled = 0.0;
            self.virtualized_voices += 1;
        }
    }

    /// Starts the kira sound of a voice at `start` seconds; `fade` blends it
    /// in from silence. Returns an error message if the backend refused.
    fn start_sound(&mut self, id: VoiceId, start: f64, fade: f32) -> Result<(), String> {
        let Some(v) = self.voices.get(&id) else {
            return Err("unknown voice".into());
        };
        let Some(clip) = self.clips.get(&v.clip) else {
            return Err(format!("clip `{}` was unloaded", v.clip));
        };
        if let ClipData::Stream { source, .. } = &clip.data {
            source.available()?;
        }
        let volume = v.volume.value();
        let initial = if fade > 0.0 { 0.0 } else { volume };
        let prepared = prepare(clip, initial, v.rate, v.looping, start);
        let spatial = v.spatial;
        let bus = v.bus;
        let paused = v.paused;
        let (mut sound, track) = match self.buses.get_mut(bus).and_then(|b| b.track.as_mut()) {
            Some(track) => start_on_bus(track, self.listener.as_ref(), spatial.as_ref(), prepared)?,
            None => return Err("the bus has no audio track".into()),
        };
        if fade > 0.0 {
            sound.set_volume(volume, tween(fade));
        }
        if paused {
            sound.pause(Tween::default());
        }
        if let Some(v) = self.voices.get_mut(&id) {
            v.sound = Some(sound);
            v.track = track;
            v.stalled = 0.0;
        }
        Ok(())
    }

    /// Starts playing a loaded clip and returns its voice.
    ///
    /// Out-of-range volumes and pitches are clamped and non-finite ones
    /// replaced (with a log warning); an unknown clip or bus, a non-finite
    /// position, a streamed clip whose file disappeared and exceeding
    /// [`Audio::voice_cap`] are errors. Past the voice limit the new voice
    /// steals a weaker one or starts virtual (see the module docs). With
    /// [`InstancePolicy::RefuseNew`] a sound over its instance limit returns
    /// [`VoiceId::NONE`].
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
        if let ClipData::Stream { source, .. } = &clip.data {
            source.available().map_err(|message| AudioError::Decode {
                path: path.to_string(),
                message,
            })?;
        }
        let volume = sanitize_volume(params.volume);
        let pitch = sanitize_pitch(params.pitch);
        let fade_in = if params.fade_in.is_finite() {
            params.fade_in.clamp(0.0, MAX_FADE)
        } else {
            0.0
        };
        let start = if params.start.is_finite() && params.start > 0.0 {
            params.start.min(duration.max(0.0))
        } else {
            0.0
        };
        let priority = params.priority.clamp(PRIORITY_RANGE.0, PRIORITY_RANGE.1);

        // One-shot pooling.
        let limit = if params.max_instances > 0 {
            Some(InstanceLimit {
                max: params.max_instances,
                policy: params.instance_policy,
            })
        } else {
            self.clip_limits.get(path).copied()
        };
        if let Some(limit) = limit {
            let instances: Vec<VoiceId> = self
                .voices
                .iter()
                .filter(|(_, v)| v.clip == path && v.stopping.is_none())
                .map(|(id, _)| *id)
                .collect();
            let excess = (instances.len() + 1).saturating_sub(limit.max as usize);
            if excess > 0 {
                if limit.policy == InstancePolicy::RefuseNew {
                    self.refused_voices += 1;
                    return Ok(VoiceId::NONE);
                }
                for id in instances.into_iter().take(excess) {
                    self.kill(id, STEAL_FADE);
                    self.recycled_voices += 1;
                }
            }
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
                velocity_override: None,
                gain: 1.0,
                doppler_ratio: 1.0,
            };
            s.velocity.update(position, 0.0);
            s.gain = s.compute_gain(self.listener_position);
            s
        });
        let audibility = volume * spatial.map_or(1.0, |s| s.gain) * self.bus_chain_gain(bus);

        // Bound the total: drop the weakest virtual voice or refuse.
        if self.voices.len() >= self.voice_cap() {
            let weakest = self
                .voices
                .iter()
                .filter(|(_, v)| v.sound.is_none())
                .map(|(id, v)| self.rank(*id, v))
                .min_by(Rank::cmp_weakness);
            match weakest {
                // Silent voices of the same or lower priority are worth less
                // than a new sound (a burst of shots replaces the shots it
                // already silenced).
                Some(w) if w.priority <= priority || w.stopping => {
                    self.kill(w.id, 0.0);
                    self.refused_voices += 1;
                }
                _ => {
                    self.refused_voices += 1;
                    return Err(AudioError::VoiceLimit {
                        limit: self.voice_cap(),
                    });
                }
            }
        }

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
                sound: None,
                track: None,
                spatial,
                priority,
                looping: params.looping,
                paused: false,
                volume: ramp,
                pitch,
                rate: pitch,
                position: start,
                duration,
                stopping: None,
                streamed,
                persistent: params.persistent,
                owner: params.owner,
                stalled: 0.0,
            },
        );
        if let Some(log) = &mut self.started {
            if log.len() >= crate::MAX_RECORDED_STARTS {
                log.pop_front();
            }
            log.push_back(crate::StartedVoice {
                id,
                clip: path.to_string(),
                bus: bus_name.to_string(),
                spatial: params.position.is_some(),
                looping: params.looping,
                owner: params.owner,
                volume,
            });
        }
        if self.driver.is_none() || audibility < AUDIBLE_FLOOR {
            // Inaudible from the start: no slot needed.
            return Ok(id);
        }
        let started = if self.make_room(priority, audibility, streamed, Some(id), false) {
            self.start_sound(id, start, fade_in)
        } else {
            Err(format!(
                "all {} voices are busy with more important sounds",
                self.max_voices
            ))
        };
        if let Err(message) = started {
            self.dropped_voices += 1;
            if self.dropped_voices == 1 || self.dropped_voices.is_multiple_of(256) {
                log::warn!(
                    "`{path}` starts virtual: {message} ({} so far)",
                    self.dropped_voices
                );
            }
        }
        Ok(id)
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
    /// ends. A voice that is paused, virtual or on a paused bus cannot be
    /// heard fading and stops at once.
    pub fn stop_with_fade(&mut self, voice: VoiceId, seconds: f32) -> Result<(), AudioError> {
        let seconds = check_seconds("fade time", seconds)?;
        let silent = self
            .voices
            .get(&voice)
            .is_some_and(|v| v.paused || v.sound.is_none() || self.bus_paused_at(v.bus));
        if seconds <= 0.0 || silent {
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

    /// Stops voices that are fading out on buses the game just paused (their
    /// fade could never finish while the bus is frozen).
    pub(crate) fn stop_fading_on_paused_buses(&mut self) {
        let doomed: Vec<VoiceId> = self
            .voices
            .iter()
            .filter(|(_, v)| v.stopping.is_some() && self.bus_paused_at(v.bus))
            .map(|(id, _)| *id)
            .collect();
        for id in doomed {
            self.kill(id, 0.0);
        }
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
        self.stop_scene_voices_except(&|_| false)
    }

    /// Like [`Audio::stop_scene_voices`], but also keeps the voices for
    /// which `keep` returns `true` (e.g. those of entities that survive the
    /// scene change). Returns how many were stopped.
    pub fn stop_scene_voices_except(&mut self, keep: &dyn Fn(VoiceId) -> bool) -> usize {
        let doomed: Vec<VoiceId> = self
            .voices
            .iter()
            .filter(|(id, v)| !v.persistent && !keep(**id))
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

    /// Supplies the velocity of a spatial voice's emitter (from physics);
    /// `None` returns to estimating it from the voice's motion.
    pub fn set_voice_velocity(
        &mut self,
        voice: VoiceId,
        velocity: Option<Vec3>,
    ) -> Result<(), AudioError> {
        if let Some(v) = velocity
            && !v.is_finite()
        {
            return Err(AudioError::InvalidValue {
                what: "velocity".into(),
                value: format!("{v}"),
            });
        }
        if let Some(s) = self.spatial_mut(voice)? {
            s.velocity_override = velocity;
        }
        Ok(())
    }

    /// Velocity used for a spatial voice's doppler.
    pub fn voice_velocity(&self, voice: VoiceId) -> Option<Vec3> {
        self.voices.get(&voice)?.spatial.map(|s| s.velocity())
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

    /// Distance attenuation of a spatial voice.
    pub fn voice_attenuation(&self, voice: VoiceId) -> Option<Attenuation> {
        self.voices.get(&voice)?.spatial.map(|s| s.attenuation)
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
        // The record of its start names the owner too (tagged right after the start).
        if let Some(start) = self
            .started
            .iter_mut()
            .flatten()
            .rev()
            .find(|s| s.id == voice)
        {
            start.owner = owner;
        }
    }

    /// The owner tag of a voice (see [`Audio::set_voice_owner`]).
    pub fn voice_owner(&self, voice: VoiceId) -> Option<u64> {
        self.voices.get(&voice).and_then(|v| v.owner)
    }

    /// Playback position of a voice in seconds into the clip.
    pub fn voice_playback_position(&self, voice: VoiceId) -> Option<f64> {
        self.voices.get(&voice).map(|v| v.position)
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

    /// `true` if the voice is tracked but silent (see the module docs).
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

    /// Starts (`true`) or stops recording the sounds [`Audio::play`] starts,
    /// so a tool can report every one, also those that finish before it
    /// looks (the editor's console logs each sound the game starts). Off by
    /// default: a game pays nothing for it. The record keeps the newest
    /// [`crate::MAX_RECORDED_STARTS`]; stopping forgets it.
    pub fn record_starts(&mut self, on: bool) {
        if on {
            self.started.get_or_insert_with(Default::default);
        } else {
            self.started = None;
        }
    }

    /// The recorded starts, oldest first (empty while not recording).
    pub fn started_voices(&self) -> impl Iterator<Item = &crate::StartedVoice> {
        self.started.iter().flatten()
    }

    /// Live voices in start order.
    pub fn voices(&self) -> Vec<VoiceId> {
        self.voices.keys().copied().collect()
    }

    /// Voices that currently produce sound (count against the limit).
    pub fn audible_voice_count(&self) -> usize {
        self.voices.values().filter(|v| v.sound.is_some()).count()
    }

    /// Real voices that stream (count against `max_streams`).
    pub fn streaming_voice_count(&self) -> usize {
        self.voices
            .values()
            .filter(|v| v.sound.is_some() && v.streamed)
            .count()
    }

    /// Sounds that started virtual because every slot was taken by more
    /// important sounds or the backend refused.
    pub fn dropped_voice_count(&self) -> u64 {
        self.dropped_voices
    }

    /// How many voices lost their slot to a more important sound.
    pub fn stolen_voice_count(&self) -> u64 {
        self.stolen_voices
    }

    /// How many real voices became virtual (stolen or inaudible).
    pub fn virtualized_voice_count(&self) -> u64 {
        self.virtualized_voices
    }

    /// How many virtual voices became real again.
    pub fn promoted_voice_count(&self) -> u64 {
        self.promoted_voices
    }

    /// How many voices were recycled by per-clip instance limits.
    pub fn recycled_voice_count(&self) -> u64 {
        self.recycled_voices
    }

    /// How many sounds were refused (instance limits with
    /// [`InstancePolicy::RefuseNew`], or the voice cap).
    pub fn refused_voice_count(&self) -> u64 {
        self.refused_voices
    }

    /// Plays a clip as music: looping, on the `music` bus, persistent across
    /// scene changes. A previous music voice fades out over `fade` seconds
    /// while the new one fades in (a crossfade; 0 switches immediately).
    /// Requesting the clip that is already the music keeps it playing.
    pub fn play_music(&mut self, path: &str, fade: f32) -> Result<VoiceId, AudioError> {
        let fade = check_seconds("crossfade time", fade)?;
        if !self.clips.contains_key(path) {
            return Err(AudioError::UnknownClip(path.to_string()));
        }
        if let Some(current) = self.music_voice()
            && self.voices.get(&current).is_some_and(|v| v.clip == path)
        {
            return Ok(current);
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
        if let Some(old) = self.music.take() {
            self.stop_with_fade(old, fade)?;
        }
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
        let listener_velocity = self.listener_velocity();
        let paused: Vec<bool> = (0..self.buses.len())
            .map(|i| self.bus_paused_at(i))
            .collect();
        let smoothing = tween(dt.clamp(0.0, 0.1));
        let mut finished = Vec::new();
        let mut failed = Vec::new();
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
                        s.velocity(),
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

            if let Some(e) = v.sound.as_mut().and_then(SoundHandle::pop_error) {
                failed.push((*id, e.0));
                continue;
            }

            if let Some(left) = &mut v.stopping {
                *left -= step;
                if *left <= 0.0 {
                    finished.push(*id);
                    continue;
                }
            }

            if device && let Some(sound) = &v.sound {
                // A device is the authority: the sound ends when kira says
                // so (loops too: a failed stream stops), and positions are
                // the real ones.
                if sound.state() == PlaybackState::Stopped {
                    finished.push(*id);
                    continue;
                }
                let real = sound.position();
                if advancing && v.stopping.is_none() && (real - v.position).abs() < 1.0e-9 {
                    v.stalled += dt;
                    if v.stalled > STALL_LIMIT {
                        failed.push((
                            *id,
                            format!("produced no audio for {STALL_LIMIT} s and was stopped"),
                        ));
                        continue;
                    }
                } else {
                    v.stalled = 0.0;
                }
                v.position = real;
                continue;
            }

            v.position += f64::from(step) * f64::from(v.rate);
            if v.looping {
                if v.duration > 0.0 {
                    v.position = v.position.rem_euclid(v.duration);
                }
            } else if v.position >= v.duration {
                finished.push(*id);
            }
        }
        for (id, message) in failed {
            let clip = self
                .voices
                .get(&id)
                .map(|v| v.clip.clone())
                .unwrap_or_default();
            self.push_error(format!("audio `{clip}` (voice {}): {message}", id.0));
            self.kill(id, 0.0);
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
        self.rebalance();
    }

    /// Virtualizes inaudible real voices and promotes the most important
    /// virtual voices into free (or less important) slots.
    fn rebalance(&mut self) {
        if self.driver.is_none() {
            return;
        }
        let culled: Vec<VoiceId> = self
            .voices
            .iter()
            .filter(|(_, v)| {
                v.sound.is_some() && v.stopping.is_none() && self.audibility(v) < AUDIBLE_FLOOR
            })
            .map(|(id, _)| *id)
            .collect();
        for id in culled {
            self.virtualize(id);
        }
        let mut candidates: Vec<Rank> = self
            .voices
            .iter()
            .filter(|(_, v)| {
                v.sound.is_none()
                    && v.stopping.is_none()
                    && !v.paused
                    && !self.bus_paused_at(v.bus)
                    && v.remaining() > MIN_PROMOTE_REMAINING
            })
            .map(|(id, v)| self.rank(*id, v))
            .filter(|r| r.audibility >= AUDIBLE_FLOOR * PROMOTE_HYSTERESIS)
            .collect();
        // Most important first: highest priority, most audible, newest.
        candidates.sort_by(|a, b| b.cmp_weakness(a));
        for c in candidates.into_iter().take(MAX_PROMOTIONS) {
            let streamed = self.voices.get(&c.id).is_some_and(|v| v.streamed);
            if !self.make_room(c.priority, c.audibility, streamed, Some(c.id), true) {
                continue;
            }
            let start = self.voices.get(&c.id).map_or(0.0, |v| v.position);
            match self.start_sound(c.id, start, PROMOTE_FADE) {
                Ok(()) => self.promoted_voices += 1,
                Err(e) => log::debug!("voice {} stays virtual: {e}", c.id.0),
            }
        }
    }
}
