//! Spark bindings and runtime glue for the mixer, voice management, music
//! streaming, clip memory and 3D audio.
//!
//! The one-shot API (`audio.play`, `e.play_sound()`, ...) lives in
//! [`crate::bindings`]; this module adds the production audio features on
//! top and owns the glue between ECS data and `ember-audio`: translating
//! [`AudioSource`] components and the manifest's [`AudioProjectSettings`]
//! into audio parameters, loading clips in the right mode (file streaming
//! when the asset source has real files) and tracking every voice an entity
//! starts so that several overlapping sounds per entity follow it and stop
//! with it.
//!
//! Every argument from scripts is validated here — non-finite numbers,
//! negative times, unknown buses, effects or parameters all raise a located
//! script error instead of silently doing nothing.

use ember_audio::{
    Attenuation, AudioConfig, BusConfig, ClipSource, Cone, EffectConfig, InstancePolicy, LoadMode,
    PlayParams, Rolloff, VoiceId, bus,
};
use ember_core::assets::normalize_path;
use ember_core::glam::Vec3;
use ember_core::{AudioProjectSettings, AudioRolloff, AudioSource, BodyType, EntityId, RigidBody};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{
    R, alive, boolean, entity, finite_f32, finite3, float, int, string, unit, vec3, voice,
    voice_value,
};
use crate::state::GameState;

/// Fade used when an entity is destroyed while one of its loops plays.
const DESTROY_FADE: f32 = 0.05;

/// Translates the manifest's audio section into `ember-audio` configuration
/// (dB volumes become linear, empty parents mean `master`).
pub fn audio_config(settings: &AudioProjectSettings) -> AudioConfig {
    AudioConfig {
        max_voices: usize::try_from(settings.max_voices).unwrap_or(usize::MAX),
        stream_min_seconds: f64::from(settings.stream_min_seconds),
        max_streams: usize::try_from(settings.max_streams).unwrap_or(usize::MAX),
        buses: settings
            .buses
            .iter()
            .map(|b| BusConfig {
                name: b.name.clone(),
                parent: (!b.parent.is_empty()).then(|| b.parent.clone()),
                volume: match b.volume_db {
                    Some(db) if db.is_finite() => {
                        ember_audio::db_to_linear(db.clamp(bus::MIN_DB, bus::MAX_DB))
                    }
                    Some(db) => db,
                    None => b.volume,
                },
                muted: b.muted,
                pausable: b.pausable,
                delay_time: b.delay_time,
                effects: b
                    .effects
                    .iter()
                    .map(|e| EffectConfig {
                        kind: e.kind.clone(),
                        params: e.params.clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn rolloff(r: AudioRolloff) -> Rolloff {
    match r {
        AudioRolloff::LinearDb => Rolloff::LinearDb,
        AudioRolloff::Linear => Rolloff::Linear,
        AudioRolloff::Inverse => Rolloff::Inverse,
        AudioRolloff::Exponential => Rolloff::Exponential,
    }
}

/// Playback parameters for an [`AudioSource`] on an entity at `position`
/// facing `forward`.
pub fn source_params(source: &AudioSource, position: Vec3, forward: Vec3) -> PlayParams {
    PlayParams {
        volume: source.volume,
        pitch: source.pitch,
        looping: source.looping,
        position: source.spatial.then_some(position),
        direction: forward,
        bus: source.bus.clone(),
        priority: source.priority,
        fade_in: source.fade_in,
        max_instances: source.max_instances,
        instance_policy: if source.refuse_over_limit {
            InstancePolicy::RefuseNew
        } else {
            InstancePolicy::RecycleOldest
        },
        attenuation: Attenuation {
            rolloff: rolloff(source.rolloff),
            factor: source.rolloff_factor,
            min_distance: source.min_distance,
            max_distance: source.max_distance,
        },
        cone: Cone {
            inner_angle: source.cone_inner_angle,
            outer_angle: source.cone_outer_angle,
            outer_volume: source.cone_outer_volume,
        },
        doppler: source.doppler,
        persistent: false,
        owner: None,
        start: 0.0,
    }
}

/// Loads a clip into the audio system if needed and returns its cache key
/// (the normalized asset path). Files of a directory-backed project stream
/// straight from disk; packed bundles stream from their encoded bytes.
/// `LoadMode::Stream` upgrades an already decoded clip to a stream.
pub fn ensure_clip_mode(
    state: &mut GameState,
    path: &str,
    mode: LoadMode,
) -> Result<String, String> {
    let key = normalize_path(path).map_err(|e| e.to_string())?;
    if let Some(streamed) = state.audio.is_clip_streamed(&key)
        && (streamed || mode != LoadMode::Stream || state.audio.clip_voice_count(&key) > 0)
    {
        // Already loaded. A decoded clip that should stream is upgraded only
        // once nothing plays it (replacing it would hide its memory).
        return Ok(key);
    }
    let source = match state.assets.file_path(&key) {
        Some(file) => ClipSource::File(file),
        None => ClipSource::Bytes(state.assets.read(&key).map_err(|e| e.to_string())?),
    };
    state
        .audio
        .load_clip_from(&key, source, mode)
        .map_err(|e| e.to_string())?;
    Ok(key)
}

/// Remembers that `entity` started `voice` (it follows the entity and stops
/// or detaches when the entity is destroyed).
pub(crate) fn track_entity_voice(state: &mut GameState, entity: EntityId, voice: VoiceId) {
    state.audio.set_voice_owner(voice, Some(entity.0));
    let voices = state.entity_voices.entry(entity).or_default();
    voices.retain(|v| state.audio.is_playing(*v));
    voices.push(voice);
}

/// Live voices started by an entity.
pub(crate) fn entity_voices(state: &GameState, entity: EntityId) -> Vec<VoiceId> {
    state
        .entity_voices
        .get(&entity)
        .map(|v| {
            v.iter()
                .copied()
                .filter(|v| state.audio.is_playing(*v))
                .collect()
        })
        .unwrap_or_default()
}

/// Stops every voice of an entity, fading out over `fade` seconds.
pub(crate) fn stop_entity_voices(state: &mut GameState, entity: EntityId, fade: f32) {
    if let Some(voices) = state.entity_voices.remove(&entity) {
        for v in voices {
            if let Err(e) = state.audio.stop_with_fade(v, fade) {
                log::warn!("cannot stop voice {}: {e}", v.0);
            }
        }
    }
}

/// An entity is going away: its loops fade out, its one-shots finish where
/// they are (an explosion must not be cut off by the despawn).
pub(crate) fn release_entity_voices(state: &mut GameState, entity: EntityId) {
    if let Some(voices) = state.entity_voices.remove(&entity) {
        for v in voices {
            if state.audio.voice_looping(v) == Some(true) {
                if let Err(e) = state.audio.stop_with_fade(v, DESTROY_FADE) {
                    log::warn!("cannot stop voice {}: {e}", v.0);
                }
            } else {
                state.audio.set_voice_owner(v, None);
            }
        }
    }
}

fn entity_frame(state: &GameState, entity: EntityId) -> (Vec3, Vec3) {
    let t = state.world.compute_global_transform(entity).to_transform();
    (t.translation, t.forward())
}

/// What [`play_from_entity`] plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EntitySound<'a> {
    /// The entity's [`AudioSource`] (`e.play_sound()`): restarts the
    /// entity's voices of the same clip, as before voices were tracked per
    /// entity, so calling it every frame never stacks voices.
    Source,
    /// Another clip as a one-shot with the source's settings
    /// (`e.play_clip(path)`); overlaps freely, subject to `max_instances`.
    Clip(&'a str),
    /// Another clip looping at a volume (`e.play_clip_looped(path, volume)`).
    Looped(&'a str, f32),
}

/// Plays a sound from an entity using its [`AudioSource`] settings
/// (defaults without one) and tracks the voice, which then follows the
/// entity. Returns [`VoiceId::NONE`] when an instance limit refused it.
pub fn play_from_entity(
    state: &mut GameState,
    id: EntityId,
    what: EntitySound<'_>,
) -> Result<VoiceId, String> {
    let component = state.world.get::<AudioSource>(id).map(|s| (*s).clone());
    let source = match (what, component) {
        (EntitySound::Source, Some(s)) => s,
        (EntitySound::Source, None) => return Err(format!("entity {id} has no audio_source")),
        (EntitySound::Clip(p), s) => AudioSource {
            path: p.to_string(),
            looping: false,
            ..s.unwrap_or_default()
        },
        (EntitySound::Looped(p, volume), s) => AudioSource {
            path: p.to_string(),
            looping: true,
            volume,
            ..s.unwrap_or_default()
        },
    };
    if source.path.is_empty() {
        return Err(format!("entity {id}'s audio_source has no clip path"));
    }
    let mode = if source.stream {
        LoadMode::Stream
    } else {
        LoadMode::Auto
    };
    let key = ensure_clip_mode(state, &source.path, mode)?;
    if what == EntitySound::Source {
        for v in entity_voices(state, id) {
            if state.audio.voice_clip(v) == Some(key.as_str()) {
                state.audio.stop(v);
            }
        }
    }
    let (pos, forward) = entity_frame(state, id);
    let voice = state
        .audio
        .play(&key, source_params(&source, pos, forward))
        .map_err(|e| e.to_string())?;
    if voice != VoiceId::NONE {
        track_entity_voice(state, id, voice);
    }
    Ok(voice)
}

/// Velocity of the rigid body moving an entity (its own or its nearest
/// ancestor's), when physics knows it exactly: dynamic and velocity-driven
/// kinematic bodies. Other entities get their velocity estimated from their
/// motion by the audio system.
pub(crate) fn body_velocity(state: &GameState, id: EntityId) -> Option<Vec3> {
    let mut cursor = Some(id);
    for _ in 0..64 {
        let e = cursor?;
        if let Some(body) = state.world.get::<RigidBody>(e) {
            return match body.body_type {
                BodyType::Dynamic | BodyType::KinematicVelocity => {
                    state.physics.linear_velocity(e).filter(|v| v.is_finite())
                }
                BodyType::Fixed | BodyType::KinematicPosition => None,
            };
        }
        cursor = state.world.parent(e);
    }
    None
}

/// Moves every tracked entity voice to its entity and forgets finished ones
/// (called once per frame after transforms are final).
pub(crate) fn follow_entities(state: &mut GameState) {
    let ids: Vec<EntityId> = state.entity_voices.keys().copied().collect();
    for id in ids {
        let live = entity_voices(state, id);
        if live.is_empty() {
            state.entity_voices.remove(&id);
            continue;
        }
        if state.world.contains(id) {
            let t = state.world.global_transform(id).to_transform();
            let velocity = body_velocity(state, id);
            for v in &live {
                state.audio.set_voice_position(*v, t.translation);
                // Only spatial voices have a direction and velocity; the
                // error for flat ones is expected and ignored.
                let _ = state.audio.set_voice_direction(*v, t.forward());
                let _ = state.audio.set_voice_velocity(*v, velocity);
            }
        }
        state.entity_voices.insert(id, live);
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn seconds(args: &[Value], i: usize, what: &str) -> Result<f32, String> {
    let s = finite_f32(float(args, i)?, what)?;
    if s < 0.0 {
        return Err(format!("{what} must be >= 0, got {s}"));
    }
    Ok(s.min(bus::MAX_FADE))
}

fn volume_arg(args: &[Value], i: usize) -> Result<f32, String> {
    let v = finite_f32(float(args, i)?, "volume")?;
    if v < 0.0 {
        return Err(format!("volume must be >= 0, got {v}"));
    }
    Ok(v)
}

fn play_with(state: &mut GameState, path: &str, mode: LoadMode, params: PlayParams) -> R {
    let key = ensure_clip_mode(state, path, mode)?;
    let v = state.audio.play(&key, params).map_err(err)?;
    Ok(voice_value(v))
}

fn on_bus(bus: &str) -> PlayParams {
    PlayParams {
        bus: bus.to_string(),
        ..PlayParams::default()
    }
}

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// Registers the mixer, voice, music, memory and 3D bindings.
pub fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    register_voices(r)?;
    register_music(r)?;
    register_buses(r)?;
    register_effects(r)?;
    register_memory(r)?;
    register_spatial(r)?;
    register_entity_audio(r)?;
    Ok(())
}

fn register_voices(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use Type::{Bool, Float, Int, Str, Unit, Vec3 as V3};
    reg!(r.function(
        "audio",
        "play_on",
        &[Str, Str],
        Int,
        |s: &mut GameState, a: &[Value]| {
            play_with(s, string(a, 0)?, LoadMode::Auto, on_bus(string(a, 1)?))
        }
    ));
    reg!(r.function(
        "audio",
        "play_at_on",
        &[Str, V3, Str],
        Int,
        |s: &mut GameState, a: &[Value]| {
            let pos = finite3(vec3(a, 1)?, "position")?;
            let params = PlayParams {
                position: Some(pos),
                ..on_bus(string(a, 2)?)
            };
            play_with(s, string(a, 0)?, LoadMode::Auto, params)
        }
    ));
    reg!(r.function(
        "audio",
        "play_looped_on",
        &[Str, Str, Float],
        Int,
        |s: &mut GameState, a: &[Value]| {
            let params = PlayParams {
                looping: true,
                volume: volume_arg(a, 2)?,
                ..on_bus(string(a, 1)?)
            };
            play_with(s, string(a, 0)?, LoadMode::Auto, params)
        }
    ));
    reg!(r.function(
        "audio",
        "play_fade",
        &[Str, Str, Float],
        Int,
        |s: &mut GameState, a: &[Value]| {
            let params = PlayParams {
                fade_in: seconds(a, 2, "fade time")?,
                ..on_bus(string(a, 1)?)
            };
            play_with(s, string(a, 0)?, LoadMode::Auto, params)
        }
    ));
    reg!(r.function(
        "audio",
        "stop_fade",
        &[Int, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            s.audio
                .stop_with_fade(v, seconds(a, 1, "fade time")?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "fade_to",
        &[Int, Float, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            s.audio
                .fade_voice(v, volume_arg(a, 1)?, seconds(a, 2, "fade time")?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "volume",
        &[Int],
        Float,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            Ok(Value::Float(f64::from(
                s.audio.voice_volume(v).unwrap_or(0.0),
            )))
        }
    ));
    reg!(r.function(
        "audio",
        "pause",
        &[Int],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio.pause(voice(a, 0)?);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "resume",
        &[Int],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio.resume(voice(a, 0)?);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "is_paused",
        &[Int],
        Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(s.audio.is_paused(voice(a, 0)?))) }
    ));
    reg!(r.function(
        "audio",
        "position",
        &[Int],
        Float,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let pos = if s.audio.is_playing(v) {
                s.audio.voice_playback_position(v).unwrap_or(0.0)
            } else {
                0.0
            };
            Ok(Value::Float(pos))
        }
    ));
    reg!(r.function(
        "audio",
        "set_priority",
        &[Int, Int],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let p = int(a, 1)?.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            s.audio.set_voice_priority(v, p);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_persistent",
        &[Int, Bool],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio.set_voice_persistent(voice(a, 0)?, boolean(a, 1)?);
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "priority",
        &[Int],
        Int,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            Ok(Value::Int(i64::from(
                s.audio.voice_priority(v).unwrap_or(0),
            )))
        }
    ));
    reg!(r.function(
        "audio",
        "is_persistent",
        &[Int],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            Ok(Value::Bool(s.audio.voice_persistent(v).unwrap_or(false)))
        }
    ));
    reg!(r.function(
        "audio",
        "voice_count",
        &[],
        Int,
        |s: &mut GameState, _a: &[Value]| {
            Ok(Value::Int(
                i64::try_from(s.audio.voice_count()).unwrap_or(i64::MAX),
            ))
        }
    ));
    reg!(r.function(
        "audio",
        "master_volume",
        &[],
        Float,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Float(f64::from(s.audio.master_volume()))) }
    ));
    reg!(r.function(
        "audio",
        "game_paused",
        &[],
        Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.audio.is_game_paused())) }
    ));
    Ok(())
}

fn register_music(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use Type::{Float, Int, Str, Unit};
    fn music(s: &mut GameState, path: &str, fade: f32) -> R {
        let key = ensure_clip_mode(s, path, LoadMode::Stream)?;
        let v = s.audio.play_music(&key, fade).map_err(err)?;
        Ok(voice_value(v))
    }
    reg!(r.function(
        "audio",
        "play_music",
        &[Str],
        Int,
        |s: &mut GameState, a: &[Value]| { music(s, string(a, 0)?, 0.0) }
    ));
    reg!(r.function(
        "audio",
        "crossfade_music",
        &[Str, Float],
        Int,
        |s: &mut GameState, a: &[Value]| {
            let fade = seconds(a, 1, "crossfade time")?;
            music(s, string(a, 0)?, fade)
        }
    ));
    reg!(r.function(
        "audio",
        "stop_music",
        &[Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio
                .stop_music(seconds(a, 0, "fade time")?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "music",
        &[],
        Int,
        |s: &mut GameState, _a: &[Value]| {
            Ok(s.audio.music_voice().map_or(Value::Int(-1), voice_value))
        }
    ));
    Ok(())
}

fn register_buses(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use Type::{Bool, Float, Str, Unit};
    reg!(r.function(
        "audio",
        "has_bus",
        &[Str],
        Bool,
        |s: &mut GameState, a: &[Value]| { Ok(Value::Bool(s.audio.has_bus(string(a, 0)?))) }
    ));
    reg!(r.function(
        "audio",
        "set_bus_volume",
        &[Str, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio
                .set_bus_volume(string(a, 0)?, volume_arg(a, 1)?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "bus_volume",
        &[Str],
        Float,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Float(f64::from(
                s.audio.bus_volume(string(a, 0)?).map_err(err)?,
            )))
        }
    ));
    reg!(r.function(
        "audio",
        "set_bus_volume_db",
        &[Str, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let db = finite_f32(float(a, 1)?, "volume (dB)")?;
            s.audio.set_bus_volume_db(string(a, 0)?, db).map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "bus_volume_db",
        &[Str],
        Float,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Float(f64::from(
                s.audio.bus_volume_db(string(a, 0)?).map_err(err)?,
            )))
        }
    ));
    reg!(r.function(
        "audio",
        "fade_bus",
        &[Str, Float, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let volume = volume_arg(a, 1)?;
            let secs = seconds(a, 2, "fade time")?;
            s.audio.fade_bus(string(a, 0)?, volume, secs).map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_bus_muted",
        &[Str, Bool],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio
                .set_bus_muted(string(a, 0)?, boolean(a, 1)?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "bus_muted",
        &[Str],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(s.audio.bus_muted(string(a, 0)?).map_err(err)?))
        }
    ));
    reg!(r.function(
        "audio",
        "set_bus_pausable",
        &[Str, Bool],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio
                .set_bus_pausable(string(a, 0)?, boolean(a, 1)?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "bus_pausable",
        &[Str],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                s.audio.bus_pausable(string(a, 0)?).map_err(err)?,
            ))
        }
    ));
    reg!(r.function(
        "audio",
        "bus_paused",
        &[Str],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(s.audio.bus_paused(string(a, 0)?).map_err(err)?))
        }
    ));
    Ok(())
}

fn register_effects(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use Type::{Bool, Float, Str, Unit};
    reg!(r.function(
        "audio",
        "add_effect",
        &[Str, Str],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio
                .add_bus_effect(string(a, 0)?, string(a, 1)?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "remove_effect",
        &[Str, Str],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            s.audio
                .remove_bus_effect(string(a, 0)?, string(a, 1)?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "has_effect",
        &[Str, Str],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            Ok(Value::Bool(
                s.audio
                    .has_bus_effect(string(a, 0)?, string(a, 1)?)
                    .map_err(err)?,
            ))
        }
    ));
    reg!(r.function(
        "audio",
        "set_effect_param",
        &[Str, Str, Str, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let value = finite_f32(float(a, 3)?, "effect parameter")?;
            s.audio
                .set_bus_effect_param(string(a, 0)?, string(a, 1)?, string(a, 2)?, value)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "effect_param",
        &[Str, Str, Str],
        Float,
        |s: &mut GameState, a: &[Value]| {
            let v = s
                .audio
                .bus_effect_param(string(a, 0)?, string(a, 1)?, string(a, 2)?)
                .map_err(err)?;
            Ok(Value::Float(f64::from(v)))
        }
    ));
    Ok(())
}

fn register_memory(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use Type::{Bool, Int, Str, Unit};
    reg!(r.function(
        "audio",
        "preload",
        &[Str],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            ensure_clip_mode(s, string(a, 0)?, LoadMode::Auto)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "unload",
        &[Str],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            let key = normalize_path(string(a, 0)?).map_err(err)?;
            Ok(Value::Bool(s.audio.unload_clip(&key).is_ok()))
        }
    ));
    reg!(r.function(
        "audio",
        "is_loaded",
        &[Str],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            let key = normalize_path(string(a, 0)?).map_err(err)?;
            Ok(Value::Bool(s.audio.has_clip(&key)))
        }
    ));
    reg!(r.function(
        "audio",
        "is_streamed",
        &[Str],
        Bool,
        |s: &mut GameState, a: &[Value]| {
            let key = normalize_path(string(a, 0)?).map_err(err)?;
            Ok(Value::Bool(s.audio.is_clip_streamed(&key) == Some(true)))
        }
    ));
    reg!(r.function(
        "audio",
        "keep_loaded",
        &[Str, Bool],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let key = ensure_clip_mode(s, string(a, 0)?, LoadMode::Auto)?;
            s.audio
                .set_clip_keep_loaded(&key, boolean(a, 1)?)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "limit_instances",
        &[Str, Int, Bool],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let key = normalize_path(string(a, 0)?).map_err(err)?;
            let n = int(a, 1)?;
            let n = u32::try_from(n)
                .map_err(|_| format!("max instances must be 0..={}, got {n}", u32::MAX))?;
            let policy = if boolean(a, 2)? {
                InstancePolicy::RefuseNew
            } else {
                InstancePolicy::RecycleOldest
            };
            s.audio
                .set_clip_instance_limit(&key, n, policy)
                .map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_max_instances",
        &[Str, Int],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let key = normalize_path(string(a, 0)?).map_err(err)?;
            let n = int(a, 1)?;
            let n = u32::try_from(n)
                .map_err(|_| format!("max instances must be 0..={}, got {n}", u32::MAX))?;
            s.audio.set_clip_max_instances(&key, n).map_err(err)?;
            unit()
        }
    ));
    Ok(())
}

fn register_spatial(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use Type::{Float, Int, Str, Unit, Vec3 as V3};
    reg!(r.function(
        "audio",
        "set_doppler",
        &[Int, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let f = finite_f32(float(a, 1)?, "doppler factor")?;
            s.audio.set_voice_doppler(v, f).map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_attenuation",
        &[Int, Str, Float, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let model = string(a, 1)?;
            let rolloff = Rolloff::from_name(model).ok_or_else(|| {
                format!("unknown rolloff `{model}` (use linear_db, linear, inverse or exponential)")
            })?;
            let min = finite_f32(float(a, 2)?, "min distance")?;
            let max = finite_f32(float(a, 3)?, "max distance")?;
            if min <= 0.0 || max <= min {
                return Err(format!(
                    "distances must satisfy 0 < min < max, got {min} and {max}"
                ));
            }
            let att = Attenuation {
                rolloff,
                factor: 1.0,
                min_distance: min,
                max_distance: max,
            };
            s.audio.set_voice_attenuation(v, att).map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_rolloff_factor",
        &[Int, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let f = finite_f32(float(a, 1)?, "rolloff factor")?;
            if !(0.0..=10.0).contains(&f) {
                return Err(format!("rolloff factor must be in 0..=10, got {f}"));
            }
            if let Some(att) = s.audio.voice_attenuation(v) {
                s.audio
                    .set_voice_attenuation(v, Attenuation { factor: f, ..att })
                    .map_err(err)?;
            } else if s.audio.is_playing(v) {
                return Err(format!("voice {} is not spatial", v.0));
            }
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_cone",
        &[Int, Float, Float, Float],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let inner = finite_f32(float(a, 1)?, "inner angle")?;
            let outer = finite_f32(float(a, 2)?, "outer angle")?;
            let outer_volume = finite_f32(float(a, 3)?, "outer volume")?;
            let cone = Cone {
                inner_angle: inner,
                outer_angle: outer,
                outer_volume,
            };
            s.audio.set_voice_cone(v, cone).map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "set_direction",
        &[Int, V3],
        Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            let dir = finite3(vec3(a, 1)?, "direction")?;
            s.audio.set_voice_direction(v, dir).map_err(err)?;
            unit()
        }
    ));
    reg!(r.function(
        "audio",
        "spatial_gain",
        &[Int],
        Float,
        |s: &mut GameState, a: &[Value]| {
            let v = voice(a, 0)?;
            Ok(Value::Float(f64::from(
                s.audio.voice_spatial_gain(v).unwrap_or(0.0),
            )))
        }
    ));
    Ok(())
}

fn register_entity_audio(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "play_clip",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let path = string(a, 1)?.to_string();
            play_from_entity(s, id, EntitySound::Clip(&path)).map(voice_value)
        }
    ));
    reg!(r.method(
        e.clone(),
        "play_clip_looped",
        &[Type::Str, Type::Float],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let path = string(a, 1)?.to_string();
            let volume = volume_arg(a, 2)?;
            play_from_entity(s, id, EntitySound::Looped(&path, volume)).map(voice_value)
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_sound_fade",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let fade = seconds(a, 1, "fade time")?;
            stop_entity_voices(s, id, fade);
            unit()
        }
    ));
    reg!(r.method(
        e,
        "sound_count",
        &[],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            Ok(Value::Int(
                i64::try_from(entity_voices(s, id).len()).unwrap_or(i64::MAX),
            ))
        }
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::{AudioBusSettings, AudioEffectSettings};

    #[test]
    fn manifest_settings_translate() {
        let settings = AudioProjectSettings {
            max_voices: 32,
            stream_min_seconds: 5.0,
            max_streams: 8,
            buses: vec![
                AudioBusSettings {
                    name: "amb".into(),
                    parent: "sfx".into(),
                    volume_db: Some(-6.0206),
                    effects: vec![AudioEffectSettings {
                        kind: "reverb".into(),
                        params: [("mix".to_string(), 0.5)].into_iter().collect(),
                    }],
                    ..AudioBusSettings::default()
                },
                AudioBusSettings {
                    name: "loud".into(),
                    volume: 2.0,
                    ..AudioBusSettings::default()
                },
                AudioBusSettings {
                    name: "bad".into(),
                    volume_db: Some(f32::NAN),
                    ..AudioBusSettings::default()
                },
            ],
        };
        let c = audio_config(&settings);
        assert_eq!(c.max_voices, 32);
        assert_eq!(c.stream_min_seconds, 5.0);
        assert_eq!(c.max_streams, 8);
        assert_eq!(c.buses[0].parent.as_deref(), Some("sfx"));
        assert!((c.buses[0].volume - 0.5).abs() < 1e-4);
        assert_eq!(c.buses[0].effects[0].kind, "reverb");
        assert_eq!(c.buses[1].parent, None);
        assert_eq!(c.buses[1].volume, 2.0);
        assert!(
            c.buses[2].volume.is_nan(),
            "rejected (and reported) by configure"
        );
    }

    #[test]
    fn source_params_carry_every_field() {
        let src = AudioSource {
            bus: "music".into(),
            priority: 7,
            rolloff: AudioRolloff::Exponential,
            rolloff_factor: 2.0,
            min_distance: 3.0,
            max_distance: 30.0,
            doppler: 1.0,
            cone_inner_angle: 90.0,
            spatial: true,
            ..AudioSource::default()
        };
        let p = source_params(&src, Vec3::X, Vec3::Z);
        assert_eq!(p.bus, "music");
        assert_eq!(p.priority, 7);
        assert_eq!(p.position, Some(Vec3::X));
        assert_eq!(p.direction, Vec3::Z);
        assert_eq!(p.attenuation.rolloff, Rolloff::Exponential);
        assert_eq!(p.attenuation.factor, 2.0);
        assert_eq!(p.attenuation.min_distance, 3.0);
        assert_eq!(p.cone.inner_angle, 90.0);
        assert_eq!(p.doppler, 1.0);
        let flat = source_params(
            &AudioSource {
                spatial: false,
                ..src
            },
            Vec3::X,
            Vec3::Z,
        );
        assert_eq!(flat.position, None);
    }
}
