//! The player's settings as one unit: display mode, monitor, render scale,
//! frame caps, bus volumes and input rebinding, stored in the preferences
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
//! all-or-nothing: if one value cannot be stored (the preferences are full),
//! none is, so the file never holds half of one settings change.
//!
//! A rebinding document longer than one preference string
//! ([`MAX_STRING_VALUE`]; hundreds of actions with many bindings each) is
//! split over several keys: `settings.bindings` holds the first part,
//! `settings.bindings.parts` the number of parts and `settings.bindings.1`,
//! `settings.bindings.2`, ... the rest. Short documents use the single key
//! as before, so preferences written by older engines still apply.

use ember_core::actions::MAX_ACTIONS_FILE;
use ember_core::save::{MAX_STRING_VALUE, SaveData, SaveError, SaveValue};

use crate::frame_pacing::validate_fps;
use crate::state::GameState;
use crate::window_settings::{FullscreenMode, find_monitor, validate_render_scale, validate_size};

/// Prefix of every settings key in the preferences.
pub const PREFIX: &str = "settings.";
const FULLSCREEN: &str = "settings.fullscreen";
const WIDTH: &str = "settings.width";
const HEIGHT: &str = "settings.height";
const VSYNC: &str = "settings.vsync";
const MAX_FPS: &str = "settings.max_fps";
const BACKGROUND_FPS: &str = "settings.background_fps";
const RENDER_SCALE: &str = "settings.render_scale";
/// The monitor's name (indices change when monitors are plugged in).
const MONITOR: &str = "settings.monitor";
const BINDINGS: &str = "settings.bindings";
/// Number of parts of a split rebinding document (absent when it is one).
const BINDINGS_PARTS: &str = "settings.bindings.parts";
/// Most parts a rebinding document is split into (its size is limited to
/// [`MAX_ACTIONS_FILE`]).
const MAX_BINDING_PARTS: usize = MAX_ACTIONS_FILE / MAX_STRING_VALUE + 1;

/// The key of part `i` (>= 1) of a split rebinding document.
fn binding_part_key(i: usize) -> String {
    format!("{BINDINGS}.{i}")
}

/// Splits `doc` into parts of at most [`MAX_STRING_VALUE`] bytes, at
/// character boundaries.
fn split_document(doc: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = doc;
    while rest.len() > MAX_STRING_VALUE {
        let mut cut = MAX_STRING_VALUE;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (head, tail) = rest.split_at(cut);
        parts.push(head);
        rest = tail;
    }
    parts.push(rest);
    parts
}

/// Removes the parts of a previously stored split rebinding document.
fn remove_binding_parts(prefs: &mut SaveData) {
    let stale: Vec<String> = prefs
        .keys()
        .into_iter()
        .filter(|k| k.strip_prefix(BINDINGS).is_some_and(|t| t.starts_with('.')))
        .collect();
    for k in stale {
        prefs.remove(&k);
    }
}

/// Reads the stored rebinding document, joining a split one; `None` if no
/// rebinding is stored.
fn stored_bindings(prefs: &SaveData) -> Option<Result<String, String>> {
    let first = match prefs.get(BINDINGS)? {
        SaveValue::Str(doc) => doc,
        other => return Some(Err(wrong_type(BINDINGS, other, "str"))),
    };
    let parts = match prefs.get(BINDINGS_PARTS) {
        None => return Some(Ok(first.clone())),
        Some(SaveValue::Int(n)) => *n,
        Some(other) => return Some(Err(wrong_type(BINDINGS_PARTS, other, "int"))),
    };
    let Some(parts) = usize::try_from(parts)
        .ok()
        .filter(|n| (2..=MAX_BINDING_PARTS).contains(n))
    else {
        return Some(Err(format!(
            "{BINDINGS_PARTS}: expected 2-{MAX_BINDING_PARTS}, found {parts}"
        )));
    };
    let mut doc = first.clone();
    for i in 1..parts {
        let key = binding_part_key(i);
        match prefs.get(&key) {
            Some(SaveValue::Str(part)) => doc.push_str(part),
            Some(other) => return Some(Err(wrong_type(&key, other, "str"))),
            None => return Some(Err(format!("{key}: missing part of the rebinding"))),
        }
    }
    Some(Ok(doc))
}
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
    ];
    values.push((
        RENDER_SCALE.to_string(),
        SaveValue::Float(f64::from(window.render_scale)),
    ));
    if let Some(m) = window.monitor.and_then(|i| window.monitors.get(i)) {
        values.push((MONITOR.to_string(), SaveValue::Str(m.name.clone())));
    }
    let bindings = state.actions.export_overrides();
    let parts = split_document(&bindings);
    if parts.len() > MAX_BINDING_PARTS {
        return Err(SaveError::InvalidValue {
            key: BINDINGS.to_string(),
            reason: format!("the rebinding document is larger than {MAX_ACTIONS_FILE} bytes"),
        });
    }
    values.push((BINDINGS.to_string(), SaveValue::Str(parts[0].to_string())));
    if parts.len() > 1 {
        values.push((
            BINDINGS_PARTS.to_string(),
            SaveValue::Int(i64::try_from(parts.len()).unwrap_or(i64::MAX)),
        ));
        for (i, part) in parts.iter().enumerate().skip(1) {
            values.push((binding_part_key(i), SaveValue::Str((*part).to_string())));
        }
    }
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
    remove_binding_parts(&mut prefs);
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
    // Before the size: a windowed size applies on the chosen monitor.
    match pref(state, MONITOR) {
        // No window host (headless, editor play mode): nothing to move.
        Some(SaveValue::Str(_)) if state.window.monitors.is_empty() => {}
        Some(SaveValue::Str(name)) => {
            match find_monitor(&state.window.monitors, name, None) {
                Some(i) if state.window.monitor == Some(i) => out.applied += 1,
                Some(i) => {
                    // An index from the list just searched, so in range.
                    let _ = state
                        .window
                        .request_monitor(i64::try_from(i).unwrap_or(i64::MAX));
                    out.applied += 1;
                }
                None => out
                    .warnings
                    .push(format!("{MONITOR}: monitor `{name}` is not connected")),
            }
        }
        Some(other) => out.warnings.push(wrong_type(MONITOR, other, "str")),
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
    match pref(state, RENDER_SCALE) {
        Some(SaveValue::Float(v)) => match validate_render_scale(*v) {
            Ok(scale) => {
                state.window.render_scale = scale;
                out.applied += 1;
            }
            Err(e) => out.warnings.push(format!("{RENDER_SCALE}: {e}")),
        },
        Some(other) => out.warnings.push(wrong_type(RENDER_SCALE, other, "float")),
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
    match stored_bindings(&state.saves.prefs) {
        Some(Ok(doc)) => match state.actions.import_overrides(&doc) {
            Ok(warnings) => {
                out.applied += 1;
                out.warnings
                    .extend(warnings.into_iter().map(|w| format!("{BINDINGS}: {w}")));
            }
            Err(e) => out.warnings.push(format!("{BINDINGS}: {e}")),
        },
        Some(Err(e)) => out.warnings.push(e),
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
    fn monitor_and_render_scale_round_trip() {
        use crate::window_settings::MonitorInfo;
        let monitors = vec![
            MonitorInfo {
                name: "DP-1".into(),
                size: (2560, 1440),
                position: (0, 0),
            },
            MonitorInfo {
                name: "HDMI-1".into(),
                size: (1920, 1080),
                position: (2560, 0),
            },
        ];
        let mut s = state();
        s.window.monitors = monitors.clone();
        s.window.monitor = Some(1);
        s.window.request_render_scale(0.75).unwrap();
        save(&mut s).unwrap();
        assert_eq!(
            s.saves.prefs.get(MONITOR),
            Some(&SaveValue::Str("HDMI-1".into())),
            "stored by name"
        );

        // Next run: the monitors were plugged in the other way round.
        let mut next = state();
        next.window.monitors = vec![monitors[1].clone(), monitors[0].clone()];
        next.window.monitor = Some(1);
        next.saves.prefs = s.saves.prefs.clone();
        let applied = apply(&mut next);
        assert!(applied.warnings.is_empty(), "{:?}", applied.warnings);
        assert_eq!(next.window.render_scale, 0.75);
        assert_eq!(next.window.take_changes().monitor, Some(0));

        // Unplugged: a warning, nothing moves.
        let mut gone = state();
        gone.window.monitors = vec![monitors[0].clone()];
        gone.window.monitor = Some(0);
        gone.saves.prefs = s.saves.prefs.clone();
        let applied = apply(&mut gone);
        assert!(
            applied
                .warnings
                .iter()
                .any(|w| w.contains("`HDMI-1` is not connected")),
            "{:?}",
            applied.warnings
        );
        assert_eq!(gone.window.take_changes().monitor, None);

        // Headless: no monitors, nothing to do and nothing to warn about.
        let mut headless = state();
        headless.saves.prefs = s.saves.prefs.clone();
        assert!(apply(&mut headless).warnings.is_empty());
        assert_eq!(headless.window.take_changes().monitor, None);
    }

    /// A set whose rebinding document is longer than one preference value.
    fn huge_rebinding() -> GameState {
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
        assert!(s.actions.export_overrides().len() > MAX_STRING_VALUE);
        s
    }

    #[test]
    fn a_large_rebinding_is_split_over_several_keys() {
        let mut s = huge_rebinding();
        save(&mut s).unwrap();
        let parts = match s.saves.prefs.get(BINDINGS_PARTS) {
            Some(SaveValue::Int(n)) => *n,
            other => panic!("{other:?}"),
        };
        assert!(parts >= 2, "{parts}");
        let mut next = huge_rebinding();
        next.actions.reset_bindings();
        next.saves.prefs = s.saves.prefs.clone();
        let applied = apply(&mut next);
        assert!(applied.warnings.is_empty(), "{:?}", applied.warnings);
        assert_eq!(next.actions.map(), s.actions.map());
        // A shorter rebinding later removes the extra parts.
        s.actions.reset_bindings();
        store(&mut s).unwrap();
        assert_eq!(s.saves.prefs.get(BINDINGS_PARTS), None);
        assert_eq!(s.saves.prefs.get(&binding_part_key(1)), None);
        assert_eq!(
            s.saves.prefs.get(BINDINGS),
            Some(&SaveValue::Str("{}".into()))
        );
        // A missing part is a warning and changes nothing.
        let mut big = huge_rebinding();
        store(&mut big).unwrap();
        let mut prefs = big.saves.prefs.clone();
        prefs.remove(&binding_part_key(1));
        let mut broken = huge_rebinding();
        broken.actions.reset_bindings();
        broken.saves.prefs = prefs;
        let applied = apply(&mut broken);
        assert!(
            applied.warnings.iter().any(|w| w.contains("missing part")),
            "{:?}",
            applied.warnings
        );
        assert!(broken.actions.export_overrides() == "{}");
    }

    #[test]
    fn split_documents_keep_characters_whole() {
        let doc = "é".repeat(MAX_STRING_VALUE);
        let parts = split_document(&doc);
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(|p| p.len() <= MAX_STRING_VALUE));
        assert_eq!(parts.concat(), doc);
        assert_eq!(split_document(""), vec![""]);
    }

    #[test]
    fn storing_is_all_or_nothing() {
        // Preferences that are full: nothing of the settings change is
        // stored.
        let mut s = state();
        for i in 0..ember_core::save::MAX_KEYS {
            s.saves
                .prefs
                .set(&format!("game.{i}"), SaveValue::Int(0))
                .unwrap();
        }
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
            (RENDER_SCALE, SaveValue::Float(9.0)),
            (MONITOR, SaveValue::Int(1)),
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
        assert_eq!(applied.warnings.len(), 9, "{:?}", applied.warnings);
        assert_eq!(s.window.render_scale, 1.0);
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
