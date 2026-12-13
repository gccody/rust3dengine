//! Spark bindings for animation and tweening.
//!
//! Clip control is exposed as methods of the entity carrying the [`Animator`] (usually the
//! root of an imported model): `play_animation`, `crossfade_animation`, layers, speed, seeking
//! and queries. Settings that belong to the scene (speed, root motion, event markers) are
//! written to the component, so they show up in the editor and survive a scene save; playback
//! state lives in the running game ([`crate::animation`]). The `on_animation_event(name)` hook
//! is declared here, and the `tween` module offers easing curves for script-driven motion.
//!
//! Blend spaces (`define_blend_space`, `set_blend_position`) are defined by scripts on the
//! running animator and then played by name like clips.
//!
//! Animators with an animation graph (`.animgraph.ron`, see [`crate::anim_graph`]) are
//! driven through the graph's parameters: `set_anim_float`, `set_anim_int`, `set_anim_bool`
//! and `set_anim_trigger` (one per parameter type, so a typo'd type is a clear error),
//! read back with `anim_float` and friends; `anim_state(layer)` names the current state.
//!
//! Montages (`play_montage(clip, slot)`, see [`crate::montage`]) play one-shot clips on a
//! named slot over the layers and the graph, with a blend in and out and the
//! `on_montage_ended(clip, slot, interrupted)` hook.
//!
//! IK components (`two_bone_ik`, `look_at_ik`, `foot_ik`) are tuned from scripts with
//! `set_ik_weight`, `set_ik_target` (a world position), `set_ik_target_entity`,
//! `clear_ik_target` and `set_ik_pole`, written to the components like the editor would;
//! `is_foot_grounded` reads the IK pass's ground check (see [`crate::ik`]).
//!
//! Every argument is validated: entities must be alive, floats finite, layers in range and
//! clip names known (errors list the available clips).

use ember_animation::{
    BlendPoint, BlendSpace, Easing, MAX_BLEND_POINTS, MAX_BLEND_SPACES, MAX_LAYERS, slerp_shortest,
    wrap_time,
};
use ember_core::glam::{Quat, Vec2, Vec3};
use ember_core::{
    AnimationEvent, Animator, EntityId, FootIk, LookAtIk, MeshRenderer, MeshSource, MorphWeights,
    TwoBoneIk,
};
use ember_renderer::MAX_MORPH_TARGETS;
use spark::{HostRegistry, Type, Value};

use crate::animation::{
    AnimatorRuntime, MAX_SPEED, blend_mode, clip_index, with_graph, with_runtime,
};
use crate::state::GameState;
use ember_core::anim_graph::{ParamKind, graph_path};

/// Name of the script hook called when playback crosses an animation event.
pub const ANIMATION_EVENT_HOOK: &str = "on_animation_event";
/// Name of the script hook called every frame after the animators wrote their poses (look-at,
/// aiming, IK, reading this frame's bones, applying manual root motion).
pub const LATE_UPDATE_HOOK: &str = "on_late_update";
/// Largest number of event markers an animator may hold.
pub const MAX_ANIMATION_EVENTS: usize = 4096;

type R = Result<Value, String>;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn entity(args: &[Value], i: usize) -> Result<EntityId, String> {
    args.get(i)
        .and_then(Value::as_entity)
        .map(EntityId)
        .ok_or_else(|| format!("argument {i} must be an entity"))
}

fn string(args: &[Value], i: usize) -> Result<&str, String> {
    args.get(i)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("argument {i} must be a str"))
}

fn float(args: &[Value], i: usize, what: &str) -> Result<f32, String> {
    let v = args
        .get(i)
        .and_then(Value::as_float)
        .ok_or_else(|| format!("argument {i} must be a float"))?;
    let f = v as f32;
    if f.is_finite() {
        Ok(f)
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}

fn boolean(args: &[Value], i: usize) -> Result<bool, String> {
    args.get(i)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("argument {i} must be a bool"))
}

fn int(args: &[Value], i: usize) -> Result<i64, String> {
    args.get(i)
        .and_then(Value::as_int)
        .ok_or_else(|| format!("argument {i} must be an int"))
}

fn layer_index(args: &[Value], i: usize) -> Result<usize, String> {
    let raw = int(args, i)?;
    usize::try_from(raw)
        .ok()
        .filter(|&l| l < MAX_LAYERS)
        .ok_or_else(|| format!("layer must be in 0..{MAX_LAYERS}, got {raw}"))
}

fn alive(state: &GameState, id: EntityId) -> Result<(), String> {
    if state.world.contains(id) {
        Ok(())
    } else if id.is_valid() {
        Err(format!("entity {id} does not exist (it was destroyed)"))
    } else {
        Err(crate::bindings::UNSET_ENTITY_ERROR.to_string())
    }
}

fn unit() -> R {
    Ok(Value::Unit)
}

fn easing(name: &str) -> Result<Easing, String> {
    Easing::from_name(name).ok_or_else(|| {
        let names: Vec<&str> = Easing::ALL.iter().map(|e| e.name()).collect();
        format!(
            "unknown easing `{name}` (expected one of {})",
            names.join(", ")
        )
    })
}

/// The current morph weights of a mesh entity: its `MorphWeights` component, completed with
/// the glTF defaults of its mesh (zeros beyond them).
fn morph_weights(state: &mut GameState, id: EntityId) -> Vec<f32> {
    let source = state
        .world
        .get::<MeshRenderer>(id)
        .and_then(|m| match &m.mesh {
            MeshSource::Gltf { path, node } => Some((path.clone(), *node)),
            MeshSource::Primitive(_) | MeshSource::Editable(_) | MeshSource::Generated(_) => None,
        });
    let mut weights = source
        .and_then(|(path, node)| {
            let library = state
                .animation
                .library(state.assets.as_ref(), &path, &mut state.log)?;
            library.rest().get(node).map(|r| r.weights.clone())
        })
        .unwrap_or_default();
    if let Some(custom) = state.world.get::<MorphWeights>(id) {
        if weights.len() < custom.0.len() {
            weights.resize(custom.0.len(), 0.0);
        }
        weights[..custom.0.len()].copy_from_slice(&custom.0);
    }
    weights
}

/// Edits the entity's `Animator` component in place.
fn edit_animator(state: &mut GameState, id: EntityId, f: impl FnOnce(&mut Animator)) -> R {
    alive(state, id)?;
    let mut animator = state
        .world
        .get_mut::<Animator>(id)
        .ok_or_else(|| format!("entity {id} has no animator"))?;
    f(&mut animator);
    unit()
}

/// Plays `clip` on `layer`, crossfading over `fade` seconds (0 cuts).
fn play(
    state: &mut GameState,
    id: EntityId,
    layer: usize,
    clip: &str,
    looping: Option<bool>,
    fade: f32,
) -> R {
    alive(state, id)?;
    if fade < 0.0 {
        return Err(format!("fade must be >= 0, got {fade}"));
    }
    with_runtime(state, id, |runtime, animator_looping| {
        let index = runtime
            .motion_index(clip)
            .ok_or_else(|| runtime.unknown_motion(clip))?;
        let looping = looping.unwrap_or(animator_looping);
        let layer = runtime
            .player
            .layer_mut(layer)
            .ok_or_else(|| format!("layer must be in 0..{MAX_LAYERS}"))?;
        if fade > 0.0 {
            layer.crossfade(index, fade, looping, 1.0);
        } else {
            layer.play(index, looping, 1.0);
        }
        Ok(())
    })?;
    unit()
}

/// Reads one layer of `id`'s animator.
fn read_layer<T>(
    state: &mut GameState,
    id: EntityId,
    layer: usize,
    f: impl FnOnce(Option<&ember_animation::Layer>, &AnimatorRuntime) -> T,
) -> Result<T, String> {
    alive(state, id)?;
    with_runtime(state, id, |runtime, _| {
        Ok(f(runtime.player.layer(layer), runtime))
    })
}

/// Changes one layer of `id`'s animator (created on demand).
fn edit_layer(
    state: &mut GameState,
    id: EntityId,
    layer: usize,
    f: impl FnOnce(&mut ember_animation::Layer, &crate::animation::ClipLibrary) -> Result<(), String>,
) -> R {
    alive(state, id)?;
    with_runtime(state, id, |runtime, _| {
        let library = runtime.library.clone();
        let l = runtime
            .player
            .layer_mut(layer)
            .ok_or_else(|| format!("layer must be in 0..{MAX_LAYERS}"))?;
        f(l, &library)
    })?;
    unit()
}

/// Registers the animation and tween bindings and the `on_animation_event` and
/// `on_late_update` hooks.
///
/// # Errors
/// Only fails if the binding table itself is inconsistent.
pub fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.hook(ANIMATION_EVENT_HOOK, &[Type::Str]));
    let late = reg!(r.hook(LATE_UPDATE_HOOK, &[Type::Float]));
    // Runs every frame: a wait there would start a new coroutine a frame.
    r.forbid_waiting(late);
    reg!(r.hook(
        crate::montage::MONTAGE_ENDED_HOOK,
        &[Type::Str, Type::Str, Type::Bool]
    ));
    register_playback(r)?;
    register_montages(r)?;
    register_layers(r)?;
    register_blend_spaces(r)?;
    register_graph(r)?;
    register_queries(r)?;
    register_settings(r)?;
    register_tween(r)?;
    register_callback_functions(r)?;
    register_ik(r)?;
    Ok(())
}

fn register_playback(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "play_animation",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| play(s, entity(a, 0)?, 0, string(a, 1)?, None, 0.0)
    ));
    reg!(r.method(
        e.clone(),
        "crossfade_animation",
        &[Type::Str, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let fade = float(a, 2, "crossfade duration")?;
            play(s, entity(a, 0)?, 0, string(a, 1)?, None, fade)
        }
    ));
    reg!(r.method(
        e.clone(),
        "play_animation_layer",
        &[Type::Int, Type::Str, Type::Bool, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let layer = layer_index(a, 1)?;
            let looping = boolean(a, 3)?;
            let fade = float(a, 4, "fade")?;
            play(s, entity(a, 0)?, layer, string(a, 2)?, Some(looping), fade)
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_animation",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            with_runtime(s, id, |runtime, _| {
                runtime.player.stop_all();
                Ok(())
            })?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_animation_layer",
        &[Type::Int, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let layer = layer_index(a, 1)?;
            let fade = float(a, 2, "fade")?;
            if fade < 0.0 {
                return Err(format!("fade must be >= 0, got {fade}"));
            }
            edit_layer(s, id, layer, |l, _| {
                l.fade_out(fade);
                Ok(())
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_animation_layer",
        &[Type::Int, Type::Float, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let layer = layer_index(a, 1)?;
            let weight = float(a, 2, "layer weight")?;
            let additive = boolean(a, 3)?;
            alive(s, id)?;
            with_runtime(s, id, |runtime, _| {
                let l = runtime
                    .player
                    .layer_mut(layer)
                    .ok_or_else(|| format!("layer must be in 0..{MAX_LAYERS}"))?;
                l.set_weight(weight);
                l.set_mode(blend_mode(additive));
                Ok(())
            })?;
            unit()
        }
    ));
    reg!(r.property(
        e,
        "animation_time",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let time = with_runtime(s, id, |runtime, _| {
                Ok(runtime
                    .player
                    .layer(0)
                    .and_then(|l| l.current())
                    .map_or(0.0, |p| p.time))
            })?;
            Ok(Value::Float(f64::from(time)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let time = float(a, 1, "animation_time")?;
            alive(s, id)?;
            with_runtime(s, id, |runtime, _| {
                let current = runtime.player.layer(0).and_then(|l| l.current());
                let duration = current
                    .and_then(|p| runtime.motion_duration(p.clip))
                    .unwrap_or(0.0);
                let layer = runtime
                    .player
                    .layer_mut(0)
                    .ok_or_else(|| "no base layer".to_string())?;
                let p = layer
                    .current_mut()
                    .ok_or_else(|| format!("entity {id} is not playing a clip"))?;
                // A seek: no events fire for the skipped time.
                p.time = wrap_time(time, duration, p.looping);
                p.prev_time = p.time;
                p.last_delta = 0.0;
                Ok(())
            })?;
            unit()
        }
    ));
    Ok(())
}

fn register_layers(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "set_animation_layer_weight",
        &[Type::Int, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let layer = layer_index(a, 1)?;
            let weight = float(a, 2, "layer weight")?;
            edit_layer(s, entity(a, 0)?, layer, |l, _| {
                l.set_weight(weight);
                Ok(())
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_animation_layer_mask",
        &[Type::Int, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let layer = layer_index(a, 1)?;
            let roots = string(a, 2)?.to_owned();
            edit_layer(s, entity(a, 0)?, layer, |l, library| {
                l.set_mask(library.subtree_mask(&roots)?);
                Ok(())
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_animation_clip_speed",
        &[Type::Int, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let layer = layer_index(a, 1)?;
            let speed = float(a, 2, "clip speed")?.clamp(-MAX_SPEED, MAX_SPEED);
            edit_layer(s, entity(a, 0)?, layer, |l, _| {
                let p = l
                    .current_mut()
                    .ok_or_else(|| format!("layer {layer} is not playing a clip"))?;
                p.speed = speed;
                Ok(())
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "animation_layer_clip",
        &[Type::Int],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let layer = layer_index(a, 1)?;
            let name = read_layer(s, entity(a, 0)?, layer, |l, runtime| {
                l.and_then(|l| l.current())
                    .and_then(|p| runtime.motion_name(p.clip))
                    .map(str::to_owned)
                    .unwrap_or_default()
            })?;
            Ok(Value::str(&name))
        }
    ));
    reg!(r.method(
        e.clone(),
        "animation_layer_time",
        &[Type::Int],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let layer = layer_index(a, 1)?;
            let time = read_layer(s, entity(a, 0)?, layer, |l, _| {
                l.and_then(|l| l.current()).map_or(0.0, |p| p.time)
            })?;
            Ok(Value::Float(f64::from(time)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "animation_layer_playing",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let layer = layer_index(a, 1)?;
            let playing = read_layer(s, entity(a, 0)?, layer, |l, runtime| {
                l.and_then(|l| l.current()).is_some_and(|p| {
                    runtime
                        .motion_duration(p.clip)
                        .is_some_and(|d| !p.finished(d))
                })
            })?;
            Ok(Value::Bool(playing))
        }
    ));
    reg!(r.method(
        e.clone(),
        "root_motion_delta",
        &[],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Vec3(crate::animation::root_motion(s, id).0))
        }
    ));
    reg!(r.method(
        e,
        "root_motion_yaw",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            Ok(Value::Float(f64::from(
                crate::animation::root_motion(s, id).1,
            )))
        }
    ));
    Ok(())
}

/// Builds the blend space `name` of `runtime` from clip names and positions, replacing an
/// existing one of that name (its parameter is kept, so redefining is seamless).
fn define_blend_space(
    runtime: &mut AnimatorRuntime,
    name: &str,
    clips: &[String],
    positions: &[Vec2],
) -> Result<(), String> {
    if name.is_empty() {
        return Err("a blend space needs a name".to_string());
    }
    if runtime.library.clip_index(name).is_some() {
        return Err(format!(
            "`{name}` is a clip of the model; give the blend space another name"
        ));
    }
    if clips.len() != positions.len() {
        return Err(format!(
            "{} clips but {} positions: give one position per clip",
            clips.len(),
            positions.len()
        ));
    }
    let mut points = Vec::with_capacity(clips.len());
    for (clip, &position) in clips.iter().zip(positions) {
        points.push(BlendPoint {
            clip: clip_index(runtime, clip)?,
            position,
        });
    }
    let space = BlendSpace::new(points).map_err(|e| format!("blend space `{name}`: {e}"))?;
    if let Some(motion) = runtime.motion_index(name) {
        runtime.player.replace_blend_space(motion, space);
        return Ok(());
    }
    runtime
        .player
        .add_blend_space(space)
        .ok_or_else(|| format!("an animator holds at most {MAX_BLEND_SPACES} blend spaces"))?;
    runtime.blend_names.push(name.to_owned());
    Ok(())
}

/// The blend space called `name` (its motion index).
fn blend_motion(runtime: &AnimatorRuntime, name: &str) -> Result<usize, String> {
    runtime
        .motion_index(name)
        .filter(|&m| runtime.player.blend_space(m).is_some())
        .ok_or_else(|| {
            if runtime.blend_names.is_empty() {
                format!("no blend space `{name}` (define it with define_blend_space)")
            } else {
                format!(
                    "no blend space `{name}` (defined: {})",
                    runtime.blend_names.join(", ")
                )
            }
        })
}

fn register_blend_spaces(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "define_blend_space",
        &[
            Type::Str,
            Type::Array(Box::new(Type::Str)),
            Type::Array(Box::new(Type::Vec2)),
        ],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?.to_owned();
            let clips = a
                .get(2)
                .and_then(Value::as_array)
                .ok_or("argument 2 must be a [str]")?;
            let positions = a
                .get(3)
                .and_then(Value::as_array)
                .ok_or("argument 3 must be a [vec2]")?;
            let clips = clips
                .try_borrow()
                .map_err(|_| "the clip array is in use".to_string())?;
            let positions = positions
                .try_borrow()
                .map_err(|_| "the position array is in use".to_string())?;
            if clips.len() > MAX_BLEND_POINTS {
                return Err(format!(
                    "a blend space holds at most {MAX_BLEND_POINTS} clips, got {}",
                    clips.len()
                ));
            }
            let mut names = Vec::with_capacity(clips.len());
            for (i, v) in clips.iter().enumerate() {
                names.push(
                    v.as_str()
                        .ok_or_else(|| format!("clip {i} is not a str"))?
                        .to_owned(),
                );
            }
            let mut points = Vec::with_capacity(positions.len());
            for (i, v) in positions.iter().enumerate() {
                let p = v
                    .as_vec2()
                    .ok_or_else(|| format!("position {i} is not a vec2"))?;
                if !p.is_finite() {
                    return Err(format!("position {i} must be finite, got {p}"));
                }
                points.push(p);
            }
            drop((clips, positions));
            alive(s, id)?;
            with_runtime(s, id, |runtime, _| {
                define_blend_space(runtime, &name, &names, &points)
            })?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_blend_position",
        &[Type::Str, Type::Vec2],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?.to_owned();
            let at = a
                .get(2)
                .and_then(Value::as_vec2)
                .ok_or("argument 2 must be a vec2")?;
            if !at.is_finite() {
                return Err(format!("blend position must be finite, got {at}"));
            }
            alive(s, id)?;
            with_runtime(s, id, |runtime, _| {
                let motion = blend_motion(runtime, &name)?;
                runtime.player.set_blend_position(motion, at);
                Ok(())
            })?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "blend_position",
        &[Type::Str],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?.to_owned();
            alive(s, id)?;
            let at = with_runtime(s, id, |runtime, _| {
                let motion = blend_motion(runtime, &name)?;
                Ok(runtime.player.blend_position(motion).unwrap_or(Vec2::ZERO))
            })?;
            Ok(Value::Vec2(at))
        }
    ));
    reg!(r.method(
        e,
        "blend_weight",
        &[Type::Str, Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?.to_owned();
            let clip = string(a, 2)?.to_owned();
            alive(s, id)?;
            let weight = with_runtime(s, id, |runtime, _| {
                let motion = blend_motion(runtime, &name)?;
                let index = clip_index(runtime, &clip)?;
                let (Some(space), Some(weights)) = (
                    runtime.player.blend_space(motion),
                    runtime.player.blend_weights(motion),
                ) else {
                    return Ok(0.0);
                };
                Ok(space
                    .points()
                    .iter()
                    .zip(weights)
                    .filter(|(p, _)| p.clip == index)
                    .map(|(_, w)| *w)
                    .sum::<f32>())
            })?;
            Ok(Value::Float(f64::from(weight)))
        }
    ));
    Ok(())
}

/// Sets graph parameter `name` of `id`'s animator.
fn set_param(state: &mut GameState, id: EntityId, name: &str, kind: ParamKind, value: f32) -> R {
    alive(state, id)?;
    with_graph(state, id, |g, _| g.set(name, kind, value))?;
    unit()
}

/// Reads graph parameter `name` of `id`'s animator.
fn get_param(state: &mut GameState, id: EntityId, name: &str) -> Result<f32, String> {
    alive(state, id)?;
    with_graph(state, id, |g, _| g.get(name))
}

/// A graph layer index argument (`0..MAX_LAYERS`).
fn graph_layer(args: &[Value], i: usize) -> Result<usize, String> {
    layer_index(args, i)
}

fn register_graph(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "animation_graph",
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let graph = s
                .world
                .get::<Animator>(id)
                .map(|a| a.graph.clone())
                .ok_or_else(|| format!("entity {id} has no animator"))?;
            Ok(Value::str(&graph))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let path = string(a, 1)?;
            let path = if path.is_empty() {
                String::new()
            } else {
                graph_path(path).map_err(|e| e.to_string())?
            };
            edit_animator(s, id, |an| an.graph = path)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_anim_float",
        &[Type::Str, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = float(a, 2, "parameter value")?;
            set_param(s, entity(a, 0)?, string(a, 1)?, ParamKind::Float, v)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_anim_int",
        &[Type::Str, Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = int(a, 2)?;
            let max = ember_core::anim_graph::MAX_INT_PARAMETER;
            let v = v.clamp(-max, max) as f32;
            set_param(s, entity(a, 0)?, string(a, 1)?, ParamKind::Int, v)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_anim_bool",
        &[Type::Str, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let v = if boolean(a, 2)? { 1.0 } else { 0.0 };
            set_param(s, entity(a, 0)?, string(a, 1)?, ParamKind::Bool, v)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_anim_trigger",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            set_param(s, entity(a, 0)?, string(a, 1)?, ParamKind::Trigger, 1.0)
        }
    ));
    reg!(r.method(
        e.clone(),
        "reset_anim_trigger",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            set_param(s, entity(a, 0)?, string(a, 1)?, ParamKind::Trigger, 0.0)
        }
    ));
    reg!(r.method(
        e.clone(),
        "anim_float",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let v = get_param(s, entity(a, 0)?, string(a, 1)?)?;
            Ok(Value::Float(f64::from(v)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "anim_int",
        &[Type::Str],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let v = get_param(s, entity(a, 0)?, string(a, 1)?)?;
            Ok(Value::Int(v.round() as i64))
        }
    ));
    reg!(r.method(
        e.clone(),
        "anim_bool",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let v = get_param(s, entity(a, 0)?, string(a, 1)?)?;
            Ok(Value::Bool(v != 0.0))
        }
    ));
    reg!(r.method(
        e.clone(),
        "anim_state",
        &[Type::Int],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let layer = graph_layer(a, 1)?;
            alive(s, id)?;
            let name = with_graph(s, id, |g, _| Ok(g.state_name(layer).to_string()))?;
            Ok(Value::str(&name))
        }
    ));
    reg!(r.method(
        e.clone(),
        "anim_state_time",
        &[Type::Int],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let layer = graph_layer(a, 1)?;
            alive(s, id)?;
            let t = with_graph(s, id, |g, _| {
                Ok(g.layers.get(layer).map_or(0.0, |l| l.normalized))
            })?;
            Ok(Value::Float(f64::from(t)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "anim_in_transition",
        &[Type::Int],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let layer = graph_layer(a, 1)?;
            alive(s, id)?;
            let t = with_graph(s, id, |g, _| {
                Ok(g.layers.get(layer).is_some_and(|l| l.transition.is_some()))
            })?;
            Ok(Value::Bool(t))
        }
    ));
    reg!(r.method(
        e,
        "play_anim_state",
        &[Type::Int, Type::Str, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let layer = graph_layer(a, 1)?;
            let name = string(a, 2)?.to_owned();
            let fade = float(a, 3, "fade")?;
            if fade < 0.0 {
                return Err(format!("fade must be >= 0, got {fade}"));
            }
            alive(s, id)?;
            with_graph(s, id, |g, player| {
                let state = g.state_index(layer, &name)?;
                g.force_state(player, layer, state, fade);
                Ok(())
            })?;
            unit()
        }
    ));
    Ok(())
}

fn register_montages(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    use crate::montage::{self, DEFAULT_BLEND};
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "play_montage",
        &[Type::Str, Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let clip = string(a, 1)?.to_owned();
            let slot = string(a, 2)?.to_owned();
            let length = montage::play(s, id, &clip, &slot, DEFAULT_BLEND, DEFAULT_BLEND, 1.0)?;
            Ok(Value::Float(f64::from(length)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "play_montage_blend",
        &[Type::Str, Type::Str, Type::Float, Type::Float, Type::Float],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let clip = string(a, 1)?.to_owned();
            let slot = string(a, 2)?.to_owned();
            let blend_in = float(a, 3, "blend_in")?;
            let blend_out = float(a, 4, "blend_out")?;
            let speed = float(a, 5, "speed")?;
            let length = montage::play(s, id, &clip, &slot, blend_in, blend_out, speed)?;
            Ok(Value::Float(f64::from(length)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "stop_montage",
        &[Type::Str, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let slot = string(a, 1)?.to_owned();
            montage::stop(s, id, &slot, float(a, 2, "blend_out")?)?;
            unit()
        }
    ));
    reg!(r.method(
        e.clone(),
        "montage_playing",
        &[Type::Str],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let slot = string(a, 1)?.to_owned();
            Ok(Value::Bool(montage::current(s, id, &slot)?.is_some()))
        }
    ));
    reg!(r.method(
        e.clone(),
        "montage_clip",
        &[Type::Str],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let slot = string(a, 1)?.to_owned();
            let clip = montage::current(s, id, &slot)?.map(|(c, _, _)| c);
            Ok(Value::str(clip.as_deref().unwrap_or("")))
        }
    ));
    reg!(r.method(
        e.clone(),
        "montage_time",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let slot = string(a, 1)?.to_owned();
            let t = montage::current(s, id, &slot)?.map_or(0.0, |(_, t, _)| t);
            Ok(Value::Float(f64::from(t)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "montage_weight",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let slot = string(a, 1)?.to_owned();
            let w = montage::current(s, id, &slot)?.map_or(0.0, |(_, _, w)| w);
            Ok(Value::Float(f64::from(w)))
        }
    ));
    reg!(r.method(
        e,
        "define_montage_slot",
        &[Type::Str, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let name = string(a, 1)?.to_owned();
            let bones = string(a, 2)?.to_owned();
            montage::define_slot(s, id, &name, &bones)?;
            unit()
        }
    ));
    Ok(())
}

fn register_queries(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "animation_length",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let length = with_runtime(s, id, |runtime, _| {
                Ok(runtime
                    .player
                    .layer(0)
                    .and_then(|l| l.current())
                    .and_then(|p| runtime.motion_duration(p.clip))
                    .unwrap_or(0.0))
            })?;
            Ok(Value::Float(f64::from(length)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "animation_playing",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let playing = with_runtime(s, id, |runtime, _| {
                Ok(runtime.player.is_playing(runtime.library.clips()))
            })?;
            Ok(Value::Bool(playing))
        }
    ));
    reg!(r.method(
        e.clone(),
        "animation_clip",
        &[],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let name = with_runtime(s, id, |runtime, _| {
                Ok(runtime
                    .player
                    .layer(0)
                    .and_then(|l| l.current())
                    .and_then(|p| runtime.motion_name(p.clip))
                    .map(str::to_owned)
                    .unwrap_or_default())
            })?;
            Ok(Value::str(&name))
        }
    ));
    reg!(r.method(
        e.clone(),
        "animation_clips",
        &[],
        Type::Array(Box::new(Type::Str)),
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let names = with_runtime(s, id, |runtime, _| Ok(runtime.library.clip_names()))?;
            Ok(Value::array(names.iter().map(|n| Value::str(n)).collect()))
        }
    ));
    reg!(r.method(
        e,
        "clip_length",
        &[Type::Str],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let clip = string(a, 1)?.to_owned();
            alive(s, id)?;
            let length = with_runtime(s, id, |runtime, _| {
                let index = clip_index(runtime, &clip)?;
                Ok(runtime.library.clips()[index].duration())
            })?;
            Ok(Value::Float(f64::from(length)))
        }
    ));
    Ok(())
}

fn register_settings(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.property(
        e.clone(),
        "animation_speed",
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let speed = s
                .world
                .get::<Animator>(id)
                .map(|a| a.speed)
                .ok_or_else(|| format!("entity {id} has no animator"))?;
            Ok(Value::Float(f64::from(speed)))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let speed = float(a, 1, "animation_speed")?.clamp(-MAX_SPEED, MAX_SPEED);
            edit_animator(s, id, |anim| anim.speed = speed)
        }
    ));
    reg!(r.property(
        e.clone(),
        "root_motion",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let on = s
                .world
                .get::<Animator>(id)
                .map(|a| a.root_motion)
                .ok_or_else(|| format!("entity {id} has no animator"))?;
            Ok(Value::Bool(on))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let on = boolean(a, 1)?;
            edit_animator(s, id, |anim| anim.root_motion = on)
        }
    ));
    reg!(r.property(
        e.clone(),
        "root_motion_rotation",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let on = s
                .world
                .get::<Animator>(id)
                .map(|a| a.root_motion_yaw)
                .ok_or_else(|| format!("entity {id} has no animator"))?;
            Ok(Value::Bool(on))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let on = boolean(a, 1)?;
            edit_animator(s, id, |anim| anim.root_motion_yaw = on)
        }
    ));
    reg!(r.property(
        e.clone(),
        "root_motion_manual",
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let on = s
                .world
                .get::<Animator>(id)
                .map(|a| a.root_motion_manual)
                .ok_or_else(|| format!("entity {id} has no animator"))?;
            Ok(Value::Bool(on))
        },
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let on = boolean(a, 1)?;
            edit_animator(s, id, |anim| anim.root_motion_manual = on)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_root_motion_node",
        &[Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let name = string(a, 1)?.to_owned();
            alive(s, id)?;
            let node = if name.is_empty() {
                None
            } else {
                Some(with_runtime(s, id, |runtime, _| {
                    let names = runtime.library.node_names();
                    names.iter().position(|n| *n == name).ok_or_else(|| {
                        format!(
                            "the model has no node `{name}` (nodes: {})",
                            names.join(", ")
                        )
                    })
                })?)
            };
            edit_animator(s, id, |anim| anim.root_node = node)
        }
    ));
    reg!(r.method(
        e.clone(),
        "root_motion_node",
        &[],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let chosen = s
                .world
                .get::<Animator>(id)
                .map(|a| a.root_node)
                .ok_or_else(|| format!("entity {id} has no animator"))?;
            let node = with_runtime(s, id, |runtime, _| {
                let library = &runtime.library;
                Ok(chosen
                    .or(library.default_root_motion_node())
                    .and_then(|n| library.node_names().get(n).cloned())
                    .unwrap_or_default())
            })?;
            Ok(Value::str(&node))
        }
    ));
    reg!(r.method(
        e.clone(),
        "add_animation_event",
        &[Type::Str, Type::Str, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let clip = string(a, 1)?.to_owned();
            let name = string(a, 2)?.to_owned();
            let time = float(a, 3, "event time")?;
            if time < 0.0 {
                return Err(format!("event time must be >= 0, got {time}"));
            }
            alive(s, id)?;
            // The clip must exist in the animator's source.
            with_runtime(s, id, |runtime, _| clip_index(runtime, &clip).map(|_| ()))?;
            let full = s
                .world
                .get::<Animator>(id)
                .is_some_and(|a| a.events.len() >= MAX_ANIMATION_EVENTS);
            if full {
                return Err(format!(
                    "entity {id} already has {MAX_ANIMATION_EVENTS} animation events"
                ));
            }
            edit_animator(s, id, |anim| {
                anim.events.push(AnimationEvent { clip, name, time });
            })
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_morph_weight",
        &[Type::Int, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let raw = int(a, 1)?;
            let weight = float(a, 2, "morph weight")?;
            let index = usize::try_from(raw)
                .ok()
                .filter(|&i| i < MAX_MORPH_TARGETS)
                .ok_or_else(|| {
                    format!("morph target index must be in 0..{MAX_MORPH_TARGETS}, got {raw}")
                })?;
            alive(s, id)?;
            let mut weights = morph_weights(s, id);
            if weights.len() <= index {
                weights.resize(index + 1, 0.0);
            }
            weights[index] = weight;
            s.world
                .insert(id, MorphWeights(weights))
                .map_err(|e| e.to_string())?;
            unit()
        }
    ));
    reg!(r.method(
        e,
        "morph_weight",
        &[Type::Int],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let raw = int(a, 1)?;
            let index = usize::try_from(raw)
                .map_err(|_| format!("morph target index must be >= 0, got {raw}"))?;
            alive(s, id)?;
            let weight = morph_weights(s, id).get(index).copied().unwrap_or(0.0);
            Ok(Value::Float(f64::from(weight)))
        }
    ));
    Ok(())
}

fn register_tween(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "tween",
        "ease",
        &[Type::Str, Type::Float],
        Type::Float,
        |_s: &mut GameState, a: &[Value]| {
            let e = easing(string(a, 0)?)?;
            let t = tween_t(a, 1)?;
            Ok(Value::Float(e.apply(t)))
        }
    ));
    reg!(r.function(
        "tween",
        "float",
        &[Type::Float, Type::Float, Type::Float, Type::Str],
        Type::Float,
        |_s: &mut GameState, a: &[Value]| {
            let from = finite64(a, 0, "from")?;
            let to = finite64(a, 1, "to")?;
            let k = easing(string(a, 3)?)?.apply(tween_t(a, 2)?);
            Ok(Value::Float(from + (to - from) * k))
        }
    ));
    reg!(r.function(
        "tween",
        "vec3",
        &[Type::Vec3, Type::Vec3, Type::Float, Type::Str],
        Type::Vec3,
        |_s: &mut GameState, a: &[Value]| {
            let from = vec3(a, 0)?;
            let to = vec3(a, 1)?;
            let k = easing(string(a, 3)?)?.apply(tween_t(a, 2)?) as f32;
            Ok(Value::Vec3(from + (to - from) * k))
        }
    ));
    reg!(r.function(
        "tween",
        "quat",
        &[Type::Quat, Type::Quat, Type::Float, Type::Str],
        Type::Quat,
        |_s: &mut GameState, a: &[Value]| {
            let from = quat(a, 0)?;
            let to = quat(a, 1)?;
            let k = easing(string(a, 3)?)?.apply(tween_t(a, 2)?) as f32;
            // Overshooting curves (back, elastic) extrapolate along the arc.
            Ok(Value::from(slerp_extrapolated(from, to, k)))
        }
    ));
    reg!(r.function(
        "tween",
        "easings",
        &[],
        Type::Array(Box::new(Type::Str)),
        |_s: &mut GameState, _a: &[Value]| {
            Ok(Value::array(
                Easing::ALL.iter().map(|e| Value::str(e.name())).collect(),
            ))
        }
    ));
    Ok(())
}

/// `tween.run` and `time.after`/`time.every`: callback APIs written in
/// Spark itself on top of coroutines (`start` of a lambda that waits), so
/// they run deterministically in the coroutine pass, in every execution
/// tier, stop with the script's other coroutines and return a handle
/// (`.stop()`, `.running()`).
const CALLBACK_FUNCTIONS: &str = r#"
fn after(seconds: float, f: fn()) -> coroutine {
    return start(fn() {
        if seconds > 0.0 { wait(seconds) } else { wait_frames(1) }
        f()
    })
}

fn every(seconds: float, f: fn()) -> coroutine {
    return start(fn() {
        while true {
            if seconds > 0.0 { wait(seconds) } else { wait_frames(1) }
            f()
        }
    })
}
"#;

const TWEEN_FUNCTIONS: &str = r#"
fn run(seconds: float, curve: str, step: fn(float)) -> coroutine {
    return run(seconds, curve, step, fn() { })
}

fn run(seconds: float, curve: str, step: fn(float), done: fn()) -> coroutine {
    // Checks the curve name now, at the call, rather than in the coroutine.
    let _first = tween.ease(curve, 0.0)
    return start(fn() {
        let begin = time.elapsed()
        while true {
            var t = 1.0
            if seconds > 0.0 { t = (time.elapsed() - begin) / seconds }
            if t >= 1.0 {
                step(tween.ease(curve, 1.0))
                done()
                return
            }
            step(tween.ease(curve, t))
            wait_frames(1)
        }
    })
}
"#;

/// Registers the Spark-written callback functions of `tween` and `time`.
pub(crate) fn register_callback_functions(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.script_functions("time", CALLBACK_FUNCTIONS));
    reg!(r.script_functions("tween", TWEEN_FUNCTIONS));
    Ok(())
}

fn tween_t(args: &[Value], i: usize) -> Result<f64, String> {
    finite64(args, i, "t")
}

fn finite64(args: &[Value], i: usize, what: &str) -> Result<f64, String> {
    let v = args
        .get(i)
        .and_then(Value::as_float)
        .ok_or_else(|| format!("argument {i} must be a float"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{what} must be finite, got {v}"))
    }
}

fn vec3(args: &[Value], i: usize) -> Result<Vec3, String> {
    let v = args
        .get(i)
        .and_then(Value::as_vec3)
        .ok_or_else(|| format!("argument {i} must be a vec3"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("argument {i} must be finite, got {v}"))
    }
}

fn quat(args: &[Value], i: usize) -> Result<Quat, String> {
    let q = args
        .get(i)
        .and_then(Value::as_quat)
        .ok_or_else(|| format!("argument {i} must be a quat"))?;
    if q.is_finite() && q.length_squared() > 1e-12 {
        Ok(q.normalize())
    } else {
        Err(format!(
            "argument {i} must be a finite, non-zero quaternion"
        ))
    }
}

/// The error for an entity without the IK components a call needs.
fn no_ik(state: &GameState, id: EntityId, needs: &str) -> String {
    format!(
        "{} (entity {id}) has no {needs}: add one in the inspector (Add Component > Animation)",
        state.world.name(id)
    )
}

/// Points the two-bone and look-at IK of `id` at an entity or a position; errors when it
/// has neither.
fn set_ik_goal(s: &mut GameState, id: EntityId, target: EntityId, position: Option<Vec3>) -> R {
    alive(s, id)?;
    let mut found = false;
    if let Some(mut ik) = s.world.get_mut::<TwoBoneIk>(id) {
        ik.target = target;
        ik.target_position = position;
        found = true;
    }
    if let Some(mut ik) = s.world.get_mut::<LookAtIk>(id) {
        ik.target = target;
        ik.target_position = position;
        found = true;
    }
    if found {
        unit()
    } else {
        Err(no_ik(s, id, "Two Bone IK or Look At IK"))
    }
}

fn register_ik(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    let e = Type::Entity;
    reg!(r.method(
        e.clone(),
        "set_ik_weight",
        &[Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let w = float(a, 1, "IK weight")?.clamp(0.0, 1.0);
            let mut found = false;
            if let Some(mut ik) = s.world.get_mut::<TwoBoneIk>(id) {
                ik.weight = w;
                found = true;
            }
            if let Some(mut ik) = s.world.get_mut::<LookAtIk>(id) {
                ik.weight = w;
                found = true;
            }
            if let Some(mut ik) = s.world.get_mut::<FootIk>(id) {
                ik.weight = w;
                found = true;
            }
            if found {
                unit()
            } else {
                Err(no_ik(s, id, "IK component"))
            }
        }
    ));
    reg!(r.method(
        e.clone(),
        "ik_weight",
        &[],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let w = s
                .world
                .get::<TwoBoneIk>(id)
                .map(|ik| ik.weight)
                .or_else(|| s.world.get::<LookAtIk>(id).map(|ik| ik.weight))
                .or_else(|| s.world.get::<FootIk>(id).map(|ik| ik.weight))
                .ok_or_else(|| no_ik(s, id, "IK component"))?;
            Ok(Value::Float(f64::from(w)))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_ik_target",
        &[Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let p = vec3(a, 1)?;
            set_ik_goal(s, id, EntityId::INVALID, Some(p))
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_ik_target_entity",
        &[Type::Entity],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            let target = entity(a, 1)?;
            alive(s, target)?;
            set_ik_goal(s, id, target, None)
        }
    ));
    reg!(r.method(
        e.clone(),
        "clear_ik_target",
        &[],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            set_ik_goal(s, id, EntityId::INVALID, None)
        }
    ));
    reg!(r.method(
        e.clone(),
        "set_ik_pole",
        &[Type::Entity],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let pole = entity(a, 1)?;
            if pole.is_valid() {
                alive(s, pole)?;
            }
            match s.world.get_mut::<TwoBoneIk>(id) {
                Some(mut ik) => {
                    ik.pole = pole;
                    unit()
                }
                None => Err(no_ik(s, id, "Two Bone IK")),
            }
        }
    ));
    reg!(r.method(
        e,
        "is_foot_grounded",
        &[],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            if !s.world.has::<FootIk>(id) {
                return Err(no_ik(s, id, "Foot IK"));
            }
            Ok(Value::Bool(s.ik.is_grounded(id)))
        }
    ));
    Ok(())
}

/// Shortest-path slerp that also extrapolates for `k` outside `[0, 1]`.
fn slerp_extrapolated(from: Quat, to: Quat, k: f32) -> Quat {
    if (0.0..=1.0).contains(&k) {
        return slerp_shortest(from, to, k);
    }
    let to = if from.dot(to) < 0.0 { -to } else { to };
    let delta = (to * from.inverse()).normalize();
    let (axis, angle) = delta.to_axis_angle();
    if !angle.is_finite() || angle.abs() < 1e-7 {
        return from;
    }
    (Quat::from_axis_angle(axis, angle * k) * from).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quaternion_tweens_extrapolate_for_overshooting_curves() {
        let a = Quat::IDENTITY;
        let b = Quat::from_rotation_y(1.0);
        assert!(slerp_extrapolated(a, b, 0.5).abs_diff_eq(Quat::from_rotation_y(0.5), 1e-5));
        assert!(slerp_extrapolated(a, b, 1.2).abs_diff_eq(Quat::from_rotation_y(1.2), 1e-5));
        assert!(slerp_extrapolated(a, b, -0.1).abs_diff_eq(Quat::from_rotation_y(-0.1), 1e-5));
        assert_eq!(slerp_extrapolated(a, a, 1.5), a);
        assert!(easing("bounce_out").is_ok());
        assert!(easing("nope").unwrap_err().contains("quad_in"));
    }
}
