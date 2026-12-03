//! The "now playing" line of the inspector's Audio Source section in play mode.
//!
//! Testers could not tell a sound that never started from one they could not hear (a muted
//! desktop, volume 0, too far from the listener). While the game runs, the Audio Source
//! section says what the entity is playing, with the clip's progress; the console logs each
//! start (see `core::sound_log`).

use egui::{RichText, Ui};
use ember_runtime::core::EntityId;

use super::icons;
use super::theme::PALETTE;
use crate::core::{EditorCore, PlayingSound};

/// The status text for an entity's sounds (`None` outside play mode).
pub fn status(playing: bool, sounds: &[PlayingSound]) -> Option<String> {
    if !playing {
        return None;
    }
    if sounds.is_empty() {
        return Some("Not playing".to_string());
    }
    let parts: Vec<String> = sounds
        .iter()
        .map(|s| {
            let mut extra = Vec::new();
            if s.spatial {
                extra.push("3D");
            }
            if s.looping {
                extra.push("looping");
            }
            let at = format!("{:.1} s", s.position.max(0.0));
            if extra.is_empty() {
                format!("{} ({at})", s.clip)
            } else {
                format!("{} ({}, {at})", s.clip, extra.join(", "))
            }
        })
        .collect();
    Some(format!("Playing {}", parts.join(" · ")))
}

/// Draws the status line for `id` in play mode; nothing in edit mode.
pub fn show(u: &mut Ui, core: &EditorCore, id: EntityId) {
    let sounds = core.sounds_playing(id);
    let Some(text) = status(core.play.is_some(), &sounds) else {
        return;
    };
    let color = if sounds.is_empty() {
        PALETTE.text_faint
    } else {
        PALETTE.success
    };
    u.add(
        egui::Label::new(
            RichText::new(format!("{}  {text}", icons::SPEAKER_HIGH))
                .small()
                .color(color),
        )
        .wrap(),
    );
    if !sounds.is_empty() {
        // Keep the progress moving while the game runs.
        u.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_names_what_plays() {
        assert_eq!(status(false, &[]), None, "edit mode");
        assert_eq!(status(true, &[]).as_deref(), Some("Not playing"));
        let hum = PlayingSound {
            clip: "sounds/hum.wav".into(),
            bus: "sfx".into(),
            spatial: true,
            looping: true,
            position: 1.26,
        };
        let coin = PlayingSound {
            clip: "sounds/coin.wav".into(),
            spatial: false,
            looping: false,
            position: 0.0,
            ..hum.clone()
        };
        assert_eq!(
            status(true, &[hum, coin]).as_deref(),
            Some("Playing sounds/hum.wav (3D, looping, 1.3 s) · sounds/coin.wav (0.0 s)")
        );
    }
}
