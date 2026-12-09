//! What the running game plays: a console line per sound it starts and, for the
//! inspector, the sounds an entity is playing right now.
//!
//! "Did my sound play?" had no answer in the editor. A muted desktop, a clip at volume 0,
//! a 3D sound too far from the listener or a script line that never ran all sounded the
//! same — silent — and testers could not tell which. The console now says
//! `Playing sfx/coin.wav (3D, from Coin)` the moment the game starts a sound, and the
//! Audio Source section shows what is playing, so a silent sound that *did* start points
//! at the volume or the speakers, and a missing line points at the script.
//!
//! A line says when the sound cannot be heard although it plays: without an audio
//! output device (the game falls back to silent output) or at a volume of zero, so
//! "Playing" never claims a sound reached the speakers when it could not have.
//!
//! The game's audio numbers its voices in start order, so remembering the newest id
//! reported is enough to find the new ones after each frame. The editor turns on the
//! audio's record of started sounds ([`Audio::record_starts`]) for play mode: a click
//! that starts and ends within one frame has no voice left when the frame is over, but
//! its start is on record and gets its line like any other.

use ember_runtime::audio::{Audio, StartedVoice};
use ember_runtime::core::{EntityId, World};

use super::EditorCore;

/// The console source of the lines (filterable in the console).
pub const SOUND_LOG_SOURCE: &str = "audio";

/// At most this many lines per frame: a script starting a sound every frame still shows
/// (the console's Collapse groups the identical lines) without burying everything else.
const MAX_LINES_PER_FRAME: usize = 8;

/// Which of the game's voices were already reported.
#[derive(Debug, Default)]
pub(crate) struct SoundWatch {
    /// The newest voice id reported (0: none yet).
    newest: u64,
}

impl SoundWatch {
    /// Forgets the reported voices (a new game's audio numbers its voices from the start).
    pub(crate) fn reset(&mut self) {
        self.newest = 0;
    }
}

/// A sound an entity is playing.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayingSound {
    /// The clip's project path.
    pub clip: String,
    /// The bus it plays on (`sfx`, `music`, …).
    pub bus: String,
    /// Positioned in the world (3D) rather than everywhere at once.
    pub spatial: bool,
    /// Loops until stopped.
    pub looping: bool,
    /// Seconds into the clip.
    pub position: f64,
}

/// The console line for a sound that just started (it may have finished already).
fn describe(audio: &Audio, world: &World, start: &StartedVoice) -> String {
    let mut details = Vec::new();
    if start.bus != "sfx" {
        details.push(format!("on {}", start.bus));
    }
    if start.spatial {
        details.push("3D".to_string());
    }
    if start.looping {
        details.push("looping".to_string());
    }
    if let Some(owner) = start.owner.map(EntityId)
        && world.contains(owner)
    {
        details.push(format!("from {}", world.name(owner)));
    }
    if let Some(why) = inaudible(audio, start) {
        details.push(format!("not heard: {why}"));
    }
    if details.is_empty() {
        format!("Playing {}", start.clip)
    } else {
        format!("Playing {} ({})", start.clip, details.join(", "))
    }
}

/// Why a started sound cannot be heard, if it cannot: no output device, or a volume of
/// zero somewhere between the sound and the speakers.
fn inaudible(audio: &Audio, start: &StartedVoice) -> Option<&'static str> {
    if !audio.has_device() {
        return Some("no audio output device");
    }
    if audio.output_volume() <= 0.0 {
        return Some("the master volume is 0");
    }
    if audio.bus_muted(&start.bus).unwrap_or(false)
        || audio.bus_volume(&start.bus).is_ok_and(|v| v <= 0.0)
    {
        return Some("its bus is muted");
    }
    if start.volume <= 0.0 {
        return Some("its volume is 0");
    }
    None
}

impl EditorCore {
    /// Logs the sounds the running game started since the last call (one line each, at
    /// most [`MAX_LINES_PER_FRAME`] per call, then a count).
    pub(crate) fn log_new_sounds(&mut self) {
        let Some(play) = &self.play else {
            return;
        };
        let audio = &play.sim.state.audio;
        let world = &play.sim.state.world;
        let seen = self.sound_watch.newest;
        let fresh: Vec<&StartedVoice> = audio.started_voices().filter(|s| s.id.0 > seen).collect();
        // Live voices tell the newest id even when the record is off or has dropped
        // starts (more than it keeps in one frame): those count as "more".
        let newest = fresh
            .iter()
            .map(|s| s.id.0)
            .chain(audio.voices().into_iter().map(|v| v.0))
            .max()
            .unwrap_or(0);
        if newest <= seen {
            return;
        }
        let started = (newest - seen) as usize;
        let mut lines: Vec<String> = fresh
            .iter()
            .take(MAX_LINES_PER_FRAME)
            .map(|s| describe(audio, world, s))
            .collect();
        let more = started.saturating_sub(lines.len());
        if more > 0 {
            lines.push(format!("…and {more} more sounds this frame"));
        }
        self.sound_watch.newest = newest;
        for line in lines {
            self.log.info(SOUND_LOG_SOURCE, line);
        }
    }

    /// The sounds entity `id` of the running game is playing now (its Audio Source and
    /// whatever its scripts started on it), in start order. Empty outside play mode.
    pub fn sounds_playing(&self, id: EntityId) -> Vec<PlayingSound> {
        let Some(play) = &self.play else {
            return Vec::new();
        };
        let audio = &play.sim.state.audio;
        audio
            .voices()
            .into_iter()
            .filter(|v| audio.voice_owner(*v) == Some(id.0) && audio.is_playing(*v))
            .map(|v| PlayingSound {
                clip: audio.voice_clip(v).unwrap_or_default().to_string(),
                bus: audio.voice_bus(v).unwrap_or_default().to_string(),
                spatial: audio.voice_position(v).is_some(),
                looping: audio.voice_looping(v) == Some(true),
                position: audio.voice_playback_position(v).unwrap_or(0.0),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{AudioSource, Transform};

    /// A 0.2 s mono WAV.
    fn wav() -> Vec<u8> {
        wav_of(0.2)
    }

    /// A mono WAV of `seconds`.
    fn wav_of(seconds: f32) -> Vec<u8> {
        let rate = 22_050u32;
        let samples: Vec<i16> = (0..(rate as f32 * seconds) as u32)
            .map(|i| ((i as f32 * 0.1).sin() * 8000.0) as i16)
            .collect();
        let mut out = Vec::new();
        let data_len = (samples.len() * 2) as u32;
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    fn sound_lines(core: &EditorCore) -> Vec<String> {
        core.log
            .entries()
            .filter(|e| e.source == SOUND_LOG_SOURCE)
            .map(|e| e.message.clone())
            .collect()
    }

    #[test]
    fn sounds_the_game_starts_are_logged_and_shown_on_their_entity() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        core.write_asset_bytes("sounds/hum.wav", &wav()).unwrap();
        core.write_asset_bytes("sounds/coin.wav", &wav()).unwrap();
        core.write_asset_bytes("sounds/tick.wav", &wav_of(0.005))
            .unwrap();
        core.write_script(
            "scripts/beep.spk",
            "fn on_update(dt: float) {\n    if input.key_pressed(\"B\") {\n        audio.play(\"sounds/coin.wav\")\n    }\n    if input.key_pressed(\"T\") {\n        audio.play(\"sounds/tick.wav\")\n    }\n}\n",
            true,
        )
        .unwrap();
        let speaker = core
            .edit("Speaker", |w, _| {
                let id = w.spawn_named("Speaker");
                w.insert(id, Transform::default()).unwrap();
                w.insert(
                    id,
                    AudioSource {
                        path: "sounds/hum.wav".into(),
                        looping: true,
                        spatial: true,
                        play_on_start: true,
                        ..AudioSource::default()
                    },
                )
                .unwrap();
                w.insert(id, ember_runtime::core::Script::new("scripts/beep.spk"))
                    .unwrap();
                Ok(id)
            })
            .unwrap();
        assert!(core.sounds_playing(speaker).is_empty(), "not playing yet");

        core.start_play().unwrap();
        core.step(2, 1.0 / 60.0).unwrap();
        assert_eq!(
            sound_lines(&core),
            vec!["Playing sounds/hum.wav (3D, looping, from Speaker, not heard: no audio output device)".to_string()]
        );
        let playing = core.sounds_playing(speaker);
        assert_eq!(playing.len(), 1);
        assert_eq!(playing[0].clip, "sounds/hum.wav");
        assert!(playing[0].spatial && playing[0].looping);

        // A script's one-shot: one more line, once.
        let input = &mut core.play.as_mut().unwrap().sim.state.input;
        input.press_key(ember_runtime::core::input::Key::B);
        core.step(1, 1.0 / 60.0).unwrap();
        core.play
            .as_mut()
            .unwrap()
            .sim
            .state
            .input
            .release_key(ember_runtime::core::input::Key::B);
        core.step(3, 1.0 / 60.0).unwrap();
        assert_eq!(
            sound_lines(&core),
            vec![
                "Playing sounds/hum.wav (3D, looping, from Speaker, not heard: no audio output device)".to_string(),
                "Playing sounds/coin.wav (not heard: no audio output device)".to_string(),
            ]
        );

        // A tick that starts and ends within one frame still gets its line.
        let input = &mut core.play.as_mut().unwrap().sim.state.input;
        input.press_key(ember_runtime::core::input::Key::T);
        core.step(1, 1.0 / 60.0).unwrap();
        let audio = &core.play.as_ref().unwrap().sim.state.audio;
        assert!(
            audio
                .voices()
                .iter()
                .all(|v| audio.voice_clip(*v) != Some("sounds/tick.wav")),
            "the tick is over"
        );
        assert_eq!(
            sound_lines(&core).last().map(String::as_str),
            Some("Playing sounds/tick.wav (not heard: no audio output device)")
        );
        core.play
            .as_mut()
            .unwrap()
            .sim
            .state
            .input
            .release_key(ember_runtime::core::input::Key::T);
        core.step(1, 1.0 / 60.0).unwrap();
        assert_eq!(sound_lines(&core).len(), 3);

        // A new game reports its sounds again; edit mode shows nothing.
        core.stop_play();
        assert!(core.sounds_playing(speaker).is_empty());
        core.start_play().unwrap();
        core.step(1, 1.0 / 60.0).unwrap();
        assert_eq!(sound_lines(&core).len(), 4);
    }

    #[test]
    fn a_line_says_when_a_playing_sound_cannot_be_heard() {
        use ember_runtime::audio::PlayParams;
        let world = World::new();
        let last = |audio: &Audio| audio.started_voices().last().unwrap().clone();
        let mut audio = Audio::simulated_device();
        audio.record_starts(true);
        audio.load_clip("a.wav", wav()).unwrap();
        audio.play("a.wav", PlayParams::default()).unwrap();
        let v = last(&audio);
        assert_eq!(describe(&audio, &world, &v), "Playing a.wav");
        audio.set_master_volume(0.0);
        assert_eq!(
            describe(&audio, &world, &v),
            "Playing a.wav (not heard: the master volume is 0)"
        );
        audio.set_master_volume(1.0);
        audio
            .play(
                "a.wav",
                PlayParams {
                    volume: 0.0,
                    ..PlayParams::default()
                },
            )
            .unwrap();
        assert_eq!(
            describe(&audio, &world, &last(&audio)),
            "Playing a.wav (not heard: its volume is 0)"
        );
        // A fade-in starts silent but is heard.
        audio
            .play(
                "a.wav",
                PlayParams {
                    fade_in: 1.0,
                    ..PlayParams::default()
                },
            )
            .unwrap();
        assert_eq!(describe(&audio, &world, &last(&audio)), "Playing a.wav");
        // No device: the game plays silently.
        let mut silent = Audio::silent();
        silent.record_starts(true);
        silent.load_clip("a.wav", wav()).unwrap();
        silent.play("a.wav", PlayParams::default()).unwrap();
        assert_eq!(
            describe(&silent, &world, &last(&silent)),
            "Playing a.wav (not heard: no audio output device)"
        );
    }
}
