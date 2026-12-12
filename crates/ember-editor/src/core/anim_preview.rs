//! The animation preview: a model playing an animation graph (or one clip) in a little world
//! of its own, without entering play mode.
//!
//! Artists coming from Unreal's Persona or Unity's Animator preview expect to see a graph
//! work while they build it: drag `speed` and watch the walk blend into the run, fire a
//! trigger and watch the jump, scrub a clip frame by frame, check the root motion. Before,
//! the only way was to write a script that sets the parameters and press Play. A preview
//! here is a [`GameState`] holding just the model (instantiated from its file), a floor and
//! a studio light; the runtime's own animation system ([`animation::update`]) runs it, so
//! what the preview shows is what the game plays. The editor's scene is never touched.
//!
//! * **Graph mode** runs the graph: parameters are set by hand ([`AnimPreview::set_param`],
//!   the panel's sliders) and the graph's state (current state, crossfade, blend weights)
//!   is read back for the graph canvas to highlight ([`AnimPreview::graph_state`]).
//!   Saving the graph reloads it into the preview, keeping the parameters and states.
//! * **Clip mode** plays one of the model's clips, with a scrub position
//!   ([`AnimPreview::seek`]).
//!
//! Root motion (when on) moves the model; it is brought back to the origin when it walks
//! further than [`WRAP_DISTANCE`], as Unreal's "loop and reset" does, so a walk cycle can be
//! watched forever. [`AnimPreview::skeleton_lines`] gives the bones as lines for the
//! viewport's skeleton display.
//!
//! Previews live in [`EditorCore`] by graph path; the GUI and the `anim_graph.preview` RPC
//! method drive them through the same functions.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::SystemTime;

use ember_runtime::anim_graph::GraphSnapshot;
use ember_runtime::animation::{self, AnimatorSnapshot};
use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{
    Animator, DirectionalLight, EntityId, Material, MeshRenderer, MeshSource, Primitive, Skin,
    Transform, World,
};
use ember_runtime::state::{DebugLine, GameState};
use serde::Serialize;

use super::{EditorCore, EditorError, EditorResult, invalid};

/// How far root motion may carry the model before it is put back at the origin (metres).
pub const WRAP_DISTANCE: f32 = 8.0;
/// Longest time step one preview update advances (a stalled editor frame does not jump).
pub const MAX_STEP: f32 = 0.1;
/// Playback speed range of the preview.
pub const SPEED_RANGE: (f32, f32) = (0.0, 4.0);
/// Most previews open at once (one per graph tab; older ones are closed first).
pub const MAX_PREVIEWS: usize = 4;
/// Size of the preview floor (metres).
const FLOOR_SIZE: f32 = 24.0;

/// What a preview plays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "clip", rename_all = "lowercase")]
pub enum PreviewMotion {
    /// The animation graph, driven by the preview's parameters.
    Graph,
    /// One clip of the model, looping.
    Clip(String),
}

/// The state of a preview, as the RPC method reports it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AnimPreviewInfo {
    /// The graph.
    pub graph: String,
    /// The model playing it.
    pub model: String,
    /// What plays.
    pub motion: PreviewMotion,
    /// Whether time runs.
    pub playing: bool,
    /// Playback speed.
    pub speed: f32,
    /// Whether root motion moves the model.
    pub root_motion: bool,
    /// The model root's position.
    pub position: [f32; 3],
    /// The model's clips and their durations.
    pub clips: Vec<(String, f32)>,
    /// The running graph (graph mode).
    pub state: Option<GraphSnapshot>,
    /// The clips playing (layers, times, weights).
    pub playback: Option<AnimatorSnapshot>,
}

/// One animation preview (see the module docs).
pub struct AnimPreview {
    /// The graph previewed.
    pub graph: String,
    /// The model playing it.
    pub model: String,
    /// What plays.
    pub motion: PreviewMotion,
    /// Whether time runs.
    pub playing: bool,
    /// Playback speed (multiplies time).
    pub speed: f32,
    /// Whether root motion moves the model.
    pub root_motion: bool,
    /// The model's clips and durations.
    pub clips: Vec<(String, f32)>,
    /// Parameter values set by hand (re-applied when the preview is rebuilt).
    params: BTreeMap<String, f32>,
    /// While the game runs, the preview mirrors the debugged character's parameters
    /// ([`AnimPreview::mirror`]); the values set by hand come back when it stops.
    mirroring: bool,
    state: GameState,
    root: EntityId,
    /// The graph file's modification time when last loaded.
    graph_modified: Option<SystemTime>,
    /// The model's nodes (cached for rebuilds).
    plan: super::animation::ModelImportPlan,
    assets: Arc<dyn AssetSource>,
    /// When the preview was last used (for closing the oldest).
    pub(crate) used: u64,
}

impl std::fmt::Debug for AnimPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnimPreview")
            .field("graph", &self.graph)
            .field("model", &self.model)
            .field("motion", &self.motion)
            .field("playing", &self.playing)
            .field("speed", &self.speed)
            .field("root_motion", &self.root_motion)
            .finish_non_exhaustive()
    }
}

/// The preview world's settings: the neutral studio sky (shown, so the model stands in a
/// grey room rather than a void), no fog, fixed exposure.
pub(super) fn stage_settings() -> SceneSettings {
    let mut settings = SceneSettings::default();
    let mut env = crate::asset_preview::PreviewStage::studio().environment;
    env.show_skybox = true;
    settings.environment = env;
    settings
}

/// Adds the floor and the key light to `world`.
pub(super) fn stage_world(world: &mut World) {
    let floor = world.spawn_named("Preview floor");
    let _ = world.insert(
        floor,
        Transform {
            scale: Vec3::new(FLOOR_SIZE, 1.0, FLOOR_SIZE),
            ..Transform::default()
        },
    );
    let _ = world.insert(
        floor,
        MeshRenderer {
            mesh: MeshSource::Primitive(Primitive::Plane),
            material: Material {
                base_color: Vec4::new(0.32, 0.33, 0.35, 1.0),
                roughness: 0.9,
                ..Material::default()
            },
            cast_shadows: false,
            ..MeshRenderer::default()
        },
    );
    if let Some(sun) = crate::asset_preview::PreviewStage::studio().sun {
        let id = world.spawn_named("Preview light");
        let _ = world.insert(
            id,
            Transform {
                rotation: sun.rotation,
                ..Transform::default()
            },
        );
        let _ = world.insert(
            id,
            DirectionalLight {
                cast_shadows: true,
                ..sun.light
            },
        );
    }
}

/// The bones of every skin in `world` as lines (joint to parent joint) in `color`.
pub(super) fn skeleton_lines(world: &World, color: Vec4) -> Vec<DebugLine> {
    let mut joints: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter_map(|id| world.get::<Skin>(id).map(|s| s.joints.clone()))
        .flatten()
        .filter(|j| world.contains(*j))
        .collect();
    joints.sort_unstable();
    joints.dedup();
    let mut lines = Vec::with_capacity(joints.len());
    for &j in &joints {
        let Some(parent) = world.parent(j) else {
            continue;
        };
        if joints.binary_search(&parent).is_err() {
            continue;
        }
        lines.push(DebugLine {
            a: world.global_transform(parent).translation(),
            b: world.global_transform(j).translation(),
            color,
        });
    }
    lines
}

impl AnimPreview {
    /// Builds the preview world: the floor, the light and the model at the origin playing
    /// `motion`.
    fn build(&mut self) -> EditorResult<()> {
        let mut world = World::new();
        stage_world(&mut world);
        let root = self
            .plan
            .instantiate(&mut world, Some(Transform::default()));
        let animator = world
            .get::<Animator>(root)
            .map(|a| (*a).clone())
            .ok_or_else(|| invalid(format!("{} has no animations", self.model)))?;
        let animator = match &self.motion {
            // The preview's parameters are set by hand: no drivers.
            PreviewMotion::Graph => Animator {
                graph: self.graph.clone(),
                root_motion: self.root_motion,
                speed: 1.0,
                drivers: Vec::new(),
                ..animator
            },
            PreviewMotion::Clip(clip) => Animator {
                graph: String::new(),
                autoplay: clip.clone(),
                looping: true,
                root_motion: self.root_motion,
                speed: 1.0,
                drivers: Vec::new(),
                ..animator
            },
        };
        world
            .insert(root, animator)
            .map_err(|e| invalid(e.to_string()))?;
        world.update_global_transforms();
        self.state = GameState::new(
            world,
            stage_settings(),
            self.assets.clone(),
            Audio::silent(),
        );
        self.root = root;
        self.graph_modified = self.assets.modified(&self.graph);
        // Starts the animator (and the graph) with a zero step, then restores the
        // parameters set by hand.
        animation::update(&mut self.state, 0.0);
        if self.motion == PreviewMotion::Graph {
            for (name, v) in &self.params {
                let _ = animation::set_graph_parameter(&mut self.state, root, name, *v);
            }
        }
        self.state.world.update_global_transforms();
        Ok(())
    }

    /// The preview's world (what the viewport draws).
    pub fn world(&self) -> &World {
        &self.state.world
    }

    /// The preview's scene settings (sky, exposure).
    pub fn settings(&self) -> &SceneSettings {
        &self.state.settings
    }

    /// The model's root entity.
    pub fn root(&self) -> EntityId {
        self.root
    }

    /// The model root's position.
    pub fn position(&self) -> Vec3 {
        self.state.world.global_transform(self.root).translation()
    }

    /// Advances the preview by `dt` seconds of editor time (times the speed, at most
    /// [`MAX_STEP`]) when it plays; reloads the graph first when its file changed.
    pub fn step(&mut self, dt: f32) {
        if self.motion == PreviewMotion::Graph {
            let modified = self.assets.modified(&self.graph);
            if modified != self.graph_modified {
                self.graph_modified = modified;
                animation::reload_graph(&mut self.state, &self.graph);
            }
        }
        if !self.playing || !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let dt = dt.min(MAX_STEP) * self.speed;
        if dt <= 0.0 {
            return;
        }
        self.state.time.unscaled_delta = f64::from(dt);
        animation::update(&mut self.state, f64::from(dt));
        self.state.world.update_global_transforms();
        // Loop and reset: a model walking off is brought back.
        let p = self.position();
        if Vec3::new(p.x, 0.0, p.z).length() > WRAP_DISTANCE
            && let Some(mut t) = self.state.world.get::<Transform>(self.root).map(|t| *t)
        {
            t.translation = Vec3::new(0.0, t.translation.y, 0.0);
            let _ = self.state.world.insert(self.root, t);
            self.state.world.update_global_transforms();
        }
    }

    /// Sets a graph parameter (converted to its type) and remembers it.
    ///
    /// # Errors
    /// Clip mode, a non-finite value or an unknown parameter.
    pub fn set_param(&mut self, name: &str, value: f32) -> EditorResult<()> {
        if !value.is_finite() {
            return Err(invalid(format!("value must be finite, got {value}")));
        }
        if self.motion != PreviewMotion::Graph {
            return Err(EditorError::State(
                "the preview plays a single clip; switch it to the graph to set parameters".into(),
            ));
        }
        animation::set_graph_parameter(&mut self.state, self.root, name, value).map_err(invalid)?;
        // Triggers are used up by the transition they fire; only values are remembered.
        if let Some(p) = self
            .graph_state()
            .and_then(|s| s.parameters.into_iter().find(|p| p.name == name))
            && p.kind != "trigger"
        {
            self.params.insert(name.to_string(), value);
        }
        Ok(())
    }

    /// Plays what a live character plays: sets the preview's parameters to the values
    /// of `live` (a running character's graph, e.g. the one debugged during play), so the
    /// preview shows the same states and blends instead of stale hand-set values.
    /// Triggers are left alone (the character's own transition uses them up). The values
    /// set by hand are kept and come back with [`AnimPreview::stop_mirroring`].
    pub fn mirror(&mut self, live: &GraphSnapshot) {
        if self.motion != PreviewMotion::Graph {
            return;
        }
        self.mirroring = true;
        let current = self.graph_state();
        for p in live.parameters.iter().filter(|p| p.kind != "trigger") {
            if !p.value.is_finite() {
                continue;
            }
            let same = current.as_ref().is_some_and(|c| {
                c.parameters
                    .iter()
                    .any(|q| q.name == p.name && q.value == p.value)
            });
            if !same {
                let _ =
                    animation::set_graph_parameter(&mut self.state, self.root, &p.name, p.value);
            }
        }
    }

    /// Whether the preview mirrors a live character ([`AnimPreview::mirror`]).
    pub fn mirroring(&self) -> bool {
        self.mirroring
    }

    /// Ends [`AnimPreview::mirror`]: the preview starts again from the graph's entry
    /// with the parameters set by hand (the others at their defaults).
    ///
    /// # Errors
    /// The model cannot be instantiated again.
    pub fn stop_mirroring(&mut self) -> EditorResult<()> {
        if !std::mem::take(&mut self.mirroring) {
            return Ok(());
        }
        self.build()
    }

    /// Shows the pose of the current clip at `time` seconds (clip mode; the preview
    /// pauses).
    ///
    /// # Errors
    /// Graph mode or a non-finite time.
    pub fn seek(&mut self, time: f32) -> EditorResult<()> {
        let PreviewMotion::Clip(clip) = &self.motion else {
            return Err(EditorError::State(
                "scrubbing needs a single clip: pick one in the preview".into(),
            ));
        };
        let clip = clip.clone();
        animation::seek(&mut self.state, self.root, &clip, time).map_err(invalid)?;
        self.playing = false;
        Ok(())
    }

    /// Switches what plays (the preview restarts).
    ///
    /// # Errors
    /// A clip the model does not have.
    pub fn set_motion(&mut self, motion: PreviewMotion) -> EditorResult<()> {
        if let PreviewMotion::Clip(c) = &motion
            && !self.clips.iter().any(|(n, _)| n == c)
        {
            return Err(invalid(format!("{} has no clip \"{c}\"", self.model)));
        }
        if motion != self.motion {
            self.motion = motion;
            self.build()?;
        }
        Ok(())
    }

    /// Turns root motion on or off (the preview restarts from the origin).
    ///
    /// # Errors
    /// The model cannot be instantiated again.
    pub fn set_root_motion(&mut self, on: bool) -> EditorResult<()> {
        if on != self.root_motion {
            self.root_motion = on;
            self.build()?;
        }
        Ok(())
    }

    /// Starts again from the beginning (graph: the entry states and the parameters set).
    ///
    /// # Errors
    /// The model cannot be instantiated again.
    pub fn restart(&mut self) -> EditorResult<()> {
        self.build()
    }

    /// The running graph's state (graph mode).
    pub fn graph_state(&self) -> Option<GraphSnapshot> {
        animation::graph_snapshot(&self.state, self.root)
    }

    /// The clips playing.
    pub fn playback(&self) -> Option<AnimatorSnapshot> {
        animation::snapshot(&self.state, self.root)
    }

    /// The bones as lines (joint to parent joint) in `color`, for the skeleton display.
    pub fn skeleton_lines(&self, color: Vec4) -> Vec<DebugLine> {
        skeleton_lines(&self.state.world, color)
    }

    /// The preview's state for the RPC method.
    pub fn info(&self) -> AnimPreviewInfo {
        let p = self.position();
        AnimPreviewInfo {
            graph: self.graph.clone(),
            model: self.model.clone(),
            motion: self.motion.clone(),
            playing: self.playing,
            speed: self.speed,
            root_motion: self.root_motion,
            position: p.to_array(),
            clips: self.clips.clone(),
            state: self.graph_state(),
            playback: self.playback(),
        }
    }
}

impl EditorCore {
    /// The model a preview of graph `path` shows when none is chosen: the graph's own
    /// model, else the model of the first animator in the scene that uses the graph.
    pub fn anim_preview_default_model(&self, path: &str) -> Option<String> {
        if let Ok(graph) = self.read_anim_graph(path)
            && !graph.model.is_empty()
            && self.assets.exists(&graph.model)
        {
            return Some(graph.model);
        }
        let world = &self.world;
        self.anim_graph_users(path).into_iter().find_map(|id| {
            world
                .get::<Animator>(id)
                .map(|a| a.source.clone())
                .filter(|s| !s.is_empty())
        })
    }

    /// Opens (or returns) the animation preview of graph `path`, showing `model` (`None`:
    /// [`Self::anim_preview_default_model`]); a preview of another model is replaced. The
    /// preview starts playing, with root motion as the scene's first animator using the
    /// graph has it.
    ///
    /// # Errors
    /// The graph cannot be read, no model is known or the model has no animations.
    pub fn open_anim_preview(
        &mut self,
        path: &str,
        model: Option<&str>,
    ) -> EditorResult<&mut AnimPreview> {
        let graph = ember_runtime::core::anim_graph::graph_path(path)
            .map_err(|e| invalid(e.to_string()))?;
        self.read_anim_graph(&graph)?;
        let model = match model {
            Some(m) => ember_runtime::core::assets::normalize_path(m)
                .map_err(|e| invalid(e.to_string()))?,
            None => match self.anim_previews.get(&graph) {
                Some(p) => p.model.clone(),
                None => self.anim_preview_default_model(&graph).ok_or_else(|| {
                    invalid(format!(
                        "no model to preview {graph} with: pick one, or set the graph's model"
                    ))
                })?,
            },
        };
        self.anim_preview_clock += 1;
        let clock = self.anim_preview_clock;
        if self
            .anim_previews
            .get(&graph)
            .is_some_and(|p| p.model == model)
        {
            let p = self
                .anim_previews
                .get_mut(&graph)
                .ok_or_else(|| EditorError::State("preview vanished".into()))?;
            p.used = clock;
            return Ok(p);
        }
        let plan = self.model_import_plan(&model)?;
        let clips = self.model_clips(&model)?;
        if clips.is_empty() {
            return Err(invalid(format!("{model} has no animations to preview")));
        }
        let root_motion = self
            .anim_graph_users(&graph)
            .first()
            .and_then(|&id| self.world.get::<Animator>(id).map(|a| a.root_motion))
            .unwrap_or(false);
        let mut preview = AnimPreview {
            graph: graph.clone(),
            model,
            motion: PreviewMotion::Graph,
            playing: true,
            speed: 1.0,
            root_motion,
            clips,
            params: BTreeMap::new(),
            mirroring: false,
            state: GameState::new(
                World::new(),
                SceneSettings::default(),
                self.assets.clone(),
                Audio::silent(),
            ),
            root: EntityId::INVALID,
            graph_modified: None,
            plan,
            assets: self.assets.clone(),
            used: clock,
        };
        preview.build()?;
        while self.anim_previews.len() >= MAX_PREVIEWS {
            let oldest = self
                .anim_previews
                .iter()
                .min_by_key(|(_, p)| p.used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.anim_previews.remove(&k);
                }
                None => break,
            }
        }
        self.anim_previews.insert(graph.clone(), preview);
        self.anim_previews
            .get_mut(&graph)
            .ok_or_else(|| EditorError::State("preview vanished".into()))
    }

    /// The open preview of graph `path`.
    pub fn anim_preview(&self, path: &str) -> Option<&AnimPreview> {
        self.anim_previews.get(path)
    }

    /// The open preview of graph `path`, to change it.
    pub fn anim_preview_mut(&mut self, path: &str) -> Option<&mut AnimPreview> {
        self.anim_previews.get_mut(path)
    }

    /// Closes the preview of graph `path`. Returns whether one was open.
    pub fn close_anim_preview(&mut self, path: &str) -> bool {
        self.anim_previews.remove(path).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::anim_graph::{AnimMotion, AnimState, BlendPoint1D};

    fn fox_project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../projects/many_foxes/assets/models/Fox.glb"),
            dir.path().join("models/Fox.glb"),
        )
        .unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    /// A locomotion graph: a 1D blend space over `speed` from Survey to Run.
    fn locomotion(core: &mut EditorCore) -> String {
        let mut graph = ember_runtime::core::anim_graph::AnimGraph {
            model: "models/Fox.glb".into(),
            ..Default::default()
        };
        graph
            .parameters
            .push(ember_runtime::core::anim_graph::AnimParameter {
                name: "speed".into(),
                kind: ember_runtime::core::anim_graph::ParamKind::Float,
                default: 0.0,
            });
        graph.layers[0].states.push(AnimState {
            name: "Locomotion".into(),
            motion: AnimMotion::Blend1D {
                parameter: "speed".into(),
                points: vec![
                    BlendPoint1D {
                        clip: "Survey".into(),
                        value: 0.0,
                    },
                    BlendPoint1D {
                        clip: "Walk".into(),
                        value: 1.5,
                    },
                    BlendPoint1D {
                        clip: "Run".into(),
                        value: 5.0,
                    },
                ],
            },
            ..Default::default()
        });
        graph.layers[0].entry = "Locomotion".into();
        core.write_anim_graph("anim/fox.animgraph.ron", &graph, "Test graph")
            .unwrap();
        "anim/fox.animgraph.ron".into()
    }

    #[test]
    fn a_preview_runs_the_graph_and_its_parameters_without_play_mode() {
        let (_dir, mut core) = fox_project();
        let graph = locomotion(&mut core);
        let scene_entities = core.world.entities().len();
        let p = core.open_anim_preview(&graph, None).unwrap();
        assert_eq!(p.model, "models/Fox.glb", "the graph's own model");
        assert!(p.playing);
        p.step(1.0 / 30.0);
        let s = p.graph_state().unwrap();
        assert_eq!(s.layers[0].state.as_deref(), Some("Locomotion"));
        let blend = s.layers[0].blend.clone().unwrap();
        assert_eq!(blend.position[0], 0.0);
        assert!(blend.weights[0].1 > 0.99, "{blend:?}");
        // Drag the speed: the walk and run take over.
        p.set_param("speed", 3.0).unwrap();
        p.step(1.0 / 30.0);
        let blend = p.graph_state().unwrap().layers[0].blend.clone().unwrap();
        assert_eq!(blend.position[0], 3.0);
        assert!(
            blend.weights[1].1 > 0.1 && blend.weights[2].1 > 0.1,
            "{blend:?}"
        );
        assert!(p.set_param("nope", 1.0).is_err());
        assert!(p.set_param("speed", f32::NAN).is_err());
        // The parameters survive a restart.
        p.restart().unwrap();
        let s = p.graph_state().unwrap();
        assert_eq!(s.parameters[0].value, 3.0);
        // Bones for the skeleton display.
        assert!(p.skeleton_lines(Vec4::ONE).len() > 10);
        // The scene was never touched.
        assert_eq!(core.world.entities().len(), scene_entities);
        assert!(!core.is_playing());
    }

    #[test]
    fn clips_scrub_and_the_graph_reloads_when_saved() {
        let (_dir, mut core) = fox_project();
        let graph = locomotion(&mut core);
        let p = core.open_anim_preview(&graph, None).unwrap();
        assert!(p.seek(0.5).is_err(), "graph mode has no scrub");
        assert!(p.set_motion(PreviewMotion::Clip("Fly".into())).is_err());
        p.set_motion(PreviewMotion::Clip("Walk".into())).unwrap();
        p.seek(0.5).unwrap();
        assert!(!p.playing, "scrubbing pauses");
        let clip = &p.playback().unwrap().layers[0].clips[0];
        assert_eq!(clip.clip, "Walk");
        assert!((clip.time - 0.5).abs() < 1e-4);
        assert!(p.set_param("speed", 1.0).is_err(), "clip mode");
        p.playing = true;
        p.step(0.25);
        let t = p.playback().unwrap().layers[0].clips[0].time;
        assert!(
            (t - 0.6).abs() < 1e-3,
            "a long frame advances at most MAX_STEP: {t}"
        );

        // Back to the graph; an edit of the graph file reaches the running preview.
        p.set_motion(PreviewMotion::Graph).unwrap();
        let mut g = core.read_anim_graph(&graph).unwrap();
        g.layers[0].states.push(AnimState {
            name: "Idle".into(),
            motion: AnimMotion::Clip {
                clip: "Survey".into(),
            },
            ..Default::default()
        });
        g.layers[0].entry = "Idle".into();
        // A later modification time than the first write.
        std::thread::sleep(std::time::Duration::from_millis(20));
        core.write_anim_graph(&graph, &g, "Edit").unwrap();
        let p = core.anim_preview_mut(&graph).unwrap();
        p.restart().unwrap();
        p.step(0.01);
        assert_eq!(
            p.graph_state().unwrap().layers[0].state.as_deref(),
            Some("Idle")
        );
        assert!(core.close_anim_preview(&graph));
        assert!(!core.close_anim_preview(&graph));
    }

    #[test]
    fn root_motion_moves_the_model_and_wraps_back() {
        let (_dir, mut core) = fox_project();
        let graph = locomotion(&mut core);
        let p = core.open_anim_preview(&graph, None).unwrap();
        assert!(!p.root_motion, "no scene animator: off");
        p.set_motion(PreviewMotion::Clip("Run".into())).unwrap();
        for _ in 0..30 {
            p.step(0.05);
        }
        let still = p.position();
        p.set_root_motion(true).unwrap();
        let mut furthest = 0.0f32;
        for _ in 0..400 {
            p.step(0.05);
            let q = p.position();
            furthest = furthest.max(Vec3::new(q.x, 0.0, q.z).length());
        }
        assert!(
            still.length() < 1e-3,
            "in place without root motion: {still}"
        );
        assert!(furthest > 1.0, "root motion moves the fox: {furthest}");
        assert!(
            furthest <= WRAP_DISTANCE + 1.0,
            "and wraps back: {furthest}"
        );
    }

    #[test]
    fn previews_need_a_model_with_clips() {
        let (dir, mut core) = fox_project();
        let empty = ember_runtime::core::anim_graph::AnimGraph::default();
        core.write_anim_graph("a.animgraph.ron", &empty, "New")
            .unwrap();
        assert!(core.open_anim_preview("a.animgraph.ron", None).is_err());
        assert!(
            core.open_anim_preview("missing.animgraph.ron", None)
                .is_err()
        );
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../projects/sandbox/assets/models/textured_crate.glb"),
            dir.path().join("models/crate.glb"),
        )
        .unwrap();
        assert!(
            core.open_anim_preview("a.animgraph.ron", Some("models/crate.glb"))
                .is_err(),
            "no clips"
        );
        core.open_anim_preview("a.animgraph.ron", Some("models/Fox.glb"))
            .unwrap();
        // Reopening keeps the model.
        assert_eq!(
            core.open_anim_preview("a.animgraph.ron", None)
                .unwrap()
                .model,
            "models/Fox.glb"
        );
    }
}
