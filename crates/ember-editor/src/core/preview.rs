//! Sound preview: playing an audio clip from the asset browser (or over
//! RPC) without entering play mode.
//!
//! The preview owns its own [`Audio`] system, opened on first use, so it
//! never touches the game's mixer state and costs nothing for users who
//! never preview a sound. Only one clip plays at a time; starting another
//! (or play mode) stops it. With audio disabled (headless editor, tests)
//! the silent backend still tracks the voice, so the behaviour is the same
//! everywhere, just inaudible.
//!
//! Memory stays bounded: the file is capped at [`MAX_PREVIEW_BYTES`] and
//! always *streamed* (decoded a little at a time while it plays), never
//! decoded whole — a long compressed clip can decode to gigabytes. The clip
//! is unloaded as soon as no voice uses it any more (after it finished,
//! was stopped, or its stop fade ended).

use ember_runtime::audio::{Audio, ClipSource, LoadMode, PlayParams, VoiceId};
use ember_runtime::core::assets::{AssetSource, normalize_path};
use serde::Serialize;

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Largest clip file accepted for preview.
pub const MAX_PREVIEW_BYTES: usize = 64 * 1024 * 1024;

/// File extensions the preview can decode.
pub const AUDIO_EXTENSIONS: &[&str] = &[".wav", ".ogg", ".mp3", ".flac"];

/// The preview player (see the module docs).
#[derive(Default)]
pub(crate) struct SoundPreview {
    audio: Option<Audio>,
    /// The clip playing and its voice.
    voice: Option<(String, VoiceId)>,
    /// The clip the preview loaded and has not unloaded yet (a stopped
    /// voice may still be fading out and hold it for a moment).
    loaded: Option<String>,
}

impl SoundPreview {
    /// Unloads the preview's clip once no voice plays it any more.
    fn release(&mut self) {
        if let Some(audio) = &mut self.audio {
            release_clip(audio, &mut self.loaded);
        }
    }
}

/// Unloads `loaded` from `audio` if no voice (not even one fading out)
/// plays it any more.
fn release_clip(audio: &mut Audio, loaded: &mut Option<String>) {
    if let Some(path) = loaded.as_deref()
        && audio.clip_voice_count(path) == 0
    {
        // Not loaded any more is fine too.
        let _ = audio.unload_clip(path);
        *loaded = None;
    }
}

impl std::fmt::Debug for SoundPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoundPreview")
            .field("open", &self.audio.is_some())
            .field("playing", &self.voice.as_ref().map(|(p, _)| p))
            .finish()
    }
}

/// What the preview is playing.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PreviewState {
    /// The clip.
    pub path: String,
    /// Playback position in seconds.
    pub position: f64,
    /// Clip length in seconds.
    pub duration: f64,
}

/// Is `path` a sound file the preview can play?
pub fn is_audio_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    AUDIO_EXTENSIONS.iter().any(|e| lower.ends_with(e))
}

impl EditorCore {
    /// Starts playing the clip at `path` (stopping any other preview).
    /// Returns the clip's length in seconds.
    pub fn preview_sound(&mut self, path: &str) -> EditorResult<f64> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if !is_audio_path(&path) {
            return Err(invalid(format!(
                "`{path}` is not a sound file ({})",
                AUDIO_EXTENSIONS.join(", ")
            )));
        }
        let too_large = |size: usize| {
            invalid(format!(
                "`{path}` is too large to preview ({} MiB; the limit is {} MiB)",
                size >> 20,
                MAX_PREVIEW_BYTES >> 20
            ))
        };
        // Refuse huge files before reading them into memory.
        if let Some(size) = self.assets.size(&path)
            && size > MAX_PREVIEW_BYTES as u64
        {
            return Err(too_large(usize::try_from(size).unwrap_or(usize::MAX)));
        }
        let bytes = self
            .assets
            .read(&path)
            .map_err(|e| EditorError::Io(format!("{path}: {e}")))?;
        if bytes.len() > MAX_PREVIEW_BYTES {
            return Err(too_large(bytes.len()));
        }
        self.preview_sound_bytes(&path, bytes)
    }

    /// Plays `bytes` (a sound file's contents, at most the preview limit) as the clip
    /// called `path` (stopping any other preview): the asset browser's files and the
    /// Starter Content library's. Returns the clip's length in seconds.
    pub(crate) fn preview_sound_bytes(&mut self, path: &str, bytes: Vec<u8>) -> EditorResult<f64> {
        let path = path.to_string();
        let enabled = self.audio_enabled;
        let preview = &mut self.sound_preview;
        let audio = preview.audio.get_or_insert_with(|| {
            if enabled {
                Audio::new()
            } else {
                Audio::silent()
            }
        });
        // Stop and unload the previous clip: only one clip stays loaded,
        // and a file changed on disk is loaded again.
        audio.stop_all();
        preview.voice = None;
        release_clip(audio, &mut preview.loaded);
        audio
            .load_clip_from(&path, ClipSource::Bytes(bytes), LoadMode::Stream)
            .map_err(|e| invalid(format!("cannot decode `{path}`: {e}")))?;
        preview.loaded = Some(path.clone());
        let duration = audio.clip_duration(&path).map_or(0.0, |d| d.as_secs_f64());
        let voice = audio
            .play(
                &path,
                PlayParams {
                    bus: "ui".into(),
                    ..PlayParams::default()
                },
            )
            .map_err(|e| invalid(format!("cannot play `{path}`: {e}")))?;
        preview.voice = Some((path, voice));
        Ok(duration)
    }

    /// Stops the sound preview. Returns `true` if something was playing.
    pub fn stop_sound_preview(&mut self) -> bool {
        let preview = &mut self.sound_preview;
        let was = preview.voice.take().is_some();
        if let Some(audio) = &mut preview.audio {
            audio.stop_all();
        }
        preview.release();
        was
    }

    /// Advances the preview by `dt` seconds ([`EditorCore::tick`] calls this
    /// every frame, in the GUI and headless); a clip that finished stops
    /// being reported as playing and is unloaded once no voice (not even a
    /// fading one) uses it.
    pub fn update_sound_preview(&mut self, dt: f64) {
        let preview = &mut self.sound_preview;
        let Some(audio) = &mut preview.audio else {
            return;
        };
        audio.update(dt);
        if let Some((_, voice)) = &preview.voice
            && !audio.is_playing(*voice)
        {
            preview.voice = None;
        }
        if preview.voice.is_none() {
            preview.release();
        }
    }

    /// The clip the preview is playing, if any.
    pub fn sound_preview_state(&self) -> Option<PreviewState> {
        let preview = &self.sound_preview;
        let (path, voice) = preview.voice.as_ref()?;
        let audio = preview.audio.as_ref()?;
        Some(PreviewState {
            path: path.clone(),
            position: audio.voice_playback_position(*voice).unwrap_or(0.0),
            duration: audio.clip_duration(path).map_or(0.0, |d| d.as_secs_f64()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A valid 16-bit mono WAV of `samples` silent samples at 8 kHz.
    pub(crate) fn wav(samples: u32) -> Vec<u8> {
        let data_len = samples * 2;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&8000u32.to_le_bytes());
        b.extend_from_slice(&16000u32.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        b.resize(b.len() + data_len as usize, 0);
        b
    }

    #[test]
    fn preview_plays_stops_and_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        std::fs::create_dir_all(dir.path().join("audio")).unwrap();
        std::fs::write(dir.path().join("audio/a.wav"), wav(8000)).unwrap();
        std::fs::write(dir.path().join("audio/b.wav"), wav(4000)).unwrap();
        std::fs::write(dir.path().join("audio/bad.wav"), b"not a wav").unwrap();

        assert!(core.sound_preview_state().is_none());
        let d = core.preview_sound("audio/a.wav").unwrap();
        assert!((d - 1.0).abs() < 0.01, "{d}");
        assert_eq!(core.sound_preview_state().unwrap().path, "audio/a.wav");
        // Another clip replaces the first.
        core.preview_sound("audio/b.wav").unwrap();
        assert_eq!(core.sound_preview_state().unwrap().path, "audio/b.wav");
        let loaded = |core: &EditorCore, p: &str| {
            core.sound_preview
                .audio
                .as_ref()
                .is_some_and(|a| a.has_clip(p))
        };
        assert!(
            !loaded(&core, "audio/a.wav"),
            "the replaced clip is unloaded"
        );
        // Streamed, never decoded whole.
        let audio = core.sound_preview.audio.as_ref().unwrap();
        assert_eq!(audio.is_clip_streamed("audio/b.wav"), Some(true));
        assert!(core.stop_sound_preview());
        assert!(core.sound_preview_state().is_none());
        assert!(!loaded(&core, "audio/b.wav"), "stopping unloads");
        assert!(!core.stop_sound_preview());

        // Playing to the end clears the state and unloads the clip.
        core.preview_sound("audio/b.wav").unwrap();
        for _ in 0..20 {
            core.update_sound_preview(0.1);
        }
        assert!(core.sound_preview_state().is_none());
        assert!(!loaded(&core, "audio/b.wav"), "a finished clip is unloaded");

        // A voice still fading out keeps the clip until the fade ends.
        core.preview_sound("audio/a.wav").unwrap();
        let (_, voice) = core.sound_preview.voice.clone().unwrap();
        let audio = core.sound_preview.audio.as_mut().unwrap();
        audio.stop_with_fade(voice, 0.5).unwrap();
        core.update_sound_preview(0.0);
        assert!(core.sound_preview_state().is_none());
        assert!(loaded(&core, "audio/a.wav"), "still fading out");
        for _ in 0..10 {
            core.update_sound_preview(0.1);
        }
        assert!(!loaded(&core, "audio/a.wav"), "unloaded after the fade");

        assert!(core.preview_sound("audio/bad.wav").is_err());
        assert!(core.preview_sound("audio/missing.wav").is_err());
        assert!(core.preview_sound("scripts/x.spk").is_err());
        assert!(core.preview_sound("../a.wav").is_err());
    }
}
