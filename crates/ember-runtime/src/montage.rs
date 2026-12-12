//! Animation montages: one-shot clips that scripts play on a named *slot* over whatever an
//! animator's layers (or its animation graph) play, with a blend in and a blend out, like
//! Unreal's montages and Unity's override layers driven from code.
//!
//! **Why slots.** An attack, a hit reaction or a door-opening gesture interrupts the
//! locomotion for a moment and then hands back to it. Wiring that into every state machine
//! (a trigger parameter, an "Attack" state and transitions back from it) clutters the graph
//! and cannot express "upper body only while walking" without duplicating it per layer. A
//! slot is one of the player's slot layers ([`ember_animation::SLOT_LAYER_BASE`]): above
//! every regular layer, overriding them (optionally only below some bones), with its weight
//! ramped by the montage. Slots come from the animation graph (`slots`, each with a bone
//! mask) or from scripts (`define_montage_slot`); the full-body slot
//! [`ember_core::anim_graph::DEFAULT_SLOT`] always exists.
//!
//! **Weights.** A montage's weight rises from the slot's current weight to 1 over its blend
//! in and falls to 0 over the last `blend_out` seconds of the clip, so it is back at zero
//! exactly when the clip ends; stopping it early fades it out from where it is. Both ramps
//! are smoothstep curves on the animator's (scaled) time. Starting a montage on a busy slot
//! crossfades from the old clip to the new one within the slot (the old one ends,
//! interrupted).
//!
//! **Notifies and the end.** The clip's event markers (the animator's and the graph's) fire
//! `on_animation_event` like any layer's, as long as the montage's weight is audible
//! ([`ember_animation::EVENT_WEIGHT_THRESHOLD`]). When a montage ends (blended out at the
//! clip's end, stopped, or replaced) the animator's scripts get
//! `on_montage_ended(clip, slot, interrupted)` in the same frame's animation step.
//!
//! **Root motion.** Slot layers take part in root motion (see
//! [`ember_animation::root_motion_delta`]): a lunge on the full-body slot moves the
//! character by its weight, and the base layer's motion comes back as it blends out.
//!
//! Updating montages touches only the animator's own runtime, so it runs inside the
//! parallel sampling of crowds; it allocates nothing (ended montages are recorded by index
//! and named in the sequential pass).

use ember_animation::{AnimationPlayer, Clip, MAX_SLOT_LAYERS, SLOT_LAYER_BASE};
use ember_core::EntityId;
use ember_core::anim_graph::DEFAULT_SLOT;

use crate::animation::{AnimatorRuntime, clip_index, with_runtime};
use crate::state::GameState;

/// Name of the script hook called when a montage ends.
pub const MONTAGE_ENDED_HOOK: &str = "on_montage_ended";
/// Default blend in and out of `play_montage` (seconds).
pub const DEFAULT_BLEND: f32 = 0.2;
/// Longest blend in or out (seconds).
pub const MAX_BLEND: f32 = 60.0;

/// A montage slot of an animator: slot `k` plays on player layer `SLOT_LAYER_BASE + k`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MontageSlot {
    /// Name scripts use.
    pub(crate) name: String,
    /// Nodes the slot animates (`None`: every node).
    pub(crate) mask: Option<Vec<bool>>,
    /// The montage playing on it.
    pub(crate) playing: Option<Montage>,
}

/// A playing montage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Montage {
    /// Clip index in the animator's library.
    pub(crate) clip: usize,
    /// Clip speed (non-zero; negative plays backwards).
    pub(crate) speed: f32,
    /// Seconds to blend in.
    pub(crate) blend_in: f32,
    /// Seconds to blend out before the clip's end.
    pub(crate) blend_out: f32,
    /// Seconds since it started (animator time).
    pub(crate) elapsed: f32,
    /// The slot's weight when it started (the blend in starts there).
    pub(crate) from: f32,
    /// Stopping early: (seconds since the stop, blend-out length, weight at the stop).
    pub(crate) stop: Option<(f32, f32, f32)>,
    /// Weight this frame.
    pub(crate) weight: f32,
}

/// A montage that ended: (slot index, clip index, interrupted).
pub(crate) type Ended = (usize, usize, bool);

/// A montage that ended, as reported to scripts by [`take_ended`].
#[derive(Clone, Debug, PartialEq)]
pub struct MontageEnded {
    /// The animator's entity.
    pub entity: EntityId,
    /// Clip name.
    pub clip: String,
    /// Slot name.
    pub slot: String,
    /// Stopped or replaced before its end.
    pub interrupted: bool,
}

fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// The slots of a new runtime: the graph's (already resolved) and the default full-body
/// slot when the graph does not define one.
pub(crate) fn initial_slots(graph_slots: &[(String, Option<Vec<bool>>)]) -> Vec<MontageSlot> {
    let mut slots: Vec<MontageSlot> = graph_slots
        .iter()
        .take(MAX_SLOT_LAYERS)
        .map(|(name, mask)| MontageSlot {
            name: name.clone(),
            mask: mask.clone(),
            playing: None,
        })
        .collect();
    if !slots.iter().any(|s| s.name == DEFAULT_SLOT) {
        if slots.len() == MAX_SLOT_LAYERS {
            slots.pop();
        }
        slots.insert(
            0,
            MontageSlot {
                name: DEFAULT_SLOT.to_string(),
                mask: None,
                playing: None,
            },
        );
    }
    slots
}

impl AnimatorRuntime {
    /// Index of the slot called `name` (empty: the default slot).
    pub(crate) fn slot_index(&self, name: &str) -> Result<usize, String> {
        let name = if name.is_empty() { DEFAULT_SLOT } else { name };
        self.slots.iter().position(|s| s.name == name).ok_or_else(|| {
            let names: Vec<&str> = self.slots.iter().map(|s| s.name.as_str()).collect();
            format!(
                "the animator has no montage slot \"{name}\" (slots: {}); add it to the animation graph or call define_montage_slot",
                names.join(", ")
            )
        })
    }
}

/// Advances the montages of `slots` by `dt` seconds of animator time after `player`
/// advanced: sets each slot layer's weight and ends the montages that finished, recording
/// them in `ends`.
pub(crate) fn update(
    slots: &mut [MontageSlot],
    player: &mut AnimationPlayer,
    ends: &mut Vec<Ended>,
    dt: f32,
    clips: &[Clip],
) {
    let dt = if dt.is_finite() { dt.abs() } else { 0.0 };
    for (k, slot) in slots.iter_mut().enumerate() {
        {
            let Some(m) = &mut slot.playing else {
                continue;
            };
            let Some(layer) = player.layer_mut(SLOT_LAYER_BASE + k) else {
                continue;
            };
            let duration = clips.get(m.clip).map_or(0.0, Clip::duration);
            let playback = layer
                .current()
                .filter(|p| p.clip == m.clip)
                .map(|p| (p.time, p.speed, p.finished(duration)));
            m.elapsed += dt;
            let weight_in = if m.blend_in > 0.0 {
                m.from + (1.0 - m.from) * smoothstep(m.elapsed / m.blend_in)
            } else {
                1.0
            };
            let (weight, done) = match (playback, &mut m.stop) {
                // Stopped or replaced by someone else (stop_animation, a script's layer).
                (None, _) => (0.0, true),
                (Some(_), Some((t, blend, from))) => {
                    *t += dt;
                    if *blend > 0.0 && *t < *blend {
                        (*from * (1.0 - smoothstep(*t / *blend)), false)
                    } else {
                        (0.0, true)
                    }
                }
                (Some((time, speed, finished)), None) => {
                    let remaining = if speed >= 0.0 {
                        (duration - time).max(0.0)
                    } else {
                        time.max(0.0)
                    } / speed.abs().max(1e-6);
                    let weight_out = if m.blend_out > 0.0 {
                        smoothstep(remaining / m.blend_out)
                    } else if finished {
                        0.0
                    } else {
                        1.0
                    };
                    (weight_in * weight_out, finished)
                }
            };
            if !done {
                m.weight = weight;
                layer.set_weight(weight);
                continue;
            }
            let interrupted = m.stop.is_some() || playback.is_none();
            ends.push((k, m.clip, interrupted));
            layer.stop();
            layer.set_weight(0.0);
        }
        slot.playing = None;
    }
}

impl AnimatorRuntime {
    /// Starts `clip` on slot `slot` (see the module documentation).
    fn start_montage(
        &mut self,
        clip: usize,
        slot: usize,
        blend_in: f32,
        blend_out: f32,
        speed: f32,
    ) {
        let duration = self.library.clips().get(clip).map_or(0.0, Clip::duration);
        let Some(s) = self.slots.get_mut(slot) else {
            return;
        };
        let layer_index = SLOT_LAYER_BASE + slot;
        let Some(layer) = self.player.layer_mut(layer_index) else {
            return;
        };
        let busy = s.playing.take();
        if let Some(old) = busy {
            self.montage_ends.push((slot, old.clip, true));
        }
        layer.set_mask(s.mask.clone());
        let from = if busy.is_some() { layer.weight() } else { 0.0 };
        if busy.is_some() && blend_in > 0.0 {
            // Within the slot: from the old clip into the new one.
            layer.crossfade_restart(clip, blend_in, false, speed);
        } else {
            layer.play(clip, false, speed);
        }
        if let Some(p) = layer.current_mut()
            && speed < 0.0
        {
            // Backwards from the end.
            p.time = duration;
        }
        let weight = if blend_in > 0.0 { from } else { 1.0 };
        layer.set_weight(weight);
        s.playing = Some(Montage {
            clip,
            speed,
            blend_in,
            blend_out,
            elapsed: 0.0,
            from,
            stop: None,
            weight,
        });
    }
}

fn blend_arg(v: f32, what: &str) -> Result<f32, String> {
    if v.is_finite() && (0.0..=MAX_BLEND).contains(&v) {
        Ok(v)
    } else {
        Err(format!(
            "{what} must be between 0 and {MAX_BLEND} seconds, got {v}"
        ))
    }
}

/// Plays `clip` once on `slot` of `id`'s animator, blending in over `blend_in` seconds and
/// out over the last `blend_out` seconds, at `speed`. Returns the montage's length in
/// seconds at that speed.
pub fn play(
    state: &mut GameState,
    id: EntityId,
    clip: &str,
    slot: &str,
    blend_in: f32,
    blend_out: f32,
    speed: f32,
) -> Result<f32, String> {
    let blend_in = blend_arg(blend_in, "blend_in")?;
    let blend_out = blend_arg(blend_out, "blend_out")?;
    if !speed.is_finite() || speed == 0.0 || speed.abs() > crate::animation::MAX_SPEED {
        return Err(format!(
            "speed must be a non-zero number within ±{}, got {speed}",
            crate::animation::MAX_SPEED
        ));
    }
    with_runtime(state, id, |runtime, _| {
        let clip = clip_index(runtime, clip)?;
        let slot = runtime.slot_index(slot)?;
        runtime.start_montage(clip, slot, blend_in, blend_out, speed);
        let duration = runtime
            .library
            .clips()
            .get(clip)
            .map_or(0.0, Clip::duration);
        Ok(duration / speed.abs())
    })
}

/// Blends out the montage on `slot` of `id`'s animator over `blend_out` seconds (0 stops it
/// at once). Nothing happens when the slot is idle.
pub fn stop(state: &mut GameState, id: EntityId, slot: &str, blend_out: f32) -> Result<(), String> {
    let blend_out = blend_arg(blend_out, "blend_out")?;
    with_runtime(state, id, |runtime, _| {
        let k = runtime.slot_index(slot)?;
        if let Some(m) = runtime.slots.get_mut(k).and_then(|s| s.playing.as_mut())
            && m.stop.is_none()
        {
            m.stop = Some((0.0, blend_out, m.weight));
        }
        Ok(())
    })
}

/// The montage on `slot` of `id`'s animator: (clip name, clip time, weight), or `None` when
/// the slot is idle.
pub fn current(
    state: &mut GameState,
    id: EntityId,
    slot: &str,
) -> Result<Option<(String, f32, f32)>, String> {
    with_runtime(state, id, |runtime, _| {
        let k = runtime.slot_index(slot)?;
        let Some(m) = runtime.slots.get(k).and_then(|s| s.playing) else {
            return Ok(None);
        };
        let time = runtime
            .player
            .layer(SLOT_LAYER_BASE + k)
            .and_then(|l| l.current())
            .map_or(0.0, |p| p.time);
        let name = runtime
            .library
            .clips()
            .get(m.clip)
            .map(|c| c.name().to_owned())
            .unwrap_or_default();
        Ok(Some((name, time, m.weight)))
    })
}

/// Defines (or redefines the mask of) the montage slot `name` of `id`'s animator, animating
/// the subtrees of the comma-separated `bones` (empty: the whole body).
pub fn define_slot(
    state: &mut GameState,
    id: EntityId,
    name: &str,
    bones: &str,
) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > ember_core::anim_graph::MAX_NAME_LEN {
        return Err(format!(
            "slot names must be 1 to {} characters",
            ember_core::anim_graph::MAX_NAME_LEN
        ));
    }
    with_runtime(state, id, |runtime, _| {
        let mask = runtime.library.subtree_mask(bones)?;
        if let Some(k) = runtime.slots.iter().position(|s| s.name == name) {
            runtime.slots[k].mask = mask.clone();
            if let Some(layer) = runtime.player.layer_mut(SLOT_LAYER_BASE + k) {
                layer.set_mask(mask);
            }
            return Ok(());
        }
        if runtime.slots.len() >= MAX_SLOT_LAYERS {
            return Err(format!(
                "an animator has at most {MAX_SLOT_LAYERS} montage slots"
            ));
        }
        runtime.slots.push(MontageSlot {
            name: name.to_string(),
            mask,
            playing: None,
        });
        Ok(())
    })
}

/// The montages that ended since the last call, in ascending entity order (the animation
/// step reports them to `on_montage_ended`).
pub fn take_ended(state: &mut GameState) -> Vec<MontageEnded> {
    std::mem::take(&mut state.animation.montage_ended)
}

/// Names the montages a runtime recorded as ended (sequential pass of the update).
pub(crate) fn name_ended(runtime: &mut AnimatorRuntime, id: EntityId, out: &mut Vec<MontageEnded>) {
    for (slot, clip, interrupted) in runtime.montage_ends.drain(..) {
        out.push(MontageEnded {
            entity: id,
            clip: runtime
                .library
                .clips()
                .get(clip)
                .map(|c| c.name().to_owned())
                .unwrap_or_default(),
            slot: runtime
                .slots
                .get(slot)
                .map(|s| s.name.clone())
                .unwrap_or_default(),
            interrupted,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ember_core::assets::AssetSource;
    use ember_core::pak::{PakAssetSource, PakWriter};
    use ember_core::{AnimationEvent, Animator, World};

    use super::*;
    use crate::animation::update;

    /// A running game with one rigged arm walking on its base layer, with a marker in its
    /// "wave" clip.
    fn arm() -> (crate::Simulation, EntityId) {
        let mut w = PakWriter::new();
        w.add(
            "arm.glb",
            ember_renderer::samples::rigged_arm_glb().unwrap(),
        )
        .unwrap();
        let assets: Arc<dyn AssetSource> =
            Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap());
        let layout = crate::render::load_model_nodes(assets.as_ref(), "arm.glb").unwrap();
        let mut world = World::new();
        let root = crate::render::instantiate_model(&mut world, &layout, "arm.glb", "Arm");
        let mut a = (*world.get::<Animator>(root).unwrap()).clone();
        a.autoplay = "walk".into();
        a.events.push(AnimationEvent {
            clip: "wave".into(),
            name: "hit".into(),
            time: 0.4,
        });
        world.insert(root, a).unwrap();
        let scene = ember_core::scene::SceneFile::from_world(
            &world,
            "Montage",
            ember_core::scene::SceneSettings::default(),
        );
        let mut sim = crate::Simulation::new(
            &scene,
            assets,
            crate::audio::Audio::silent(),
            &ember_core::project::SimulationSettings::default(),
        )
        .unwrap();
        sim.start();
        (sim, root)
    }

    fn slot_weight(sim: &crate::Simulation, id: EntityId, k: usize) -> f32 {
        sim.state.animation.players[&id]
            .player
            .layer(SLOT_LAYER_BASE + k)
            .map_or(0.0, |l| l.weight())
    }

    #[test]
    fn a_montage_blends_in_fires_its_notifies_blends_out_and_reports_its_end() {
        let (mut sim, id) = arm();
        let s = &mut sim.state;
        let length = play(s, id, "wave", "", 0.2, 0.2, 1.0).unwrap();
        let wave = s.animation.players[&id].library.clips()
            [s.animation.players[&id].library.clip_index("wave").unwrap()]
        .duration();
        assert!((length - wave).abs() < 1e-5);
        let dt = 1.0 / 60.0;
        let mut fired = Vec::new();
        let mut weights = Vec::new();
        let mut ended = Vec::new();
        let frames = (wave / dt as f32).ceil() as usize + 3;
        for _ in 0..frames {
            fired.extend(update(&mut sim.state, dt));
            ended.extend(take_ended(&mut sim.state));
            weights.push(slot_weight(&sim, id, 0));
        }
        // Rises from 0 to 1 over 0.2 s (12 frames), holds, falls back to 0 at the end.
        assert!(weights[0] > 0.0 && weights[0] < 0.1, "{weights:?}");
        assert!(weights[6] > 0.3 && weights[6] < 0.7, "{weights:?}");
        assert!((weights[14] - 1.0).abs() < 1e-5, "{weights:?}");
        assert!(weights.windows(2).take(12).all(|w| w[1] >= w[0]));
        assert_eq!(*weights.last().unwrap(), 0.0);
        // The clip's marker fired once, the end once, not interrupted.
        assert_eq!(fired, vec![(id, "hit".to_string())]);
        assert_eq!(
            ended,
            vec![MontageEnded {
                entity: id,
                clip: "wave".into(),
                slot: DEFAULT_SLOT.into(),
                interrupted: false,
            }]
        );
        assert!(current(&mut sim.state, id, DEFAULT_SLOT).unwrap().is_none());
        // The base layer kept walking under it.
        let base = sim.state.animation.players[&id].player.layer(0).unwrap();
        assert!(base.current().is_some());
    }

    #[test]
    fn stopping_or_replacing_a_montage_interrupts_it() {
        let (mut sim, id) = arm();
        play(&mut sim.state, id, "wave", "Default", 0.0, 0.0, 1.0).unwrap();
        update(&mut sim.state, 0.1);
        assert_eq!(slot_weight(&sim, id, 0), 1.0);
        let (clip, time, weight) = current(&mut sim.state, id, "").unwrap().unwrap();
        assert_eq!((clip.as_str(), weight), ("wave", 1.0));
        assert!((time - 0.1).abs() < 1e-4);
        // Replacing it crossfades within the slot and ends the first, interrupted.
        play(&mut sim.state, id, "bend", "", 0.1, 0.1, 2.0).unwrap();
        update(&mut sim.state, 0.05);
        let ended = take_ended(&mut sim.state);
        assert_eq!(ended.len(), 1);
        assert!(ended[0].interrupted && ended[0].clip == "wave");
        // Stopping fades out from the current weight over 0.2 s.
        stop(&mut sim.state, id, "", 0.2).unwrap();
        update(&mut sim.state, 0.1);
        let w = slot_weight(&sim, id, 0);
        assert!(w > 0.0 && w < 1.0, "{w}");
        update(&mut sim.state, 0.15);
        let ended = take_ended(&mut sim.state);
        assert_eq!(ended.len(), 1);
        assert!(ended[0].interrupted && ended[0].clip == "bend");
        assert_eq!(slot_weight(&sim, id, 0), 0.0);
        // Stopping an idle slot does nothing.
        stop(&mut sim.state, id, "", 0.2).unwrap();
    }

    #[test]
    fn slots_come_from_the_graph_or_scripts_and_bad_arguments_are_errors() {
        let (mut sim, id) = arm();
        let s = &mut sim.state;
        crate::animation::ensure_runtime(s, id).unwrap();
        let bone = s.animation.players[&id].library.node_names()[1].clone();
        define_slot(s, id, "Upper", &bone).unwrap();
        let k = s.animation.players[&id].slot_index("Upper").unwrap();
        assert_eq!(k, 1);
        play(s, id, "wave", "Upper", 0.0, 0.0, 1.0).unwrap();
        let mask = s.animation.players[&id]
            .player
            .layer(SLOT_LAYER_BASE + 1)
            .unwrap()
            .mask()
            .map(<[bool]>::to_vec);
        assert!(
            mask.as_ref().is_some_and(|m| m[1] && m.iter().any(|b| !b)),
            "the mask covers the bone's subtree only: {mask:?}"
        );
        // Unknown slots, clips and bones; bad blends and speeds.
        let e = play(s, id, "wave", "Nope", 0.1, 0.1, 1.0).unwrap_err();
        assert!(e.contains("Default, Upper"), "{e}");
        assert!(play(s, id, "nope", "", 0.1, 0.1, 1.0).is_err());
        assert!(play(s, id, "wave", "", -1.0, 0.1, 1.0).is_err());
        assert!(play(s, id, "wave", "", 0.1, f32::NAN, 1.0).is_err());
        assert!(play(s, id, "wave", "", 0.1, 0.1, 0.0).is_err());
        assert!(define_slot(s, id, "X", "no_such_bone").is_err());
        assert!(define_slot(s, id, " ", "").is_err());
        for i in 2..MAX_SLOT_LAYERS {
            define_slot(s, id, &format!("S{i}"), "").unwrap();
        }
        assert!(define_slot(s, id, "One too many", "").is_err());
        // Graph slots: resolved per model, the default slot added first.
        let slots = initial_slots(&[("Arms".into(), None)]);
        let names: Vec<&str> = slots.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec![DEFAULT_SLOT, "Arms"]);
    }
}
