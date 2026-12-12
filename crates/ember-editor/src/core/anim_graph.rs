//! Animation graph assets in the editor: creating `.animgraph.ron` files (from a model's
//! clips, with a ready locomotion blend space when the model has walk and run clips),
//! reading and writing them as undoable file changes, checking them against the model they
//! are made for, assigning them to animators, previewing a blend space's pose on a model in
//! edit mode, and the play-mode side of the graph panel: the running graph's state of an
//! animator and live parameter edits.
//!
//! Graphs are written whole (the panel edits a typed copy and saves it when an edit ends,
//! so a node drag is one undo step, not one per frame). A write is refused only for what
//! the runtime cannot hold (more layers, states, transitions or parameters than the limits,
//! files beyond the size limit); half-finished graphs (a transition without conditions, an
//! empty blend space) save fine and come back with their issues, which the panel lists,
//! because an artist builds a graph over many edits. A graph written while the game runs is
//! reloaded into the running animators that use it, keeping their parameters and states.

use ember_runtime::anim_graph::{GraphSnapshot, blend_preview_pose};
use ember_runtime::animation::{graph_snapshot, reload_graph, set_graph_parameter};
use ember_runtime::core::anim_graph::{
    AnimGraph, AnimMotion, GraphIssue, MAX_CONDITIONS, MAX_GRAPH_BLEND_POINTS, MAX_GRAPH_BYTES,
    MAX_GRAPH_EVENTS, MAX_GRAPH_LAYERS, MAX_PARAMETERS, MAX_STATES, MAX_TRANSITIONS, graph_path,
    graph_to_ron, parse_graph,
};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::{Animator, EntityId};
use serde::Serialize;
use serde_json::{Value, json};

use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// What [`EditorCore::write_anim_graph`] reports.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GraphWrite {
    /// The normalized graph path.
    pub path: String,
    /// Whether the file changed.
    pub changed: bool,
    /// The graph's problems (see [`EditorCore::check_anim_graph`]).
    pub issues: Vec<GraphIssue>,
}

/// Why a graph cannot be stored at all (beyond what the runtime holds), if it cannot.
fn limit_problem(graph: &AnimGraph) -> Option<String> {
    if graph.parameters.len() > MAX_PARAMETERS {
        return Some(format!("a graph has at most {MAX_PARAMETERS} parameters"));
    }
    if graph.layers.is_empty() || graph.layers.len() > MAX_GRAPH_LAYERS {
        return Some(format!("a graph has 1 to {MAX_GRAPH_LAYERS} layers"));
    }
    if graph.events.len() > MAX_GRAPH_EVENTS {
        return Some(format!(
            "a graph has at most {MAX_GRAPH_EVENTS} event markers"
        ));
    }
    for layer in &graph.layers {
        if layer.states.len() > MAX_STATES {
            return Some(format!("a layer has at most {MAX_STATES} states"));
        }
        if layer.transitions.len() > MAX_TRANSITIONS {
            return Some(format!("a layer has at most {MAX_TRANSITIONS} transitions"));
        }
        if layer
            .transitions
            .iter()
            .any(|t| t.conditions.len() > MAX_CONDITIONS)
        {
            return Some(format!(
                "a transition has at most {MAX_CONDITIONS} conditions"
            ));
        }
        let points = |m: &AnimMotion| match m {
            AnimMotion::Clip { .. } => 0,
            AnimMotion::Blend1D { points, .. } => points.len(),
            AnimMotion::Blend2D { points, .. } => points.len(),
        };
        if layer
            .states
            .iter()
            .any(|s| points(&s.motion) > MAX_GRAPH_BLEND_POINTS)
        {
            return Some(format!(
                "a blend space has at most {MAX_GRAPH_BLEND_POINTS} clips"
            ));
        }
    }
    None
}

/// The file name of a path, for history labels.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl EditorCore {
    /// Reads and parses the animation graph `path`.
    pub fn read_anim_graph(&self, path: &str) -> EditorResult<AnimGraph> {
        let path = graph_path(path).map_err(|e| invalid(e.to_string()))?;
        let bytes = self
            .assets
            .read(&path)
            .map_err(|e| invalid(e.to_string()))?;
        if bytes.len() > MAX_GRAPH_BYTES {
            return Err(invalid(format!("animation graph `{path}` is too large")));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| invalid(format!("animation graph `{path}` is not UTF-8 text")))?;
        parse_graph(&text).map_err(|e| invalid(format!("{path}: {e}")))
    }

    /// The clips of model `model`: `(name, duration)` in file order.
    pub fn model_clips(&self, model: &str) -> EditorResult<Vec<(String, f32)>> {
        let library = self.preview_library(model)?;
        Ok(library
            .clips()
            .iter()
            .map(|c| (c.name().to_string(), c.duration()))
            .collect())
    }

    /// Node (bone) names of a glTF/GLB model, in glTF node order: what layer masks name.
    pub fn model_nodes(&self, model: &str) -> EditorResult<Vec<String>> {
        Ok(self.preview_library(model)?.node_names().to_vec())
    }

    /// Every problem of the graph `graph`: its structural issues and, when its model loads,
    /// the clips and layer-mask bones the model does not have.
    pub fn graph_issues(&self, graph: &AnimGraph) -> Vec<GraphIssue> {
        let mut issues = graph.validate();
        if graph.model.is_empty() {
            return issues;
        }
        let library = match self.preview_library(&graph.model) {
            Ok(l) => l,
            Err(e) => {
                issues.push(GraphIssue {
                    at: "model".into(),
                    message: format!("`{}` could not be loaded: {e}", graph.model),
                });
                return issues;
            }
        };
        for (li, layer) in graph.layers.iter().enumerate() {
            for s in &layer.states {
                for clip in s.motion.clips() {
                    if !clip.is_empty() && library.clip_index(clip).is_none() {
                        issues.push(GraphIssue {
                            at: format!("layer {li} \"{}\", state \"{}\"", layer.name, s.name),
                            message: format!(
                                "the model has no clip \"{clip}\" (clips: {})",
                                library.clip_names().join(", ")
                            ),
                        });
                    }
                }
            }
            if let Err(e) = library.subtree_mask(&layer.mask.join(",")) {
                issues.push(GraphIssue {
                    at: format!("layer {li} \"{}\"", layer.name),
                    message: e,
                });
            }
        }
        for e in &graph.events {
            if library.clip_index(&e.clip).is_none() {
                issues.push(GraphIssue {
                    at: format!("event \"{}\"", e.name),
                    message: format!("the model has no clip \"{}\"", e.clip),
                });
            }
        }
        issues
    }

    /// The problems of the graph file `path` (see [`Self::graph_issues`]).
    pub fn check_anim_graph(&self, path: &str) -> EditorResult<Vec<GraphIssue>> {
        let graph = self.read_anim_graph(path)?;
        Ok(self.graph_issues(&graph))
    }

    /// Writes `graph` to `path` as one undo step labelled `label` (see the module docs);
    /// reloads it into the running game when it plays. Returns the graph's issues.
    pub fn write_anim_graph(
        &mut self,
        path: &str,
        graph: &AnimGraph,
        label: &str,
    ) -> EditorResult<GraphWrite> {
        let path = graph_path(path).map_err(|e| invalid(e.to_string()))?;
        if let Some(problem) = limit_problem(graph) {
            return Err(invalid(problem));
        }
        let text = graph_to_ron(graph).map_err(|e| invalid(e.to_string()))?;
        if text.len() > MAX_GRAPH_BYTES {
            return Err(invalid(format!(
                "the graph is too large ({} bytes, at most {MAX_GRAPH_BYTES})",
                text.len()
            )));
        }
        let before = self.assets.read(&path).ok();
        let changed = before.as_deref() != Some(text.as_bytes());
        if changed {
            self.write_asset_text(&path, &text)?;
            let file = FileChange {
                path: path.clone(),
                before,
                after: Some(text.into_bytes()),
            };
            let label = if label.is_empty() {
                format!("Edit {}", file_name(&path))
            } else {
                label.to_string()
            };
            if let Some(change) = Change::files_only(label, vec![file]) {
                self.history.push(change);
            }
            self.reload_running_graph(&path);
        }
        Ok(GraphWrite {
            issues: self.graph_issues(graph),
            path,
            changed,
        })
    }

    /// Makes the running game (if any) re-read graph `path` (after a write or an undo).
    pub fn reload_running_graph(&mut self, path: &str) {
        if let Some(play) = &mut self.play {
            reload_graph(&mut play.sim.state, path);
        }
    }

    /// Creates the animation graph `path`: for `model`'s clips when given (see
    /// [`AnimGraph::for_clips`]), else an empty graph with one layer. Fails when the file
    /// exists. Undoable.
    pub fn create_anim_graph(&mut self, path: &str, model: Option<&str>) -> EditorResult<String> {
        let path = graph_path(path).map_err(|e| invalid(e.to_string()))?;
        if self.assets.read(&path).is_ok() {
            return Err(invalid(format!("`{path}` already exists")));
        }
        let graph = match model.filter(|m| !m.is_empty()) {
            Some(model) => {
                let model = ember_runtime::core::assets::normalize_path(model)
                    .map_err(|e| invalid(e.to_string()))?;
                let clips = self.model_clips(&model)?;
                AnimGraph::for_clips(&model, &clips)
            }
            None => AnimGraph::default(),
        };
        let label = format!("Create {}", file_name(&path));
        self.write_anim_graph(&path, &graph, &label)?;
        Ok(path)
    }

    /// Sets the animation graph of `id`'s animator (`""` removes it). Undoable.
    pub fn assign_anim_graph(&mut self, id: EntityId, path: &str) -> EditorResult<()> {
        let path = if path.is_empty() {
            String::new()
        } else {
            graph_path(path).map_err(|e| invalid(e.to_string()))?
        };
        self.animator(id)?;
        self.edit("Set animation graph", |w, _| {
            let mut a = w
                .get::<Animator>(id)
                .map(|a| (*a).clone())
                .ok_or_else(|| invalid(format!("entity {id} has no animator")))?;
            a.graph = path;
            w.insert(id, a).map_err(|e| invalid(e.to_string()))
        })
    }

    /// Hooks a locomotion graph up to the motion of `id` (what "New graph…" does for a
    /// model that walks and runs): when graph `path` has a float `speed` parameter that a
    /// blend space uses and `id`'s animator drives no parameter yet, adds the driver
    /// `speed` = horizontal speed, so the character blends from idle to run as it moves
    /// without a script. Undoable. Returns whether the driver was added.
    pub fn add_locomotion_driver(&mut self, id: EntityId, path: &str) -> EditorResult<bool> {
        use ember_runtime::core::anim_graph::ParamKind;
        use ember_runtime::core::{DriverSource, ParamDriver};
        let graph = self.read_anim_graph(path)?;
        let animator = self.animator(id)?;
        let uses_speed = graph
            .parameters
            .iter()
            .any(|p| p.name == "speed" && p.kind == ParamKind::Float)
            && graph
                .layers
                .iter()
                .flat_map(|l| &l.states)
                .any(|s| match &s.motion {
                    AnimMotion::Blend1D { parameter, .. } => parameter == "speed",
                    AnimMotion::Blend2D { x, y, .. } => x == "speed" || y == "speed",
                    AnimMotion::Clip { .. } => false,
                });
        if !uses_speed || !animator.drivers.is_empty() {
            return Ok(false);
        }
        self.edit("Drive speed by motion", |w, _| {
            let mut a = w
                .get::<Animator>(id)
                .map(|a| (*a).clone())
                .ok_or_else(|| invalid(format!("entity {id} has no animator")))?;
            a.drivers
                .push(ParamDriver::new("speed", DriverSource::HorizontalSpeed));
            w.insert(id, a).map_err(|e| invalid(e.to_string()))
        })?;
        Ok(true)
    }

    /// Entities of the active world whose animator plays graph `path`, ascending.
    pub fn anim_graph_users(&self, path: &str) -> Vec<EntityId> {
        let world = self.active_world();
        let mut users: Vec<EntityId> = world
            .entities()
            .into_iter()
            .filter(|&e| world.get::<Animator>(e).is_some_and(|a| a.graph == path))
            .collect();
        users.sort_unstable();
        users
    }

    /// The running graph of `id`'s animator (play mode only).
    pub fn anim_graph_state(&self, id: EntityId) -> EditorResult<GraphSnapshot> {
        let play = self
            .play
            .as_ref()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        if !play.sim.state.world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        graph_snapshot(&play.sim.state, id).ok_or_else(|| {
            invalid(format!(
                "entity {id} plays no animation graph (no animator, no graph, or it has not started)"
            ))
        })
    }

    /// Sets a parameter of `id`'s running graph (play mode only; converted to the
    /// parameter's type). Returns the graph's state.
    pub fn set_anim_graph_parameter(
        &mut self,
        id: EntityId,
        name: &str,
        value: f32,
    ) -> EditorResult<GraphSnapshot> {
        if !value.is_finite() {
            return Err(invalid(format!("value must be finite, got {value}")));
        }
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        if !play.sim.state.world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        set_graph_parameter(&mut play.sim.state, id, name, value).map_err(invalid)?;
        self.anim_graph_state(id)
    }

    /// Edit mode: poses `id`'s model as the blend state `state` of layer `layer` of graph
    /// `path` at parameter `at` and cycle phase `phase` (`0..1`), as an undoable preview
    /// (consecutive previews replace each other). Returns `{weights: [{clip, weight}]}`.
    pub fn preview_anim_graph_blend(
        &mut self,
        id: EntityId,
        path: &str,
        layer: usize,
        state: &str,
        at: Vec2,
        phase: f32,
    ) -> EditorResult<Value> {
        if !at.is_finite() || !phase.is_finite() {
            return Err(invalid("blend position and phase must be finite"));
        }
        if self.play.is_some() {
            return Err(EditorError::State(
                "blend previews pose the edited scene; stop the game first".into(),
            ));
        }
        let graph = self.read_anim_graph(path)?;
        let animator = self.animator(id)?;
        let library = self.preview_library(&animator.source)?;
        let s = graph
            .layers
            .get(layer)
            .ok_or_else(|| invalid(format!("the graph has no layer {layer}")))?
            .states
            .iter()
            .find(|s| s.name == state)
            .ok_or_else(|| invalid(format!("layer {layer} has no state \"{state}\"")))?;
        let named: Vec<(&str, Vec2)> = match &s.motion {
            AnimMotion::Blend1D { points, .. } => points
                .iter()
                .map(|p| (p.clip.as_str(), Vec2::new(p.value, 0.0)))
                .collect(),
            AnimMotion::Blend2D { points, .. } => points
                .iter()
                .map(|p| (p.clip.as_str(), p.position))
                .collect(),
            AnimMotion::Clip { .. } => {
                return Err(invalid(format!("state \"{state}\" is not a blend space")));
            }
        };
        let mut points = Vec::with_capacity(named.len());
        let mut names = Vec::with_capacity(named.len());
        for (clip, position) in named {
            if let Some(i) = library.clip_index(clip) {
                points.push((i, position));
                names.push(clip.to_string());
            }
        }
        let (pose, weights) = blend_preview_pose(&library, &points, at, phase).map_err(invalid)?;
        self.apply_preview_pose(id, &animator, format!("Preview {state}"), &pose)?;
        Ok(json!({
            "weights": names
                .iter()
                .zip(&weights)
                .map(|(clip, w)| json!({"clip": clip, "weight": w}))
                .collect::<Vec<_>>(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::anim_graph::{AnimState, AnimTransition, BlendPoint1D};

    fn fox_project() -> (tempfile::TempDir, EditorCore, EntityId) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../projects/many_foxes/assets/models/Fox.glb"),
            dir.path().join("models/Fox.glb"),
        )
        .unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let fox = core.import_model("models/Fox.glb", None, None).unwrap();
        (dir, core, fox)
    }

    /// "New graph…" on a fox: the generated locomotion blend space follows the fox's motion
    /// without a script, and the driven play mode blends to a run as the fox moves.
    #[test]
    fn new_locomotion_graphs_drive_speed_by_motion() {
        use ember_runtime::core::{DriverSource, Transform};
        let (_dir, mut core, fox) = fox_project();
        let path = core
            .create_anim_graph("anim/fox.animgraph.ron", Some("models/Fox.glb"))
            .unwrap();
        // A graph without a speed blend space gets nothing.
        let mut plain = core.read_anim_graph(&path).unwrap();
        plain.layers[0]
            .states
            .retain(|s| matches!(s.motion, AnimMotion::Clip { .. }));
        plain.layers[0].entry = plain.layers[0].states[0].name.clone();
        core.write_anim_graph("anim/plain.animgraph.ron", &plain, "Plain")
            .unwrap();
        assert!(
            !core
                .add_locomotion_driver(fox, "anim/plain.animgraph.ron")
                .unwrap()
        );
        core.assign_anim_graph(fox, &path).unwrap();
        assert!(core.add_locomotion_driver(fox, &path).unwrap());
        let a = core.animator(fox).unwrap();
        assert_eq!(a.drivers.len(), 1);
        assert_eq!(a.drivers[0].parameter, "speed");
        assert_eq!(a.drivers[0].source, DriverSource::HorizontalSpeed);
        assert!(
            !core.add_locomotion_driver(fox, &path).unwrap(),
            "only once"
        );
        assert_eq!(core.history.undo_label(), Some("Drive speed by motion"));
        core.undo().unwrap();
        assert!(core.animator(fox).unwrap().drivers.is_empty());
        core.redo().unwrap();
        // Play: moving the fox at 5 m/s makes it run.
        core.start_play().unwrap();
        for i in 0..40 {
            let w = &mut core.play.as_mut().unwrap().sim.state.world;
            let mut t = *w.get::<Transform>(fox).unwrap();
            t.translation.x = i as f32 * 5.0 / 60.0;
            w.insert(fox, t).unwrap();
            core.step(1, 1.0 / 60.0).unwrap();
        }
        let s = core.anim_graph_state(fox).unwrap();
        let speed = s
            .parameters
            .iter()
            .find(|p| p.name == "speed")
            .unwrap()
            .value;
        assert!(speed > 2.0, "{speed}");
    }

    #[test]
    fn graphs_are_created_for_a_model_written_undone_and_checked() {
        let (_dir, mut core, fox) = fox_project();
        let path = core
            .create_anim_graph("anim/fox.animgraph.ron", Some("models/Fox.glb"))
            .unwrap();
        let graph = core.read_anim_graph(&path).unwrap();
        assert_eq!(graph.layers[0].entry, "Locomotion");
        assert!(core.check_anim_graph(&path).unwrap().is_empty());
        assert!(
            core.create_anim_graph(&path, None)
                .unwrap_err()
                .to_string()
                .contains("already exists")
        );

        // An edit is one undo step; issues come back but the file is written.
        let mut edited = graph.clone();
        edited.layers[0].states.push(AnimState {
            name: "Gallop".into(),
            motion: AnimMotion::Clip {
                clip: "Gallop".into(),
            },
            ..AnimState::default()
        });
        edited.layers[0].transitions.push(AnimTransition {
            from: "Locomotion".into(),
            to: "Gallop".into(),
            ..AnimTransition::default()
        });
        let w = core.write_anim_graph(&path, &edited, "Add Gallop").unwrap();
        assert!(w.changed);
        let text: Vec<String> = w.issues.iter().map(ToString::to_string).collect();
        assert!(
            text.iter().any(|t| t.contains("no clip \"Gallop\"")),
            "{text:?}"
        );
        assert!(text.iter().any(|t| t.contains("never fires")), "{text:?}");
        assert_eq!(core.read_anim_graph(&path).unwrap(), edited);
        assert!(!core.write_anim_graph(&path, &edited, "").unwrap().changed);
        core.undo().unwrap();
        assert_eq!(core.read_anim_graph(&path).unwrap(), graph);

        // Limits are refused, bad paths too.
        let mut huge = graph.clone();
        huge.layers = vec![huge.layers[0].clone(); MAX_GRAPH_LAYERS + 1];
        assert!(core.write_anim_graph(&path, &huge, "").is_err());
        assert!(
            core.write_anim_graph("../x.animgraph.ron", &graph, "")
                .is_err()
        );
        assert!(core.read_anim_graph("models/Fox.glb").is_err());

        // Assigning is undoable and lists the users.
        core.assign_anim_graph(fox, &path).unwrap();
        assert_eq!(core.anim_graph_users(&path), vec![fox]);
        core.undo().unwrap();
        assert!(core.anim_graph_users(&path).is_empty());
        assert!(core.assign_anim_graph(fox, "x.glb").is_err());
    }

    #[test]
    fn blend_previews_pose_the_model_and_play_mode_runs_the_graph() {
        let (_dir, mut core, fox) = fox_project();
        let path = core
            .create_anim_graph("fox.animgraph.ron", Some("models/Fox.glb"))
            .unwrap();
        let v = core
            .preview_anim_graph_blend(fox, &path, 0, "Locomotion", Vec2::new(3.25, 0.0), 0.3)
            .unwrap();
        let weights = v["weights"].as_array().unwrap();
        let w = |clip: &str| {
            weights
                .iter()
                .find(|x| x["clip"] == clip)
                .and_then(|x| x["weight"].as_f64())
                .unwrap()
        };
        assert!((w("Walk") - 0.5).abs() < 1e-4 && (w("Run") - 0.5).abs() < 1e-4);
        // Consecutive previews replace each other: one undo restores the rest pose.
        core.preview_anim_graph_blend(fox, &path, 0, "Locomotion", Vec2::ZERO, 0.6)
            .unwrap();
        assert!(
            core.history
                .undo_label()
                .is_some_and(|l| l.contains("Locomotion"))
        );
        assert!(
            core.preview_anim_graph_blend(fox, &path, 0, "Survey", Vec2::ZERO, 0.0)
                .is_err()
        );

        core.assign_anim_graph(fox, &path).unwrap();
        assert!(core.anim_graph_state(fox).is_err());
        core.start_play().unwrap();
        core.step(6, 1.0 / 60.0).unwrap();
        let s = core.anim_graph_state(fox).unwrap();
        assert_eq!(s.layers[0].state.as_deref(), Some("Locomotion"));
        let s = core.set_anim_graph_parameter(fox, "speed", 5.0).unwrap();
        assert_eq!(s.parameters[0].value, 5.0);
        core.step(6, 1.0 / 60.0).unwrap();
        let blend = core.anim_graph_state(fox).unwrap().layers[0]
            .blend
            .clone()
            .unwrap();
        assert_eq!(blend.position, [5.0, 0.0]);
        assert!(core.set_anim_graph_parameter(fox, "nope", 1.0).is_err());
        assert!(
            core.set_anim_graph_parameter(fox, "speed", f32::NAN)
                .is_err()
        );

        // Editing the graph while playing reloads it into the running fox.
        let mut g = core.read_anim_graph(&path).unwrap();
        if let AnimMotion::Blend1D { points, .. } = &mut g.layers[0].states[0].motion {
            points.push(BlendPoint1D {
                clip: "Run".into(),
                value: 8.0,
            });
            points.retain(|p| p.value != 5.0);
        }
        core.write_anim_graph(&path, &g, "").unwrap();
        let s = core.anim_graph_state(fox).unwrap();
        assert_eq!(s.parameters[0].value, 5.0, "kept across the reload");
        assert!(
            core.preview_anim_graph_blend(fox, &path, 0, "Locomotion", Vec2::ZERO, 0.0)
                .is_err(),
            "no edit-mode previews while playing"
        );
        core.stop_play();
    }
}
