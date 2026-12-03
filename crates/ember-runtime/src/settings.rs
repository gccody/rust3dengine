//! The player's settings as one unit: display mode, frame caps, bus
//! volumes and input rebinding, stored in the preferences
//! (`prefs.save_settings()` / `prefs.apply_settings()` /
//! `prefs.forget_settings()` in scripts).
//!
//! Every game with an options menu needs the same plumbing: read each value
//! from the preferences at startup, validate it, apply it to the window,
//! the mixer and the action map, and write it all back when the player
//! confirms. Done by hand that is a dozen keys per game, and the easy
//! mistakes — forgetting the rebinding, trusting a hand-edited preference
//! file, saving a borderless window's monitor-sized resolution as the
//! windowed size — show up only on players' machines. This module does it
//! once.
//!
//! Values are stored under the [`PREFIX`] in the preferences document, so
//! they coexist with the game's own preferences. The preference file is
//! player-editable data: [`apply`] validates every value, skips (and
//! reports) the ones that do not fit, and applies the rest. Storing is
//! all-or-nothing: if one value cannot be stored (a rebinding document over
//! the preference size limit), none is, so the file never holds half of
//! one settings change.

use ember_core::save::{SaveError, SaveValue};

use crate::frame_pacing::validate_fps;
use crate::state::GameState;
use crate::window_settings::{FullscreenMode, validate_size};

/// Prefix of every settings key in the preferences.
pub const PREFIX: &str = "settings.";
const FULLSCREEN: &str = "settings.fullscreen";
const WIDTH: &str = "settings.width";
const HEIGHT: &str = "settings.height";
const VSYNC: &str = "settings.vsync";
const MAX_FPS: &str = "settings.max_fps";
const BACKGROUND_FPS: &str = "settings.background_fps";
const BINDINGS: &str = "settings.bindings";
const VOLUME: &str = "settings.volume.";
/// Highest bus volume accepted from the preferences (linear).
const MAX_VOLUME: f64 = 4.0;

/// Copies the current settings into the preferences (not yet written to
/// disk; see [`save`]). On error the preferences are unchanged.
pub fn store(state: &mut GameState) -> Result<(), SaveError> {
    let window = &state.window;
    let mut values = vec![
        (
            FULLSCREEN.to_string(),
            SaveValue::Str(window.fullscreen.name().to_string()),
        ),
        (VSYNC.to_string(), SaveValue::Bool(window.vsync)),
        (
            MAX_FPS.to_string(),
            SaveValue::Int(i64::from(window.pacing.max_fps)),
        ),
        (
            BACKGROUND_FPS.to_string(),
            SaveValue::Int(i64::from(window.pacing.background_fps)),
        ),
        (
            BINDINGS.to_string(),
            SaveValue::Str(state.actions.export_overrides()),
        ),
    ];
    // A borderless window is as large as its monitor; that is not a size
    // to restore in windowed mode.
    if window.fullscreen != FullscreenMode::Borderless {
        values.push((WIDTH.to_string(), SaveValue::Int(i64::from(window.size.0))));
        values.push((HEIGHT.to_string(), SaveValue::Int(i64::from(window.size.1))));
    }
    // Where a running fade ends, not a value caught mid-fade.
    for bus in state.audio.bus_names() {
        if let Ok(volume) = state.audio.bus_target_volume(&bus) {
            values.push((
                format!("{VOLUME}{bus}"),
                SaveValue::Float(f64::from(volume)),
            ));
        }
    }
    let mut prefs = state.saves.prefs.clone();
    for (key, value) in values {
        prefs.set(&key, value)?;
    }
    state.saves.prefs = prefs;
    state.saves.mark_prefs_dirty();
    Ok(())
}

/// Stores the current settings in the preferences and writes them.
pub fn save(state: &mut GameState) -> Result<(), SaveError> {
    store(state)?;
    state.saves.save_prefs()
}

/// What [`apply`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Number of settings applied.
    pub applied: usize,
    /// Stored values that were skipped, and why.
    pub warnings: Vec<String>,
}

fn pref<'a>(state: &'a GameState, key: &str) -> Option<&'a SaveValue> {
    state.saves.prefs.get(key)
}

fn wrong_type(key: &str, value: &SaveValue, expected: &str) -> String {
    format!("{key}: expected {expected}, found {}", value.type_name())
}

/// Applies the settings stored in the preferences (see the module docs).
/// Window changes take effect when the host applies them, at the end of
/// the frame.
pub fn apply(state: &mut GameState) -> Applied {
    let mut out = Applied::default();
    match pref(state, FULLSCREEN) {
        Some(SaveValue::Str(name)) => match FullscreenMode::from_name(name) {
            Ok(mode) => {
                state.window.request_fullscreen(mode);
                out.applied += 1;
            }
            Err(e) => out.warnings.push(format!("{FULLSCREEN}: {e}")),
        },
        Some(other) => out.warnings.push(wrong_type(FULLSCREEN, other, "str")),
        None => {}
    }
    match (pref(state, WIDTH), pref(state, HEIGHT)) {
        (Some(SaveValue::Int(w)), Some(SaveValue::Int(h))) => match validate_size(*w, *h) {
            Ok((w, h)) => {
                // Validated above, so this cannot fail.
                let _ = state.window.request_size(i64::from(w), i64::from(h));
                out.applied += 1;
            }
            Err(e) => out.warnings.push(format!("{WIDTH}/{HEIGHT}: {e}")),
        },
        (None, None) => {}
        _ => out
            .warnings
            .push(format!("{WIDTH}/{HEIGHT}: expected two ints")),
    }
    match pref(state, VSYNC) {
        Some(SaveValue::Bool(v)) => {
            let v = *v;
            state.window.request_vsync(v);
            out.applied += 1;
        }
        Some(other) => out.warnings.push(wrong_type(VSYNC, other, "bool")),
        None => {}
    }
    for key in [MAX_FPS, BACKGROUND_FPS] {
        match pref(state, key) {
            Some(SaveValue::Int(fps)) => match validate_fps(*fps) {
                Ok(fps) => {
                    if key == MAX_FPS {
                        state.window.pacing.max_fps = fps;
                    } else {
                        state.window.pacing.background_fps = fps;
                    }
                    out.applied += 1;
                }
                Err(e) => out.warnings.push(format!("{key}: {e}")),
            },
            Some(other) => out.warnings.push(wrong_type(key, other, "int")),
            None => {}
        }
    }
    let volumes: Vec<(String, SaveValue)> = state
        .saves
        .prefs
        .keys()
        .into_iter()
        .filter_map(|k| {
            let bus = k.strip_prefix(VOLUME)?.to_string();
            state.saves.prefs.get(&k).map(|v| (bus, v.clone()))
        })
        .collect();
    for (bus, value) in volumes {
        let key = format!("{VOLUME}{bus}");
        match value {
            SaveValue::Float(v) if v.is_finite() && (0.0..=MAX_VOLUME).contains(&v) => {
                let v = v as f32;
                match state.audio.bus_target_volume(&bus) {
                    // Already there (or fading there): leave it alone.
                    Ok(target) if (target - v).abs() < 1e-4 => out.applied += 1,
                    Ok(_) => match state.audio.set_bus_volume(&bus, v) {
                        Ok(()) => out.applied += 1,
                        Err(e) => out.warnings.push(format!("{key}: {e}")),
                    },
                    // A bus removed in a game update.
                    Err(e) => out.warnings.push(format!("{key}: {e}")),
                }
            }
            SaveValue::Float(v) => out
                .warnings
                .push(format!("{key}: volume must be 0-{MAX_VOLUME}, got {v}")),
            other => out.warnings.push(wrong_type(&key, &other, "float")),
        }
    }
    match pref(state, BINDINGS).cloned() {
        Some(SaveValue::Str(doc)) => match state.actions.import_overrides(&doc) {
            Ok(warnings) => {
                out.applied += 1;
                out.warnings
                    .extend(warnings.into_iter().map(|w| format!("{BINDINGS}: {w}")));
            }
            Err(e) => out.warnings.push(format!("{BINDINGS}: {e}")),
        },
        Some(other) => out.warnings.push(wrong_type(BINDINGS, &other, "str")),
        None => {}
    }
    out
}

/// Removes every stored setting from the preferences (the next [`apply`]
/// changes nothing); returns how many were removed.
pub fn forget(state: &mut GameState) -> usize {
    let keys: Vec<String> = state
        .saves
        .prefs
        .keys()
        .into_iter()
        .filter(|k| k.starts_with(PREFIX))
        .collect();
    keys.iter().filter(|k| state.saves.remove_pref(k)).count()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ember_core::actions::{ActionDef, ActionKind, ActionMap, ActionSet, Binding};
    use ember_core::input::Key;

    use super::*;

    fn state() -> GameState {
        let mut s = GameState::new(
            ember_core::World::new(),
            ember_core::scene::SceneSettings::default(),
            Arc::new(ember_core::assets::FsAssetSource::new(".")),
            ember_audio::Audio::silent(),
        );
        let mut map = ActionMap::new();
        map.insert(
            "jump",
            ActionDef {
                kind: ActionKind::Button,
                bindings: vec![Binding::Key(Key::Space)],
                ..ActionDef::default()
            },
        )
        .unwrap();
        s.actions = ActionSet::new(map);
        s
    }

    #[test]
    fn settings_round_trip_through_the_preferences() {
        let mut s = state();
        s.window.request_fullscreen(FullscreenMode::Windowed);
        s.window.request_size(1600, 900).unwrap();
        s.window.request_vsync(false);
        s.window.pacing.max_fps = 144;
        s.window.pacing.background_fps = 0;
        s.audio.set_bus_volume("music", 0.25).unwrap();
        s.actions.clear_bindings("jump").unwrap();
        s.actions.add_binding("jump", Binding::Key(Key::J)).unwrap();
        s.saves.set_pref("difficulty", SaveValue::Int(2)).unwrap();
        save(&mut s).unwrap();
        let prefs = s.saves.prefs.clone();

        // The next run starts from defaults and applies the stored values.
        let mut next = state();
        next.saves.prefs = prefs;
        let applied = apply(&mut next);
        assert!(applied.warnings.is_empty(), "{:?}", applied.warnings);
        assert_eq!(next.window.size, (1600, 900));
        assert!(!next.window.vsync);
        assert_eq!(next.window.pacing.max_fps, 144);
        assert_eq!(next.window.pacing.background_fps, 0);
        assert_eq!(next.audio.bus_volume("music").unwrap(), 0.25);
        assert_eq!(
            next.actions.bindings("jump").unwrap(),
            &[Binding::Key(Key::J)]
        );
        let changes = next.window.take_changes();
        assert_eq!(changes.fullscreen, Some(FullscreenMode::Windowed));
        assert_eq!(changes.size, Some((1600, 900)));
        // The game's own preferences are untouched; forgetting removes only
        // the settings.
        assert!(forget(&mut next) > 5);
        assert_eq!(next.saves.prefs.get("difficulty"), Some(&SaveValue::Int(2)));
        assert_eq!(apply(&mut next).applied, 0);
    }

    #[test]
    fn storing_is_all_or_nothing() {
        // A rebinding document over the preference value limit: nothing of
        // the settings change is stored.
        let mut defaults = ActionMap::new();
        for i in 0..ember_core::actions::MAX_ACTIONS {
            defaults
                .insert(
                    &format!("an_action_with_a_long_name_{i:03}"),
                    ActionDef::default(),
                )
                .unwrap();
        }
        let mut s = state();
        s.actions = ActionSet::new(defaults);
        let bindings: Vec<String> = ('A'..='Z')
            .map(|c| format!("\"key:{c}\""))
            .chain(
                [
                    "mouse:Left",
                    "mouse:Right",
                    "mouse:Middle",
                    "button:South",
                    "button:East",
                    "button:North",
                ]
                .iter()
                .map(|b| format!("\"{b}\"")),
            )
            .collect();
        let doc = format!(
            "{{{}}}",
            s.actions
                .map()
                .names()
                .iter()
                .map(|n| format!("\"{n}\":[{}]", bindings.join(",")))
                .collect::<Vec<_>>()
                .join(",")
        );
        let warnings = s.actions.import_overrides(&doc).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(s.actions.export_overrides().len() > ember_core::save::MAX_STRING_VALUE);
        s.window.request_vsync(false);
        assert!(store(&mut s).is_err());
        assert_eq!(s.saves.prefs.get(VSYNC), None, "no partial settings");
        assert_eq!(s.saves.prefs.get(FULLSCREEN), None);
        assert!(!s.saves.prefs_dirty());
    }

    #[test]
    fn hand_edited_values_are_skipped_with_warnings() {
        let mut s = state();
        let bad = [
            (FULLSCREEN, SaveValue::Str("sideways".into())),
            (WIDTH, SaveValue::Int(-5)),
            (HEIGHT, SaveValue::Int(100_000)),
            (VSYNC, SaveValue::Int(1)),
            (MAX_FPS, SaveValue::Int(3)),
            (BACKGROUND_FPS, SaveValue::Int(30)),
            ("settings.volume.music", SaveValue::Float(1e9)),
            ("settings.volume.gone", SaveValue::Float(0.5)),
            (BINDINGS, SaveValue::Str("not ron [".into())),
        ];
        for (k, v) in bad {
            s.saves.set_pref(k, v).unwrap();
        }
        let before = (s.window.size, s.window.vsync, s.window.pacing.max_fps);
        let applied = apply(&mut s);
        assert_eq!(applied.applied, 1, "only background_fps is valid");
        assert_eq!(applied.warnings.len(), 7, "{:?}", applied.warnings);
        assert_eq!(
            (s.window.size, s.window.vsync, s.window.pacing.max_fps),
            before
        );
        assert_eq!(s.audio.bus_volume("music").unwrap(), 1.0);
        assert_eq!(
            s.actions.bindings("jump").unwrap(),
            &[Binding::Key(Key::Space)]
        );
    }

    #[test]
    fn borderless_does_not_store_the_monitor_size() {
        let mut s = state();
        s.window
            .set_actual(FullscreenMode::Borderless, (3840, 2160), true);
        store(&mut s).unwrap();
        assert!(s.saves.prefs.get(WIDTH).is_none());
        assert_eq!(
            s.saves.prefs.get(FULLSCREEN),
            Some(&SaveValue::Str("borderless".into()))
        );
    }
}
