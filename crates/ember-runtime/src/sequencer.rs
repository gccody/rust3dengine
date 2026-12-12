//! Plays sequences (`.sequence` cinematics) on the entities that carry a
//! [`SequencePlayer`].
//!
//! [`update`] runs once per frame after the animators posed their models and before
//! `on_late_update` (see `simulation/flow.rs`), so a sequence's animation sections override
//! what the animator played this frame, its transform and property keys override what
//! scripts wrote in `on_update`, and `on_late_update` still has the last word. Players are
//! visited in ascending entity order and every value comes from the pure sampling of
//! [`ember_core::sequence`], so a playback is reproducible: the same frames give the same
//! world on every run (movie mode relies on it).
//!
//! Camera cuts take over the view through one runtime-only entity, "Sequence Camera": while
//! a sequence with camera cuts plays, that camera is the only primary one (the scene's
//! cameras are demoted and get their `primary` flag back when the sequence ends) and it
//! follows the cut cameras, blending position, rotation and lens between them. Sequences
//! are cached per path and reloaded when the file changes (the editor's timeline edits show
//! in a running game).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::SystemTime;

use ember_audio::{LoadMode, PlayParams, VoiceId};
use ember_core::sequence::{
    SCENE_SETTINGS, Sequence, TrackKind, TrackValue, apply_property, apply_settings_property,
    apply_transform, blended_camera, parse_sequence, resolve_path,
};
use ember_core::world::Uid;
use ember_core::{Camera, EntityId, SequencePlayer};

use crate::bindings_audio::{EntitySound, ensure_clip_mode, play_from_entity};
use crate::state::GameState;

/// Name of the hook called on a player's entity when an event key passes.
pub const SEQUENCE_EVENT_HOOK: &str = "on_sequence_event";
/// Name of the hook called on a player's entity when its sequence ends (not when it loops
/// or is stopped).
pub const SEQUENCE_FINISHED_HOOK: &str = "on_sequence_finished";
/// Name of the runtime camera entity camera cuts look through.
pub const SEQUENCE_CAMERA: &str = "Sequence Camera";

/// The playback state of one player.
#[derive(Clone, Debug, Default)]
pub struct PlayerState {
    /// The sequence path it plays.
    pub path: String,
    /// Playhead (seconds).
    pub time: f32,
    /// Playing (else paused or stopped).
    pub playing: bool,
    /// The player has started once (`play_on_start` handled).
    started: bool,
    /// Values must be applied this frame even when paused (after a seek).
    dirty: bool,
    /// Holding the last frame's camera after the end.
    holding: bool,
    /// Playing from the very start: keys at 0 fire on the first frame.
    fresh: bool,
    /// Voices its audio tracks started (stopped with it).
    voices: Vec<VoiceId>,
}

/// One cached sequence.
#[derive(Debug)]
struct Cached {
    sequence: Arc<Sequence>,
    modified: Option<SystemTime>,
}

/// The sequencer's state in a running game.
#[derive(Debug, Default)]
pub struct Sequencer {
    /// Players by entity.
    pub players: BTreeMap<EntityId, PlayerState>,
    cache: BTreeMap<String, Cached>,
    /// The runtime camera entity, while camera cuts drive the view.
    camera: Option<EntityId>,
    /// Scene cameras demoted from primary while the sequence camera is active.
    demoted: BTreeSet<EntityId>,
    /// Problems already reported (once per play).
    warned: BTreeSet<String>,
}

/// What a frame of sequences asks the scripts to do.
#[derive(Debug, Default)]
pub(crate) struct SequenceCalls {
    /// `on_sequence_event(name)` calls: player entity and event name.
    pub(crate) events: Vec<(EntityId, String)>,
    /// `pub fn` calls of event keys: entity, slot serial, function, arguments.
    pub(crate) functions: Vec<crate::signals::SignalCall>,
    /// `on_sequence_finished(path)` calls.
    pub(crate) finished: Vec<(EntityId, String)>,
}

impl Sequencer {
    /// The sequence at `path`, read (or re-read when the file changed) through `assets`.
    fn load(
        &mut self,
        assets: &dyn ember_core::assets::AssetSource,
        path: &str,
    ) -> Result<Arc<Sequence>, String> {
        let modified = assets.modified(path);
        if let Some(c) = self.cache.get(path)
            && c.modified == modified
        {
            return Ok(Arc::clone(&c.sequence));
        }
        if assets
            .size(path)
            .is_some_and(|n| n > ember_core::sequence::MAX_SEQUENCE_BYTES as u64)
        {
            return Err(format!("{path}: the sequence file is too large"));
        }
        let text = assets
            .read_string(path)
            .map_err(|e| format!("{path}: {e}"))?;
        let sequence = Arc::new(parse_sequence(&text).map_err(|e| format!("{path}: {e}"))?);
        self.cache.insert(
            path.to_string(),
            Cached {
                sequence: Arc::clone(&sequence),
                modified,
            },
        );
        Ok(sequence)
    }

    /// Forgets every player, cached sequence and the camera (a scene switch rebuilds them).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

fn warn_once(state: &mut GameState, key: String, message: String) {
    if state.sequencer.warned.len() < 1024 && state.sequencer.warned.insert(key) {
        state.log.warn("sequencer", message);
    }
}

/// Starts (or resumes) `id`'s sequence; a finished one restarts from its start.
///
/// # Errors
/// When the entity has no Sequence Player.
pub fn play(state: &mut GameState, id: EntityId) -> Result<(), String> {
    let path = player_path(state, id)?;
    let p = state.sequencer.players.entry(id).or_default();
    p.started = true;
    if p.path != path {
        p.path = path;
        p.time = 0.0;
    }
    if !p.playing && p.holding {
        p.time = 0.0;
    }
    p.fresh = !p.playing && p.time == 0.0;
    p.holding = false;
    p.playing = true;
    p.dirty = true;
    Ok(())
}

/// Pauses `id`'s sequence where it is (values stay applied, the camera stays).
///
/// # Errors
/// When the entity has no Sequence Player.
pub fn pause(state: &mut GameState, id: EntityId) -> Result<(), String> {
    player_path(state, id)?;
    if let Some(p) = state.sequencer.players.get_mut(&id) {
        p.playing = false;
    }
    Ok(())
}

/// Stops `id`'s sequence: playback ends, its sounds stop, the view goes back to the scene's
/// camera and the next `play` starts from the beginning.
///
/// # Errors
/// When the entity has no Sequence Player.
pub fn stop(state: &mut GameState, id: EntityId) -> Result<(), String> {
    player_path(state, id)?;
    let p = state.sequencer.players.entry(id).or_default();
    p.started = true;
    p.playing = false;
    p.holding = false;
    p.time = 0.0;
    let voices = std::mem::take(&mut p.voices);
    for v in voices {
        state.audio.stop(v);
    }
    Ok(())
}

/// Moves `id`'s playhead to `time` (clamped to the sequence) and applies the values there
/// this frame; events between are not fired.
///
/// # Errors
/// When the entity has no Sequence Player, `time` is not finite or the sequence cannot be
/// read.
pub fn seek(state: &mut GameState, id: EntityId, time: f32) -> Result<(), String> {
    if !time.is_finite() {
        return Err(format!("time must be finite, got {time}"));
    }
    let path = player_path(state, id)?;
    let seq = state.sequencer.load(state.assets.as_ref(), &path)?;
    let p = state.sequencer.players.entry(id).or_default();
    p.started = true;
    p.path = path;
    p.time = time.clamp(0.0, seq.duration);
    p.dirty = true;
    p.holding = false;
    Ok(())
}

/// `(time, duration, playing)` of `id`'s player.
///
/// # Errors
/// When the entity has no Sequence Player or the sequence cannot be read.
pub fn status(state: &mut GameState, id: EntityId) -> Result<(f32, f32, bool), String> {
    let path = player_path(state, id)?;
    let seq = state.sequencer.load(state.assets.as_ref(), &path)?;
    let p = state.sequencer.players.get(&id);
    Ok((
        p.map_or(0.0, |p| p.time),
        seq.duration,
        p.is_some_and(|p| p.playing),
    ))
}

fn player_path(state: &GameState, id: EntityId) -> Result<String, String> {
    let player = state
        .world
        .get::<SequencePlayer>(id)
        .map(|p| p.sequence.clone())
        .ok_or_else(|| format!("entity {id} has no sequence_player"))?;
    if player.is_empty() {
        return Err(format!("entity {id}'s sequence_player has no sequence"));
    }
    ember_core::sequence::sequence_path(&player).map_err(|e| e.to_string())
}

/// Advances every playing sequence by `dt` and applies all sequences that play or were
/// sought. Returns the script calls the frame's events and endings ask for.
pub(crate) fn update(state: &mut GameState, dt: f64) -> SequenceCalls {
    let mut calls = SequenceCalls::default();
    let mut ids: Vec<EntityId> = state
        .world
        .ecs()
        .query::<(&Uid, &SequencePlayer)>()
        .iter()
        .map(|(u, _)| u.0)
        .collect();
    ids.sort_unstable();
    state
        .sequencer
        .players
        .retain(|id, _| ids.binary_search(id).is_ok());
    let mut camera_shot = None;
    for id in ids {
        if !state.world.is_active(id) {
            continue;
        }
        let Some(cfg) = state.world.get::<SequencePlayer>(id).map(|p| (*p).clone()) else {
            continue;
        };
        let path = match ember_core::sequence::sequence_path(&cfg.sequence) {
            Ok(p) => p,
            Err(e) => {
                if !cfg.sequence.is_empty() {
                    warn_once(state, format!("path:{id}"), format!("entity {id}: {e}"));
                }
                continue;
            }
        };
        let seq = match state.sequencer.load(state.assets.as_ref(), &path) {
            Ok(s) => s,
            Err(e) => {
                warn_once(state, format!("load:{path}"), e);
                continue;
            }
        };
        let p = state.sequencer.players.entry(id).or_default();
        if !p.started {
            p.started = true;
            p.path.clone_from(&path);
            p.time = 0.0;
            p.playing = cfg.play_on_start;
            p.dirty = cfg.play_on_start;
            p.fresh = cfg.play_on_start;
        }
        let Some(p) = state.sequencer.players.get_mut(&id) else {
            continue;
        };
        if p.path != path {
            p.path.clone_from(&path);
            p.time = 0.0;
        }
        let mut finished = false;
        if p.playing {
            // From the very start, keys at 0 fire too, and the first frame shows the
            // sequence at 0 (a movie's first image is its first frame, as in Unreal's
            // Movie Render Queue); time runs from the next frame on.
            let fresh = std::mem::take(&mut p.fresh);
            let prev = if fresh { -1.0e-6 } else { p.time };
            let speed = if cfg.speed.is_finite() {
                cfg.speed.clamp(0.0, 100.0)
            } else {
                1.0
            };
            let step = if fresh { 0.0 } else { (dt as f32) * speed };
            let mut now = p.time + step;
            let end = if cfg.looping {
                seq.loop_end_time()
            } else {
                seq.duration
            };
            if now >= end {
                if cfg.looping && end > seq.loop_start_time() {
                    let start = seq.loop_start_time();
                    let span = end - start;
                    fire(state, id, &seq, prev, end, &mut calls);
                    now = start + (now - end) % span;
                    fire(state, id, &seq, start - 1.0e-6, now, &mut calls);
                } else {
                    fire(state, id, &seq, prev, seq.duration, &mut calls);
                    now = seq.duration;
                    finished = true;
                }
            } else {
                fire(state, id, &seq, prev, now, &mut calls);
            }
            if let Some(p) = state.sequencer.players.get_mut(&id) {
                p.time = now;
                p.dirty = true;
                if finished {
                    p.playing = false;
                    p.holding = cfg.hold_last_frame;
                }
            }
        }
        let Some(p) = state.sequencer.players.get(&id).cloned() else {
            continue;
        };
        if p.dirty {
            apply(state, id, &seq, p.time);
            if let Some(p) = state.sequencer.players.get_mut(&id) {
                p.dirty = false;
            }
        }
        if finished {
            calls.finished.push((id, path.clone()));
        }
        if camera_shot.is_none() && (p.playing || p.holding || p.dirty) && seq.has_camera_cuts() {
            camera_shot = seq.camera_at(p.time).map(|s| (id, s));
        }
    }
    drive_camera(state, camera_shot);
    calls
}

/// Fires the events and sounds between `prev` and `now` of player `id`.
fn fire(
    state: &mut GameState,
    id: EntityId,
    seq: &Sequence,
    prev: f32,
    now: f32,
    calls: &mut SequenceCalls,
) {
    for (track, key) in seq.events_between(prev, now) {
        if !key.name.is_empty() {
            calls.events.push((id, key.name.clone()));
        }
        if key.function.is_empty() {
            continue;
        }
        let Some(target) = target_of(state, id, &seq.tracks[track].target) else {
            warn_once(
                state,
                format!("target:{}:{track}", seq.tracks[track].target),
                format!(
                    "sequence event `{}`: no entity at `{}`",
                    key.name, seq.tracks[track].target
                ),
            );
            continue;
        };
        match crate::signals::function_call(state, target, &key.function, &key.argument) {
            Some(call) => calls.functions.push(call),
            None => warn_once(
                state,
                format!("fn:{target}:{}", key.function),
                format!(
                    "sequence event `{}`: no script of \"{}\" has a `pub fn {}` taking nothing or one str",
                    key.name,
                    state.world.name(target),
                    key.function
                ),
            ),
        }
    }
    for (track, section) in seq.sounds_between(prev, now) {
        let target = &seq.tracks[track].target;
        let result = if target.is_empty() {
            ensure_clip_mode(state, &section.clip, LoadMode::Auto).and_then(|key| {
                state
                    .audio
                    .play(
                        &key,
                        PlayParams {
                            volume: section.volume,
                            ..PlayParams::default()
                        },
                    )
                    .map_err(|e| e.to_string())
            })
        } else {
            match target_of(state, id, target) {
                Some(e) => play_from_entity(state, e, EntitySound::Clip(&section.clip)),
                None => Err(format!("no entity at `{target}`")),
            }
        };
        match result {
            Ok(v) => {
                if let Some(p) = state.sequencer.players.get_mut(&id) {
                    p.voices.push(v);
                    if p.voices.len() > 256 {
                        p.voices.remove(0);
                    }
                }
            }
            Err(e) => warn_once(
                state,
                format!("audio:{}", section.clip),
                format!("sequence sound {}: {e}", section.clip),
            ),
        }
    }
}

/// The entity a track drives: its target path, or the player's entity when empty.
fn target_of(state: &GameState, player: EntityId, path: &str) -> Option<EntityId> {
    if path.is_empty() {
        Some(player)
    } else {
        resolve_path(&state.world, path)
    }
}

/// Applies the values of every track of `seq` at `time` (camera cuts are handled by
/// [`drive_camera`]).
fn apply(state: &mut GameState, player: EntityId, seq: &Sequence, time: f32) {
    for (i, track) in seq.tracks.iter().enumerate() {
        let Some(value) = track.sample(time) else {
            continue;
        };
        if matches!(value, TrackValue::Camera(_)) {
            continue;
        }
        if let TrackKind::Property(p) = &track.kind
            && p.component == SCENE_SETTINGS
        {
            if let TrackValue::Property(v) = &value
                && let Err(e) = apply_settings_property(&mut state.settings, &p.field, v)
            {
                warn_once(
                    state,
                    format!("prop:{i}:{}", p.field),
                    format!("sequence track `{}`: {e}", track.name),
                );
            }
            continue;
        }
        let Some(target) = target_of(state, player, &track.target) else {
            warn_once(
                state,
                format!("target:{}", track.target),
                format!(
                    "sequence track `{}`: no entity at `{}`",
                    track.name, track.target
                ),
            );
            continue;
        };
        let result = match (&track.kind, &value) {
            (TrackKind::Transform(_), v) => {
                if apply_transform(&mut state.world, target, v) {
                    Ok(())
                } else {
                    Err("the entity has no transform".to_string())
                }
            }
            (TrackKind::Property(p), TrackValue::Property(v)) => {
                apply_property(&mut state.world, target, &p.component, &p.field, v)
            }
            (_, TrackValue::Animation { clip, time }) => {
                crate::animation::seek(state, target, clip, *time)
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            warn_once(
                state,
                format!("apply:{i}:{target}"),
                format!(
                    "sequence track `{}` on \"{}\": {e}",
                    track.name,
                    state.world.name(target)
                ),
            );
        }
    }
}

/// Points the sequence camera at `shot` (taking over the view), or hands the view back.
fn drive_camera(state: &mut GameState, shot: Option<(EntityId, ember_core::sequence::CameraShot)>) {
    let Some((player, shot)) = shot else {
        release_camera(state);
        return;
    };
    let to = target_of(state, player, &shot.to);
    let from = shot
        .from
        .as_deref()
        .and_then(|f| target_of(state, player, f));
    state.world.update_global_transforms();
    let Some((pose, mut camera)) =
        to.and_then(|to| blended_camera(&state.world, from, to, shot.blend))
    else {
        warn_once(
            state,
            format!("camera:{}", shot.to),
            format!("sequence camera cut: no camera at `{}`", shot.to),
        );
        release_camera(state);
        return;
    };
    camera.primary = true;
    let cam = match state.sequencer.camera.filter(|&c| state.world.contains(c)) {
        Some(c) => c,
        None => {
            let c = state.world.spawn_named(SEQUENCE_CAMERA);
            state.sequencer.camera = Some(c);
            c
        }
    };
    let _ = state.world.insert(cam, pose);
    let _ = state.world.insert(cam, camera);
    // The sequence camera is the only primary camera while it is active.
    let others: Vec<EntityId> = state
        .world
        .ecs()
        .query::<(&Uid, &Camera)>()
        .iter()
        .filter(|(u, c)| u.0 != cam && c.primary)
        .map(|(u, _)| u.0)
        .collect();
    for id in others {
        if let Some(mut c) = state.world.get_mut::<Camera>(id) {
            c.primary = false;
        }
        state.sequencer.demoted.insert(id);
    }
}

/// Removes the sequence camera and gives the demoted cameras their `primary` flag back.
fn release_camera(state: &mut GameState) {
    if let Some(cam) = state.sequencer.camera.take()
        && state.world.contains(cam)
    {
        let _ = state.world.despawn(cam);
    }
    for id in std::mem::take(&mut state.sequencer.demoted) {
        if let Some(mut c) = state.world.get_mut::<Camera>(id) {
            c.primary = true;
        }
    }
}

/// The runtime sequence camera, while camera cuts drive the view.
#[must_use]
pub fn camera_entity(state: &GameState) -> Option<EntityId> {
    state.sequencer.camera
}
