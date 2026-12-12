//! The animation retargeting tool: one model's clips played on another model's skeleton,
//! set up, checked side by side and baked, without play mode.
//!
//! Retargeting itself is the runtime's ([`ember_runtime::ember_animation::retarget_clip`]):
//! a model lists other models in its import settings (`animation_sources`) and their clips
//! are retargeted onto its skeleton when it loads. Setting that up by editing a list in the
//! import settings and pressing Play to see the result is not how artists work; Unreal's IK
//! Retargeter and Unity's Avatar mapping show both characters next to each other while the
//! bones are matched. This module is that tool's model:
//!
//! * **Preview** ([`RetargetPreview`]): a private world (floor, studio light, no scene
//!   touched) with the source model on the left playing a clip natively and the target
//!   model on the right playing the same clip retargeted with the bone map being edited.
//!   Both are posed at the same time every step, so they move in lockstep and can be
//!   scrubbed together. The retargeted clips come from
//!   [`ember_runtime::animation::retargeted_library`], built from the unsaved settings and
//!   handed to the preview's animation system, so every bone-map pick shows immediately.
//! * **Apply** ([`EditorCore::use_animation_source`]): stores the source in the target's
//!   import settings, after which every instance of the target plays the clips.
//! * **Bake** ([`EditorCore::bake_retargeted_clips`]): writes the retargeted clips to a
//!   `.glb` of their own holding the target's skeleton (nodes, no meshes) and the clips, as
//!   Unreal's "export retargeted animations" makes new sequences. The file plays on the
//!   target with every bone matching by name, no longer depends on the source model, and
//!   can be borrowed by other models built like the target. One undo step.
//!
//! The GUI (`gui::retarget_ui`) and the `retarget.*` RPC methods drive the same functions.

use std::sync::Arc;

use ember_runtime::animation::{self, ClipLibrary, RetargetReport, retargeted_library};
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::import_settings::{AnimationSource, MAX_ANIMATION_SOURCES};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{Animator, EntityId, MeshRenderer, Skin, Transform, World};
use ember_runtime::ember_animation::{Interpolation, Property};
use ember_runtime::renderer::glb::{GlbBuilder, GlbChannel, GlbNode};
use ember_runtime::renderer::gltf_import::{GltfAnimationPath, GltfInterpolation};
use ember_runtime::state::{DebugLine, GameState};
use serde::Serialize;

use super::anim_preview::{MAX_STEP, SPEED_RANGE, skeleton_lines, stage_settings, stage_world};
use super::{EditorCore, EditorError, EditorResult, ModelImportSettings, invalid};

/// Which of the two models.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// The model the clips come from (left).
    Source,
    /// The model they are retargeted onto (right).
    Target,
}

/// The state of the retarget preview, as the RPC method reports it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RetargetInfo {
    /// The model the clips are retargeted onto.
    pub target: String,
    /// The model the clips come from.
    pub source: String,
    /// The clip shown.
    pub clip: String,
    /// Its time (seconds).
    pub time: f32,
    /// Its length (seconds).
    pub duration: f32,
    /// Whether time runs.
    pub playing: bool,
    /// Playback speed.
    pub speed: f32,
    /// The source's clips taken (all of them when the source lists none).
    pub clips: Vec<String>,
    /// The clips that retargeted (a clip moving no matched bone is missing).
    pub retargeted: Vec<String>,
    /// How many of the target's bones follow a source bone.
    pub matched: usize,
    /// The target's bones with the source bone driving each (see [`RetargetReport`]).
    pub bones: Vec<(String, Option<String>)>,
    /// The source's bones, for matching by hand.
    pub source_bones: Vec<String>,
    /// Problems with the map and the clips.
    pub warnings: Vec<String>,
}

/// Clips baked by [`EditorCore::bake_retargeted_clips`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RetargetBake {
    /// The `.glb` written.
    pub path: String,
    /// The clips in it.
    pub clips: Vec<String>,
    /// Problems met while retargeting (clips left out and why).
    pub warnings: Vec<String>,
}

/// The side-by-side retarget preview (see the module docs).
pub struct RetargetPreview {
    /// The model the clips are retargeted onto.
    pub target: String,
    /// Where the clips come from: the model, the clips taken and the bone map.
    pub source: AnimationSource,
    /// The clip shown.
    pub clip: String,
    /// Whether time runs.
    pub playing: bool,
    /// Playback speed (multiplies time).
    pub speed: f32,
    time: f32,
    /// The source's clips taken, with their lengths.
    clips: Vec<(String, f32)>,
    retargeted: Vec<String>,
    report: RetargetReport,
    warnings: Vec<String>,
    state: GameState,
    roots: [EntityId; 2],
    frame: (Vec3, f32),
}

impl std::fmt::Debug for RetargetPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetargetPreview")
            .field("target", &self.target)
            .field("source", &self.source)
            .field("clip", &self.clip)
            .field("time", &self.time)
            .finish_non_exhaustive()
    }
}

impl RetargetPreview {
    /// The preview's world (what the viewport draws).
    pub fn world(&self) -> &World {
        &self.state.world
    }

    /// The preview's scene settings (sky, exposure).
    pub fn settings(&self) -> &SceneSettings {
        &self.state.settings
    }

    /// The root entity of one model.
    pub fn root(&self, side: Side) -> EntityId {
        match side {
            Side::Source => self.roots[0],
            Side::Target => self.roots[1],
        }
    }

    /// The centre and radius of the area both models stand in (for the camera).
    pub fn frame(&self) -> (Vec3, f32) {
        self.frame
    }

    /// The source's clips taken, with their lengths.
    pub fn clips(&self) -> &[(String, f32)] {
        &self.clips
    }

    /// Whether `clip` retargeted onto the target.
    pub fn is_retargeted(&self, clip: &str) -> bool {
        self.retargeted.iter().any(|c| c == clip)
    }

    /// The bone match (target bones with their source bone, the source's bones).
    pub fn report(&self) -> &RetargetReport {
        &self.report
    }

    /// Problems with the map and the clips.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The time shown (seconds).
    pub fn time(&self) -> f32 {
        self.time
    }

    /// The length of the clip shown (seconds; 0 without one).
    pub fn duration(&self) -> f32 {
        self.clips
            .iter()
            .find(|(n, _)| *n == self.clip)
            .map_or(0.0, |(_, d)| *d)
    }

    /// Advances by `dt` seconds of editor time (times the speed, at most [`MAX_STEP`])
    /// when playing, looping the clip.
    pub fn step(&mut self, dt: f32) {
        if !self.playing || !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let duration = self.duration();
        let t = self.time + dt.min(MAX_STEP) * self.speed;
        self.time = if duration > 0.0 { t % duration } else { 0.0 };
        self.pose();
    }

    /// Shows both models at `time` seconds (clamped to the clip; the preview pauses).
    ///
    /// # Errors
    /// A non-finite time.
    pub fn seek(&mut self, time: f32) -> EditorResult<()> {
        if !time.is_finite() {
            return Err(invalid(format!("time must be finite, got {time}")));
        }
        self.time = time.clamp(0.0, self.duration());
        self.playing = false;
        self.pose();
        Ok(())
    }

    /// Shows another of the source's clips, from its start.
    ///
    /// # Errors
    /// A clip the source does not lend.
    pub fn set_clip(&mut self, clip: &str) -> EditorResult<()> {
        if !self.clips.iter().any(|(n, _)| n == clip) {
            return Err(invalid(format!(
                "{} lends no clip \"{clip}\" (available: {})",
                self.source.model,
                self.clips
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if clip != self.clip {
            self.clip = clip.to_string();
            self.time = 0.0;
            self.pose();
        }
        Ok(())
    }

    /// Sets the playback speed (clamped to [`SPEED_RANGE`]).
    pub fn set_speed(&mut self, speed: f32) {
        if speed.is_finite() {
            self.speed = speed.clamp(SPEED_RANGE.0, SPEED_RANGE.1);
        }
    }

    /// The bones as lines in `color`, for the skeleton display: with `skinned`, the joints
    /// of both models' skins; always, the node hierarchy of a model that draws nothing (an
    /// animation-only file such as baked clips or a Mixamo export "without skin"), which
    /// would otherwise not show at all.
    pub fn skeleton_lines(&self, color: Vec4, skinned: bool) -> Vec<DebugLine> {
        let world = &self.state.world;
        let mut lines = if skinned {
            skeleton_lines(world, color)
        } else {
            Vec::new()
        };
        for &root in &self.roots {
            let nodes = world.descendants(root);
            let draws = nodes.iter().any(|&id| {
                world.get::<MeshRenderer>(id).is_some() || world.get::<Skin>(id).is_some()
            });
            if draws {
                continue;
            }
            // Lines start below the file's top-level nodes: those are the rig's container
            // (`Armature`, `root`), not bones.
            let below_top = |p: EntityId| p != root && world.parent(p) != Some(root);
            for &id in &nodes {
                if let Some(parent) = world.parent(id).filter(|&p| below_top(p)) {
                    lines.push(DebugLine {
                        a: world.global_transform(parent).translation(),
                        b: world.global_transform(id).translation(),
                        color,
                    });
                }
            }
        }
        lines
    }

    /// The preview's state for the RPC method.
    pub fn info(&self) -> RetargetInfo {
        RetargetInfo {
            target: self.target.clone(),
            source: self.source.model.clone(),
            clip: self.clip.clone(),
            time: self.time,
            duration: self.duration(),
            playing: self.playing,
            speed: self.speed,
            clips: self.clips.iter().map(|(n, _)| n.clone()).collect(),
            retargeted: self.retargeted.clone(),
            matched: self
                .report
                .bones
                .iter()
                .filter(|(_, s)| s.is_some())
                .count(),
            bones: self.report.bones.clone(),
            source_bones: self.report.source_bones.clone(),
            warnings: self.warnings.clone(),
        }
    }

    /// Poses both models at the current time. A model without the clip (the target when
    /// it did not retarget) keeps its rest pose.
    fn pose(&mut self) {
        if self.clip.is_empty() {
            return;
        }
        let _ = animation::seek(&mut self.state, self.roots[0], &self.clip, self.time);
        if self.is_retargeted(&self.clip) {
            let clip = self.clip.clone();
            let _ = animation::seek(&mut self.state, self.roots[1], &clip, self.time);
        }
    }
}

/// The bounds of a model's nodes relative to its root (`lo`, `hi`), reaching down to the
/// floor; a small box around the root when it has no nodes with a finite position.
fn model_bounds(world: &World, root: EntityId) -> (Vec3, Vec3) {
    let origin = world.global_transform(root).translation();
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for id in std::iter::once(root).chain(world.descendants(root)) {
        let p = world.global_transform(id).translation() - origin;
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (Vec3::splat(-0.25), Vec3::splat(0.25));
    }
    lo.y = lo.y.min(0.0);
    // Bones are points: a margin for the flesh around them.
    let pad = ((hi - lo).max_element() * 0.1).max(0.05);
    (lo - Vec3::splat(pad), hi + Vec3::splat(pad))
}

/// The animator of a preview model: plays `clip` in place, no graph, no drivers.
fn preview_animator(base: Animator, clip: &str) -> Animator {
    Animator {
        graph: String::new(),
        autoplay: clip.to_string(),
        looping: true,
        root_motion: false,
        speed: 1.0,
        drivers: Vec::new(),
        ..base
    }
}

/// A `.glb` holding the nodes of `library` (names, hierarchy, rest pose; no meshes) and its
/// clips. Morph-weight channels are left out (there are no meshes to carry them).
///
/// # Errors
/// The file cannot be assembled.
pub fn clips_glb(library: &ClipLibrary) -> Result<Vec<u8>, String> {
    let n = library.node_count();
    let parents = library.node_parents();
    let mut children = vec![Vec::new(); n];
    let mut roots = Vec::new();
    for (i, p) in parents.iter().enumerate().take(n) {
        match p {
            Some(p) if *p < n => children[*p].push(i),
            _ => roots.push(i),
        }
    }
    let mut b = GlbBuilder::new();
    for (i, (rest, kids)) in library.rest().iter().zip(children).enumerate() {
        b.add_node(GlbNode {
            name: library.node_names().get(i).cloned().unwrap_or_default(),
            translation: rest.translation.to_array(),
            rotation: rest.rotation.to_array(),
            scale: rest.scale.to_array(),
            children: kids,
            ..GlbNode::default()
        });
    }
    b.set_scene_roots(roots);
    for clip in library.clips() {
        let channels: Vec<GlbChannel> = clip
            .channels()
            .iter()
            .filter_map(|c| {
                let path = match c.property() {
                    Property::Translation => GltfAnimationPath::Translation,
                    Property::Rotation => GltfAnimationPath::Rotation,
                    Property::Scale => GltfAnimationPath::Scale,
                    Property::Weights => return None,
                };
                let interpolation = match c.interpolation() {
                    Interpolation::Step => GltfInterpolation::Step,
                    Interpolation::Linear => GltfInterpolation::Linear,
                    Interpolation::CubicSpline => GltfInterpolation::CubicSpline,
                };
                Some(GlbChannel {
                    node: c.target(),
                    path,
                    interpolation,
                    times: c.times().to_vec(),
                    values: c.values().to_vec(),
                })
            })
            .collect();
        if !channels.is_empty() {
            b.add_animation(clip.name(), &channels);
        }
    }
    b.to_glb().map_err(|e| e.to_string())
}

/// The file stem of a project path (`assets/chars/hero.glb` → `hero`).
fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

impl EditorCore {
    /// `source` checked: a glTF model that is not `target` (normalized, sanitized).
    fn retarget_source(
        &self,
        target: &str,
        source: &AnimationSource,
    ) -> EditorResult<AnimationSource> {
        let source = source
            .clone()
            .sanitized()
            .ok_or_else(|| invalid(format!("`{}` is not a glTF model path", source.model)))?;
        if source.model == target {
            return Err(invalid(format!(
                "{target} cannot retarget its own animations: pick another source model"
            )));
        }
        for model in [target, source.model.as_str()] {
            if !self.assets.exists(model) {
                return Err(invalid(format!("`{model}` does not exist")));
            }
        }
        Ok(source)
    }

    /// Opens (or updates) the retarget preview: `source`'s clips played on `source.model`
    /// and, retargeted with `source`'s bone map, on `target`, side by side. An open preview
    /// of the same models keeps its clip, time and speed; `clip` picks the clip shown
    /// (default: the current one, else the first).
    ///
    /// # Errors
    /// A model that is missing or cannot be loaded, the same model twice, a source
    /// without clips, an unknown `clip`.
    pub fn open_retarget(
        &mut self,
        target: &str,
        source: &AnimationSource,
        clip: Option<&str>,
    ) -> EditorResult<&mut RetargetPreview> {
        let target = normalize_path(target).map_err(|e| invalid(e.to_string()))?;
        let source = self.retarget_source(&target, source)?;
        let current = self
            .retarget
            .as_ref()
            .is_some_and(|p| p.target == target && p.source == source);
        if !current {
            let previous = self.retarget.take();
            let mut preview = self.build_retarget(&target, source)?;
            if let Some(old) = previous.filter(|o| o.target == preview.target) {
                preview.playing = old.playing;
                preview.speed = old.speed;
                if old.source.model == preview.source.model
                    && preview.clips.iter().any(|(n, _)| *n == old.clip)
                {
                    preview.clip = old.clip;
                    preview.time = old.time.min(preview.duration());
                }
            }
            preview.pose();
            self.retarget = Some(preview);
        }
        let preview = self
            .retarget
            .as_mut()
            .ok_or_else(|| EditorError::State("retarget preview vanished".into()))?;
        if let Some(clip) = clip {
            preview.set_clip(clip)?;
        }
        Ok(preview)
    }

    /// Builds the preview world (see [`RetargetPreview`]).
    fn build_retarget(
        &mut self,
        target: &str,
        source: AnimationSource,
    ) -> EditorResult<RetargetPreview> {
        let report = self.retarget_report(target, &source)?;
        let library = retargeted_library(self.assets.as_ref(), target, &source).map_err(invalid)?;
        let source_library = self.preview_library(&source.model)?;
        let clips: Vec<(String, f32)> = report
            .clips
            .iter()
            .filter(|c| source.clips.is_empty() || source.clips.contains(c))
            .filter_map(|c| {
                let i = source_library.clip_index(c)?;
                Some((c.clone(), source_library.clips()[i].duration()))
            })
            .collect();
        let Some((first, _)) = clips.first().cloned() else {
            return Err(invalid(format!(
                "{} has no animations to retarget",
                source.model
            )));
        };
        let source_plan = self.model_import_plan(&source.model)?;
        let target_plan = self.model_import_plan(target)?;

        let mut world = World::new();
        stage_world(&mut world);
        let (s_root, _) = source_plan.instantiate_nodes(&mut world, Some(Transform::default()));
        let (t_root, t_ids) = target_plan.instantiate_nodes(&mut world, Some(Transform::default()));
        world.update_global_transforms();
        // Side by side, the source on the left (seen from the front, +Z), a gap between.
        let (s_lo, s_hi) = model_bounds(&world, s_root);
        let (t_lo, t_hi) = model_bounds(&world, t_root);
        let gap = 0.15 * (s_hi.y - s_lo.y).max(t_hi.y - t_lo.y).max(0.5);
        let s_x = -gap * 0.5 - s_hi.x;
        let t_x = gap * 0.5 - t_lo.x;
        for (root, x) in [(s_root, s_x), (t_root, t_x)] {
            if let Some(mut t) = world.get::<Transform>(root).map(|t| *t) {
                t.translation.x += x;
                let _ = world.insert(root, t);
            }
        }
        let lo = (s_lo + Vec3::X * s_x).min(t_lo + Vec3::X * t_x);
        let hi = (s_hi + Vec3::X * s_x).max(t_hi + Vec3::X * t_x);
        let frame = ((lo + hi) * 0.5, ((hi - lo).length() * 0.5).max(0.1));

        let s_animator = world
            .get::<Animator>(s_root)
            .map(|a| (*a).clone())
            .ok_or_else(|| invalid(format!("{} has no animations", source.model)))?;
        let t_animator = world
            .get::<Animator>(t_root)
            .map(|a| (*a).clone())
            .unwrap_or_else(|| Animator::new(target, t_ids));
        let retargeted = library.clip_names();
        let t_clip = if retargeted.contains(&first) {
            first.clone()
        } else {
            String::new()
        };
        world
            .insert(s_root, preview_animator(s_animator, &first))
            .map_err(|e| invalid(e.to_string()))?;
        world
            .insert(t_root, preview_animator(t_animator, &t_clip))
            .map_err(|e| invalid(e.to_string()))?;
        world.update_global_transforms();

        let mut warnings = report.warnings.clone();
        for w in library.warnings() {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
        let mut state = GameState::new(
            world,
            stage_settings(),
            self.assets.clone(),
            Audio::silent(),
        );
        state.animation.provide_library(target, Arc::new(library));
        animation::update(&mut state, 0.0);
        state.world.update_global_transforms();
        Ok(RetargetPreview {
            target: target.to_string(),
            source,
            clip: first,
            playing: true,
            speed: 1.0,
            time: 0.0,
            clips,
            retargeted,
            report,
            warnings,
            state,
            roots: [s_root, t_root],
            frame,
        })
    }

    /// The open retarget preview.
    pub fn retarget_preview(&self) -> Option<&RetargetPreview> {
        self.retarget.as_ref()
    }

    /// The open retarget preview, to change it.
    pub fn retarget_preview_mut(&mut self) -> Option<&mut RetargetPreview> {
        self.retarget.as_mut()
    }

    /// Closes the retarget preview. Returns whether one was open.
    pub fn close_retarget(&mut self) -> bool {
        self.retarget.take().is_some()
    }

    /// Where [`Self::bake_retargeted_clips`] writes by default: next to the target,
    /// `<target>_from_<source>.glb`.
    pub fn default_bake_path(target: &str, source: &str) -> String {
        let dir = target.rsplit_once('/').map_or("", |(d, _)| d);
        let name = format!("{}_from_{}.glb", stem(target), stem(source));
        if dir.is_empty() {
            name
        } else {
            format!("{dir}/{name}")
        }
    }

    /// Writes `source`'s clips retargeted onto `target` to a `.glb` of their own (`out`,
    /// default [`Self::default_bake_path`]; an existing file is replaced): the target's
    /// skeleton and the clips, which play on the target (and on models built like it) by
    /// borrowing them, matching every bone by name. One undo step.
    ///
    /// # Errors
    /// See [`Self::open_retarget`]; `out` not a `.glb` path or one of the two models; no
    /// clip retargets; play mode.
    pub fn bake_retargeted_clips(
        &mut self,
        target: &str,
        source: &AnimationSource,
        out: Option<&str>,
    ) -> EditorResult<RetargetBake> {
        let target = normalize_path(target).map_err(|e| invalid(e.to_string()))?;
        let source = self.retarget_source(&target, source)?;
        let path = match out {
            Some(p) => normalize_path(p).map_err(|e| invalid(e.to_string()))?,
            None => Self::default_bake_path(&target, &source.model),
        };
        if !path.to_ascii_lowercase().ends_with(".glb") {
            return Err(invalid(format!(
                "baked clips are written to a .glb, not `{path}`"
            )));
        }
        if path == target || path == source.model {
            return Err(invalid(format!(
                "`{path}` is one of the models: bake to another file"
            )));
        }
        let library =
            retargeted_library(self.assets.as_ref(), &target, &source).map_err(invalid)?;
        if library.clips().is_empty() {
            return Err(invalid(format!(
                "no clip of {} retargets onto {target}: {}",
                source.model,
                library.warnings().join("; ")
            )));
        }
        let glb = clips_glb(&library).map_err(invalid)?;
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        self.edit_assets(
            &format!("Bake retargeted clips to {name}"),
            |_, _, files| files.write(&path, &glb),
        )?;
        Ok(RetargetBake {
            path,
            clips: library.clip_names(),
            warnings: library.warnings().to_vec(),
        })
    }

    /// Makes `target` play `source`'s clips everywhere: stores `source` in its import
    /// settings (`animation_sources`), in place of an entry for the same model or for
    /// `replacing` (a source it took the clips from before, e.g. the model baked clips came
    /// from). Returns the stored settings.
    ///
    /// # Errors
    /// See [`Self::set_model_import_settings`]; the source is the target; too many sources.
    pub fn use_animation_source(
        &mut self,
        target: &str,
        source: &AnimationSource,
        replacing: Option<&str>,
    ) -> EditorResult<ModelImportSettings> {
        let target = normalize_path(target).map_err(|e| invalid(e.to_string()))?;
        let source = self.retarget_source(&target, source)?;
        let replacing = replacing
            .map(normalize_path)
            .transpose()
            .map_err(|e| invalid(e.to_string()))?;
        let mut settings = self.model_import_settings_for_edit(&target)?;
        let model = source.model.clone();
        let replaced = |s: &AnimationSource| {
            s.model == model || replacing.as_deref() == Some(s.model.as_str())
        };
        match settings.animation_sources.iter().position(replaced) {
            Some(i) => {
                settings.animation_sources[i] = source;
                let mut i = i + 1;
                while i < settings.animation_sources.len() {
                    if replaced(&settings.animation_sources[i]) {
                        settings.animation_sources.remove(i);
                    } else {
                        i += 1;
                    }
                }
            }
            None if settings.animation_sources.len() >= MAX_ANIMATION_SOURCES => {
                return Err(invalid(format!(
                    "{target} already borrows from {MAX_ANIMATION_SOURCES} models: remove one first"
                )));
            }
            None => settings.animation_sources.push(source),
        }
        self.set_model_import_settings(&target, settings)
    }
}

#[cfg(test)]
#[path = "retarget_tests.rs"]
mod tests;
