//! JSON-RPC method implementations on top of [`EditorCore`].
//!
//! Every method takes a JSON object of named parameters and returns JSON.
//! `rpc.methods` lists all methods with their parameter documentation; the
//! same table is rendered in `docs/rpc.md`.

use std::path::PathBuf;

use ember_runtime::bindings::field_value;
use ember_runtime::core::input::{Key, MouseButton};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{ComponentKind, EntityId, World};
use ember_runtime::export::ExportTarget;
use ember_runtime::export_targets;
use ember_runtime::renderer::DebugView;
use serde_json::{Map, Value, json};

use super::server::{RpcError, codes};
use crate::core::{EditorCore, EditorError, UiPreset};
use ember_runtime::ui::layout::{AnchorPreset, Rect2};

/// Which camera a screenshot is taken from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraChoice {
    /// The game's active camera.
    Game,
    /// The editor viewport camera.
    Editor,
}

/// Renders frames for `render.screenshot`. Implemented by the GUI and the
/// headless renderer; `None` when no GPU is available.
pub trait FrameCapture {
    /// Renders the active world and returns tightly packed RGBA8 pixels.
    fn capture(
        &mut self,
        core: &EditorCore,
        width: u32,
        height: u32,
        camera: CameraChoice,
    ) -> Result<Vec<u8>, String>;

    /// Like [`Self::capture`] in a debug view. Hosts that cannot render debug views keep
    /// this default, which only supports [`DebugView::Lit`].
    fn capture_view(
        &mut self,
        core: &EditorCore,
        width: u32,
        height: u32,
        camera: CameraChoice,
        view: DebugView,
    ) -> Result<Vec<u8>, String> {
        if view == DebugView::Lit {
            self.capture(core, width, height, camera)
        } else {
            Err(format!(
                "this editor host cannot render the `{}` debug view",
                view.name()
            ))
        }
    }

    /// Renders an asset preview (see [`crate::asset_preview`]): RGBA8, `job.size`² pixels.
    /// Hosts that cannot render previews keep this default.
    fn preview(
        &mut self,
        _core: &EditorCore,
        _job: &crate::asset_preview::PreviewJob,
    ) -> Result<Vec<u8>, String> {
        Err("this editor host cannot render asset previews".into())
    }

    /// Renders a frame of the active world with the exposure meter on and returns what it
    /// measured (`render.exposure_meter`). Hosts without a renderer keep this default.
    fn exposure_reading(
        &mut self,
        _core: &EditorCore,
        _camera: CameraChoice,
    ) -> Result<ember_runtime::render::ExposureReading, String> {
        Err("this editor host has no renderer to meter the exposure".into())
    }

    /// Draw calls, triangles and GPU pass timings of the host's last rendered
    /// frame (the viewport, or the last `render.screenshot`). `None` for
    /// hosts without a renderer. GPU timing is off until statistics are
    /// asked for, so hosts turn it on for the next frames here (see
    /// `SceneRenderer::request_gpu_timing`): the first call may report no
    /// timings yet. `draws` asks for per-draw timings too
    /// (`SceneRenderer::request_draw_timing`).
    fn frame_stats(&mut self, _draws: bool) -> Option<ember_runtime::renderer::FrameStats> {
        None
    }
}

/// The JSON of `render.stats`.
pub fn frame_stats_json(stats: &ember_runtime::renderer::FrameStats) -> Value {
    json!({
        "draw_calls": stats.draw_calls,
        "triangles": stats.triangles,
        "gpu_ms": stats.gpu_total_ms(),
        "gpu_passes": stats.gpu_passes.as_ref().map(|p| p
            .iter()
            .map(|t| json!({"name": t.name, "ms": t.ms}))
            .collect::<Vec<_>>()),
        "gpu_details": stats.gpu_details.as_ref().map(|p| p
            .iter()
            .map(|t| {
                let group = ember_runtime::renderer::GPU_DETAILS
                    .iter()
                    .find(|(n, _)| *n == t.name)
                    .and_then(|(_, g)| ember_runtime::renderer::GPU_PASS_GROUPS.get(*g));
                json!({"name": t.name, "group": group, "ms": t.ms})
            })
            .collect::<Vec<_>>()),
        "gpu_draws": stats.gpu_draws.as_ref().map(|d| d
            .iter()
            .take(MAX_REPORTED_DRAWS)
            .map(|t| json!({
                "mesh": t.label,
                "instances": t.instances,
                "triangles": t.triangles,
                "transparent": t.transparent,
                "ms": t.ms,
            }))
            .collect::<Vec<_>>()),
    })
}

/// The costliest draws `render.stats` lists.
pub const MAX_REPORTED_DRAWS: usize = 32;

/// Side effects a method can request from the host loop.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Effects {
    /// The client asked the editor to quit.
    pub quit: bool,
    /// Preferences changed in the preferences file (setting names, see
    /// [`super::prefs`]): a running editor window takes them over.
    pub prefs_changed: Vec<String>,
}

/// Method documentation entry.
#[derive(Debug, Clone, Copy)]
pub struct MethodDoc {
    /// Method name.
    pub name: &'static str,
    /// Parameters (`name: type` list).
    pub params: &'static str,
    /// What it does / returns.
    pub doc: &'static str,
}

/// All methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "session.auth",
        params: "token: string",
        doc: "Authenticate this connection (token from .ember/editor.json).",
    },
    MethodDoc {
        name: "rpc.methods",
        params: "",
        doc: "List all methods with parameters and descriptions.",
    },
    MethodDoc {
        name: "editor.info",
        params: "",
        doc: "Project, scene, play state, selection, dirty flag, entity count.",
    },
    MethodDoc {
        name: "editor.quit",
        params: "save?: bool",
        doc: "Quit the editor (optionally saving the scene first).",
    },
    MethodDoc {
        name: "project.files",
        params: "prefix?: string",
        doc: "List project asset paths.",
    },
    MethodDoc {
        name: "asset.read",
        params: "path: string",
        doc: "Read a text asset. Returns {text}.",
    },
    MethodDoc {
        name: "asset.write",
        params: "path: string, text?: string, base64?: string",
        doc: "Write a text or binary asset inside the project.",
    },
    MethodDoc {
        name: "asset.rename",
        params: "from: string, to: string",
        doc: "Rename/move an asset file or folder and update references to it in the open scene and in other scene, prefab and script files. Undo moves the file or folder back as it is now (edits made after the rename are kept) and points the references back; it refuses while something else occupies the old name. Returns {path}.",
    },
    MethodDoc {
        name: "asset.delete",
        params: "path: string, force?: bool (false)",
        doc: "Delete an asset file or folder (recursively) into the project trash (`history.undo` restores it). Refused while scenes, prefabs or scripts reference it unless `force`. Returns {deleted, usages} (the references now broken).",
    },
    MethodDoc {
        name: "asset.mkdir",
        params: "path: string",
        doc: "Create a folder in the project. Returns {path}.",
    },
    MethodDoc {
        name: "asset.dirs",
        params: "",
        doc: "All project folders (including empty ones). Returns {dirs}.",
    },
    MethodDoc {
        name: "scene.info",
        params: "",
        doc: "Scene path, name, settings and entity count.",
    },
    MethodDoc {
        name: "scene.open",
        params: "path: string, discard?: bool (false)",
        doc: "Open a scene (stops play mode). Refused while the open scene or prefab has unsaved changes (error data {unsaved: true}): save them first, or pass `discard: true` to drop them.",
    },
    MethodDoc {
        name: "scene.new",
        params: "path: string, name?: string, discard?: bool (false)",
        doc: "Start a new empty scene at path (unsaved). Refused while the open scene or prefab has unsaved changes, like scene.open, unless `discard: true`.",
    },
    MethodDoc {
        name: "scene.save",
        params: "path?: string, overwrite?: bool (false)",
        doc: "Save the edited scene (or the prefab open for editing). When its file changed on disk since the editor opened or saved it (by content, checked on every save), nothing is written and the error has data {conflict: true}: compare with scene.disk_diff, take the file with scene.reload, or save again with `overwrite: true` to replace it. Saving to another `path` where a file exists is refused the same way. Returns {path}.",
    },
    MethodDoc {
        name: "scene.get",
        params: "format?: \"json\"|\"ron\"",
        doc: "The whole active scene document.",
    },
    MethodDoc {
        name: "scene.set_settings",
        params: "patch: object",
        doc: "Merge a partial SceneSettings object (gravity, environment...); unsupported values (MSAA 3, 5 cascades, non-finite numbers) are refused.",
    },
    MethodDoc {
        name: "scene.sky_preset",
        params: "preset: \"day\"|\"sunset\"|\"night\"|\"overcast\"|\"space\"|\"studio\"",
        doc: "Apply a lighting mood in one undo step: the physical sky (Studio: a neutral grey gradient), the exposure, and the sun's elevation, intensity and colour (a sun is created when the scene has none; it keeps its compass direction). Returns {sun, rebake}: `rebake` is a note when static irradiance volumes or lightmaps were baked under the previous lighting (null otherwise).",
    },
    MethodDoc {
        name: "scene.time_of_day",
        params: "hours?: number",
        doc: "The time of day of the scene's sun: with `hours` (0–24) the sun is placed on the time-of-day path (rising due east at 6:00, highest due south at noon, setting due west at 18:00, below the horizon at night; the physical sky follows) in one undo step, a sun being created when the scene has none. Returns {sun, hours, elevation, azimuth} (sun and hours null without a sun).",
    },
    MethodDoc {
        name: "project.settings",
        params: "",
        doc: "The settings of File > Project Settings: {name, version, escape_menu, icon, company, copyright, window: {mode, width, height, vsync, resizable, run_in_background}, splash: {image, seconds, made_with_ember, background}} (escape_menu: \"Auto\" (the built-in pause menu unless the game uses Escape), \"Always\" or \"Off\"; window.mode: \"Windowed\", \"Borderless\" or \"Exclusive\"; icon and splash.image: project images, \"\" for none).",
    },
    MethodDoc {
        name: "project.set_settings",
        params: "name?: string, version?: string, escape_menu?: string, icon?: string, company?: string, copyright?: string, window?: {mode?, width?, height?, vsync?, resizable?, run_in_background?}, splash?: {image?, seconds?, made_with_ember?, background?: [r,g,b]}, steam?: {app_id, achievements: [{id, name, description, hidden}], stats: [{id, kind: Int|Float, default}], leaderboards: [string], dlc: [{app_id, name, owned_in_editor}], cloud_saves, restart_through_steam}",
        doc: "Change project settings (omitted ones are kept; the shape of project.settings) and save ember.project.ron. The name must not be empty; names and versions are at most 120 characters, company and copyright 200; icon and splash images must be PNG/JPEG files in the project; the window is 320 to 16384 pixels; the splash shows 0.5 to 10 seconds; `steam` replaces the whole Steam section (API names are letters, digits and _, unique; DLC need an App ID). The window title follows the name. Returns the settings and {changed}.",
    },
    MethodDoc {
        name: "steam.simulated",
        params: "",
        doc: "The editor's simulated Steam (what steam.* answers in play mode): {app_id, offline, user, achievements: [{id, name, description, unlocked}], unlocked, stats: [{id, kind, value, stored}], stores, rich_presence, overlay, leaderboards: {name: [{rank, name, score}]}, cloud_saves, cloud_slots, owned_dlc}. It lasts the editor session.",
    },
    MethodDoc {
        name: "steam.reset",
        params: "",
        doc: "Forgets what games did to the simulated Steam (achievements, stats, leaderboards, rich presence, overlay requests, cloud files); keeps the settings. Returns steam.simulated.",
    },
    MethodDoc {
        name: "steam.set_offline",
        params: "offline: bool",
        doc: "Pretends the Steam client is not running (steam.available() is false in play mode, every call a no-op), to test a game outside Steam; false undoes it. Returns steam.simulated.",
    },
    MethodDoc {
        name: "physics.layers",
        params: "",
        doc: "The project's named collision layers: {layers: [name], bits: {name: bit}}.",
    },
    MethodDoc {
        name: "physics.set_layers",
        params: "layers: [string]",
        doc: "Replace the collision layer names (max 32, unique, [A-Za-z0-9_-]); saves the manifest.",
    },
    MethodDoc {
        name: "entity.list",
        params: "name?: string, tag?: string, component?: string",
        doc: "Entities [{id,name,parent,components}] of the active world, optionally filtered.",
    },
    MethodDoc {
        name: "entity.get",
        params: "id: int",
        doc: "Full record of an entity (all components) plus world transform and live script fields.",
    },
    MethodDoc {
        name: "entity.create",
        params: "name?: string, parent?: int, components?: object",
        doc: "Create an entity; components maps component name -> value (partial objects allowed). Returns {id}.",
    },
    MethodDoc {
        name: "entity.delete",
        params: "id: int",
        doc: "Delete an entity and its children. Returns {removed}.",
    },
    MethodDoc {
        name: "entity.duplicate",
        params: "id: int",
        doc: "Duplicate an entity subtree. Returns {id}.",
    },
    MethodDoc {
        name: "entity.set_parent",
        params: "id: int, parent: int|null",
        doc: "Re-parent keeping the world transform. Members of a linked prefab instance cannot move to another parent (unpack the instance or edit the prefab).",
    },
    MethodDoc {
        name: "entity.find",
        params: "name?: string, tag?: string",
        doc: "Ids of entities by exact name or tag.",
    },
    MethodDoc {
        name: "component.list",
        params: "",
        doc: "All component kinds with their default values.",
    },
    MethodDoc {
        name: "component.get",
        params: "id: int, component: string",
        doc: "Read one component.",
    },
    MethodDoc {
        name: "component.set",
        params: "id: int, component: string, value: object",
        doc: "Replace a component (missing fields use defaults).",
    },
    MethodDoc {
        name: "component.patch",
        params: "id: int, component: string, value: object",
        doc: "Merge fields into a component (adds it if absent).",
    },
    MethodDoc {
        name: "component.remove",
        params: "id: int, component: string",
        doc: "Remove a component.",
    },
    MethodDoc {
        name: "collider.fit",
        params: "id: int, shape?: \"box\"|\"sphere\"|\"capsule\"|\"cylinder\"",
        doc: "Size and centre the entity's collider on the visible meshes of it and its descendants (adds a collider when it has none; keeps its other settings). Without `shape` it keeps the collider's kind (a new one gets the primitive's shape, else a box). One undo step. Returns {collider}.",
    },
    MethodDoc {
        name: "prefab.create",
        params: "id: int, path: string, overwrite?: bool",
        doc: "Save an entity subtree as a prefab asset (`*.prefab.ron`); in edit mode the subtree becomes a linked instance of it and instances inside it become nested prefabs. An existing file is an error unless `overwrite: true`. Undoable (the file too). Returns {path}.",
    },
    MethodDoc {
        name: "prefab.create_variant",
        params: "base: string, path?: string",
        doc: "Create a prefab variant of the prefab `base` at `path` (default: `<base>_variant.prefab.ron` next to it, numbered when taken): a prefab whose root is a linked instance of the base (its root named `<name> Variant`). Changes made in the variant are overrides, so later edits of the base flow into the variant and its instances. To make a variant from an instance (keeping its overrides) use prefab.create on the instance root. Undoable (the file too). Returns {path}.",
    },
    MethodDoc {
        name: "prefab.base",
        params: "path: string",
        doc: "The prefab a variant derives from (its root is a linked instance of it). Returns {base: string | null}.",
    },
    MethodDoc {
        name: "prefab.relink",
        params: "id: int, path: string",
        doc: "Point the instance the entity belongs to at another prefab file (a prefab renamed or moved outside the editor) and rebuild it; overrides carry over by prefab entity key. Undoable. Returns {root, path}.",
    },
    MethodDoc {
        name: "prefab.instantiate",
        params: "path: string, parent?: int, position?: [x,y,z], unique_name?: bool (false)",
        doc: "Instantiate a prefab: a linked instance in edit mode, a plain copy in play mode. With `unique_name` the instance is named `Name (2)`, `Name (3)`, ... when the name is taken. Returns {id}.",
    },
    MethodDoc {
        name: "prefab.info",
        params: "id: int",
        doc: "Prefab link of an entity: {linked, root, path, key, is_root, overrides, children_locked} (`linked: false` for plain entities; `overrides` counts what the inspector shows, see prefab.overrides; `children_locked`: see prefab.lock_children).",
    },
    MethodDoc {
        name: "prefab.lock_children",
        params: "id: int, locked: bool",
        doc: "Lock (`true`) or unlock the children of the instance the entity belongs to (Godot's Editable Children off/on): a locked instance is one row in the hierarchy and a click on any of its parts selects the root, so its parts cannot be changed or deleted by accident. Selected parts give way to the root. Saved with the scene, never an override. Undoable. Returns {locked}.",
    },
    MethodDoc {
        name: "prefab.overrides",
        params: "id: int, all?: bool",
        doc: "Overrides of the instance the entity belongs to: [{key, entity, component, kind (modified|added|removed|entity_removed|entity_added), fields}]. Like the inspector, it leaves out what placing an instance changes (the root's translation and rotation, the numbered name `Crate (2)` it gets when the prefab's root name is taken); `all: true` lists every override, those included.",
    },
    MethodDoc {
        name: "prefab.apply",
        params: "id: int, key?: string, component?: string, field?: string",
        doc: "Write the instance's overrides (all, one prefab entity's, one component's, and/or one field's: an override path from prefab.overrides such as `range` or `fields/speed`) into the prefab and update every instance. Undoable (the prefab file too). Returns {applied}.",
    },
    MethodDoc {
        name: "prefab.revert",
        params: "id: int, key?: string, component?: string, field?: string",
        doc: "Revert the instance's overrides (same selection as prefab.apply); reverting everything also restores deleted and removes added entities. Undoable. Returns {reverted}.",
    },
    MethodDoc {
        name: "prefab.unpack",
        params: "id: int, completely?: bool",
        doc: "Break the link of an instance root. Nested prefabs stay linked unless `completely`. Undoable. Returns {nested}.",
    },
    MethodDoc {
        name: "prefab.instances",
        params: "path: string",
        doc: "Instance roots in the edited world using the prefab: [{id, direct}] (`direct: false` = through a nested prefab).",
    },
    MethodDoc {
        name: "prefab.edit",
        params: "path: string",
        doc: "Open a prefab for editing (the scene waits with its undo history); scene.save saves the prefab and updates the scene's instances. Returns {root}.",
    },
    MethodDoc {
        name: "prefab.save",
        params: "",
        doc: "Save the prefab open for editing and update the waiting scene's instances (undoable in the scene). Returns {path}.",
    },
    MethodDoc {
        name: "prefab.close",
        params: "save?: bool",
        doc: "Leave prefab editing (saving first if `save`, otherwise discarding unsaved changes) and return to the scene.",
    },
    MethodDoc {
        name: "asset.poll",
        params: "",
        doc: "Hot reload now: reload changed scripts, sounds, models and prefabs (instances update). Returns {changed}.",
    },
    MethodDoc {
        name: "script.read",
        params: "path: string",
        doc: "Read a Spark script.",
    },
    MethodDoc {
        name: "script.write",
        params: "path: string, source: string, force?: bool",
        doc: "Compile and save a script (hot-reloads in play mode). Fails with diagnostics unless force.",
    },
    MethodDoc {
        name: "script.check",
        params: "path?: string, source?: string",
        doc: "Compile without saving: one script, given source, or the whole project. Returns {ok, diagnostics}; one script also lists its warnings.",
    },
    MethodDoc {
        name: "script.fields",
        params: "id: int, index?: int",
        doc: "Live exported field values of an entity's scripts (play mode) or their overrides; with `index`, of the script at that position of its list only (a name two scripts export is reported from the first otherwise).",
    },
    MethodDoc {
        name: "script.exports",
        params: "path: string",
        doc: "The exported variables a script declares, compiled from disk: [{name, type, default, asset?, extensions?, variants?}] in declaration order. `asset` is the asset type of a path field (`export var enemy: prefab`) with the file `extensions` it accepts; `variants` lists an enum field's choices (set them by name).",
    },
    MethodDoc {
        name: "script.variables",
        params: "id: int, index?: int (0)",
        doc: "Every top-level variable of the running script at `index` of an entity's list (play mode): [{name, type, value, exported, public, mutable}] in declaration order, private `var`s and `let`s included (what the inspector shows live).",
    },
    MethodDoc {
        name: "script.set_field",
        params: "id: int, name: string, value: any, index?: int",
        doc: "Set a live exported field of a running script (play mode), e.g. to stage a test: of the script at `index` of the entity's list, or the first that exports `name`.",
    },
    MethodDoc {
        name: "script.api",
        params: "",
        doc: "The Spark engine API reference (markdown).",
    },
    MethodDoc {
        name: "script.stats",
        params: "reset?: bool",
        doc: "Play mode profiling: per script {calls, instructions, time_us} accumulated since play started or the last reset (reset clears after reading).",
    },
    MethodDoc {
        name: "play.start",
        params: "",
        doc: "Enter play mode.",
    },
    MethodDoc {
        name: "play.stop",
        params: "",
        doc: "Leave play mode (game state discarded).",
    },
    MethodDoc {
        name: "play.resolution",
        params: "resolution?: string (free, W:H or WxH; omitted: only read)",
        doc: "Get or set the game view's size while playing (Unity's Game view resolution menu): `free` (the whole scene view), an aspect such as `16:9` (letterboxed) or a resolution such as `1920x1080` (scaled down to fit, never up). The game sees it: `ui.screen_size()`, HUD layout, mouse positions and the camera's aspect follow it, from `on_start` on. Remembered per project by the GUI. Returns {resolution, label, presets: [{resolution, label}], screen: [w, h] (the running game's, or null)}.",
    },
    MethodDoc {
        name: "play.pause",
        params: "paused: bool",
        doc: "Pause or resume real-time play.",
    },
    MethodDoc {
        name: "play.step",
        params: "frames?: int (1), dt?: float (1/60)",
        doc: "Advance play mode deterministically (works while paused).",
    },
    MethodDoc {
        name: "play.state",
        params: "",
        doc: "{playing, paused, frame, elapsed, entities, debug_paused, errors, latest_error} (debug_paused: a script is stopped in the debugger, see debug.state; errors: runtime errors the scripts raised so far, every occurrence; latest_error: {entity, path, line, col, message, hook, frame} or null, hook being the function the error cut short).",
    },
    MethodDoc {
        name: "model.import",
        params: "path: string, parent?: int, position?: [x,y,z]",
        doc: "Instantiate a glTF/GLB model's node hierarchy (skins and animator included). Returns {id} of the root.",
    },
    MethodDoc {
        name: "animation.clips",
        params: "id: int",
        doc: "Clips of an entity's animator: {source, clips: [{name, duration, channels, events}], warnings}.",
    },
    MethodDoc {
        name: "animation.preview",
        params: "id: int, clip?: string, time?: float (0)",
        doc: "Show a clip at a time. Edit mode: undoable pose of the edited scene (no clip: rest pose; consecutive previews of one animator share one undo step). Play mode: the animator plays the clip from that time.",
    },
    MethodDoc {
        name: "animation.state",
        params: "id: int",
        doc: "Play mode: the animator's layers with their clips, times, speeds and weights.",
    },
    MethodDoc {
        name: "audio.state",
        params: "",
        doc: "Play mode audio snapshot: {device, game_paused, max_voices, audible_voices, music, listener_volume, listener_position, listener_velocity, stats {stolen, dropped, recycled, virtualized, promoted, refused, streams, max_streams, clip_cache_bytes, resident_bytes}, buses [{name, parent, builtin, volume, volume_db, muted, pausable, paused, output_gain, delay_time, running_effects, effects}], voices [{id, clip, bus, state, virtual, priority, volume, output_gain, pitch, rate, position, duration, looping, streamed, persistent, owner, world_position, spatial_gain, doppler_ratio, attenuation}], clips [{path, streamed, format, duration, resident_bytes, voices, keep_loaded}]}.",
    },
    MethodDoc {
        name: "audio.set_bus",
        params: "bus: string, volume?: float (linear), volume_db?: float, muted?: bool, fade?: float (s, 0)",
        doc: "Change a mixer bus of the running game (volume or volume_db, optionally faded; mute). Returns the bus entry of audio.state.",
    },
    MethodDoc {
        name: "input.key",
        params: "key: string, down: bool",
        doc: "Press/release a key in the running game (e.g. \"W\", \"Space\").",
    },
    MethodDoc {
        name: "input.mouse_button",
        params: "button: int, down: bool",
        doc: "Press/release a mouse button (0 left, 1 right, 2 middle).",
    },
    MethodDoc {
        name: "input.mouse_move",
        params: "x: float, y: float",
        doc: "Move the cursor (pixels from the top-left).",
    },
    MethodDoc {
        name: "input.mouse_motion",
        params: "dx: float, dy: float",
        doc: "Relative mouse motion (as from a locked cursor) for mouse-look; the cursor stays put.",
    },
    MethodDoc {
        name: "input.scroll",
        params: "x?: float (0), y: float",
        doc: "Scroll the mouse wheel (lines; positive y is away from the user).",
    },
    MethodDoc {
        name: "input.mouse_scroll",
        params: "dy: float, dx?: float (0)",
        doc: "Scroll the mouse wheel (lines; positive dy scrolls up). Seen by `input.scroll()` on the next frame.",
    },
    MethodDoc {
        name: "ui.presets",
        params: "",
        doc: "UI element presets for a Create menu: [{name, label}].",
    },
    MethodDoc {
        name: "ui.create",
        params: "preset: string, parent?: int",
        doc: "Create a UI element from a preset (canvas, world_canvas, panel, text, hud_text (a big outlined score text in the top-left corner), image, button, toggle, slider, text_field, dropdown, scroll_view, vertical_layout, horizontal_layout, grid_layout). Non-canvas presets go under `parent` if it is a canvas or UI element, else under the first screen canvas (created if missing). Undoable. Returns {id}.",
    },
    MethodDoc {
        name: "ui.layout",
        params: "width?: float, height?: float, dpi?: float (1)",
        doc: "Computed UI layout for a game view of that size (default: the running game's, else 1920x1080): {screen, dpi, canvases [{id, name, scale, size, sort_order, world_space}], elements [{id, name, canvas, parent, depth, rect [x,y,w,h] screen bounds, corners [[x,y]x4], local_rect, parent_rect (canvas units), anchor_min, anchor_max, pivot (screen points), clip, controlled, interactable, alpha}] in draw order, errors}.",
    },
    MethodDoc {
        name: "ui.hit",
        params: "x: float, y: float, width?: float, height?: float, dpi?: float, interactive?: bool (false)",
        doc: "Topmost UI element under a screen point ({id, chain: [id, ancestors...]}; id null when none). `interactive` only counts elements that receive pointer hits.",
    },
    MethodDoc {
        name: "ui.set_rect",
        params: "id: int, rect: [x, y, w, h], width?: float, height?: float, dpi?: float",
        doc: "Move/resize a UI element to a screen rect (pre-rotation) keeping its anchors and pivot (solves position and size). Fails for elements placed by a parent ui_layout. Undoable.",
    },
    MethodDoc {
        name: "ui.anchor_preset",
        params: "id: int, preset: string, pivot?: bool (false), snap?: bool (false), width?: float, height?: float, dpi?: float",
        doc: "Apply an anchor preset (top_left, top, top_right, left, center, right, bottom_left, bottom, bottom_right, stretch_top, stretch_middle, stretch_bottom, stretch_left, stretch_center, stretch_right, stretch_all) keeping the on-screen rect; `pivot` also sets the pivot, `snap` moves the element onto the anchors. Undoable.",
    },
    MethodDoc {
        name: "ui.native_size",
        params: "id: int",
        doc: "Size an image element to its texture (times its UV rect). Undoable. Returns {size}.",
    },
    MethodDoc {
        name: "ui.state",
        params: "",
        doc: "Play mode UI state: {focused, hovered, pressed, pointer_over_ui, keyboard_captured, text_edit {caret, selection}, dpi, events [{entity, event}]}.",
    },
    MethodDoc {
        name: "ui.focus",
        params: "id?: int",
        doc: "Play mode: focus a button, toggle, slider or text field for keyboard navigation (no id clears the focus).",
    },
    MethodDoc {
        name: "log.read",
        params: "since?: int",
        doc: "Log entries after sequence number `since`.",
    },
    MethodDoc {
        name: "log.clear",
        params: "",
        doc: "Clear the log.",
    },
    MethodDoc {
        name: "history.undo",
        params: "",
        doc: "Undo the last edit.",
    },
    MethodDoc {
        name: "history.redo",
        params: "",
        doc: "Redo.",
    },
    MethodDoc {
        name: "history.list",
        params: "",
        doc: "The undo history: {done: [label], undone: [label], saved}; `done` oldest first (the last is what undo undoes), `undone` next redo first, `saved` the number of done steps at which the scene is its saved file (null: none).",
    },
    MethodDoc {
        name: "history.jump",
        params: "done: int",
        doc: "Undo or redo until exactly `done` steps are done (0 = before the oldest remembered step). Returns {steps: [label undone or redone], done, undone}.",
    },
    MethodDoc {
        name: "selection.get",
        params: "",
        doc: "The selection: {id: primary id or null, ids: [all selected ids]}.",
    },
    MethodDoc {
        name: "selection.set",
        params: "id?: int|null, ids?: [int]",
        doc: "Select one entity (`id`, null clears) or several (`ids`, the last is primary).",
    },
    MethodDoc {
        name: "entity.rename",
        params: "id: int, name: string",
        doc: "Rename an entity (undoable).",
    },
    MethodDoc {
        name: "entity.delete_many",
        params: "ids: [int]",
        doc: "Delete several entities and their children as one undo step. Returns {removed}.",
    },
    MethodDoc {
        name: "entity.duplicate_many",
        params: "ids: [int]",
        doc: "Duplicate several entity subtrees as one undo step. Returns {ids}.",
    },
    MethodDoc {
        name: "entity.move",
        params: "ids: [int], parent?: int|null, index?: int",
        doc: "Reparent entities (keeping world transforms) and place them at a sibling position in the hierarchy (end if omitted), as one undo step. `index` counts the siblings without the moved entities. Same prefab rule as entity.set_parent.",
    },
    MethodDoc {
        name: "entity.children",
        params: "id?: int",
        doc: "Children of an entity (roots when omitted) in hierarchy display order. Returns {ids}.",
    },
    MethodDoc {
        name: "entity.copy",
        params: "ids: [int]",
        doc: "Serialize entity subtrees for the clipboard. Returns {text}.",
    },
    MethodDoc {
        name: "entity.paste",
        params: "text: string, parent?: int",
        doc: "Paste entities from `entity.copy` text as one undo step. Returns {ids}.",
    },
    MethodDoc {
        name: "render.screenshot",
        params: "path?: string, width?: int, height?: int, camera?: \"game\"|\"editor\", view?: string",
        doc: "Render the active world to a PNG (absolute or project-relative path), optionally in a debug view (see render.debug_views). Returns {path}.",
    },
    MethodDoc {
        name: "render.stats",
        params: "draws?: bool (false)",
        doc: "Statistics of the last rendered frame (the viewport, or the last render.screenshot in headless mode): {draw_calls, triangles, gpu_ms, gpu_passes: [{name, ms}] or null without GPU timestamp support, gpu_details: [{name, group, ms}] (each shadow cascade, local-light shadows and, where the GPU times inside passes, the forward pass's draw groups), gpu_draws: [{mesh, instances, triangles, transparent, ms}] (with `draws`: the 32 costliest forward draws of a frame rendered after the request, costliest first; null when not asked for or the GPU cannot time inside passes)}. Timing switches on with the request: call again after a frame for numbers.",
    },
    MethodDoc {
        name: "render.exposure_meter",
        params: "camera?: \"game\"|\"editor\" (\"editor\")",
        doc: "Meter the exposure of the active world (a light meter on the rendered view, like the Exposure card's): {scene_ev100 (the camera EV100 that exposes the view's average as middle grey), camera_ev100 (what the frame was exposed with, eye adaptation included), stops_over (scene − camera: positive renders brighter than metered), target_ev100 (eye adaptation's target, null when off), histogram: [{ev100, share}] (64 bins of the view's luminance)}.",
    },
    MethodDoc {
        name: "profiler.start",
        params: "frames?: int (100000), deep?: bool (false)",
        doc: "Start a frame profile (CPU scopes of simulation, scripts per hook as `path::hook`, physics, scene extraction and renderer, GPU pass times, counters) of at most `frames` frames; replaces one already running. `deep` also times every Spark function call (scripts run slower meanwhile). Frames end with each editor tick and each stepped frame.",
    },
    MethodDoc {
        name: "profiler.record",
        params: "on?: bool (true), deep?: bool (false), target?: \"play_mode\"|\"editor\" (unchanged; play_mode at first)",
        doc: "Start (or with on=false stop) recording like the Profiler window's Record button: a capture that keeps the latest 600 frames until stopped, inspected with profiler.frames / profiler.frame / profiler.hotspots and saved with profiler.export. `target` play_mode keeps only frames in which the game advanced (so stopping the game keeps its frames), editor keeps every editor tick. Returns profiler.status.",
    },
    MethodDoc {
        name: "profiler.status",
        params: "",
        doc: "The profiler's state: {recording, deep, target (play_mode or editor), skipped (frames the target left out), frames (kept for inspection), first, last (frame numbers, null when none)}.",
    },
    MethodDoc {
        name: "profiler.frames",
        params: "last?: int (120)",
        doc: "The latest kept frames, oldest first: [{index, frame_ms, categories: {scripts, physics, animation, render, simulation} (ms, each scope's self time counted once), other_ms, gpu_ms, counters: {name: value}}].",
    },
    MethodDoc {
        name: "profiler.frame",
        params: "index?: int (the latest), by_entity?: bool (false)",
        doc: "One kept frame as a call tree: {index, frame_ms, gpu: [{name, ms}], counters, tree: [{name, calls, total_ms, self_ms, children, entity?}]} (same-named calls under one parent merged, costliest first; one root per thread when several recorded; by_entity splits script hooks into one node per entity, with its id).",
    },
    MethodDoc {
        name: "profiler.hotspots",
        params: "frames?: int (all kept), limit?: int (30), by_entity?: bool (false)",
        doc: "Scopes ranked by self time over the latest `frames` kept frames: [{name, self_ms, total_ms, calls (per frame averages), frames, entity?}] (by_entity: one row per script hook and entity).",
    },
    MethodDoc {
        name: "profiler.export",
        params: "path?: string (.ember/profile.json)",
        doc: "Write the kept frames as a Chrome trace (open in ui.perfetto.dev) and its summary table (.txt) without stopping. Returns {frames, trace, summary_path}. Relative paths stay inside the project.",
    },
    MethodDoc {
        name: "profiler.stop",
        params: "path?: string (.ember/profile.json), skip?: int (0)",
        doc: "Stop the profile, drop the first `skip` frames, write a Chrome trace (open in ui.perfetto.dev) to `path` and its summary table next to it (.txt). Returns {frames, trace, summary_path, summary: [{name, frames, calls_per_frame, avg, p50, p95, max}]} (milliseconds; `gpu: ` rows are GPU pass groups, `count: ` rows counters).",
    },
    MethodDoc {
        name: "render.debug_views",
        params: "",
        doc: "Names of the debug views accepted by render.screenshot `view` (lit, unlit, normals, ...).",
    },
    MethodDoc {
        name: "material.create",
        params: "path: string, material?: object, overwrite?: bool",
        doc: "Create a .material.ron asset (fields of a mesh renderer's material; missing ones use defaults). Returns {path}.",
    },
    MethodDoc {
        name: "material.read",
        params: "path: string",
        doc: "Read a material asset. Returns {path, material, resolved, warning}: `material` as the file stores it (for an instance: its `parent` and `overrides`), `resolved` with its parents applied (what renders), `warning` why they could not be (null when fine).",
    },
    MethodDoc {
        name: "material.create_instance",
        params: "parent: string, path?: string",
        doc: "Create a material instance of the material asset `parent`: a new .material.ron that inherits every field it does not override (written to `path`, default `<parent name>_instance.material.ron` next to it). Returns {path}.",
    },
    MethodDoc {
        name: "material.reset_override",
        params: "path: string, field: string",
        doc: "Make a material instance inherit `field` from its parent again (one undo step). Returns {path, material} (with its parents applied).",
    },
    MethodDoc {
        name: "material.parameters",
        params: "path: string",
        doc: "The parameters a material instance of `path` shows (the list its root material exposes, or the standard PBR fields when it exposes none). Returns {parameters: [{field, name, group, overridden}]}; `field` is a material field or an entry such as `shader_params.tint`.",
    },
    MethodDoc {
        name: "material.set_parameters",
        params: "path: string, parameters: [{field, name?, group?}]",
        doc: "Expose parameters of a (non-instance) material to its instances, with the names and groups their inspectors show (like Unreal's material parameters; one undo step). Returns {parameters}.",
    },
    MethodDoc {
        name: "material.instance_for",
        params: "id: int, primitive?: int",
        doc: "Give one object its own variation of its material: creates a material instance of the asset `primitive` (default: the first drawn with an asset) renders with, named after the entity, and assigns it there (a model's embedded material is extracted first). Returns {path}.",
    },
    MethodDoc {
        name: "material.make_matte",
        params: "id: int",
        doc: "Fix materials that render like glossy plastic by accident (a non-metal, opaque material with roughness about 0, as many exporters write): gives those of the entity's mesh and of its model roughness 0.6, extracting the model's embedded materials first. Returns {changed: [material paths]}.",
    },
    MethodDoc {
        name: "material.write",
        params: "path: string, material: object",
        doc: "Patch a material asset with the given fields (running renderers hot-reload it). On a material instance the fields set become overrides unless the patch lists `overrides` itself. Returns {path, material}.",
    },
    MethodDoc {
        name: "shader.presets",
        params: "",
        doc: "The built-in custom material shaders (toon ramp, triplanar, vertex colour blend, wind, dissolve, blockout grid). Returns {presets: [{id, name, reference, shader: {description, params, hooks, alpha_clip}}]}; a material uses one with `shader: reference`.",
    },
    MethodDoc {
        name: "shader.check",
        params: "shader: string",
        doc: "Compile a custom shader (`builtin:<id>` or a project .wgsl path) exactly as the runtime will. Returns {reference, shader?: {description, params, textures: [{name, kind, label}], hooks, alpha_clip}, error?: string, line?: int}; with an error, materials using it render magenta.",
    },
    MethodDoc {
        name: "shader.create",
        params: "path?: string, preset?: string, overwrite?: bool",
        doc: "Write a new .wgsl shader: an editable copy of a preset, or a starter template. Without `path`, a free shaders/<preset>.wgsl is chosen. Returns {path}.",
    },
    MethodDoc {
        name: "material.assign",
        params: "id: int, path: string, primitive?: int",
        doc: "Make a material asset the material of an entity's mesh renderer (one undo step): per-primitive slots are cleared and the inline tint (base colour, emissive, fading alpha mode) is reset so the object looks like the asset. With `primitive`, only that primitive's material slot is set (what dropping a material on a model part in the scene view does; a single-primitive mesh takes it whole). Returns {path, replaced_slots} or {path, primitive, slot: bool}.",
    },
    MethodDoc {
        name: "material.extract_gltf",
        params: "path: string, out_dir?: string, overwrite?: bool, reuse?: bool, assign?: bool | int[]",
        doc: "Extract a glTF model's materials to .material.ron files and its textures to PNGs. With `assign` the model's import settings bind them (its material remap: every instance in every scene renders with them unless it sets a slot of its own); a list of entity ids also makes them those instances' per-primitive material slots (one undo step). Existing files are reused unless `overwrite`. With `reuse` (like asset.import's `reuse_materials`; default false here) a model material named like a material asset the project already has (or identical to one, for exporter default names like `Material.001`) uses that asset instead of a new copy. Returns {materials, textures, reused (the project's materials used instead of copies), assigned} (the entities given slots).",
    },
    MethodDoc {
        name: "asset.preview",
        params: "path: string, size?: int, out?: string",
        doc: "Render the picture the asset browser shows for a material (on a sphere), a .glb/.gltf model, a prefab (everything it draws, framed; an error for one that draws nothing) or an .hdr sky to a PNG (`out`: a `.png` path, absolute or project-relative and not hidden, replaced atomically; default .ember/preview.png). `size` 16-1024, default 256. Returns {path, width, height}.",
    },
    MethodDoc {
        name: "asset.preview_environment",
        params: "environment?: string",
        doc: "Where material and model previews (thumbnails, the material inspector, `asset.preview`) are lit: \"studio\" (default: a neutral grey sky and a fixed white key light), \"scene\" (the open scene's sky, ambient light, exposure, tone mapping and first active directional light), \"sky:day\", \"sky:overcast\", \"sky:sunset\" or \"sky:night\" (a built-in sky preset with its sun and exposure) or the path of a project .hdr sky (with the studio key light). With `environment`, changes it (saved per project in .ember/viewport.ron). Returns {environment}.",
    },
    MethodDoc {
        name: "material.effective",
        params: "id: int",
        doc: "The material each primitive of an entity's mesh renderer renders with: [{source: slot|asset|inline|remap|model, label, material, warning}] (values after overrides and tint; remap: the model's material asset from its import settings).",
    },
    MethodDoc {
        name: "asset.import",
        params: "files: string[], dir?: string, scale?: number, up_axis?: \"Y\"|\"Z\", extract_materials?: bool, reuse_materials?: bool, per_file?: {<file>: {scale?, up_axis?, extract_materials?}}",
        doc: "Copy files from outside the project into it (a folder per type unless `dir`; free names on collision; a .gltf brings its buffers and images). A folder imports every file below it (hidden files and symbolic links skipped) into a new folder of its name under `dir` (or assets/), keeping its layout. A Wavefront .obj is converted to a .glb with its .mtl materials and textures embedded. Models store `scale`, `up_axis` and (with `extract_materials`) their extracted materials as import settings; extraction uses the project's material of the same name (or an identical one, for exporter default names like `Material.001`) instead of a new copy unless `reuse_materials` is false. `per_file` gives single files (by the path given in `files`, or below a folder) their own values. Returns {imported, dependencies, materials, reused_materials, textures, warnings, converted}.",
    },
    MethodDoc {
        name: "model.import_settings",
        params: "path: string",
        doc: "A model's import settings: {scale, up_axis, baked, materials, material_names, collision, normals, smoothing_angle, tangents, optimize, lod_count, lod_reduction, texture_max_size, texture_compression}. Scale and up axis are part of the asset (`baked`: false only in settings files written before that, which applied them to placed instances' roots); materials are the model's material remap (by glTF material, every instance uses them unless it sets a slot); collision (\"None\"|\"Box\"|\"ConvexHull\"|\"Mesh\") applies when it is placed in a scene; normals (\"Import\"|\"Smooth\"|\"Flat\"), tangents (\"Import\"|\"Generate\"), optimize, generated levels of detail (`<node>_LOD<n>` nodes) and the embedded images' texture_max_size (int|null) and texture_compression (\"Auto\"|\"Off\") apply every time it loads. `animation_sources` (listed when there are any): [{model, clips?, bone_map?}], other models whose clips the model plays, retargeted onto its skeleton when it loads (clips: the ones taken, empty for all; bone_map: {<this model's bone>: <source bone>|\"\"} overriding the automatic matches).",
    },
    MethodDoc {
        name: "model.set_import_settings",
        params: "path: string, settings: {scale?, up_axis?, materials?, collision?, normals?, smoothing_angle?, tangents?, optimize?, lod_count?, lod_reduction?, texture_max_size?, texture_compression?, animation_sources?}",
        doc: "Change a model's import settings (missing fields keep their values; values are clamped: smoothing_angle 0-180, lod_count 0-4, lod_reduction 0.1-0.9). Scale, up axis, materials and geometry settings reload the model everywhere; a scale or up-axis change re-bases the root nodes of its placed instances in the open scene (one undo step) and in other scenes and prefabs (on disk), keeping parts moved by hand where they were; collision applies to placements made afterwards; geometry settings rewrite the `lod` of its instances in the open scene (one undo step) and in other scenes and prefabs (on disk). Returns the stored settings.",
    },
    MethodDoc {
        name: "model.retarget_report",
        params: "path: string, source: string, bone_map?: {<bone>: <source bone>|\"\"}",
        doc: "How the bones of model `path` match those of model `source` when it borrows its animations (see model.set_import_settings `animation_sources`): {bones: [[bone, source bone|null]], source_bones, clips, warnings}. Bones match by name, then by a canonical form (`mixamorig:LeftUpLeg` = `thigh_l`); `bone_map` overrides.",
    },
    MethodDoc {
        name: "model.dimensions",
        params: "path: string",
        doc: "A model's size and parts: {min, max (file units, as authored), size (metres at its import scale and up axis), parts: [{node, name, min, max}] (top-level nodes with geometry), stacked (several similar parts overlapping at the origin: a kit that can be split), suggestion: {scale, message, severe}|null (a better import scale when the size is implausible)}.",
    },
    MethodDoc {
        name: "model.split",
        params: "path: string, dir?: string",
        doc: "Split a model whose top-level parts are separate objects into one prefab per part (into `dir`, default `<model>_parts` next to it; existing files are never overwritten). The parts keep using the model's meshes and import settings. Animated models are kept whole (error). Returns {prefabs: string[]}.",
    },
    MethodDoc {
        name: "model.spread_parts",
        params: "id: number",
        doc: "Line up the parts of a placed kit (entity `id` is the placed model's root; its separate objects were authored at the same spot, so they stand stacked) side by side along X, centred on the instance, as one undo step. The instance keeps its transform. Returns {moved: number}.",
    },
    MethodDoc {
        name: "texture.import_settings",
        params: "path: string",
        doc: "A PNG/JPEG texture's import settings and what they give: {settings: {color_space: \"Auto\"|\"Srgb\"|\"Linear\", max_size: int|null, mipmaps, compression: \"Auto\"|\"Off\"}, info: {width, height, loaded_width, loaded_height, format, data_map, srgb_as_color, srgb_as_data, compressed, gpu_bytes}}.",
    },
    MethodDoc {
        name: "texture.set_import_settings",
        params: "path: string, settings: {color_space?, max_size?, mipmaps?, compression?}",
        doc: "Change a texture's import settings (missing fields keep their values; `max_size` null for the file's size, else rounded down to a power of two 32-8192). Every use of the texture reloads with them. Returns {settings, info} like texture.import_settings.",
    },
    MethodDoc {
        name: "export.game",
        params: "out_dir: string, target?: string, player?: string, zip?: bool, native_scripts?: bool",
        doc: "Export a standalone game (player executable + .pak bundle; a .app for macOS) for `target` (linux, windows or macos; default: this system). Unless `native_scripts` is false, the scripts are compiled to native code with the C compiler found for the target and the library ships with the game (`native_scripts: {library, modules, functions, bytes}` in the result, or a note saying why not). `player` is an ember-player built for the target (default: found next to the editor or in cargo's target folder). With `zip`, the game is also zipped for sharing as `<game>-<target>.zip` (executable permission recorded): next to `out_dir` when that folder is named after the target (`my-game-build/linux`), else inside it. Returns {target, package, executable, bundle, asset_count, baked_models, baked_textures, bundle_bytes, signed, notes, zip?: {path, bytes, files}, zip_error?: string}; a zip that fails leaves the export in place and comes back as `zip_error`. A zip an earlier export left there is brought up to date even without `zip`. Notes say what to do before sharing (macOS signing, lost executable permissions).",
    },
    MethodDoc {
        name: "export.itch_status",
        params: "target?: string, project?: string, folder?: string",
        doc: "Whether exports can be uploaded to itch.io from here: {installed, path, version, logged_in, project_key, ready, advice} for butler (itch.io's uploader; logged in means `butler login` was run, BUTLER_API_KEY is set or the project has a saved API key (`project_key`, see export.itch_set_key); the editor never reads butler's own credentials). With `target`, also `channel` (windows, linux or mac); with `project` (\"user/game\") and `folder` as well, `command`: the butler arguments that upload the export folder.",
    },
    MethodDoc {
        name: "export.itch_set_key",
        params: "key?: string",
        doc: "Save an itch.io API key (itch.io → Settings → API keys) for this project's uploads, or forget it (no `key`, or null). It is kept in .ember/itch_api_key (readable by the user only, listed in .ember/.gitignore, never exported or logged) and handed to butler as BUTLER_API_KEY. Returns the export.itch_status fields.",
    },
    MethodDoc {
        name: "export.itch_push",
        params: "folder: string, project: string, target: string",
        doc: "Upload the exported game in `folder` (built for `target`: linux, windows or macos) to the itch.io `project` (\"user/game\") with butler, on the target's channel (windows, linux or mac) and versioned with the project's version. Runs in the background, one upload at a time; errors when butler is missing or has no login. Returns the upload's state (see export.itch_push_status).",
    },
    MethodDoc {
        name: "export.itch_push_status",
        params: "—",
        doc: "The itch.io upload running or finished last: {destination, folder, running, ok, error, progress (butler's last line), fraction (0-1, from its last percentage)}, or null when there was none.",
    },
    MethodDoc {
        name: "export.targets",
        params: "players?: {target: path}",
        doc: "Readiness of every export target: [{target, label, host, player, problem, guidance: {summary, steps, build_command, ready_to_build}}]. `players` checks chosen player paths instead of searching.",
    },
    MethodDoc {
        name: "nav.bake",
        params: "agent_type?: int, settings?: object",
        doc: "Bake the scene's navmeshes, one per nav_mesh_surface (one per agent type), or with `agent_type` only that type's; `settings` overrides surface fields for this bake. Each goes to its baked_path (default navmesh/<scene>.navmesh for type 0, navmesh/<scene>.agent<N>.navmesh for type N). Returns the default (or requested) mesh's {agent_type, surface, path, polys, tiles, verts, detail_tris, input_triangles, entities, links, bytes, collect_ms, bake_ms, save_ms, total_ms, warnings} plus `bakes`: every report.",
    },
    MethodDoc {
        name: "nav.info",
        params: "agent_type?: int",
        doc: "Navmesh status of the default (or `agent_type`'s) mesh: agent_type, surface, settings, baked_path, asset_exists, loaded, polys, tiles, links, bounds, stale (asset out of date with the scene), play-mode status and agent count, plus `agent_types`: a summary per agent type.",
    },
    MethodDoc {
        name: "nav.fit_bounds",
        params: "agent_type?: int",
        doc: "Fit the bake box of every nav_mesh_surface (or `agent_type`'s) to the scene's static geometry (the inspector's Fit to Scene; one undo step). Returns [{surface, agent_type, bounds}] (half extents around the surface's entity).",
    },
    MethodDoc {
        name: "nav.clear",
        params: "agent_type?: int",
        doc: "Delete the baked navmesh assets (of every agent type, or of `agent_type`; the surfaces and their settings stay). Returns {path, deleted} of the first and `cleared`: [{agent_type, path, deleted}].",
    },
    MethodDoc {
        name: "nav.path",
        params: "from: [x,y,z], to: [x,y,z], agent?: id, agent_type?: int",
        doc: "Debug path query on the baked navmesh (the running game's in play mode); `agent` applies its area mask and agent type, `agent_type` picks the navmesh. Returns {found, agent_type, partial, length (jump links at their arc length), points, kinds, polygons}.",
    },
    MethodDoc {
        name: "nav.debug",
        params: "max_lines?: int, max_triangles?: int, agent_type?: int",
        doc: "Navmesh debug geometry in world space (of the default or `agent_type`'s mesh): {lines: [[ax,ay,az,bx,by,bz,r,g,b,a]], triangles: [[ax,ay,az,bx,by,bz,cx,cy,cz,r,g,b,a]], total_lines, total_triangles} (polygon edges, links with jump arcs, obstacles; detail triangles colored by area).",
    },
];

pub(super) fn from_editor(e: EditorError) -> RpcError {
    match e {
        EditorError::Invalid(m) => RpcError::invalid_params(m),
        EditorError::Script(diags) => RpcError::app(format!("script has {} error(s)", diags.len()))
            .with_data(json!({"diagnostics": diags})),
        EditorError::Conflict(m) => RpcError::app(m).with_data(json!({"conflict": true})),
        other => RpcError::app(other.to_string()),
    }
}

/// Refuses to replace the open document while it has unsaved changes,
/// unless the call says `discard: true`; with it, a prefab open for editing
/// is closed without saving so the replacement can go ahead.
fn refuse_unsaved(core: &mut EditorCore, p: &Value) -> Result<(), RpcError> {
    if !core.has_unsaved_changes() {
        return Ok(());
    }
    if !opt_bool(p, "discard")?.unwrap_or(false) {
        let docs = core.unsaved_documents().join(", ");
        return Err(RpcError::app(format!(
            "{docs} has unsaved changes; save first, or pass `discard: true` to drop them"
        ))
        .with_data(json!({"unsaved": true})));
    }
    if core.prefab_mode().is_some() {
        core.close_prefab(false).map_err(from_editor)?;
    }
    Ok(())
}

/// `{layers: [name], bits: {name: bit}}` for a layer table.
fn layers_json(names: &[String]) -> Value {
    let bits: Map<String, Value> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), json!(1u64 << i)))
        .collect();
    json!({"layers": names, "bits": bits})
}

pub(super) fn param<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|v| !v.is_null())
}

pub(super) fn req_str<'a>(params: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    param(params, name)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("missing string parameter `{name}`")))
}

/// `profiler.status`: what the Profiler window shows in its toolbar.
fn profiler_status(core: &EditorCore) -> Value {
    let frames = core.profiler.frames();
    json!({
        "recording": core.profiler.is_recording(),
        "deep": core.profiler.is_deep(),
        "target": core.profiler.target(),
        "skipped": core.profiler.skipped(),
        "frames": frames.len(),
        "first": frames.front().map(|f| f.index),
        "last": frames.back().map(|f| f.index),
    })
}

/// The trace file of `profiler.stop` / `profiler.export`: `path` (inside
/// the project unless absolute) or `.ember/profile.json`.
fn profile_path(core: &EditorCore, p: &Value) -> Result<PathBuf, RpcError> {
    Ok(match opt_str(p, "path")? {
        Some(path) if std::path::Path::new(path).is_absolute() => PathBuf::from(path),
        Some(path) => core
            .assets
            .full_path(path)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?,
        None => core.project_dir.join(".ember").join("profile.json"),
    })
}

/// An up axis given as "Y" or "Z" (either case); `None` when absent.
fn parse_up_axis(v: Option<&str>) -> Result<Option<crate::core::UpAxis>, RpcError> {
    match v {
        None => Ok(None),
        Some("Y" | "y") => Ok(Some(crate::core::UpAxis::Y)),
        Some("Z" | "z") => Ok(Some(crate::core::UpAxis::Z)),
        Some(other) => Err(RpcError::invalid_params(format!(
            "`up_axis` must be \"Y\" or \"Z\", not `{other}`"
        ))),
    }
}

/// `asset.import`'s `per_file`: `{<file>: {scale?, up_axis?, extract_materials?}}`.
fn parse_import_overrides(
    v: Option<&Value>,
) -> Result<std::collections::BTreeMap<PathBuf, crate::core::ImportFileOverride>, RpcError> {
    let mut out = std::collections::BTreeMap::new();
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(out);
    };
    let map = v
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("`per_file` must be an object of files"))?;
    if map.len() > crate::core::MAX_IMPORT_FILES {
        return Err(RpcError::invalid_params("`per_file` lists too many files"));
    }
    for (file, o) in map {
        let scale = match o.get("scale") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_f64()
                    .map(|x| x as f32)
                    .filter(|x| x.is_finite() && *x > 0.0)
                    .ok_or_else(|| {
                        RpcError::invalid_params(format!(
                            "`per_file.{file}.scale` must be a positive number"
                        ))
                    })?,
            ),
        };
        let up_axis = match o.get("up_axis") {
            None | Some(Value::Null) => None,
            Some(v) => {
                parse_up_axis(Some(v.as_str().ok_or_else(|| {
                    RpcError::invalid_params("`up_axis` must be a string")
                })?))?
            }
        };
        let extract_materials =
            match o.get("extract_materials") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_bool().ok_or_else(|| {
                    RpcError::invalid_params("`extract_materials` must be a bool")
                })?),
            };
        out.insert(
            PathBuf::from(file),
            crate::core::ImportFileOverride {
                scale,
                up_axis,
                extract_materials,
            },
        );
    }
    Ok(out)
}

fn opt_str<'a>(params: &'a Value, name: &str) -> Result<Option<&'a str>, RpcError> {
    match param(params, name) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a string"))),
    }
}

/// An optional bool parameter: absent (or null) is `None`; any other
/// non-bool value (such as the string `"true"`) is an error instead of
/// silently meaning `false`.
pub(super) fn opt_bool(params: &Value, name: &str) -> Result<Option<bool>, RpcError> {
    match param(params, name) {
        None => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a bool"))),
    }
}

pub(super) fn req_bool(params: &Value, name: &str) -> Result<bool, RpcError> {
    param(params, name)
        .and_then(Value::as_bool)
        .ok_or_else(|| RpcError::invalid_params(format!("missing bool parameter `{name}`")))
}

pub(super) fn req_id(params: &Value, name: &str) -> Result<EntityId, RpcError> {
    param(params, name)
        .and_then(Value::as_u64)
        .map(EntityId)
        .ok_or_else(|| RpcError::invalid_params(format!("missing entity id parameter `{name}`")))
}

/// The optional `agent_type` parameter (a non-negative 32-bit int).
fn opt_agent_type(params: &Value) -> Result<Option<u32>, RpcError> {
    match param(params, "agent_type") {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|t| u32::try_from(t).ok())
            .map(Some)
            .ok_or_else(|| {
                RpcError::invalid_params("`agent_type` must be an integer in 0..=4294967295")
            }),
    }
}

pub(super) fn opt_id(params: &Value, name: &str) -> Result<Option<EntityId>, RpcError> {
    match param(params, name) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|i| Some(EntityId(i)))
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be an entity id"))),
    }
}

/// A required array of entity ids (at most 100k, no duplicates).
pub(super) fn id_list(params: &Value, name: &str) -> Result<Vec<EntityId>, RpcError> {
    let arr = param(params, name)
        .and_then(Value::as_array)
        .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be an array of ids")))?;
    if arr.len() > 100_000 {
        return Err(RpcError::invalid_params(format!("`{name}` is too long")));
    }
    let mut out: Vec<EntityId> = Vec::with_capacity(arr.len());
    for v in arr {
        let id = v
            .as_u64()
            .map(EntityId)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must contain entity ids")))?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

fn selection_json(core: &EditorCore) -> Value {
    json!({
        "id": core.selection.primary().map(|s| s.0),
        "ids": core.selection.ids().iter().map(|s| s.0).collect::<Vec<_>>(),
    })
}

fn component_kind(params: &Value) -> Result<ComponentKind, RpcError> {
    let name = req_str(params, "component")?;
    ComponentKind::from_name(name).ok_or_else(|| {
        let names: Vec<&str> = ComponentKind::ALL.iter().map(|k| k.name()).collect();
        RpcError::invalid_params(format!(
            "unknown component `{name}`; expected one of {}",
            names.join(", ")
        ))
    })
}

pub(super) fn vec3_param(params: &Value, name: &str) -> Result<Option<glam::Vec3>, RpcError> {
    match param(params, name) {
        None => Ok(None),
        Some(v) => serde_json::from_value::<[f32; 3]>(v.clone())
            .map(|a| Some(glam::Vec3::from_array(a)))
            .map_err(|_| RpcError::invalid_params(format!("`{name}` must be [x, y, z]"))),
    }
}

fn entity_summary(world: &World, id: EntityId) -> Value {
    json!({
        "id": id.0,
        "name": world.name(id),
        "parent": world.parent(id).map(|p| p.0),
        "components": world.component_kinds(id).unwrap_or_default().iter().map(|k| k.name()).collect::<Vec<_>>(),
    })
}

pub(super) fn require_entity(world: &World, id: EntityId) -> Result<(), RpcError> {
    if world.contains(id) {
        Ok(())
    } else {
        Err(RpcError::invalid_params(format!(
            "entity {id} does not exist"
        )))
    }
}

pub(super) fn script_value_json(v: &spark::Value) -> Value {
    use spark::Value as V;
    match v {
        V::Unit => Value::Null,
        V::Bool(b) => json!(b),
        V::Int(i) => json!(i),
        V::Float(f) => json!(f),
        V::Vec2(v) => json!([v.x, v.y]),
        V::Vec3(v) => json!([v.x, v.y, v.z]),
        V::Quat(q) => json!([q.x, q.y, q.z, q.w]),
        V::Entity(e) => json!({"entity": e}),
        V::Str(s) => json!(s.as_ref()),
        V::Array(a) => Value::Array(a.borrow().iter().map(|v| script_value_json(&v)).collect()),
        // Map keys become object keys in their printed form (`"3"`,
        // `"name"`, `"entity(4)"`), in the map's (sorted) order.
        V::Map(m) => Value::Object(
            m.borrow()
                .iter()
                .map(|(k, v)| {
                    let key = match k {
                        spark::MapKey::Str(s) => s.to_string(),
                        other => other.to_value().to_string(),
                    };
                    (key, script_value_json(v))
                })
                .collect(),
        ),
        V::Struct(s) => Value::Object(
            s.ty()
                .fields()
                .iter()
                .zip(s.fields())
                .map(|(f, v)| (f.name().to_string(), script_value_json(v)))
                .collect(),
        ),
        V::Enum(e) => json!({
            "variant": e.variant(),
            "values": e.payload().iter().map(script_value_json).collect::<Vec<_>>(),
        }),
    }
}

/// One `script.exports` entry: name, type and default, plus the asset type
/// and its extensions for path fields and the variants of enum fields.
fn export_json(e: &spark::ExportInfo) -> Value {
    let mut v = json!({
        "name": e.name,
        "type": e.ty.to_string(),
        "default": script_value_json(&e.default),
    });
    if let Some(kind) = &e.asset {
        v["asset"] = json!(kind);
        v["extensions"] = json!(ember_runtime::bindings::asset_type_extensions(kind));
    }
    if let spark::Type::Enum(en) = &e.ty {
        v["variants"] = json!(en.variants().iter().map(|x| x.name()).collect::<Vec<_>>());
    }
    v
}

/// Converts JSON (in the shapes [`script_value_json`] produces) to a script
/// value of the same type as `like`. `None` if the shapes do not match.
pub(super) fn json_script_value(v: &Value, like: &spark::Value) -> Option<spark::Value> {
    use spark::Value as V;
    let floats = |n: usize| -> Option<Vec<f32>> {
        let a = v.as_array()?;
        if a.len() != n {
            return None;
        }
        a.iter()
            .map(|x| x.as_f64().map(|f| f as f32).filter(|f| f.is_finite()))
            .collect()
    };
    Some(match like {
        V::Bool(_) => V::Bool(v.as_bool()?),
        V::Int(_) => V::Int(v.as_i64()?),
        V::Float(_) => V::Float(v.as_f64()?),
        V::Str(_) => V::str(v.as_str()?),
        V::Vec2(_) => {
            let f = floats(2)?;
            V::Vec2(glam::Vec2::new(f[0], f[1]))
        }
        V::Vec3(_) => {
            let f = floats(3)?;
            V::Vec3(glam::Vec3::new(f[0], f[1], f[2]))
        }
        V::Quat(_) => {
            let f = floats(4)?;
            V::from(glam::Quat::from_xyzw(f[0], f[1], f[2], f[3]))
        }
        V::Entity(_) => V::Entity(v.get("entity").unwrap_or(v).as_u64()?),
        // A payload-free enum takes its variant's name (`"Chase"` or
        // `{"variant": "Chase"}`).
        V::Enum(e) if e.payload().is_empty() => {
            let name = v.get("variant").unwrap_or(v).as_str()?;
            V::str(name).coerce_export(&spark::Type::Enum(e.ty().clone()))?
        }
        V::Unit | V::Array(_) | V::Map(_) | V::Struct(_) | V::Enum(_) => return None,
    })
}

/// Decodes standard base64 (with or without padding).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Err(format!("invalid base64 character `{}`", c as char)),
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

/// The Spark API reference served by `script.api`.
pub const SCRIPT_API_DOC: &str = include_str!("../../../../docs/scripting-api.md");

/// Executes one method.
pub fn dispatch(
    core: &mut EditorCore,
    capture: Option<&mut dyn FrameCapture>,
    method: &str,
    params: &Value,
    effects: &mut Effects,
) -> Result<Value, RpcError> {
    let p = if params.is_null() {
        &Value::Object(Map::new())
    } else {
        params
    };
    match method {
        "rpc.methods" => Ok(json!(
            all_methods()
                .map(|m| json!({"name": m.name, "params": m.params, "doc": m.doc}))
                .collect::<Vec<_>>()
        )),
        "editor.info" => Ok(json!({
            "project_dir": core.project_dir.display().to_string(),
            "project": core.manifest.name,
            "scene_path": core.scene_path,
            "scene_name": core.scene_name,
            "playing": core.is_playing(),
            "paused": core.play.as_ref().is_some_and(|p| p.paused),
            "dirty": core.dirty,
            "selection": core.selection.primary().map(|s| s.0),
            "selected": core.selection.ids().iter().map(|s| s.0).collect::<Vec<_>>(),
            "entities": core.active_world().len(),
            "undo": core.history.undo_label(),
            "redo": core.history.redo_label(),
            "prefab_mode": core.prefab_mode(),
        })),
        "editor.quit" => {
            if opt_bool(p, "save")?.unwrap_or(false) {
                core.stop_play();
                core.save_all().map_err(from_editor)?;
            }
            effects.quit = true;
            Ok(json!({"quitting": true}))
        }
        "project.files" => {
            let prefix = opt_str(p, "prefix")?.unwrap_or("");
            use ember_runtime::core::assets::AssetSource;
            let files: Vec<String> = core
                .assets
                .list()
                .into_iter()
                .filter(|f| f.starts_with(prefix) && !f.starts_with(".ember/"))
                .collect();
            Ok(json!(files))
        }
        "asset.read" => {
            use ember_runtime::core::assets::AssetSource;
            let path = req_str(p, "path")?;
            let text = core
                .assets
                .read_string(path)
                .map_err(|e| RpcError::app(e.to_string()))?;
            Ok(json!({"path": path, "text": text}))
        }
        "asset.write" => {
            let path = req_str(p, "path")?;
            if let Some(text) = opt_str(p, "text")? {
                core.write_asset(path, text.as_bytes())
                    .map_err(from_editor)?;
            } else if let Some(b64) = opt_str(p, "base64")? {
                let bytes = decode_base64(b64).map_err(RpcError::invalid_params)?;
                core.write_asset(path, &bytes).map_err(from_editor)?;
            } else {
                return Err(RpcError::invalid_params("provide `text` or `base64`"));
            }
            Ok(json!({"path": path}))
        }
        "scene.info" => Ok(json!({
            "path": core.scene_path,
            "name": core.scene_name,
            "entities": core.active_world().len(),
            "settings": match &core.play {
                Some(play) => serde_json::to_value(&play.sim.state.settings),
                None => serde_json::to_value(&core.settings),
            }.unwrap_or(Value::Null),
        })),
        "scene.open" => {
            let path = req_str(p, "path")?;
            refuse_unsaved(core, p)?;
            core.open_scene(path).map_err(from_editor)?;
            Ok(json!({"path": core.scene_path, "entities": core.world.len()}))
        }
        "scene.new" => {
            let path = req_str(p, "path")?;
            let name = opt_str(p, "name")?.unwrap_or("New Scene");
            refuse_unsaved(core, p)?;
            core.new_scene(path, name).map_err(from_editor)?;
            Ok(json!({"path": core.scene_path}))
        }
        "scene.save" => {
            if core.is_playing() {
                return Err(RpcError::app("stop play mode before saving the scene"));
            }
            let overwrite = opt_bool(p, "overwrite")?.unwrap_or(false);
            let path = core
                .save_scene_with(opt_str(p, "path")?, overwrite)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "scene.get" => {
            let scene = match &core.play {
                Some(play) => play.sim.snapshot(),
                None => core.scene_file(),
            };
            match opt_str(p, "format")?.unwrap_or("json") {
                "ron" => {
                    Ok(json!({"ron": scene.to_ron().map_err(|e| RpcError::app(e.to_string()))?}))
                }
                "json" => serde_json::to_value(&scene).map_err(|e| RpcError::app(e.to_string())),
                other => Err(RpcError::invalid_params(format!(
                    "unknown format `{other}`"
                ))),
            }
        }
        "scene.sky_preset" => {
            let name = req_str(p, "preset")?;
            let preset = crate::core::SkyPreset::from_name(name).ok_or_else(|| {
                RpcError::invalid_params(
                    "`preset` must be day, sunset, night, overcast, space or studio",
                )
            })?;
            let sun = core.apply_sky_preset(preset).map_err(from_editor)?;
            Ok(json!({"sun": sun.0, "rebake": core.bake_lighting_note()}))
        }
        "scene.time_of_day" => {
            if let Some(v) = param(p, "hours").filter(|v| !v.is_null()) {
                let hours = v
                    .as_f64()
                    .map(|h| h as f32)
                    .ok_or_else(|| RpcError::invalid_params("`hours` must be a number"))?;
                core.set_time_of_day(hours).map_err(from_editor)?;
            }
            let w = core.active_world();
            Ok(match crate::core::sky_presets::find_sun(w) {
                Some(sun) => {
                    let rot = w.global_transform(sun).to_transform().rotation;
                    let (elevation, azimuth) = crate::core::sky_presets::sun_direction(rot);
                    json!({
                        "sun": sun.0,
                        "hours": crate::core::sky_presets::time_of_day_of(elevation, azimuth),
                        "elevation": elevation,
                        "azimuth": azimuth,
                    })
                }
                None => json!({"sun": null, "hours": null, "elevation": null, "azimuth": null}),
            })
        }
        "scene.set_settings" => {
            let patch = param(p, "patch")
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("missing `patch`"))?;
            let current = match &core.play {
                Some(play) => play.sim.state.settings.clone(),
                None => core.settings.clone(),
            };
            let mut value =
                serde_json::to_value(&current).map_err(|e| RpcError::app(e.to_string()))?;
            // An old client setting the linear `exposure` multiplier means
            // "this multiplier": the current `exposure_ev` is dropped so the
            // migration converts it instead of ignoring it (a patch setting
            // both keeps `exposure_ev`).
            let env_patch = patch.get("environment");
            if env_patch.is_some_and(|e| e.get("exposure").is_some())
                && env_patch.is_some_and(|e| e.get("exposure_ev").is_none())
                && let Some(env) = value.get_mut("environment").and_then(Value::as_object_mut)
            {
                env.remove("exposure_ev");
            }
            merge(&mut value, patch);
            let mut settings: SceneSettings = serde_json::from_value(value)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            settings.environment.migrate_legacy_exposure();
            // Only what the patch changed is checked: a stored value the
            // patch leaves alone never blocks it.
            settings
                .validate_change(&current)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            if let Some(play) = &mut core.play {
                play.sim.state.physics.set_gravity(settings.gravity);
            }
            let s2 = settings.clone();
            core.edit("Scene settings", move |_, s| {
                *s = s2;
                Ok(())
            })
            .map_err(from_editor)?;
            serde_json::to_value(&settings).map_err(|e| RpcError::app(e.to_string()))
        }
        "project.settings" => Ok(core.project_settings().to_json()),
        "project.set_settings" => {
            let mut settings = core.project_settings();
            crate::core::project_settings::apply_json(&mut settings, p)
                .map_err(RpcError::invalid_params)?;
            let changed = core.set_project_settings(settings).map_err(from_editor)?;
            let mut out = core.project_settings().to_json();
            out["changed"] = json!(changed);
            Ok(out)
        }
        "steam.simulated" => Ok(core.simulated_steam_json()),
        "steam.reset" => {
            core.reset_simulated_steam();
            Ok(core.simulated_steam_json())
        }
        "steam.set_offline" => {
            let offline = opt_bool(p, "offline")?
                .ok_or_else(|| RpcError::invalid_params("`offline` (bool) is required"))?;
            core.set_simulated_steam_offline(offline);
            Ok(core.simulated_steam_json())
        }
        "physics.layers" => Ok(layers_json(core.collision_layers())),
        "physics.set_layers" => {
            let names = param(p, "layers")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("`layers` must be an array of strings"))?
                .iter()
                .map(|v| {
                    v.as_str().map(str::to_string).ok_or_else(|| {
                        RpcError::invalid_params("`layers` must be an array of strings")
                    })
                })
                .collect::<Result<Vec<String>, RpcError>>()?;
            core.set_collision_layers(names).map_err(from_editor)?;
            Ok(layers_json(core.collision_layers()))
        }
        "entity.list" => {
            let world = core.active_world();
            let name = opt_str(p, "name")?;
            let tag = opt_str(p, "tag")?;
            let comp =
                match opt_str(p, "component")? {
                    Some(c) => Some(ComponentKind::from_name(c).ok_or_else(|| {
                        RpcError::invalid_params(format!("unknown component `{c}`"))
                    })?),
                    None => None,
                };
            let tagged = tag.map(|t| world.find_by_tag(t));
            let list: Vec<Value> = world
                .entities()
                .into_iter()
                .filter(|id| name.is_none_or(|n| world.name(*id) == n))
                .filter(|id| tagged.as_ref().is_none_or(|t| t.contains(id)))
                .filter(|id| comp.is_none_or(|c| world.has_component(*id, c)))
                .map(|id| entity_summary(world, id))
                .collect();
            Ok(json!(list))
        }
        "entity.get" => {
            let id = req_id(p, "id")?;
            let world = core.active_world();
            require_entity(world, id)?;
            let record = world.record(id).map_err(|e| RpcError::app(e.to_string()))?;
            let mut v = serde_json::to_value(&record).map_err(|e| RpcError::app(e.to_string()))?;
            let g = world.global_transform(id).to_transform();
            v["world_transform"] = json!({
                "translation": g.translation.to_array(),
                "rotation": g.rotation.to_array(),
                "scale": g.scale.to_array(),
            });
            v["children"] = json!(world.children(id).iter().map(|c| c.0).collect::<Vec<_>>());
            if let Some(play) = &core.play {
                let fields: Map<String, Value> = play
                    .sim
                    .state
                    .script_exports(id)
                    .iter()
                    .map(|(k, val)| (k.clone(), script_value_json(val)))
                    .collect();
                if !fields.is_empty() {
                    v["script_fields"] = Value::Object(fields);
                }
            }
            Ok(v)
        }
        "entity.create" => {
            let name = opt_str(p, "name")?.unwrap_or("Entity").to_string();
            let parent = opt_id(p, "parent")?;
            if let Some(par) = parent {
                require_entity(core.active_world(), par)?;
            }
            let components = param(p, "components").cloned();
            if let Some(c) = &components
                && !c.is_object()
            {
                return Err(RpcError::invalid_params("`components` must be an object"));
            }
            let id = core
                .edit(&format!("Create {name}"), |w, _| {
                    let id = w.spawn_named(&name);
                    if let Some(par) = parent {
                        w.set_parent(id, Some(par))
                            .map_err(|e| EditorError::Invalid(e.to_string()))?;
                    }
                    if let Some(Value::Object(map)) = components {
                        for (k, v) in map {
                            let kind = ComponentKind::from_name(&k).ok_or_else(|| {
                                EditorError::Invalid(format!("unknown component `{k}`"))
                            })?;
                            w.patch_component_json(id, kind, v)
                                .map_err(|e| EditorError::Invalid(e.to_string()))?;
                        }
                    }
                    Ok(id)
                })
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        }
        "entity.delete" => {
            let id = req_id(p, "id")?;
            require_entity(core.active_world(), id)?;
            let removed = core.delete_entity(id).map_err(from_editor)?;
            Ok(json!({"removed": removed.iter().map(|r| r.0).collect::<Vec<_>>()}))
        }
        "entity.duplicate" => {
            let id = req_id(p, "id")?;
            require_entity(core.active_world(), id)?;
            let copy = core.duplicate_entity(id).map_err(from_editor)?;
            Ok(json!({"id": copy.0}))
        }
        "entity.set_parent" => {
            let id = req_id(p, "id")?;
            let parent = opt_id(p, "parent")?;
            core.set_parent(id, parent).map_err(from_editor)?;
            Ok(json!({"id": id.0, "parent": parent.map(|p| p.0)}))
        }
        "entity.find" => {
            let world = core.active_world();
            let mut ids: Vec<u64> = Vec::new();
            if let Some(name) = opt_str(p, "name")? {
                ids.extend(
                    world
                        .entities()
                        .into_iter()
                        .filter(|id| world.name(*id) == name)
                        .map(|id| id.0),
                );
            }
            if let Some(tag) = opt_str(p, "tag")? {
                ids.extend(world.find_by_tag(tag).into_iter().map(|id| id.0));
            }
            ids.sort_unstable();
            ids.dedup();
            Ok(json!(ids))
        }
        "component.list" => Ok(json!(
            ComponentKind::ALL
                .iter()
                .map(|k| json!({"name": k.name(), "default": World::default_component_json(*k)}))
                .collect::<Vec<_>>()
        )),
        "component.get" => {
            let id = req_id(p, "id")?;
            let kind = component_kind(p)?;
            core.active_world()
                .get_component_json(id, kind)
                .map_err(|e| RpcError::invalid_params(e.to_string()))
        }
        "component.set" | "component.patch" => {
            let id = req_id(p, "id")?;
            let kind = component_kind(p)?;
            let value = param(p, "value")
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("missing `value`"))?;
            require_entity(core.active_world(), id)?;
            let patch = method == "component.patch";
            core.edit(&format!("Edit {}", kind.name()), |w, _| {
                let r = if patch {
                    w.patch_component_json(id, kind, value)
                } else {
                    w.set_component_json(id, kind, value)
                };
                // Blockout parameters rebuild their parts (`EditorCore::edit`).
                r.map_err(|e| EditorError::Invalid(e.to_string()))
            })
            .map_err(from_editor)?;
            core.active_world()
                .get_component_json(id, kind)
                .map_err(|e| RpcError::app(e.to_string()))
        }
        "component.remove" => {
            let id = req_id(p, "id")?;
            let kind = component_kind(p)?;
            require_entity(core.active_world(), id)?;
            core.edit(&format!("Remove {}", kind.name()), |w, _| {
                w.remove_component(id, kind)
                    .map_err(|e| EditorError::Invalid(e.to_string()))
            })
            .map_err(from_editor)?;
            Ok(json!({"removed": kind.name()}))
        }
        "collider.fit" => {
            let id = req_id(p, "id")?;
            require_entity(core.active_world(), id)?;
            let shape = match opt_str(p, "shape")? {
                None => None,
                Some(name) => Some(crate::core::FitShape::from_name(name).ok_or_else(|| {
                    RpcError::invalid_params(
                        "`shape` must be \"box\", \"sphere\", \"capsule\" or \"cylinder\"",
                    )
                })?),
            };
            let collider = core.fit_collider(id, shape).map_err(from_editor)?;
            Ok(json!({"collider": collider}))
        }
        "prefab.create" => {
            let id = req_id(p, "id")?;
            require_entity(core.active_world(), id)?;
            let overwrite = opt_bool(p, "overwrite")?.unwrap_or(false);
            let path = core
                .create_prefab_with(id, req_str(p, "path")?, overwrite)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "prefab.create_variant" => {
            let path = core
                .create_prefab_variant(req_str(p, "base")?, opt_str(p, "path")?)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "prefab.base" => {
            let base = core.prefab_base(req_str(p, "path")?).map_err(from_editor)?;
            Ok(json!({"base": base}))
        }
        "prefab.relink" => {
            let id = req_id(p, "id")?;
            let root = core
                .relink_prefab(id, req_str(p, "path")?)
                .map_err(from_editor)?;
            Ok(json!({"root": root.0, "path": core.prefab_info(root).map(|m| m.path)}))
        }
        "prefab.instantiate" => {
            let path = req_str(p, "path")?;
            let parent = opt_id(p, "parent")?;
            let position = vec3_param(p, "position")?;
            let unique = match param(p, "unique_name") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| RpcError::invalid_params("`unique_name` must be a boolean"))?,
            };
            let id = core
                .instantiate_prefab_named(path, parent, position, unique)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        }
        "prefab.info" => {
            let id = req_id(p, "id")?;
            require_entity(core.active_world(), id)?;
            match core.prefab_info(id) {
                None => Ok(json!({"linked": false})),
                Some(m) => {
                    let overrides = if core.is_playing() {
                        Value::Null
                    } else {
                        json!(
                            core.prefab_visible_overrides(id)
                                .map_err(from_editor)?
                                .len()
                        )
                    };
                    Ok(json!({
                        "linked": true,
                        "root": m.root.0,
                        "path": m.path,
                        "key": m.key,
                        "is_root": m.is_root,
                        "overrides": overrides,
                        "children_locked": core
                            .active_world()
                            .get::<ember_runtime::core::PrefabInstance>(m.root)
                            .is_some_and(|i| i.children_locked),
                    }))
                }
            }
        }
        "prefab.overrides" => {
            let id = req_id(p, "id")?;
            let list = if opt_bool(p, "all")?.unwrap_or(false) {
                core.prefab_overrides(id)
            } else {
                core.prefab_visible_overrides(id)
            }
            .map_err(from_editor)?;
            serde_json::to_value(list).map_err(|e| RpcError::app(e.to_string()))
        }
        "prefab.apply" | "prefab.revert" => {
            let id = req_id(p, "id")?;
            let key = opt_str(p, "key")?;
            let component = match opt_str(p, "component")? {
                Some(_) => Some(component_kind(p)?),
                None => None,
            };
            let field = opt_str(p, "field")?;
            if field.is_some() && component.is_none() {
                return Err(RpcError::invalid_params(
                    "`field` needs the `component` it belongs to",
                ));
            }
            if method == "prefab.apply" {
                let n = core
                    .apply_prefab_field(id, key, component, field)
                    .map_err(from_editor)?;
                Ok(json!({"applied": n}))
            } else {
                let n = core
                    .revert_prefab_field(id, key, component, field)
                    .map_err(from_editor)?;
                Ok(json!({"reverted": n}))
            }
        }
        "prefab.lock_children" => {
            let id = req_id(p, "id")?;
            let locked = req_bool(p, "locked")?;
            core.set_prefab_children_locked(id, locked)
                .map_err(from_editor)?;
            Ok(json!({"locked": locked}))
        }
        "prefab.unpack" => {
            let id = req_id(p, "id")?;
            let completely = opt_bool(p, "completely")?.unwrap_or(false);
            let nested = core.unpack_prefab(id, completely).map_err(from_editor)?;
            Ok(json!({"nested": nested.iter().map(|e| e.0).collect::<Vec<_>>()}))
        }
        "prefab.instances" => {
            let list = core
                .prefab_instances(req_str(p, "path")?)
                .map_err(from_editor)?;
            Ok(json!(
                list.iter()
                    .map(|(id, direct)| json!({"id": id.0, "direct": direct}))
                    .collect::<Vec<_>>()
            ))
        }
        "prefab.edit" => {
            let root = core.open_prefab(req_str(p, "path")?).map_err(from_editor)?;
            Ok(json!({"root": root.0, "path": core.prefab_mode()}))
        }
        "prefab.save" => {
            let path = core.save_prefab().map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "prefab.close" => {
            let save = opt_bool(p, "save")?.unwrap_or(false);
            core.close_prefab(save).map_err(from_editor)?;
            Ok(json!({"scene_path": core.scene_path}))
        }
        "asset.poll" => Ok(json!({"changed": core.poll_asset_changes()})),
        "script.read" => {
            use ember_runtime::core::assets::AssetSource;
            let path = req_str(p, "path")?;
            let source = core
                .assets
                .read_string(path)
                .map_err(|e| RpcError::app(e.to_string()))?;
            Ok(json!({"path": path, "source": source}))
        }
        "script.write" => {
            let path = req_str(p, "path")?;
            let source = req_str(p, "source")?;
            let force = opt_bool(p, "force")?.unwrap_or(false);
            let diags = core
                .write_script(path, source, force)
                .map_err(from_editor)?;
            Ok(json!({"path": path, "diagnostics": diags}))
        }
        "script.check" => {
            let diags = match (opt_str(p, "path")?, opt_str(p, "source")?) {
                (path, Some(src)) => core.lint_script_source(path.unwrap_or("inline.spk"), src),
                (Some(path), None) => {
                    use ember_runtime::core::assets::AssetSource;
                    let src = core
                        .assets
                        .read_string(path)
                        .map_err(|e| RpcError::app(e.to_string()))?;
                    core.lint_script_source(path, &src)
                }
                (None, None) => core.check_all_scripts(),
            };
            let ok = !diags.iter().any(ember_runtime::ScriptDiagnostic::is_error);
            Ok(json!({"ok": ok, "diagnostics": diags}))
        }
        "script.stats" => {
            let reset = opt_bool(p, "reset")?.unwrap_or(false);
            let play = core
                .play
                .as_mut()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            let stats: Map<String, Value> = play
                .sim
                .scripts()
                .stats()
                .iter()
                .map(|(path, s)| {
                    (
                        path.clone(),
                        json!({
                            "calls": s.calls,
                            "instructions": s.instructions,
                            "time_us": u64::try_from(s.time.as_micros()).unwrap_or(u64::MAX),
                        }),
                    )
                })
                .collect();
            if reset {
                play.sim.reset_script_stats();
            }
            Ok(Value::Object(stats))
        }
        "script.fields" => {
            let id = req_id(p, "id")?;
            require_entity(core.active_world(), id)?;
            let index = match param(p, "index") {
                None => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|i| usize::try_from(i).ok())
                        .ok_or_else(|| {
                            RpcError::invalid_params("`index` must be a non-negative integer")
                        })?,
                ),
            };
            let fields: Map<String, Value> = match (&core.play, index) {
                (Some(play), None) => play
                    .sim
                    .state
                    .script_exports(id)
                    .iter()
                    .map(|(k, v)| (k.clone(), script_value_json(v)))
                    .collect(),
                (Some(play), Some(i)) => play
                    .sim
                    .state
                    .script_exports_at(id, i)
                    .iter()
                    .map(|(k, v)| (k.clone(), script_value_json(v)))
                    .collect(),
                (None, _) => {
                    let mut out = Map::new();
                    if let Some(s) = core.world.get::<ember_runtime::core::Script>(id) {
                        for slot in s.slots().filter(|s| index.is_none_or(|i| i == s.index)) {
                            for (k, v) in slot.fields {
                                out.entry(k.clone())
                                    .or_insert_with(|| script_value_json(&field_value(v)));
                            }
                        }
                    }
                    out
                }
            };
            Ok(Value::Object(fields))
        }
        "script.exports" => {
            let path = ember_runtime::core::assets::normalize_path(req_str(p, "path")?)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let list: Vec<Value> = core.script_exports(&path).iter().map(export_json).collect();
            Ok(Value::Array(list))
        }
        "script.variables" => {
            let id = req_id(p, "id")?;
            let index = match param(p, "index") {
                None => 0,
                Some(v) => v
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(|| {
                        RpcError::invalid_params("`index` must be a non-negative integer")
                    })?,
            };
            let play = core
                .play
                .as_ref()
                .ok_or_else(|| RpcError::app("not playing (play.start first)"))?;
            let vars: Vec<Value> = play
                .sim
                .state
                .script_variables_at(id, index)
                .iter()
                .map(|v| {
                    json!({
                        "name": v.name,
                        "type": v.ty,
                        "value": script_value_json(&v.value),
                        "exported": v.exported,
                        "public": v.public,
                        "mutable": v.mutable,
                    })
                })
                .collect();
            Ok(Value::Array(vars))
        }
        "script.set_field" => {
            let id = req_id(p, "id")?;
            let name = req_str(p, "name")?;
            let value = param(p, "value")
                .ok_or_else(|| RpcError::invalid_params("missing parameter `value`"))?;
            let index = match param(p, "index") {
                None => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|i| usize::try_from(i).ok())
                        .ok_or_else(|| {
                            RpcError::invalid_params("`index` must be a non-negative integer")
                        })?,
                ),
            };
            let current = match (index, &core.play) {
                (Some(i), Some(play)) => play
                    .sim
                    .state
                    .script_exports_at(id, i)
                    .into_iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| v)
                    .ok_or_else(|| {
                        RpcError::invalid_params(format!(
                            "script {i} of entity {id} has no running field `{name}`"
                        ))
                    })?,
                _ => core.script_field(id, name).map_err(from_editor)?,
            };
            let new = json_script_value(value, &current).ok_or_else(|| {
                RpcError::invalid_params(format!(
                    "`value` does not match the field's current value {}",
                    script_value_json(&current)
                ))
            })?;
            match (index, &mut core.play) {
                (Some(i), Some(play)) => play
                    .sim
                    .state
                    .set_script_export_at(id, i, name, new)
                    .map_err(RpcError::invalid_params)?,
                _ => core.set_script_field(id, name, new).map_err(from_editor)?,
            }
            Ok(json!({"id": id.0, "name": name, "value": value}))
        }
        "script.api" => Ok(json!({"markdown": SCRIPT_API_DOC})),
        "play.start" => {
            core.start_play().map_err(from_editor)?;
            Ok(play_state(core))
        }
        "play.stop" => {
            core.stop_play();
            Ok(play_state(core))
        }
        "play.resolution" => {
            use crate::core::game_resolution::{GameResolution, PRESETS};
            if let Some(text) = opt_str(p, "resolution")? {
                let r = GameResolution::parse(text).map_err(RpcError::invalid_params)?;
                core.set_game_resolution(r).map_err(from_editor)?;
            }
            let r = core.game_resolution;
            Ok(json!({
                "resolution": r.spec(),
                "label": r.label(),
                "presets": PRESETS
                    .iter()
                    .map(|(label, r)| json!({"resolution": r.spec(), "label": label}))
                    .collect::<Vec<_>>(),
                "screen": core
                    .play
                    .as_ref()
                    .map(|p| json!([p.sim.state.screen_size.x, p.sim.state.screen_size.y])),
            }))
        }
        "play.pause" => {
            core.set_paused(req_bool(p, "paused")?)
                .map_err(from_editor)?;
            Ok(play_state(core))
        }
        "play.step" => {
            let frames = param(p, "frames").and_then(Value::as_u64).unwrap_or(1);
            if frames > 100_000 {
                return Err(RpcError::invalid_params("at most 100000 frames per call"));
            }
            let dt = param(p, "dt").and_then(Value::as_f64).unwrap_or(1.0 / 60.0);
            core.step(frames as u32, dt).map_err(from_editor)?;
            Ok(play_state(core))
        }
        "play.state" => Ok(play_state(core)),
        "model.import" => {
            let path = req_str(p, "path")?.to_owned();
            let parent = opt_id(p, "parent")?;
            let transform =
                vec3_param(p, "position")?.map(ember_runtime::core::Transform::from_translation);
            let id = core
                .import_model(&path, parent, transform)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        }
        "animation.clips" => core.animation_clips(req_id(p, "id")?).map_err(from_editor),
        "animation.preview" => {
            let id = req_id(p, "id")?;
            let clip = opt_str(p, "clip")?.map(str::to_owned);
            let time = match param(p, "time") {
                None => 0.0,
                Some(v) => v
                    .as_f64()
                    .map(|t| t as f32)
                    .filter(|t| t.is_finite())
                    .ok_or_else(|| RpcError::invalid_params("`time` must be a finite number"))?,
            };
            core.preview_animation(id, clip.as_deref(), time)
                .map_err(from_editor)
        }
        "animation.state" => core.animation_state(req_id(p, "id")?).map_err(from_editor),
        "audio.state" => {
            let state = core.audio_state().map_err(from_editor)?;
            serde_json::to_value(state).map_err(|e| RpcError::app(e.to_string()))
        }
        "audio.set_bus" => {
            let bus = req_str(p, "bus")?;
            let num = |name: &str| -> Result<Option<f32>, RpcError> {
                match param(p, name) {
                    None | Some(Value::Null) => Ok(None),
                    Some(v) => v.as_f64().map(|f| Some(f as f32)).ok_or_else(|| {
                        RpcError::invalid_params(format!("`{name}` must be a number"))
                    }),
                }
            };
            let muted = opt_bool(p, "muted")?;
            core.set_audio_bus(bus, num("volume")?, num("volume_db")?, muted, num("fade")?)
                .map_err(from_editor)?;
            let state = core.audio_state().map_err(from_editor)?;
            let entry = state
                .buses
                .into_iter()
                .find(|b| b.name == bus)
                .ok_or_else(|| RpcError::app(format!("bus `{bus}` disappeared")))?;
            serde_json::to_value(entry).map_err(|e| RpcError::app(e.to_string()))
        }
        "ui.presets" => Ok(Value::Array(
            UiPreset::ALL
                .iter()
                .map(|p| json!({"name": p.name(), "label": p.label()}))
                .collect(),
        )),
        "ui.create" => {
            let name = req_str(p, "preset")?;
            let preset = UiPreset::from_name(name).ok_or_else(|| {
                let names: Vec<&str> = UiPreset::ALL.iter().map(|p| p.name()).collect();
                RpcError::invalid_params(format!(
                    "unknown preset `{name}`; expected one of {}",
                    names.join(", ")
                ))
            })?;
            let parent = opt_id(p, "parent")?;
            let id = core.create_ui(preset, parent).map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        }
        "ui.layout" => {
            let (screen, dpi) = ui_view(core, p)?;
            Ok(core.ui_layout_json(screen, dpi))
        }
        "ui.hit" => {
            let (screen, dpi) = ui_view(core, p)?;
            let x = finite_param(p, "x")?.ok_or_else(|| RpcError::invalid_params("missing `x`"))?;
            let y = finite_param(p, "y")?.ok_or_else(|| RpcError::invalid_params("missing `y`"))?;
            let interactive = param(p, "interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let chain = core.ui_hit(glam::Vec2::new(x, y), screen, dpi, interactive);
            Ok(json!({
                "id": chain.first().map(|e| e.0),
                "chain": chain.iter().map(|e| e.0).collect::<Vec<_>>(),
            }))
        }
        "ui.set_rect" => {
            let id = req_id(p, "id")?;
            let (screen, dpi) = ui_view(core, p)?;
            let r = param(p, "rect")
                .and_then(|v| serde_json::from_value::<[f32; 4]>(v.clone()).ok())
                .filter(|r| r.iter().all(|x| x.is_finite()) && r[2] >= 0.0 && r[3] >= 0.0)
                .ok_or_else(|| {
                    RpcError::invalid_params(
                        "`rect` must be [x, y, w, h] with finite values and w, h >= 0",
                    )
                })?;
            let rect =
                Rect2::from_min_size(glam::Vec2::new(r[0], r[1]), glam::Vec2::new(r[2], r[3]));
            core.ui_set_rect(id, rect, screen, dpi)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        }
        "ui.anchor_preset" => {
            let id = req_id(p, "id")?;
            let name = req_str(p, "preset")?;
            let preset = AnchorPreset::from_name(name).ok_or_else(|| {
                let names: Vec<&str> = AnchorPreset::ALL.iter().map(|p| p.name()).collect();
                RpcError::invalid_params(format!(
                    "unknown anchor preset `{name}`; expected one of {}",
                    names.join(", ")
                ))
            })?;
            let pivot = param(p, "pivot").and_then(Value::as_bool).unwrap_or(false);
            let snap = param(p, "snap").and_then(Value::as_bool).unwrap_or(false);
            let (screen, dpi) = ui_view(core, p)?;
            core.ui_anchor_preset(id, preset, pivot, snap, screen, dpi)
                .map_err(from_editor)?;
            Ok(json!({"id": id.0}))
        }
        "ui.native_size" => {
            let size = core.ui_native_size(req_id(p, "id")?).map_err(from_editor)?;
            Ok(json!({"size": [size.x, size.y]}))
        }
        "ui.state" => core.ui_state().map_err(from_editor),
        "ui.focus" => {
            core.ui_focus(opt_id(p, "id")?).map_err(from_editor)?;
            Ok(json!({"focused": opt_id(p, "id")?.map(|e| e.0)}))
        }
        "input.key" => {
            let name = req_str(p, "key")?;
            let key = Key::from_name(name)
                .ok_or_else(|| RpcError::invalid_params(format!("unknown key `{name}`")))?;
            let down = req_bool(p, "down")?;
            let play = core
                .play
                .as_mut()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            if down {
                play.sim.state.input.press_key(key);
            } else {
                play.sim.state.input.release_key(key);
            }
            Ok(json!({"key": key.name(), "down": down}))
        }
        "input.mouse_button" => {
            let idx = param(p, "button").and_then(Value::as_i64).unwrap_or(0);
            let button = MouseButton::from_index(idx)
                .ok_or_else(|| RpcError::invalid_params(format!("unknown mouse button {idx}")))?;
            let down = req_bool(p, "down")?;
            let play = core
                .play
                .as_mut()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            if down {
                play.sim.state.input.press_mouse(button);
            } else {
                play.sim.state.input.release_mouse(button);
            }
            Ok(json!({"button": idx, "down": down}))
        }
        "input.mouse_scroll" => {
            let dy = param(p, "dy")
                .and_then(Value::as_f64)
                .ok_or_else(|| RpcError::invalid_params("missing `dy`"))?;
            let dx = param(p, "dx").and_then(Value::as_f64).unwrap_or(0.0);
            if !dx.is_finite() || !dy.is_finite() {
                return Err(RpcError::invalid_params("scroll deltas must be finite"));
            }
            let play = core
                .play
                .as_mut()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            play.sim
                .state
                .input
                .add_scroll(glam::Vec2::new(dx as f32, dy as f32));
            Ok(json!({"dx": dx, "dy": dy}))
        }
        "input.mouse_move" => {
            let x = param(p, "x")
                .and_then(Value::as_f64)
                .ok_or_else(|| RpcError::invalid_params("missing `x`"))?;
            let y = param(p, "y")
                .and_then(Value::as_f64)
                .ok_or_else(|| RpcError::invalid_params("missing `y`"))?;
            let play = core
                .play
                .as_mut()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            play.sim
                .state
                .input
                .set_mouse_position(glam::Vec2::new(x as f32, y as f32));
            Ok(json!({"x": x, "y": y}))
        }
        "input.mouse_motion" | "input.scroll" => {
            let (kx, ky) = if method == "input.scroll" {
                ("x", "y")
            } else {
                ("dx", "dy")
            };
            let num = |k: &str, default: Option<f64>| {
                param(p, k)
                    .map(|v| {
                        v.as_f64().ok_or_else(|| {
                            RpcError::invalid_params(format!("`{k}` must be a number"))
                        })
                    })
                    .unwrap_or_else(|| {
                        default.ok_or_else(|| RpcError::invalid_params(format!("missing `{k}`")))
                    })
            };
            let x = num(kx, (method == "input.scroll").then_some(0.0))?;
            let y = num(ky, None)?;
            let v = glam::Vec2::new(x as f32, y as f32);
            if !v.is_finite() {
                return Err(RpcError::invalid_params("motion must be finite"));
            }
            let play = core
                .play
                .as_mut()
                .ok_or_else(|| RpcError::app("not in play mode"))?;
            if method == "input.scroll" {
                play.sim.state.input.add_scroll(v);
            } else {
                play.sim.state.input.add_mouse_motion(v);
            }
            Ok(json!({kx: x, ky: y}))
        }
        "log.read" => {
            let since = param(p, "since").and_then(Value::as_u64).unwrap_or(0);
            Ok(json!({"entries": core.log.since(since), "last_seq": core.log.last_seq()}))
        }
        "log.clear" => {
            core.log.clear();
            Ok(json!({"cleared": true}))
        }
        "history.undo" => Ok(json!({"undone": core.undo().map_err(from_editor)?})),
        "history.redo" => Ok(json!({"redone": core.redo().map_err(from_editor)?})),
        "history.list" => Ok(json!(core.history_steps())),
        "history.jump" => {
            let done = params
                .get("done")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| RpcError::invalid_params("`done` must be a non-negative integer"))?;
            let steps = core
                .jump_history(usize::try_from(done).unwrap_or(usize::MAX))
                .map_err(from_editor)?;
            let h = core.history_steps();
            Ok(json!({"steps": steps, "done": h.done.len(), "undone": h.undone.len()}))
        }
        "selection.get" => Ok(selection_json(core)),
        "selection.set" => {
            if param(p, "ids").is_some() {
                let ids = id_list(p, "ids")?;
                for &id in &ids {
                    require_entity(core.active_world(), id)?;
                }
                core.selection.set_many(ids);
            } else {
                let id = opt_id(p, "id")?;
                if let Some(id) = id {
                    require_entity(core.active_world(), id)?;
                }
                core.selection.set(id);
            }
            Ok(selection_json(core))
        }
        "entity.rename" => {
            let id = req_id(p, "id")?;
            let name = req_str(p, "name")?;
            require_entity(core.active_world(), id)?;
            core.rename_entity(id, name).map_err(from_editor)?;
            Ok(json!({"id": id.0, "name": core.active_world().name(id)}))
        }
        "entity.delete_many" => {
            let ids = id_list(p, "ids")?;
            for &id in &ids {
                require_entity(core.active_world(), id)?;
            }
            let removed = core.delete_entities(&ids).map_err(from_editor)?;
            Ok(json!({"removed": removed.iter().map(|r| r.0).collect::<Vec<_>>()}))
        }
        "entity.duplicate_many" => {
            let ids = id_list(p, "ids")?;
            for &id in &ids {
                require_entity(core.active_world(), id)?;
            }
            let copies = core.duplicate_entities(&ids).map_err(from_editor)?;
            Ok(json!({"ids": copies.iter().map(|r| r.0).collect::<Vec<_>>()}))
        }
        "asset.rename" => {
            let from = req_str(p, "from")?;
            let to = req_str(p, "to")?;
            let path = core.rename_asset(from, to).map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "asset.delete" => {
            let path = req_str(p, "path")?;
            let force = opt_bool(p, "force")?.unwrap_or(false);
            let usages = core.asset_usages(path).map_err(from_editor)?;
            if !usages.is_empty() && !force {
                let shown: Vec<String> = usages
                    .iter()
                    .take(5)
                    .map(|u| format!("{}:{}", u.file, u.line))
                    .collect();
                let more = if usages.len() > shown.len() {
                    ", …"
                } else {
                    ""
                };
                return Err(RpcError::app(format!(
                    "`{path}` is still used in {} place(s) ({}{more}); see asset.usages, \
                     or pass force: true to delete it anyway",
                    usages.len(),
                    shown.join(", ")
                )));
            }
            core.delete_asset(path).map_err(from_editor)?;
            Ok(json!({"deleted": path, "usages": usages}))
        }
        "asset.mkdir" => {
            let path = req_str(p, "path")?;
            Ok(json!({"path": core.create_folder(path).map_err(from_editor)?}))
        }
        "asset.dirs" => Ok(json!({"dirs": core.asset_dirs()})),
        "entity.move" => {
            let ids = id_list(p, "ids")?;
            for &id in &ids {
                require_entity(core.active_world(), id)?;
            }
            let parent = opt_id(p, "parent")?;
            if let Some(pid) = parent {
                require_entity(core.active_world(), pid)?;
            }
            let index = match param(p, "index") {
                None => None,
                Some(v) => Some(
                    v.as_u64()
                        .and_then(|i| usize::try_from(i).ok())
                        .ok_or_else(|| {
                            RpcError::invalid_params("`index` must be a non-negative integer")
                        })?,
                ),
            };
            core.move_entities(&ids, parent, index)
                .map_err(from_editor)?;
            Ok(json!({"moved": ids.len()}))
        }
        "entity.children" => {
            let world = core.active_world();
            let ids = match opt_id(p, "id")? {
                Some(id) => {
                    require_entity(world, id)?;
                    world.children_ordered(id)
                }
                None => world.roots_ordered(),
            };
            Ok(json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>()}))
        }
        "entity.copy" => {
            let ids = id_list(p, "ids")?;
            for &id in &ids {
                require_entity(core.active_world(), id)?;
            }
            Ok(json!({"text": core.copy_entities(&ids).map_err(from_editor)?}))
        }
        "entity.paste" => {
            let text = req_str(p, "text")?;
            let parent = opt_id(p, "parent")?;
            if let Some(pid) = parent {
                require_entity(core.active_world(), pid)?;
            }
            let ids = core.paste_entities(text, parent).map_err(from_editor)?;
            Ok(json!({"ids": ids.iter().map(|r| r.0).collect::<Vec<_>>()}))
        }
        "render.screenshot" => {
            let capture = capture
                .ok_or_else(|| RpcError::app("no GPU renderer available for screenshots"))?;
            let width = param(p, "width")
                .and_then(Value::as_u64)
                .unwrap_or(1280)
                .clamp(16, 8192) as u32;
            let height = param(p, "height")
                .and_then(Value::as_u64)
                .unwrap_or(720)
                .clamp(16, 8192) as u32;
            let camera = match opt_str(p, "camera")?.unwrap_or("game") {
                "game" => CameraChoice::Game,
                "editor" => CameraChoice::Editor,
                other => {
                    return Err(RpcError::invalid_params(format!(
                        "unknown camera `{other}`"
                    )));
                }
            };
            let view = match opt_str(p, "view")? {
                None => DebugView::Lit,
                Some(name) => DebugView::from_name(name).ok_or_else(|| {
                    RpcError::invalid_params(format!(
                        "unknown debug view `{name}` (see render.debug_views)"
                    ))
                })?,
            };
            let pixels = capture
                .capture_view(core, width, height, camera, view)
                .map_err(RpcError::app)?;
            let path = match opt_str(p, "path")? {
                Some(path) if std::path::Path::new(path).is_absolute() => PathBuf::from(path),
                Some(path) => core
                    .assets
                    .full_path(path)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?,
                None => core.project_dir.join(".ember").join("screenshot.png"),
            };
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| RpcError::app(e.to_string()))?;
            }
            write_png(&path, width, height, &pixels).map_err(RpcError::app)?;
            Ok(json!({"path": path.display().to_string(), "width": width, "height": height}))
        }
        "asset.preview_environment" => {
            if let Some(text) = opt_str(p, "environment")? {
                let env = crate::core::PreviewEnvironment::parse(text).map_err(from_editor)?;
                core.set_preview_environment(env).map_err(from_editor)?;
            }
            Ok(json!({"environment": core.preview_environment().as_str()}))
        }
        "asset.preview" => {
            let size = match param(p, "size") {
                None | Some(Value::Null) => 256,
                Some(v) => v
                    .as_u64()
                    .filter(|s| (16..=1024).contains(s))
                    .ok_or_else(|| RpcError::invalid_params("`size` must be 16-1024"))?
                    as u32,
            };
            let job = crate::asset_preview::PreviewJob::for_asset(core, req_str(p, "path")?, size)
                .map_err(from_editor)?;
            let capture =
                capture.ok_or_else(|| RpcError::app("no GPU renderer available for previews"))?;
            let out = opt_str(p, "out")?;
            if out.is_some_and(|o| !o.to_ascii_lowercase().ends_with(".png")) {
                return Err(RpcError::invalid_params("`out` must name a .png file"));
            }
            let pixels = capture.preview(core, &job).map_err(RpcError::app)?;
            let png = encode_png(job.size, job.size, &pixels).map_err(RpcError::app)?;
            let path = match out {
                // Project files go through the editor's checks (no hidden paths) and are
                // replaced atomically.
                Some(rel) if !std::path::Path::new(rel).is_absolute() => {
                    crate::core::write_project_file(&core.assets, rel, &png)
                        .map_err(from_editor)?;
                    core.assets
                        .full_path(rel)
                        .map_err(|e| RpcError::invalid_params(e.to_string()))?
                }
                other => {
                    let path = other.map_or_else(
                        || core.project_dir.join(".ember").join("preview.png"),
                        PathBuf::from,
                    );
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir).map_err(|e| RpcError::app(e.to_string()))?;
                    }
                    ember_runtime::core::fsutil::atomic_write(&path, &png)
                        .map_err(|e| RpcError::app(format!("{}: {e}", path.display())))?;
                    path
                }
            };
            Ok(json!({"path": path.display().to_string(), "width": job.size, "height": job.size}))
        }
        "render.stats" => {
            let capture =
                capture.ok_or_else(|| RpcError::app("no GPU renderer available for statistics"))?;
            let draws = param(p, "draws").and_then(Value::as_bool).unwrap_or(false);
            let stats = capture
                .frame_stats(draws)
                .ok_or_else(|| RpcError::app("this editor host has no renderer statistics"))?;
            Ok(frame_stats_json(&stats))
        }
        "render.exposure_meter" => {
            let capture =
                capture.ok_or_else(|| RpcError::app("no GPU renderer available to meter"))?;
            let camera = match param(p, "camera").and_then(Value::as_str) {
                None | Some("editor") => CameraChoice::Editor,
                Some("game") => CameraChoice::Game,
                Some(other) => {
                    return Err(RpcError::invalid_params(format!(
                        "camera must be \"game\" or \"editor\", not {other:?}"
                    )));
                }
            };
            let r = capture
                .exposure_reading(core, camera)
                .map_err(RpcError::app)?;
            let histogram: Vec<Value> = r
                .histogram
                .iter()
                .enumerate()
                .map(|(i, share)| {
                    json!({"ev100": ember_runtime::render::ExposureReading::bin_ev100(i), "share": share})
                })
                .collect();
            Ok(json!({
                "scene_ev100": r.scene_ev100,
                "camera_ev100": r.camera_ev100,
                "stops_over": r.stops_over(),
                "target_ev100": r.target_ev100,
                "histogram": histogram,
            }))
        }
        "profiler.start" => {
            let frames = param(p, "frames")
                .and_then(Value::as_u64)
                .unwrap_or(ember_runtime::core::profiler::MAX_FRAMES as u64);
            let deep = opt_bool(p, "deep")?.unwrap_or(false);
            ember_runtime::core::profiler::set_deep(deep);
            ember_runtime::core::profiler::start(frames.min(usize::MAX as u64) as usize);
            Ok(json!({"started": true, "deep": deep}))
        }
        "profiler.record" => {
            let on = opt_bool(p, "on")?.unwrap_or(true);
            let deep = opt_bool(p, "deep")?.unwrap_or(false);
            if let Some(t) = opt_str(p, "target")? {
                let target = crate::core::profiling::ProfileTarget::parse(t).ok_or_else(|| {
                    RpcError::invalid_params("`target` must be \"play_mode\" or \"editor\"")
                })?;
                core.profiler.set_target(target);
            }
            if on {
                core.profiler.start(deep);
            } else {
                core.profiler.stop();
            }
            Ok(profiler_status(core))
        }
        "profiler.status" => Ok(profiler_status(core)),
        "profiler.frames" => {
            let last = param(p, "last").and_then(Value::as_u64).unwrap_or(120);
            let frames = core.profiler.frames();
            let skip = frames
                .len()
                .saturating_sub(usize::try_from(last).unwrap_or(usize::MAX));
            let rows: Vec<Value> = frames
                .iter()
                .skip(skip)
                .map(|f| {
                    let b = crate::core::profiling::breakdown(f);
                    let categories: Map<String, Value> = b
                        .categories
                        .iter()
                        .map(|(c, ms)| {
                            (json!(c).as_str().unwrap_or_default().to_string(), json!(ms))
                        })
                        .collect();
                    let counters: Map<String, Value> = f
                        .counters
                        .iter()
                        .map(|(n, v)| ((*n).to_string(), json!(v)))
                        .collect();
                    json!({
                        "index": b.index,
                        "frame_ms": b.frame_ms,
                        "categories": categories,
                        "other_ms": b.other_ms,
                        "gpu_ms": b.gpu_ms,
                        "counters": counters,
                    })
                })
                .collect();
            Ok(json!(rows))
        }
        "profiler.frame" => {
            let frames = core.profiler.frames();
            let frame = match param(p, "index").filter(|v| !v.is_null()) {
                Some(v) => {
                    let index = v.as_u64().ok_or_else(|| {
                        RpcError::invalid_params("`index` must be a frame number")
                    })?;
                    core.profiler.frame(index).ok_or_else(|| {
                        RpcError::app(format!("frame {index} is not kept (see profiler.status)"))
                    })?
                }
                None => frames
                    .back()
                    .ok_or_else(|| RpcError::app("no frames recorded (profiler.record)"))?,
            };
            Ok(json!({
                "index": frame.index,
                "frame_ms": frame.dur_us / 1000.0,
                "gpu": frame.gpu.iter().map(|(n, ms)| json!({"name": n, "ms": ms})).collect::<Vec<_>>(),
                "counters": frame.counters.iter().map(|(n, v)| ((*n).to_string(), json!(v))).collect::<Map<_, _>>(),
                "tree": if param(p, "by_entity").and_then(Value::as_bool).unwrap_or(false) {
                    crate::core::profiling::frame_tree_by_entity(frame)
                } else {
                    crate::core::profiling::frame_tree(frame)
                },
            }))
        }
        "profiler.hotspots" => {
            let frames = core.profiler.frames();
            let n = param(p, "frames")
                .and_then(Value::as_u64)
                .map_or(frames.len(), |n| usize::try_from(n).unwrap_or(usize::MAX));
            let limit = param(p, "limit")
                .and_then(Value::as_u64)
                .map_or(30, |n| usize::try_from(n).unwrap_or(usize::MAX));
            let skip = frames.len().saturating_sub(n);
            let kept = frames.iter().skip(skip);
            Ok(json!(if param(p, "by_entity")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                crate::core::profiling::hot_spots_by_entity(kept, limit)
            } else {
                crate::core::profiling::hot_spots(kept, limit)
            }))
        }
        "profiler.export" => {
            core.profiler.update();
            let path = profile_path(core, p)?;
            let out = core.profiler.export(&path).map_err(RpcError::app)?;
            Ok(json!({
                "frames": core.profiler.frames().len(),
                "trace": out.trace.display().to_string(),
                "summary_path": out.summary.display().to_string(),
            }))
        }
        "profiler.stop" => {
            core.profiler.update();
            ember_runtime::core::profiler::set_deep(false);
            let mut capture = ember_runtime::core::profiler::stop()
                .ok_or_else(|| RpcError::app("no profile is running (profiler.start)"))?;
            let skip = param(p, "skip").and_then(Value::as_u64).unwrap_or(0);
            capture.skip_frames(skip.min(usize::MAX as u64) as usize);
            let path = profile_path(core, p)?;
            let out = ember_runtime::profiling::write_capture(&capture, &path)
                .map_err(|e| RpcError::app(e.to_string()))?;
            Ok(json!({
                "frames": capture.frames().len(),
                "trace": out.trace.display().to_string(),
                "summary_path": out.summary.display().to_string(),
                "summary": capture.summary(),
            }))
        }
        "render.debug_views" => Ok(json!({
            "views": DebugView::ALL.iter().map(|v| v.name()).collect::<Vec<_>>()
        })),
        "material.create" => {
            let material = param(p, "material").cloned();
            let overwrite = param(p, "overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let path = core
                .create_material(req_str(p, "path")?, material, overwrite)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "material.assign" => {
            let id = req_id(p, "id")?;
            let path = req_str(p, "path")?;
            if let Some(primitive) = p.get("primitive").filter(|v| !v.is_null()) {
                let primitive = primitive
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or_else(|| {
                        RpcError::invalid_params("`primitive` must be a non-negative integer")
                    })?;
                let slot = core
                    .assign_material_slot(id, primitive, path)
                    .map_err(from_editor)?;
                return Ok(json!({"path": path, "primitive": primitive, "slot": slot}));
            }
            let replaced = core.assign_material(id, path).map_err(from_editor)?;
            Ok(json!({"path": path, "replaced_slots": replaced}))
        }
        "material.read" => {
            let path = req_str(p, "path")?;
            let material = core.read_material(path).map_err(from_editor)?;
            let loaded = core.load_material(path).map_err(from_editor)?;
            Ok(json!({
                "path": path,
                "material": material,
                "resolved": loaded.material,
                "warning": loaded.warning,
            }))
        }
        "material.create_instance" => {
            let parent = req_str(p, "parent")?;
            let path = param(p, "path").and_then(Value::as_str);
            let path = core
                .create_material_instance(parent, path)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "material.parameters" => {
            let list = core
                .material_parameters(req_str(p, "path")?)
                .map_err(from_editor)?;
            let parameters: Vec<Value> = list
                .into_iter()
                .map(|(m, on)| {
                    json!({"field": m.field, "name": m.label(), "group": m.group_label(), "overridden": on})
                })
                .collect();
            Ok(json!({"parameters": parameters}))
        }
        "material.set_parameters" => {
            let path = req_str(p, "path")?;
            let list: Vec<ember_runtime::core::material_instance::MaterialParameter> =
                serde_json::from_value(param(p, "parameters").cloned().unwrap_or(Value::Null))
                    .map_err(|e| {
                        RpcError::invalid_params(format!(
                            "`parameters` must be [{{field, name?, group?}}]: {e}"
                        ))
                    })?;
            let stored = core
                .set_material_parameters(path, list)
                .map_err(from_editor)?;
            Ok(json!({"parameters": stored}))
        }
        "material.instance_for" => {
            let id = req_id(p, "id")?;
            let primitive = match param(p, "primitive") {
                None | Some(Value::Null) => None,
                Some(v) => Some(v.as_u64().map(|x| x as usize).ok_or_else(|| {
                    RpcError::invalid_params("`primitive` must be a non-negative integer")
                })?),
            };
            let path = core
                .make_material_instance_for(id, primitive)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "material.make_matte" => {
            let id = req_id(p, "id")?;
            let changed = core.make_materials_matte(id).map_err(from_editor)?;
            Ok(json!({"changed": changed}))
        }
        "material.reset_override" => {
            let path = req_str(p, "path")?;
            let field = req_str(p, "field")?;
            let material = core
                .reset_material_override(path, field)
                .map_err(from_editor)?;
            Ok(json!({"path": path, "material": material}))
        }
        "material.write" => {
            let path = req_str(p, "path")?;
            let patch = param(p, "material")
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("missing object parameter `material`"))?;
            let material = core.write_material(path, patch).map_err(from_editor)?;
            Ok(json!({"path": path, "material": material}))
        }
        "shader.presets" => Ok(json!({"presets": core.shader_presets()})),
        "shader.check" => {
            let check = core
                .check_shader(req_str(p, "shader")?)
                .map_err(from_editor)?;
            Ok(json!(check))
        }
        "shader.create" => {
            let preset = param(p, "preset").and_then(Value::as_str);
            let overwrite = param(p, "overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let path = match param(p, "path").and_then(Value::as_str) {
                Some(path) => path.to_string(),
                None => core.unused_shader_path(preset.unwrap_or("shader")),
            };
            let path = core
                .create_shader(&path, preset, overwrite)
                .map_err(from_editor)?;
            Ok(json!({"path": path}))
        }
        "material.extract_gltf" => {
            let overwrite = param(p, "overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let reuse = match param(p, "reuse") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(RpcError::invalid_params("`reuse` must be a boolean")),
            };
            let path = req_str(p, "path")?;
            let out_dir = opt_str(p, "out_dir")?;
            let only: Option<Vec<EntityId>> = match param(p, "assign") {
                None | Some(Value::Null) | Some(Value::Bool(false)) => {
                    let out = core
                        .extract_gltf_materials_with(path, out_dir, overwrite, reuse)
                        .map_err(from_editor)?;
                    return Ok(json!({
                        "materials": out.materials,
                        "textures": out.textures,
                        "reused": out.reused,
                        "assigned": [],
                    }));
                }
                Some(Value::Bool(true)) => None,
                Some(Value::Array(ids)) => Some(
                    ids.iter()
                        .map(|v| {
                            v.as_u64().map(EntityId).ok_or_else(|| {
                                RpcError::invalid_params("`assign` ids must be entity ids")
                            })
                        })
                        .collect::<Result<_, _>>()?,
                ),
                Some(_) => {
                    return Err(RpcError::invalid_params(
                        "`assign` must be true or a list of entity ids",
                    ));
                }
            };
            let (out, assigned) = core
                .extract_and_assign_materials_with(path, out_dir, overwrite, reuse, only.as_deref())
                .map_err(from_editor)?;
            Ok(json!({
                "materials": out.materials,
                "textures": out.textures,
                "reused": out.reused,
                "assigned": assigned.iter().map(|e| e.0).collect::<Vec<_>>(),
            }))
        }
        "material.effective" => {
            let id = req_id(p, "id")?;
            let list = core.effective_materials(id).map_err(from_editor)?;
            serde_json::to_value(&list).map_err(|e| RpcError::app(e.to_string()))
        }
        "asset.import" => {
            let files: Vec<PathBuf> = param(p, "files")
                .and_then(Value::as_array)
                .ok_or_else(|| RpcError::invalid_params("`files` must be an array of paths"))?
                .iter()
                .map(|v| {
                    v.as_str().map(PathBuf::from).ok_or_else(|| {
                        RpcError::invalid_params("`files` must be an array of paths")
                    })
                })
                .collect::<Result<_, _>>()?;
            let scale = match param(p, "scale") {
                None | Some(Value::Null) => 1.0,
                Some(v) => v
                    .as_f64()
                    .map(|x| x as f32)
                    .filter(|x| x.is_finite() && *x > 0.0)
                    .ok_or_else(|| RpcError::invalid_params("`scale` must be a positive number"))?,
            };
            let up_axis = parse_up_axis(opt_str(p, "up_axis")?)?.unwrap_or_default();
            let per_file = parse_import_overrides(param(p, "per_file"))?;
            let options = crate::core::ImportOptions {
                dest_dir: opt_str(p, "dir")?.map(str::to_string),
                scale,
                up_axis,
                extract_materials: param(p, "extract_materials")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                reuse_materials: param(p, "reuse_materials")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                folders: Vec::new(),
                per_file,
            };
            let report = core.import_files(&files, &options).map_err(from_editor)?;
            serde_json::to_value(&report).map_err(|e| RpcError::app(e.to_string()))
        }
        "model.import_settings" => {
            let s = core
                .model_import_settings(req_str(p, "path")?)
                .map_err(from_editor)?;
            serde_json::to_value(&s).map_err(|e| RpcError::app(e.to_string()))
        }
        "model.set_import_settings" => {
            let path = req_str(p, "path")?;
            let patch = param(p, "settings")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("`settings` must be an object"))?;
            // A broken settings file is replaced (with a console warning), not an error.
            let current = core
                .model_import_settings_for_edit(path)
                .map_err(from_editor)?;
            let mut value =
                serde_json::to_value(&current).map_err(|e| RpcError::app(e.to_string()))?;
            merge(&mut value, patch);
            let settings: crate::core::ModelImportSettings = serde_json::from_value(value)
                .map_err(|e| RpcError::invalid_params(format!("invalid settings: {e}")))?;
            let stored = core
                .set_model_import_settings(path, settings)
                .map_err(from_editor)?;
            serde_json::to_value(&stored).map_err(|e| RpcError::app(e.to_string()))
        }
        "model.retarget_report" => {
            let path = req_str(p, "path")?;
            let bone_map = match param(p, "bone_map") {
                None | Some(Value::Null) => Default::default(),
                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                    RpcError::invalid_params(format!("`bone_map` must map names to names: {e}"))
                })?,
            };
            let source = ember_runtime::core::import_settings::AnimationSource {
                model: req_str(p, "source")?.to_string(),
                clips: Vec::new(),
                bone_map,
            };
            let report = core.retarget_report(path, &source).map_err(from_editor)?;
            serde_json::to_value(&report).map_err(|e| RpcError::app(e.to_string()))
        }
        "model.dimensions" => {
            let path = req_str(p, "path")?;
            let dims = core.model_dimensions(path).map_err(from_editor)?;
            let settings = core.model_import_settings(path).unwrap_or_default();
            Ok(json!({
                "min": dims.min,
                "max": dims.max,
                "size": dims.size(&settings),
                "parts": dims.parts,
                "stacked": dims.stacked(),
                "suggestion": dims.suggestion(&settings),
            }))
        }
        "model.split" => {
            let path = req_str(p, "path")?;
            let dir = opt_str(p, "dir")?;
            let prefabs = core.split_model(path, dir).map_err(from_editor)?;
            Ok(json!({"prefabs": prefabs}))
        }
        "model.spread_parts" => {
            let id = req_id(p, "id")?;
            let moved = core.spread_model_parts(id).map_err(from_editor)?;
            Ok(json!({"moved": moved}))
        }
        "texture.import_settings" => {
            let path = req_str(p, "path")?;
            let settings = core.texture_import_settings(path).map_err(from_editor)?;
            let info = core.texture_info(path).map_err(from_editor)?;
            Ok(json!({"settings": settings, "info": info}))
        }
        "texture.set_import_settings" => {
            let path = req_str(p, "path")?;
            let patch = param(p, "settings")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("`settings` must be an object"))?;
            let current = core
                .texture_import_settings_for_edit(path)
                .map_err(from_editor)?;
            let mut value =
                serde_json::to_value(current).map_err(|e| RpcError::app(e.to_string()))?;
            merge(&mut value, patch);
            let settings: crate::core::TextureImportSettings = serde_json::from_value(value)
                .map_err(|e| RpcError::invalid_params(format!("invalid settings: {e}")))?;
            let stored = core
                .set_texture_import_settings(path, settings)
                .map_err(from_editor)?;
            let info = core.texture_info(path).map_err(from_editor)?;
            Ok(json!({"settings": stored, "info": info}))
        }
        "export.game" => {
            let out = PathBuf::from(req_str(p, "out_dir")?);
            let out = if out.is_absolute() {
                out
            } else {
                core.project_dir.join(out)
            };
            let target = match opt_str(p, "target")? {
                Some(t) => ExportTarget::from_name(t).ok_or_else(|| {
                    RpcError::invalid_params(format!(
                        "unknown target `{t}` (expected one of: {})",
                        ExportTarget::names().join(", ")
                    ))
                })?,
                None => {
                    ExportTarget::host().ok_or_else(|| RpcError::invalid_params("pass `target`"))?
                }
            };
            let player = match opt_str(p, "player")? {
                Some(p) => PathBuf::from(p),
                None => export_targets::find_player(target, None).ok_or_else(|| {
                    RpcError::app(format!(
                        "no {} player found; pass `player`. {}",
                        target.label(),
                        export_targets::missing_player_help(target)
                    ))
                })?,
            };
            let zip = opt_bool(p, "zip")?.unwrap_or(false);
            let native = opt_bool(p, "native_scripts")?.unwrap_or(true);
            let report = core
                .export(&out, &player, target, native)
                .map_err(from_editor)?;
            // A zip of an earlier export is brought up to date, asked or not.
            let zip = zip || EditorCore::existing_zip(&report, &out).is_some();
            let mut value =
                serde_json::to_value(&report).map_err(|e| RpcError::app(e.to_string()))?;
            if zip {
                // The game is exported either way: a failed zip is reported
                // next to the export, not instead of it.
                match core.zip_export(&report, &out) {
                    Ok(z) => {
                        value["zip"] =
                            serde_json::to_value(&z).map_err(|e| RpcError::app(e.to_string()))?;
                    }
                    Err(e) => value["zip_error"] = Value::String(e.to_string()),
                }
            }
            Ok(value)
        }
        "export.itch_set_key" => {
            let key = param(p, "key").and_then(Value::as_str);
            core.set_itch_key(key).map_err(from_editor)?;
            Ok(core.itch_status().to_json())
        }
        "export.itch_push" => {
            let target = req_str(p, "target")?;
            let target = ExportTarget::from_name(target).ok_or_else(|| {
                RpcError::invalid_params(format!("unknown export target `{target}`"))
            })?;
            let folder = PathBuf::from(req_str(p, "folder")?);
            let folder = if folder.is_absolute() {
                folder
            } else {
                core.project_dir.join(folder)
            };
            let job = core
                .start_itch_push(&folder, req_str(p, "project")?, target, None)
                .map_err(from_editor)?;
            Ok(job.to_json())
        }
        "export.itch_push_status" => Ok(core
            .itch_push
            .as_ref()
            .map_or(Value::Null, crate::core::itch::PushJob::to_json)),
        "export.itch_status" => {
            use crate::core::itch;
            let mut out = core.itch_status().to_json();
            let target = match param(p, "target").and_then(Value::as_str) {
                Some(t) => Some(ExportTarget::from_name(t).ok_or_else(|| {
                    RpcError::invalid_params(format!("unknown export target `{t}`"))
                })?),
                None => None,
            };
            if let Some(t) = target {
                out["channel"] = json!(itch::channel(t));
            }
            if let (Some(t), Some(project), Some(folder)) = (
                target,
                param(p, "project").and_then(Value::as_str),
                param(p, "folder").and_then(Value::as_str),
            ) {
                let project = itch::check_project(project).map_err(RpcError::invalid_params)?;
                let args = itch::push_args(
                    std::path::Path::new(folder),
                    &project,
                    itch::channel(t),
                    &core.manifest.version,
                );
                out["command"] = json!(
                    args.iter()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                );
            }
            Ok(out)
        }
        "export.targets" => {
            let mut players = std::collections::HashMap::new();
            if let Some(map) = param(p, "players") {
                let map = map
                    .as_object()
                    .ok_or_else(|| RpcError::invalid_params("`players` must be an object"))?;
                for (k, v) in map {
                    let target = ExportTarget::from_name(k)
                        .ok_or_else(|| RpcError::invalid_params(format!("unknown target `{k}`")))?;
                    let path = v.as_str().ok_or_else(|| {
                        RpcError::invalid_params(format!("`players.{k}` must be a path"))
                    })?;
                    players.insert(target, PathBuf::from(path));
                }
            }
            let toolchain = export_targets::Toolchain::cached();
            let all: Vec<_> = ExportTarget::ALL
                .into_iter()
                .map(|t| {
                    export_targets::target_status(
                        t,
                        players.get(&t).map(PathBuf::as_path),
                        ExportTarget::host(),
                        &toolchain,
                    )
                })
                .collect();
            serde_json::to_value(&all).map_err(|e| RpcError::app(e.to_string()))
        }
        "nav.bake" => {
            let reports = core
                .nav_bake(opt_agent_type(p)?, param(p, "settings"))
                .map_err(from_editor)?;
            let all = serde_json::to_value(&reports).map_err(|e| RpcError::app(e.to_string()))?;
            let mut first = all.get(0).cloned().unwrap_or_else(|| json!({}));
            if let Some(o) = first.as_object_mut() {
                o.insert("bakes".into(), all);
            }
            Ok(first)
        }
        "nav.info" => core.nav_info(opt_agent_type(p)?).map_err(from_editor),
        "nav.clear" => core.nav_clear(opt_agent_type(p)?).map_err(from_editor),
        "nav.fit_bounds" => {
            let fitted = core
                .nav_fit_bounds(opt_agent_type(p)?)
                .map_err(from_editor)?;
            Ok(Value::Array(
                fitted
                    .iter()
                    .map(|(id, b)| {
                        let t = core
                            .world
                            .get::<ember_runtime::core::NavMeshSurface>(*id)
                            .map(|s| s.agent_type);
                        json!({"surface": id.0, "agent_type": t, "bounds": [b.x, b.y, b.z]})
                    })
                    .collect(),
            ))
        }
        "nav.path" => {
            let from = vec3_param(p, "from")?
                .ok_or_else(|| RpcError::invalid_params("missing `from` ([x, y, z])"))?;
            let to = vec3_param(p, "to")?
                .ok_or_else(|| RpcError::invalid_params("missing `to` ([x, y, z])"))?;
            core.nav_path(from, to, opt_id(p, "agent")?, opt_agent_type(p)?)
                .map_err(from_editor)
        }
        "nav.debug" => {
            let limit = |name: &str, default: u64| {
                param(p, name)
                    .and_then(Value::as_u64)
                    .unwrap_or(default)
                    .min(1_000_000) as usize
            };
            let max_lines = limit("max_lines", 50_000);
            let max_tris = limit("max_triangles", 50_000);
            let geo = core
                .nav_debug_geometry_for(opt_agent_type(p)?)
                .unwrap_or_default();
            let lines: Vec<Value> = geo
                .lines
                .iter()
                .take(max_lines)
                .map(|(a, b, c)| json!([a.x, a.y, a.z, b.x, b.y, b.z, c.x, c.y, c.z, c.w]))
                .collect();
            let triangles: Vec<Value> = geo
                .triangles
                .iter()
                .take(max_tris)
                .map(|(t, c)| {
                    json!([
                        t[0].x, t[0].y, t[0].z, t[1].x, t[1].y, t[1].z, t[2].x, t[2].y, t[2].z,
                        c.x, c.y, c.z, c.w
                    ])
                })
                .collect();
            Ok(json!({
                "lines": lines,
                "triangles": triangles,
                "total_lines": geo.lines.len(),
                "total_triangles": geo.triangles.len(),
            }))
        }
        _ => super::prefs::dispatch(core, method, p, effects)
            .or_else(|| super::gameplay::dispatch(core, method, p))
            .or_else(|| super::debug::dispatch(core, method, p))
            .or_else(|| super::level::dispatch(core, method, p))
            .or_else(|| super::paths::dispatch(core, method, p))
            .or_else(|| super::paint::dispatch(core, method, p))
            .or_else(|| super::retarget::dispatch(core, method, p))
            .or_else(|| super::mesh::dispatch(core, method, p))
            .or_else(|| super::workflow::dispatch(core, method, p))
            .or_else(|| super::vfx::dispatch(core, method, p))
            .or_else(|| super::data_safety::dispatch(core, method, p))
            .or_else(|| super::data_assets::dispatch(core, method, p))
            .or_else(|| super::viewport::dispatch(core, method, p))
            .or_else(|| super::rendering::dispatch(core, method, p))
            .or_else(|| super::lighting::dispatch(core, method, p))
            .or_else(|| super::authoring::dispatch(core, method, p))
            .or_else(|| super::anim_graph::dispatch(core, method, p))
            .or_else(|| super::material_graph::dispatch(core, method, p))
            .or_else(|| super::sequence::dispatch(core, method, p))
            .or_else(|| super::behaviours::dispatch(core, method, p))
            .or_else(|| super::plugins::dispatch(core, method, p))
            .or_else(|| super::script_tests::dispatch(core, method, p))
            .or_else(|| super::multiplayer::dispatch(core, method, p))
            .unwrap_or_else(|| {
                Err(RpcError::new(
                    codes::METHOD_NOT_FOUND,
                    format!("unknown method `{method}` (see rpc.methods)"),
                ))
            }),
    }
}

/// An optional finite number parameter.
pub(super) fn finite_param(params: &Value, name: &str) -> Result<Option<f32>, RpcError> {
    match param(params, name) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .map(|f| f as f32)
            .filter(|f| f.is_finite())
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a finite number"))),
    }
}

/// The game view (`width`, `height`, `dpi`) a UI query is about.
fn ui_view(core: &EditorCore, params: &Value) -> Result<(glam::Vec2, f32), RpcError> {
    let default = core.ui_default_screen();
    let w = finite_param(params, "width")?.unwrap_or(default.x);
    let h = finite_param(params, "height")?.unwrap_or(default.y);
    if !(1.0..=16384.0).contains(&w) || !(1.0..=16384.0).contains(&h) {
        return Err(RpcError::invalid_params(
            "width and height must be in 1..=16384",
        ));
    }
    let dpi = finite_param(params, "dpi")?.unwrap_or_else(|| core.ui_default_dpi());
    if !(0.25..=8.0).contains(&dpi) {
        return Err(RpcError::invalid_params("dpi must be in 0.25..=8"));
    }
    Ok((glam::Vec2::new(w, h), dpi))
}

/// Every method of every table ([`METHODS`] and the subsystem tables
/// [`super::gameplay::METHODS`] and [`super::vfx::METHODS`]), in documentation order.
pub fn all_methods() -> impl Iterator<Item = &'static MethodDoc> {
    METHODS
        .iter()
        .chain(super::gameplay::METHODS)
        .chain(super::debug::METHODS)
        .chain(super::level::METHODS)
        .chain(super::paths::METHODS)
        .chain(super::mesh::METHODS)
        .chain(super::paint::METHODS)
        .chain(super::retarget::METHODS)
        .chain(super::workflow::METHODS)
        .chain(super::vfx::METHODS)
        .chain(super::data_safety::METHODS)
        .chain(super::data_assets::METHODS)
        .chain(super::viewport::METHODS)
        .chain(super::rendering::METHODS)
        .chain(super::lighting::METHODS)
        .chain(super::authoring::METHODS)
        .chain(super::anim_graph::METHODS)
        .chain(super::material_graph::METHODS)
        .chain(super::sequence::METHODS)
        .chain(super::behaviours::METHODS)
        .chain(super::prefs::METHODS)
        .chain(super::plugins::METHODS)
        .chain(super::script_tests::METHODS)
        .chain(super::multiplayer::METHODS)
}

fn play_state(core: &EditorCore) -> Value {
    match &core.play {
        Some(play) => {
            let errors = play.sim.scripts().errors();
            json!({
                "playing": true,
                "paused": play.paused,
                "frame": play.sim.state.time.frame,
                "elapsed": play.sim.state.time.elapsed,
                "entities": play.sim.state.world.len(),
                "quit_requested": play.sim.state.quit_requested,
                "debug_paused": play.sim.is_debug_paused(),
                "errors": errors.count,
                "latest_error": errors.latest.as_ref().map(|e| json!({
                    "entity": e.entity.0,
                    "path": e.path,
                    "line": e.line,
                    "col": e.col,
                    "message": e.message,
                    "hook": e.hook,
                    "frame": e.frame,
                })),
            })
        }
        None => json!({"playing": false}),
    }
}

fn merge(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(t), Value::Object(p)) => {
            for (k, v) in p {
                merge(t.entry(k).or_insert(Value::Null), v);
            }
        }
        (t, p) => *t = p,
    }
}

/// Encodes RGBA8 pixels as a PNG file in memory.
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| "pixel buffer size does not match dimensions".to_string())?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// Writes RGBA8 pixels as a PNG.
pub fn write_png(
    path: &std::path::Path,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(), String> {
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| "pixel buffer size does not match dimensions".to_string())?;
    img.save_with_format(path, image::ImageFormat::Png)
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decoding() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("aGVsbG8").unwrap(), b"hello");
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("AAEC/w==").unwrap(), vec![0, 1, 2, 255]);
        assert!(decode_base64("a*b").is_err());
    }

    #[test]
    fn method_table_is_unique_and_documented() {
        let mut names: Vec<&str> = all_methods().map(|m| m.name).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n, "duplicate method names");
        for m in all_methods() {
            assert!(!m.doc.is_empty(), "{} undocumented", m.name);
        }
    }

    #[test]
    fn docs_list_every_method() {
        let docs = include_str!("../../../../docs/rpc.md");
        for m in all_methods() {
            assert!(
                docs.contains(&format!("`{}`", m.name)),
                "docs/rpc.md is missing {}",
                m.name
            );
        }
    }

    /// An old client's linear `exposure` alone means that multiplier; next to
    /// `exposure_ev` it is ignored (never added on top).
    #[test]
    fn legacy_exposure_patches_convert_or_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let mut set = |core: &mut EditorCore, env: Value| {
            dispatch(
                core,
                None,
                "scene.set_settings",
                &json!({"patch": {"environment": env}}),
                &mut fx,
            )
            .unwrap()
        };
        set(&mut core, json!({"exposure_ev": 3.0}));
        let r = set(&mut core, json!({"exposure": 4.0}));
        assert_eq!(r["environment"]["exposure_ev"], json!(2.0));
        assert!(r["environment"].get("exposure").is_none());
        let r = set(&mut core, json!({"exposure_ev": 1.0, "exposure": 4.0}));
        assert_eq!(r["environment"]["exposure_ev"], json!(1.0));
        assert_eq!(core.settings.environment.exposure_ev, 1.0);
        let r = set(&mut core, json!({"bloom": {"enabled": false}}));
        assert_eq!(r["environment"]["exposure_ev"], json!(1.0), "kept");
    }

    #[test]
    fn itch_uploads_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        assert_eq!(
            rpc(&mut core, "export.itch_push_status", json!({})).unwrap(),
            Value::Null,
            "no upload yet"
        );
        // A pasted key is saved in the project and counts as butler's login.
        let r = rpc(&mut core, "export.itch_set_key", json!({"key": "abc123"})).unwrap();
        assert_eq!(r["project_key"], true);
        assert_eq!(r["logged_in"], true);
        assert!(r.get("key").is_none(), "the key is never sent back");
        assert!(rpc(&mut core, "export.itch_set_key", json!({"key": "a b"})).is_err());
        let r = rpc(&mut core, "export.itch_set_key", json!({})).unwrap();
        assert_eq!(r["project_key"], false, "forgotten");
        // Bad requests fail before butler is looked for.
        std::fs::create_dir_all(dir.path().join("build/linux")).unwrap();
        for params in [
            json!({"folder": "build/linux", "project": "not a project", "target": "linux"}),
            json!({"folder": "build/nope", "project": "me/game", "target": "linux"}),
            json!({"folder": "build/linux", "project": "me/game", "target": "amiga"}),
        ] {
            assert!(
                rpc(&mut core, "export.itch_push", params.clone()).is_err(),
                "{params}"
            );
        }
    }

    #[test]
    fn texture_and_model_import_settings_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let png = encode_png(640, 320, &vec![128; 640 * 320 * 4]).unwrap();
        core.write_asset_bytes("art/wall_normal.png", &png).unwrap();
        let r = rpc(
            &mut core,
            "texture.import_settings",
            json!({"path": "art/wall_normal.png"}),
        )
        .unwrap();
        assert_eq!(
            r["settings"],
            json!({"color_space": "Auto", "max_size": null, "mipmaps": true, "compression": "Auto"})
        );
        assert_eq!(r["info"]["width"], json!(640));
        // Compressed by default: 1 byte per texel with mips (640 x 320: 267 KiB).
        assert_eq!(r["info"]["compressed"], json!(true));
        assert_eq!(r["info"]["gpu_bytes"], json!(273_200));
        assert_eq!(r["info"]["format"], json!("PNG"));
        assert_eq!(r["info"]["data_map"], json!("normal map"));
        assert_eq!(
            r["info"]["srgb_as_color"],
            json!(false),
            "auto: a normal map"
        );
        let r = rpc(
            &mut core,
            "texture.set_import_settings",
            json!({"path": "art/wall_normal.png", "settings": {"max_size": 300, "color_space": "Srgb"}}),
        )
        .unwrap();
        assert_eq!(
            r["settings"]["max_size"],
            json!(256),
            "snapped to a power of two"
        );
        assert_eq!(r["info"]["loaded_width"], json!(256));
        assert_eq!(r["info"]["loaded_height"], json!(128));
        assert_eq!(r["info"]["srgb_as_data"], json!(true));
        let r = rpc(
            &mut core,
            "texture.set_import_settings",
            json!({"path": "art/wall_normal.png", "settings": {"compression": "Off"}}),
        )
        .unwrap();
        assert_eq!(r["settings"]["compression"], json!("Off"));
        assert_eq!(r["info"]["compressed"], json!(false));
        assert_eq!(r["info"]["gpu_bytes"], json!(174_764), "RGBA8 with mips");
        assert!(
            rpc(
                &mut core,
                "texture.set_import_settings",
                json!({"path": "art/wall_normal.png", "settings": {"compression": "Bc9"}}),
            )
            .is_err()
        );
        assert!(
            core.assets
                .full_path("art/wall_normal.png.import.ron")
                .unwrap()
                .is_file()
        );
        // Back to the defaults: the file goes away.
        rpc(
            &mut core,
            "texture.set_import_settings",
            json!({"path": "art/wall_normal.png", "settings": {"max_size": null, "color_space": "Auto", "compression": "Auto"}}),
        )
        .unwrap();
        assert!(
            !core
                .assets
                .full_path("art/wall_normal.png.import.ron")
                .unwrap()
                .exists()
        );
        for bad in [
            json!({"path": "art/wall_normal.png", "settings": {"color_space": "CMYK"}}),
            json!({"path": "art/wall_normal.png", "settings": 3}),
            json!({"path": "art/missing.png", "settings": {}}),
            json!({"path": "scripts/x.spk", "settings": {}}),
            json!({"path": "../outside.png", "settings": {}}),
        ] {
            assert!(rpc(&mut core, "texture.set_import_settings", bad).is_err());
        }

        // Model geometry and placement options.
        let glb = ember_runtime::renderer::samples::lod_rock_glb().unwrap();
        core.write_asset_bytes("art/rock.glb", &glb).unwrap();
        let crate_glb = ember_runtime::renderer::samples::crate_glb().unwrap();
        core.write_asset_bytes("art/crate.glb", &crate_glb).unwrap();
        let s = rpc(
            &mut core,
            "model.set_import_settings",
            json!({"path": "art/crate.glb", "settings": {
                "collision": "Box", "normals": "Smooth", "smoothing_angle": 500.0,
                "tangents": "Generate", "optimize": true, "lod_count": 9, "lod_reduction": 0.0
            }}),
        )
        .unwrap();
        assert_eq!(s["smoothing_angle"], json!(180.0));
        let t = rpc(
            &mut core,
            "model.set_import_settings",
            json!({"path": "art/crate.glb", "settings": {"texture_max_size": 100, "texture_compression": "Off"}}),
        )
        .unwrap();
        assert_eq!(
            t["texture_max_size"],
            json!(64),
            "snapped down to a power of two"
        );
        assert_eq!(t["texture_compression"], json!("Off"));
        assert_eq!(s["lod_count"], json!(4));
        assert!((s["lod_reduction"].as_f64().unwrap() - 0.1).abs() < 1e-6);
        assert!(
            rpc(
                &mut core,
                "model.set_import_settings",
                json!({"path": "art/crate.glb", "settings": {"normals": "Wavy"}}),
            )
            .is_err()
        );
        rpc(
            &mut core,
            "model.set_import_settings",
            json!({"path": "art/crate.glb", "settings": {"lod_count": 2, "lod_reduction": 0.5}}),
        )
        .unwrap();
        let root = rpc(&mut core, "model.import", json!({"path": "art/crate.glb"})).unwrap();
        let root = EntityId(root["id"].as_u64().unwrap());
        let mut ids = vec![root];
        ids.extend(core.world.descendants(root));
        let with_box: Vec<_> = ids
            .iter()
            .filter(|id| core.world.has::<ember_runtime::core::Collider>(**id))
            .collect();
        assert!(!with_box.is_empty(), "box colliders were generated");
        // Generated levels became a Lod on the mesh entity.
        assert!(
            ids.iter()
                .any(|id| core.world.has::<ember_runtime::core::Lod>(*id)),
            "generated levels of detail are grouped"
        );
        rpc(
            &mut core,
            "model.set_import_settings",
            json!({"path": "art/rock.glb", "settings": {"collision": "ConvexHull"}}),
        )
        .unwrap();
        let rock = rpc(&mut core, "model.import", json!({"path": "art/rock.glb"})).unwrap();
        let rock = EntityId(rock["id"].as_u64().unwrap());
        let mut ids = vec![rock];
        ids.extend(core.world.descendants(rock));
        let hulls = ids
            .iter()
            .filter(|id| {
                core.world
                    .has::<ember_runtime::core::physics::MeshCollider>(**id)
            })
            .count();
        // One hull for the rock's LOD group, not one per level.
        assert_eq!(hulls, 1);
    }

    /// Importing a model that carries glTF physics (`OMI_physics_body` / `OMI_physics_shape`)
    /// gives its nodes their bodies, colliders and triggers, as one undo step; the import
    /// settings' generated colliders do not replace them.
    /// A model borrows another's animations over RPC: the bone report, the settings, the
    /// placed model's animator and its clip list (with where each clip comes from).
    #[test]
    fn models_borrow_animations_over_rpc() {
        use ember_runtime::renderer::samples::{BipedStyle, biped_glb};
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        core.write_asset_bytes(
            "chars/mannequin.glb",
            &biped_glb(BipedStyle::Mannequin).unwrap(),
        )
        .unwrap();
        core.write_asset_bytes("chars/hero.glb", &biped_glb(BipedStyle::Hero).unwrap())
            .unwrap();
        let report = rpc(
            &mut core,
            "model.retarget_report",
            json!({"path": "chars/hero.glb", "source": "chars/mannequin.glb"}),
        )
        .unwrap();
        let bones = report["bones"].as_array().unwrap();
        assert!(bones.contains(&json!(["thigh_l", "mixamorig:LeftUpLeg"])));
        assert!(
            bones.contains(&json!(["spine_01", null])),
            "spine ≠ spine_01"
        );
        assert_eq!(report["clips"], json!(["Walk", "Wave"]));
        // The map fills the gap.
        let report = rpc(
            &mut core,
            "model.retarget_report",
            json!({"path": "chars/hero.glb", "source": "chars/mannequin.glb",
                   "bone_map": {"spine_01": "mixamorig:Spine"}}),
        )
        .unwrap();
        assert!(
            report["bones"]
                .as_array()
                .unwrap()
                .contains(&json!(["spine_01", "mixamorig:Spine"]))
        );
        for bad in [
            json!({"path": "chars/hero.glb", "source": "chars/missing.glb"}),
            json!({"path": "chars/hero.glb", "source": "../x.glb"}),
            json!({"path": "chars/hero.glb", "source": "chars/hero.glb"}),
            json!({"path": "chars/hero.glb", "source": "chars/mannequin.glb", "bone_map": [1]}),
        ] {
            assert!(
                rpc(&mut core, "model.retarget_report", bad.clone()).is_err(),
                "{bad}"
            );
        }

        let s = rpc(
            &mut core,
            "model.set_import_settings",
            json!({"path": "chars/hero.glb", "settings": {"animation_sources": [
                {"model": "chars/mannequin.glb", "bone_map": {"spine_01": "mixamorig:Spine"}}
            ]}}),
        )
        .unwrap();
        assert_eq!(
            s["animation_sources"][0]["model"],
            json!("chars/mannequin.glb")
        );
        let got = rpc(
            &mut core,
            "model.import_settings",
            json!({"path": "chars/hero.glb"}),
        )
        .unwrap();
        assert_eq!(got["animation_sources"], s["animation_sources"]);
        // Placed, the hero gets an animator whose clips include the borrowed Walk.
        let root = rpc(&mut core, "model.import", json!({"path": "chars/hero.glb"})).unwrap();
        let root = EntityId(root["id"].as_u64().unwrap());
        let clips = core.animation_clips(root).unwrap();
        let clips = clips["clips"].as_array().unwrap();
        let from = |name: &str| {
            clips
                .iter()
                .find(|c| c["name"] == json!(name))
                .map(|c| c["from"].clone())
        };
        assert_eq!(from("Walk"), Some(json!("chars/mannequin.glb")));
        assert_eq!(from("Wave"), Some(Value::Null), "the hero's own Wave stays");
    }

    #[test]
    fn model_import_creates_gltf_physics() {
        use ember_runtime::core::{BodyType, Collider, MeshColliderShape, RigidBody};
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let glb = ember_runtime::renderer::samples::physics_yard_glb().unwrap();
        core.write_asset_bytes("art/yard.glb", &glb).unwrap();
        dispatch(
            &mut core,
            None,
            "model.set_import_settings",
            &json!({"path": "art/yard.glb", "settings": {"collision": "Box"}}),
            &mut fx,
        )
        .unwrap();
        let before = core.world.entities().len();
        let root = dispatch(
            &mut core,
            None,
            "model.import",
            &json!({"path": "art/yard.glb"}),
            &mut fx,
        )
        .unwrap();
        let root = EntityId(root["id"].as_u64().unwrap());
        let find = |core: &EditorCore, name: &str| {
            core.world
                .descendants(root)
                .into_iter()
                .find(|&e| core.world.name(e) == name)
                .unwrap()
        };
        let crate_ = find(&core, "Crate");
        assert_eq!(
            core.world.get::<RigidBody>(crate_).unwrap().body_type,
            BodyType::Dynamic
        );
        let ground = find(&core, "GroundCollider");
        assert!(matches!(
            core.world
                .get::<ember_runtime::core::MeshCollider>(ground)
                .unwrap()
                .shape,
            MeshColliderShape::GltfMesh {
                mesh: 1,
                convex: false,
                ..
            }
        ));
        assert!(
            core.world
                .get::<Collider>(find(&core, "Zone"))
                .unwrap()
                .is_sensor
        );
        // The drawn ground still gets its generated box (it has no glTF collider).
        assert!(core.world.has::<Collider>(find(&core, "GroundVisual")));
        // One undo removes everything.
        core.undo().unwrap();
        assert_eq!(core.world.entities().len(), before);
    }

    /// Scenes and prefabs that are not open get their instances' `Lod` rewritten on disk
    /// too (tuning kept), files without the model are not touched, and the open scene is
    /// left to the editor (its in-memory instances are updated as an undo step).
    #[test]
    fn model_settings_rewrite_lods_in_closed_scenes_and_prefabs() {
        use ember_runtime::core::assets::AssetSource;
        use ember_runtime::core::scene::{Prefab, SceneFile, SceneSettings};
        use ember_runtime::core::{Lod, World};
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let crate_glb = ember_runtime::renderer::samples::crate_glb().unwrap();
        core.write_asset_bytes("art/crate.glb", &crate_glb).unwrap();
        let lods = |n: u32| json!({"path": "art/crate.glb", "settings": {"lod_count": n}});
        rpc(&mut core, "model.set_import_settings", lods(3)).unwrap();
        // Another scene and a prefab with an instance each (tuned), plus an unrelated scene.
        let layout =
            ember_runtime::render::load_model_nodes(core.assets.as_ref(), "art/crate.glb").unwrap();
        let mut world = World::new();
        let root =
            ember_runtime::render::instantiate_model(&mut world, &layout, "art/crate.glb", "Crate");
        let mesh_entity = world
            .descendants(root)
            .into_iter()
            .find(|id| world.has::<Lod>(*id))
            .expect("a Lod");
        let mut tuned = world.get::<Lod>(mesh_entity).as_deref().cloned().unwrap();
        assert_eq!(tuned.levels.len(), 3);
        tuned.levels[0].screen_size = 0.42;
        tuned.cull_distance = 80.0;
        world.insert(mesh_entity, tuned).unwrap();
        let scene = SceneFile::from_world(&world, "Other", SceneSettings::default());
        core.write_asset_text("scenes/other.scene.ron", &scene.to_ron().unwrap())
            .unwrap();
        let prefab = Prefab::from_world(&world, root).unwrap();
        core.write_asset_text("prefabs/crate.prefab.ron", &prefab.to_ron().unwrap())
            .unwrap();
        let unrelated = SceneFile::from_world(&World::new(), "Empty", SceneSettings::default())
            .to_ron()
            .unwrap();
        core.write_asset_text("scenes/empty.scene.ron", &unrelated)
            .unwrap();
        let open_scene = core.scene_path.clone();
        let open_before = std::fs::read(dir.path().join(&open_scene)).unwrap();

        rpc(&mut core, "model.set_import_settings", lods(1)).unwrap();
        let lod_in = |text: &str, prefab: bool| -> Lod {
            let records = if prefab {
                Prefab::from_ron(text).unwrap().entities
            } else {
                SceneFile::from_ron(text).unwrap().entities
            };
            records
                .into_iter()
                .find(|r| r.id == mesh_entity)
                .and_then(|r| r.lod)
                .expect("still a Lod")
        };
        for (file, prefab) in [
            ("scenes/other.scene.ron", false),
            ("prefabs/crate.prefab.ron", true),
        ] {
            let text = core.assets.read_string(file).unwrap();
            let lod = lod_in(&text, prefab);
            assert_eq!(lod.levels.len(), 1, "{file}");
            assert_eq!(lod.levels[0].screen_size, 0.42, "{file}: tuning kept");
            assert_eq!(lod.cull_distance, 80.0, "{file}");
        }
        assert_eq!(
            core.assets.read_string("scenes/empty.scene.ron").unwrap(),
            unrelated
        );
        assert_eq!(
            std::fs::read(dir.path().join(&open_scene)).unwrap(),
            open_before,
            "the open scene is saved by the user, not rewritten"
        );
        // Nothing left to change: no file is written again.
        assert!(core.sync_model_lods_in_files("art/crate.glb").is_empty());
        // Removing the levels removes the component.
        rpc(&mut core, "model.set_import_settings", lods(0)).unwrap();
        let text = core.assets.read_string("scenes/other.scene.ron").unwrap();
        let record = SceneFile::from_ron(&text)
            .unwrap()
            .entities
            .into_iter()
            .find(|r| r.id == mesh_entity)
            .unwrap();
        assert!(record.lod.is_none());
        assert!(record.mesh_renderer.is_some());
    }

    /// Changing a model's level count rewrites the `Lod` of its placed instances (keeping
    /// their tuning, as one undo step), and broken settings files are replaced instead of
    /// blocking the change.
    #[test]
    fn model_settings_rewrite_placed_lods_and_repair_broken_files() {
        use ember_runtime::core::{Lod, LodLevel, MeshRenderer, MeshSource};
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let crate_glb = ember_runtime::renderer::samples::crate_glb().unwrap();
        core.write_asset_bytes("art/crate.glb", &crate_glb).unwrap();
        let lods = |n: u32| json!({"path": "art/crate.glb", "settings": {"lod_count": n}});
        rpc(&mut core, "model.set_import_settings", lods(3)).unwrap();
        let root = rpc(&mut core, "model.import", json!({"path": "art/crate.glb"})).unwrap();
        let root = EntityId(root["id"].as_u64().unwrap());
        let mesh_entity = core
            .world
            .descendants(root)
            .into_iter()
            .find(|id| core.world.has::<Lod>(*id))
            .expect("a Lod");
        let lod = |core: &EditorCore| core.world.get::<Lod>(mesh_entity).as_deref().cloned();
        let placed = lod(&core).unwrap();
        assert_eq!(placed.levels.len(), 3);
        // Tune the instance.
        let mut tuned = placed.clone();
        tuned.levels[0].screen_size = 0.42;
        tuned.cull_distance = 80.0;
        core.world.insert(mesh_entity, tuned).unwrap();

        rpc(&mut core, "model.set_import_settings", lods(1)).unwrap();
        let fewer = lod(&core).unwrap();
        assert_eq!(fewer.levels.len(), 1);
        assert_eq!(
            fewer.levels[0].mesh, placed.levels[0].mesh,
            "LOD1 kept its node"
        );
        assert_eq!(fewer.levels[0].screen_size, 0.42, "tuning kept");
        assert_eq!(fewer.cull_distance, 80.0);
        core.undo().unwrap();
        assert_eq!(lod(&core).unwrap().levels.len(), 3, "one undo step");
        core.redo().unwrap();

        rpc(&mut core, "model.set_import_settings", lods(2)).unwrap();
        let more = lod(&core).unwrap();
        assert_eq!(more.levels.len(), 2);
        assert_eq!(
            more.levels[1].mesh, placed.levels[1].mesh,
            "same nodes as placed"
        );
        rpc(&mut core, "model.set_import_settings", lods(0)).unwrap();
        assert!(lod(&core).is_none(), "levels gone");

        // A hand-made Lod that lists other meshes is left alone.
        let manual = Lod {
            levels: vec![LodLevel {
                mesh: MeshSource::default(),
                screen_size: 0.3,
            }],
            ..Lod::default()
        };
        core.world.insert(mesh_entity, manual.clone()).unwrap();
        rpc(&mut core, "model.set_import_settings", lods(2)).unwrap();
        assert_eq!(lod(&core), Some(manual));
        assert!(core.world.has::<MeshRenderer>(mesh_entity));

        // Broken settings files are replaced with the defaults plus the change.
        std::fs::write(dir.path().join("art/crate.glb.import.ron"), "((((").unwrap();
        assert!(
            rpc(
                &mut core,
                "model.import_settings",
                json!({"path": "art/crate.glb"})
            )
            .is_err()
        );
        let repaired = rpc(
            &mut core,
            "model.set_import_settings",
            json!({"path": "art/crate.glb", "settings": {"optimize": true}}),
        )
        .unwrap();
        assert_eq!(repaired["optimize"], json!(true));
        assert_eq!(
            repaired["lod_count"],
            json!(0),
            "defaults, not the broken file"
        );
        let warned = |core: &EditorCore, needle: &str| {
            core.log
                .entries()
                .any(|e| e.message.contains(needle) && e.message.contains("default settings"))
        };
        assert!(warned(&core, "crate.glb.import.ron"));
        rpc(
            &mut core,
            "model.import_settings",
            json!({"path": "art/crate.glb"}),
        )
        .unwrap();

        let png = encode_png(64, 64, &vec![128; 64 * 64 * 4]).unwrap();
        core.write_asset_bytes("art/wall.png", &png).unwrap();
        std::fs::write(dir.path().join("art/wall.png.import.ron"), "not ron").unwrap();
        let r = rpc(
            &mut core,
            "texture.set_import_settings",
            json!({"path": "art/wall.png", "settings": {"max_size": 32}}),
        )
        .unwrap();
        assert_eq!(r["settings"]["max_size"], json!(32));
        assert_eq!(r["info"]["loaded_width"], json!(32));
        assert!(warned(&core, "wall.png.import.ron"));
        // Invalid paths are still errors.
        assert!(
            rpc(
                &mut core,
                "texture.set_import_settings",
                json!({"path": "scripts/x.spk", "settings": {}}),
            )
            .is_err()
        );
    }

    #[test]
    fn import_extract_and_effective_materials_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/sandbox/assets/models/textured_crate.glb");
        let report = rpc(
            &mut core,
            "asset.import",
            json!({"files": [src.to_str().unwrap()], "dir": "art", "scale": 2.0, "up_axis": "Z"}),
        )
        .unwrap();
        assert_eq!(report["imported"], json!(["art/textured_crate.glb"]));
        let settings = rpc(
            &mut core,
            "model.import_settings",
            json!({"path": "art/textured_crate.glb"}),
        )
        .unwrap();
        assert_eq!(settings["scale"], json!(2.0));
        assert_eq!(settings["up_axis"], json!("Z"));
        let changed = rpc(
            &mut core,
            "model.set_import_settings",
            json!({"path": "art/textured_crate.glb", "settings": {"scale": 0.5}}),
        )
        .unwrap();
        assert_eq!(changed["scale"], json!(0.5));
        assert_eq!(changed["up_axis"], json!("Z"), "unchanged fields kept");
        assert!(
            rpc(
                &mut core,
                "model.set_import_settings",
                json!({"path": "art/textured_crate.glb", "settings": {"up_axis": "W"}}),
            )
            .is_err()
        );
        assert!(rpc(&mut core, "asset.import", json!({"files": "x"})).is_err());
        // A batch with one file's own settings.
        let s = src.to_str().unwrap();
        let report = rpc(
            &mut core,
            "asset.import",
            json!({"files": [s], "dir": "batch", "per_file": {s: {"scale": 0.01, "up_axis": "z"}}}),
        )
        .unwrap();
        let settings = rpc(
            &mut core,
            "model.import_settings",
            json!({"path": report["imported"][0]}),
        )
        .unwrap();
        assert_eq!(settings["scale"], json!(0.01f32));
        assert_eq!(settings["up_axis"], json!("Z"));
        for bad in [
            json!([1]),
            json!({s: {"scale": 0}}),
            json!({s: {"up_axis": "W"}}),
        ] {
            assert!(
                rpc(
                    &mut core,
                    "asset.import",
                    json!({"files": [s], "per_file": bad})
                )
                .is_err()
            );
        }
        assert!(
            rpc(
                &mut core,
                "asset.import",
                json!({"files": [src.to_str().unwrap()], "scale": -1})
            )
            .is_err()
        );
        assert!(
            rpc(
                &mut core,
                "asset.import",
                json!({"files": [src.to_str().unwrap()], "up_axis": "X"})
            )
            .is_err()
        );

        // Extracting the same model's materials again reuses them (by name, or
        // as identical copies), unless `reuse_materials` is false.
        let first = rpc(
            &mut core,
            "asset.import",
            json!({"files": [s], "dir": "kit_a", "extract_materials": true}),
        )
        .unwrap();
        assert!(!first["materials"].as_array().unwrap().is_empty());
        let again = rpc(
            &mut core,
            "asset.import",
            json!({"files": [s], "dir": "kit_b", "extract_materials": true}),
        )
        .unwrap();
        assert_eq!(again["materials"], json!([]));
        assert_eq!(again["reused_materials"], first["materials"]);
        let copies = rpc(
            &mut core,
            "asset.import",
            json!({"files": [s], "dir": "kit_c", "extract_materials": true, "reuse_materials": false}),
        )
        .unwrap();
        assert_eq!(copies["reused_materials"], json!([]));
        assert_eq!(
            copies["materials"].as_array().unwrap().len(),
            first["materials"].as_array().unwrap().len()
        );
        // material.extract_gltf takes the same choice as `reuse`.
        let model = copies["imported"][0].as_str().unwrap().to_string();
        let shared = rpc(
            &mut core,
            "material.extract_gltf",
            json!({"path": model, "out_dir": "kit_d", "reuse": true}),
        )
        .unwrap();
        assert_eq!(shared["reused"], shared["materials"]);
        assert!(!shared["reused"].as_array().unwrap().is_empty());
        assert!(
            shared["materials"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| !m.as_str().unwrap().starts_with("kit_d/")),
            "no new copies: {shared}"
        );
        let own = rpc(
            &mut core,
            "material.extract_gltf",
            json!({"path": model, "out_dir": "kit_e"}),
        )
        .unwrap();
        assert_eq!(own["reused"], json!([]));
        assert!(
            own["materials"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m.as_str().unwrap().starts_with("kit_e/"))
        );
        assert!(
            rpc(
                &mut core,
                "material.extract_gltf",
                json!({"path": model, "reuse": "yes"}),
            )
            .is_err()
        );

        // Place it: the import scale is part of the model, the root keeps a scale of 1.
        let root = rpc(
            &mut core,
            "model.import",
            json!({"path": "art/textured_crate.glb"}),
        )
        .unwrap();
        let root = EntityId(root["id"].as_u64().unwrap());
        let t = *core
            .world
            .get::<ember_runtime::core::Transform>(root)
            .unwrap();
        assert!((t.scale - glam::Vec3::ONE).length() < 1e-6, "{t:?}");
        let dims = rpc(
            &mut core,
            "model.dimensions",
            json!({"path": "art/textured_crate.glb"}),
        )
        .unwrap();
        // Z up at half size: the file's height (Y) becomes the depth.
        let file_height = dims["max"][1].as_f64().unwrap() - dims["min"][1].as_f64().unwrap();
        assert!(
            (dims["size"][2].as_f64().unwrap() - file_height * 0.5).abs() < 1e-4,
            "{dims}"
        );
        assert!(dims["suggestion"].is_null() && dims["stacked"] == json!(false));
        assert!(
            rpc(
                &mut core,
                "model.split",
                json!({"path": "art/textured_crate.glb"})
            )
            .is_err(),
            "one part: nothing to split"
        );
        let err = rpc(&mut core, "model.spread_parts", json!({"id": root.0})).unwrap_err();
        assert!(err.message.contains("single part"), "{}", err.message);
        let mesh = core
            .world
            .entities()
            .into_iter()
            .find(|e| {
                core.world
                    .get::<ember_runtime::core::MeshRenderer>(*e)
                    .is_some_and(|m| {
                        matches!(&m.mesh, ember_runtime::core::MeshSource::Gltf { path, .. } if path == "art/textured_crate.glb")
                    })
            })
            .unwrap();
        let before = rpc(&mut core, "material.effective", json!({"id": mesh.0})).unwrap();
        assert_eq!(before[0]["source"], json!("model"));
        let out = rpc(
            &mut core,
            "material.extract_gltf",
            json!({"path": "art/textured_crate.glb", "assign": true}),
        )
        .unwrap();
        assert!(out["assigned"].as_array().unwrap().is_empty());
        let after = rpc(&mut core, "material.effective", json!({"id": mesh.0})).unwrap();
        assert_eq!(after[0]["source"], json!("remap"));
        assert_eq!(after[0]["label"], out["materials"][0]);
        assert!(after[0]["material"]["base_color_texture"].is_string());
        assert!(
            rpc(
                &mut core,
                "material.extract_gltf",
                json!({"path": "art/textured_crate.glb", "assign": "all"}),
            )
            .is_err()
        );
        assert!(rpc(&mut core, "material.effective", json!({"id": 999_999})).is_err());

        // Previews: validated before rendering, and need a GPU host.
        let preview = json!({"path": "art/textured_crate.glb", "size": 32});
        assert!(
            rpc(&mut core, "asset.preview", preview.clone()).is_err(),
            "no GPU"
        );
        assert!(rpc(&mut core, "asset.preview", json!({"path": "a.png"})).is_err());
        assert!(
            rpc(
                &mut core,
                "asset.preview",
                json!({"path": "art/textured_crate.glb", "size": 4})
            )
            .is_err()
        );
        struct Previewer;
        impl FrameCapture for Previewer {
            fn capture(
                &mut self,
                _: &EditorCore,
                _: u32,
                _: u32,
                _: CameraChoice,
            ) -> Result<Vec<u8>, String> {
                Err("screenshots not needed".into())
            }
            fn preview(
                &mut self,
                _: &EditorCore,
                job: &crate::asset_preview::PreviewJob,
            ) -> Result<Vec<u8>, String> {
                assert_eq!(job.kind, crate::asset_preview::PreviewKind::Model);
                Ok(vec![200; (job.size * job.size * 4) as usize])
            }
        }
        let out = dispatch(
            &mut core,
            Some(&mut Previewer),
            "asset.preview",
            &json!({"path": "art/textured_crate.glb", "size": 32, "out": "shots/crate.png"}),
            &mut fx,
        )
        .unwrap();
        assert_eq!(out["width"], json!(32));
        let png = image::open(dir.path().join("shots/crate.png")).unwrap();
        assert_eq!((png.width(), png.height()), (32, 32));
        // Only .png outputs, and never hidden project paths.
        let refused = |core: &mut EditorCore, fx: &mut Effects, out: &str| {
            dispatch(
                core,
                Some(&mut Previewer),
                "asset.preview",
                &json!({"path": "art/textured_crate.glb", "size": 32, "out": out}),
                fx,
            )
            .is_err()
        };
        std::fs::write(dir.path().join("main.scene.ron"), b"scene").unwrap();
        assert!(refused(&mut core, &mut fx, "main.scene.ron"));
        assert_eq!(
            std::fs::read(dir.path().join("main.scene.ron")).unwrap(),
            b"scene"
        );
        assert!(refused(&mut core, &mut fx, ".git/hooks/x.png"));
        assert!(!dir.path().join(".git/hooks/x.png").exists());

        // Where previews are lit: a studio by default, the scene, a built-in sky or a
        // project sky.
        assert_eq!(
            dispatch(
                &mut core,
                None,
                "asset.preview_environment",
                &json!({}),
                &mut fx
            )
            .unwrap(),
            json!({"environment": "studio"})
        );
        for env in ["scene", "sky:sunset", "studio"] {
            assert_eq!(
                dispatch(
                    &mut core,
                    None,
                    "asset.preview_environment",
                    &json!({"environment": env}),
                    &mut fx
                )
                .unwrap()["environment"],
                json!(env)
            );
        }
        assert!(
            dispatch(
                &mut core,
                None,
                "asset.preview_environment",
                &json!({"environment": "sky.hdr"}),
                &mut fx
            )
            .is_err(),
            "missing"
        );
        assert!(
            dispatch(
                &mut core,
                None,
                "asset.preview_environment",
                &json!({"environment": "../sky.hdr"}),
                &mut fx
            )
            .is_err()
        );
        assert!(
            dispatch(
                &mut core,
                None,
                "asset.preview_environment",
                &json!({"environment": "art/a.png"}),
                &mut fx
            )
            .is_err()
        );
        std::fs::write(dir.path().join("sky.hdr"), b"#?RADIANCE").unwrap();
        assert_eq!(
            dispatch(
                &mut core,
                None,
                "asset.preview_environment",
                &json!({"environment": "sky.hdr"}),
                &mut fx
            )
            .unwrap()["environment"],
            json!("sky.hdr")
        );
        let job = crate::asset_preview::PreviewJob::for_asset(&core, "art/textured_crate.glb", 32)
            .unwrap();
        assert_eq!(job.stage.environment.hdri.as_deref(), Some("sky.hdr"));
        assert_eq!(job.sky().map(|(p, _)| p).as_deref(), Some("sky.hdr"));
    }

    /// A mono 16-bit PCM WAV of `seconds` of silence.
    fn silent_wav(seconds: f32) -> Vec<u8> {
        let rate = 8000u32;
        let samples = (seconds * rate as f32) as u32;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + samples * 2).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(samples * 2).to_le_bytes());
        b.resize(b.len() + samples as usize * 2, 0);
        b
    }

    #[test]
    fn audio_state_pause_and_bus_control_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sfx")).unwrap();
        std::fs::write(dir.path().join("sfx/hum.wav"), silent_wav(2.0)).unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        core.manifest
            .audio
            .buses
            .push(ember_runtime::core::AudioBusSettings {
                name: "ambience".into(),
                parent: "sfx".into(),
                volume: 0.5,
                ..Default::default()
            });
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let cube = core.world.find_by_name("Cube").unwrap();
        rpc(
            &mut core,
            "component.set",
            json!({"id": cube.0, "component": "audio_source", "value": {
                "path": "sfx/hum.wav", "looping": true, "play_on_start": true,
                "bus": "ambience", "priority": 3}}),
        )
        .unwrap();
        assert!(
            rpc(&mut core, "audio.state", json!({})).is_err(),
            "needs play mode"
        );
        assert!(
            rpc(
                &mut core,
                "audio.set_bus",
                json!({"bus": "sfx", "volume": 1.0})
            )
            .is_err()
        );

        rpc(&mut core, "play.start", json!({})).unwrap();
        rpc(&mut core, "play.step", json!({"frames": 6})).unwrap();
        let state = rpc(&mut core, "audio.state", json!({})).unwrap();
        assert_eq!(state["device"], json!(false));
        let voice = &state["voices"][0];
        assert_eq!(voice["clip"], json!("sfx/hum.wav"));
        assert_eq!(voice["bus"], json!("ambience"));
        assert_eq!(voice["priority"], json!(3));
        assert_eq!(voice["owner"], json!(cube.0));
        assert_eq!(voice["state"], json!("playing"));
        let ambience = state["buses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["name"] == json!("ambience"))
            .unwrap();
        assert_eq!(ambience["parent"], json!("sfx"));
        assert_eq!(ambience["volume"], json!(0.5));

        // The editor's pause freezes game audio in place.
        let position = voice["position"].as_f64().unwrap();
        rpc(&mut core, "play.pause", json!({"paused": true})).unwrap();
        rpc(&mut core, "play.step", json!({"frames": 10})).unwrap();
        let paused = rpc(&mut core, "audio.state", json!({})).unwrap();
        assert_eq!(paused["game_paused"], json!(true));
        assert_eq!(paused["voices"][0]["state"], json!("bus_paused"));
        assert_eq!(paused["voices"][0]["position"].as_f64().unwrap(), position);
        rpc(&mut core, "play.pause", json!({"paused": false})).unwrap();
        rpc(&mut core, "play.step", json!({"frames": 1})).unwrap();
        let resumed = rpc(&mut core, "audio.state", json!({})).unwrap();
        assert!(resumed["voices"][0]["position"].as_f64().unwrap() > position);

        // Bus control.
        let bus = rpc(
            &mut core,
            "audio.set_bus",
            json!({"bus": "sfx", "volume_db": -6.0206, "muted": true}),
        )
        .unwrap();
        assert!((bus["volume"].as_f64().unwrap() - 0.5).abs() < 1e-3);
        assert_eq!(bus["muted"], json!(true));
        assert_eq!(bus["output_gain"], json!(0.0));
        let bus = rpc(
            &mut core,
            "audio.set_bus",
            json!({"bus": "music", "volume": 0.0, "fade": 1.0}),
        )
        .unwrap();
        assert_eq!(
            bus["volume"],
            json!(1.0),
            "fade starts at the current volume"
        );
        rpc(&mut core, "play.step", json!({"frames": 70})).unwrap();
        let state = rpc(&mut core, "audio.state", json!({})).unwrap();
        assert_eq!(state["buses"][1]["volume"], json!(0.0), "music faded out");
        for bad in [
            json!({"bus": "nope", "volume": 1.0}),
            json!({"bus": "sfx", "volume": -1.0}),
            json!({"bus": "sfx", "volume": 1.0, "volume_db": 0.0}),
            json!({"bus": "sfx", "volume": "loud"}),
            json!({"bus": "sfx", "muted": 3}),
            json!({"bus": "sfx", "volume": 1.0, "fade": -2.0}),
            json!({"volume": 1.0}),
        ] {
            let err = rpc(&mut core, "audio.set_bus", bad.clone()).unwrap_err();
            assert_eq!(err.code, codes::INVALID_PARAMS, "{bad}");
        }

        // Stopping play mode silences everything.
        rpc(&mut core, "play.stop", json!({})).unwrap();
        assert!(rpc(&mut core, "audio.state", json!({})).is_err());
    }

    #[test]
    fn mouse_scroll_reaches_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        rpc(
            &mut core,
            "script.write",
            json!({"path": "scripts/wheel.spk", "source": "export var total: float = 0.0\nfn on_update(dt: float) { total += input.scroll().y }\n"}),
        )
        .unwrap();
        let cube = core.world.find_by_name("Cube").unwrap();
        rpc(
            &mut core,
            "component.set",
            json!({"id": cube.0, "component": "script", "value": {"path": "scripts/wheel.spk"}}),
        )
        .unwrap();
        // Not playing: refused.
        assert!(rpc(&mut core, "input.mouse_scroll", json!({"dy": 1.0})).is_err());
        rpc(&mut core, "play.start", json!({})).unwrap();
        assert!(rpc(&mut core, "input.mouse_scroll", json!({})).is_err());
        rpc(&mut core, "input.mouse_scroll", json!({"dy": 2.5})).unwrap();
        rpc(&mut core, "play.step", json!({"frames": 3})).unwrap();
        let fields = rpc(&mut core, "script.fields", json!({"id": cube.0})).unwrap();
        // Counted once: the wheel delta is cleared after the frame.
        assert_eq!(fields["total"], json!(2.5));

        // Profiling counters: 3 frames of on_update so far.
        let stats = rpc(&mut core, "script.stats", json!({"reset": true})).unwrap();
        assert_eq!(stats["scripts/wheel.spk"]["calls"], json!(3));
        assert!(stats["scripts/wheel.spk"]["instructions"].as_u64().unwrap() > 0);
        let stats = rpc(&mut core, "script.stats", json!({})).unwrap();
        assert_eq!(stats, json!({}), "reset");
    }

    #[test]
    fn script_exports_describe_enum_and_asset_fields_and_set_them_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        rpc(
            &mut core,
            "script.write",
            json!({"path": "scripts/guard.spk", "source": "enum Mode { Idle, Patrol, Chase }\nexport var mode = Mode.Patrol\nexport var hit: sound\nexport var speed = 2.0\nfn on_start() {\n}\n"}),
        )
        .unwrap();
        let ex = rpc(
            &mut core,
            "script.exports",
            json!({"path": "scripts/guard.spk"}),
        )
        .unwrap();
        assert_eq!(ex[0]["name"], "mode");
        assert_eq!(ex[0]["type"], "Mode");
        assert_eq!(ex[0]["variants"], json!(["Idle", "Patrol", "Chase"]));
        assert_eq!(ex[0]["default"]["variant"], "Patrol");
        assert_eq!(ex[1]["asset"], "sound");
        assert_eq!(ex[1]["type"], "str");
        assert_eq!(
            ex[1]["extensions"],
            json!([".wav", ".ogg", ".mp3", ".flac"])
        );
        assert!(ex[2].get("asset").is_none() && ex[2].get("variants").is_none());
        assert!(rpc(&mut core, "script.exports", json!({"path": "../x.spk"})).is_err());

        let cube = core.world.find_by_name("Cube").unwrap();
        rpc(
            &mut core,
            "component.set",
            json!({"id": cube.0, "component": "script", "value": {"path": "scripts/guard.spk", "fields": {"mode": {"Str": "Chase"}}}}),
        )
        .unwrap();
        rpc(&mut core, "play.start", json!({})).unwrap();
        let fields = rpc(&mut core, "script.fields", json!({"id": cube.0})).unwrap();
        assert_eq!(fields["mode"]["variant"], "Chase", "the scene's override");
        rpc(
            &mut core,
            "script.set_field",
            json!({"id": cube.0, "name": "mode", "value": "Idle"}),
        )
        .unwrap();
        let fields = rpc(&mut core, "script.fields", json!({"id": cube.0})).unwrap();
        assert_eq!(fields["mode"]["variant"], "Idle");
        assert!(
            rpc(
                &mut core,
                "script.set_field",
                json!({"id": cube.0, "name": "mode", "value": "Sleep"}),
            )
            .is_err(),
            "not a variant"
        );
    }

    /// A capture host that renders a flat image and keeps the default (lit-only) debug view
    /// support.
    struct FlatCapture;

    impl FrameCapture for FlatCapture {
        fn capture(
            &mut self,
            _core: &EditorCore,
            width: u32,
            height: u32,
            _camera: CameraChoice,
        ) -> Result<Vec<u8>, String> {
            Ok(vec![128; (width * height * 4) as usize])
        }
    }

    #[test]
    fn decals_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let list = rpc(&mut core, "component.list", json!({})).unwrap();
        assert!(list.to_string().contains("\"decal\""), "listed");
        let id = rpc(
            &mut core,
            "entity.create",
            json!({"name": "Scorch", "components": {
                "decal": {"size": [2.0, 2.0, 0.5], "texture": "decals/scorch.png", "sort": 2},
            }}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let d = rpc(
            &mut core,
            "component.get",
            json!({"id": id, "component": "decal"}),
        )
        .unwrap();
        assert_eq!(d["sort"], 2);
        assert_eq!(d["max_angle"], 80.0, "defaults fill in");
        rpc(
            &mut core,
            "component.patch",
            json!({"id": id, "component": "decal", "value": {
                "affect_color": false, "affect_surface": true, "roughness": 0.05,
                "emission_strength": 4.0,
            }}),
        )
        .unwrap();
        let d = rpc(
            &mut core,
            "component.get",
            json!({"id": id, "component": "decal"}),
        )
        .unwrap();
        assert_eq!(d["affect_color"], false);
        assert_eq!(d["affect_surface"], true);
        assert_eq!(d["roughness"], 0.05_f32 as f64);
        assert_eq!(d["emission_strength"], 4.0);
        assert_eq!(d["metallic"], 0.0, "defaults fill in");
        assert_eq!(d["texture"], "decals/scorch.png");
    }

    #[test]
    fn custom_shaders_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let presets = rpc(&mut core, "shader.presets", json!({})).unwrap();
        let ids: Vec<&str> = presets["presets"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "ramp",
                "triplanar",
                "vertex_blend",
                "wind",
                "dissolve",
                "grid"
            ]
        );
        let created = rpc(&mut core, "shader.create", json!({"preset": "dissolve"})).unwrap();
        assert_eq!(created["path"], "shaders/dissolve.wgsl");
        let check = rpc(
            &mut core,
            "shader.check",
            json!({"shader": "shaders/dissolve.wgsl"}),
        )
        .unwrap();
        assert!(check["error"].is_null(), "{check}");
        assert_eq!(check["shader"]["alpha_clip"], json!(true));
        core.write_asset_text(
            "shaders/dissolve.wgsl",
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    loop { ember_loop_count = 0u; }\n    return s;\n}\n",
        )
        .unwrap();
        let check = rpc(
            &mut core,
            "shader.check",
            json!({"shader": "shaders/dissolve.wgsl"}),
        )
        .unwrap();
        assert_eq!(check["line"], json!(2), "{check}");
        assert!(rpc(&mut core, "shader.check", json!({"shader": "../x.wgsl"})).is_err());
        assert!(rpc(&mut core, "shader.create", json!({"preset": "nope"})).is_err());

        // Materials carry the shader, its parameter values and its textures.
        let made = rpc(
            &mut core,
            "material.create",
            json!({"path": "m/burn.material.ron", "material": {
                "shader": "builtin:dissolve",
                "shader_params": {"amount": [0.5, 0.0, 0.0, 0.0]},
                "shader_textures": {"detail": "textures/./rock.png"}
            }}),
        )
        .unwrap();
        let read = rpc(&mut core, "material.read", json!({"path": made["path"]})).unwrap();
        assert_eq!(read["material"]["shader"], "builtin:dissolve");
        assert_eq!(read["material"]["shader_params"]["amount"][0], json!(0.5));
        assert_eq!(
            read["material"]["shader_textures"]["detail"],
            "textures/rock.png"
        );
        // A shader's textures are part of its declarations.
        core.write_asset_text(
            "shaders/textured.wgsl",
            "// @texture detail: normal Detail\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s;\n}\n",
        )
        .unwrap();
        let check = rpc(
            &mut core,
            "shader.check",
            json!({"shader": "shaders/textured.wgsl"}),
        )
        .unwrap();
        assert_eq!(
            check["shader"]["textures"],
            json!([{"name": "detail", "kind": "normal", "label": "Detail"}])
        );
        assert!(
            rpc(
                &mut core,
                "material.write",
                json!({"path": "m/burn.material.ron", "material": {"shader": "../escape.wgsl"}}),
            )
            .is_err()
        );
    }

    #[test]
    fn material_parameters_and_instances_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let paint = "m/paint.material.ron";
        rpc(&mut core, "material.create", json!({"path": paint})).unwrap();
        let set = rpc(
            &mut core,
            "material.set_parameters",
            json!({"path": paint, "parameters": [{"field": "base_color", "name": "Paint", "group": "Car"}, {"field": "roughness"}]}),
        )
        .unwrap();
        assert_eq!(set["parameters"][0]["name"], "Paint");
        assert!(
            rpc(
                &mut core,
                "material.set_parameters",
                json!({"path": paint, "parameters": [{"field": "nope"}]})
            )
            .is_err()
        );
        assert!(
            rpc(
                &mut core,
                "material.set_parameters",
                json!({"path": paint, "parameters": 3})
            )
            .is_err()
        );
        let inst = rpc(
            &mut core,
            "material.create_instance",
            json!({"parent": paint}),
        )
        .unwrap();
        let inst = inst["path"].as_str().unwrap().to_string();
        rpc(
            &mut core,
            "material.write",
            json!({"path": inst, "material": {"roughness": 0.1}}),
        )
        .unwrap();
        let params = rpc(&mut core, "material.parameters", json!({"path": inst})).unwrap();
        assert_eq!(
            params["parameters"],
            json!([
                {"field": "base_color", "name": "Paint", "group": "Car", "overridden": false},
                {"field": "roughness", "name": "Roughness", "group": "Parameters", "overridden": true}
            ])
        );
        // An object gets its own instance of the material it uses.
        let id = core.create_entity("Car", None, None).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(id, ember_runtime::core::MeshRenderer::default())
                .map_err(|e| EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        core.assign_material(id, paint).unwrap();
        assert_eq!(
            rpc(&mut core, "material.make_matte", json!({"id": id.0})).unwrap()["changed"],
            json!([])
        );
        assert!(rpc(&mut core, "material.make_matte", json!({"id": 999_999})).is_err());
        let own = rpc(&mut core, "material.instance_for", json!({"id": id.0})).unwrap();
        assert_eq!(own["path"], "m/paint_car.material.ron");
        assert!(
            rpc(
                &mut core,
                "material.instance_for",
                json!({"id": id.0, "primitive": -1})
            )
            .is_err()
        );
    }

    #[test]
    fn sky_presets_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let r = rpc(&mut core, "scene.sky_preset", json!({"preset": "sunset"})).unwrap();
        assert!(r["sun"].as_u64().is_some());
        assert!(core.settings.environment.physical_sky.is_some());
        assert!(rpc(&mut core, "scene.sky_preset", json!({"preset": "dusk"})).is_err());
        // The time of day moves the same sun.
        let t = rpc(&mut core, "scene.time_of_day", json!({"hours": 7.5})).unwrap();
        assert_eq!(t["sun"], r["sun"]);
        assert!((t["hours"].as_f64().unwrap() - 7.5).abs() < 0.01);
        assert!(t["elevation"].as_f64().unwrap() > 0.0, "morning sun is up");
        let read = rpc(&mut core, "scene.time_of_day", json!({})).unwrap();
        assert_eq!(read, t);
        for bad in [json!({"hours": 30}), json!({"hours": "noon"})] {
            assert!(rpc(&mut core, "scene.time_of_day", bad).is_err());
        }
        // The physical sky is an ordinary setting too.
        rpc(
            &mut core,
            "scene.set_settings",
            json!({"patch": {"environment": {"physical_sky": {"haze": 5.0}}}}),
        )
        .unwrap();
        assert_eq!(
            core.settings.environment.physical_sky.map(|s| s.haze),
            Some(5.0)
        );
    }

    #[test]
    fn colliders_fit_the_meshes_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let id = core
            .edit("Spawn", |w, _| {
                let id = w.spawn_named("tall");
                w.insert(
                    id,
                    ember_runtime::core::MeshRenderer::primitive(
                        ember_runtime::core::Primitive::Cube,
                        ember_runtime::core::Material::default(),
                    ),
                )
                .unwrap();
                Ok(id)
            })
            .unwrap();
        let r = rpc(&mut core, "collider.fit", json!({"id": id.0})).unwrap();
        assert_eq!(
            r["collider"]["shape"]["Box"]["half_extents"],
            json!([0.5, 0.5, 0.5])
        );
        let r = rpc(
            &mut core,
            "collider.fit",
            json!({"id": id.0, "shape": "sphere"}),
        )
        .unwrap();
        assert_eq!(r["collider"]["shape"]["Sphere"]["radius"], json!(0.5));
        assert!(
            rpc(
                &mut core,
                "collider.fit",
                json!({"id": id.0, "shape": "cone"})
            )
            .is_err()
        );
        let empty = core.edit("Spawn", |w, _| Ok(w.spawn_named("e"))).unwrap();
        assert!(rpc(&mut core, "collider.fit", json!({"id": empty.0})).is_err());
        assert!(rpc(&mut core, "collider.fit", json!({"id": 999_999})).is_err());
    }

    #[test]
    fn material_assets_and_debug_views_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let created = rpc(
            &mut core,
            "material.create",
            json!({"path": "assets/m/gold.material.ron", "material": {"metallic": 1.0}}),
        )
        .unwrap();
        assert_eq!(created["path"], "assets/m/gold.material.ron");
        assert!(
            rpc(
                &mut core,
                "material.create",
                json!({"path": "assets/m/gold.material.ron"})
            )
            .is_err()
        );
        let read = rpc(
            &mut core,
            "material.read",
            json!({"path": "assets/m/gold.material.ron"}),
        )
        .unwrap();
        assert_eq!(read["material"]["metallic"], json!(1.0));
        let written = rpc(
            &mut core,
            "material.write",
            json!({"path": "assets/m/gold.material.ron", "material": {"roughness": 0.2}}),
        )
        .unwrap();
        assert_eq!(written["material"]["metallic"], json!(1.0));
        assert!((written["material"]["roughness"].as_f64().unwrap() - 0.2).abs() < 1e-6);
        assert!(
            rpc(
                &mut core,
                "material.write",
                json!({"path": "assets/m/gold.material.ron"})
            )
            .is_err()
        );
        assert!(rpc(&mut core, "material.read", json!({"path": "nope.png"})).is_err());

        // Instances: inherit the parent, override what is written, reset back.
        let inst = rpc(
            &mut core,
            "material.create_instance",
            json!({"parent": "assets/m/gold.material.ron"}),
        )
        .unwrap();
        assert_eq!(inst["path"], "assets/m/gold_instance.material.ron");
        let inst = json!({"path": "assets/m/gold_instance.material.ron"});
        rpc(
            &mut core,
            "material.write",
            json!({"path": inst["path"], "material": {"metallic": 0.25}}),
        )
        .unwrap();
        rpc(
            &mut core,
            "material.write",
            json!({"path": "assets/m/gold.material.ron", "material": {"roughness": 0.7}}),
        )
        .unwrap();
        let read = rpc(&mut core, "material.read", inst.clone()).unwrap();
        assert_eq!(read["material"]["parent"], "assets/m/gold.material.ron");
        assert_eq!(read["material"]["overrides"], json!(["metallic"]));
        assert_eq!(read["resolved"]["metallic"], json!(0.25));
        assert!((read["resolved"]["roughness"].as_f64().unwrap() - 0.7).abs() < 1e-6);
        assert!(read["warning"].is_null());
        let reset = rpc(
            &mut core,
            "material.reset_override",
            json!({"path": inst["path"], "field": "metallic"}),
        )
        .unwrap();
        assert_eq!(reset["material"]["metallic"], json!(1.0));
        assert!(
            rpc(
                &mut core,
                "material.reset_override",
                json!({"path": inst["path"], "field": "metallic"})
            )
            .is_err(),
            "nothing to reset"
        );
        assert!(
            rpc(
                &mut core,
                "material.create_instance",
                json!({"parent": "assets/m/missing.material.ron"})
            )
            .is_err()
        );

        let glb = ember_runtime::renderer::samples::crate_glb().unwrap();
        core.write_asset_bytes("assets/crate.glb", &glb).unwrap();
        let out = rpc(
            &mut core,
            "material.extract_gltf",
            json!({"path": "assets/crate.glb", "out_dir": "assets/crate_mats"}),
        )
        .unwrap();
        assert!(!out["materials"].as_array().unwrap().is_empty());
        assert!(!out["textures"].as_array().unwrap().is_empty());

        // A mesh renderer can reference the asset through component reflection.
        let cube = core.world.find_by_name("Cube").unwrap();
        rpc(
            &mut core,
            "component.patch",
            json!({"id": cube.0, "component": "mesh_renderer", "value": {"material_asset": "assets/m/gold.material.ron"}}),
        )
        .unwrap();
        assert_eq!(
            core.world
                .get::<ember_runtime::core::MeshRenderer>(cube)
                .unwrap()
                .material_asset
                .as_deref(),
            Some("assets/m/gold.material.ron")
        );

        let views = rpc(&mut core, "render.debug_views", json!({})).unwrap();
        assert_eq!(views["views"][0], "lit");
        assert!(
            views["views"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "wireframe")
        );
        // Screenshots: unknown views are invalid; hosts without debug views report it.
        let mut capture = FlatCapture;
        let mut shot = |core: &mut EditorCore, params: Value| {
            let mut fx = Effects::default();
            dispatch(
                core,
                Some(&mut capture),
                "render.screenshot",
                &params,
                &mut fx,
            )
        };
        let lit = shot(
            &mut core,
            json!({"path": "shots/lit.png", "width": 16, "height": 16}),
        )
        .unwrap();
        assert!(std::path::Path::new(lit["path"].as_str().unwrap()).is_file());
        let err = shot(&mut core, json!({"path": "shots/x.png", "view": "bogus"})).unwrap_err();
        assert_eq!(err.code, codes::INVALID_PARAMS);
        let err = shot(&mut core, json!({"path": "shots/n.png", "view": "normals"})).unwrap_err();
        assert!(err.message.contains("normals"), "{}", err.message);
    }

    #[test]
    fn collision_layers_and_physics_components_over_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut fx = Effects::default();
        let mut rpc = |core: &mut EditorCore, method: &str, params: Value| {
            dispatch(core, None, method, &params, &mut fx)
        };
        let layers = rpc(&mut core, "physics.layers", json!({})).unwrap();
        assert_eq!(layers["layers"], json!(["default"]));
        assert_eq!(layers["bits"]["default"], json!(1));
        let set = rpc(
            &mut core,
            "physics.set_layers",
            json!({"layers": ["default", "player", "enemy"]}),
        )
        .unwrap();
        assert_eq!(set["bits"]["enemy"], json!(4));
        // Persisted in the manifest.
        let saved = ember_runtime::core::project::ProjectManifest::load(dir.path()).unwrap();
        assert_eq!(saved.simulation.collision_layers.len(), 3);
        for bad in [
            json!({"layers": ["a", "a"]}),
            json!({"layers": ["has space"]}),
            json!({"layers": "default"}),
            json!({"layers": [1, 2]}),
            json!({}),
        ] {
            assert!(
                rpc(&mut core, "physics.set_layers", bad.clone()).is_err(),
                "{bad}"
            );
        }
        let too_many: Vec<String> = (0..33).map(|i| format!("l{i}")).collect();
        assert!(
            rpc(
                &mut core,
                "physics.set_layers",
                json!({ "layers": too_many })
            )
            .is_err()
        );
        assert_eq!(
            core.collision_layers().len(),
            3,
            "failed calls change nothing"
        );

        // The new physics components go through the generic reflection.
        let cube = core.world.find_by_name("Cube").unwrap();
        rpc(
            &mut core,
            "component.set",
            json!({"id": cube.0, "component": "rigid_body", "value": {"body_type": "Dynamic", "lock_translation": [false, true, false]}}),
        )
        .unwrap();
        rpc(
            &mut core,
            "component.patch",
            json!({"id": cube.0, "component": "collider", "value": {"layers": 4, "mask": 3}}),
        )
        .unwrap();
        rpc(
            &mut core,
            "component.set",
            json!({"id": cube.0, "component": "joint", "value": {"kind": {"Hinge": {"axis": [0.0, 1.0, 0.0], "limits": [-0.5, 0.5]}}}}),
        )
        .unwrap();
        rpc(
            &mut core,
            "component.set",
            json!({"id": cube.0, "component": "mesh_collider", "value": {"shape": {"ConvexHull": {"mesh": {"Primitive": "Cube"}}}}}),
        )
        .unwrap();
        let joint = rpc(
            &mut core,
            "component.get",
            json!({"id": cube.0, "component": "joint"}),
        )
        .unwrap();
        assert_eq!(joint["kind"]["Hinge"]["limits"], json!([-0.5, 0.5]));
        // A game started now sees the layers and builds the mesh collider.
        rpc(&mut core, "play.start", json!({})).unwrap();
        rpc(&mut core, "play.step", json!({"frames": 2})).unwrap();
        let play = core.play.as_ref().unwrap();
        assert_eq!(play.sim.state.collision_layers().bit("enemy"), Ok(4));
        let id = play.sim.state.world.find_by_name("Cube").unwrap();
        assert!(play.sim.state.physics.has_collider(id));
        assert!(play.sim.state.physics.has_active_joint(id));
        // Changing the layers while playing reaches the running game.
        rpc(
            &mut core,
            "physics.set_layers",
            json!({"layers": ["default", "enemy"]}),
        )
        .unwrap();
        let play = core.play.as_ref().unwrap();
        assert_eq!(play.sim.state.collision_layers().bit("enemy"), Ok(2));
    }

    #[test]
    fn merge_json_objects() {
        let mut a = json!({"x": 1, "o": {"a": 1, "b": 2}});
        merge(&mut a, json!({"o": {"b": 3}, "y": 2}));
        assert_eq!(a, json!({"x": 1, "y": 2, "o": {"a": 1, "b": 3}}));
    }

    #[test]
    fn structured_script_values_to_json() {
        let src = "struct P { x: int\n tags: {str: int} }\nenum E { A, B(int, str) }\n\
                   fn p() -> P { return P { x: 1, tags: {\"b\": 2, \"a\": 1} } }\n\
                   fn e() -> E { return E.B(3, \"s\") }\nfn m() -> {int: bool} { return {2: true, 1: false} }";
        let reg: spark::HostRegistry<()> = spark::HostRegistry::new();
        let module = std::rc::Rc::new(spark::compile(src, "t.spk", &reg).unwrap());
        let mut vm = spark::Vm::new();
        let mut inst = spark::Instance::new(module, 1);
        let mut call = |f: &str| inst.call(&mut vm, f, &[], &mut ()).unwrap();
        let p = call("p");
        assert_eq!(
            script_value_json(&p),
            json!({"x": 1, "tags": {"a": 1, "b": 2}})
        );
        assert_eq!(
            script_value_json(&call("e")),
            json!({"variant": "B", "values": [3, "s"]})
        );
        assert_eq!(
            script_value_json(&call("m")),
            json!({"1": false, "2": true})
        );
        // Structured values are not editable through JSON.
        assert_eq!(json_script_value(&json!({"x": 2}), &p), None);
    }
}
