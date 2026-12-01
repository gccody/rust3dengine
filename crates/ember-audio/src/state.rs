//! A serializable snapshot of the audio system.
//!
//! Tests, the editor's `audio.state` RPC method and future mixer UIs need to
//! see what is playing without an audio device. [`Audio::state`] collects
//! the logical model (the same values that drive kira) into plain data with
//! `serde` support.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::Audio;
use crate::linear_to_db;

/// Everything the audio system is doing right now.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AudioState {
    /// Sound is output to a real device.
    pub device: bool,
    /// Game audio is paused (time scale 0 or editor pause).
    pub game_paused: bool,
    /// Audible voice limit.
    pub max_voices: usize,
    /// Voices currently producing sound.
    pub audible_voices: usize,
    /// Current music voice.
    pub music: Option<u64>,
    /// Listener volume factor (`AudioListener.volume`).
    pub listener_volume: f32,
    /// Listener position.
    pub listener_position: [f32; 3],
    /// Listener velocity (doppler).
    pub listener_velocity: [f32; 3],
    /// Counters.
    pub stats: AudioStats,
    /// Buses in creation order (parents first).
    pub buses: Vec<BusInfo>,
    /// Live voices in start order.
    pub voices: Vec<VoiceInfo>,
    /// Loaded clips, sorted by path.
    pub clips: Vec<ClipInfo>,
}

/// Lifetime counters and memory.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AudioStats {
    /// Voices stolen past the voice limit.
    pub stolen: u64,
    /// Sounds started as silent virtual voices.
    pub dropped: u64,
    /// Voices recycled by per-clip instance limits.
    pub recycled: u64,
    /// Real voices that became virtual (stolen or inaudible).
    pub virtualized: u64,
    /// Virtual voices that became real again.
    pub promoted: u64,
    /// Sounds refused (instance limits, voice cap).
    pub refused: u64,
    /// Real voices streaming right now.
    pub streams: usize,
    /// Stream limit.
    pub max_streams: usize,
    /// Bytes held by the clip cache.
    pub clip_cache_bytes: usize,
    /// Clip cache plus stream decode buffers.
    pub resident_bytes: usize,
}

/// One bus.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BusInfo {
    /// Bus name.
    pub name: String,
    /// Parent bus (`None` for `master`).
    pub parent: Option<String>,
    /// Built-in bus?
    pub builtin: bool,
    /// Current linear volume (follows fades, ignores mute).
    pub volume: f32,
    /// Current volume in decibels.
    pub volume_db: f32,
    /// Muted?
    pub muted: bool,
    /// Pauses with the game?
    pub pausable: bool,
    /// Paused right now (itself or through an ancestor)?
    pub paused: bool,
    /// Linear gain through this bus and its ancestors (mute-aware).
    pub output_gain: f32,
    /// Echo time of the delay effect (seconds).
    pub delay_time: f32,
    /// Effects running on the audio thread (enabled, or fading out after
    /// being removed); disabled effects cost nothing.
    pub running_effects: usize,
    /// Enabled effects with their parameters.
    pub effects: BTreeMap<String, BTreeMap<String, f32>>,
}

/// One voice.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VoiceInfo {
    /// Voice id.
    pub id: u64,
    /// Clip path.
    pub clip: String,
    /// Bus name.
    pub bus: String,
    /// `playing`, `paused` (by the voice), `bus_paused` (with the game) or
    /// `stopping` (fading out after a stop).
    pub state: &'static str,
    /// Silent because the voice limit was reached.
    #[serde(rename = "virtual")]
    pub is_virtual: bool,
    /// Priority.
    pub priority: i32,
    /// Current linear volume (follows fades).
    pub volume: f32,
    /// Volume × spatial gain × bus chain × listener.
    pub output_gain: f32,
    /// Base playback rate.
    pub pitch: f32,
    /// Effective playback rate (pitch × doppler).
    pub rate: f32,
    /// Playback position in seconds.
    pub position: f64,
    /// Clip duration in seconds.
    pub duration: f64,
    /// Looping?
    pub looping: bool,
    /// Streamed from its source?
    pub streamed: bool,
    /// Survives scene changes?
    pub persistent: bool,
    /// Owner tag (entity id for entity sounds).
    pub owner: Option<u64>,
    /// World position of a spatial voice.
    pub world_position: Option<[f32; 3]>,
    /// Distance × cone gain of a spatial voice.
    pub spatial_gain: Option<f32>,
    /// Doppler pitch ratio of a spatial voice.
    pub doppler_ratio: Option<f32>,
    /// Distance attenuation of a spatial voice.
    pub attenuation: Option<crate::Attenuation>,
}

/// One cached clip.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ClipInfo {
    /// Asset path.
    pub path: String,
    /// Streamed (not decoded into memory)?
    pub streamed: bool,
    /// Duration in seconds.
    pub duration: f64,
    /// Bytes the cache entry holds.
    pub resident_bytes: usize,
    /// Voices playing it.
    pub voices: usize,
    /// Pinned across scene changes?
    pub keep_loaded: bool,
    /// Container format of a streamed clip.
    pub format: Option<crate::AudioFormat>,
}

impl Audio {
    /// A snapshot of buses, voices, clips and counters.
    pub fn state(&self) -> AudioState {
        let buses = self
            .buses
            .iter()
            .enumerate()
            .map(|(i, b)| BusInfo {
                name: b.name.clone(),
                parent: b
                    .parent
                    .and_then(|p| self.buses.get(p))
                    .map(|p| p.name.clone()),
                builtin: b.builtin,
                volume: b.volume.value(),
                volume_db: linear_to_db(b.volume.value()),
                muted: b.muted,
                pausable: b.pausable,
                paused: self.bus_paused_at(i),
                output_gain: self.bus_chain_gain(i),
                delay_time: b.effects.delay_time(),
                running_effects: b.effects.running(),
                effects: b
                    .effects
                    .enabled()
                    .map(|(kind, params)| {
                        (
                            kind.name().to_string(),
                            params
                                .into_iter()
                                .map(|(n, v)| (n.to_string(), v))
                                .collect(),
                        )
                    })
                    .collect(),
            })
            .collect();
        let voices = self
            .voices
            .iter()
            .map(|(id, v)| {
                let state = if v.stopping.is_some() {
                    "stopping"
                } else if v.paused {
                    "paused"
                } else if self.bus_paused_at(v.bus) {
                    "bus_paused"
                } else {
                    "playing"
                };
                VoiceInfo {
                    id: id.0,
                    clip: v.clip.clone(),
                    bus: self
                        .buses
                        .get(v.bus)
                        .map(|b| b.name.clone())
                        .unwrap_or_default(),
                    state,
                    is_virtual: v.sound.is_none(),
                    priority: v.priority,
                    volume: v.volume.value(),
                    output_gain: self.voice_output_gain(*id).unwrap_or(0.0),
                    pitch: v.pitch,
                    rate: v.rate,
                    position: self.voice_playback_position(*id).unwrap_or(0.0),
                    duration: v.duration,
                    looping: v.looping,
                    streamed: v.streamed,
                    persistent: v.persistent,
                    owner: v.owner,
                    world_position: v.spatial.map(|s| s.position.to_array()),
                    spatial_gain: v.spatial.map(|s| s.gain),
                    doppler_ratio: v.spatial.map(|s| s.doppler_ratio),
                    attenuation: v.spatial.map(|s| s.attenuation),
                }
            })
            .collect();
        let clips = self
            .clips
            .iter()
            .map(|(path, c)| ClipInfo {
                path: path.clone(),
                streamed: c.streamed(),
                duration: c.duration,
                resident_bytes: c.resident_bytes(),
                voices: self.clip_voice_count(path),
                keep_loaded: c.keep_loaded,
                format: c.stream_format(),
            })
            .collect();
        AudioState {
            device: self.has_device(),
            game_paused: self.game_paused,
            max_voices: self.max_voices,
            audible_voices: self.audible_voice_count(),
            music: self.music_voice().map(|v| v.0),
            listener_volume: self.listener_volume,
            listener_position: self.listener_position.to_array(),
            listener_velocity: self.listener_velocity().to_array(),
            stats: AudioStats {
                stolen: self.stolen_voices,
                dropped: self.dropped_voices,
                recycled: self.recycled_voices,
                virtualized: self.virtualized_voices,
                promoted: self.promoted_voices,
                refused: self.refused_voices,
                streams: self.streaming_voice_count(),
                max_streams: self.max_streams,
                clip_cache_bytes: self.clip_cache_bytes(),
                resident_bytes: self.resident_bytes(),
            },
            buses,
            voices,
            clips,
        }
    }

    /// The configured voice limit.
    pub fn max_voices(&self) -> usize {
        self.max_voices
    }
}
