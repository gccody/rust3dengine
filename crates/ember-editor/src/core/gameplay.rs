//! Editor support for gameplay services: where play mode keeps save games
//! and preferences, and simulated gamepads / typed text for automated
//! clients.
//!
//! Playing a game in the editor must never touch the save games of the
//! shipped build on the developer's machine, or a test run would overwrite
//! real progress (and real progress would leak into tests). Play mode
//! therefore uses an in-memory store by default, kept for the whole editor
//! session so "save, stop, play again, continue" works. Developers can opt
//! into a project-local store (`<project>/.ember/saves` and `.ember/prefs`,
//! persistent but
//! still separate) or the real per-user store.

use std::sync::Arc;

use ember_runtime::core::input::{GamepadAxis, GamepadButton};
use ember_runtime::core::save::{
    FsSaveBackend, MemorySaveBackend, PREFS_SLOT, SaveBackend, SaveData, SaveError, StoreKind,
};
use ember_runtime::core::userdata;

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Longest text accepted by [`EditorCore::type_text`]: what the game keeps
/// of one frame's typed text.
pub const MAX_TYPED_TEXT: usize = ember_runtime::core::input::MAX_TEXT_PER_FRAME;

/// Where play mode stores save games and preferences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaySaveMode {
    /// In memory for the editor session (the default).
    #[default]
    Memory,
    /// Files in `<project>/.ember/saves` (slots) and `.ember/prefs`.
    Project,
    /// The shipped game's real per-user data directory.
    User,
}

impl PlaySaveMode {
    /// Name used over RPC.
    pub fn name(self) -> &'static str {
        match self {
            PlaySaveMode::Memory => "memory",
            PlaySaveMode::Project => "project",
            PlaySaveMode::User => "user",
        }
    }

    /// Parses an RPC name.
    pub fn from_name(name: &str) -> Option<PlaySaveMode> {
        match name {
            "memory" => Some(PlaySaveMode::Memory),
            "project" => Some(PlaySaveMode::Project),
            "user" => Some(PlaySaveMode::User),
            _ => None,
        }
    }
}

/// Play-mode save storage state kept by [`EditorCore`].
#[derive(Debug, Default)]
pub struct PlaySaves {
    mode: PlaySaveMode,
    memory: MemorySaveBackend,
}

/// Moves saves written by older editors into the right folders: they
/// rooted the project store at `.ember/saves`, so slots landed in
/// `.ember/saves/saves/` and preferences in `.ember/saves/prefs/`. A file
/// already present at the new place is kept (and the old one left alone).
fn migrate_doubled_saves(root: &std::path::Path) {
    for store in ["saves", "prefs"] {
        let old = root.join("saves").join(store);
        let Ok(entries) = std::fs::read_dir(&old) else {
            continue;
        };
        let new = root.join(store);
        for e in entries.flatten() {
            let to = new.join(e.file_name());
            if !e.path().is_file() || to.exists() {
                continue;
            }
            let moved = std::fs::create_dir_all(&new).and_then(|()| std::fs::rename(e.path(), &to));
            if let Err(err) = moved {
                log::warn!(
                    "could not move {} to {}: {err}",
                    e.path().display(),
                    to.display()
                );
            }
        }
        // Only removed once empty.
        let _ = std::fs::remove_dir(&old);
    }
}

/// Invalid slot names are the caller's mistake; everything else is I/O.
fn save_error(e: SaveError) -> EditorError {
    match e {
        SaveError::InvalidSlot { .. } => invalid(e.to_string()),
        other => EditorError::Io(other.to_string()),
    }
}

impl EditorCore {
    /// Where play mode currently stores saves.
    pub fn play_save_mode(&self) -> PlaySaveMode {
        self.play_saves.mode
    }

    /// Chooses where play mode stores saves. A running game switches at
    /// once, keeping its current save document and preferences (see
    /// [`ember_runtime::Simulation::switch_save_backend`]); when the new
    /// store is not available (no per-user data folder) nothing changes.
    pub fn set_play_save_mode(&mut self, mode: PlaySaveMode) -> EditorResult<()> {
        let old = std::mem::replace(&mut self.play_saves.mode, mode);
        if old == mode || self.play.is_none() {
            return Ok(());
        }
        let backend = match self.play_save_backend() {
            Ok(b) => b,
            Err(e) => {
                self.play_saves.mode = old;
                return Err(e);
            }
        };
        if let Some(play) = &mut self.play {
            play.sim.switch_save_backend(backend);
        }
        Ok(())
    }

    /// Folder of the project's play-mode store ([`PlaySaveMode::Project`]):
    /// `.ember`, which holds its `saves/` and `prefs/` folders (the backend
    /// adds the store's folder, so `.ember/saves/slot1.sav`).
    fn project_saves_root(&self) -> std::path::PathBuf {
        let root = self.project_dir.join(".ember");
        migrate_doubled_saves(&root);
        root
    }

    /// The backend play mode uses (see [`PlaySaveMode`]).
    pub fn play_save_backend(&self) -> EditorResult<Arc<dyn SaveBackend>> {
        Ok(match self.play_saves.mode {
            PlaySaveMode::Memory => Arc::new(self.play_saves.memory.clone()),
            PlaySaveMode::Project => Arc::new(FsSaveBackend::new(self.project_saves_root())),
            PlaySaveMode::User => {
                let dir =
                    userdata::game_data_dir(&self.manifest.data_identity()).ok_or_else(|| {
                        EditorError::State("this platform has no per-user data directory".into())
                    })?;
                Arc::new(FsSaveBackend::new(userdata::saves_root(&dir)))
            }
        })
    }

    /// Slot names of a store.
    pub fn save_slots(&self, store: StoreKind) -> EditorResult<Vec<String>> {
        self.play_save_backend()?
            .list(store)
            .map_err(|e| EditorError::Io(e.to_string()))
    }

    /// Reads and decodes one slot (`None` if it does not exist).
    pub fn read_save(&self, store: StoreKind, slot: &str) -> EditorResult<Option<SaveData>> {
        Ok(self.read_save_sized(store, slot)?.map(|(data, _)| data))
    }

    /// Like [`EditorCore::read_save`], with the size of the slot's file in
    /// bytes (for the Saves panel).
    pub fn read_save_sized(
        &self,
        store: StoreKind,
        slot: &str,
    ) -> EditorResult<Option<(SaveData, usize)>> {
        let backend = self.play_save_backend()?;
        let bytes = backend.read(store, slot).map_err(save_error)?;
        bytes
            .map(|b| {
                SaveData::decode(&b)
                    .map(|d| (d, b.len()))
                    .map_err(|e| EditorError::Io(e.to_string()))
            })
            .transpose()
    }

    /// The running game's working document: the save game scripts edit with
    /// `save.*` (not yet committed to a slot) or its preferences (`prefs.*`).
    /// `None` when not playing.
    pub fn running_save(&self, store: StoreKind) -> Option<&SaveData> {
        self.play.as_ref().map(|p| match store {
            StoreKind::Saves => &p.sim.state.saves.data,
            StoreKind::Prefs => &p.sim.state.saves.prefs,
        })
    }

    /// Writes a decoded document to a slot of the play-mode store (seeding
    /// a save for a test, or editing the preferences). The prefs store has
    /// one slot, [`PREFS_SLOT`]. A running game sees a written slot on its
    /// next `save.load` (preferences on `prefs.reload` or the next play).
    pub fn write_save(
        &mut self,
        store: StoreKind,
        slot: &str,
        data: &SaveData,
    ) -> EditorResult<()> {
        if store == StoreKind::Prefs && !slot.eq_ignore_ascii_case(PREFS_SLOT) {
            return Err(invalid(format!(
                "the prefs store has one slot, `{PREFS_SLOT}`"
            )));
        }
        let bytes = data.encode().map_err(|e| invalid(e.to_string()))?;
        self.play_save_backend()?
            .write(store, slot, &bytes)
            .map_err(save_error)
    }

    /// Deletes one slot of the play-mode store; returns whether it existed.
    pub fn delete_save(&mut self, store: StoreKind, slot: &str) -> EditorResult<bool> {
        self.play_save_backend()?
            .delete(store, slot)
            .map_err(save_error)
    }

    /// Deletes every slot of the given stores; returns how many were
    /// deleted. A running game keeps its in-memory copies until it loads.
    pub fn clear_saves(&mut self, stores: &[StoreKind]) -> EditorResult<usize> {
        let backend = self.play_save_backend()?;
        let mut deleted = 0;
        for &store in stores {
            for slot in backend
                .list(store)
                .map_err(|e| EditorError::Io(e.to_string()))?
            {
                if backend
                    .delete(store, &slot)
                    .map_err(|e| EditorError::Io(e.to_string()))?
                {
                    deleted += 1;
                }
            }
        }
        Ok(deleted)
    }

    fn play_input(&mut self) -> EditorResult<&mut ember_runtime::core::input::InputState> {
        self.play
            .as_mut()
            .map(|p| &mut p.sim.state.input)
            .ok_or_else(|| EditorError::State("not in play mode".into()))
    }

    /// Plugs in a simulated gamepad; returns its pad id.
    pub fn connect_gamepad(&mut self, name: &str) -> EditorResult<u32> {
        self.play_input()?
            .connect_gamepad(name)
            .map_err(|e| invalid(e.to_string()))
    }

    /// Unplugs a gamepad (held buttons are released).
    pub fn disconnect_gamepad(&mut self, pad: u32) -> EditorResult<()> {
        self.play_input()?
            .disconnect_gamepad(pad)
            .map_err(|e| invalid(e.to_string()))
    }

    /// Presses or releases a gamepad button.
    pub fn gamepad_button(
        &mut self,
        pad: u32,
        button: GamepadButton,
        down: bool,
    ) -> EditorResult<()> {
        let input = self.play_input()?;
        if down {
            input.press_gamepad_button(pad, button)
        } else {
            input.release_gamepad_button(pad, button)
        }
        .map_err(|e| invalid(e.to_string()))
    }

    /// Sets a gamepad axis (clamped to the axis range).
    pub fn gamepad_axis(&mut self, pad: u32, axis: GamepadAxis, value: f32) -> EditorResult<()> {
        self.play_input()?
            .set_gamepad_axis(pad, axis, value)
            .map_err(|e| invalid(e.to_string()))
    }

    /// Types text into the running game (seen by `input.text()` next frame).
    /// Returns how many characters the game accepted: control characters
    /// are dropped, and text typed earlier in the same frame counts toward
    /// the frame's [`MAX_TYPED_TEXT`] bytes.
    pub fn type_text(&mut self, text: &str) -> EditorResult<usize> {
        if text.len() > MAX_TYPED_TEXT {
            return Err(invalid(format!(
                "text is limited to {MAX_TYPED_TEXT} bytes per frame"
            )));
        }
        let input = self.play_input()?;
        let before = input.text_stream().chars().count();
        input.push_text(text);
        Ok(input.text_stream().chars().count() - before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::save::SaveValue;

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        (dir, core)
    }

    #[test]
    fn play_saves_stay_in_memory_across_sessions() {
        let (dir, mut core) = project();
        assert_eq!(core.play_save_mode(), PlaySaveMode::Memory);
        core.start_play().unwrap();
        let play = core.play.as_mut().unwrap();
        play.sim
            .state
            .saves
            .data
            .set("coins", SaveValue::Int(5))
            .unwrap();
        play.sim.state.saves.commit("slot1").unwrap();
        core.stop_play();
        // Still there for the next play session, never on disk.
        assert_eq!(core.save_slots(StoreKind::Saves).unwrap(), vec!["slot1"]);
        core.start_play().unwrap();
        let play = core.play.as_mut().unwrap();
        assert!(play.sim.state.saves.load("slot1").unwrap());
        core.stop_play();
        let data = core.read_save(StoreKind::Saves, "slot1").unwrap().unwrap();
        assert_eq!(data.get("coins"), Some(&SaveValue::Int(5)));
        assert!(!dir.path().join(".ember/saves").exists());
        assert!(core.read_save(StoreKind::Saves, "../x").is_err());
        assert!(
            core.read_save(StoreKind::Saves, "missing")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            core.clear_saves(&[StoreKind::Saves, StoreKind::Prefs])
                .unwrap(),
            1
        );
        assert!(core.save_slots(StoreKind::Saves).unwrap().is_empty());
    }

    #[test]
    fn project_mode_persists_in_the_project() {
        let (dir, mut core) = project();
        core.set_play_save_mode(PlaySaveMode::Project).unwrap();
        core.start_play().unwrap();
        let play = core.play.as_mut().unwrap();
        play.sim
            .state
            .saves
            .set_pref("volume", SaveValue::Float(0.5))
            .unwrap();
        play.sim.state.saves.save_prefs().unwrap();
        core.stop_play();
        assert!(dir.path().join(".ember/prefs/prefs.sav").is_file());
        assert_eq!(core.save_slots(StoreKind::Prefs).unwrap(), vec!["prefs"]);
        // Slots are not nested in a second `saves` folder.
        core.start_play().unwrap();
        core.play
            .as_mut()
            .unwrap()
            .sim
            .state
            .saves
            .commit("slot1")
            .unwrap();
        core.stop_play();
        assert!(dir.path().join(".ember/saves/slot1.sav").is_file());
        assert!(!dir.path().join(".ember/saves/saves").exists());
        assert_eq!(PlaySaveMode::from_name("user"), Some(PlaySaveMode::User));
        assert_eq!(PlaySaveMode::from_name("disk"), None);
    }

    fn saves(core: &mut EditorCore) -> &mut ember_runtime::core::save::SaveSystem {
        &mut core.play.as_mut().unwrap().sim.state.saves
    }

    #[test]
    fn changing_the_store_mid_play_applies_to_the_running_game() {
        let (dir, mut core) = project();
        core.start_play().unwrap();
        saves(&mut core)
            .data
            .set("coins", SaveValue::Int(3))
            .unwrap();
        saves(&mut core).commit("memory_slot").unwrap();
        core.set_play_save_mode(PlaySaveMode::Project).unwrap();
        // The game kept its working save and now writes to the project.
        assert_eq!(saves(&mut core).data.get("coins"), Some(&SaveValue::Int(3)));
        saves(&mut core).commit("slot1").unwrap();
        assert!(dir.path().join(".ember/saves/slot1.sav").is_file());
        assert!(
            !saves(&mut core).exists("memory_slot").unwrap(),
            "slots come from the new store"
        );
        core.stop_play();
        // Back to memory: the session's memory slot is there again.
        core.set_play_save_mode(PlaySaveMode::Memory).unwrap();
        assert_eq!(
            core.save_slots(StoreKind::Saves).unwrap(),
            vec!["memory_slot"]
        );
    }

    #[test]
    fn saves_of_older_editors_move_out_of_the_doubled_folder() {
        let (dir, mut core) = project();
        let old = dir.path().join(".ember/saves/saves");
        std::fs::create_dir_all(&old).unwrap();
        let mut data = SaveData::new();
        data.set("coins", SaveValue::Int(9)).unwrap();
        std::fs::write(old.join("slot1.sav"), data.encode().unwrap()).unwrap();
        core.set_play_save_mode(PlaySaveMode::Project).unwrap();
        let read = core.read_save(StoreKind::Saves, "slot1").unwrap().unwrap();
        assert_eq!(read.get("coins"), Some(&SaveValue::Int(9)));
        assert!(dir.path().join(".ember/saves/slot1.sav").is_file());
        assert!(!old.exists(), "the emptied old folder is gone");
    }

    #[test]
    fn simulated_gamepads_and_text_need_play_mode() {
        let (_dir, mut core) = project();
        assert!(core.connect_gamepad("pad").is_err());
        assert!(core.type_text("x").is_err());
        core.start_play().unwrap();
        let pad = core.connect_gamepad("pad").unwrap();
        core.gamepad_button(pad, GamepadButton::South, true)
            .unwrap();
        core.gamepad_axis(pad, GamepadAxis::LeftX, 0.5).unwrap();
        assert!(
            core.gamepad_axis(pad, GamepadAxis::LeftX, f32::NAN)
                .is_err()
        );
        assert!(core.gamepad_button(7, GamepadButton::South, true).is_err());
        assert_eq!(
            core.type_text("hi\n").unwrap(),
            2,
            "control characters dropped"
        );
        assert!(core.type_text(&"x".repeat(MAX_TYPED_TEXT + 1)).is_err());
        // The frame's buffer is shared: what does not fit is reported.
        assert_eq!(
            core.type_text(&"x".repeat(MAX_TYPED_TEXT)).unwrap(),
            MAX_TYPED_TEXT - 2
        );
        assert_eq!(core.type_text("y").unwrap(), 0);
        let input = &core.play.as_ref().unwrap().sim.state.input;
        assert!(input.gamepad_button_down(pad, GamepadButton::South));
        assert!(input.text().starts_with("hix"));
        core.disconnect_gamepad(pad).unwrap();
        assert!(core.disconnect_gamepad(pad).is_err());
    }
}
