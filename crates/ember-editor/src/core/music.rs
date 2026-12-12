//! Telling music from sound effects when a sound file is dropped into the scene.
//!
//! A beginner dragging the starter "Adventure Loop" into the level got a 3D sound
//! effect: heard only near where it landed, played once, on the effects bus. Music
//! should loop for the whole level, from the start, the same everywhere, on the music
//! bus (so an options menu's music slider works), and be streamed. Like Godot's import
//! hints and Unity's "load in background" defaults, the editor guesses from the file:
//! its folder or name (`music/`, `bgm`, `theme`, `loop`, `soundtrack`, `ambient`) or its
//! length (half a minute or more: no sound effect is that long).

use ember_runtime::core::AudioSource;
use ember_runtime::core::assets::AssetSource;

use super::EditorCore;

/// A clip at least this long (seconds) is music, whatever it is called.
pub const MUSIC_MIN_SECONDS: f64 = 30.0;

/// Words in a sound file's path that say it is music.
const MUSIC_WORDS: &[&str] = &[
    "music",
    "bgm",
    "soundtrack",
    "theme",
    "_loop",
    " loop",
    "-loop",
    "ambien",
    "song",
];

/// Is the sound at `path` music, from its path and (when known) its length in seconds?
#[must_use]
pub fn looks_like_music(path: &str, seconds: Option<f64>) -> bool {
    let lower = path.to_lowercase();
    MUSIC_WORDS.iter().any(|w| lower.contains(w))
        || seconds.is_some_and(|s| s.is_finite() && s >= MUSIC_MIN_SECONDS)
}

/// The Audio Source that plays `path` as the level's music: looping, not 3D, from the
/// start, streamed, on the `music` bus.
#[must_use]
pub fn music_source(path: String) -> AudioSource {
    AudioSource {
        path,
        looping: true,
        spatial: false,
        play_on_start: true,
        stream: true,
        bus: "music".into(),
        ..AudioSource::default()
    }
}

impl EditorCore {
    /// Is the project's sound file `path` music ([`looks_like_music`])? Reads the file's
    /// length when its name says nothing.
    pub fn sound_is_music(&self, path: &str) -> bool {
        if looks_like_music(path, None) {
            return true;
        }
        let Ok(bytes) = self.assets.read(path) else {
            return false;
        };
        // Streaming mode only probes the file, which is enough for its length.
        let seconds = ember_runtime::audio::decode_clip(path, bytes, 0.0)
            .ok()
            .map(|c| c.duration().as_secs_f64());
        looks_like_music(path, seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_is_told_by_name_or_length() {
        assert!(looks_like_music("assets/starter/music/calm_loop.wav", None));
        assert!(looks_like_music("audio/Level1_BGM.ogg", None));
        assert!(looks_like_music("audio/main theme.mp3", None));
        assert!(!looks_like_music("assets/starter/sounds/coin.wav", None));
        assert!(!looks_like_music("sfx/jump.wav", Some(0.4)));
        assert!(looks_like_music("sfx/track01.ogg", Some(95.0)));
        assert!(!looks_like_music("sfx/track01.ogg", Some(f64::NAN)));
        let m = music_source("a.ogg".into());
        assert!(m.looping && !m.spatial && m.play_on_start && m.stream);
        assert_eq!(m.bus, "music");
    }

    #[test]
    fn a_long_wav_is_music_whatever_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        // 31 s of 8 kHz mono 8-bit silence, and a 1 s one.
        for (name, seconds, music) in [("long.wav", 31u32, true), ("short.wav", 1, false)] {
            let n = 8000 * seconds;
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + n).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&8000u32.to_le_bytes());
            wav.extend_from_slice(&8000u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&8u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&n.to_le_bytes());
            wav.extend(std::iter::repeat_n(128u8, n as usize));
            std::fs::write(dir.path().join(name), wav).unwrap();
            assert_eq!(core.sound_is_music(name), music, "{name}");
        }
        assert!(!core.sound_is_music("missing.wav"));
    }
}
