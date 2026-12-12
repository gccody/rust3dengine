//! Sequence assets in the editor: creating `.sequence` files, reading and writing them as
//! undoable file changes, keying the scene's current values into them, and previewing a
//! sequence in the viewport while the timeline scrubs.
//!
//! **Keying** reads what the scene holds now (an entity's local transform, a numeric field
//! of one of its components through JSON reflection, a scene setting) and stores it as keys
//! at the playhead, creating the track the first time, as Unreal's Sequencer does with its
//! key buttons. The functions are pure ([`key_transform`], [`key_property`],
//! [`key_setting`]) so the timeline panel keys into the sequence it is editing and the RPC
//! server keys into the file through [`EditorCore`].
//!
//! **Preview** never touches the edited scene. The inspector writes whole components, so a
//! sampled value written into the scene would be saved by the next unrelated edit of the
//! same component. Instead the preview keeps its own copy of the scene
//! ([`SequencePreview`]), follows the scene's edits through the world's change log, and
//! writes the sequence's values at the playhead into that copy; the viewport renders the
//! copy (and, with the camera locked, looks through the sequence's camera cuts). An entity
//! edited while previewing shows its edited values until the playhead or the sequence
//! changes, so a dragged object moves under the mouse before it is keyed, as in Unreal.

use std::collections::BTreeSet;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::changes::{ChangeCursor, Changes};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::sequence::{
    CameraCut, CameraCutTrack, Curve, Interp, MAX_CHANNELS, MAX_ITEMS, MAX_SEQUENCE_BYTES,
    MAX_TRACKS, PropertyTrack, SCENE_SETTINGS, Sequence, Track, TrackKind, TrackValue,
    TransformTrack, apply_property, apply_settings_property, apply_transform, blended_camera,
    entity_path, field_values, parse_sequence, resolve_path, sequence_path, sequence_to_ron,
};
use ember_runtime::core::{Animator, ComponentKind, EntityId, SequencePlayer, Transform, World};
use ember_runtime::renderer::CameraDesc;
use serde::Serialize;

use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// What [`EditorCore::write_sequence`] reports.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SequenceWrite {
    /// The normalized sequence path.
    pub path: String,
    /// Whether the file changed.
    pub changed: bool,
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The track path of `id` (see [`entity_path`]), or why it cannot be addressed.
///
/// # Errors
/// A message asking for a name when the entity has none or shares its path.
pub fn target_path(world: &World, id: EntityId) -> Result<String, String> {
    if !world.contains(id) {
        return Err(format!("entity {id} does not exist"));
    }
    entity_path(world, id).ok_or_else(|| {
        format!(
            "\"{}\" cannot be found by name from a sequence: give it a name of its own (without `/`) that no sibling shares",
            world.name(id)
        )
    })
}

/// The index of the first track for `target` whose kind `matches`, adding `make()` (named
/// `name`) at the end when there is none.
fn track_for(
    seq: &mut Sequence,
    target: &str,
    name: &str,
    matches: impl Fn(&TrackKind) -> bool,
    make: impl FnOnce() -> TrackKind,
) -> Result<usize, String> {
    if let Some(i) = seq
        .tracks
        .iter()
        .position(|t| t.target == target && matches(&t.kind))
    {
        return Ok(i);
    }
    if seq.tracks.len() >= MAX_TRACKS {
        return Err(format!("a sequence holds at most {MAX_TRACKS} tracks"));
    }
    seq.tracks.push(Track {
        name: name.to_string(),
        target: target.to_string(),
        muted: false,
        kind: make(),
    });
    Ok(seq.tracks.len() - 1)
}

/// Sets a key on `curve` at `time`, with the interpolation of the key before it (Ease on an
/// empty curve). Refuses a curve that is full.
fn set_key(curve: &mut Curve, time: f32, value: f32) -> Result<(), String> {
    if curve.key_at(time).is_none() && curve.keys.len() >= ember_runtime::core::sequence::MAX_KEYS {
        return Err("the curve is full".into());
    }
    let interp = curve
        .keys
        .iter()
        .rev()
        .find(|k| k.time <= time)
        .or(curve.keys.first())
        .map_or(Interp::Ease, |k| k.interp);
    curve.set_key(time, value, interp);
    Ok(())
}

/// `angle` turned by whole turns to lie within half a turn of `near` (so a key never makes
/// the interpolation spin the long way round).
fn unwrap_degrees(angle: f32, near: Option<f32>) -> f32 {
    match near {
        Some(n) if n.is_finite() => angle + ((n - angle) / 360.0).round() * 360.0,
        _ => angle,
    }
}

/// Keys `id`'s local transform (all nine channels) at `time` into its transform track,
/// creating the track. Returns the track index.
///
/// # Errors
/// A message when the entity cannot be addressed, has no transform, or a limit is reached.
pub fn key_transform(
    seq: &mut Sequence,
    world: &World,
    id: EntityId,
    time: f32,
) -> Result<usize, String> {
    let target = target_path(world, id)?;
    let t = world
        .get::<Transform>(id)
        .map(|t| *t)
        .ok_or_else(|| format!("\"{}\" has no transform", world.name(id)))?;
    let time = seq.snap(time);
    let i = track_for(
        seq,
        &target,
        &world.name(id),
        |k| matches!(k, TrackKind::Transform(_)),
        || TrackKind::Transform(TransformTrack::default()),
    )?;
    let TrackKind::Transform(tr) = &mut seq.tracks[i].kind else {
        return Err("not a transform track".into());
    };
    let euler = t.euler_degrees();
    for axis in 0..3 {
        set_key(&mut tr.position[axis], time, t.translation[axis])?;
        let near = tr.rotation[axis].sample(time);
        set_key(
            &mut tr.rotation[axis],
            time,
            unwrap_degrees(euler[axis], near),
        )?;
        set_key(&mut tr.scale[axis], time, t.scale[axis])?;
    }
    Ok(i)
}

/// Keys field `field` (a dot path) of `id`'s `component` at `time` with its current value,
/// creating the property track. Returns the track index.
///
/// # Errors
/// A message when the entity cannot be addressed, lacks the component, or the field is not
/// a number or a vector of 2–4 numbers.
pub fn key_property(
    seq: &mut Sequence,
    world: &World,
    id: EntityId,
    component: &str,
    field: &str,
    time: f32,
) -> Result<usize, String> {
    let target = target_path(world, id)?;
    let kind = ComponentKind::from_name(component)
        .ok_or_else(|| format!("unknown component `{component}`"))?;
    let json = world
        .get_component_json(id, kind)
        .map_err(|e| e.to_string())?;
    let values = field_values(&json, field)
        .filter(|v| (1..=MAX_CHANNELS).contains(&v.len()) && v.iter().all(|x| x.is_finite()))
        .ok_or_else(|| {
            format!("`{field}` of {component} is not a number or a vector of 2 to 4 numbers")
        })?;
    let name = format!("{} {field}", world.name(id));
    key_values(seq, &target, &name, component, field, &values, time)
}

/// Keys scene setting `field` (a dot path into the scene settings, such as
/// `environment.exposure_ev`) at `time`. Returns the track index.
///
/// # Errors
/// A message when the field is not a number or a vector of 2–4 numbers.
pub fn key_setting(
    seq: &mut Sequence,
    settings: &SceneSettings,
    field: &str,
    time: f32,
) -> Result<usize, String> {
    let json = serde_json::to_value(settings).map_err(|e| e.to_string())?;
    let values = field_values(&json, field)
        .filter(|v| (1..=MAX_CHANNELS).contains(&v.len()) && v.iter().all(|x| x.is_finite()))
        .ok_or_else(|| {
            format!("scene setting `{field}` is not a number or a vector of 2 to 4 numbers")
        })?;
    let name = format!("Scene {field}");
    key_values(seq, "", &name, SCENE_SETTINGS, field, &values, time)
}

fn key_values(
    seq: &mut Sequence,
    target: &str,
    name: &str,
    component: &str,
    field: &str,
    values: &[f32],
    time: f32,
) -> Result<usize, String> {
    let time = seq.snap(time);
    let i = track_for(
        seq,
        target,
        name,
        |k| matches!(k, TrackKind::Property(p) if p.component == component && p.field == field),
        || {
            TrackKind::Property(PropertyTrack {
                component: component.to_string(),
                field: field.to_string(),
                channels: vec![Curve::default(); values.len()],
            })
        },
    )?;
    let TrackKind::Property(p) = &mut seq.tracks[i].kind else {
        return Err("not a property track".into());
    };
    if p.channels.len() < values.len() {
        p.channels.resize(values.len(), Curve::default());
    }
    for (c, v) in p.channels.iter_mut().zip(values) {
        set_key(c, time, *v)?;
    }
    Ok(i)
}

/// Adds a camera cut to `camera` (an entity with a Camera) at `time`, replacing a cut that
/// starts there. Returns the camera-cuts track index.
///
/// # Errors
/// A message when the entity is no camera or cannot be addressed, or the track is full.
pub fn add_camera_cut(
    seq: &mut Sequence,
    world: &World,
    camera: EntityId,
    time: f32,
    blend: f32,
) -> Result<usize, String> {
    let path = target_path(world, camera)?;
    if world.get::<ember_runtime::core::Camera>(camera).is_none() {
        return Err(format!(
            "\"{}\" has no Camera component",
            world.name(camera)
        ));
    }
    let time = seq.snap(time);
    let i = track_for(
        seq,
        "",
        "Camera Cuts",
        |k| matches!(k, TrackKind::CameraCuts(_)),
        || TrackKind::CameraCuts(CameraCutTrack::default()),
    )?;
    let TrackKind::CameraCuts(c) = &mut seq.tracks[i].kind else {
        return Err("not a camera-cuts track".into());
    };
    let blend = if blend.is_finite() {
        blend.max(0.0)
    } else {
        0.0
    };
    match c.cuts.iter_mut().find(|k| (k.start - time).abs() < 1.0e-4) {
        Some(cut) => {
            cut.camera = path;
            cut.blend = blend;
        }
        None => {
            if c.cuts.len() >= MAX_ITEMS {
                return Err(format!("a track holds at most {MAX_ITEMS} cuts"));
            }
            c.cuts.push(CameraCut {
                start: time,
                camera: path,
                blend,
            });
            c.cuts.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
    }
    Ok(i)
}

/// The lowest entity of `world` whose Sequence Player plays `path`: tracks with an empty
/// target drive it.
#[must_use]
pub fn player_of(world: &World, path: &str) -> Option<EntityId> {
    let mut players: Vec<EntityId> = world
        .ecs()
        .query::<(&ember_runtime::core::world::Uid, &SequencePlayer)>()
        .iter()
        .filter(|(_, p)| sequence_path(&p.sequence).ok().is_some_and(|p| p == path))
        .map(|(uid, _)| uid.0)
        .collect();
    players.sort();
    players.first().copied()
}

/// A copy of `src`'s entities.
fn copy_world(src: &World) -> World {
    let mut w = World::new();
    for id in src.entities() {
        if let Ok(r) = src.record(id) {
            let _ = w.set_record(&r);
        }
    }
    w.update_global_transforms();
    w
}

/// Makes entity `id` of `dst` match `src` (spawned, updated or despawned).
fn copy_entity(src: &World, dst: &mut World, id: EntityId) {
    match src.record(id) {
        Ok(r) => {
            let _ = dst.set_record(&r);
        }
        Err(_) => {
            if dst.contains(id) {
                let _ = dst.despawn_one(id);
            }
        }
    }
}

/// The editor's preview of a sequence at a time (see the module docs).
#[derive(Debug)]
pub struct SequencePreview {
    /// The sequence's path.
    pub path: String,
    /// The playhead (seconds).
    pub time: f32,
    /// The view through the sequence's camera cuts at the playhead, when it has any.
    pub camera: Option<CameraDesc>,
    /// That camera's world pose and settings (blended between two cuts).
    pub shot: Option<(Transform, ember_runtime::core::Camera)>,
    /// Why some tracks could not be shown (a missing entity, a field that is not there).
    pub warnings: Vec<String>,
    sequence: Sequence,
    world: World,
    settings: SceneSettings,
    /// The edited scene's settings the preview's settings were sampled over.
    base_settings: SceneSettings,
    /// The edited world's generation the copy was made from.
    generation: u64,
    cursor: Option<ChangeCursor>,
    /// Entities the last sample wrote (restored from the scene before the next).
    touched: BTreeSet<EntityId>,
}

impl SequencePreview {
    /// The scene as the sequence shows it.
    #[must_use]
    pub fn world(&self) -> &World {
        &self.world
    }

    /// The scene settings as the sequence shows them.
    #[must_use]
    pub fn settings(&self) -> &SceneSettings {
        &self.settings
    }

    /// Restores the entities the last sample wrote, writes the sequence's values at the
    /// playhead and finds the camera.
    fn resample(&mut self, core: &EditorCore) {
        for id in std::mem::take(&mut self.touched) {
            copy_entity(&core.world, &mut self.world, id);
        }
        self.settings = core.settings.clone();
        self.world.update_global_transforms();
        self.warnings.clear();
        let player = player_of(&core.world, &self.path);
        let find = |world: &World, target: &str| {
            if target.is_empty() {
                player
            } else {
                resolve_path(world, target)
            }
        };
        let time = self.time;
        let mut warnings = Vec::new();
        let tracks = std::mem::take(&mut self.sequence.tracks);
        for track in &tracks {
            if track.muted {
                continue;
            }
            let Some(value) = track.sample(time) else {
                continue;
            };
            if let TrackKind::Property(p) = &track.kind
                && p.component == SCENE_SETTINGS
            {
                if let TrackValue::Property(v) = &value
                    && let Err(e) = apply_settings_property(&mut self.settings, &p.field, v)
                {
                    warnings.push(format!("{}: {e}", track_title(track)));
                }
                continue;
            }
            if matches!(track.kind, TrackKind::CameraCuts(_)) {
                continue;
            }
            if matches!(track.kind, TrackKind::Audio(_) | TrackKind::Event(_)) {
                continue;
            }
            let Some(target) = find(&self.world, &track.target) else {
                warnings.push(if track.target.is_empty() {
                    format!(
                        "{}: drives the Sequence Player's entity, and no entity plays this sequence",
                        track_title(track)
                    )
                } else {
                    format!("{}: no entity at `{}`", track_title(track), track.target)
                });
                continue;
            };
            let result = match (&track.kind, &value) {
                (TrackKind::Transform(_), v) => {
                    self.touched.insert(target);
                    if apply_transform(&mut self.world, target, v) {
                        Ok(())
                    } else {
                        Err("the entity has no transform".to_string())
                    }
                }
                (TrackKind::Property(p), TrackValue::Property(v)) => {
                    self.touched.insert(target);
                    apply_property(&mut self.world, target, &p.component, &p.field, v)
                }
                (_, TrackValue::Animation { clip, time }) => self.pose(core, target, clip, *time),
                _ => Ok(()),
            };
            if let Err(e) = result {
                warnings.push(format!("{}: {e}", track_title(track)));
            }
        }
        self.sequence.tracks = tracks;
        self.world.update_global_transforms();
        self.shot = self.sequence.camera_at(time).and_then(|shot| {
            let to = find(&self.world, &shot.to);
            let from = shot.from.as_deref().and_then(|f| find(&self.world, f));
            let found = to.and_then(|to| blended_camera(&self.world, from, to, shot.blend));
            if found.is_none() {
                warnings.push(format!("Camera Cuts: no camera at `{}`", shot.to));
            }
            found
        });
        self.camera = self
            .shot
            .as_ref()
            .map(|(t, cam)| ember_runtime::render::shot_camera_desc(t, cam));
        warnings.dedup();
        self.warnings = warnings;
    }

    /// Poses `id`'s animated model with `clip` at `time`.
    fn pose(
        &mut self,
        core: &EditorCore,
        id: EntityId,
        clip: &str,
        time: f32,
    ) -> Result<(), String> {
        let animator = self
            .world
            .get::<Animator>(id)
            .map(|a| (*a).clone())
            .ok_or_else(|| "the entity has no Animator".to_string())?;
        let library = core
            .preview_library(&animator.source)
            .map_err(|e| e.to_string())?;
        let index = library
            .clip_index(clip)
            .ok_or_else(|| format!("the model has no clip `{clip}`"))?;
        let pose = ember_runtime::animation::sample_clip_pose(&library, index, time);
        self.touched.extend(animator.nodes.iter().copied());
        ember_runtime::animation::apply_pose(&mut self.world, &animator.nodes, &pose);
        Ok(())
    }
}

/// A track's name for messages.
#[must_use]
pub fn track_title(track: &Track) -> String {
    if !track.name.is_empty() {
        track.name.clone()
    } else if track.target.is_empty() {
        track.kind.label().to_string()
    } else {
        format!("{} {}", track.target, track.kind.label())
    }
}

impl EditorCore {
    /// Reads and parses the sequence `path`.
    pub fn read_sequence(&self, path: &str) -> EditorResult<Sequence> {
        let path = sequence_path(path).map_err(|e| invalid(e.to_string()))?;
        if self
            .assets
            .size(&path)
            .is_some_and(|n| n > MAX_SEQUENCE_BYTES as u64)
        {
            return Err(invalid(format!("sequence `{path}` is too large")));
        }
        let bytes = self
            .assets
            .read(&path)
            .map_err(|e| invalid(e.to_string()))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| invalid(format!("sequence `{path}` is not UTF-8 text")))?;
        parse_sequence(&text).map_err(|e| invalid(format!("{path}: {e}")))
    }

    /// Writes `seq` to `path` (sorted) as one undo step labelled `label` (empty: "Edit
    /// <file>"). Sequences that break a limit are refused.
    pub fn write_sequence(
        &mut self,
        path: &str,
        seq: &Sequence,
        label: &str,
    ) -> EditorResult<SequenceWrite> {
        let path = sequence_path(path).map_err(|e| invalid(e.to_string()))?;
        let mut seq = seq.clone();
        seq.sort();
        seq.check().map_err(|e| invalid(e.to_string()))?;
        let text = sequence_to_ron(&seq).map_err(|e| invalid(e.to_string()))?;
        if text.len() > MAX_SEQUENCE_BYTES {
            return Err(invalid(format!(
                "the sequence is too large ({} bytes, at most {MAX_SEQUENCE_BYTES})",
                text.len()
            )));
        }
        let before = self.assets.read(&path).ok();
        let changed = before.as_deref() != Some(text.as_bytes());
        if changed {
            self.write_asset_text(&path, &text)?;
            let label = if label.is_empty() {
                format!("Edit {}", file_name(&path))
            } else {
                label.to_string()
            };
            let file = FileChange {
                path: path.clone(),
                before,
                after: Some(text.into_bytes()),
            };
            if let Some(change) = Change::files_only(label, vec![file]) {
                self.history.push(change);
            }
        }
        Ok(SequenceWrite { path, changed })
    }

    /// Creates the sequence `path` (an empty five-second sequence at 30 fps, or `seq`).
    /// Fails when the file exists. Undoable.
    pub fn create_sequence(&mut self, path: &str, seq: Option<&Sequence>) -> EditorResult<String> {
        let path = sequence_path(path).map_err(|e| invalid(e.to_string()))?;
        if self.assets.exists(&path) {
            return Err(invalid(format!("`{path}` already exists")));
        }
        let seq = seq.cloned().unwrap_or_default();
        let label = format!("Create {}", file_name(&path));
        self.write_sequence(&path, &seq, &label)?;
        self.log.info("editor", format!("created sequence {path}"));
        Ok(path)
    }

    /// Reads sequence `path`, lets `f` change it, and writes it as one undo step `label`.
    pub fn edit_sequence<T>(
        &mut self,
        path: &str,
        label: &str,
        f: impl FnOnce(&mut Sequence, &EditorCore) -> Result<T, String>,
    ) -> EditorResult<T> {
        let mut seq = self.read_sequence(path)?;
        let out = f(&mut seq, self).map_err(invalid)?;
        self.write_sequence(path, &seq, label)?;
        Ok(out)
    }

    /// Shows sequence `seq` (the file `path`, possibly with unsaved edits) at `time` in the
    /// viewport (see the module docs). Only in edit mode.
    pub fn preview_sequence(&mut self, path: &str, seq: &Sequence, time: f32) -> EditorResult<()> {
        if self.play.is_some() {
            self.sequence_preview = None;
            return Err(EditorError::State(
                "the running game plays sequences itself; stop it to preview".into(),
            ));
        }
        if !time.is_finite() {
            return Err(invalid(format!("time must be finite, got {time}")));
        }
        let path = sequence_path(path).map_err(|e| invalid(e.to_string()))?;
        let time = time.clamp(0.0, seq.duration.max(0.0));
        let mut preview = match self.sequence_preview.take() {
            Some(p) if p.generation == self.world.generation() => p,
            _ => {
                let (_, cursor) = self.world.changes_since(None);
                SequencePreview {
                    path: path.clone(),
                    time,
                    camera: None,
                    shot: None,
                    warnings: Vec::new(),
                    sequence: seq.clone(),
                    world: copy_world(&self.world),
                    settings: self.settings.clone(),
                    base_settings: self.settings.clone(),
                    generation: self.world.generation(),
                    cursor: Some(cursor),
                    touched: BTreeSet::new(),
                }
                .resampled(self)
            }
        };
        // The scene's edits since the last frame reach the copy.
        let (changes, cursor) = self.world.changes_since(preview.cursor);
        preview.cursor = Some(cursor);
        match changes {
            Changes::All => {
                preview.world = copy_world(&self.world);
                preview.touched.clear();
                preview.base_settings = self.settings.clone();
                preview.path = path;
                preview.time = time;
                preview.sequence = seq.clone();
                preview.resample(self);
            }
            Changes::Entities(ids) => {
                for id in &ids {
                    copy_entity(&self.world, &mut preview.world, *id);
                }
                if !ids.is_empty() {
                    preview.world.update_global_transforms();
                }
                let settings_changed = preview.base_settings != self.settings;
                if preview.path != path
                    || preview.time != time
                    || preview.sequence != *seq
                    || settings_changed
                {
                    preview.path = path;
                    preview.time = time;
                    preview.sequence = seq.clone();
                    preview.base_settings = self.settings.clone();
                    preview.resample(self);
                }
            }
        }
        self.sequence_preview = Some(preview);
        Ok(())
    }

    /// Ends the sequence preview: the viewport shows the scene again.
    pub fn end_sequence_preview(&mut self) {
        self.sequence_preview = None;
        self.stop_sequence_audio();
    }

    /// The sequence preview, when one is shown (edit mode only).
    #[must_use]
    pub fn sequence_preview(&self) -> Option<&SequencePreview> {
        self.sequence_preview
            .as_ref()
            .filter(|_| self.play.is_none())
    }
}

impl SequencePreview {
    fn resampled(mut self, core: &EditorCore) -> Self {
        self.resample(core);
        self
    }
}

/// A sequence render prepared from the editor (see [`EditorCore::sequence_render_job`]):
/// everything it needs, owned, so it can run on a worker thread while the editor stays
/// responsive.
#[derive(Debug)]
pub struct SequenceRenderJob {
    assets: std::sync::Arc<dyn AssetSource>,
    manifest: ember_runtime::core::project::ProjectManifest,
    scene: ember_runtime::core::scene::SceneFile,
    /// The movie settings (folder, size, rate, frames, the sequence).
    pub settings: ember_runtime::movie::MovieSettings,
    /// Also encode `movie.mp4` in the folder with ffmpeg when it is installed.
    pub encode: bool,
}

/// What a finished sequence render produced.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SequenceRenderReport {
    /// Frames written.
    pub frames: u32,
    /// The frames' folder.
    pub folder: String,
    /// The encoded video, when one was made.
    pub video: Option<String>,
    /// Why the video was not made, when encoding was asked for and failed.
    pub encode_error: Option<String>,
}

impl SequenceRenderJob {
    /// Renders every frame of the sequence (`progress` gets the frames written so far and
    /// cancels by returning `false`), then encodes the video when asked.
    ///
    /// # Errors
    /// Why the render failed (no GPU, a frame that could not be written).
    pub fn run(
        self,
        progress: &mut dyn FnMut(u32) -> bool,
    ) -> Result<SequenceRenderReport, String> {
        let report = ember_runtime::movie::record_scene(
            self.assets,
            &self.manifest,
            &self.settings,
            Some(&self.scene),
            progress,
        )
        .map_err(|e| e.to_string())?;
        let folder = self.settings.out_dir.display().to_string();
        let (video, encode_error) = if self.encode && report.frames > 0 {
            match encode_video(&self.settings.out_dir, self.settings.fps) {
                Ok(v) => (Some(v.display().to_string()), None),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, None)
        };
        Ok(SequenceRenderReport {
            frames: report.frames,
            folder,
            video,
            encode_error,
        })
    }
}

/// Encodes the numbered frames in `dir` into `dir/movie.mp4` (H.264) with ffmpeg.
///
/// # Errors
/// Why it failed (ffmpeg is not installed, or reported an error).
pub fn encode_video(dir: &std::path::Path, fps: u32) -> Result<std::path::PathBuf, String> {
    let out = dir.join("movie.mp4");
    let result = std::process::Command::new("ffmpeg")
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-framerate")
        .arg(fps.to_string())
        .arg("-i")
        .arg(dir.join("%06d.png"))
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "18"])
        .arg(&out)
        .stdin(std::process::Stdio::null())
        .output();
    match result {
        Ok(o) if o.status.success() => Ok(out),
        Ok(o) => Err(format!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(
            "ffmpeg is not installed: the frames are in the folder (install ffmpeg to get a video)"
                .into(),
        ),
        Err(e) => Err(format!("could not run ffmpeg: {e}")),
    }
}

impl EditorCore {
    /// Prepares rendering sequence `path` of the edited scene (unsaved edits included) to
    /// numbered PNG frames in `out_dir` at `size` and `fps`; the frame count covers the
    /// sequence. Pending edits of the sequence must be written first.
    pub fn sequence_render_job(
        &self,
        path: &str,
        out_dir: std::path::PathBuf,
        size: (u32, u32),
        fps: u32,
        encode: bool,
    ) -> EditorResult<SequenceRenderJob> {
        use ember_runtime::movie::{FPS_RANGE, MAX_FRAMES, MAX_SIZE, MovieSettings};
        let path = sequence_path(path).map_err(|e| invalid(e.to_string()))?;
        let seq = self.read_sequence(&path)?;
        if !FPS_RANGE.contains(&fps) {
            return Err(invalid(format!(
                "the frame rate must be {} to {}",
                FPS_RANGE.start(),
                FPS_RANGE.end()
            )));
        }
        let ok = |v: u32| (1..=MAX_SIZE).contains(&v);
        if !ok(size.0) || !ok(size.1) {
            return Err(invalid(format!(
                "the frame size must be 1 to {MAX_SIZE} pixels each way"
            )));
        }
        if out_dir.as_os_str().is_empty() {
            return Err(invalid("choose a folder for the frames".to_string()));
        }
        let frames = ((seq.duration * fps as f32).ceil() as u32 + 1).clamp(1, MAX_FRAMES);
        let scene = (!self.scene_path.is_empty()).then(|| self.scene_path.clone());
        Ok(SequenceRenderJob {
            assets: self.assets.clone(),
            manifest: self.manifest.clone(),
            scene: self.scene_file(),
            settings: MovieSettings {
                out_dir,
                fps,
                frames,
                size,
                scene,
                input: Vec::new(),
                sequence: Some(path),
            },
            encode,
        })
    }
}

/// What [`EditorCore::sequence_control`] does to a Sequence Player of the running game.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SequenceAction {
    /// Play (from the start when stopped).
    Play,
    /// Pause where it is.
    Pause,
    /// Stop and rewind.
    Stop,
    /// Jump to a time (seconds).
    Seek(f32),
    /// Only report.
    Status,
}

impl EditorCore {
    /// Drives the Sequence Player on `id` in the running game, then reports
    /// `(time, duration, playing)`.
    pub fn sequence_control(
        &mut self,
        id: EntityId,
        action: SequenceAction,
    ) -> EditorResult<(f32, f32, bool)> {
        use ember_runtime::sequencer;
        let play = self.play.as_mut().ok_or_else(|| {
            EditorError::State("not in play mode: Sequence Players play in the running game".into())
        })?;
        let state = &mut play.sim.state;
        match action {
            SequenceAction::Play => sequencer::play(state, id),
            SequenceAction::Pause => sequencer::pause(state, id),
            SequenceAction::Stop => sequencer::stop(state, id),
            SequenceAction::Seek(t) => sequencer::seek(state, id, t),
            SequenceAction::Status => Ok(()),
        }
        .map_err(invalid)?;
        sequencer::status(state, id).map_err(invalid)
    }
}
