//! Editor-side animation tools: importing a (possibly animated) glTF model, listing an
//! animator's clips, previewing a pose in edit mode and seeking the running game's animators
//! in play mode.
//!
//! Edit-mode previews write the sampled pose into the edited world through
//! [`EditorCore::edit`], so they are undoable like any other change (and mark the scene dirty).
//! Scrubbing must stay cheap: clip libraries are cached per asset (reloaded when the file's
//! size or modification time changes), and consecutive previews of the same animator replace
//! each other in the history, so one undo restores the pose from before the first preview.
//! In play mode the running animator itself is seeked, so subsequent `play.step` calls
//! continue from the previewed time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use ember_runtime::animation::{
    ClipLibrary, RetargetReport, apply_pose, load_library, rest_pose, retarget_report,
    sample_clip_pose, seek, snapshot,
};
use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::import_settings::{AnimationSource, CollisionImport, settings_path};
use ember_runtime::core::{Animator, EntityId, Transform};
use ember_runtime::render::{ModelLayout, instantiate_model_nodes, load_model_nodes};
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// File identity used to invalidate a cached library: the model's size and modification
/// time, and the modification time of its import settings (generated levels of detail add
/// nodes).
type FileStamp = (u64, Option<SystemTime>, Option<SystemTime>);

/// Editor-side preview state (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct PreviewState {
    /// Libraries by model, with the stamps of the model and of every model it borrows
    /// animations from.
    libraries: RefCell<HashMap<String, (Vec<FileStamp>, Arc<ClipLibrary>)>>,
    /// The animator and history label of the last edit-mode preview.
    last: Option<(EntityId, String)>,
}

impl EditorCore {
    /// The clip library of `path`, cached until the file changes.
    pub(crate) fn preview_library(&self, path: &str) -> EditorResult<Arc<ClipLibrary>> {
        let stamp_of = |path: &str| -> FileStamp {
            let (size, modified) = self
                .assets
                .full_path(path)
                .ok()
                .and_then(|p| std::fs::metadata(p).ok())
                .map_or((0, None), |m| (m.len(), m.modified().ok()));
            (size, modified, self.assets.modified(&settings_path(path)))
        };
        let stamps = |library: &ClipLibrary| -> Vec<FileStamp> {
            std::iter::once(path)
                .chain(library.source_models().iter().map(String::as_str))
                .map(stamp_of)
                .collect()
        };
        if let Some((cached, library)) = self.animation_preview.libraries.borrow().get(path)
            && cached.first().is_some_and(|s| s.1.is_some())
            && *cached == stamps(library)
        {
            return Ok(library.clone());
        }
        let library = Arc::new(load_library(self.assets.as_ref(), path).map_err(invalid)?);
        self.animation_preview
            .libraries
            .borrow_mut()
            .insert(path.to_owned(), (stamps(&library), library.clone()));
        Ok(library)
    }

    /// Instantiates a glTF/GLB model's node hierarchy into the active world (skinned meshes
    /// get a `skin`, animated models an `animator` on the returned root entity).
    pub fn import_model(
        &mut self,
        path: &str,
        parent: Option<EntityId>,
        transform: Option<Transform>,
    ) -> EditorResult<EntityId> {
        let plan = self.model_import_plan(path)?;
        if let Some(p) = parent
            && !self.active_world().contains(p)
        {
            return Err(invalid(format!("entity {p} does not exist")));
        }
        self.edit(&format!("Import {}", plan.name), |w, _| {
            let root = plan.instantiate(w, transform);
            if let Some(p) = parent {
                w.set_parent(root, Some(p))
                    .map_err(|e| invalid(e.to_string()))?;
            }
            Ok(root)
        })
    }

    /// Everything needed to place `path` (normalized here): its node layout and the
    /// import settings that apply to every placement (generated colliders, and the root
    /// scale and up axis of older settings; a broken settings file is reported and
    /// ignored). Extracted materials need nothing here: the model's material remap applies
    /// to every instance when it renders.
    pub(crate) fn model_import_plan(&mut self, path: &str) -> EditorResult<ModelImportPlan> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        let layout = load_model_nodes(self.assets.as_ref(), &path).map_err(invalid)?;
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let settings = match self.model_import_settings(&path) {
            Ok(s) => s,
            Err(e) => {
                self.log.warn("editor", e.to_string());
                Default::default()
            }
        };
        Ok(ModelImportPlan {
            path,
            name,
            layout,
            settings,
        })
    }

    /// The animator of an entity of the active world.
    pub(crate) fn animator(&self, id: EntityId) -> EditorResult<Animator> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        world
            .get::<Animator>(id)
            .map(|a| (*a).clone())
            .ok_or_else(|| invalid(format!("entity {id} has no animator")))
    }

    /// The clips of an entity's animator: `{source, clips: [{name, duration, channels,
    /// events}], warnings}`.
    pub fn animation_clips(&self, id: EntityId) -> EditorResult<Value> {
        let animator = self.animator(id)?;
        let library = self.preview_library(&animator.source)?;
        let clips: Vec<Value> = library
            .clips()
            .iter()
            .enumerate()
            .map(|(i, clip)| {
                let mut events: Vec<(f32, &str)> = animator
                    .events
                    .iter()
                    .filter(|e| e.clip == clip.name())
                    .map(|e| (e.time, e.name.as_str()))
                    .collect();
                events.sort_by(|a, b| a.0.total_cmp(&b.0));
                json!({
                    "name": clip.name(),
                    "from": library.clip_origin(i),
                    "duration": clip.duration(),
                    "channels": clip.channels().len(),
                    "events": events
                        .iter()
                        .map(|(time, name)| json!({"name": name, "time": time}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(json!({
            "source": animator.source,
            "clips": clips,
            "warnings": library.warnings(),
        }))
    }

    /// How the bones of `model` match those of `source.model` when it borrows that model's
    /// animations with `source`'s bone map (see
    /// [`ember_runtime::animation::RetargetReport`]).
    pub fn retarget_report(
        &self,
        model: &str,
        source: &AnimationSource,
    ) -> EditorResult<RetargetReport> {
        let model = normalize_path(model).map_err(|e| invalid(e.to_string()))?;
        let source = source
            .clone()
            .sanitized()
            .ok_or_else(|| invalid(format!("`{}` is not a glTF model path", source.model)))?;
        retarget_report(self.assets.as_ref(), &model, &source).map_err(invalid)
    }

    /// Shows `clip` at `time` (clamped to the clip). In edit mode the pose is applied to the
    /// edited world as an undoable change (`clip: None` restores the model's rest pose); in
    /// play mode the running animator plays `clip` from `time`.
    pub fn preview_animation(
        &mut self,
        id: EntityId,
        clip: Option<&str>,
        time: f32,
    ) -> EditorResult<Value> {
        if !time.is_finite() {
            return Err(invalid(format!("time must be finite, got {time}")));
        }
        let animator = self.animator(id)?;
        if let Some(play) = &mut self.play {
            let clip =
                clip.ok_or_else(|| invalid("`clip` is required in play mode".to_string()))?;
            seek(&mut play.sim.state, id, clip, time).map_err(invalid)?;
            return Ok(json!({"clip": clip, "time": time, "playing": true}));
        }
        let library = self.preview_library(&animator.source)?;
        let pose = match clip {
            Some(name) => {
                let index = library.clip_index(name).ok_or_else(|| {
                    invalid(format!(
                        "unknown animation clip `{name}` (available: {})",
                        library.clip_names().join(", ")
                    ))
                })?;
                sample_clip_pose(&library, index, time)
            }
            None => rest_pose(&library),
        };
        let label = match clip {
            Some(name) => format!("Preview {name} at {time:.2}s"),
            None => "Rest pose".to_string(),
        };
        let written = self.apply_preview_pose(id, &animator, label, &pose)?;
        Ok(json!({"clip": clip, "time": time, "playing": false, "nodes": written}))
    }

    /// Writes an edit-mode preview `pose` into the nodes of `id`'s `animator` as an undoable
    /// change labelled `label`, replacing the previous preview of the same animator instead
    /// of stacking history entries. Returns the number of nodes written.
    pub(crate) fn apply_preview_pose(
        &mut self,
        id: EntityId,
        animator: &Animator,
        label: String,
        pose: &ember_runtime::ember_animation::Pose,
    ) -> EditorResult<usize> {
        let nodes = animator.nodes.clone();
        let replaces = self
            .animation_preview
            .last
            .as_ref()
            .is_some_and(|(e, l)| *e == id && self.history.undo_label() == Some(l.as_str()));
        if replaces {
            self.history.undo(&mut self.world, &mut self.settings);
        }
        let written = self.edit(&label, |w, _| Ok(apply_pose(w, &nodes, pose)))?;
        self.animation_preview.last = Some((id, label));
        Ok(written)
    }

    /// The playback state of an animator in play mode (layers, clips, times, weights).
    pub fn animation_state(&self, id: EntityId) -> EditorResult<Value> {
        let animator = self.animator(id)?;
        let play = self
            .play
            .as_ref()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        match snapshot(&play.sim.state, id) {
            Some(s) => serde_json::to_value(s).map_err(|e| EditorError::State(e.to_string())),
            None => Ok(json!({
                "source": animator.source,
                "speed": animator.speed,
                "playing": false,
                "layers": [],
            })),
        }
    }
}

/// A model ready to be placed (see [`EditorCore::model_import_plan`]).
#[derive(Debug)]
pub(crate) struct ModelImportPlan {
    /// The model's normalized project path.
    pub(crate) path: String,
    /// The root entity's name (the file name).
    pub(crate) name: String,
    /// The model's nodes and clips.
    pub(crate) layout: ModelLayout,
    settings: super::import::ModelImportSettings,
}

impl ModelImportPlan {
    /// Instantiates the model into `w` with its import settings: the root at `transform`
    /// (its own placement when `None`; turned and scaled by older settings that are not
    /// baked into the model) and the generated colliders, the root marked as a
    /// selection root (see `crate::core::viewport::is_selection_root`). Returns the root.
    pub(crate) fn instantiate(
        &self,
        w: &mut ember_runtime::core::World,
        transform: Option<Transform>,
    ) -> EntityId {
        self.instantiate_nodes(w, transform).0
    }

    /// [`Self::instantiate`], also returning the entity of every node (by node index).
    pub(crate) fn instantiate_nodes(
        &self,
        w: &mut ember_runtime::core::World,
        transform: Option<Transform>,
    ) -> (EntityId, Vec<EntityId>) {
        let (root, ids) = instantiate_model_nodes(w, &self.layout, &self.path, &self.name);
        // A click on a part in the scene view selects the whole model first
        // (and its insides start collapsed in the hierarchy).
        let _ = w.insert(
            root,
            ember_runtime::core::EditorFlags {
                select_as_group: true,
                ..Default::default()
            },
        );
        if self.settings.placement_transform().is_some() || transform.is_some() {
            let base = transform
                .or_else(|| w.get::<Transform>(root).map(|t| *t))
                .unwrap_or_default();
            let t = EditorCore::imported_root_transform(&self.settings, base);
            let _ = w.insert(root, t);
        }
        if self.settings.collision != CollisionImport::None {
            // The entities were just created: inserting into them cannot fail.
            let _ = add_model_colliders(w, root, &self.path, &self.layout, self.settings.collision);
        }
        (root, ids)
    }
}

/// Adds the generated colliders of a model's import settings to a newly placed instance
/// (`root` and its descendants): one per entity drawing a mesh node of `path`. Skinned
/// meshes get none (their shape follows the animation, a collider would not), and neither
/// do entities that already have a collider.
fn add_model_colliders(
    w: &mut ember_runtime::core::World,
    root: EntityId,
    path: &str,
    layout: &ModelLayout,
    collision: CollisionImport,
) -> EditorResult<()> {
    use ember_runtime::core::physics::{MeshCollider, MeshColliderShape};
    use ember_runtime::core::{Collider, ColliderShape, MeshRenderer, MeshSource, Skin};

    let mut ids = vec![root];
    ids.extend(w.descendants(root));
    ids.sort();
    for id in ids {
        let node = match w.get::<MeshRenderer>(id).map(|m| m.mesh.clone()) {
            Some(MeshSource::Gltf { path: p, node }) if p == path => node,
            _ => continue,
        };
        if w.has::<Skin>(id) || w.has::<Collider>(id) || w.has::<MeshCollider>(id) {
            continue;
        }
        let mesh = MeshSource::Gltf {
            path: path.to_string(),
            node,
        };
        match collision {
            CollisionImport::None => {}
            CollisionImport::Box => {
                let Some((min, max)) = layout.nodes.get(node).and_then(|n| n.bounds) else {
                    continue;
                };
                // Flat meshes (a ground plane) still get a thin box.
                let half = ((max - min) * 0.5).max(Vec3::splat(0.005));
                let collider = Collider {
                    shape: ColliderShape::Box { half_extents: half },
                    offset: (min + max) * 0.5,
                    ..Collider::default()
                };
                w.insert(id, collider).map_err(|e| invalid(e.to_string()))?;
            }
            CollisionImport::ConvexHull => {
                w.insert(
                    id,
                    MeshCollider {
                        shape: MeshColliderShape::ConvexHull { mesh },
                    },
                )
                .map_err(|e| invalid(e.to_string()))?;
            }
            CollisionImport::Mesh => {
                w.insert(
                    id,
                    MeshCollider {
                        shape: MeshColliderShape::TriMesh { mesh },
                    },
                )
                .map_err(|e| invalid(e.to_string()))?;
            }
        }
    }
    Ok(())
}
