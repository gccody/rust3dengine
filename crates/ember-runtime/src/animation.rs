//! The animation system: binds [`Animator`] components to clip libraries and plays them.
//!
//! Clips are imported from the animator's glTF `source` once per asset ([`ClipLibrary`], CPU
//! only: textures are not decoded) and shared by every animator using it. Each animator gets
//! an [`AnimationPlayer`] that lives in the running game, not in the component, so scripts and
//! RPC clients can drive it while scenes stay clean.
//!
//! [`update`] runs once per frame after the scripts' `on_update` and before `on_late_update`
//! and the global transform refresh (see `Simulation::frame`): it advances the players by the
//! frame's `dt` (deterministic under fixed stepping), collects the animation events crossed,
//! computes (and unless manual, applies) root motion and writes the blended pose into the
//! bound entities' `Transform`s and [`MorphWeights`]. Entities are visited in ascending id
//! order and poses are applied in node order, so a run is reproducible. Bound entities that
//! were destroyed are skipped, never touched.
//!
//! When a runtime is created its node bindings are checked against the asset (node count
//! and entity names): a re-exported model whose hierarchy changed is reported in the engine
//! log and rebound by node name where possible, and the skins under it are rebound too.
//!
//! Crowds are sampled in parallel: from 64 playing animators, advancing the players, finding
//! the crossed event markers and evaluating the poses (everything that needs only an
//! animator's own state and its shared library) runs on rayon's thread pool, and only
//! writing the results into the world stays sequential, in ascending entity order, so the
//! outcome is bit-identical to a serial update.
//!
//! Writing the poses goes through one [`ComponentWriter`] per frame, and each runtime keeps
//! its bones' ECS handles between frames, so a bone costs one checked write instead of an id
//! lookup and a component lookup (5000 foxes, 120,000 bones: 7.5 ms down to 2.2 ms).
//!
//! A crowd's frame is bound by memory traffic (5000 foxes touch more per-character state than
//! the processor's caches hold), so the steady state avoids reading what did not change:
//! scheduling compares an animator's source and events with its runtime's only after the
//! world's [`World::edit_epoch`] of animators moved; a runtime lists the bones its pose moves
//! only when the set of animated nodes changed (`node_masks`); and the sequential passes
//! after sampling visit only the runtimes with events, root motion or morph weights.
//!
//! The per-frame path allocates at most twice once warmed up, however many animators play:
//! each runtime keeps its pose buffer, its sorted event markers per clip, its bindings and
//! their handles, and only the pose writer, the list of runtimes handed to the thread pool
//! (crowds only) and animation events (their names) allocate.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ember_animation::{
    AnimationPlayer, BLEND_SPACE_BASE, BlendMode, Channel, Clip, ClipError, EvalOptions,
    EventMarker, Interpolation, NodeSlot, Pose, PoseBuffer, PoseScratch, Property, RestPose,
    crossed_ordered, evaluate, evaluate_with, marker_order, root_motion_delta_up,
    root_motion_yaw_delta, wrap_time,
};
use ember_core::anim_graph::{AnimGraph, parse_graph};
use ember_core::assets::AssetSource;
use ember_core::glam::{Affine3A, Quat, Vec3};
use ember_core::{
    AnimationEvent, Animator, ComponentWriter, EntityId, HandleCache, MorphWeights, Skin,
    Transform, World, WriteTargets, profiler, world::Uid,
};
use ember_renderer::gltf_import::{GltfAnimation, GltfAnimationPath, GltfInterpolation, GltfScene};
use serde::Serialize;

use crate::anim_graph::{CompiledGraph, GraphRuntime, GraphSnapshot};
use crate::log::EngineLog;
use crate::state::GameState;

/// Source name used for animation messages in the engine log.
const LOG_SOURCE: &str = "animation";
/// Playback speeds are clamped to `[-MAX_SPEED, MAX_SPEED]`.
pub const MAX_SPEED: f32 = 100.0;

/// The clips, rest pose, hierarchy and skins of one glTF asset.
#[derive(Debug)]
pub struct ClipLibrary {
    clips: Vec<Clip>,
    rest: Vec<RestPose>,
    node_names: Vec<String>,
    node_parents: Vec<Option<usize>>,
    /// Joint node indices of every skin.
    skins: Vec<Vec<usize>>,
    /// The (valid) skin of each node's mesh.
    node_skins: Vec<Option<usize>>,
    root_motion_node: Option<usize>,
    warnings: Vec<String>,
    /// Per node, the world's up direction in its parent's rest space (+Y unless a node
    /// above it is turned, as in Z-up exports): the vertical of its root motion.
    up: Vec<Vec3>,
    /// Per clip, the model it was retargeted from (`None`: the model's own clip).
    clip_origins: Vec<Option<String>>,
    /// The models whose clips were retargeted into the library (see
    /// [`ember_core::import_settings::AnimationSource`]), for cache invalidation.
    source_models: Vec<String>,
}

/// The shallowest node a translation channel of `clips` animates: the default root-motion
/// node.
fn default_root_node(clips: &[Clip], parents: &[Option<usize>]) -> Option<usize> {
    let depth = |mut n: usize| {
        let mut d = 0usize;
        while let Some(p) = parents.get(n).copied().flatten() {
            d += 1;
            n = p;
            if d > parents.len() {
                break;
            }
        }
        d
    };
    clips
        .iter()
        .flat_map(|c| c.channels())
        .filter(|c| c.property() == Property::Translation)
        .map(|c| (depth(c.target()), c.target()))
        .min()
        .map(|(_, node)| node)
}

impl ClipLibrary {
    /// Builds the library of an imported scene. Animations that fail validation (no
    /// channels, a channel targeting a missing node, malformed keyframes) are skipped and
    /// reported in [`Self::warnings`]; so are duplicate clip names and the import's own
    /// warnings (e.g. ignored skins).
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
        let mut warnings = scene.warnings.clone();
        for animation in &scene.animations {
            match clip_from_gltf(animation, scene.nodes.len()) {
                Ok(clip) if clips.iter().any(|c| c.name() == clip.name()) => warnings.push(
                    format!("duplicate animation name '{}' ignored", clip.name()),
                ),
                Ok(clip) => clips.push(clip),
                Err(e) => warnings.push(format!("animation '{}' skipped: {e}", animation.name)),
            }
        }
        let node_parents: Vec<Option<usize>> = scene.nodes.iter().map(|n| n.parent).collect();
        // Default root-motion node: the shallowest node with a translation channel.
        let root_motion_node = default_root_node(&clips, &node_parents);
        let up = (0..rest.len())
            .map(|n| {
                // The parent's world rest rotation, from the root down.
                let mut rotation = Quat::IDENTITY;
                let mut cursor = node_parents[n];
                let mut guard = 0usize;
                while let Some(p) = cursor.filter(|p| *p < rest.len()) {
                    rotation = rest[p].rotation * rotation;
                    cursor = node_parents[p];
                    guard += 1;
                    if guard > rest.len() {
                        break;
                    }
                }
                let up = rotation.inverse() * Vec3::Y;
                // Snapped to +Y when it is (nearly) +Y, so ordinary rigs keep the exact path.
                if up.is_finite() && up.y < 1.0 - 1e-6 {
                    up.normalize()
                } else {
                    Vec3::Y
                }
            })
            .collect();
        Self {
            up,
            clip_origins: vec![None; clips.len()],
            source_models: Vec::new(),
            clips,
            rest,
            node_names: scene.nodes.iter().map(|n| n.name.clone()).collect(),
            node_skins: scene.nodes.iter().map(|n| n.skin).collect(),
            node_parents,
            skins: scene.skins.iter().map(|s| s.joints.clone()).collect(),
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

    /// Each node's parent in asset order (`None` for scene roots).
    #[must_use]
    pub fn node_parents(&self) -> &[Option<usize>] {
        &self.node_parents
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

    /// The model clip `clip` was retargeted from (`None` for the model's own clips).
    #[must_use]
    pub fn clip_origin(&self, clip: usize) -> Option<&str> {
        self.clip_origins.get(clip)?.as_deref()
    }

    /// The models whose clips were retargeted into this library.
    #[must_use]
    pub fn source_models(&self) -> &[String] {
        &self.source_models
    }

    /// Which nodes are skin joints (all `false` without skins).
    fn bone_flags(&self) -> Vec<bool> {
        let mut bones = vec![false; self.node_count()];
        for &j in self.skins.iter().flatten() {
            if let Some(b) = bones.get_mut(j) {
                *b = true;
            }
        }
        bones
    }

    /// Adds the clips of `source` (another model's library, `model` its path) retargeted
    /// onto this library's skeleton (see [`ember_animation::retarget`]). Problems (no
    /// matching bones, a clip name this library has, a clip `source` lacks) are recorded in
    /// [`Self::warnings`].
    pub fn add_retargeted(
        &mut self,
        source: &ClipLibrary,
        model: &str,
        settings: &ember_core::import_settings::AnimationSource,
    ) {
        let s_bones = source.bone_flags();
        let t_bones = self.bone_flags();
        let src = ember_animation::Skeleton {
            names: &source.node_names,
            parents: &source.node_parents,
            rest: &source.rest,
            bones: &s_bones,
        };
        let tgt = ember_animation::Skeleton {
            names: &self.node_names,
            parents: &self.node_parents,
            rest: &self.rest,
            bones: &t_bones,
        };
        let map = ember_animation::match_bones(&src, &tgt, &settings.bone_map);
        let mut warnings: Vec<String> = map
            .warnings
            .iter()
            .map(|w| format!("animations from {model}: {w}"))
            .collect();
        let mut added = Vec::new();
        if map.matched() == 0 {
            warnings.push(format!(
                "animations from {model}: no bone matches this model's (map them in the import settings)"
            ));
        } else {
            for name in &settings.clips {
                if source.clip_index(name).is_none() {
                    warnings.push(format!("animations from {model}: it has no clip `{name}`"));
                }
            }
            for clip in &source.clips {
                if !settings.clips.is_empty() && !settings.clips.iter().any(|c| c == clip.name()) {
                    continue;
                }
                if self.clip_index(clip.name()).is_some()
                    || added.iter().any(|c: &Clip| c.name() == clip.name())
                {
                    warnings.push(format!(
                        "animations from {model}: clip `{}` skipped (the model has one of that name)",
                        clip.name()
                    ));
                    continue;
                }
                match ember_animation::retarget_clip(
                    clip,
                    &src,
                    &tgt,
                    &map,
                    source.root_motion_node,
                ) {
                    Ok(Some(c)) => added.push(c),
                    Ok(None) => warnings.push(format!(
                        "animations from {model}: clip `{}` moves no matched bone",
                        clip.name()
                    )),
                    Err(e) => warnings.push(format!(
                        "animations from {model}: clip `{}` skipped: {e}",
                        clip.name()
                    )),
                }
            }
        }
        self.clip_origins
            .extend(std::iter::repeat_n(Some(model.to_string()), added.len()));
        self.clips.extend(added);
        if self.root_motion_node.is_none() {
            self.root_motion_node = default_root_node(&self.clips, &self.node_parents);
        }
        if !self.source_models.iter().any(|m| m == model) {
            self.source_models.push(model.to_string());
        }
        self.warnings.extend(warnings);
    }

    /// A bone mask covering the subtrees of the nodes named in `roots` (comma separated;
    /// empty: `None`, no mask). Fails on unknown names.
    pub fn subtree_mask(&self, roots: &str) -> Result<Option<Vec<bool>>, String> {
        let mut root_nodes = Vec::new();
        for name in roots.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            let node = self
                .node_names
                .iter()
                .position(|n| n == name)
                .ok_or_else(|| format!("unknown node `{name}` in layer mask"))?;
            root_nodes.push(node);
        }
        if root_nodes.is_empty() {
            return Ok(None);
        }
        let mask = (0..self.node_count())
            .map(|mut n| {
                for _ in 0..=self.node_count() {
                    if root_nodes.contains(&n) {
                        return true;
                    }
                    match self.node_parents.get(n).copied().flatten() {
                        Some(p) => n = p,
                        None => return false,
                    }
                }
                false
            })
            .collect();
        Ok(Some(mask))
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
    // Parsed with the model's import settings: generated level-of-detail nodes are part of
    // the node list, so clip node indices match the instantiated model's.
    let parsed =
        crate::asset_import::parse_model(assets, path, crate::asset_import::ModelDetail::Layout)?;
    let mut library = ClipLibrary::from_scene(&parsed.scene);
    let (settings, _) = crate::asset_import::model_settings(assets, path);
    for source in &settings.animation_sources {
        match load_animation_source(assets, path, &source.model) {
            Ok(from) => library.add_retargeted(&from, &source.model, source),
            Err(e) => library.warnings.push(e),
        }
    }
    Ok(library)
}

/// The clips of `source.model` retargeted onto the model `path` with `source`'s bone map and
/// clip choice, and nothing else: the model's own clips and the animation sources in its
/// saved import settings are left out, so a retarget being set up can be previewed and
/// baked before it is saved. The library has the model's nodes (names, parents, rest pose);
/// problems are in [`ClipLibrary::warnings`].
///
/// # Errors
/// Either model cannot be loaded, or `source` is `path` itself.
pub fn retargeted_library(
    assets: &dyn AssetSource,
    path: &str,
    source: &ember_core::import_settings::AnimationSource,
) -> Result<ClipLibrary, String> {
    let parsed =
        crate::asset_import::parse_model(assets, path, crate::asset_import::ModelDetail::Layout)?;
    let mut library = ClipLibrary::from_scene(&parsed.scene);
    library.clips.clear();
    library.clip_origins.clear();
    library.root_motion_node = None;
    let from = load_animation_source(assets, path, &source.model)?;
    library.add_retargeted(&from, &source.model, source);
    Ok(library)
}

/// The library of the model `model` that `path` borrows animations from: only its own
/// clips (the sources of a source are not followed, so borrowing can never loop).
fn load_animation_source(
    assets: &dyn AssetSource,
    path: &str,
    model: &str,
) -> Result<ClipLibrary, String> {
    if model == path {
        return Err(format!(
            "animations from {model}: a model cannot borrow its own"
        ));
    }
    let parsed =
        crate::asset_import::parse_model(assets, model, crate::asset_import::ModelDetail::Layout)
            .map_err(|e| format!("animations from {model}: {e}"))?;
    Ok(ClipLibrary::from_scene(&parsed.scene))
}

/// How the bones of a model match those of a model it borrows animations from (for the
/// editor's bone map): per bone of the model, the source bone driving it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RetargetReport {
    /// The model's bones (skin joints; every node without skins) with their source bone.
    pub bones: Vec<(String, Option<String>)>,
    /// The source model's bones, for picking a match.
    pub source_bones: Vec<String>,
    /// The source model's clips.
    pub clips: Vec<String>,
    /// Problems with the map.
    pub warnings: Vec<String>,
}

/// The bone matching of `source` onto the model `path` (see [`RetargetReport`]).
///
/// # Errors
/// Either model cannot be loaded, or `source` is `path` itself.
pub fn retarget_report(
    assets: &dyn AssetSource,
    path: &str,
    source: &ember_core::import_settings::AnimationSource,
) -> Result<RetargetReport, String> {
    let parsed =
        crate::asset_import::parse_model(assets, path, crate::asset_import::ModelDetail::Layout)?;
    let target = ClipLibrary::from_scene(&parsed.scene);
    let from = load_animation_source(assets, path, &source.model)?;
    let (s_bones, t_bones) = (from.bone_flags(), target.bone_flags());
    let map = ember_animation::match_bones(
        &ember_animation::Skeleton {
            names: &from.node_names,
            parents: &from.node_parents,
            rest: &from.rest,
            bones: &s_bones,
        },
        &ember_animation::Skeleton {
            names: &target.node_names,
            parents: &target.node_parents,
            rest: &target.rest,
            bones: &t_bones,
        },
        &source.bone_map,
    );
    let listed = |bones: &[bool], n: usize| bones.iter().all(|b| !b) || bones[n];
    Ok(RetargetReport {
        bones: (0..target.node_count())
            .filter(|&n| listed(&t_bones, n))
            .map(|n| {
                (
                    target.node_names[n].clone(),
                    map.targets[n].map(|s| from.node_names[s].clone()),
                )
            })
            .collect(),
        source_bones: (0..from.node_count())
            .filter(|&n| listed(&s_bones, n))
            .map(|n| from.node_names[n].clone())
            .collect(),
        clips: from.clip_names(),
        warnings: map.warnings,
    })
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
                ember_animation::NodePose {
                    translation: Some(r.translation),
                    rotation: Some(r.rotation),
                    scale: Some(r.scale),
                    weights: (!r.weights.is_empty()).then(|| r.weights.clone()),
                },
            )
        })
        .collect()
}

/// Writes one node's animated properties into its entity (in place, no allocation once the
/// entity has a `MorphWeights` of the right size). Entities that no longer exist are left
/// alone. This runs for every animated bone of every character each frame, so it borrows
/// through [`World::component_mut`]: one id lookup per component, no lock.
fn write_node(
    world: &mut World,
    id: EntityId,
    translation: Option<Vec3>,
    rotation: Option<Quat>,
    scale: Option<Vec3>,
    weights: Option<&[f32]>,
) {
    if translation.is_some() || rotation.is_some() || scale.is_some() {
        let update = |t: &mut Transform| set_trs(t, translation, rotation, scale);
        if let Some(current) = world.component_mut::<Transform>(id) {
            update(current);
        } else if world.contains(id) {
            let mut t = Transform::default();
            update(&mut t);
            let _ = world.insert(id, t);
        }
    }
    if let Some(w) = weights {
        let sanitize = |v: &f32| if v.is_finite() { *v } else { 0.0 };
        if let Some(current) = world.component_mut::<MorphWeights>(id) {
            current.0.clear();
            current.0.extend(w.iter().map(sanitize));
        } else if world.contains(id) {
            let _ = world.insert(id, MorphWeights(w.iter().map(sanitize).collect()));
        }
    }
}

/// Sets the given, finite parts of a local transform.
fn set_trs(
    t: &mut Transform,
    translation: Option<Vec3>,
    rotation: Option<Quat>,
    scale: Option<Vec3>,
) {
    if let Some(v) = translation.filter(|v| v.is_finite()) {
        t.translation = v;
    }
    if let Some(q) = rotation.filter(|q| q.is_finite()) {
        t.rotation = q;
    }
    if let Some(s) = scale.filter(|s| s.is_finite()) {
        t.scale = s;
    }
}

fn live(world: &World, id: EntityId) -> bool {
    id.is_valid() && world.contains(id)
}

/// The current world transform of `id` from the local transforms, without allocating
/// (accumulated from the entity up to its root). A parent cycle stops the walk.
fn world_affine(world: &World, id: EntityId) -> Affine3A {
    let local = |e: EntityId| {
        world
            .get::<Transform>(e)
            .map_or(Affine3A::IDENTITY, |t| t.to_affine())
    };
    let mut m = local(id);
    let mut cursor = world.parent(id);
    let mut guard = 0usize;
    while let Some(p) = cursor {
        guard += 1;
        if guard > world.len() {
            break;
        }
        m = local(p) * m;
        cursor = world.parent(p);
    }
    m
}

/// Writes a pose into the entities bound to its nodes (`nodes[i]` animates node `i`). Nodes
/// without a live entity are skipped. Returns the number of entities written.
pub fn apply_pose(world: &mut World, nodes: &[EntityId], pose: &Pose) -> usize {
    let mut written = 0;
    for (node, p) in pose {
        let Some(&id) = nodes.get(*node) else {
            continue;
        };
        if !live(world, id) {
            continue;
        }
        write_node(
            world,
            id,
            p.translation,
            p.rotation,
            p.scale,
            p.weights.as_deref(),
        );
        written += 1;
    }
    written
}

/// Writes an evaluated [`PoseBuffer`] into the bound entities.
fn apply_buffer(world: &mut World, nodes: &[EntityId], pose: &PoseBuffer) {
    for (node, (slot, &id)) in pose.nodes().iter().zip(nodes).enumerate() {
        // `write_node` skips entities that are gone.
        if !slot.is_animated() || !id.is_valid() {
            continue;
        }
        write_node(
            world,
            id,
            slot.translation(),
            slot.rotation(),
            slot.scale(),
            pose.weights(node),
        );
    }
}

/// Event markers of one clip, prepared for allocation-free crossing detection.
#[derive(Debug, Default)]
struct ClipMarkers {
    names: Vec<String>,
    /// Marker order for non-looping (`[0]`) and looping (`[1]`) playback.
    order: [Vec<(f32, usize)>; 2],
}

/// The running state of one animator.
#[derive(Debug)]
pub(crate) struct AnimatorRuntime {
    source: String,
    /// The animator's `graph` this runtime was made for (empty: none).
    graph_path: String,
    /// The running animation graph, when the animator has one that loaded.
    pub(crate) graph: Option<GraphRuntime>,
    pub(crate) library: Arc<ClipLibrary>,
    pub(crate) player: AnimationPlayer,
    /// The entity animated by each node of the library (validated, rebound by name).
    pub(crate) bindings: Vec<EntityId>,
    /// ECS handles of `bindings`, kept between frames (see [`ComponentWriter`]).
    handles: Vec<HandleCache>,
    /// This frame's pose needs [`apply_buffer`] (see [`AnimatorRuntime::write_transforms`]).
    slow_pose: bool,
    /// The bones this frame's pose moves (bound, with an animated translation, rotation or
    /// scale) and their nodes: the runtime's part of a crowd's [`PoseTargets`], listed by
    /// [`AnimatorRuntime::sample`].
    bones: Vec<EntityId>,
    bone_nodes: Vec<u32>,
    /// [`Self::bones`] or [`Self::bone_nodes`] differ from the last frame's.
    bones_changed: bool,
    /// The [`node_masks`] of the pose the bone lists were made for (`None`: not made yet, or
    /// too many nodes to tell).
    listed_masks: Option<(u64, u64)>,
    /// That pose animated morph-target weights of a bound node.
    listed_weights: bool,
    /// The animator's markers the cache below was built from.
    events: Vec<AnimationEvent>,
    /// Prepared markers per clip.
    markers: Vec<ClipMarkers>,
    /// The world's [`World::edit_epoch`] of animators when `source` and `events` were last
    /// found to match the animator's: while it holds, scheduling skips comparing them
    /// (two scattered heap reads per animator, a third of a crowd's scheduling).
    checked: Option<u64>,
    pose: PoseBuffer,
    crossed: Vec<usize>,
    /// What this frame's update does with the animator: set by the sequential first pass of
    /// [`update`], consumed by its last pass.
    job: Option<Job>,
    /// Events crossed this frame: (layer clip, marker index) pairs, in playback order.
    fired: Vec<(usize, usize)>,
    /// A layer crossed more markers than fit in one frame (reported by the last pass).
    events_dropped: bool,
    /// The root node's local root motion of this frame (sampled in parallel, converted to
    /// world space by the last pass).
    root_local: Option<(usize, Vec3, f32)>,
    /// World-space root-motion displacement of the last update.
    pub(crate) root_delta: Vec3,
    /// Root-motion yaw change (radians about +Y) of the last update.
    pub(crate) root_yaw: f32,
    /// Names of the player's blend spaces: entry `k` is motion `BLEND_SPACE_BASE + k`
    /// (defined by scripts; dropped with the player when the source model changes).
    pub(crate) blend_names: Vec<String>,
    /// Montage slots: slot `k` plays on player layer `SLOT_LAYER_BASE + k` (see
    /// [`crate::montage`]).
    pub(crate) slots: Vec<crate::montage::MontageSlot>,
    /// Montages that ended and are not reported yet.
    pub(crate) montage_ends: Vec<crate::montage::Ended>,
}

impl AnimatorRuntime {
    /// The motion (clip or blend space) called `name`.
    pub(crate) fn motion_index(&self, name: &str) -> Option<usize> {
        self.library.clip_index(name).or_else(|| {
            self.blend_names
                .iter()
                .position(|n| n == name)
                .map(|k| BLEND_SPACE_BASE + k)
        })
    }

    /// The error for a clip or blend space name the animator does not know.
    pub(crate) fn unknown_motion(&self, name: &str) -> String {
        let mut msg = self.library.unknown_clip(name);
        if !self.blend_names.is_empty() {
            msg.pop();
            msg.push_str(&format!("; blend spaces: {})", self.blend_names.join(", ")));
        }
        msg
    }

    /// The name of motion `motion` (clip or blend space).
    pub(crate) fn motion_name(&self, motion: usize) -> Option<&str> {
        match self.library.clips().get(motion) {
            Some(clip) => Some(clip.name()),
            None => motion
                .checked_sub(BLEND_SPACE_BASE)
                .and_then(|k| self.blend_names.get(k))
                .map(String::as_str),
        }
    }

    /// The playback duration of `motion`: a clip's length, 1 for a blend space (whose
    /// playback time is its phase).
    pub(crate) fn motion_duration(&self, motion: usize) -> Option<f32> {
        self.player.motion_duration(motion, self.library.clips())
    }

    /// Rebuilds the prepared markers from the animator's `events` and the graph's.
    fn rebuild_markers(&mut self, events: &[AnimationEvent]) {
        self.events.clear();
        self.events.extend_from_slice(events);
        self.markers.clear();
        let graph_events = self.graph.as_ref().map_or(&[][..], |g| &g.graph.events[..]);
        if events.is_empty() && graph_events.is_empty() {
            return;
        }
        for clip in self.library.clips() {
            let markers: Vec<EventMarker> = events
                .iter()
                .chain(graph_events)
                .filter(|e| e.clip == clip.name())
                .map(|e| EventMarker {
                    time: e.time,
                    name: e.name.clone(),
                })
                .collect();
            let order = [
                marker_order(&markers, clip.duration(), false),
                marker_order(&markers, clip.duration(), true),
            ];
            self.markers.push(ClipMarkers {
                names: markers.into_iter().map(|m| m.name).collect(),
                order,
            });
        }
    }
}

/// Clip libraries and the players of every animator of a running game.
#[derive(Debug)]
pub struct Animations {
    /// Loaded libraries by asset path (`None` after a load error, reported once).
    libraries: HashMap<String, Option<Arc<ClipLibrary>>>,
    /// Loaded animation graphs by asset path (`None` after a load error, reported once).
    graphs: HashMap<String, Option<Arc<AnimGraph>>>,
    /// Graphs compiled for a model, by (graph path, model path).
    compiled: HashMap<(String, String), Arc<CompiledGraph>>,
    pub(crate) players: BTreeMap<EntityId, AnimatorRuntime>,
    /// Scratch list of the animators and their ECS handles, reused every frame.
    animators: Vec<(EntityId, hecs::Entity)>,
    /// Scratch list of the animators [`update`] schedules the slow way.
    unscheduled: Vec<EntityId>,
    /// Playing animators from which [`update`] samples on the thread pool
    /// ([`PARALLEL_MIN`]; tests lower or raise it to compare both paths).
    parallel_min: usize,
    /// The parallel pose writes of crowds.
    pose_targets: PoseTargets,
    /// Working storage of the pose evaluations, one per sampling chunk (see [`update`]):
    /// shared by the animators of a chunk instead of kept by each.
    scratch: Vec<PoseScratch>,
    /// Montages that ended in the updates since [`crate::montage::take_ended`] last ran.
    pub(crate) montage_ended: Vec<crate::montage::MontageEnded>,
    /// The parameter drivers' measurements (see [`crate::anim_drivers`]).
    pub(crate) drivers: crate::anim_drivers::Drivers,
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

    /// Uses `library` as the library of `path` instead of loading it from the file (tools
    /// previewing clips that are not saved yet, such as the editor's retarget preview).
    /// Animators that already play `path` keep the library they started with.
    pub fn provide_library(&mut self, path: &str, library: Arc<ClipLibrary>) {
        self.compiled.retain(|(_, source), _| source != path);
        self.libraries.insert(path.to_owned(), Some(library));
    }

    /// The animation graph `path` compiled for the clips of `library` (`source`), loaded
    /// on first use; its problems are logged once.
    pub fn compiled_graph(
        &mut self,
        assets: &dyn AssetSource,
        path: &str,
        source: &str,
        library: &ClipLibrary,
        log: &mut EngineLog,
    ) -> Option<Arc<CompiledGraph>> {
        let key = (path.to_owned(), source.to_owned());
        if let Some(c) = self.compiled.get(&key) {
            return Some(c.clone());
        }
        let graph = match self.graphs.get(path) {
            Some(entry) => entry.clone()?,
            None => {
                let loaded = load_graph(assets, path);
                let entry = match loaded {
                    Ok(g) => Some(Arc::new(g)),
                    Err(e) => {
                        log.error(LOG_SOURCE, e);
                        None
                    }
                };
                self.graphs.insert(path.to_owned(), entry.clone());
                entry?
            }
        };
        let compiled = Arc::new(CompiledGraph::compile(&graph, library));
        for w in &compiled.warnings {
            log.warn(LOG_SOURCE, format!("{path}: {w}"));
        }
        self.compiled.insert(key, compiled.clone());
        Some(compiled)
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

    /// Keeps only the players of animators for which `keep` returns `true`
    /// (scene changes with persistent entities).
    pub fn retain_players(&mut self, keep: impl Fn(EntityId) -> bool) {
        self.players.retain(|id, _| keep(*id));
    }

    /// Forgets the cached libraries so they reload from disk (players are reset too, since
    /// their clip indices refer to the old libraries).
    pub fn reload_assets(&mut self) {
        self.libraries.clear();
        self.graphs.clear();
        self.compiled.clear();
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

/// Binds every node of `library` to an entity: the animator's `nodes` entry when its name
/// matches the node's, else the unique entity of that name in the animator's hierarchy, else
/// the `nodes` entry as is. Mismatches are reported.
fn bind_nodes(
    world: &World,
    id: EntityId,
    nodes: &[EntityId],
    library: &ClipLibrary,
    source: &str,
    log: &mut EngineLog,
) -> Vec<EntityId> {
    let names = library.node_names();
    let mut bindings: Vec<EntityId> = (0..names.len())
        .map(|i| nodes.get(i).copied().unwrap_or(EntityId::INVALID))
        .collect();
    let mismatched: Vec<usize> = (0..names.len())
        .filter(|&i| !live(world, bindings[i]) || world.name(bindings[i]) != names[i])
        .collect();
    if mismatched.is_empty() && nodes.len() == names.len() {
        return bindings;
    }
    // Index the animator's hierarchy by name (names appearing twice are ambiguous).
    let mut by_name: HashMap<String, Option<EntityId>> = HashMap::new();
    for e in std::iter::once(id).chain(world.descendants(id)) {
        by_name
            .entry(world.name(e))
            .and_modify(|v| *v = None)
            .or_insert(Some(e));
    }
    let mut rebound = 0usize;
    let mut unbound = 0usize;
    for &i in &mismatched {
        match by_name.get(&names[i]).copied().flatten() {
            Some(e) => {
                bindings[i] = e;
                rebound += 1;
            }
            None if live(world, bindings[i]) => {}
            None => unbound += 1,
        }
    }
    log.warn(
        LOG_SOURCE,
        format!(
            "entity {id}: the animator's nodes do not match `{source}` ({} nodes in the asset, \
             {} in the animator, {} mismatched); rebound {rebound} by name, {unbound} left \
             unbound. Re-import the model if its hierarchy changed.",
            names.len(),
            nodes.len(),
            mismatched.len()
        ),
    );
    bindings
}

/// Points the `Skin`s of the skinned nodes at the bound joint entities when they disagree
/// with the asset (a different joint count or joint names).
fn rebind_skins(
    world: &mut World,
    id: EntityId,
    bindings: &[EntityId],
    library: &ClipLibrary,
    log: &mut EngineLog,
) {
    for (node, skin) in library.node_skins.iter().enumerate() {
        let (Some(skin), Some(&mesh)) = (skin, bindings.get(node)) else {
            continue;
        };
        let Some(joint_nodes) = library.skins.get(*skin) else {
            continue;
        };
        if !live(world, mesh) {
            continue;
        }
        let Some(current) = world.get::<Skin>(mesh).map(|s| s.joints.clone()) else {
            continue;
        };
        let expected: Vec<EntityId> = joint_nodes
            .iter()
            .map(|&n| bindings.get(n).copied().unwrap_or(EntityId::INVALID))
            .collect();
        let names_match = current.len() == expected.len()
            && current.iter().zip(joint_nodes).all(|(e, &n)| {
                library
                    .node_names
                    .get(n)
                    .is_some_and(|name| live(world, *e) && world.name(*e) == *name)
            });
        if names_match || current == expected {
            continue;
        }
        let _ = world.insert(mesh, Skin { joints: expected });
        log.warn(
            LOG_SOURCE,
            format!(
                "entity {id}: the skin of `{}` did not match the model's joints and was rebound",
                world.name(mesh)
            ),
        );
    }
}

/// Makes sure the animator of `id` has a runtime (loading its library, validating its node
/// bindings and applying autoplay when it is created or its source changed). Fails when the
/// entity has no animator, no source or the source cannot be loaded.
pub(crate) fn ensure_runtime(state: &mut GameState, id: EntityId) -> Result<(), String> {
    if !state.world.contains(id) {
        return Err(format!("entity {id} does not exist"));
    }
    let (source, graph_path, autoplay, looping, nodes, events) = {
        let animator = state
            .world
            .get::<Animator>(id)
            .ok_or_else(|| format!("entity {id} has no animator"))?;
        if animator.source.is_empty() {
            drop(animator);
            state.animation.players.remove(&id);
            return Err(format!("entity {id}'s animator has no source model"));
        }
        if state
            .animation
            .players
            .get(&id)
            .is_some_and(|r| r.source == animator.source && r.graph_path == animator.graph)
        {
            return Ok(());
        }
        (
            animator.source.clone(),
            animator.graph.clone(),
            animator.autoplay.clone(),
            animator.looping,
            animator.nodes.clone(),
            animator.events.clone(),
        )
    };
    let library = state
        .animation
        .library(state.assets.as_ref(), &source, &mut state.log)
        .ok_or_else(|| format!("animation source `{source}` could not be loaded"))?;
    let bindings = bind_nodes(&state.world, id, &nodes, &library, &source, &mut state.log);
    rebind_skins(&mut state.world, id, &bindings, &library, &mut state.log);
    let mut player = AnimationPlayer::new();
    let compiled = if graph_path.is_empty() {
        None
    } else {
        state.animation.compiled_graph(
            state.assets.as_ref(),
            &graph_path,
            &source,
            &library,
            &mut state.log,
        )
    };
    let mut blend_names = Vec::new();
    let slots = crate::montage::initial_slots(compiled.as_ref().map_or(&[][..], |c| &c.slots));
    let graph = compiled
        .map(|c| GraphRuntime::new(&graph_path, c, &mut player, &mut blend_names, &library));
    if graph.is_none() && !autoplay.is_empty() {
        match library.clip_index(&autoplay) {
            Some(clip) => {
                if let Some(layer) = player.layer_mut(0) {
                    layer.play(clip, looping, 1.0);
                }
            }
            None => {
                state.log.warn(
                    LOG_SOURCE,
                    format!("entity {id}: autoplay {}", library.unknown_clip(&autoplay)),
                );
            }
        }
    }
    let mut runtime = AnimatorRuntime {
        source,
        graph_path,
        graph,
        library,
        player,
        bindings,
        handles: Vec::new(),
        slow_pose: false,
        bones: Vec::new(),
        bone_nodes: Vec::new(),
        bones_changed: true,
        listed_masks: None,
        listed_weights: false,
        events: Vec::new(),
        markers: Vec::new(),
        checked: None,
        pose: PoseBuffer::new(),
        crossed: Vec::new(),
        job: None,
        fired: Vec::new(),
        events_dropped: false,
        root_local: None,
        root_delta: Vec3::ZERO,
        root_yaw: 0.0,
        blend_names,
        slots,
        montage_ends: Vec::new(),
    };
    runtime.rebuild_markers(&events);
    state.animation.players.insert(id, runtime);
    Ok(())
}

/// Runs `f` on the runtime of `id` (created on demand); `f` also receives the animator's
/// `looping` setting.
pub(crate) fn with_runtime<T>(
    state: &mut GameState,
    id: EntityId,
    f: impl FnOnce(&mut AnimatorRuntime, bool) -> Result<T, String>,
) -> Result<T, String> {
    ensure_runtime(state, id)?;
    let looping = state.world.get::<Animator>(id).is_none_or(|a| a.looping);
    let runtime = state
        .animation
        .players
        .get_mut(&id)
        .ok_or_else(|| format!("entity {id} has no animation runtime"))?;
    f(runtime, looping)
}

/// Resolves a clip name of the runtime's library.
pub(crate) fn clip_index(runtime: &AnimatorRuntime, name: &str) -> Result<usize, String> {
    runtime
        .library
        .clip_index(name)
        .ok_or_else(|| runtime.library.unknown_clip(name))
}

/// The per-frame settings of one animator, copied out of its component.
#[derive(Clone, Copy, Debug)]
struct StepSettings {
    speed: f32,
    root_motion: bool,
    root_node: Option<usize>,
    root_yaw: bool,
    manual: bool,
}

/// One animator's work for the frame: its settings and the time it advances by.
#[derive(Clone, Copy, Debug)]
struct Job {
    settings: StepSettings,
    dt: f32,
}

/// Below this many playing animators the sampling pass runs on the calling thread: handing
/// a few small jobs to the thread pool costs more than it saves.
const PARALLEL_MIN: usize = 64;

impl Default for Animations {
    fn default() -> Self {
        Self {
            libraries: HashMap::new(),
            graphs: HashMap::new(),
            compiled: HashMap::new(),
            players: BTreeMap::new(),
            animators: Vec::new(),
            unscheduled: Vec::new(),
            parallel_min: PARALLEL_MIN,
            pose_targets: PoseTargets::default(),
            scratch: Vec::new(),
            montage_ended: Vec::new(),
            drivers: Default::default(),
        }
    }
}

/// Advances every animator by `dt` seconds (scaled game time; animators with
/// `unscaled_time` use the frame's real time instead), applies root motion and poses, and
/// returns the animation events crossed this frame as `(entity, event name)` in a
/// deterministic order.
///
/// Three passes: the first (sequential) decides which animators step and copies their
/// settings out of the world; the second advances the players, finds the crossed events
/// and samples the poses, which needs nothing but each animator's own state and its shared
/// clip library, so with [`PARALLEL_MIN`] animators or more it runs on rayon's thread pool;
/// the last collects the events and writes root motion, in ascending entity order, then
/// the poses: a crowd's on the thread pool too ([`World::par_write`], every bone written
/// once), a few animators' through one [`ComponentWriter`] (which keeps each bone's ECS
/// handle between frames). Every animator's result is independent of the others, so the
/// outcome is the same on any number of threads.
pub fn update(state: &mut GameState, dt: f64) -> Vec<(EntityId, String)> {
    let setup_scope = profiler::scope("animation: setup");
    // Every animator with its ECS handle, in id order (like the runtimes' map), so the
    // runtimes are matched by walking both lists once instead of a lookup per animator.
    let mut animators = std::mem::take(&mut state.animation.animators);
    animators.clear();
    animators.extend(
        state
            .world
            .ecs()
            .query::<(hecs::Entity, &Uid)>()
            .with::<&Animator>()
            .iter()
            .map(|(e, u)| (u.0, e)),
    );
    animators.sort_unstable_by_key(|&(id, _)| id);
    // Animators that were removed (or whose entity died) lose their state.
    let mut at = 0;
    state.animation.players.retain(|id, _| {
        while animators.get(at).is_some_and(|&(a, _)| a < *id) {
            at += 1;
        }
        animators.get(at).is_some_and(|&(a, _)| a == *id)
    });
    if !state.pending_destroy.is_empty() {
        animators.retain(|&(id, _)| state.is_alive(id));
    }
    let finite = |v: f64| if v.is_finite() { v as f32 } else { 0.0 };
    let scaled = finite(dt);
    let unscaled = finite(state.time.unscaled_delta);
    // One query for the whole crowd instead of a hierarchy walk per animator; empty (and
    // allocation-free) when nothing is inactive.
    let inactive = state.world.inactive_entities();
    let mut jobs = 0usize;
    // Animators whose runtime is missing or was made for another source.
    let mut unscheduled = std::mem::take(&mut state.animation.unscheduled);
    unscheduled.clear();
    {
        let GameState {
            world, animation, ..
        } = &mut *state;
        // Through each animator's ECS handle: no id lookup (the view is one small
        // allocation per frame, however many animators).
        let epoch = world.edit_epoch::<Animator>();
        let view = world.ecs().view::<&Animator>();
        let mut runtimes = animation.players.iter_mut().peekable();
        for &(id, e) in &animators {
            // Inactive animators pause and keep their playback state.
            if inactive.contains(&id) {
                continue;
            }
            while runtimes.next_if(|(r, _)| **r < id).is_some() {}
            let runtime = runtimes
                .next_if(|(r, _)| **r == id)
                .map(|(_, runtime)| runtime);
            let scheduled = match (view.get(e), runtime) {
                (Some(animator), Some(runtime)) => {
                    schedule_runtime(runtime, animator, scaled, unscaled, epoch)
                }
                _ => false,
            };
            if scheduled {
                jobs += 1;
            } else {
                unscheduled.push(id);
            }
        }
    }
    for &id in &unscheduled {
        // No source or a broken asset (already reported once): nothing to play.
        if ensure_runtime(state, id).is_ok() && schedule(state, id, scaled, unscaled) {
            jobs += 1;
        }
    }
    state.animation.animators = animators;
    state.animation.unscheduled = unscheduled;
    // Driven parameters before the graphs step.
    crate::anim_drivers::drive(state, scaled, unscaled);
    drop(setup_scope);

    let GameState {
        world,
        animation,
        log,
        ..
    } = state;
    let Animations {
        players,
        pose_targets,
        parallel_min,
        scratch,
        montage_ended,
        ..
    } = animation;
    let mut fired = Vec::new();
    if jobs >= *parallel_min {
        use rayon::prelude::*;
        // The list of the stepping runtimes is the one per-frame allocation of crowds, with
        // the thread pool's own. A few sampling chunks per thread balance uneven rigs while
        // keeping the pool's bookkeeping (and its allocations) the same for any crowd size.
        let mut stepping: Vec<Stepping<'_>> = Vec::with_capacity(jobs);
        stepping.extend(players.iter_mut().filter(|(_, r)| r.job.is_some()).map(
            |(&id, runtime)| Stepping {
                id,
                runtime,
                job: None,
                motion: false,
                bones_changed: true,
                slow: false,
            },
        ));
        {
            let _scope = profiler::scope("animation: sample");
            let chunk = stepping
                .len()
                .div_ceil(rayon::current_num_threads().saturating_mul(4).max(1))
                .max(1);
            // One scratch per chunk: the chunk count is bounded by the thread count, so
            // these stop growing after the first frames.
            let chunks = stepping.len().div_ceil(chunk);
            if scratch.len() < chunks {
                scratch.resize_with(chunks, PoseScratch::new);
            }
            stepping
                .par_chunks_mut(chunk)
                .zip(scratch.par_iter_mut())
                .for_each(|(runtimes, scratch)| {
                    for s in runtimes {
                        let r = &mut *s.runtime;
                        r.sample(scratch);
                        s.job = r.job.take();
                        s.motion = r.has_motion();
                        s.bones_changed = r.bones_changed;
                        s.slow = r.slow_pose;
                    }
                });
        }
        {
            let _scope = profiler::scope("animation: events & root motion");
            for s in &mut stepping {
                if let (true, Some(job)) = (s.motion, s.job) {
                    s.runtime.apply_motion(
                        world,
                        log,
                        s.id,
                        job.settings,
                        &mut fired,
                        montage_ended,
                    );
                }
            }
        }
        let _scope = profiler::scope("animation: pose writes");
        if !pose_targets.write(world, &stepping) {
            // A bone without a `Transform` yet, or one bound twice: bone by bone.
            let mut writer = world.writer::<Transform>();
            for s in &mut stepping {
                s.slow = !s.runtime.write_transforms(&mut writer);
            }
        }
        for s in &stepping {
            if s.slow {
                apply_buffer(world, &s.runtime.bindings, &s.runtime.pose);
            }
        }
        return fired;
    }

    {
        let _scope = profiler::scope("animation: sample");
        if scratch.is_empty() {
            scratch.push(PoseScratch::new());
        }
        let scratch = &mut scratch[0];
        for runtime in players.values_mut() {
            if runtime.job.is_some() {
                runtime.sample(scratch);
            }
        }
    }
    {
        let _scope = profiler::scope("animation: events & root motion");
        for (&id, runtime) in &mut *players {
            if let Some(job) = runtime.job {
                runtime.apply_motion(world, log, id, job.settings, &mut fired, montage_ended);
            }
        }
    }
    if jobs == 0 {
        return fired;
    }
    let _scope = profiler::scope("animation: pose writes");
    // The poses, through one writer for every bone's local transform (the writer is the
    // one per-frame allocation of small crowds).
    let mut writer = world.writer::<Transform>();
    for runtime in players.values_mut() {
        if runtime.job.is_some() {
            runtime.slow_pose = !runtime.write_transforms(&mut writer);
        }
    }
    drop(writer);
    for runtime in players.values_mut() {
        runtime.finish_pose(world);
    }
    fired
}

/// A runtime stepping on the parallel path of [`update`], with what its sampling found:
/// the sequential passes after it read this list, and visit only the runtimes that have
/// something to do, instead of every runtime of the crowd again.
#[derive(Debug)]
struct Stepping<'a> {
    id: EntityId,
    runtime: &'a mut AnimatorRuntime,
    /// The frame's job, taken from the runtime when it was sampled.
    job: Option<Job>,
    /// It has events to report or root motion to apply or reset
    /// ([`AnimatorRuntime::has_motion`]).
    motion: bool,
    /// Its bone lists changed ([`AnimatorRuntime::bones_changed`]).
    bones_changed: bool,
    /// Its pose is (partly) left for [`apply_buffer`].
    slow: bool,
}

/// The parallel pose writes of a crowd (see [`World::par_write`]): every bone the stepping
/// animators move, with the table of their ECS handles kept between frames.
#[derive(Debug, Default)]
struct PoseTargets {
    targets: WriteTargets,
    /// The bones written this frame, in animator and node order.
    ids: Vec<EntityId>,
    /// For each of them, its animator's index in the stepping list and its index in that
    /// animator's `bones`.
    owners: Vec<(u32, u32)>,
    /// The stepping animators `ids` and `owners` were listed for, in order: while the same
    /// animators step and none of their bone lists changed, the lists are kept (100,000
    /// bones of a crowd were listed again every frame, one after the other).
    listed: Vec<EntityId>,
}

impl PoseTargets {
    /// Writes the poses of `stepping` (sampled, so each lists its `bones`) into the bones'
    /// local transforms on the thread pool; `false` if some were left for the sequential
    /// writer (see [`World::par_write`]).
    fn write(&mut self, world: &mut World, stepping: &[Stepping<'_>]) -> bool {
        let same = self.listed.len() == stepping.len()
            && stepping
                .iter()
                .zip(&self.listed)
                .all(|(s, listed)| s.id == *listed && !s.bones_changed);
        if !same {
            self.ids.clear();
            self.owners.clear();
            self.listed.clear();
            for (r, s) in stepping.iter().enumerate() {
                let (Ok(r), Ok(n)) = (u32::try_from(r), u32::try_from(s.runtime.bones.len()))
                else {
                    self.listed.clear();
                    return false;
                };
                self.ids.extend_from_slice(&s.runtime.bones);
                self.owners.extend((0..n).map(|i| (r, i)));
                self.listed.push(s.id);
            }
        }
        let owners = &self.owners;
        world.par_write(&mut self.targets, &self.ids, |slot, t: &mut Transform| {
            let (r, i) = owners[slot];
            let runtime = &stepping[r as usize].runtime;
            let node = runtime.bone_nodes[i as usize] as usize;
            let s = &runtime.pose.nodes()[node];
            set_trs(t, s.translation(), s.rotation(), s.scale());
        })
    }
}

/// Sets this frame's job of `id`'s runtime from its animator; `false` if the runtime is
/// missing or was made for another source (see [`ensure_runtime`]).
fn schedule(state: &mut GameState, id: EntityId, scaled: f32, unscaled: f32) -> bool {
    let GameState {
        world, animation, ..
    } = state;
    let epoch = world.edit_epoch::<Animator>();
    let (Some(a), Some(runtime)) = (world.get::<Animator>(id), animation.players.get_mut(&id))
    else {
        return false;
    };
    schedule_runtime(runtime, &a, scaled, unscaled, epoch)
}

/// Sets this frame's job of `runtime` from its animator `a`; `false` if the runtime was
/// made for another source. `epoch` is the world's [`World::edit_epoch`] of animators: the
/// source and events are only compared when an animator may have changed since they last
/// matched.
fn schedule_runtime(
    runtime: &mut AnimatorRuntime,
    a: &Animator,
    scaled: f32,
    unscaled: f32,
    epoch: Option<u64>,
) -> bool {
    if epoch.is_none() || runtime.checked != epoch {
        if a.source.is_empty() || runtime.source != a.source || runtime.graph_path != a.graph {
            return false;
        }
        if runtime.events != a.events {
            runtime.rebuild_markers(&a.events);
        }
        runtime.checked = epoch;
    }
    let settings = StepSettings {
        speed: sanitize_speed(a.speed),
        root_motion: a.root_motion,
        root_node: a.root_node,
        root_yaw: a.root_motion_yaw,
        manual: a.root_motion_manual,
    };
    let dt = if a.unscaled_time { unscaled } else { scaled };
    runtime.job = Some(Job { settings, dt });
    true
}

impl AnimatorRuntime {
    /// The parallel part of a step: advances the player by this frame's job, finds the
    /// event markers crossed, samples the root motion and evaluates the pose. Touches only
    /// the runtime and its shared, immutable clip library (and `scratch`, the working
    /// storage of the pose evaluation).
    fn sample(&mut self, scratch: &mut PoseScratch) {
        let Some(Job { settings, dt }) = self.job else {
            return;
        };
        // Borrowed, not cloned: every runtime of a crowd shares one library, and its
        // reference count would be a cache line all of the pool's threads write to.
        let library = &*self.library;
        let clips = library.clips();
        if let Some(graph) = &mut self.graph {
            graph.step(&mut self.player);
        }
        self.player.advance(dt * settings.speed, clips);
        crate::montage::update(
            &mut self.slots,
            &mut self.player,
            &mut self.montage_ends,
            dt * settings.speed,
            clips,
        );
        if let Some(graph) = &mut self.graph {
            graph.after_advance(&self.player, dt * settings.speed, clips);
        }

        // Events: the dominant playback of every audible layer (see `Layer::event_playback`).
        self.fired.clear();
        self.events_dropped = false;
        if !self.markers.is_empty() {
            for layer in self.player.layers() {
                let Some(playback) = layer.event_playback() else {
                    continue;
                };
                // A blend space fires the events of its heaviest member clip.
                let Some(member) = self.player.dominant_member(playback, clips) else {
                    continue;
                };
                let (Some(clip), Some(markers)) =
                    (clips.get(member.clip), self.markers.get(member.clip))
                else {
                    continue;
                };
                let order = &markers.order[usize::from(playback.looping)];
                if order.is_empty() {
                    continue;
                }
                self.crossed.clear();
                let complete = crossed_ordered(
                    order,
                    member.prev_time,
                    member.delta,
                    clip.duration(),
                    playback.looping,
                    &mut self.crossed,
                );
                self.events_dropped |= !complete;
                self.fired
                    .extend(self.crossed.iter().map(|&i| (member.clip, i)));
            }
        }

        let root = settings
            .root_motion
            .then(|| settings.root_node.or(library.default_root_motion_node()))
            .flatten()
            .filter(|&n| n < library.node_count());
        let up = root.and_then(|n| library.up.get(n).copied());
        self.root_local = root.map(|node| {
            let local = root_motion_delta_up(&self.player, clips, node, up.unwrap_or(Vec3::Y));
            let yaw = if settings.root_yaw {
                root_motion_yaw_delta(&self.player, clips, node)
            } else {
                0.0
            };
            (node, local, yaw)
        });
        evaluate_with(
            &self.player,
            clips,
            library.rest(),
            EvalOptions {
                root_motion_node: root,
                root_motion_yaw: settings.root_yaw,
                root_motion_up: up,
            },
            &mut self.pose,
            scratch,
        );

        // The lists follow from the bindings (fixed for the runtime's life) and the set of
        // nodes the pose animates: while that set holds they are not read again (they are
        // memory a crowd's sampling would otherwise fetch for every character).
        let masks = node_masks(self.pose.nodes());
        if masks.is_some() && masks == self.listed_masks {
            self.slow_pose = self.listed_weights;
            self.bones_changed = false;
            return;
        }
        // Rewritten in place: a crowd's lists rarely change, and when none did the pose
        // writes keep theirs (see `PoseTargets::write`).
        let mut listed = 0;
        let mut changed = false;
        self.slow_pose = false;
        let nodes = self.pose.nodes().iter().zip(&self.bindings);
        for (node, (slot, &id)) in nodes.enumerate() {
            if !slot.is_animated() || !id.is_valid() {
                continue;
            }
            self.slow_pose |= slot.has_weights();
            let Ok(node) = u32::try_from(node) else {
                continue;
            };
            if !slot.moves() {
                continue;
            }
            if self.bones.get(listed) == Some(&id) && self.bone_nodes.get(listed) == Some(&node) {
                listed += 1;
                continue;
            }
            changed = true;
            self.bones.truncate(listed);
            self.bone_nodes.truncate(listed);
            self.bones.push(id);
            self.bone_nodes.push(node);
            listed += 1;
        }
        changed |= listed != self.bones.len();
        self.bones.truncate(listed);
        self.bone_nodes.truncate(listed);
        self.bones_changed = changed;
        self.listed_masks = masks;
        self.listed_weights = self.slow_pose;
    }

    /// Whether [`AnimatorRuntime::apply_motion`] has anything to do after
    /// [`AnimatorRuntime::sample`]: events to report, root motion to apply, or the last
    /// frame's root motion to reset.
    fn has_motion(&self) -> bool {
        !self.fired.is_empty()
            || !self.montage_ends.is_empty()
            || self.events_dropped
            || self.root_local.is_some()
            || self.root_delta != Vec3::ZERO
            || self.root_yaw != 0.0
    }

    /// The sequential part of a step: reports the crossed events and moves the animator by
    /// its root motion (the pose is written afterwards, see [`update`]).
    fn apply_motion(
        &mut self,
        world: &mut World,
        log: &mut EngineLog,
        id: EntityId,
        settings: StepSettings,
        fired: &mut Vec<(EntityId, String)>,
        ended: &mut Vec<crate::montage::MontageEnded>,
    ) {
        if !self.montage_ends.is_empty() {
            crate::montage::name_ended(self, id, ended);
        }
        if self.events_dropped {
            log.warn(
                LOG_SOURCE,
                format!(
                    "entity {id}: too many animation events in one frame; the rest were dropped"
                ),
            );
        }
        fired.extend(self.fired.iter().filter_map(|&(clip, i)| {
            let name = self.markers.get(clip)?.names.get(i)?;
            Some((id, name.clone()))
        }));

        self.root_delta = Vec3::ZERO;
        self.root_yaw = 0.0;
        if let Some((node, local, yaw)) = self.root_local {
            let node_entity = self.bindings.get(node).copied().filter(|e| live(world, *e));
            let parent_space = node_entity
                .and_then(|e| world.parent(e))
                .map_or(Affine3A::IDENTITY, |p| world_affine(world, p));
            let world_delta = parent_space.transform_vector3(local);
            if world_delta.is_finite() && yaw.is_finite() {
                self.root_delta = world_delta;
                self.root_yaw = yaw;
                if !settings.manual {
                    apply_root_motion(world, id, world_delta, yaw);
                }
            }
        }
    }

    /// Ends the frame's step: writes what the pose writers left (morph weights, or bones
    /// without a `Transform` yet) bone by bone.
    fn finish_pose(&mut self, world: &mut World) {
        if self.job.take().is_some() && self.slow_pose {
            apply_buffer(world, &self.bindings, &self.pose);
        }
    }

    /// Writes the pose's translations, rotations and scales through `writer`; `false` if
    /// some of the pose is left for [`apply_buffer`] (morph weights, or a bone without a
    /// `Transform`).
    fn write_transforms(&mut self, writer: &mut ComponentWriter<'_, Transform>) -> bool {
        self.handles
            .resize(self.bindings.len(), HandleCache::default());
        let mut complete = true;
        for ((slot, &id), handle) in self
            .pose
            .nodes()
            .iter()
            .zip(&self.bindings)
            .zip(&mut self.handles)
        {
            if !slot.is_animated() || !id.is_valid() {
                continue;
            }
            complete &= !slot.has_weights();
            if !slot.moves() {
                continue;
            }
            match writer.get_mut_cached(id, handle) {
                Some(t) => set_trs(t, slot.translation(), slot.rotation(), slot.scale()),
                None => complete = false,
            }
        }
        complete
    }
}

/// Which nodes of a pose move (animated translation, rotation or scale) and which have
/// animated morph-target weights, as bit masks; `None` past 64 nodes.
fn node_masks(nodes: &[NodeSlot]) -> Option<(u64, u64)> {
    if nodes.len() > 64 {
        return None;
    }
    Some(
        nodes
            .iter()
            .enumerate()
            .fold((0, 0), |(moves, weights), (i, slot)| {
                (
                    moves | u64::from(slot.moves()) << i,
                    weights | u64::from(slot.has_weights()) << i,
                )
            }),
    )
}

/// Moves the animator entity by a world-space root-motion displacement and turns it by `yaw`
/// about its local +Y.
fn apply_root_motion(world: &mut World, id: EntityId, world_delta: Vec3, yaw: f32) {
    let local = match world.parent(id) {
        Some(p) => {
            let parent = world_affine(world, p);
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
        if yaw != 0.0 {
            t.rotation = (t.rotation * Quat::from_rotation_y(yaw)).normalize();
        }
    }
}

/// Plays `clip` on the base layer of `id`'s animator at `time` (wrapped or clamped like the
/// clip plays) and applies the pose immediately, without firing events. Global transforms are
/// refreshed.
pub fn seek(state: &mut GameState, id: EntityId, clip: &str, time: f32) -> Result<(), String> {
    if !time.is_finite() {
        return Err(format!("time must be finite, got {time}"));
    }
    let (pose, nodes) = with_runtime(state, id, |runtime, looping| {
        let index = clip_index(runtime, clip)?;
        let library = runtime.library.clone();
        let duration = library.clips()[index].duration();
        let layer = runtime
            .player
            .layer_mut(0)
            .ok_or_else(|| "no base layer".to_string())?;
        if layer.current().is_none_or(|p| p.clip != index) || layer.is_fading() {
            layer.play(index, looping, 1.0);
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
        Ok((pose, runtime.bindings.clone()))
    })?;
    apply_pose(&mut state.world, &nodes, &pose);
    state.world.update_global_transforms();
    Ok(())
}

/// Plays `clip` from its start on `layer` of `id`'s animator (a hard cut) and sets the layer
/// weight, for tools and tests (scripts use the `play_animation*` bindings).
pub fn play_on_layer(
    state: &mut GameState,
    id: EntityId,
    layer: usize,
    clip: &str,
    looping: bool,
    weight: f32,
) -> Result<(), String> {
    with_runtime(state, id, |runtime, _| {
        let index = clip_index(runtime, clip)?;
        let l = runtime
            .player
            .layer_mut(layer)
            .ok_or_else(|| format!("layer must be in 0..{}", ember_animation::MAX_LAYERS))?;
        l.play(index, looping, 1.0);
        l.set_weight(weight);
        Ok(())
    })
}

/// A clip being played, as reported by [`snapshot`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PlaybackSnapshot {
    /// Clip (or blend space) name.
    pub clip: String,
    /// Current time in seconds (a blend space's phase in `0..=1`).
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
    /// A crossfade (or fade-out) is running.
    pub fading: bool,
    /// The layer has a bone mask.
    pub masked: bool,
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
    let speed = state.world.get::<Animator>(id).map(|a| a.speed)?;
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
            masked: layer.mask().is_some(),
            clips: layer
                .playbacks()
                .filter_map(|p| {
                    let duration = runtime.motion_duration(p.clip)?;
                    Some(PlaybackSnapshot {
                        clip: runtime.motion_name(p.clip)?.to_owned(),
                        time: p.time,
                        duration,
                        speed: p.speed,
                        looping: p.looping,
                        weight: p.weight,
                        finished: p.finished(duration),
                    })
                })
                .collect(),
        })
        .collect();
    Some(AnimatorSnapshot {
        source: runtime.source.clone(),
        speed,
        playing: runtime.player.is_playing(clips),
        layers,
    })
}

/// The root motion of `id`'s last animation update: world-space displacement and yaw change
/// (radians about +Y). Zero when root motion is off or the animator has not run.
#[must_use]
pub fn root_motion(state: &GameState, id: EntityId) -> (Vec3, f32) {
    state
        .animation
        .players
        .get(&id)
        .map_or((Vec3::ZERO, 0.0), |r| (r.root_delta, r.root_yaw))
}

/// Loads and parses the animation graph `path` (normalized, size-checked).
///
/// # Errors
/// The path is not a graph path, the file cannot be read or is not a valid graph.
pub fn load_graph(assets: &dyn AssetSource, path: &str) -> Result<AnimGraph, String> {
    let path = ember_core::anim_graph::graph_path(path).map_err(|e| e.to_string())?;
    let bytes = assets
        .read_prefix(&path, ember_core::anim_graph::MAX_GRAPH_BYTES + 1)
        .map_err(|e| format!("animation graph `{path}`: {e}"))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("animation graph `{path}` is not UTF-8 text"))?;
    parse_graph(&text).map_err(|e| format!("{path}: {e}"))
}

/// Re-reads the animation graph `path` (after the editor saved it) and restarts it on the
/// running animators that use it, keeping their parameter values and current states by name.
pub fn reload_graph(state: &mut GameState, path: &str) {
    state.animation.graphs.remove(path);
    state.animation.compiled.retain(|(g, _), _| g != path);
    let ids: Vec<EntityId> = state
        .animation
        .players
        .iter()
        .filter(|(_, r)| r.graph_path == path)
        .map(|(id, _)| *id)
        .collect();
    for id in ids {
        let Some(old) = state.animation.players.remove(&id) else {
            continue;
        };
        if ensure_runtime(state, id).is_err() {
            continue;
        }
        if let (Some(runtime), Some(old_graph)) =
            (state.animation.players.get_mut(&id), old.graph.as_ref())
            && let Some(graph) = &mut runtime.graph
        {
            graph.restore_from(old_graph, &mut runtime.player);
        }
    }
}

/// The state of `id`'s animation graph in the running game (`None`: the animator has no
/// running graph).
#[must_use]
pub fn graph_snapshot(state: &GameState, id: EntityId) -> Option<GraphSnapshot> {
    let runtime = state.animation.players.get(&id)?;
    let graph = runtime.graph.as_ref()?;
    Some(graph.snapshot(&runtime.player, runtime.library.clips()))
}

/// Sets parameter `name` of `id`'s animation graph to `value`, converted to the
/// parameter's type (bools and triggers: non-zero is on), for tools, RPC and tests
/// (scripts use the typed `set_anim_*` bindings).
///
/// # Errors
/// No animator, no graph, or an unknown parameter.
pub fn set_graph_parameter(
    state: &mut GameState,
    id: EntityId,
    name: &str,
    value: f32,
) -> Result<(), String> {
    with_graph(state, id, |g, _| {
        let i = g.param(name)?;
        let kind = g.graph.params[i].kind;
        g.set(name, kind, value)
    })
}

/// Runs `f` on the animation graph of `id`'s animator (started on demand) and its player.
///
/// # Errors
/// The entity has no animator, the animator no graph, or the graph could not be loaded;
/// or `f` fails.
pub(crate) fn with_graph<T>(
    state: &mut GameState,
    id: EntityId,
    f: impl FnOnce(&mut GraphRuntime, &mut AnimationPlayer) -> Result<T, String>,
) -> Result<T, String> {
    with_runtime(state, id, |runtime, _| {
        let AnimatorRuntime {
            graph,
            player,
            graph_path,
            ..
        } = runtime;
        match graph {
            Some(g) => f(g, player),
            None if graph_path.is_empty() => Err(format!(
                "entity {id}'s animator has no animation graph (set its Graph field to an .animgraph.ron)"
            )),
            None => Err(format!(
                "the animation graph `{graph_path}` of entity {id} could not be loaded (see the log)"
            )),
        }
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

    /// A running game with `n` rigged arms playing different clips, phases and speeds, with
    /// root motion, a second layer and event markers; `parallel_min` picks the sampling path.
    fn crowd(n: usize, parallel_min: usize) -> (crate::Simulation, Vec<EntityId>) {
        use ember_core::pak::{PakAssetSource, PakWriter};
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
        let mut roots = Vec::new();
        for i in 0..n {
            let root = crate::render::instantiate_model(
                &mut world,
                &layout,
                "arm.glb",
                &format!("Arm{i}"),
            );
            let mut a = (*world.get::<Animator>(root).unwrap()).clone();
            a.autoplay = ["wave", "walk", "bend"][i % 3].into();
            a.root_motion = i % 2 == 0;
            a.speed = 0.5 + i as f32 * 0.03;
            a.events.push(AnimationEvent {
                clip: "wave".into(),
                name: format!("peak{i}"),
                time: 0.3,
            });
            world.insert(root, a).unwrap();
            roots.push(root);
        }
        let scene = ember_core::scene::SceneFile::from_world(
            &world,
            "Crowd",
            ember_core::scene::SceneSettings::default(),
        );
        let mut sim = crate::Simulation::new(
            &scene,
            assets,
            crate::audio::Audio::silent(),
            &ember_core::project::SimulationSettings::default(),
        )
        .unwrap();
        sim.state.animation.parallel_min = parallel_min;
        sim.start();
        for (i, &root) in roots.iter().enumerate() {
            seek(&mut sim.state, root, "wave", i as f32 * 0.07).unwrap();
            if i % 4 == 0 {
                play_on_layer(&mut sim.state, root, 1, "bend", true, 0.5).unwrap();
            }
        }
        (sim, roots)
    }

    #[test]
    fn parallel_sampling_matches_the_serial_path_exactly() {
        let n = 80;
        let (mut parallel, roots) = crowd(n, 1);
        let (mut serial, _) = crowd(n, usize::MAX);
        let mut fired = [Vec::new(), Vec::new()];
        for _ in 0..90 {
            fired[0].extend(update(&mut parallel.state, 1.0 / 60.0));
            fired[1].extend(update(&mut serial.state, 1.0 / 60.0));
        }
        assert!(!fired[0].is_empty(), "the markers fire");
        assert_eq!(fired[0], fired[1], "same events in the same order");
        let transforms = |sim: &crate::Simulation| {
            let world = &sim.state.world;
            let mut out = Vec::new();
            for e in world.entities() {
                if let Some(t) = world.get::<Transform>(e) {
                    out.push((e, t.translation.to_array(), t.rotation.to_array()));
                }
            }
            out
        };
        assert_eq!(
            transforms(&parallel),
            transforms(&serial),
            "bit-identical poses"
        );
        for &root in &roots {
            assert_eq!(
                root_motion(&parallel.state, root),
                root_motion(&serial.state, root)
            );
        }
    }

    #[test]
    fn setup_follows_added_removed_and_paused_animators() {
        let (mut sim, roots) = crowd(5, usize::MAX);
        let time = |sim: &crate::Simulation, id: EntityId| {
            let player = &sim.state.animation.players[&id].player;
            player.layers()[0].playbacks().next().unwrap().time
        };
        update(&mut sim.state, 1.0 / 60.0);
        // Removed animator: its runtime goes. Inactive one: paused, kept.
        sim.state.world.remove::<Animator>(roots[1]).unwrap();
        sim.state
            .world
            .insert(roots[2], ember_core::Inactive::default())
            .unwrap();
        let (paused, playing) = (time(&sim, roots[2]), time(&sim, roots[3]));
        update(&mut sim.state, 1.0 / 60.0);
        assert!(!sim.state.animation.players.contains_key(&roots[1]));
        assert_eq!(time(&sim, roots[2]), paused);
        assert!(time(&sim, roots[3]) > playing);
        // A source that no longer matches its runtime goes through the slow path: one that
        // fails to load stops the animator, the model's own plays again, as does an
        // animator added back.
        let mut a = (*sim.state.world.get::<Animator>(roots[0]).unwrap()).clone();
        let model = a.source.clone();
        a.source = "missing.glb".into();
        sim.state.world.insert(roots[0], a.clone()).unwrap();
        let stopped = time(&sim, roots[0]);
        update(&mut sim.state, 1.0 / 60.0);
        assert_eq!(time(&sim, roots[0]), stopped, "a source that fails to load");
        a.source = model;
        sim.state.world.insert(roots[0], a.clone()).unwrap();
        sim.state.world.insert(roots[1], a).unwrap();
        update(&mut sim.state, 1.0 / 60.0);
        for id in [roots[0], roots[1]] {
            assert!(sim.state.animation.players[&id].job.is_none(), "stepped");
            assert!(time(&sim, id) > 0.0, "playing again");
        }
        // An entity scheduled for destruction is not stepped.
        let before = time(&sim, roots[4]);
        sim.state.pending_destroy.insert(roots[4]);
        update(&mut sim.state, 1.0 / 60.0);
        assert_eq!(time(&sim, roots[4]), before);
    }

    /// On the crowd path, an animator edited after many unchanged frames is read again (its
    /// events here), and a runtime with nothing to report still has its last root motion
    /// reset.
    #[test]
    fn crowds_follow_animator_edits_and_reset_root_motion() {
        let (mut sim, roots) = crowd(70, 1);
        for _ in 0..5 {
            update(&mut sim.state, 1.0 / 60.0);
        }
        sim.state
            .world
            .get_mut::<Animator>(roots[0])
            .unwrap()
            .events[0]
            .name = "renamed".into();
        let mut fired = Vec::new();
        for _ in 0..150 {
            fired.extend(update(&mut sim.state, 1.0 / 60.0));
        }
        assert!(fired.contains(&(roots[0], "renamed".to_string())));
        assert!(!fired.contains(&(roots[0], "peak0".to_string())));
        assert!(fired.contains(&(roots[3], "peak3".to_string())));

        let still = roots[1];
        assert!(!sim.state.world.get::<Animator>(still).unwrap().root_motion);
        let runtime = sim.state.animation.players.get_mut(&still).unwrap();
        runtime.root_delta = Vec3::ONE;
        runtime.root_yaw = 1.0;
        update(&mut sim.state, 1.0 / 60.0);
        assert_eq!(root_motion(&sim.state, still), (Vec3::ZERO, 0.0));
    }

    #[test]
    fn batched_pose_writes_match_the_per_bone_path() {
        let local_transforms = |sim: &crate::Simulation| {
            let world = &sim.state.world;
            world
                .entities()
                .into_iter()
                .filter_map(|e| world.get::<Transform>(e).map(|t| (e, *t)))
                .collect::<Vec<_>>()
        };
        // Writing every pose again bone by bone changes nothing.
        let rewrite = |sim: &mut crate::Simulation| {
            let GameState {
                world, animation, ..
            } = &mut sim.state;
            for runtime in animation.players.values() {
                apply_buffer(world, &runtime.bindings, &runtime.pose);
            }
        };
        // The few-animators writer, then the crowd's parallel writes.
        for parallel_min in [usize::MAX, 1] {
            let (mut sim, roots) = crowd(6, parallel_min);
            for _ in 0..10 {
                update(&mut sim.state, 1.0 / 60.0);
            }
            let written = local_transforms(&sim);
            rewrite(&mut sim);
            assert_eq!(local_transforms(&sim), written, "{parallel_min}");

            // A bone that lost its `Transform` gets one back; a despawned bone is skipped
            // while the rest of its skeleton keeps animating.
            let bones = sim.state.animation.players[&roots[0]].bindings.clone();
            let (stripped, gone) = (bones[1], bones[2]);
            sim.state.world.remove::<Transform>(stripped).unwrap();
            sim.state.world.despawn_one(gone).unwrap();
            let before = *sim.state.world.get::<Transform>(bones[0]).unwrap();
            for _ in 0..5 {
                update(&mut sim.state, 1.0 / 60.0);
            }
            assert!(sim.state.world.get::<Transform>(stripped).is_some());
            assert_ne!(*sim.state.world.get::<Transform>(bones[0]).unwrap(), before);
            let written = local_transforms(&sim);
            rewrite(&mut sim);
            assert_eq!(local_transforms(&sim), written, "{parallel_min}");
        }
    }

    /// The crowd's list of bones to write is kept while the same animators step with the same
    /// bones, and listed again when either changes: every pose stays written.
    #[test]
    fn kept_pose_lists_follow_changed_animators() {
        let (mut sim, roots) = crowd(9, 1);
        let check = |sim: &mut crate::Simulation, what: &str| {
            update(&mut sim.state, 1.0 / 60.0);
            let GameState {
                world, animation, ..
            } = &mut sim.state;
            let before: Vec<Transform> = world
                .entities()
                .into_iter()
                .filter_map(|e| world.get::<Transform>(e).map(|t| *t))
                .collect();
            for runtime in animation.players.values() {
                apply_buffer(world, &runtime.bindings, &runtime.pose);
            }
            let after: Vec<Transform> = world
                .entities()
                .into_iter()
                .filter_map(|e| world.get::<Transform>(e).map(|t| *t))
                .collect();
            assert_eq!(before, after, "{what}");
        };
        for _ in 0..3 {
            check(&mut sim, "steady");
        }
        let listed = sim.state.animation.pose_targets.listed.clone();
        check(&mut sim, "steady again");
        assert_eq!(sim.state.animation.pose_targets.listed, listed);
        // Another clip moves other bones.
        play_on_layer(&mut sim.state, roots[4], 0, "walk", true, 1.0).unwrap();
        check(&mut sim, "switched clip");
        play_on_layer(&mut sim.state, roots[4], 0, "bend", true, 1.0).unwrap();
        check(&mut sim, "switched back");
        // An animator stops stepping, then steps again.
        sim.state
            .world
            .insert(roots[2], ember_core::Inactive::default())
            .unwrap();
        check(&mut sim, "paused animator");
        assert_eq!(sim.state.animation.pose_targets.listed.len(), 8);
        sim.state
            .world
            .remove::<ember_core::Inactive>(roots[2])
            .unwrap();
        check(&mut sim, "resumed animator");
        check(&mut sim, "steady after the changes");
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
        // A single-key pose clip is valid.
        let pose = clip_from_gltf(&anim(vec![channel(0, vec![0.0], vec![1.0, 2.0, 3.0])]), 3);
        assert_eq!(pose.unwrap().duration(), 0.0);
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
