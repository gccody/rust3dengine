//! The animation system: binds [`Animator`] components to clip libraries and plays them.
//!
//! Clips are imported from the animator's glTF `source` once per asset ([`ClipLibrary`], CPU
//! only: textures are not decoded) and shared by every animator using it. Each animator gets
//! an [`AnimationPlayer`] that lives in the running game, not in the component, so scripts and
//! RPC clients can drive it while scenes stay clean.
//!
//! [`update`] runs once per frame after the scripts' `on_update` and before global transforms
//! are recomputed (see `Simulation::frame`): it advances the players by the frame's `dt`
//! (deterministic under fixed stepping), collects the animation events crossed, applies root
//! motion and writes the blended pose into the bound entities' `Transform`s and
//! [`MorphWeights`]. Entities are visited in ascending id order and poses are applied in node
//! order, so a run is reproducible. Bound entities that were destroyed are skipped, never
//! touched.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ember_animation::{
    AnimationPlayer, BlendMode, Channel, Clip, ClipError, EvalOptions, EventMarker, Interpolation,
    NodePose, Pose, Property, RestPose, crossed_events, evaluate, root_motion_delta, wrap_time,
};
use ember_core::assets::{AssetSource, resolve_relative};
use ember_core::glam::Vec3;
use ember_core::{Animator, EntityId, MorphWeights, Transform, World, world::Uid};
use ember_renderer::gltf_import::{
    GltfAnimation, GltfAnimationPath, GltfInterpolation, GltfScene, ParseOptions,
    parse_gltf_with_options,
};
use serde::Serialize;

use crate::log::EngineLog;
use crate::state::GameState;

/// Source name used for animation messages in the engine log.
const LOG_SOURCE: &str = "animation";
/// Playback speeds are clamped to `[-MAX_SPEED, MAX_SPEED]`.
pub const MAX_SPEED: f32 = 100.0;

/// The clips and rest pose of one glTF asset.
#[derive(Debug)]
pub struct ClipLibrary {
    clips: Vec<Clip>,
    rest: Vec<RestPose>,
    node_names: Vec<String>,
    root_motion_node: Option<usize>,
    warnings: Vec<String>,
}

impl ClipLibrary {
    /// Builds the library of an imported scene. Animations that fail validation (no
    /// channels, zero length, a channel targeting a missing node, malformed keyframes) are
    /// skipped and reported in [`Self::warnings`]; so are duplicate clip names.
    #[must_use]
    pub fn from_scene(scene: &GltfScene) -> Self {
        let rest: Vec<RestPose> = scene
            .nodes
            .iter()
            .map(|n| RestPose {
                translation: n.translation,
                rotation: n.rotation,
                scale: n.scale,
                weights: n.weights.clone(),
            })
            .collect();
        let mut clips: Vec<Clip> = Vec::new();
        let mut warnings = Vec::new();
        for animation in &scene.animations {
            match clip_from_gltf(animation, scene.nodes.len()) {
                Ok(clip) if clips.iter().any(|c| c.name() == clip.name()) => warnings.push(
                    format!("duplicate animation name '{}' ignored", clip.name()),
                ),
                Ok(clip) => clips.push(clip),
                Err(e) => warnings.push(format!("animation '{}' skipped: {e}", animation.name)),
            }
        }
        // Default root-motion node: the shallowest node with a translation channel.
        let depth = |mut n: usize| {
            let mut d = 0usize;
            while let Some(p) = scene.nodes.get(n).and_then(|node| node.parent) {
                d += 1;
                n = p;
                if d > scene.nodes.len() {
                    break;
                }
            }
            d
        };
        let root_motion_node = clips
            .iter()
            .flat_map(|c| c.channels())
            .filter(|c| c.property() == Property::Translation)
            .map(|c| (depth(c.target()), c.target()))
            .min()
            .map(|(_, node)| node);
        Self {
            clips,
            rest,
            node_names: scene.nodes.iter().map(|n| n.name.clone()).collect(),
            root_motion_node,
            warnings,
        }
    }

    /// The valid clips.
    #[must_use]
    pub fn clips(&self) -> &[Clip] {
        &self.clips
    }

    /// Index of the clip named `name`.
    #[must_use]
    pub fn clip_index(&self, name: &str) -> Option<usize> {
        self.clips.iter().position(|c| c.name() == name)
    }

    /// Clip names in asset order.
    #[must_use]
    pub fn clip_names(&self) -> Vec<String> {
        self.clips.iter().map(|c| c.name().to_owned()).collect()
    }

    /// Rest pose of every node.
    #[must_use]
    pub fn rest(&self) -> &[RestPose] {
        &self.rest
    }

    /// Number of nodes of the asset.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.rest.len()
    }

    /// Node names in asset order.
    #[must_use]
    pub fn node_names(&self) -> &[String] {
        &self.node_names
    }

    /// The node root motion is taken from when the animator does not choose one.
    #[must_use]
    pub fn default_root_motion_node(&self) -> Option<usize> {
        self.root_motion_node
    }

    /// Problems found while building the library.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    fn unknown_clip(&self, name: &str) -> String {
        let names = self.clip_names();
        if names.is_empty() {
            format!("unknown animation clip `{name}` (the model has no clips)")
        } else {
            format!(
                "unknown animation clip `{name}` (available: {})",
                names.join(", ")
            )
        }
    }
}

/// Converts one imported glTF animation into a validated [`Clip`] for a model with
/// `node_count` nodes.
pub fn clip_from_gltf(animation: &GltfAnimation, node_count: usize) -> Result<Clip, ClipError> {
    let mut channels = Vec::with_capacity(animation.channels.len());
    for c in &animation.channels {
        let interpolation = match c.interpolation {
            GltfInterpolation::Step => Interpolation::Step,
            GltfInterpolation::Linear => Interpolation::Linear,
            GltfInterpolation::CubicSpline => Interpolation::CubicSpline,
        };
        let (property, width) = match c.path {
            GltfAnimationPath::Translation => (Property::Translation, 3),
            GltfAnimationPath::Rotation => (Property::Rotation, 4),
            GltfAnimationPath::Scale => (Property::Scale, 3),
            GltfAnimationPath::Weights => {
                if c.times.is_empty() {
                    return Err(ClipError::EmptyChannel(c.node));
                }
                let per_key = c.times.len() * interpolation.elements_per_key();
                if c.values.is_empty() || !c.values.len().is_multiple_of(per_key) {
                    return Err(ClipError::ValueCount {
                        node: c.node,
                        got: c.values.len(),
                        expected: per_key,
                    });
                }
                (Property::Weights, c.values.len() / per_key)
            }
        };
        channels.push(Channel::new(
            c.node,
            property,
            interpolation,
            c.times.clone(),
            c.values.clone(),
            width,
        )?);
    }
    Clip::new(animation.name.clone(), channels, node_count)
}

/// Loads the clip library of a glTF/GLB asset (CPU only).
pub fn load_library(assets: &dyn AssetSource, path: &str) -> Result<ClipLibrary, String> {
    let bytes = assets.read(path).map_err(|e| format!("{path}: {e}"))?;
    let loader = |uri: &str| -> Option<Vec<u8>> {
        let p = resolve_relative(path, uri).ok()?;
        assets.read(&p).ok()
    };
    let scene = parse_gltf_with_options(
        &bytes,
        &loader,
        ParseOptions {
            decode_textures: false,
        },
    )
    .map_err(|e| format!("{path}: {e}"))?;
    Ok(ClipLibrary::from_scene(&scene))
}

/// The pose of one clip at `time` (clamped to the clip), for previews. Only animated
/// properties are included.
#[must_use]
pub fn sample_clip_pose(library: &ClipLibrary, clip: usize, time: f32) -> Pose {
    let mut player = AnimationPlayer::new();
    if let (Some(layer), Some(c)) = (player.layer_mut(0), library.clips.get(clip)) {
        layer.play(clip, false, 1.0);
        if let Some(p) = layer.current_mut() {
            p.time = wrap_time(time, c.duration(), false);
        }
    }
    evaluate(
        &player,
        &library.clips,
        &library.rest,
        EvalOptions::default(),
    )
}

/// The rest pose of every node (translation, rotation, scale and default morph weights).
#[must_use]
pub fn rest_pose(library: &ClipLibrary) -> Pose {
    library
        .rest
        .iter()
        .enumerate()
        .map(|(i, r)| {
            (
                i,
                NodePose {
                    translation: Some(r.translation),
                    rotation: Some(r.rotation),
                    scale: Some(r.scale),
                    weights: (!r.weights.is_empty()).then(|| r.weights.clone()),
                },
            )
        })
        .collect()
}

/// Writes a pose into the entities bound to its nodes (`nodes[i]` animates node `i`). Nodes
/// without a live entity are skipped. Returns the number of entities written.
pub fn apply_pose(world: &mut World, nodes: &[EntityId], pose: &Pose) -> usize {
    let mut written = 0;
    for (node, p) in pose {
        let Some(&id) = nodes.get(*node) else {
            continue;
        };
        if !id.is_valid() || !world.contains(id) {
            continue;
        }
        if p.translation.is_some() || p.rotation.is_some() || p.scale.is_some() {
            let mut t = world.get::<Transform>(id).map(|t| *t).unwrap_or_default();
            if let Some(v) = p.translation.filter(|v| v.is_finite()) {
                t.translation = v;
            }
            if let Some(q) = p.rotation.filter(|q| q.is_finite()) {
                t.rotation = q;
            }
            if let Some(s) = p.scale.filter(|s| s.is_finite()) {
                t.scale = s;
            }
            if let Some(mut current) = world.get_mut::<Transform>(id) {
                *current = t;
            } else {
                let _ = world.insert(id, t);
            }
        }
        if let Some(w) = &p.weights {
            let w: Vec<f32> = w
                .iter()
                .map(|v| if v.is_finite() { *v } else { 0.0 })
                .collect();
            if let Some(mut current) = world.get_mut::<MorphWeights>(id) {
                current.0 = w;
            } else {
                let _ = world.insert(id, MorphWeights(w));
            }
        }
        written += 1;
    }
    written
}

/// The running state of one animator.
#[derive(Debug)]
pub(crate) struct AnimatorRuntime {
    source: String,
    pub(crate) library: Arc<ClipLibrary>,
    pub(crate) player: AnimationPlayer,
}

/// Clip libraries and the players of every animator of a running game.
#[derive(Debug, Default)]
pub struct Animations {
    /// Loaded libraries by asset path (`None` after a load error, reported once).
    libraries: HashMap<String, Option<Arc<ClipLibrary>>>,
    players: BTreeMap<EntityId, AnimatorRuntime>,
}

impl Animations {
    /// The library of `path`, loaded (and its problems logged) on first use.
    pub fn library(
        &mut self,
        assets: &dyn AssetSource,
        path: &str,
        log: &mut EngineLog,
    ) -> Option<Arc<ClipLibrary>> {
        if let Some(entry) = self.libraries.get(path) {
            return entry.clone();
        }
        let entry = match load_library(assets, path) {
            Ok(lib) => {
                for w in lib.warnings() {
                    log.warn(LOG_SOURCE, format!("{path}: {w}"));
                }
                Some(Arc::new(lib))
            }
            Err(e) => {
                log.error(LOG_SOURCE, e);
                None
            }
        };
        self.libraries.insert(path.to_owned(), entry.clone());
        entry
    }

    /// The player of an animator, if it has started.
    #[must_use]
    pub fn player(&self, id: EntityId) -> Option<&AnimationPlayer> {
        self.players.get(&id).map(|r| &r.player)
    }

    /// Forgets every player (scene change). Libraries stay cached.
    pub fn clear_players(&mut self) {
        self.players.clear();
    }

    /// Number of running animators.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.players.len()
    }
}

fn sanitize_speed(speed: f32) -> f32 {
    if speed.is_finite() {
        speed.clamp(-MAX_SPEED, MAX_SPEED)
    } else {
        1.0
    }
}

/// The `Animator` of a live entity.
fn animator_of(state: &GameState, id: EntityId) -> Result<Animator, String> {
    if !state.world.contains(id) {
        return Err(format!("entity {id} does not exist"));
    }
    state
        .world
        .get::<Animator>(id)
        .map(|a| (*a).clone())
        .ok_or_else(|| format!("entity {id} has no animator"))
}

/// Makes sure the animator of `id` has a runtime (loading its library and applying autoplay
/// when it is created or its source changed). Fails when the entity has no animator, no
/// source or the source cannot be loaded.
pub(crate) fn ensure_runtime(state: &mut GameState, id: EntityId) -> Result<Animator, String> {
    let animator = animator_of(state, id)?;
    if animator.source.is_empty() {
        state.animation.players.remove(&id);
        return Err(format!("entity {id}'s animator has no source model"));
    }
    if state
        .animation
        .players
        .get(&id)
        .is_some_and(|r| r.source == animator.source)
    {
        return Ok(animator);
    }
    let library = state
        .animation
        .library(state.assets.as_ref(), &animator.source, &mut state.log)
        .ok_or_else(|| format!("animation source `{}` could not be loaded", animator.source))?;
    let mut player = AnimationPlayer::new();
    if !animator.autoplay.is_empty() {
        match library.clip_index(&animator.autoplay) {
            Some(clip) => {
                if let Some(layer) = player.layer_mut(0) {
                    layer.play(clip, animator.looping, 1.0);
                }
            }
            None => {
                state.log.warn(
                    LOG_SOURCE,
                    format!(
                        "entity {id}: autoplay {}",
                        library.unknown_clip(&animator.autoplay)
                    ),
                );
            }
        }
    }
    state.animation.players.insert(
        id,
        AnimatorRuntime {
            source: animator.source.clone(),
            library,
            player,
        },
    );
    Ok(animator)
}

/// Runs `f` on the runtime of `id` (created on demand).
pub(crate) fn with_runtime<T>(
    state: &mut GameState,
    id: EntityId,
    f: impl FnOnce(&mut AnimatorRuntime, &Animator) -> Result<T, String>,
) -> Result<T, String> {
    let animator = ensure_runtime(state, id)?;
    let runtime = state
        .animation
        .players
        .get_mut(&id)
        .ok_or_else(|| format!("entity {id} has no animation runtime"))?;
    f(runtime, &animator)
}

/// Resolves a clip name of the runtime's library.
pub(crate) fn clip_index(runtime: &AnimatorRuntime, name: &str) -> Result<usize, String> {
    runtime
        .library
        .clip_index(name)
        .ok_or_else(|| runtime.library.unknown_clip(name))
}

/// Advances every animator by `dt` seconds, applies root motion and poses, and returns the
/// animation events crossed this frame as `(entity, event name)` in a deterministic order.
pub fn update(state: &mut GameState, dt: f64) -> Vec<(EntityId, String)> {
    let mut ids: Vec<EntityId> = state
        .world
        .ecs()
        .query::<(&Uid, &Animator)>()
        .iter()
        .map(|(u, _)| u.0)
        .collect();
    ids.sort_unstable();
    // Animators that were removed (or whose entity died) lose their state.
    state
        .animation
        .players
        .retain(|id, _| ids.binary_search(id).is_ok());
    let dt = if dt.is_finite() { dt as f32 } else { 0.0 };
    let mut fired = Vec::new();
    for id in ids {
        if !state.is_alive(id) {
            continue;
        }
        let animator = match ensure_runtime(state, id) {
            Ok(a) => a,
            // No source or a broken asset (already reported once): nothing to play.
            Err(_) => continue,
        };
        let Some(mut runtime) = state.animation.players.remove(&id) else {
            continue;
        };
        step_animator(state, id, &animator, &mut runtime, dt, &mut fired);
        state.animation.players.insert(id, runtime);
    }
    fired
}

fn step_animator(
    state: &mut GameState,
    id: EntityId,
    animator: &Animator,
    runtime: &mut AnimatorRuntime,
    dt: f32,
    fired: &mut Vec<(EntityId, String)>,
) {
    let library = runtime.library.clone();
    let clips = library.clips();
    runtime
        .player
        .advance(dt * sanitize_speed(animator.speed), clips);

    // Events of each layer's current clip.
    if !animator.events.is_empty() {
        for layer in runtime.player.layers() {
            let Some(playback) = layer.current() else {
                continue;
            };
            let Some(clip) = clips.get(playback.clip) else {
                continue;
            };
            let markers: Vec<EventMarker> = animator
                .events
                .iter()
                .filter(|e| e.clip == clip.name())
                .map(|e| EventMarker {
                    time: e.time,
                    name: e.name.clone(),
                })
                .collect();
            if markers.is_empty() {
                continue;
            }
            let mut crossed = Vec::new();
            let complete = crossed_events(
                &markers,
                playback.prev_time,
                playback.last_delta,
                clip.duration(),
                playback.looping,
                &mut crossed,
            );
            if !complete {
                state.log.warn(
                    LOG_SOURCE,
                    format!(
                        "entity {id}: too many animation events in one frame; the rest were dropped"
                    ),
                );
            }
            fired.extend(crossed.into_iter().map(|i| (id, markers[i].name.clone())));
        }
    }

    let root = animator
        .root_motion
        .then(|| animator.root_node.or(library.default_root_motion_node()))
        .flatten()
        .filter(|&n| n < library.node_count());
    if let Some(node) = root {
        let delta = root_motion_delta(&runtime.player, clips, node);
        if delta != Vec3::ZERO && delta.is_finite() {
            apply_root_motion(&mut state.world, id, animator, node, delta);
        }
    }
    let pose = evaluate(
        &runtime.player,
        clips,
        library.rest(),
        EvalOptions {
            root_motion_node: root,
        },
    );
    apply_pose(&mut state.world, &animator.nodes, &pose);
}

/// Moves the animator entity by a root-motion displacement given in the root node's parent
/// space.
fn apply_root_motion(
    world: &mut World,
    id: EntityId,
    animator: &Animator,
    node: usize,
    delta: Vec3,
) {
    let node_entity = animator
        .nodes
        .get(node)
        .copied()
        .filter(|e| e.is_valid() && world.contains(*e));
    let parent_space = node_entity
        .and_then(|e| world.parent(e))
        .map(|p| world.compute_global_transform(p).0)
        .unwrap_or_default();
    let world_delta = parent_space.transform_vector3(delta);
    let local = match world.parent(id) {
        Some(p) => {
            let parent = world.compute_global_transform(p).0;
            if parent.matrix3.determinant().abs() < 1e-12 {
                return;
            }
            parent.inverse().transform_vector3(world_delta)
        }
        None => world_delta,
    };
    if !local.is_finite() {
        return;
    }
    if let Some(mut t) = world.get_mut::<Transform>(id) {
        t.translation += local;
    }
}

/// Plays `clip` on the base layer of `id`'s animator at `time` (wrapped or clamped like the
/// clip plays) and applies the pose immediately, without firing events. Global transforms are
/// refreshed.
pub fn seek(state: &mut GameState, id: EntityId, clip: &str, time: f32) -> Result<(), String> {
    if !time.is_finite() {
        return Err(format!("time must be finite, got {time}"));
    }
    let (pose, nodes) = with_runtime(state, id, |runtime, animator| {
        let index = clip_index(runtime, clip)?;
        let library = runtime.library.clone();
        let duration = library.clips()[index].duration();
        let layer = runtime
            .player
            .layer_mut(0)
            .ok_or_else(|| "no base layer".to_string())?;
        if layer.current().is_none_or(|p| p.clip != index) || layer.is_fading() {
            layer.play(index, animator.looping, 1.0);
        }
        if let Some(p) = layer.current_mut() {
            p.time = wrap_time(time, duration, p.looping);
            p.prev_time = p.time;
            p.last_delta = 0.0;
        }
        let pose = evaluate(
            &runtime.player,
            library.clips(),
            library.rest(),
            EvalOptions::default(),
        );
        Ok((pose, animator.nodes.clone()))
    })?;
    apply_pose(&mut state.world, &nodes, &pose);
    state.world.update_global_transforms();
    Ok(())
}

/// A clip being played, as reported by [`snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PlaybackSnapshot {
    /// Clip name.
    pub clip: String,
    /// Current time in seconds.
    pub time: f32,
    /// Clip length in seconds.
    pub duration: f32,
    /// Clip speed (the animator speed multiplies it).
    pub speed: f32,
    /// Looping?
    pub looping: bool,
    /// Weight within the layer.
    pub weight: f32,
    /// A non-looping clip that reached its end.
    pub finished: bool,
}

/// One layer, as reported by [`snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LayerSnapshot {
    /// Layer index (0 is the base layer).
    pub index: usize,
    /// Layer weight.
    pub weight: f32,
    /// `"override"` or `"additive"`.
    pub mode: &'static str,
    /// A crossfade is running.
    pub fading: bool,
    /// Playbacks: the clips fading out, then the current one (last).
    pub clips: Vec<PlaybackSnapshot>,
}

/// The playback state of an animator.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AnimatorSnapshot {
    /// Source asset.
    pub source: String,
    /// Animator speed.
    pub speed: f32,
    /// Any layer plays an unfinished clip.
    pub playing: bool,
    /// Layers, bottom first.
    pub layers: Vec<LayerSnapshot>,
}

/// The playback state of `id`'s animator, `None` when it has none or has not started.
#[must_use]
pub fn snapshot(state: &GameState, id: EntityId) -> Option<AnimatorSnapshot> {
    let animator = state.world.get::<Animator>(id).map(|a| (*a).clone())?;
    let runtime = state.animation.players.get(&id)?;
    let clips = runtime.library.clips();
    let layers = runtime
        .player
        .layers()
        .iter()
        .enumerate()
        .map(|(index, layer)| LayerSnapshot {
            index,
            weight: layer.weight(),
            mode: layer.mode().name(),
            fading: layer.is_fading(),
            clips: layer
                .playbacks()
                .filter_map(|p| {
                    let clip = clips.get(p.clip)?;
                    Some(PlaybackSnapshot {
                        clip: clip.name().to_owned(),
                        time: p.time,
                        duration: clip.duration(),
                        speed: p.speed,
                        looping: p.looping,
                        weight: p.weight,
                        finished: p.finished(clip.duration()),
                    })
                })
                .collect(),
        })
        .collect();
    Some(AnimatorSnapshot {
        source: runtime.source.clone(),
        speed: animator.speed,
        playing: runtime.player.is_playing(clips),
        layers,
    })
}

/// Parses a layer blend mode name for scripts and RPC.
pub fn blend_mode(additive: bool) -> BlendMode {
    if additive {
        BlendMode::Additive
    } else {
        BlendMode::Override
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::glam::Quat;
    use ember_renderer::gltf_import::{GltfChannel, parse_gltf};

    fn arm_library() -> ClipLibrary {
        let glb = ember_renderer::samples::rigged_arm_glb().unwrap();
        ClipLibrary::from_scene(&parse_gltf(&glb, &|_| None).unwrap())
    }

    #[test]
    fn library_holds_every_valid_clip() {
        let lib = arm_library();
        assert_eq!(lib.clip_names(), ["wave", "bend", "walk"]);
        assert!(lib.warnings().is_empty(), "{:?}", lib.warnings());
        assert_eq!(lib.node_count(), 5);
        assert_eq!(lib.node_names()[4], "Arm");
        assert_eq!(lib.clips()[0].duration(), 2.0);
        // Bone0 (node 2) is the only translated node.
        assert_eq!(lib.default_root_motion_node(), Some(2));
        assert!(lib.unknown_clip("x").contains("wave, bend, walk"));
    }

    #[test]
    fn invalid_animations_are_errors_or_skipped() {
        let channel = |node, times: Vec<f32>, values: Vec<f32>| GltfChannel {
            node,
            path: GltfAnimationPath::Translation,
            interpolation: GltfInterpolation::Linear,
            times,
            values,
        };
        let anim = |channels| GltfAnimation {
            name: "bad".into(),
            channels,
        };
        assert!(matches!(
            clip_from_gltf(&anim(vec![]), 3),
            Err(ClipError::NoChannels(_))
        ));
        assert!(matches!(
            clip_from_gltf(&anim(vec![channel(0, vec![0.0], vec![1.0, 2.0, 3.0])]), 3),
            Err(ClipError::ZeroLength(_))
        ));
        assert!(matches!(
            clip_from_gltf(&anim(vec![channel(9, vec![0.0, 1.0], vec![0.0; 6])]), 3),
            Err(ClipError::MissingNode { node: 9, .. })
        ));
        assert!(matches!(
            clip_from_gltf(&anim(vec![channel(0, vec![], vec![])]), 3),
            Err(ClipError::EmptyChannel(0))
        ));
        let weights = GltfChannel {
            path: GltfAnimationPath::Weights,
            ..channel(0, vec![0.0, 1.0], vec![0.0; 3])
        };
        assert!(matches!(
            clip_from_gltf(&anim(vec![weights]), 3),
            Err(ClipError::ValueCount { .. })
        ));
        // A scene with one good and one bad animation keeps the good one.
        let mut scene = parse_gltf(&ember_renderer::samples::rigged_arm_glb().unwrap(), &|_| {
            None
        })
        .unwrap();
        scene
            .animations
            .push(anim(vec![channel(99, vec![0.0, 1.0], vec![0.0; 6])]));
        scene.animations.push(scene.animations[0].clone());
        let lib = ClipLibrary::from_scene(&scene);
        assert_eq!(lib.clips().len(), 3);
        assert_eq!(lib.warnings().len(), 2, "{:?}", lib.warnings());
    }

    #[test]
    fn previews_and_rest_poses() {
        let lib = arm_library();
        let wave = lib.clip_index("wave").unwrap();
        let pose = sample_clip_pose(&lib, wave, 1.0);
        let r = pose[&1].rotation.unwrap();
        let expected = Quat::from_rotation_z(45f32.to_radians());
        assert!(r.dot(expected).abs() > 0.9999);
        // Out-of-range times clamp to the clip.
        assert_eq!(
            sample_clip_pose(&lib, wave, 99.0),
            sample_clip_pose(&lib, wave, 2.0)
        );
        assert!(sample_clip_pose(&lib, 42, 0.0).is_empty());
        let rest = rest_pose(&lib);
        assert_eq!(rest.len(), 5);
        assert_eq!(rest[&1].translation, Some(Vec3::Y));
        assert!(rest[&1].weights.is_none());

        // Applying writes only bound, live entities.
        let mut world = World::new();
        let a = world.spawn();
        let gone = world.spawn();
        world.despawn(gone).unwrap();
        let nodes = vec![EntityId::INVALID, a, gone];
        assert_eq!(apply_pose(&mut world, &nodes, &pose), 1);
        let t = *world.get::<Transform>(a).unwrap();
        assert!(t.rotation.dot(expected).abs() > 0.9999);
    }
}
