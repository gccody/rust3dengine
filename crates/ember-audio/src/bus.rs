//! Mixer buses: a tree of kira tracks with volume, mute, pause and effects.
//!
//! Every voice plays on a bus. Buses form a tree rooted at `master`
//! (`master → music | sfx | voice | ui | project buses`), each bus a kira
//! sub-track of its parent, so a bus's volume, mute and effects apply to
//! everything routed through it and its children. Pausing works on the same
//! tree: pausing a bus track freezes every sound in it at its current
//! position, which is how game audio stops at time scale 0 while menu
//! sounds on the unpausable `ui` bus keep playing.
//!
//! Bus state is also tracked logically (current volume including fades,
//! paused flag), so a game without an audio device, and the `audio.state`
//! report, see exactly what a device would play.

use std::collections::BTreeMap;
use std::time::Duration;

use kira::track::TrackHandle;
use kira::{Decibels, Tween};

use crate::effects::{EffectChain, EffectKind};
use crate::{Audio, AudioError, MAX_BUSES, Ramp, db_to_linear, linear_to_db};

/// Name of the root bus every other bus feeds into.
pub const MASTER: &str = "master";
/// Built-in bus for music (default bus of `play_music`).
pub const MUSIC: &str = "music";
/// Built-in bus for sound effects (default bus for game sounds).
pub const SFX: &str = "sfx";
/// Built-in bus for dialogue.
pub const VOICE: &str = "voice";
/// Built-in bus for interface sounds; not paused with the game.
pub const UI: &str = "ui";

/// Built-in buses with their default pausability, in creation order.
pub const BUILTIN_BUSES: [(&str, bool); 5] = [
    (MASTER, false),
    (MUSIC, true),
    (SFX, true),
    (VOICE, true),
    (UI, false),
];

/// Largest linear bus or voice volume (+12 dB).
pub const MAX_GAIN: f32 = 4.0;
/// Lowest bus volume in decibels (silence).
pub const MIN_DB: f32 = -60.0;
/// Highest bus volume in decibels.
pub const MAX_DB: f32 = 12.0;
/// Longest accepted fade (seconds).
pub const MAX_FADE: f32 = 600.0;

/// Short tween that avoids clicks on immediate volume and pause changes.
pub(crate) const DECLICK: Duration = Duration::from_millis(10);

pub(crate) fn tween(seconds: f32) -> Tween {
    let secs = if seconds.is_finite() {
        f64::from(seconds.clamp(0.0, MAX_FADE))
    } else {
        0.0
    };
    Tween {
        duration: Duration::from_secs_f64(secs).max(DECLICK),
        ..Tween::default()
    }
}

/// Effect configuration for [`BusConfig`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectConfig {
    /// Effect name (`low_pass`, `high_pass`, `compressor`, `delay`, `reverb`).
    pub kind: String,
    /// Parameter overrides by name.
    pub params: BTreeMap<String, f32>,
}

/// Configuration of one bus (built-in override or project bus).
#[derive(Clone, Debug, PartialEq)]
pub struct BusConfig {
    /// Bus name (1–32 characters of `a-z`, `0-9`, `_`).
    pub name: String,
    /// Parent bus name (`master` when `None`; ignored for built-ins).
    pub parent: Option<String>,
    /// Linear volume.
    pub volume: f32,
    /// Start muted.
    pub muted: bool,
    /// Pause with the game; `None` keeps the default (built-ins: see
    /// [`BUILTIN_BUSES`]; project buses: `true`).
    pub pausable: Option<bool>,
    /// Delay effect echo time in seconds.
    pub delay_time: f32,
    /// Effects enabled at start.
    pub effects: Vec<EffectConfig>,
}

impl Default for BusConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            parent: None,
            volume: 1.0,
            muted: false,
            pausable: None,
            delay_time: 0.35,
            effects: Vec::new(),
        }
    }
}

/// Checks a bus name: 1–32 characters of `a-z`, `0-9` and `_`.
pub fn valid_bus_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// One mixer bus.
pub(crate) struct Bus {
    pub(crate) name: String,
    pub(crate) parent: Option<usize>,
    pub(crate) track: Option<TrackHandle>,
    pub(crate) volume: Ramp,
    pub(crate) muted: bool,
    pub(crate) pausable: bool,
    pub(crate) builtin: bool,
    pub(crate) effects: EffectChain,
    /// Whether the kira track is currently paused.
    pub(crate) track_paused: bool,
}

impl Bus {
    fn output(&self) -> f32 {
        if self.muted { 0.0 } else { self.volume.value() }
    }

    fn push_volume(&mut self, tween: Tween) {
        let target = if self.muted {
            0.0
        } else {
            self.volume.target()
        };
        if let Some(track) = &mut self.track {
            track.set_volume(Decibels(linear_to_db(target)), tween);
        }
    }
}

fn finite(what: &str, value: f32) -> Result<f32, AudioError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(AudioError::InvalidValue {
            what: what.to_string(),
            value: value.to_string(),
        })
    }
}

impl Audio {
    /// Index of a bus by name.
    pub(crate) fn bus_index(&self, name: &str) -> Result<usize, AudioError> {
        self.buses
            .iter()
            .position(|b| b.name == name)
            .ok_or_else(|| AudioError::UnknownBus {
                name: name.to_string(),
                known: self.bus_names().join(", "),
            })
    }

    /// Names of every bus, in creation order (parents before children).
    pub fn bus_names(&self) -> Vec<String> {
        self.buses.iter().map(|b| b.name.clone()).collect()
    }

    /// Returns `true` if a bus with this name exists.
    pub fn has_bus(&self, name: &str) -> bool {
        self.buses.iter().any(|b| b.name == name)
    }

    /// Creates a bus under `parent` and returns its index. The caller has
    /// validated the name and checked that it does not exist yet.
    pub(crate) fn create_bus(
        &mut self,
        name: &str,
        parent: Option<usize>,
        pausable: bool,
        delay_time: f32,
        builtin: bool,
    ) -> Result<usize, AudioError> {
        if self.buses.len() >= MAX_BUSES {
            return Err(AudioError::InvalidBus {
                name: name.to_string(),
                message: format!("at most {MAX_BUSES} buses are supported"),
            });
        }
        let mut effects = EffectChain::new(delay_time);
        let track = self.build_track(parent, &mut effects);
        self.buses.push(Bus {
            name: name.to_string(),
            parent,
            track,
            volume: Ramp::new(1.0),
            muted: false,
            pausable,
            builtin,
            effects,
            track_paused: false,
        });
        let index = self.buses.len() - 1;
        self.apply_pause_to(index);
        Ok(index)
    }

    fn build_track(
        &mut self,
        parent: Option<usize>,
        effects: &mut EffectChain,
    ) -> Option<TrackHandle> {
        let driver = self.driver.as_mut()?;
        let mut builder = crate::driver::bus_track_builder();
        effects.install(&mut builder);
        let result = match parent {
            Some(p) => match self.buses.get_mut(p).and_then(|b| b.track.as_mut()) {
                Some(track) => track.add_sub_track(builder).map_err(|e| e.to_string()),
                None => Err("parent bus has no track".to_string()),
            },
            None => driver.add_sub_track(builder),
        };
        match result {
            Ok(track) => Some(track),
            Err(e) => {
                log::error!("cannot create an audio bus track ({e}); the bus is silent");
                effects.detach();
                None
            }
        }
    }

    /// Drops every bus (and its kira track) and recreates the built-in ones.
    /// Only valid while no voice is playing.
    pub(crate) fn reset_buses(&mut self, delay_times: &BTreeMap<String, f32>) {
        self.buses.clear();
        for (name, pausable) in BUILTIN_BUSES {
            let parent = (name != MASTER).then_some(0);
            let delay = delay_times.get(name).copied().unwrap_or(0.35);
            if let Err(e) = self.create_bus(name, parent, pausable, delay, true) {
                log::error!("cannot create built-in bus `{name}`: {e}");
            }
        }
    }

    /// Is the bus (or one of its ancestors) paused because the game is?
    pub(crate) fn bus_paused_at(&self, index: usize) -> bool {
        if !self.game_paused {
            return false;
        }
        let mut cursor = Some(index);
        let mut depth = 0;
        while let Some(i) = cursor {
            let Some(bus) = self.buses.get(i) else { break };
            if bus.pausable && bus.parent.is_some() {
                return true;
            }
            cursor = bus.parent;
            depth += 1;
            if depth > MAX_BUSES {
                break;
            }
        }
        false
    }

    /// Product of the (mute-aware) volumes from the bus up to `master`.
    pub(crate) fn bus_chain_gain(&self, index: usize) -> f32 {
        let mut gain = 1.0;
        let mut cursor = Some(index);
        let mut depth = 0;
        while let Some(i) = cursor {
            let Some(bus) = self.buses.get(i) else { break };
            gain *= bus.output();
            cursor = bus.parent;
            depth += 1;
            if depth > MAX_BUSES {
                break;
            }
        }
        gain
    }

    /// Pauses or resumes one bus's kira track to match the game pause.
    pub(crate) fn apply_pause_to(&mut self, index: usize) {
        let paused = self.game_paused;
        let Some(bus) = self.buses.get_mut(index) else {
            return;
        };
        // `master` is never paused: it is the output of unpausable buses too.
        let want = paused && bus.pausable && bus.parent.is_some();
        if want == bus.track_paused {
            return;
        }
        bus.track_paused = want;
        if let Some(track) = &mut bus.track {
            if want {
                track.pause(tween(0.0));
            } else {
                track.resume(tween(0.0));
            }
        }
    }

    /// Pauses (or resumes) every pausable bus: called when the game's time
    /// scale reaches 0 or the editor pauses play mode. Voices on paused
    /// buses keep their playback position and continue from it.
    pub fn set_game_paused(&mut self, paused: bool) {
        if self.game_paused == paused {
            return;
        }
        self.game_paused = paused;
        for i in 0..self.buses.len() {
            self.apply_pause_to(i);
        }
        if paused {
            self.stop_fading_on_paused_buses();
        }
    }

    /// Is game audio paused?
    pub fn is_game_paused(&self) -> bool {
        self.game_paused
    }

    /// Sets a bus's linear volume immediately (1 = unchanged, 0 = silent,
    /// clamped to [`MAX_GAIN`]).
    pub fn set_bus_volume(&mut self, bus: &str, volume: f32) -> Result<(), AudioError> {
        self.fade_bus(bus, volume, 0.0)
    }

    /// Sets a bus's volume in decibels (clamped to [`MIN_DB`]..=[`MAX_DB`];
    /// `MIN_DB` is silence).
    pub fn set_bus_volume_db(&mut self, bus: &str, db: f32) -> Result<(), AudioError> {
        let db = finite("bus volume (dB)", db)?.clamp(MIN_DB, MAX_DB);
        self.fade_bus(bus, db_to_linear(db), 0.0)
    }

    /// Fades a bus's linear volume to `volume` over `seconds` (real time:
    /// fades continue while the game is paused).
    pub fn fade_bus(&mut self, bus: &str, volume: f32, seconds: f32) -> Result<(), AudioError> {
        let volume = finite("bus volume", volume)?.clamp(0.0, MAX_GAIN);
        let seconds = finite("fade time", seconds)?;
        if seconds < 0.0 {
            return Err(AudioError::InvalidValue {
                what: "fade time".into(),
                value: seconds.to_string(),
            });
        }
        let seconds = seconds.min(MAX_FADE);
        let i = self.bus_index(bus)?;
        let b = &mut self.buses[i];
        b.volume.start(volume, seconds);
        b.push_volume(tween(seconds));
        Ok(())
    }

    /// Current linear volume of a bus (follows fades, ignores mute).
    pub fn bus_volume(&self, bus: &str) -> Result<f32, AudioError> {
        Ok(self.buses[self.bus_index(bus)?].volume.value())
    }

    /// The linear volume a bus is fading to (its current volume when no
    /// fade runs). Settings menus store this rather than a value caught
    /// mid-fade.
    pub fn bus_target_volume(&self, bus: &str) -> Result<f32, AudioError> {
        Ok(self.buses[self.bus_index(bus)?].volume.target())
    }

    /// Current volume of a bus in decibels ([`MIN_DB`] when silent).
    pub fn bus_volume_db(&self, bus: &str) -> Result<f32, AudioError> {
        self.bus_volume(bus).map(linear_to_db)
    }

    /// Mutes or unmutes a bus (its volume setting is kept).
    pub fn set_bus_muted(&mut self, bus: &str, muted: bool) -> Result<(), AudioError> {
        let i = self.bus_index(bus)?;
        let b = &mut self.buses[i];
        if b.muted != muted {
            b.muted = muted;
            b.push_volume(tween(0.0));
        }
        Ok(())
    }

    /// Is the bus muted?
    pub fn bus_muted(&self, bus: &str) -> Result<bool, AudioError> {
        Ok(self.buses[self.bus_index(bus)?].muted)
    }

    /// Chooses whether a bus pauses with the game. `master` never pauses
    /// (it also carries the unpausable buses), so making it pausable is an
    /// error.
    pub fn set_bus_pausable(&mut self, bus: &str, pausable: bool) -> Result<(), AudioError> {
        let i = self.bus_index(bus)?;
        if pausable && self.buses[i].parent.is_none() {
            return Err(AudioError::InvalidBus {
                name: bus.to_string(),
                message: "the master bus cannot pause; make its child buses pausable".into(),
            });
        }
        self.buses[i].pausable = pausable;
        self.apply_pause_to(i);
        Ok(())
    }

    /// Does the bus pause with the game?
    pub fn bus_pausable(&self, bus: &str) -> Result<bool, AudioError> {
        Ok(self.buses[self.bus_index(bus)?].pausable)
    }

    /// Is the bus currently paused (by its own or an ancestor's pausability)?
    pub fn bus_paused(&self, bus: &str) -> Result<bool, AudioError> {
        Ok(self.bus_paused_at(self.bus_index(bus)?))
    }

    /// Effective linear gain through a bus and its ancestors (mute-aware).
    pub fn bus_output_gain(&self, bus: &str) -> Result<f32, AudioError> {
        Ok(self.bus_chain_gain(self.bus_index(bus)?))
    }

    fn effect_kind(name: &str) -> Result<EffectKind, AudioError> {
        EffectKind::from_name(name).ok_or_else(|| AudioError::UnknownEffect {
            name: name.to_string(),
            known: EffectKind::ALL.map(EffectKind::name).join(", "),
        })
    }

    /// Enables an effect on a bus.
    pub fn add_bus_effect(&mut self, bus: &str, effect: &str) -> Result<(), AudioError> {
        let kind = Self::effect_kind(effect)?;
        let i = self.bus_index(bus)?;
        self.buses[i].effects.set_enabled(kind, true);
        Ok(())
    }

    /// Disables an effect on a bus (its parameters are kept).
    pub fn remove_bus_effect(&mut self, bus: &str, effect: &str) -> Result<(), AudioError> {
        let kind = Self::effect_kind(effect)?;
        let i = self.bus_index(bus)?;
        self.buses[i].effects.set_enabled(kind, false);
        Ok(())
    }

    /// Is the effect enabled on the bus?
    pub fn has_bus_effect(&self, bus: &str, effect: &str) -> Result<bool, AudioError> {
        let kind = Self::effect_kind(effect)?;
        Ok(self.buses[self.bus_index(bus)?].effects.is_enabled(kind))
    }

    /// Sets an effect parameter (see [`EffectKind::params`]); the value is
    /// clamped to the parameter's range and the stored value returned.
    pub fn set_bus_effect_param(
        &mut self,
        bus: &str,
        effect: &str,
        param: &str,
        value: f32,
    ) -> Result<f32, AudioError> {
        let kind = Self::effect_kind(effect)?;
        let value = finite(&format!("{effect}.{param}"), value)?;
        let i = self.bus_index(bus)?;
        self.buses[i]
            .effects
            .set_param(kind, param, value)
            .ok_or_else(|| Self::unknown_param(kind, param))
    }

    /// Current value of an effect parameter.
    pub fn bus_effect_param(
        &self,
        bus: &str,
        effect: &str,
        param: &str,
    ) -> Result<f32, AudioError> {
        let kind = Self::effect_kind(effect)?;
        self.buses[self.bus_index(bus)?]
            .effects
            .param(kind, param)
            .ok_or_else(|| Self::unknown_param(kind, param))
    }

    fn unknown_param(kind: EffectKind, param: &str) -> AudioError {
        AudioError::UnknownParam {
            effect: kind.name().to_string(),
            param: param.to_string(),
            known: kind
                .params()
                .iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// Advances bus fades by `dt` seconds of real time.
    pub(crate) fn update_buses(&mut self, dt: f32) {
        for bus in &mut self.buses {
            bus.volume.advance(dt);
            bus.effects.update(dt);
        }
    }

    /// Effects currently running on a bus (enabled or fading out).
    pub fn bus_running_effects(&self, bus: &str) -> Result<usize, AudioError> {
        Ok(self.buses[self.bus_index(bus)?].effects.running())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_names_are_validated() {
        assert!(valid_bus_name("ambience_2"));
        assert!(!valid_bus_name(""));
        assert!(!valid_bus_name("Music"));
        assert!(!valid_bus_name("a-b"));
        assert!(!valid_bus_name(&"x".repeat(33)));
    }

    #[test]
    fn builtin_buses_exist_with_default_pausability() {
        let a = Audio::silent();
        assert_eq!(a.bus_names(), vec!["master", "music", "sfx", "voice", "ui"]);
        assert!(!a.bus_pausable("master").unwrap());
        assert!(a.bus_pausable("music").unwrap());
        assert!(a.bus_pausable("sfx").unwrap());
        assert!(!a.bus_pausable("ui").unwrap());
    }

    #[test]
    fn volumes_db_mute_and_fades() {
        let mut a = Audio::silent();
        a.set_bus_volume("sfx", 0.5).unwrap();
        assert_eq!(a.bus_volume("sfx").unwrap(), 0.5);
        a.set_bus_volume_db("music", -6.0).unwrap();
        assert!((a.bus_volume("music").unwrap() - 0.501).abs() < 1e-3);
        assert!((a.bus_volume_db("music").unwrap() + 6.0).abs() < 1e-3);
        a.set_bus_volume_db("music", -200.0).unwrap();
        assert_eq!(a.bus_volume("music").unwrap(), 0.0, "clamped to silence");
        a.set_bus_volume("voice", 100.0).unwrap();
        assert_eq!(a.bus_volume("voice").unwrap(), MAX_GAIN);

        a.set_bus_muted("sfx", true).unwrap();
        assert!(a.bus_muted("sfx").unwrap());
        assert_eq!(a.bus_volume("sfx").unwrap(), 0.5, "mute keeps the volume");
        assert_eq!(a.bus_output_gain("sfx").unwrap(), 0.0);
        a.set_bus_muted("sfx", false).unwrap();
        a.set_master_volume(0.5);
        assert!((a.bus_output_gain("sfx").unwrap() - 0.25).abs() < 1e-6);

        a.set_bus_volume("music", 1.0).unwrap();
        a.fade_bus("music", 0.0, 2.0).unwrap();
        a.update(1.0);
        let mid = a.bus_volume("music").unwrap();
        assert!(mid > 0.0 && mid < 1.0, "{mid}");
        a.update(1.5);
        assert_eq!(a.bus_volume("music").unwrap(), 0.0);
    }

    #[test]
    fn invalid_bus_input_is_an_error() {
        let mut a = Audio::silent();
        assert!(matches!(
            a.set_bus_volume("nope", 1.0),
            Err(AudioError::UnknownBus { .. })
        ));
        assert!(matches!(
            a.set_bus_volume("sfx", f32::NAN),
            Err(AudioError::InvalidValue { .. })
        ));
        assert!(a.set_bus_volume_db("sfx", f32::INFINITY).is_err());
        assert!(a.fade_bus("sfx", 1.0, -1.0).is_err());
        assert!(a.fade_bus("sfx", 1.0, f32::NAN).is_err());
        assert_eq!(a.bus_volume("sfx").unwrap(), 1.0, "unchanged after errors");
        assert!(matches!(
            a.add_bus_effect("sfx", "chorus"),
            Err(AudioError::UnknownEffect { .. })
        ));
        assert!(matches!(
            a.set_bus_effect_param("sfx", "reverb", "size", 1.0),
            Err(AudioError::UnknownParam { .. })
        ));
        assert!(
            a.set_bus_effect_param("sfx", "reverb", "mix", f32::NAN)
                .is_err()
        );
        assert!(a.bus_muted("missing").is_err());
    }

    #[test]
    fn effects_toggle_and_clamp() {
        let mut a = Audio::silent();
        assert!(!a.has_bus_effect("music", "low_pass").unwrap());
        a.add_bus_effect("music", "low_pass").unwrap();
        assert!(a.has_bus_effect("music", "low_pass").unwrap());
        assert_eq!(
            a.set_bus_effect_param("music", "low_pass", "cutoff", 5.0)
                .unwrap(),
            20.0
        );
        assert_eq!(
            a.bus_effect_param("music", "low_pass", "cutoff").unwrap(),
            20.0
        );
        a.remove_bus_effect("music", "low_pass").unwrap();
        assert!(!a.has_bus_effect("music", "low_pass").unwrap());
        assert_eq!(
            a.bus_effect_param("music", "low_pass", "cutoff").unwrap(),
            20.0,
            "parameters survive removal"
        );
    }

    #[test]
    fn game_pause_respects_pausability() {
        let mut a = Audio::silent();
        a.set_game_paused(true);
        assert!(a.is_game_paused());
        assert!(a.bus_paused("sfx").unwrap());
        assert!(!a.bus_paused("ui").unwrap());
        assert!(!a.bus_paused("master").unwrap());
        a.set_bus_pausable("sfx", false).unwrap();
        assert!(!a.bus_paused("sfx").unwrap());
        assert!(matches!(
            a.set_bus_pausable("master", true),
            Err(AudioError::InvalidBus { .. })
        ));
        a.set_bus_pausable("master", false).unwrap();
        a.set_game_paused(false);
        assert!(!a.bus_paused("music").unwrap());
    }
}
