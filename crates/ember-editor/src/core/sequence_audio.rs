//! Sequence sounds in the editor: the audio sections of the sequence on the timeline play
//! while it previews, so an animator times cuts and motion against the sound.
//!
//! **Playback** (the timeline's play button) plays the sections the playhead crosses, and on
//! the first frame of playback (or after a jump: a loop wrapping, a click on the ruler while
//! playing) starts every section already in progress part-way through, at the offset the
//! playhead is into it, as a game seeking its sequence would.
//!
//! **Scrubbing** (moving the playhead while stopped) plays short *grains*: [`GRAIN_SECONDS`]
//! of every section under the playhead, from the playhead, faded in and out so they do not
//! click, at most one burst every [`GRAIN_INTERVAL`] seconds, as video editors do. Dragging
//! across a line of dialogue sounds like a tape scrubbed under a head; holding still is
//! silent.
//!
//! The sounds play on an [`Audio`] system of their own, opened on first use, so they never
//! touch the game's mixer (play mode stops them) and cost nothing for users who never put
//! a sound on a timeline. With audio disabled (headless editor, tests) the silent backend
//! tracks the same voices. Sounds are not spatial in the editor: the sequence's camera is
//! not the listener while the viewport moves freely.
//!
//! Memory stays bounded: each clip file is capped at [`MAX_PREVIEW_BYTES`], at most
//! [`MAX_CLIPS`] clips are loaded (long ones streamed, see [`LoadMode::Auto`]) and every
//! clip is unloaded when the preview ends.

use std::collections::BTreeMap;

use ember_runtime::audio::{Audio, ClipSource, LoadMode, PlayParams, VoiceId};
use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::sequence::{Sequence, TrackKind};
use serde::Serialize;

use super::EditorCore;
use super::preview::MAX_PREVIEW_BYTES;

/// Length of a scrub grain (seconds).
pub const GRAIN_SECONDS: f64 = 0.085;
/// Least time between two scrub grains (seconds).
pub const GRAIN_INTERVAL: f64 = 0.04;
/// Fade-in of a grain (seconds): long enough not to click.
const GRAIN_FADE_IN: f32 = 0.005;
/// Fade-out of a grain and of sounds stopped with the playback (seconds).
const STOP_FADE: f32 = 0.03;
/// Most grains sounding at once (older ones are cut).
pub const MAX_GRAINS: usize = 16;
/// Most playback voices kept (a sequence firing more drops the oldest).
const MAX_VOICES: usize = 64;
/// Most clips loaded at once.
pub const MAX_CLIPS: usize = 32;
/// A playhead moving forward by more than this between two frames while playing jumped
/// (a click on the ruler): sounds in progress restart at the new offset.
const JUMP_SECONDS: f32 = 0.5;

/// A clip the editor tried to load: its length, or why it could not be loaded.
type Loaded = Result<f64, String>;

/// The timeline's sound player (see the module docs).
#[derive(Default)]
pub(crate) struct SequenceAudio {
    audio: Option<Audio>,
    /// The sequence, playhead and play state of the last update.
    last: Option<(String, f32, bool)>,
    /// Voices started by playback, oldest first.
    voices: Vec<VoiceId>,
    /// Scrub grains and the time each stops, oldest first.
    grains: Vec<(VoiceId, f64)>,
    /// Seconds since the player opened (advanced by [`EditorCore::tick`]).
    clock: f64,
    /// When the last grain started.
    last_grain: Option<f64>,
    /// Clips loaded (or refused) by path.
    clips: BTreeMap<String, Loaded>,
}

impl std::fmt::Debug for SequenceAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SequenceAudio")
            .field("open", &self.audio.is_some())
            .field("voices", &self.voices.len())
            .field("grains", &self.grains.len())
            .field("clips", &self.clips.len())
            .finish()
    }
}

/// A sequence sound playing in the editor.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SequenceSound {
    /// The clip.
    pub clip: String,
    /// Playback position in the clip (seconds).
    pub position: f64,
    /// A scrub grain (stops by itself after [`GRAIN_SECONDS`]) rather than playback.
    pub grain: bool,
}

/// One section to start: clip, offset into it, volume.
struct Start {
    clip: String,
    offset: f64,
    volume: f32,
}

impl SequenceAudio {
    /// Stops every sound and unloads every clip (keeping the device open).
    fn stop(&mut self) {
        self.last = None;
        if self.voices.is_empty() && self.grains.is_empty() && self.clips.is_empty() {
            return;
        }
        self.voices.clear();
        self.grains.clear();
        if let Some(audio) = &mut self.audio {
            audio.stop_all();
            for (path, loaded) in std::mem::take(&mut self.clips) {
                if loaded.is_ok() {
                    let _ = audio.unload_clip(&path);
                }
            }
        }
        self.clips.clear();
    }

    /// Fades out the playback voices (the grains end by themselves).
    fn stop_playback(&mut self) {
        if let Some(audio) = &mut self.audio {
            for v in self.voices.drain(..) {
                let _ = audio.stop_with_fade(v, STOP_FADE);
            }
        }
    }

    fn update(&mut self, dt: f64) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        if dt.is_finite() && dt > 0.0 {
            self.clock += dt;
        }
        audio.update(dt.max(0.0));
        let clock = self.clock;
        self.grains.retain(|&(v, until)| {
            if clock >= until {
                let _ = audio.stop_with_fade(v, STOP_FADE);
                false
            } else {
                audio.is_playing(v)
            }
        });
        self.voices.retain(|v| audio.is_playing(*v));
    }
}

/// The audio sections of `seq`'s unmuted tracks with a clip, as (start, clip, volume).
fn sections(seq: &Sequence) -> impl Iterator<Item = (f32, &str, f32)> {
    seq.tracks
        .iter()
        .filter(|t| !t.muted)
        .filter_map(|t| match &t.kind {
            TrackKind::Audio(a) => Some(a.sections.iter()),
            _ => None,
        })
        .flatten()
        .filter(|s| !s.clip.is_empty() && s.start.is_finite())
        .map(|s| (s.start, s.clip.as_str(), s.volume))
}

impl EditorCore {
    /// Plays the sounds of sequence `seq` (the file `path`) for a playhead at `time`: the
    /// timeline calls this every frame it previews, with `playing` while its play button
    /// runs (see [`super::sequence_audio`]'s module docs). Problems (a missing or
    /// undecodable clip) are logged once per clip and the section stays silent.
    pub fn sequence_audio(&mut self, path: &str, seq: &Sequence, time: f32, playing: bool) {
        if self.play.is_some() || !time.is_finite() {
            self.sequence_audio.stop();
            return;
        }
        let last = self
            .sequence_audio
            .last
            .take()
            .filter(|(p, _, _)| p == path);
        self.sequence_audio.last = Some((path.to_string(), time, playing));
        let starts: Vec<Start> = match (last, playing) {
            // Playing on: the sections the playhead crossed since the last frame.
            (Some((_, prev, true)), true) if time >= prev && time - prev <= JUMP_SECONDS => {
                self.in_progress(seq, time, Some(prev))
            }
            // Playback started or jumped: everything under the playhead, part-way through.
            (_, true) => {
                self.sequence_audio.stop_playback();
                self.in_progress(seq, time, None)
            }
            (last, false) => {
                if last.as_ref().is_some_and(|l| l.2) {
                    self.sequence_audio.stop_playback();
                }
                let moved = last.is_some_and(|(_, prev, _)| prev != time);
                let a = &self.sequence_audio;
                let due = a.last_grain.is_none_or(|at| a.clock - at >= GRAIN_INTERVAL);
                if moved && due {
                    self.in_progress(seq, time, None)
                } else {
                    Vec::new()
                }
            }
        };
        if starts.is_empty() {
            return;
        }
        let grain = !playing;
        if grain {
            self.sequence_audio.last_grain = Some(self.sequence_audio.clock);
        }
        let a = &mut self.sequence_audio;
        let Some(audio) = a.audio.as_mut() else {
            return;
        };
        for s in starts {
            let params = PlayParams {
                volume: s.volume,
                start: s.offset,
                fade_in: if grain { GRAIN_FADE_IN } else { 0.0 },
                max_instances: 0,
                ..PlayParams::default()
            };
            match audio.play(&s.clip, params) {
                Ok(v) if v != VoiceId::NONE => {
                    if grain {
                        a.grains.push((v, a.clock + GRAIN_SECONDS));
                        if a.grains.len() > MAX_GRAINS {
                            let (old, _) = a.grains.remove(0);
                            audio.stop(old);
                        }
                    } else {
                        a.voices.push(v);
                        if a.voices.len() > MAX_VOICES {
                            let old = a.voices.remove(0);
                            audio.stop(old);
                        }
                    }
                }
                Ok(_) => {}
                Err(e) => log::warn!("sequence sound `{}`: {e}", s.clip),
            }
        }
    }

    /// The sections of `seq` under the playhead at `time` (started, not yet over), with
    /// the offset into each; only those starting after `after` when it is set (the ones the
    /// playhead crossed). Loads their clips.
    fn in_progress(&mut self, seq: &Sequence, time: f32, after: Option<f32>) -> Vec<Start> {
        let mut out = Vec::new();
        for (start, clip, volume) in sections(seq) {
            if start > time || after.is_some_and(|prev| start <= prev) {
                continue;
            }
            let offset = f64::from(time - start);
            match self.sequence_clip(clip) {
                Some(duration) if offset < duration => out.push(Start {
                    clip: clip.to_string(),
                    offset,
                    volume,
                }),
                _ => {}
            }
        }
        out
    }

    /// Loads the clip at `path` into the timeline's player (once) and returns its length,
    /// or `None` (logged once) when it cannot be played.
    fn sequence_clip(&mut self, path: &str) -> Option<f64> {
        if let Some(loaded) = self.sequence_audio.clips.get(path) {
            return loaded.as_ref().ok().copied();
        }
        let loaded = if self.sequence_audio.clips.len() >= MAX_CLIPS {
            Err(format!(
                "more than {MAX_CLIPS} different sounds under the playhead"
            ))
        } else {
            self.load_sequence_clip(path)
        };
        if let Err(e) = &loaded {
            log::warn!("sequence sound `{path}`: {e}");
        }
        let out = loaded.as_ref().ok().copied();
        self.sequence_audio.clips.insert(path.to_string(), loaded);
        out
    }

    fn load_sequence_clip(&mut self, path: &str) -> Loaded {
        let norm = normalize_path(path).map_err(|e| e.to_string())?;
        if self
            .assets
            .size(&norm)
            .is_some_and(|s| s > MAX_PREVIEW_BYTES as u64)
        {
            return Err(format!(
                "larger than the editor's {} MiB limit",
                MAX_PREVIEW_BYTES >> 20
            ));
        }
        let bytes = self.assets.read(&norm).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_PREVIEW_BYTES {
            return Err(format!(
                "larger than the editor's {} MiB limit",
                MAX_PREVIEW_BYTES >> 20
            ));
        }
        let enabled = self.audio_enabled;
        let audio = self.sequence_audio.audio.get_or_insert_with(|| {
            if enabled {
                Audio::new()
            } else {
                Audio::silent()
            }
        });
        audio
            .load_clip_from(path, ClipSource::Bytes(bytes), LoadMode::Auto)
            .map_err(|e| e.to_string())?;
        Ok(audio.clip_duration(path).map_or(0.0, |d| d.as_secs_f64()))
    }

    /// Stops the timeline's sounds and unloads their clips (the preview ended).
    pub fn stop_sequence_audio(&mut self) {
        self.sequence_audio.stop();
    }

    /// Advances the timeline's sounds by `dt` seconds ([`EditorCore::tick`] calls this):
    /// grains stop when their time is up.
    pub fn update_sequence_audio(&mut self, dt: f64) {
        self.sequence_audio.update(dt);
    }

    /// The sequence sounds playing in the editor (playback voices, then grains).
    #[must_use]
    pub fn sequence_sounds(&self) -> Vec<SequenceSound> {
        let a = &self.sequence_audio;
        let Some(audio) = &a.audio else {
            return Vec::new();
        };
        let sound = |v: VoiceId, grain: bool| {
            Some(SequenceSound {
                clip: audio.voice_clip(v)?.to_string(),
                position: audio.voice_playback_position(v)?,
                grain,
            })
        };
        a.voices
            .iter()
            .filter_map(|v| sound(*v, false))
            .chain(a.grains.iter().filter_map(|(v, _)| sound(*v, true)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::sequence::{AudioSection, AudioTrack, Track};

    /// A 16-bit mono WAV of `seconds` of silence at 8 kHz.
    fn wav(seconds: f32) -> Vec<u8> {
        let samples = (seconds * 8000.0) as u32;
        let data_len = samples * 2;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&8000u32.to_le_bytes());
        b.extend_from_slice(&16000u32.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        b.resize(b.len() + data_len as usize, 0);
        b
    }

    /// A project with a 2 s `audio/line.wav` and a 1 s `audio/hit.wav`, and a sequence
    /// that says the line at 1 s and hits at 2.5 s (plus a missing clip at 0.5 s).
    fn setup() -> (tempfile::TempDir, EditorCore, Sequence) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        std::fs::create_dir_all(dir.path().join("audio")).unwrap();
        std::fs::write(dir.path().join("audio/line.wav"), wav(2.0)).unwrap();
        std::fs::write(dir.path().join("audio/hit.wav"), wav(1.0)).unwrap();
        let section = |start: f32, clip: &str| AudioSection {
            start,
            clip: clip.into(),
            volume: 0.5,
        };
        let seq = Sequence {
            duration: 5.0,
            tracks: vec![Track {
                kind: TrackKind::Audio(AudioTrack {
                    sections: vec![
                        section(0.5, "audio/missing.wav"),
                        section(1.0, "audio/line.wav"),
                        section(2.5, "audio/hit.wav"),
                    ],
                }),
                ..Track::default()
            }],
            ..Sequence::default()
        };
        (dir, core, seq)
    }

    const PATH: &str = "assets/sequences/a.sequence";

    #[test]
    fn playback_plays_crossed_sections_and_joins_ones_in_progress() {
        let (_dir, mut core, seq) = setup();
        // Starting at 1.5 s joins the line half a second in.
        core.sequence_audio(PATH, &seq, 1.5, true);
        let s = core.sequence_sounds();
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s[0].clip, "audio/line.wav");
        assert!((s[0].position - 0.5).abs() < 1e-3, "{s:?}");
        assert!(!s[0].grain);
        // Playing on across 2.5 s starts the hit, 0.1 s in.
        let mut t = 1.5;
        for _ in 0..11 {
            t += 0.1;
            core.tick(0.1);
            core.sequence_audio(PATH, &seq, t, true);
        }
        let clips: Vec<String> = core.sequence_sounds().into_iter().map(|s| s.clip).collect();
        assert_eq!(clips, ["audio/line.wav", "audio/hit.wav"]);
        // Stopping fades them out; a jump back while playing restarts what is under the
        // playhead.
        core.sequence_audio(PATH, &seq, t, false);
        assert!(core.sequence_sounds().is_empty());
        core.sequence_audio(PATH, &seq, 1.2, true);
        core.sequence_audio(PATH, &seq, 2.2, true);
        let s = core.sequence_sounds();
        assert_eq!(s.len(), 1, "a 1 s step is a jump: {s:?}");
        assert!((s[0].position - 1.2).abs() < 1e-3, "{s:?}");
        // The preview ends: silence, clips unloaded.
        core.stop_sequence_audio();
        assert!(core.sequence_sounds().is_empty());
        assert_eq!(core.sequence_audio.clips.len(), 0);
    }

    #[test]
    fn scrubbing_plays_short_rate_limited_grains() {
        let (_dir, mut core, seq) = setup();
        // Opening the timeline at a time is not a scrub.
        core.sequence_audio(PATH, &seq, 1.25, false);
        assert!(core.sequence_sounds().is_empty());
        // Moving the playhead plays a grain from the playhead.
        core.sequence_audio(PATH, &seq, 1.3, false);
        let s = core.sequence_sounds();
        assert_eq!(s.len(), 1, "{s:?}");
        assert!(s[0].grain);
        assert!((s[0].position - 0.3).abs() < 1e-3, "{s:?}");
        // Another move within the interval waits; after it, a second grain.
        core.tick(0.01);
        core.sequence_audio(PATH, &seq, 1.35, false);
        assert_eq!(core.sequence_sounds().len(), 1);
        core.tick(GRAIN_INTERVAL);
        core.sequence_audio(PATH, &seq, 1.4, false);
        assert_eq!(core.sequence_sounds().len(), 2);
        // Holding still is silent: the grains run out.
        for _ in 0..4 {
            core.tick(0.05);
            core.sequence_audio(PATH, &seq, 1.4, false);
        }
        assert!(core.sequence_sounds().is_empty());
        // Over nothing (before the line, past the hit's end) nothing plays; a muted track
        // never does.
        core.tick(0.1);
        core.sequence_audio(PATH, &seq, 3.7, false);
        core.tick(0.1);
        core.sequence_audio(PATH, &seq, 0.8, false);
        assert!(core.sequence_sounds().is_empty());
        let mut muted = seq.clone();
        muted.tracks[0].muted = true;
        core.tick(0.1);
        core.sequence_audio(PATH, &muted, 1.5, false);
        assert!(core.sequence_sounds().is_empty());
        // The missing clip was tried once and is remembered as unplayable.
        assert!(core.sequence_audio.clips["audio/missing.wav"].is_err());
        // Play mode silences the timeline.
        core.tick(0.1);
        core.sequence_audio(PATH, &seq, 1.6, false);
        assert_eq!(core.sequence_sounds().len(), 1);
        core.start_play().unwrap();
        core.sequence_audio(PATH, &seq, 1.7, false);
        assert!(core.sequence_sounds().is_empty());
    }
}
