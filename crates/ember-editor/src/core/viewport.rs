//! Viewport operations shared by the GUI and automation: orthographic axis
//! views, saved camera views (bookmarks), the grid height, what a click or
//! a box selection selects, grid-snapped placement points, prefab
//! placement resting on a surface, selection bounds and measurements.
//!
//! The scene view and the JSON-RPC methods (`camera.*`, `selection.box`,
//! `level.placement_point`, `level.place_prefab`, `level.bounds`,
//! `level.measure`) call the same functions here, so a level built over
//! RPC behaves exactly like one built by hand. Bookmarks, the grid
//! height and the lighting of asset previews ([`PreviewEnvironment`]) are
//! per project and survive restarts (`.ember/viewport.ron`, written
//! atomically), in headless mode too.

use std::collections::BTreeSet;
use std::path::PathBuf;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::fsutil::atomic_write;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::core::{EntityId, MeshRenderer, Script, Transform, World};
use ember_runtime::renderer::CameraDesc;
use serde::{Deserialize, Serialize};

use super::level::subtree_corners;
use super::sky_presets::SkyPreset;
use super::{EditorCore, EditorError, EditorResult, SurfaceHit, invalid};
use crate::camera::{AxisView, CameraBookmark, world_to_screen};
use crate::snapping::snap_on_surface;

/// Number of bookmark slots (keys 1..9).
pub const BOOKMARK_SLOTS: usize = 9;
/// Largest grid height magnitude, in metres.
pub const MAX_GRID_HEIGHT: f32 = 10_000.0;
/// Largest bookmark file the editor reads.
const MAX_STATE_BYTES: u64 = 64 * 1024;
/// How far a placement ray reaches when it hits neither a mesh nor the
/// grid plane in front of the camera.
const MAX_PLACE_DISTANCE: f32 = 10_000.0;

/// Where asset previews are lit (material spheres, model thumbnails, the material graph
/// preview).
///
/// Like Unreal's material editor and Blender's material preview, previews use a neutral
/// studio by default, so a material looks the same whatever mood the open scene is in (a
/// tester previewing under the Sunset preset saw every material orange). The other choices
/// are the open scene's lighting (to judge an asset in the game's own light), a built-in
/// outdoor sky ([`SkyPreset`]) or one of the project's `.hdr` skies. HDRI previews always
/// show their own sky. Stored as its RPC form ([`PreviewEnvironment::as_str`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum PreviewEnvironment {
    /// A neutral studio: a grey sky and a fixed white key light.
    #[default]
    Studio,
    /// The open scene's sky (HDRI or gradient), ambient light, exposure,
    /// tone mapping and first active directional light.
    Scene,
    /// A built-in sky preset's sky, sun and exposure (one of [`PREVIEW_SKIES`]).
    Sky(SkyPreset),
    /// A chosen `.hdr` sky of the project (path) with the studio key light.
    Hdri(String),
}

/// The built-in skies previews can be lit by, in menu order.
pub const PREVIEW_SKIES: [SkyPreset; 4] = [
    SkyPreset::Day,
    SkyPreset::Overcast,
    SkyPreset::Sunset,
    SkyPreset::Night,
];

impl PreviewEnvironment {
    /// Parses the form the RPC methods use: `"studio"`, `"scene"`, `"sky:<preset>"`
    /// (`day`, `overcast`, `sunset`, `night`) or the project path of an `.hdr` file
    /// (normalized, not checked for existence).
    pub fn parse(text: &str) -> EditorResult<Self> {
        match text.trim() {
            "scene" => Ok(Self::Scene),
            "studio" => Ok(Self::Studio),
            t if t.starts_with("sky:") => {
                let name = &t["sky:".len()..];
                PREVIEW_SKIES
                    .into_iter()
                    .find(|p| p.name() == name)
                    .map(Self::Sky)
                    .ok_or_else(|| {
                        invalid(format!(
                            "unknown preview sky `{name}`: use day, overcast, sunset or night"
                        ))
                    })
            }
            path => {
                let path = ember_runtime::core::assets::normalize_path(path)
                    .map_err(|e| invalid(e.to_string()))?;
                if !path.to_ascii_lowercase().ends_with(".hdr") {
                    return Err(invalid(format!(
                        "preview environment must be \"studio\", \"scene\", \"sky:<day|overcast|sunset|night>\" or an .hdr path, not `{path}`"
                    )));
                }
                Ok(Self::Hdri(path))
            }
        }
    }

    /// The RPC form ([`Self::parse`] reads it back).
    pub fn as_str(&self) -> String {
        match self {
            Self::Scene => "scene".into(),
            Self::Studio => "studio".into(),
            Self::Sky(p) => format!("sky:{}", p.name()),
            Self::Hdri(path) => path.clone(),
        }
    }
}

impl From<PreviewEnvironment> for String {
    fn from(env: PreviewEnvironment) -> Self {
        env.as_str()
    }
}

impl TryFrom<String> for PreviewEnvironment {
    type Error = EditorError;

    fn try_from(text: String) -> EditorResult<Self> {
        Self::parse(&text)
    }
}

/// Per-project viewport state: saved views, the grid height and the
/// lighting of asset previews.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewportState {
    /// Height of the editor grid (and of the plane new objects are placed
    /// on when nothing is under the cursor).
    pub grid_height: f32,
    /// Saved camera views, slot 1 first.
    pub bookmarks: [Option<CameraBookmark>; BOOKMARK_SLOTS],
    /// Where asset previews are lit. Stored as `preview_lighting`: files
    /// written before the studio became the default kept the old default
    /// (`preview_environment: "scene"`) without anyone choosing it, so that key
    /// is read only for an explicit other choice.
    #[serde(rename = "preview_lighting")]
    pub preview_environment: PreviewEnvironment,
    /// The scene view's render switches (see [`super::show_flags`]).
    pub show: super::show_flags::ShowFlags,
    /// Changed since the last save (a grid-height drag saves on release).
    #[serde(skip)]
    unsaved: bool,
}

/// Reads `.ember/viewport.ron` field by field, so one damaged bookmark
/// does not lose the others or the grid height. Returns the state and how
/// many entries had to be dropped; `Err` only when the text is not RON at
/// all.
fn parse_viewport_state(text: &str) -> Result<(ViewportState, usize), String> {
    let value: ron::Value = ron::from_str(text).map_err(|e| e.to_string())?;
    let ron::Value::Map(map) = value else {
        return Err("expected a (grid_height: …, bookmarks: […]) structure".into());
    };
    let field = |name: &str| map.get(&ron::Value::String(name.into())).cloned();
    let mut state = ViewportState::default();
    let mut dropped = 0;
    if let Some(v) = field("grid_height") {
        match v.into_rust::<f32>() {
            Ok(h) => state.grid_height = h,
            Err(_) => dropped += 1,
        }
    }
    match field("bookmarks") {
        Some(ron::Value::Seq(items)) => {
            for (slot, item) in state.bookmarks.iter_mut().zip(items) {
                match item.into_rust::<Option<CameraBookmark>>() {
                    Ok(b) => *slot = b,
                    Err(_) => dropped += 1,
                }
            }
        }
        Some(_) => dropped += 1,
        None => {}
    }
    if let Some(v) = field("preview_lighting") {
        match v.into_rust::<PreviewEnvironment>() {
            Ok(e) => state.preview_environment = e,
            Err(_) => dropped += 1,
        }
    } else if let Some(v) = field("preview_environment") {
        // The key of older editors, whose default was the scene (see the field).
        match v.into_rust::<PreviewEnvironment>() {
            Ok(PreviewEnvironment::Scene) => {}
            Ok(e) => state.preview_environment = e,
            Err(_) => dropped += 1,
        }
    }
    if let Some(v) = field("show") {
        match v.into_rust::<super::show_flags::ShowFlags>() {
            Ok(f) => state.show = f,
            Err(_) => dropped += 1,
        }
    }
    Ok((state, dropped))
}

impl ViewportState {
    /// Drops invalid values (the file is user-editable).
    pub fn sanitized(mut self) -> Self {
        if !self.grid_height.is_finite() {
            self.grid_height = 0.0;
        }
        self.grid_height = self.grid_height.clamp(-MAX_GRID_HEIGHT, MAX_GRID_HEIGHT);
        for b in &mut self.bookmarks {
            if b.is_some_and(|b| !b.is_valid()) {
                *b = None;
            }
        }
        if let PreviewEnvironment::Hdri(path) = &self.preview_environment
            && PreviewEnvironment::parse(path).is_err()
        {
            self.preview_environment = PreviewEnvironment::Studio;
        }
        self
    }
}

/// `id` and its ancestors, from `id` up to the root.
fn ancestry(world: &World, id: EntityId) -> Vec<EntityId> {
    let mut chain = vec![id];
    let mut p = world.parent(id);
    while let Some(pid) = p {
        // Hierarchies are acyclic; the bound only guards corrupt data.
        if chain.len() > 10_000 {
            break;
        }
        chain.push(pid);
        p = world.parent(pid);
    }
    chain
}

/// Is `id` the root of an imported model placed before models were marked
/// as selection roots: an object with no mesh and no script of its own
/// whose direct children draw meshes of one glTF file and have no scripts
/// (a gameplay object built from a model's parts is picked part by part).
/// Looks at the direct children only: the hierarchy asks for every row.
fn is_legacy_model_root(world: &World, id: EntityId) -> bool {
    use ember_runtime::core::MeshSource;
    if world.has::<MeshRenderer>(id) || world.has::<Script>(id) {
        return false;
    }
    let mut path: Option<String> = None;
    let mut any = false;
    for c in world.children(id) {
        if world.has::<Script>(c) {
            return false;
        }
        if let Some(m) = world.get::<MeshRenderer>(c) {
            match &m.mesh {
                MeshSource::Gltf { path: p, .. } => {
                    if path.as_ref().is_some_and(|q| q != p) {
                        return false;
                    }
                    path = Some(p.clone());
                    any = true;
                }
                _ => return false,
            }
        }
    }
    any
}

/// Is `id` a *selection root*: an object a click on one of its parts
/// selects first (click again for the part, like a prefab in Unity)? Prefab
/// instance roots, imported models, animated characters, character
/// controllers (a player whose look is a child), blockout pieces and
/// objects marked "Select as Group" (groups made with Ctrl+G are) are;
/// plain parents and hierarchy folders are not, so their parts are picked
/// directly.
pub fn is_selection_root(world: &World, id: EntityId) -> bool {
    use ember_runtime::core::{Animator, Blockout, CharacterController, prefab::membership_of};
    let flags = world.editor_flags(id);
    if flags.folder {
        return false;
    }
    flags.select_as_group
        || membership_of(world, id).is_some_and(|m| m.is_root)
        || world.has::<Blockout>(id)
        || world.has::<Animator>(id)
        || world.has::<CharacterController>(id)
        || is_legacy_model_root(world, id)
}

/// Is `id` a group the user made (Ctrl+G, "Select as Group" on an empty
/// parent): picked as one object, but what it holds are the user's own
/// objects, not parts of a piece.
fn is_plain_group(world: &World, id: EntityId) -> bool {
    let flags = world.editor_flags(id);
    flags.select_as_group
        && world.record(id).is_ok_and(|r| {
            r.kinds().iter().all(|k| {
                matches!(
                    k.name(),
                    "name"
                        | "transform"
                        | "parent"
                        | "sibling_order"
                        | "editor_flags"
                        | "tags"
                        | "inactive"
                )
            })
        })
}

/// The status bar's count, `(objects, parts)`: objects are what the user
/// placed or created (folders and groups included); parts are the
/// entities inside pieces built of several (imported models, prefab
/// instances, blockout pieces with parts, Create → Gameplay pieces,
/// characters), which are details of one object. One Goal is one object
/// however many entities it has. Sums to the world's entity count.
pub fn object_and_part_counts(world: &World) -> (usize, usize) {
    let ids = world.entities();
    let mut parts = 0;
    for &id in &ids {
        let mut cursor = world.parent(id);
        let mut steps = 0;
        while let Some(p) = cursor {
            if is_selection_root(world, p) && !is_plain_group(world, p) {
                parts += 1;
                break;
            }
            steps += 1;
            if steps > ids.len() {
                break;
            }
            cursor = world.parent(p);
        }
    }
    (ids.len() - parts, parts)
}

/// What a click on `id` selects (Unity's rule). With nothing on its
/// ancestry selected: the outermost selection root above the object (see
/// [`is_selection_root`]), or the object itself when there is none. Once
/// an entity on the ancestry is selected, the next selection root below it
/// towards the object, else the object (click again to drill down); once
/// the object itself is selected, the object.
///
/// Parts of a prefab instance whose children are locked (Godot's Editable
/// Children off) are never picked: a click on one is a click on the
/// instance.
pub fn pick_target(world: &World, id: EntityId, selected: &[EntityId]) -> EntityId {
    if let Some(owner) = ember_runtime::core::prefab::locked_owner(world, id) {
        return pick_target(world, owner, selected);
    }
    if selected.contains(&id) {
        return id;
    }
    let chain = ancestry(world, id);
    // Indices on the chain (object = 0, root last) of selection roots.
    let roots: Vec<usize> = (1..chain.len())
        .filter(|&i| is_selection_root(world, chain[i]))
        .collect();
    let below = match chain.iter().position(|a| selected.contains(a)) {
        Some(k) => k,
        None => chain.len(),
    };
    roots
        .iter()
        .rev()
        .find(|&&i| i < below)
        .map_or(id, |&i| chain[i])
}

/// `target` (what a click on `part` selects, [`pick_target`]) kept inside a local view
/// showing `only`: a group above the isolated objects is not in view, so the highest
/// ancestor of `part` that is shown is selected instead. Without a local view (`None`),
/// `target` itself.
#[must_use]
pub fn pick_in_view(
    world: &World,
    part: EntityId,
    target: EntityId,
    only: Option<&ember_runtime::core::IdSet>,
) -> EntityId {
    let Some(only) = only else { return target };
    if only.contains(&target) {
        return target;
    }
    ancestry(world, part)
        .into_iter()
        .take_while(|e| only.contains(e))
        .last()
        .unwrap_or(part)
}

/// Entities a box selection between the viewport pixels `a` and `b`
/// (camera `cam`, viewport `size`) selects: every visible, active object
/// (mesh, camera, light, sound) whose origin projects into the box, mapped
/// to what a click on it would select given the current selection
/// `selected` (see [`pick_target`]), but a group only when all of its
/// visible parts are inside the box: a box around a whole imported model
/// selects the model, a box around three crates of a level folder selects
/// the three crates (or the smallest groups wholly inside). Pick-locked
/// entities are skipped. In ascending id order, without duplicates. Boxes
/// smaller than 4 pixels select nothing (they are clicks). In a local view
/// showing `only`, the rest of the scene is out of reach ([`pick_in_view`]).
pub fn box_select_targets(
    world: &World,
    cam: &CameraDesc,
    size: Vec2,
    a: Vec2,
    b: Vec2,
    selected: &[EntityId],
    only: Option<&ember_runtime::core::IdSet>,
) -> Vec<EntityId> {
    let lo = a.min(b);
    let hi = a.max(b);
    if !(lo.is_finite() && hi.is_finite()) || (hi.x - lo.x < 4.0 && hi.y - lo.y < 4.0) {
        return Vec::new();
    }
    let inactive = world.inactive_entities();
    let shown = |id: EntityId| {
        !inactive.contains(&id)
            && only.is_none_or(|o| o.contains(&id))
            && selectable_in_view(world, id)
            && !world.is_pick_locked(id)
    };
    let inside: BTreeSet<EntityId> = world
        .entities()
        .into_iter()
        .filter(|id| shown(*id))
        .filter(|id| {
            let p = world.global_transform(*id).translation();
            world_to_screen(cam, p, size)
                .is_some_and(|s| s.x >= lo.x && s.x <= hi.x && s.y >= lo.y && s.y <= hi.y)
        })
        .collect();
    // Whether every visible part of a group is inside the box.
    let mut whole: std::collections::HashMap<EntityId, bool> = std::collections::HashMap::new();
    let mut wholly_inside = |g: EntityId| {
        *whole.entry(g).or_insert_with(|| {
            std::iter::once(g)
                .chain(world.descendants(g))
                .filter(|d| shown(*d))
                .all(|d| inside.contains(&d))
        })
    };
    let mut out = BTreeSet::new();
    for &id in &inside {
        let target = pick_in_view(world, id, pick_target(world, id, selected), only);
        // From the target down towards the object: the first level whose
        // parts all lie inside the box.
        let chain = ancestry(world, id);
        let from = chain.iter().position(|e| *e == target).unwrap_or(0);
        let pick = chain[..=from]
            .iter()
            .rev()
            .copied()
            .find(|g| *g == id || wholly_inside(*g))
            .unwrap_or(id);
        // Never a part of an instance whose children are locked.
        let pick = if ember_runtime::core::prefab::locked_owner(world, pick).is_some() {
            target
        } else {
            pick
        };
        out.insert(pick);
    }
    out.into_iter().collect()
}

/// Objects the scene view shows something for (a visible mesh or an icon).
fn selectable_in_view(world: &World, id: EntityId) -> bool {
    use ember_runtime::core::{AudioSource, Camera, DirectionalLight, PointLight, SpotLight};
    world.get::<MeshRenderer>(id).is_some_and(|m| m.visible)
        || world.has::<Camera>(id)
        || world.has::<DirectionalLight>(id)
        || world.has::<PointLight>(id)
        || world.has::<SpotLight>(id)
        || world.has::<AudioSource>(id)
}

/// A measurement between two points.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Measurement {
    /// Straight-line distance.
    pub distance: f32,
    /// `to - from`.
    pub delta: Vec3,
    /// Horizontal (XZ) distance.
    pub horizontal: f32,
}

/// Measures from `from` to `to`.
pub fn measure(from: Vec3, to: Vec3) -> Measurement {
    let delta = to - from;
    Measurement {
        distance: delta.length(),
        delta,
        horizontal: Vec2::new(delta.x, delta.z).length(),
    }
}

/// Validates a bookmark slot number (1..=9) and returns its index.
fn slot_index(slot: usize) -> EditorResult<usize> {
    if (1..=BOOKMARK_SLOTS).contains(&slot) {
        Ok(slot - 1)
    } else {
        Err(invalid(format!(
            "bookmark slot must be within 1..={BOOKMARK_SLOTS} (got {slot})"
        )))
    }
}

impl EditorCore {
    fn viewport_state_path(&self) -> PathBuf {
        self.project_dir.join(".ember").join("viewport.ron")
    }

    /// Loads the saved views and grid height (missing or broken files leave
    /// the defaults; a broken file is reported in the log).
    pub(super) fn load_viewport_state(&mut self) {
        let path = self.viewport_state_path();
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        if meta.len() > MAX_STATE_BYTES {
            self.log
                .warn("editor", ".ember/viewport.ron is too large; ignored");
            return;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                self.log
                    .warn("editor", format!(".ember/viewport.ron unreadable: {e}"));
                return;
            }
        };
        // Whatever cannot be read is kept in a backup before the next save
        // rewrites the file without it.
        let problem = match parse_viewport_state(&text) {
            Ok((s, 0)) => {
                self.viewport = s.sanitized();
                return;
            }
            Ok((s, dropped)) => {
                self.viewport = s.sanitized();
                format!(
                    "{dropped} damaged entr{} skipped",
                    if dropped == 1 { "y" } else { "ies" }
                )
            }
            Err(e) => format!("ignored: {e}"),
        };
        let backup = path.with_extension("ron.bak");
        let kept = match atomic_write(&backup, text.as_bytes()) {
            Ok(()) => "the original is kept in .ember/viewport.ron.bak".to_string(),
            Err(e) => format!("could not back it up: {e}"),
        };
        self.log
            .warn("editor", format!(".ember/viewport.ron: {problem}; {kept}"));
    }

    fn save_viewport_state(&mut self) -> EditorResult<()> {
        let path = self.viewport_state_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| EditorError::Io(e.to_string()))?;
        }
        let text = ron::ser::to_string_pretty(&self.viewport, ron::ser::PrettyConfig::default())
            .map_err(|e| EditorError::Io(e.to_string()))?;
        atomic_write(&path, text.as_bytes())
            .map_err(|e| EditorError::Io(format!("{}: {e}", path.display())))
    }

    /// Saves the state; a failure is a warning (the change is in effect
    /// for this session anyway).
    pub(super) fn persist_viewport_state(&mut self) {
        self.viewport.unsaved = false;
        if let Err(e) = self.save_viewport_state() {
            self.log
                .warn("editor", format!("cannot save the camera views: {e}"));
        }
    }

    /// The saved views and grid height.
    pub fn viewport_state(&self) -> &ViewportState {
        &self.viewport
    }

    /// Looks at the camera focus from an axis side (orthographic when
    /// `ortho`), keeping the focus and zoom.
    pub fn set_axis_view(&mut self, view: AxisView, ortho: bool) {
        self.editor_camera.set_axis_view(view, ortho);
    }

    /// Saves the current editor view in bookmark `slot` (1..=9).
    pub fn save_bookmark(&mut self, slot: usize) -> EditorResult<CameraBookmark> {
        let i = slot_index(slot)?;
        let b = self.editor_camera.bookmark();
        if !b.is_valid() {
            return Err(invalid("the current view is not valid"));
        }
        self.viewport.bookmarks[i] = Some(b);
        self.persist_viewport_state();
        Ok(b)
    }

    /// Moves the editor camera to bookmark `slot` (1..=9).
    pub fn restore_bookmark(&mut self, slot: usize) -> EditorResult<CameraBookmark> {
        let i = slot_index(slot)?;
        let b = self.viewport.bookmarks[i].ok_or_else(|| {
            invalid(format!(
                "no view saved in slot {slot} (press Ctrl+{slot} in the scene view to save one)"
            ))
        })?;
        if !self.editor_camera.apply_bookmark(&b) {
            return Err(invalid(format!("the view in slot {slot} is invalid")));
        }
        Ok(b)
    }

    /// Forgets bookmark `slot` (1..=9). Returns whether one was saved.
    pub fn clear_bookmark(&mut self, slot: usize) -> EditorResult<bool> {
        let i = slot_index(slot)?;
        let had = self.viewport.bookmarks[i].take().is_some();
        if had {
            self.persist_viewport_state();
        }
        Ok(had)
    }

    /// Where asset previews are lit.
    pub fn preview_environment(&self) -> &PreviewEnvironment {
        &self.viewport.preview_environment
    }

    /// Changes where asset previews are lit (an HDRI must exist) and saves
    /// the choice with the project's viewport state.
    pub fn set_preview_environment(&mut self, env: PreviewEnvironment) -> EditorResult<()> {
        if let PreviewEnvironment::Hdri(path) = &env {
            PreviewEnvironment::parse(path)?;
            if !self.assets.exists(path) {
                return Err(invalid(format!("`{path}` does not exist")));
            }
        }
        if self.viewport.preview_environment != env {
            self.viewport.preview_environment = env;
            self.persist_viewport_state();
        }
        Ok(())
    }

    /// Sets the grid height (finite, within ±[`MAX_GRID_HEIGHT`]).
    pub fn set_grid_height(&mut self, height: f32) -> EditorResult<()> {
        if !height.is_finite() || height.abs() > MAX_GRID_HEIGHT {
            return Err(invalid(format!(
                "grid height must be a finite number within ±{MAX_GRID_HEIGHT} m"
            )));
        }
        if self.viewport.grid_height != height {
            self.viewport.grid_height = height;
            self.persist_viewport_state();
        }
        Ok(())
    }

    /// Sets the grid height without saving it yet (while a value is being
    /// dragged); [`EditorCore::commit_viewport_state`] saves it. Invalid
    /// heights are rejected like [`EditorCore::set_grid_height`].
    pub fn preview_grid_height(&mut self, height: f32) -> EditorResult<()> {
        if !height.is_finite() || height.abs() > MAX_GRID_HEIGHT {
            return Err(invalid(format!(
                "grid height must be a finite number within ±{MAX_GRID_HEIGHT} m"
            )));
        }
        if self.viewport.grid_height != height {
            self.viewport.grid_height = height;
            self.viewport.unsaved = true;
        }
        Ok(())
    }

    /// Saves previewed viewport changes, if any.
    pub fn commit_viewport_state(&mut self) {
        if self.viewport.unsaved {
            self.persist_viewport_state();
        }
    }

    /// The grid height.
    pub fn grid_height(&self) -> f32 {
        self.viewport.grid_height
    }

    /// The world-space bounding box of the visible meshes of `ids` and
    /// their descendants (objects without geometry count with their
    /// origin). `None` when no id exists.
    pub fn world_bounds(&mut self, ids: &[EntityId]) -> Option<(Vec3, Vec3)> {
        let roots: Vec<EntityId> = {
            let world = self.active_world();
            ids.iter()
                .copied()
                .filter(|id| world.contains(*id))
                .collect()
        };
        if roots.is_empty() {
            return None;
        }
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let points = self.subtree_vertices(&roots);
        let world = self.active_world();
        let origins = roots
            .iter()
            .filter(|r| {
                // Roots whose subtree has geometry are covered by it.
                !std::iter::once(**r)
                    .chain(world.descendants(**r))
                    .any(|e| world.get::<MeshRenderer>(e).is_some_and(|m| m.visible))
            })
            .map(|r| world.global_transform(*r).translation());
        for p in points.into_iter().chain(origins) {
            lo = lo.min(p);
            hi = hi.max(p);
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// What F frames with nothing selected: the bounds of every active top-level object
    /// with something visible in it (a level's geometry; lights, cameras and empty
    /// helpers without meshes do not stretch it), or of every top-level object's origin
    /// when nothing has geometry. `None` for an empty scene.
    pub fn scene_bounds(&mut self) -> Option<(Vec3, Vec3)> {
        let (shown, all) = {
            let world = self.active_world();
            let all: Vec<EntityId> = world
                .roots()
                .into_iter()
                .filter(|r| world.is_active(*r))
                .collect();
            let shown: Vec<EntityId> = all
                .iter()
                .copied()
                .filter(|r| {
                    std::iter::once(*r).chain(world.descendants(*r)).any(|e| {
                        world.is_active(e)
                            && world.get::<MeshRenderer>(e).is_some_and(|m| m.visible)
                    })
                })
                .collect();
            (shown, all)
        };
        if shown.is_empty() {
            self.world_bounds(&all)
        } else {
            self.world_bounds(&shown)
        }
    }

    /// Where something placed along the ray lands: the nearest visible mesh
    /// surface, else the grid plane (at [`EditorCore::grid_height`]) in front
    /// of the camera, else a point 10 m along the ray. With `snap`, the hit
    /// is moved onto the grid of that step within the surface (see
    /// [`snap_on_surface`]); the coordinate along the surface normal is
    /// kept, so the point stays on the surface. `exclude` (and
    /// descendants) are ignored.
    pub fn placement_point(
        &mut self,
        origin: Vec3,
        dir: Vec3,
        snap: Option<f32>,
        exclude: &[EntityId],
    ) -> EditorResult<SurfaceHit> {
        let dir = dir.normalize_or_zero();
        if !origin.is_finite() || dir == Vec3::ZERO {
            return Err(invalid("the ray must be finite with a non-zero direction"));
        }
        if let Some(s) = snap
            && !(s.is_finite() && s > 0.0)
        {
            return Err(invalid("the snap step must be a positive number"));
        }
        let mesh = self.raycast_surface(origin, dir, exclude, false);
        let h = self.viewport.grid_height;
        let plane = (dir.y.abs() > 1e-6)
            .then(|| (h - origin.y) / dir.y)
            .filter(|t| *t > 0.0 && *t < MAX_PLACE_DISTANCE)
            .map(|t| SurfaceHit {
                entity: None,
                point: origin + dir * t,
                normal: if dir.y < 0.0 { Vec3::Y } else { Vec3::NEG_Y },
                distance: t,
                primitive: None,
            });
        let mut hit = match (mesh, plane) {
            (Some(m), Some(p)) => {
                if m.distance <= p.distance {
                    m
                } else {
                    p
                }
            }
            (Some(m), None) => m,
            (None, Some(p)) => p,
            (None, None) => SurfaceHit {
                entity: None,
                point: origin + dir * 10.0,
                normal: -dir,
                distance: 10.0,
                primitive: None,
            },
        };
        if let Some(step) = snap {
            hit.point = snap_on_surface(hit.point, hit.normal, step);
        }
        Ok(hit)
    }

    /// Instantiates the prefab `path` so its lowest point rests on `point`
    /// (a surface with normal `normal`, usually from
    /// [`EditorCore::placement_point`]), as one undo step. The instance
    /// keeps the prefab root's own rotation and gets a unique name.
    pub fn place_prefab(
        &mut self,
        path: &str,
        point: Vec3,
        normal: Vec3,
    ) -> EditorResult<EntityId> {
        self.place_prefab_in(
            path,
            point,
            normal,
            0.0,
            super::placement::Nest::ROOT,
            false,
        )
    }

    /// The bounding box of a prefab's geometry around its root pivot (in
    /// world orientation, the root at the origin): what placing it covers
    /// (the placement palette's ghost). A prefab without meshes is a point.
    pub fn prefab_extent(&mut self, path: &str) -> EditorResult<(Vec3, Vec3)> {
        let (_, _, points) = self.prefab_points(path)?;
        let lo = points
            .iter()
            .fold(Vec3::splat(f32::INFINITY), |a, p| a.min(*p));
        let hi = points
            .iter()
            .fold(Vec3::splat(f32::NEG_INFINITY), |a, p| a.max(*p));
        Ok(if lo.is_finite() && hi.is_finite() {
            (lo, hi)
        } else {
            (Vec3::ZERO, Vec3::ZERO)
        })
    }

    /// A prefab measured in a scratch world: its normalized path, the
    /// root's saved transform and its geometry's corner points around the
    /// root pivot.
    pub(crate) fn prefab_points(
        &mut self,
        path: &str,
    ) -> EditorResult<(String, Transform, Vec<Vec3>)> {
        let path = ember_runtime::core::assets::normalize_path(path)
            .map_err(|e| invalid(e.to_string()))?;
        if !self.assets.exists(&path) {
            return Err(EditorError::Io(format!("asset `{path}` not found")));
        }
        // A plain copy in a scratch world measures the prefab's geometry
        // around its root before the real, linked instance is made.
        let mut scratch = World::new();
        let root = self
            .prefabs
            .instantiate(&mut scratch, &path, None, None, false)
            .map_err(|e| invalid(e.to_string()))?;
        let start = scratch
            .get::<Transform>(root)
            .map(|t| *t)
            .unwrap_or_default();
        let mut origin = start;
        origin.translation = Vec3::ZERO;
        let _ = scratch.insert(root, origin);
        scratch.update_global_transforms();
        let points = subtree_corners(&scratch, &mut self.level, root);
        Ok((path, start, points))
    }

    /// Is the entity's world position off the X/Z grid of `step` (test
    /// helper for placement)?
    #[cfg(test)]
    pub(crate) fn off_grid(&self, id: EntityId, step: f32) -> bool {
        let p = self.active_world().global_transform(id).translation();
        [p.x, p.z]
            .iter()
            .any(|v| ((v / step).round() * step - v).abs() > 1e-4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::EditorCamera;
    use ember_runtime::core::{Material, Primitive};

    fn project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    fn mesh(core: &mut EditorCore, name: &str, pos: Vec3, parent: Option<EntityId>) -> EntityId {
        let id = core
            .create_entity(name, parent, Some(Transform::from_translation(pos)))
            .unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                id,
                MeshRenderer::primitive(Primitive::Cube, Material::default()),
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        id
    }

    #[test]
    fn bookmarks_save_restore_and_persist() {
        let (dir, mut core) = project();
        core.editor_camera.focus = Vec3::new(5.0, 1.0, -3.0);
        core.set_axis_view(AxisView::Top, true);
        let saved = core.save_bookmark(3).unwrap();
        assert!(saved.ortho);
        core.editor_camera = EditorCamera::default();
        let back = core.restore_bookmark(3).unwrap();
        assert_eq!(back, saved);
        assert_eq!(core.editor_camera.focus, Vec3::new(5.0, 1.0, -3.0));
        assert_eq!(core.editor_camera.axis_view(), Some(AxisView::Top));
        // Bad slots and empty slots are errors with a hint.
        assert!(core.save_bookmark(0).is_err());
        assert!(core.save_bookmark(10).is_err());
        let e = core.restore_bookmark(4).unwrap_err().to_string();
        assert!(e.contains("Ctrl+4"), "{e}");
        // The file survives a restart; clearing removes it.
        core.set_grid_height(2.5).unwrap();
        drop(core);
        let mut core = EditorCore::open(dir.path(), false).unwrap();
        assert_eq!(core.viewport_state().bookmarks[2], Some(saved));
        assert_eq!(core.grid_height(), 2.5);
        assert!(core.clear_bookmark(3).unwrap());
        assert!(!core.clear_bookmark(3).unwrap());
        assert!(core.restore_bookmark(3).is_err());
    }

    #[test]
    fn the_preview_environment_is_validated_and_persists() {
        let (dir, mut core) = project();
        assert_eq!(core.preview_environment(), &PreviewEnvironment::Studio);
        assert_eq!(
            PreviewEnvironment::parse("scene").unwrap(),
            PreviewEnvironment::Scene
        );
        assert_eq!(
            PreviewEnvironment::parse("sky:sunset").unwrap(),
            PreviewEnvironment::Sky(SkyPreset::Sunset)
        );
        for sky in PREVIEW_SKIES {
            let env = PreviewEnvironment::Sky(sky);
            assert_eq!(PreviewEnvironment::parse(&env.as_str()).unwrap(), env);
        }
        assert!(PreviewEnvironment::parse("sky:studio").is_err());
        assert!(PreviewEnvironment::parse("sky:dusk").is_err());
        assert_eq!(
            PreviewEnvironment::parse("./skies//noon.HDR").unwrap(),
            PreviewEnvironment::Hdri("skies/noon.HDR".into())
        );
        for bad in ["../sky.hdr", "sky.png", "/etc/passwd"] {
            assert!(PreviewEnvironment::parse(bad).is_err(), "{bad}");
        }
        let sky = PreviewEnvironment::Hdri("sky.hdr".into());
        assert!(
            core.set_preview_environment(sky.clone()).is_err(),
            "missing"
        );
        std::fs::write(dir.path().join("sky.hdr"), b"#?RADIANCE").unwrap();
        core.set_preview_environment(sky.clone()).unwrap();
        assert_eq!(PreviewEnvironment::parse(&sky.as_str()).unwrap(), sky);
        drop(core);
        let core = EditorCore::open(dir.path(), false).unwrap();
        assert_eq!(core.preview_environment(), &sky);
        // A bad path in the (user-editable) file falls back to the studio.
        let s = ViewportState {
            preview_environment: PreviewEnvironment::Hdri("../x.hdr".into()),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(s.preview_environment, PreviewEnvironment::Studio);
    }

    #[test]
    fn old_viewport_files_move_from_the_old_scene_default_to_the_studio() {
        // Written by an editor whose default was the scene: nobody chose it.
        let (state, dropped) =
            parse_viewport_state(r#"(grid_height: 1.0, preview_environment: "scene")"#).unwrap();
        assert_eq!(dropped, 0);
        assert_eq!(state.preview_environment, PreviewEnvironment::Studio);
        assert_eq!(state.grid_height, 1.0);
        // An explicit other choice survives.
        let (state, _) =
            parse_viewport_state(r#"(preview_environment: "skies/noon.hdr")"#).unwrap();
        assert_eq!(
            state.preview_environment,
            PreviewEnvironment::Hdri("skies/noon.hdr".into())
        );
        // The new key keeps the scene when chosen, and round-trips.
        let state = ViewportState {
            preview_environment: PreviewEnvironment::Scene,
            ..Default::default()
        };
        let text = ron::to_string(&state).unwrap();
        assert!(text.contains("preview_lighting"), "{text}");
        let (back, _) = parse_viewport_state(&text).unwrap();
        assert_eq!(back.preview_environment, PreviewEnvironment::Scene);
    }

    #[test]
    fn broken_viewport_files_are_ignored_with_a_warning() {
        let (dir, _core) = project();
        let path = dir.path().join(".ember").join("viewport.ron");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not ron at all (").unwrap();
        let core = EditorCore::open(dir.path(), false).unwrap();
        assert_eq!(core.viewport_state(), &ViewportState::default());
        assert!(
            core.log
                .entries()
                .any(|e| e.message.contains("viewport.ron"))
        );
        // Garbage values are dropped field by field.
        let s = ViewportState {
            grid_height: f32::NAN,
            bookmarks: [Some(CameraBookmark {
                focus: [0.0; 3],
                yaw: 0.0,
                pitch: 0.0,
                distance: -2.0,
                ortho: false,
            }); BOOKMARK_SLOTS],
            ..Default::default()
        }
        .sanitized();
        assert_eq!(s, ViewportState::default());
        let s = ViewportState {
            grid_height: 1.0e9,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(s.grid_height, MAX_GRID_HEIGHT);
    }

    #[test]
    fn dragging_the_grid_height_saves_once_on_release() {
        let (d, mut core) = project();
        let file = d.path().join(".ember/viewport.ron");
        for i in 1..=20 {
            core.preview_grid_height(i as f32 * 0.1).unwrap();
        }
        assert!(!file.exists(), "nothing written while dragging");
        assert!(core.preview_grid_height(f32::NAN).is_err());
        core.commit_viewport_state();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("grid_height: 2.0"), "{saved}");
        // Nothing pending: no rewrite.
        std::fs::remove_file(&file).unwrap();
        core.commit_viewport_state();
        assert!(!file.exists());
    }

    #[test]
    fn a_damaged_viewport_file_keeps_what_it_can_and_is_backed_up() {
        let (d, core) = project();
        drop(core);
        let ember = d.path().join(".ember");
        std::fs::create_dir_all(&ember).unwrap();
        let good =
            "Some((focus: (1.0, 2.0, 3.0), yaw: 0.5, pitch: 0.3, distance: 8.0, ortho: true))";
        std::fs::write(
            ember.join("viewport.ron"),
            format!(
                "(grid_height: 1.5, bookmarks: [{good}, Some((focus: \"oops\")), None, {good}])"
            ),
        )
        .unwrap();
        let core = EditorCore::open(d.path(), true).unwrap();
        assert_eq!(core.grid_height(), 1.5);
        let b = &core.viewport_state().bookmarks;
        assert!(b[0].is_some() && b[1].is_none() && b[3].is_some());
        assert!(ember.join("viewport.ron.bak").exists());
        // Not RON at all: defaults, and the text survives in the backup.
        drop(core);
        std::fs::write(ember.join("viewport.ron"), "{{ not ron").unwrap();
        let mut core = EditorCore::open(d.path(), true).unwrap();
        assert_eq!(core.grid_height(), 0.0);
        core.set_grid_height(3.0).unwrap();
        let bak = std::fs::read_to_string(ember.join("viewport.ron.bak")).unwrap();
        assert_eq!(bak, "{{ not ron");
    }

    #[test]
    fn grid_height_is_validated() {
        let (_d, mut core) = project();
        assert!(core.set_grid_height(f32::NAN).is_err());
        assert!(core.set_grid_height(MAX_GRID_HEIGHT * 2.0).is_err());
        core.set_grid_height(-3.0).unwrap();
        assert_eq!(core.grid_height(), -3.0);
    }

    #[test]
    fn click_and_box_select_the_same_group() {
        let (_d, mut core) = project();
        let group = core.create_entity("Model", None, None).unwrap();
        core.set_editor_flags(&[group], "Select as group", |f| f.select_as_group = true)
            .unwrap();
        let part = mesh(&mut core, "Part", Vec3::new(0.0, 0.5, 0.0), Some(group));
        let lone = mesh(&mut core, "Lone", Vec3::new(3.0, 0.5, 0.0), None);
        let world = &core.world;
        assert_eq!(pick_target(world, part, &[]), group);
        // Drill down once the group is selected.
        assert_eq!(pick_target(world, part, &[group]), part);
        assert_eq!(pick_target(world, lone, &[]), lone);
        let cam = EditorCamera::default().desc();
        let size = Vec2::new(800.0, 600.0);
        let all = box_select_targets(world, &cam, size, Vec2::ZERO, size, &[], None);
        assert!(all.contains(&group) && all.contains(&lone), "{all:?}");
        assert!(!all.contains(&part), "the box picks the group like a click");
        // A tiny box is a click; an empty area selects nothing.
        assert!(
            box_select_targets(world, &cam, size, Vec2::ONE, Vec2::splat(2.0), &[], None)
                .is_empty()
        );
        let s = world_to_screen(&cam, Vec3::new(3.0, 0.5, 0.0), size).unwrap();
        let only = box_select_targets(world, &cam, size, s - 10.0, s + 10.0, &[], None);
        assert_eq!(only, vec![lone]);
        // A plain parent is no selection root: its parts are picked.
        let plain = core.create_entity("Player", None, None).unwrap();
        let body = mesh(&mut core, "Body", Vec3::new(-3.0, 0.5, 0.0), Some(plain));
        assert_eq!(pick_target(&core.world, body, &[]), body);
        // Locked objects are never box-selected.
        core.set_editor_flags(&[lone], "Lock", |f| f.locked = true)
            .unwrap();
        let only = box_select_targets(&core.world, &cam, size, s - 10.0, s + 10.0, &[], None);
        assert!(only.is_empty(), "{only:?}");
    }

    #[test]
    fn plain_groups_and_folders_pick_parts_selection_roots_pick_whole() {
        let (_d, mut core) = project();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        // Environment (folder) / Crates (plain group) / Crate 0..3, and a
        // model (selection root) inside the plain group.
        let env = core.create_scene_folder("Environment", None, &[]).unwrap();
        let crates = core.create_entity("Crates", Some(env), None).unwrap();
        let c: Vec<EntityId> = (0..4)
            .map(|i| {
                mesh(
                    &mut core,
                    &format!("Crate {i}"),
                    Vec3::new(i as f32 * 1.5 - 2.0, 0.5, 0.0),
                    Some(crates),
                )
            })
            .collect();
        let model = core.create_entity("Model", Some(crates), None).unwrap();
        core.set_editor_flags(&[model], "Select as group", |f| f.select_as_group = true)
            .unwrap();
        let inner = core.create_entity("Inner", Some(model), None).unwrap();
        core.set_editor_flags(&[inner], "Select as group", |f| f.select_as_group = true)
            .unwrap();
        let wheel = mesh(&mut core, "Wheel", Vec3::new(0.0, 0.5, 4.0), Some(inner));
        let world = &core.world;
        // A part of a plain group or folder is picked directly.
        assert_eq!(pick_target(world, c[0], &[]), c[0]);
        assert_eq!(pick_target(world, c[0], &[env]), c[0]);
        // A model part: the outermost selection root, then the next one
        // down, then the part.
        assert_eq!(pick_target(world, wheel, &[]), model);
        assert_eq!(pick_target(world, wheel, &[model]), inner);
        assert_eq!(pick_target(world, wheel, &[inner]), wheel);
        assert_eq!(pick_target(world, wheel, &[wheel]), wheel);
        assert_eq!(
            pick_target(world, wheel, &[c[1]]),
            model,
            "another branch selected"
        );
        assert!(!is_selection_root(world, env) && !is_selection_root(world, crates));
        // Boxes pick the crates themselves, never the plain group.
        let cam = EditorCamera::default().desc();
        let size = Vec2::new(800.0, 600.0);
        let all = box_select_targets(world, &cam, size, Vec2::ZERO, size, &[], None);
        for crate_ in &c {
            assert!(all.contains(crate_), "{all:?}");
        }
        assert!(all.contains(&model) && !all.contains(&crates) && !all.contains(&env));
    }

    #[test]
    fn older_model_roots_and_blockouts_are_selection_roots() {
        let (_d, mut core) = project();
        let root = core.create_entity("Crate Stack", None, None).unwrap();
        let part = core.create_entity("CrateLarge", Some(root), None).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                part,
                MeshRenderer {
                    mesh: ember_runtime::core::MeshSource::Gltf {
                        path: "models/crates.glb".into(),
                        node: 0,
                    },
                    ..MeshRenderer::default()
                },
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        assert!(is_selection_root(&core.world, root));
        assert_eq!(pick_target(&core.world, part, &[]), root);
        // A script below makes it a gameplay object whose parts are picked.
        core.edit("script", |w, _| {
            w.insert(part, Script::default())
                .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        assert!(!is_selection_root(&core.world, root));
    }

    #[test]
    fn inactive_and_hidden_objects_are_not_box_selected() {
        let (_d, mut core) = project();
        let a = mesh(&mut core, "A", Vec3::ZERO, None);
        core.edit("hide", |w, _| {
            if let Some(mut m) = w.get_mut::<MeshRenderer>(a) {
                m.visible = false;
            }
            Ok(())
        })
        .unwrap();
        let cam = EditorCamera::default().desc();
        let size = Vec2::new(800.0, 600.0);
        assert!(
            !box_select_targets(&core.world, &cam, size, Vec2::ZERO, size, &[], None).contains(&a)
        );
    }

    /// In a local view a click or a box never selects what is out of view: not the
    /// rest of the scene, not a model root above the isolated part.
    #[test]
    fn a_local_view_keeps_clicks_and_boxes_inside_it() {
        let (_d, mut core) = project();
        let root = core.create_entity("Crate Stack", None, None).unwrap();
        let part = core.create_entity("CrateLarge", Some(root), None).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                part,
                MeshRenderer {
                    mesh: ember_runtime::core::MeshSource::Gltf {
                        path: "models/crates.glb".into(),
                        node: 0,
                    },
                    ..MeshRenderer::default()
                },
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        let other = mesh(&mut core, "Other", Vec3::new(0.5, 0.0, 0.0), None);
        let target = pick_target(&core.world, part, &[]);
        assert_eq!(target, root, "a click picks the model");
        assert_eq!(pick_in_view(&core.world, part, target, None), root);

        core.enter_local_view(&[part]).unwrap();
        let only = core.local_view_entities().unwrap();
        assert_eq!(
            pick_in_view(&core.world, part, target, Some(&only)),
            part,
            "the model root is out of view: the part itself"
        );
        let cam = EditorCamera::default().desc();
        let size = Vec2::new(800.0, 600.0);
        let hits = box_select_targets(&core.world, &cam, size, Vec2::ZERO, size, &[], Some(&only));
        assert_eq!(hits, vec![part]);
        let all = box_select_targets(&core.world, &cam, size, Vec2::ZERO, size, &[], None);
        assert!(all.contains(&root) && all.contains(&other), "{all:?}");
    }

    #[test]
    fn placement_points_snap_on_the_surface() {
        let (_d, mut core) = project();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        // Nothing in the scene: the grid plane.
        let hit = core
            .placement_point(Vec3::new(0.3, 10.0, 0.7), Vec3::NEG_Y, Some(0.5), &[])
            .unwrap();
        assert_eq!(hit.entity, None);
        assert!(
            hit.point.abs_diff_eq(Vec3::new(0.5, 0.0, 0.5), 1e-5),
            "{}",
            hit.point
        );
        // The grid plane follows the grid height.
        core.set_grid_height(2.0).unwrap();
        let hit = core
            .placement_point(Vec3::new(1.1, 10.0, -0.2), Vec3::NEG_Y, Some(1.0), &[])
            .unwrap();
        assert!(hit.point.abs_diff_eq(Vec3::new(1.0, 2.0, 0.0), 1e-5));
        core.set_grid_height(0.0).unwrap();
        // A cube's top face: snapped in X/Z, height kept on the face.
        let cube = mesh(&mut core, "Box", Vec3::new(0.0, 0.5, 0.0), None);
        let hit = core
            .placement_point(Vec3::new(0.2, 10.0, 0.1), Vec3::NEG_Y, Some(0.25), &[])
            .unwrap();
        assert_eq!(hit.entity, Some(cube));
        assert!(
            hit.point.abs_diff_eq(Vec3::new(0.25, 1.0, 0.0), 1e-5),
            "{}",
            hit.point
        );
        // Excluded objects are looked through; no snap keeps the exact hit.
        let hit = core
            .placement_point(Vec3::new(0.2, 10.0, 0.1), Vec3::NEG_Y, None, &[cube])
            .unwrap();
        assert!(hit.point.abs_diff_eq(Vec3::new(0.2, 0.0, 0.1), 1e-5));
        // Looking up at the sky: 10 m along the ray.
        let hit = core
            .placement_point(Vec3::new(5.0, 1.0, 5.0), Vec3::Y, None, &[])
            .unwrap();
        assert!(hit.point.abs_diff_eq(Vec3::new(5.0, 11.0, 5.0), 1e-4));
        // Bad input.
        assert!(core.placement_point(Vec3::NAN, Vec3::Y, None, &[]).is_err());
        assert!(
            core.placement_point(Vec3::ZERO, Vec3::ZERO, None, &[])
                .is_err()
        );
        assert!(
            core.placement_point(Vec3::ZERO, Vec3::Y, Some(0.0), &[])
                .is_err()
        );
    }

    #[test]
    fn prefabs_are_placed_resting_on_the_surface_in_one_step() {
        let (_d, mut core) = project();
        // A prefab whose root is a unit cube centred on its origin.
        let src = mesh(&mut core, "Crate", Vec3::new(9.0, 9.0, 9.0), None);
        core.create_prefab(src, "prefabs/crate.prefab.ron").unwrap();
        let undo = core.history.undo_len();
        let id = core
            .place_prefab(
                "prefabs/crate.prefab.ron",
                Vec3::new(2.0, 1.0, 3.0),
                Vec3::Y,
            )
            .unwrap();
        assert_eq!(core.history.undo_len(), undo + 1, "one undo step");
        let p = core.world.global_transform(id).translation();
        assert!(p.abs_diff_eq(Vec3::new(2.0, 1.5, 3.0), 1e-4), "{p}");
        assert_ne!(core.world.name(id), core.world.name(src), "unique name");
        assert!(
            core.place_prefab("prefabs/missing.prefab.ron", Vec3::ZERO, Vec3::Y)
                .is_err()
        );
        assert!(
            core.place_prefab("../outside.prefab.ron", Vec3::ZERO, Vec3::Y)
                .is_err()
        );
        assert!(
            core.place_prefab("prefabs/crate.prefab.ron", Vec3::NAN, Vec3::Y)
                .is_err()
        );
    }

    #[test]
    fn bounds_and_measurements() {
        let (_d, mut core) = project();
        let a = mesh(&mut core, "A", Vec3::new(0.0, 0.5, 0.0), None);
        let b = mesh(&mut core, "B", Vec3::new(3.0, 0.5, 0.0), None);
        let empty = core
            .create_entity(
                "Marker",
                None,
                Some(Transform::from_translation(Vec3::new(0.0, 4.0, 0.0))),
            )
            .unwrap();
        let (lo, hi) = core.world_bounds(&[a, b]).unwrap();
        assert!(lo.abs_diff_eq(Vec3::new(-0.5, 0.0, -0.5), 1e-5));
        assert!(hi.abs_diff_eq(Vec3::new(3.5, 1.0, 0.5), 1e-5));
        let (_, hi) = core.world_bounds(&[a, empty]).unwrap();
        assert_eq!(hi.y, 4.0, "objects without meshes count with their origin");
        assert!(core.world_bounds(&[EntityId(999_999)]).is_none());
        let m = measure(Vec3::ZERO, Vec3::new(3.0, 4.0, 4.0));
        assert!((m.distance - 41f32.sqrt()).abs() < 1e-5);
        assert_eq!(m.horizontal, 5.0);
        assert_eq!(m.delta, Vec3::new(3.0, 4.0, 4.0));
    }
}
