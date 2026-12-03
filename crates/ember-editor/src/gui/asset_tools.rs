//! Asset browser tools that need more than the file list: "find usages",
//! the delete confirmation that lists what still references an asset, and
//! the play/stop sound preview.
//!
//! Deleting a file that scenes, prefabs or scripts still reference breaks
//! them silently (missing meshes, scripts that fail to load), so the delete
//! dialog computes the usages first and says so. The logic lives here, in
//! testable functions, rather than in the drawing code of
//! [`super::assets`].

use egui::{Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Ui};

use super::icons;
use super::state::{Dialog, UiState};
use super::theme::PALETTE;
use crate::core::{AssetUsage, EditorCore, is_audio_path};

/// Usages listed in the delete dialog before "and N more".
pub const DIALOG_USAGES: usize = 8;

/// The limit of "find usages", stated in the delete dialog: only paths
/// written out literally are found.
pub const RUNTIME_PATHS_NOTE: &str =
    "Paths that scripts build at run time (e.g. \"audio/\" + name) cannot be detected.";

/// Asks to delete `path`: computes where it is used and opens the
/// confirmation dialog (which warns when the list is not empty).
pub fn request_delete(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    match core.asset_usages(path) {
        Ok(usages) => {
            ui.dialog = Some(Dialog::DeleteAsset {
                path: path.to_string(),
                usages,
            })
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// Starts the preview of `path`, or stops it when it is the clip playing.
pub fn toggle_preview(core: &mut EditorCore, ui: &mut UiState, path: &str) {
    if is_previewing(core, path) {
        core.stop_sound_preview();
        return;
    }
    let r = core.preview_sound(path);
    ui.report(r, |d| format!("Playing {path} ({d:.1} s)"));
}

/// Is `path` the clip the preview is playing?
pub fn is_previewing(core: &EditorCore, path: &str) -> bool {
    core.sound_preview_state().is_some_and(|s| s.path == path)
}

/// Context-menu entries for a file or folder: find usages, and play/stop
/// for sounds.
pub fn context_items(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState, path: &str) {
    if is_audio_path(path) {
        let label = if is_previewing(core, path) {
            format!("{}  Stop preview", icons::STOP_CIRCLE)
        } else {
            format!("{}  Play preview", icons::PLAY_CIRCLE)
        };
        if m.button(label).clicked() {
            toggle_preview(core, ui, path);
            m.close();
        }
    }
    if m.button(format!("{}  Find usages", icons::LINK)).clicked() {
        super::search_panel::show_usages(core, ui, path);
        m.close();
    }
}

/// The play/stop button drawn over an audio tile or row at `rect`. Returns
/// `true` when it consumed a click.
pub fn preview_button(
    u: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    rect: Rect,
    path: &str,
) -> bool {
    let playing = is_previewing(core, path);
    let resp = u
        .interact(
            rect,
            egui::Id::unique(("asset_preview", path)),
            Sense::click(),
        )
        .on_hover_text(if playing { "Stop" } else { "Play" });
    let bg = if resp.hovered() {
        PALETTE.accent
    } else {
        Color32::from_black_alpha(150)
    };
    let p = u.painter();
    p.rect_filled(rect, CornerRadius::same((rect.height() / 2.0) as u8), bg);
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        if playing { icons::STOP } else { icons::PLAY },
        FontId::proportional(rect.height() * 0.55),
        Color32::WHITE,
    );
    if playing && let Some(s) = core.sound_preview_state() {
        // Progress ring segment along the bottom edge.
        if s.duration > 0.0 {
            let t = (s.position / s.duration).clamp(0.0, 1.0) as f32;
            let bar = Rect::from_min_size(
                rect.left_bottom() - egui::vec2(0.0, 2.0),
                egui::vec2(rect.width() * t, 2.0),
            );
            p.rect_filled(bar, CornerRadius::ZERO, PALETTE.accent);
        }
    }
    if resp.clicked() {
        toggle_preview(core, ui, path);
        return true;
    }
    false
}

/// Draws the body of the delete dialog: the question and, when the asset
/// is in use, the warning with the first usages. Returns `true` when "Show
/// usages" was clicked.
pub fn delete_dialog_body(u: &mut Ui, path: &str, usages: &[AssetUsage]) -> bool {
    u.label(format!("Delete {path}?"));
    let mut show = false;
    if !usages.is_empty() {
        u.add_space(4.0);
        u.label(
            RichText::new(format!(
                "{}  It is still used in {} place{}:",
                icons::WARNING,
                usages.len(),
                if usages.len() == 1 { "" } else { "s" }
            ))
            .color(PALETTE.warning),
        );
        egui::Frame::new()
            .fill(PALETTE.bg_deep)
            .corner_radius(4)
            .inner_margin(6)
            .show(u, |u| {
                for x in usages.iter().take(DIALOG_USAGES) {
                    u.label(
                        RichText::new(format!(
                            "{}:{}  · {}{}",
                            x.file,
                            x.line,
                            x.kind.label(),
                            if x.unsaved { " (unsaved)" } else { "" }
                        ))
                        .monospace()
                        .size(11.5)
                        .color(PALETTE.text),
                    );
                }
                if usages.len() > DIALOG_USAGES {
                    u.label(
                        RichText::new(format!("… and {} more", usages.len() - DIALOG_USAGES))
                            .color(PALETTE.text_faint),
                    );
                }
            });
        u.label(RichText::new("Those references will be broken.").color(PALETTE.text_dim));
        if u.link(format!("{}  Show usages", icons::LINK)).clicked() {
            show = true;
        }
    }
    u.label(RichText::new(RUNTIME_PATHS_NOTE).color(PALETTE.text_faint));
    u.label(
        RichText::new(format!(
            "{}  Undo (Edit \u{2192} Undo) brings it back.",
            icons::ARROW_U_UP_LEFT
        ))
        .color(PALETTE.text_dim),
    );
    show
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_a_used_asset_lists_its_usages() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/a.spk",
            "fn on_start() {\n    print(\"textures/brick.png\")\n}\n",
            false,
        )
        .unwrap();
        let mut ui = UiState::default();
        request_delete(&mut core, &mut ui, "textures/brick.png");
        match &ui.dialog {
            Some(Dialog::DeleteAsset { path, usages }) => {
                assert_eq!(path, "textures/brick.png");
                assert_eq!(usages.len(), 1);
                assert_eq!(usages[0].file, "scripts/a.spk");
            }
            other => panic!("{other:?}"),
        }
        // An unused asset: plain confirmation.
        request_delete(&mut core, &mut ui, "textures/unused.png");
        assert!(matches!(
            &ui.dialog,
            Some(Dialog::DeleteAsset { usages, .. }) if usages.is_empty()
        ));
        // Invalid paths are reported, not opened.
        ui.dialog = None;
        request_delete(&mut core, &mut ui, "../outside.png");
        assert!(ui.dialog.is_none());
        assert!(ui.status.as_ref().is_some_and(|s| s.1));
    }

    #[test]
    fn preview_toggles_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut ui = UiState::default();
        // Missing file: an error, nothing playing.
        toggle_preview(&mut core, &mut ui, "audio/missing.wav");
        assert!(ui.status.as_ref().is_some_and(|s| s.1));
        assert!(!is_previewing(&core, "audio/missing.wav"));
        // A real clip plays, and toggling again stops it.
        // 0.5 s of 16-bit mono silence at 8 kHz.
        let samples: u32 = 4000;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + samples * 2).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 1 | (1 << 16), 8000, 16000, 2 | (16 << 16)] {
            wav.extend_from_slice(&v.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(samples * 2).to_le_bytes());
        wav.resize(wav.len() + samples as usize * 2, 0);
        std::fs::create_dir_all(dir.path().join("audio")).unwrap();
        std::fs::write(dir.path().join("audio/beep.wav"), wav).unwrap();
        toggle_preview(&mut core, &mut ui, "audio/beep.wav");
        assert!(is_previewing(&core, "audio/beep.wav"));
        toggle_preview(&mut core, &mut ui, "audio/beep.wav");
        assert!(!is_previewing(&core, "audio/beep.wav"));
    }
}
