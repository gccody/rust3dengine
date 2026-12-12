//! Persistent GUI state: dock layout, open documents, dialogs, preferences
//! and the deferred actions panels hand to the windowed app.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::{Pos2, Rect, Vec2 as EVec2};
use egui_dock::DockState;
use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Vec2, Vec3};
use ember_runtime::{LogLevel, ScriptDiagnostic};
use serde::{Deserialize, Serialize};

use super::inspector::InspectorState;
use crate::core::EditorError;
use crate::gizmo::{Axis, GizmoDrag, GizmoMode, GizmoSpace};

/// A dockable editor panel.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tab {
    /// The 3D scene viewport.
    Scene,
    /// The entity tree.
    Hierarchy,
    /// Component editor for the selection.
    Inspector,
    /// Scene-wide settings: environment, lighting, physics.
    World,
    /// Project files.
    Assets,
    /// Log output.
    Console,
    /// Find in files and asset usages.
    Search,
    /// A Spark script open in the code editor.
    Script(String),
    /// The script debugger: call stack, variables, watches, breakpoints.
    Debug,
    /// The built-in Starter Content library (models, materials, sounds, music).
    Library,
    /// The Profiler: frame timeline, call tree and hot spots.
    Profiler,
    /// Every signal connection of the open document and the prefabs.
    Connections,
    /// The Saves inspector: play-mode save slots, preferences and the
    /// running game's working save.
    Saves,
    /// The Test Runner: the project's Spark tests and their results.
    Tests,
    /// An animation graph (`.animgraph.ron`) open in the graph editor.
    AnimGraph(String),
    /// A material graph (`.matgraph`) open in the node material editor.
    MaterialGraph(String),
    /// A sequence (`.sequence`) open in the timeline.
    Sequence(String),
    /// The Undo History: every step, click one to go back to it.
    History,
    /// The documentation viewer, docked (see `gui::doc_viewer`).
    Docs,
}

impl Tab {
    /// Panels that cannot be closed (they can still be moved).
    pub fn is_permanent(&self) -> bool {
        matches!(self, Tab::Scene)
    }

    /// A tab showing a project file (a script or an animation graph): such tabs belong to
    /// the project, so saved layouts leave them out and layout changes keep them open.
    pub fn is_document(&self) -> bool {
        matches!(
            self,
            Tab::Script(_) | Tab::AnimGraph(_) | Tab::MaterialGraph(_) | Tab::Sequence(_)
        )
    }
}

/// The default dock layout (hierarchy column left, scene centre with the
/// assets and console below, inspector column right) proportioned for a
/// 1600×900 window; see `gui::layouts::default_layout_for`.
pub fn default_layout() -> DockState<Tab> {
    super::layouts::default_layout_for(super::layouts::REFERENCE_SCREEN)
}

/// Modal dialogs.
#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    /// Create a scene.
    NewScene {
        /// Scene name (the file name is derived from it).
        name: String,
    },
    /// Save the scene under another path.
    SaveAs(String),
    /// Create a script (optionally attaching it to an entity).
    NewScript {
        /// Script name (file name derived from it), possibly with
        /// sub-folders (`lib/combat`).
        name: String,
        /// Project folder it is created in (`scripts`, the browser's).
        dir: String,
        /// Template index.
        template: usize,
        /// Attach to this entity after creating.
        attach_to: Option<EntityId>,
    },
    /// Edit a breakpoint's condition, hit count or logpoint message.
    Breakpoint(Box<super::debugger::BreakpointEdit>),
    /// Export a standalone build.
    Export(Box<super::export_dialog::ExportDialog>),
    /// Import files from outside the project (File → Import, dropped files).
    Import(Box<super::import_dialog::ImportDialog>),
    /// Edit a model's import settings.
    ImportSettings(Box<super::import_dialog::ImportSettingsDialog>),
    /// Create a data asset of a script struct.
    NewDataAsset {
        /// Folder (project-relative, "" for the root).
        dir: String,
        /// File name (the extension is added).
        name: String,
        /// The structs it can follow: (script, struct), read when the
        /// dialog first shows.
        schemas: Option<Vec<(String, String)>>,
        /// The chosen one (index into `schemas`).
        pick: usize,
    },
    /// Create a material asset.
    NewMaterial {
        /// Folder (project-relative, "" for the root).
        dir: String,
        /// Material name (the file name is derived from it).
        name: String,
    },
    /// Create a material graph.
    NewMaterialGraph {
        /// Folder (project-relative, "" for the root).
        dir: String,
        /// Graph name (the file name is derived from it).
        name: String,
    },
    /// Create a material function (or a material layer).
    NewMaterialFunction {
        /// Folder (project-relative, "" for the root).
        dir: String,
        /// Function name (the file name is derived from it).
        name: String,
        /// Start as a material layer (an attributes output).
        layer: bool,
    },
    /// Create a sequence (cinematic).
    NewSequence {
        /// Folder (project-relative, "" for the root).
        dir: String,
        /// Sequence name (the file name is derived from it).
        name: String,
    },
    /// Render a sequence to frames or a video (File → Render Sequence…).
    RenderSequence(Box<super::sequence_render::RenderDialog>),
    /// Create an animation graph.
    NewAnimGraph {
        /// Folder (project-relative, "" for the root).
        dir: String,
        /// Graph name (the file name is derived from it).
        name: String,
        /// Model whose clips the graph starts with ("" for an empty graph).
        model: String,
        /// Assign the new graph to this entity's animator.
        attach_to: Option<EntityId>,
    },
    /// Save an entity subtree as a prefab.
    CreatePrefab(EntityId, String),
    /// Ask before discarding unsaved scene changes.
    UnsavedChanges(PendingAction),
    /// Rename an asset file.
    RenameAsset {
        /// Current path.
        from: String,
        /// New file name.
        to: String,
    },
    /// Confirm deleting an asset file (warning about its usages).
    DeleteAsset {
        /// The file or folder.
        path: String,
        /// Where it is still referenced.
        usages: Vec<crate::core::AssetUsage>,
    },
    /// Save the dock layout under a name (View › Layout).
    SaveLayout {
        /// Layout name.
        name: String,
    },
    /// Create a folder under a directory.
    NewFolder {
        /// Parent directory (project-relative, "" for the root).
        parent: String,
        /// Folder name.
        name: String,
    },
    /// Editor preferences.
    Preferences,
    /// Keyboard shortcut reference.
    Shortcuts,
    /// The project's input actions and bindings.
    InputActions,
    /// File → Project Settings: the settings being edited and the open tab.
    ProjectSettings(Box<super::project_settings_ui::ProjectSettingsDraft>),
    /// About Ember.
    About,
    /// Starting play mode with script errors.
    PlayWithErrors(Vec<(String, usize, usize, String)>),
    /// Closing a script tab with unsaved edits.
    CloseScript(String),
    /// The open document changed on disk: compare, reload, overwrite or
    /// cancel; the action runs after a successful save.
    DiskConflict(Option<PendingAction>),
    /// Unsaved work left by sessions that crashed (newest first).
    Recover(Vec<crate::core::recovery::RecoverySession>),
    /// Relink instances of a prefab that went missing.
    RelinkPrefab(Box<super::data_safety::RelinkState>),
    /// Confirm deleting many objects at once (more than
    /// `commands::CONFIRM_DELETE_OVER` or every object of the scene).
    DeleteObjects {
        /// The selected roots to delete.
        ids: Vec<EntityId>,
        /// How many entities go with them (children included).
        entities: usize,
    },
    /// Duplicate the selection several times with an offset.
    DuplicateArray {
        /// Number of copies.
        count: usize,
        /// World offset between consecutive copies.
        offset: [f32; 3],
    },
}

/// What to do once the user resolved the unsaved-changes question.
#[derive(Clone, Debug, PartialEq)]
pub enum PendingAction {
    /// Quit the editor.
    Quit,
    /// Open another scene.
    OpenScene(String),
    /// Switch to another project (or the launcher when `None`).
    OpenProject(Option<PathBuf>),
    /// Start a new scene.
    NewScene,
    /// Leave prefab edit mode and return to the scene.
    ClosePrefab,
}

/// Deferred actions requiring GPU resources or whole-app state.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Pick the entity under a viewport pixel (`add` keeps the selection).
    Pick {
        /// Viewport-local position in points.
        pos: Vec2,
        /// Toggle into the selection instead of replacing it.
        add: bool,
        /// Select this (a game-UI element under the pointer) when no 3D object is hit.
        fallback: Option<EntityId>,
    },
    /// Right-click in the viewport: find the object under the cursor for
    /// the context menu's "Select …" entry (`ViewToolsState::menu_hit`).
    /// The selection stays as it is.
    PickForMenu {
        /// Cursor position relative to the viewport.
        pos: Vec2,
    },
    /// Frame the selected entities.
    FrameSelection,
    /// Import a glTF model as an entity hierarchy at a position (and the
    /// normal of the surface it was dropped on, for Align to surface normal).
    ImportModel(String, Option<(Vec3, Vec3)>),
    /// An asset was dropped on the viewport at a viewport-local position.
    DropAsset {
        /// Asset path.
        path: String,
        /// Viewport-local position in points.
        pos: Vec2,
        /// Shift was held: a material goes onto the whole mesh instead of
        /// the primitive under the cursor.
        whole: bool,
    },
    /// Quit the editor (after confirmation).
    Quit,
}

/// One script document open in the code editor.
#[derive(Debug, Default)]
pub struct ScriptDoc {
    /// Current text.
    pub text: String,
    /// Text as last loaded/saved.
    pub saved: String,
    /// Diagnostics of the last check.
    pub diagnostics: Vec<ScriptDiagnostic>,
    /// Text the diagnostics belong to.
    pub last_checked: String,
    /// The project's names and tags the diagnostics were checked against
    /// (`EditorCore::project_names_version`).
    pub names_version: u64,
    /// [`crate::core::EditorCore::scripts_version`] at the last check.
    pub scripts_version: u64,
    /// Disk modification time when loaded/saved (external-change detection).
    pub disk_mtime: Option<std::time::SystemTime>,
    /// The file changed on disk while this document had unsaved edits.
    pub conflict: bool,
    /// Requested cursor position (line, column; 1-based) for the next frame.
    pub goto: Option<(usize, usize)>,
    /// The next [`Self::goto`] only reveals the line (scroll and caret)
    /// and leaves keyboard focus where it is: set when the debugger shows
    /// a paused line, which the user did not ask to type into.
    pub goto_reveal_only: bool,
    /// Find & replace bar (None when hidden).
    pub find: Option<super::find::FindState>,
    /// Matches of the find query, recomputed only when it or the text
    /// changes.
    pub find_matches: super::find::MatchCache,
    /// Open the find bar on the next frame (Ctrl+F / Ctrl+H).
    pub find_request: Option<super::find::FindRequest>,
    /// Move keyboard focus to the find field on the next frame.
    pub focus_find: bool,
    /// Go to Line bar (Ctrl+G): the typed line, `None` when hidden.
    pub goto_line: Option<String>,
    /// Move keyboard focus to the Go to Line field on the next frame.
    pub focus_goto_line: bool,
    /// Byte range to select (and scroll to) on the next frame.
    pub select: Option<(usize, usize)>,
    /// Open completion list: candidates and the highlighted index.
    pub completion: Option<(Vec<super::completion::Item>, usize)>,
    /// The last type-aware member probe, reused while the member name after
    /// the same dot is typed.
    pub member_probe: super::completion::ProbeCache,
    /// The user moved through the completion list with the arrow keys, so
    /// Enter accepts the highlighted item (otherwise Enter is a newline).
    pub completion_nav: bool,
    /// The editor's own edits it still remembers: indentation inserted
    /// after Enter that the user has not touched yet, and closers it
    /// inserted (see [`super::code_input`]).
    pub typing: super::code_input::EditState,
    /// Breakpoints as shown for `last_checked` (the buffer, unsaved edits
    /// included). The saved breakpoints stay relative to the file on disk;
    /// these follow the buffer's edits and become the saved ones on save.
    pub breakpoints: std::collections::BTreeSet<u32>,
    /// The editor's breakpoint generation `breakpoints` was last synced
    /// with (`None`: not yet, take the saved ones).
    pub bp_generation: Option<u64>,
    /// Lines of `last_checked` a breakpoint can stop at (`None` while it
    /// does not compile); breakpoints elsewhere are drawn as unverified.
    pub code_lines: Option<std::collections::BTreeSet<u32>>,
    /// Cached hover and signature-help answers (see [`super::code_nav`]).
    pub nav: super::code_nav::NavCache,
    /// Signature help was asked for (Ctrl+Shift+Space) and shows even
    /// before anything is typed in the call.
    pub signature_forced: bool,
    /// Byte offset and line of the last right-click in the text (what the
    /// context menu acts on).
    pub context_at: Option<(usize, usize)>,
    /// What "Add to Watch" in that menu adds: the selected text, or the
    /// expression under the pointer (`other.pos.x`).
    pub context_watch: Option<String>,
    /// The run of edits Ctrl+Z currently undoes as one step (see
    /// `script_editor::undo_boundary`).
    pub undo_group: Option<super::script_editor::UndoGroup>,
    /// Extra cursors added with Ctrl+D (anchor, caret as char indices);
    /// the text field's own cursor is the main one (see
    /// [`super::line_edits`]).
    pub extra_cursors: Vec<(usize, usize)>,
    /// Typing with the current extra cursors has begun (its undo point is
    /// set: everything typed with them is one Ctrl+Z).
    pub multi_edit_started: bool,
}

impl ScriptDoc {
    /// Unsaved edits?
    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }
}

/// Where the Documentation panel splits the scene view's `width` (the
/// scene's share): a reading column of about 38% (340 to 480 px), so a
/// tutorial is read beside the scene without squashing it. Without a
/// laid-out width yet, 60%.
pub fn docs_split(width: f32) -> f32 {
    if !width.is_finite() || width < 200.0 {
        return 0.6;
    }
    let docs = (width * 0.38).clamp(340.0, 480.0).min(width * 0.5);
    1.0 - docs / width
}

/// User preferences (persisted per user).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// UI zoom factor.
    pub ui_scale: f32,
    /// Fly-camera speed multiplier.
    pub camera_speed: f32,
    /// Mouse-look sensitivity multiplier.
    pub look_sensitivity: f32,
    /// Invert vertical mouse-look.
    pub invert_y: bool,
    /// Gizmo and keyboard transforms snap to the increments below (on by
    /// default, like Unreal's grid snapping, so blocked-out pieces line up;
    /// holding Ctrl while dragging inverts it).
    pub snap: bool,
    /// Translation snap increment (units).
    pub snap_translate: f32,
    /// Rotation snap increment (degrees).
    pub snap_rotate: f32,
    /// Scale snap increment.
    pub snap_scale: f32,
    /// Dragging the move gizmo's centre handle places the selection on the
    /// surface under the cursor.
    pub surface_snap: bool,
    /// Surface snapping, and assets dropped into the scene view, turn the
    /// object's up axis to the surface normal (Unreal's "rotate to surface
    /// normal"; off: they keep their own rotation and rest on the surface).
    pub surface_align: bool,
    /// Moved objects snap to their neighbours: faces meet, edges and
    /// corners line up when they come within a few pixels (see
    /// `level_tools::drag_override`). On by default, like the level-design
    /// snapping of Unreal and Hammer.
    pub snap_to_objects: bool,
    /// Clear the console when entering play mode (on by default, like
    /// Unity's Clear on Play). The older `clear_console_on_play` key held
    /// the old default (off) for everyone, so it is deliberately not read.
    pub console_clear_on_play: bool,
    /// Pause the game while the editor window is in the background and
    /// resume it on return. Off by default, like Unity: a game keeps
    /// running while you read docs or a chat next to it.
    pub pause_on_focus_loss: bool,
    /// The script editor wraps long lines at its edge instead of scrolling
    /// sideways (VS Code's word wrap, Alt+Z). Off by default.
    pub code_soft_wrap: bool,
    /// The script editor draws JetBrains Mono's ligatures (`->` as an
    /// arrow) in code, never in strings or comments. Off by default, like
    /// VS Code and the JetBrains IDEs: what you see is what you typed.
    pub code_ligatures: bool,
    /// A game started with Play From Here starts on that spot again when
    /// it restarts its scene (R in the templates), as Unreal's PIE from
    /// here does; off, a restart starts where the scene puts the player.
    pub play_from_restarts_on_spot: bool,
    /// Orbiting turns around the selection (when it is in view) instead
    /// of the point the camera looks at.
    pub orbit_selection: bool,
    /// A click in the scene view selects the object under the cursor
    /// itself (Godot) instead of the model, prefab instance or group it is
    /// part of first (Unity; click again to drill down: see
    /// `crate::core::viewport::pick_target`).
    pub direct_pick: bool,
    /// Hierarchy rows at their compact height (more objects in view).
    pub hierarchy_compact: bool,
    /// What a middle-button drag does in the scene view.
    pub middle_drag: super::view_tools::MiddleDrag,
    /// The modifier for orbiting with a left drag (zooming with a right
    /// drag) in the scene view.
    pub orbit_modifier: super::view_tools::OrbitModifier,
    /// Recently opened projects (most recent first).
    pub recent_projects: Vec<PathBuf>,
    /// The export target chosen last (`linux`, `windows` or `macos`).
    pub export_target: Option<String>,
    /// Player executables chosen in the export dialog, by target name.
    pub export_players: BTreeMap<String, PathBuf>,
    /// The itch.io project (`user/game`) uploads went to, by project folder.
    pub itch_projects: BTreeMap<String, String>,
    /// Keyboard shortcuts: preset and the user's remapped commands.
    pub keymap: super::keymap::KeymapPrefs,
    /// Opening scripts in an external code editor.
    pub external_editor: super::external_editor::ExternalEditorPrefs,
    /// The file could not be read and could not be backed up either:
    /// saving would destroy it, so nothing is saved this session.
    #[serde(skip)]
    pub save_blocked: bool,
    /// Light intensities are typed in Ember units (what scenes store) instead of
    /// lux for a sun and lumens for lamps and panels. Off by default; the
    /// older `physical_light_units` key (Ember units first) is not read, so
    /// everyone starts in physical units.
    pub ember_light_units: bool,
    /// The Inspector and Scene Settings show the beginner's Simple view:
    /// advanced settings left at their defaults are hidden and some rows
    /// have plainer names (see [`super::simple_mode`]).
    pub inspector_simple: bool,
    /// Placed pieces arrive world-aligned (stairs and ramps rise along +Z)
    /// instead of rising away from the camera (their low end towards the
    /// viewer, turned in quarter turns; see `place_palette::placement_yaw`).
    /// Off by default: facing away is how one walks up a ramp just placed
    /// in front of the camera. (This replaces the older
    /// `place_facing_camera`, whose saved `false` was the old default rather
    /// than a choice, so it is deliberately not read back.)
    pub place_world_aligned: bool,
    /// The placement strip names its pieces under their icons when the
    /// scene view is wide enough (off: icons only).
    pub place_labels: bool,
    /// The documentation viewer is a dock panel beside the scene view
    /// (off: a floating window over it).
    pub docs_docked: bool,
    /// Size of the gizmo and blockout handles on screen and of their hit
    /// areas (1 = default; bigger for touchpads and high-DPI laptops).
    pub handle_scale: f32,
    /// Dock layouts the user saved by name (View › Layout › Save Layout
    /// As…), as RON text (dock layouts hold infinite floats JSON cannot).
    pub layouts: BTreeMap<String, String>,
    /// Inspector cards the user collapsed, by component kind (`rigid_body`):
    /// a kind folded once stays folded on every object.
    pub collapsed_components: std::collections::BTreeSet<String>,
    /// The transform inspector's scale link: typing or dragging one scale
    /// axis scales all three in proportion.
    pub scale_linked: bool,
    /// The folder File › Import browsed last: the next import starts there
    /// (the project folder before the first one).
    pub last_import_dir: Option<PathBuf>,
    /// The interactive tutorial: where it was left, or turned off for good.
    pub tour: super::tour::TourPrefs,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            ui_scale: 1.0,
            camera_speed: 1.0,
            look_sensitivity: 1.0,
            invert_y: false,
            snap: true,
            snap_translate: 0.5,
            snap_rotate: 15.0,
            snap_scale: 0.1,
            surface_snap: false,
            snap_to_objects: true,
            surface_align: false,
            console_clear_on_play: true,
            pause_on_focus_loss: false,
            code_soft_wrap: false,
            code_ligatures: false,
            play_from_restarts_on_spot: true,
            orbit_selection: true,
            direct_pick: false,
            hierarchy_compact: false,
            middle_drag: super::view_tools::MiddleDrag::Pan,
            orbit_modifier: super::view_tools::OrbitModifier::Auto,
            recent_projects: Vec::new(),
            export_target: None,
            export_players: BTreeMap::new(),
            itch_projects: BTreeMap::new(),
            keymap: Default::default(),
            external_editor: Default::default(),
            save_blocked: false,
            ember_light_units: false,
            inspector_simple: false,
            place_world_aligned: false,
            place_labels: true,
            docs_docked: true,
            handle_scale: 1.0,
            layouts: BTreeMap::new(),
            collapsed_components: Default::default(),
            scale_linked: false,
            last_import_dir: None,
            tour: Default::default(),
        }
    }
}

impl Prefs {
    /// Clamps every value into a sane range (prefs files are user-editable).
    pub fn sanitize(&mut self) {
        let fix =
            |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
        self.ui_scale = fix(self.ui_scale, 0.6, 2.5, 1.0);
        self.camera_speed = fix(self.camera_speed, 0.05, 50.0, 1.0);
        self.look_sensitivity = fix(self.look_sensitivity, 0.1, 5.0, 1.0);
        self.snap_translate = fix(self.snap_translate, 0.001, 1000.0, 0.5);
        self.snap_rotate = fix(self.snap_rotate, 0.1, 180.0, 15.0);
        self.snap_scale = fix(self.snap_scale, 0.001, 100.0, 0.1);
        let handles = crate::gizmo::HANDLE_SCALE_RANGE;
        self.handle_scale = fix(self.handle_scale, *handles.start(), *handles.end(), 1.0);
        self.recent_projects.truncate(12);
        let known = |name: &str| ember_runtime::export::ExportTarget::from_name(name).is_some();
        if self.export_target.as_deref().is_some_and(|t| !known(t)) {
            self.export_target = None;
        }
        self.export_players
            .retain(|name, path| known(name) && !path.as_os_str().is_empty());
        self.itch_projects
            .retain(|_, p| crate::core::itch::check_project(p).is_ok());
        while self.itch_projects.len() > 64 {
            self.itch_projects.pop_first();
        }
        self.keymap.sanitize();
        self.external_editor.sanitize();
        super::layouts::sanitize_saved(&mut self.layouts);
        // Component kind names: short identifiers, a bounded set.
        self.collapsed_components.retain(|k| {
            !k.is_empty()
                && k.len() <= 64
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        while self.collapsed_components.len() > 256 {
            self.collapsed_components.pop_last();
        }
        if self
            .last_import_dir
            .as_ref()
            .is_some_and(|d| d.as_os_str().is_empty() || d.is_relative())
        {
            self.last_import_dir = None;
        }
    }

    /// Records a project as most recently used.
    pub fn touch_recent(&mut self, dir: &Path) {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        self.recent_projects.retain(|p| p != &dir);
        self.recent_projects.insert(0, dir);
        self.recent_projects.truncate(12);
    }
}

/// Per-project editor session state (persisted in `.ember/editor_ui.ron`;
/// RON rather than JSON because the dock layout contains infinite floats).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSession {
    /// Dock layout.
    pub layout: Option<DockState<Tab>>,
    /// Editor camera.
    pub camera: Option<[f32; 6]>,
    /// The editor camera uses an orthographic projection.
    pub camera_ortho: bool,
    /// Viewport overlay toggles.
    pub view: ViewOptions,
    /// Expanded asset folders.
    pub asset_dir: String,
    /// The documentation page open when the editor closed (it opens again
    /// with the Documentation panel, see `doc_viewer::restore`).
    pub docs_page: Option<String>,
    /// The scene view's quad layout and its panes' cameras.
    pub panes: Option<crate::core::view_panes::PaneSession>,
    /// The game view's size while playing.
    pub game_resolution: crate::core::game_resolution::GameResolution,
}

/// Viewport display options.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewOptions {
    /// Ground grid.
    pub grid: bool,
    /// Collider wireframes of the selection.
    pub colliders: bool,
    /// Icons for lights, cameras and sounds.
    pub icons: bool,
    /// Show the game camera while playing.
    pub game_camera: bool,
    /// Frame-time / entity statistics.
    pub stats: bool,
    /// Time each forward draw while the statistics show (the overlay lists the
    /// costliest).
    pub draw_timing: bool,
    /// Render mode of the edit view: an index into
    /// `ember_runtime::renderer::DebugView::ALL` (0 = lit).
    pub debug_view: u8,
    /// Always draw the scene's game UI in the edit view (and pick UI elements by
    /// clicking them). Off (the default), it shows only while a UI canvas or element is
    /// selected, so menus never cover the level being built (see `ui_preview`).
    pub game_ui_always: bool,
    /// Fade that preview while a 3D object (not a UI element) is selected, so the level
    /// shows through a full-screen menu.
    pub fade_game_ui: bool,
    /// Empty game-UI texts show a small faint `‹Name›` placeholder in the
    /// scene view, so texts a script fills stay visible and pickable.
    pub text_placeholders: bool,
    /// Always draw the navmesh (it is also shown while a navigation component is
    /// selected).
    pub navmesh: bool,
    /// Label the selection's width, height and depth in the view.
    pub dimensions: bool,
    /// While playing, show the editor camera riding along with the player
    /// instead of the game camera (see `gui::play_follow`).
    pub follow_player: bool,
    /// The axis widget in the view's corner.
    pub orientation: bool,
    /// Draw every irradiance volume's probes (coloured by their baked light) and every
    /// reflection probe's capture point and box (see `gui::probe_view`).
    pub probes: bool,
    /// While playing, draw every character's collision shape, coloured by
    /// its ground state, with the ground contact and the wall it touches
    /// (see `core::character_debug`).
    pub character_collision: bool,
    /// While playing, draw every collider of the game: solid green,
    /// triggers blue, kill zones and hazards red (see
    /// `core::collision_view`).
    pub play_collision: bool,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            grid: true,
            colliders: true,
            icons: true,
            game_camera: true,
            stats: false,
            draw_timing: false,
            debug_view: 0,
            game_ui_always: false,
            fade_game_ui: true,
            text_placeholders: true,
            navmesh: false,
            dimensions: true,
            follow_player: false,
            orientation: true,
            probes: false,
            character_collision: false,
            play_collision: false,
        }
    }
}

/// Folds one frame's part durations into the smoothed statistics (an
/// exponential average, so the overlay is readable while it updates).
pub fn smooth_frame_parts(old: [f32; 3], new: [std::time::Duration; 3]) -> [f32; 3] {
    let mut out = old;
    for (o, n) in out.iter_mut().zip(new) {
        let ms = n.as_secs_f32() * 1000.0;
        *o = if *o == 0.0 || !o.is_finite() {
            ms
        } else {
            *o * 0.9 + ms * 0.1
        };
    }
    out
}

/// A transient notification ("toast") shown in the corner of the viewport.
#[derive(Clone, Debug)]
pub struct Toast {
    /// Text.
    pub text: String,
    /// Severity.
    pub level: LogLevel,
    /// When it was created.
    pub at: Instant,
}

/// A box-selection drag in the viewport.
#[derive(Clone, Copy, Debug)]
pub struct Marquee {
    /// Start (screen points).
    pub start: Pos2,
    /// Current corner.
    pub end: Pos2,
    /// Add to the existing selection.
    pub additive: bool,
}

/// All GUI state.
#[derive(Debug)]
pub struct UiState {
    /// Dock layout.
    pub dock: DockState<Tab>,
    /// Active gizmo mode.
    pub gizmo_mode: GizmoMode,
    /// Gizmo orientation.
    pub gizmo_space: GizmoSpace,
    /// Viewport overlays.
    pub view: ViewOptions,
    /// The light probe overlay's cached data and geometry.
    pub probe_view: super::probe_view::ProbeView,
    /// Open script documents by path.
    pub scripts: BTreeMap<String, ScriptDoc>,
    /// Open animation graphs by path (see `gui::anim_graph_ui`).
    pub anim_graphs: BTreeMap<String, super::anim_graph_ui::GraphDoc>,
    /// Open material graphs by path (see `gui::material_graph_ui`).
    pub material_graphs: BTreeMap<String, super::material_graph_ui::GraphDoc>,
    /// Open sequences by path (see `gui::sequence_ui`).
    pub sequences: BTreeMap<String, super::sequence_ui::SequenceDoc>,
    /// The timeline shown last: the inspector's key buttons key into it.
    pub active_sequence: Option<String>,
    /// A timeline was drawn this frame (else the sequence preview ends).
    pub sequence_shown: bool,
    /// The view through the previewed sequence's camera cuts, when its timeline locks the
    /// viewport to them.
    pub sequence_camera: Option<ember_runtime::renderer::CameraDesc>,
    /// A sequence render running in the background (File → Render Sequence…).
    pub sequence_render: Option<super::sequence_render::RenderTask>,
    /// Status message: (text, is_error, when).
    pub status: Option<(String, bool, Instant)>,
    /// Floating dock windows whose Dock button was clicked (see
    /// `gui::float_windows`).
    pub dock_window_requests: Vec<egui_dock::SurfaceIndex>,
    /// A lighting bake was running last frame (its end replaces the "Baking…"
    /// status with the outcome).
    pub lighting_bake_running: bool,
    /// A lightmap bake was running last frame (its end shows the outcome).
    pub lightmap_bake_running: bool,
    /// Toasts.
    pub toasts: Vec<Toast>,
    /// The game's runtime error count when the error banner was closed
    /// (see `gui::error_banner`); 0 outside play mode.
    pub error_banner_dismissed: u64,
    /// Open dialog.
    pub dialog: Option<Dialog>,
    /// A dialog that replaces the one closing this frame (the export result page
    /// handing over to Project Settings).
    pub pending_dialog: Option<Dialog>,
    /// Viewport rectangle in points.
    pub viewport_rect: Rect,
    /// Viewport size in physical pixels.
    pub viewport_pixels: (u32, u32),
    /// The window's display scale factor: the running game sees the view in
    /// logical pixels (physical / this), like in the exported player.
    pub game_scale: f32,
    /// Keyboard/mouse go to the running game.
    pub game_input: bool,
    /// The game is paused because the editor window went to the
    /// background (see [`super::commands::window_focus_changed`]); it
    /// resumes when the window comes back.
    pub focus_paused: bool,
    /// When (egui seconds) a text field last had the keyboard: Backspace
    /// right after leaving one (a search box) is meant for the text, never
    /// to delete objects (see `commands::backspace_meant_for_text`).
    pub text_focus_at: Option<f64>,
    /// When (egui seconds) the "Click to control the game" hint last appeared: it shows
    /// for [`super::viewport::CONTROL_HINT_SECONDS`] after play starts or the game lets go
    /// of the input, then fades, so it is not baked into every capture of the game (the
    /// status bar keeps saying it). `None` while the hint does not apply.
    pub control_hint_since: Option<f64>,
    /// The click that gave the game the input (a click into the view, or
    /// the Play button's) is still in flight: its release is not the
    /// game's either (the focus click never fires a weapon) and it does
    /// not take the input back as a click elsewhere. A click on one of the
    /// game's own buttons is passed on instead (see `viewport`).
    pub capture_click: bool,
    /// The handover click that pressed a game button: a quit it causes is
    /// held back (see `handover_click`).
    pub handover_click: super::handover_click::HandoverClick,
    /// Keeps keys held for the game out of the editor after it loses them.
    pub input_guard: super::input_guard::InputGuard,
    /// Active gizmo drag: (drag, entity) for each moved root.
    pub drag: Option<Vec<(GizmoDrag, EntityId)>>,
    /// Gizmo axis under the cursor.
    pub hovered_axis: Option<Axis>,
    /// Gizmo axis that was under the cursor when the left button went down.
    pub press_axis: Option<Axis>,
    /// Local (unscaled) bounds of the primary selection, refreshed each frame
    /// by the app (needed by the resize tool).
    pub primary_bounds: Option<(Vec3, Vec3)>,
    /// Inspector state.
    pub inspector: InspectorState,
    /// Deferred actions.
    pub actions: Vec<Action>,
    /// Console filters.
    pub console: ConsoleState,
    /// Asset browser state.
    pub assets: AssetBrowserState,
    /// The LUT pickers' candidates among the project files.
    pub lut_files: super::lut_files::LutFiles,
    /// Hierarchy state.
    pub hierarchy: HierarchyState,
    /// Viewport texture to display.
    pub viewport_texture: Option<egui::TextureId>,
    /// The scene renderer is still starting (on a worker thread at launch): the scene
    /// view says so instead of showing an empty image.
    pub renderer_starting: bool,
    /// The quad layout's panes as laid out this frame (see `gui::quad_view`).
    pub quad: super::quad_view::QuadPanes,
    /// The animation graph panel's preview picture (see `gui::anim_preview_ui`).
    pub anim_preview: super::anim_preview_ui::PreviewFrame,
    /// The Retarget Animations window (see `gui::retarget_ui`).
    pub retarget: Option<super::retarget_ui::RetargetWindow>,
    /// The Retarget Animations window's preview picture.
    pub retarget_preview: super::anim_preview_ui::PreviewFrame,
    /// Box selection in progress.
    pub marquee: Option<Marquee>,
    /// Preferences.
    pub prefs: Prefs,
    /// Preferences changed since the last save.
    pub prefs_dirty: bool,
    /// Preferences changed in a way that should be saved at once.
    pub prefs_save_now: bool,
    /// The preferences file and what it held when last read or saved, so
    /// saves merge with other editors' changes (see `gui::prefs_file`).
    pub prefs_file: super::prefs_file::PrefsFile,
    /// Scripts opened in the external editor (to notice its saves).
    pub external_watch: super::external_editor::ExternalWatch,
    /// Code editors found installed (`None` until Preferences looks).
    pub detected_editors: Option<Vec<super::external_editor::DetectedEditor>>,
    /// The Spark extension install started from Preferences.
    pub extension_install: super::external_editor::ExtensionInstall,
    /// The Profiler window's selection and options.
    pub profiler: super::profiler_panel::ProfilerUi,
    /// The Connections panel's list and filter.
    pub connections: super::connections_panel::ConnectionsUi,
    /// The Saves panel's selection and cached slot list.
    pub saves: super::saves_panel::SavesUi,
    /// The Test Runner's test list and results.
    pub tests: super::test_panel::TestsUi,
    /// Pictures of the documentation window.
    pub doc_images: super::doc_images::DocImages,
    /// Who asked to read the system clipboard this frame (the app reads it
    /// after the frame, see `clipboard_text`).
    pub clipboard_wanted: Option<String>,
    /// The system clipboard's text, read for the requester named first
    /// (empty when the clipboard holds no text).
    pub clipboard_text: Option<(String, String)>,
    /// Command palette (Ctrl+P) state.
    pub palette: Option<PaletteState>,
    /// Smoothed frame time in milliseconds (viewport statistics).
    pub frame_ms: f32,
    /// Smoothed CPU time of the frame's three parts in milliseconds:
    /// editor work up to the scene draw (selection bounds, panels, the UI
    /// layout), drawing the scene, and drawing the UI and presenting (see
    /// [`smooth_frame_parts`]).
    pub frame_parts: [f32; 3],
    /// Draw calls, triangles and GPU pass timings of the last viewport
    /// frame (updated while the statistics overlay is shown).
    pub render_stats: Option<ember_runtime::renderer::FrameStats>,
    /// Models the viewport is loading in the background (shown in the status bar).
    pub model_loads: Vec<ember_runtime::render::ModelLoad>,
    /// Asset path being dragged (from the asset browser).
    pub dragging_asset: Option<String>,
    /// The Starter Content panel.
    pub library: super::library::LibraryState,
    /// The interactive tutorial (Help → Interactive Tutorial).
    pub tour: super::tour::TourState,
    /// Last known pointer position over the viewport (drop target).
    pub viewport_hover: Option<Pos2>,
    /// Entity whose name is being edited inline in the hierarchy.
    pub renaming: Option<(EntityId, String)>,
    /// Copy buffer used when the system clipboard is unavailable.
    pub clipboard: Option<String>,
    /// Per-component value clipboard (component name, JSON).
    pub component_clipboard: Option<(String, serde_json::Value)>,
    /// Linked prefab UI state (cached overrides).
    pub prefab: super::prefab_ui::PrefabUi,
    /// Size of the egui screen in points (for dialogs).
    pub screen: EVec2,
    /// A scene-settings edit is in progress (one undo step per interaction).
    pub inspector_world_editing: bool,
    /// Tab focus/open requests, applied after the dock is drawn (panels
    /// run while the dock is borrowed).
    pub tab_requests: Vec<Tab>,
    /// Tabs to close after the dock is drawn.
    pub tab_close_requests: Vec<Tab>,
    /// The full layout while the scene view is maximized.
    pub maximized: Option<DockState<Tab>>,
    /// Where each panel last sat in the dock, so closing one and showing
    /// it again from the View menu puts it back there (see
    /// `gui::layouts::remember_homes`).
    pub panel_homes: Vec<(Tab, super::layouts::PanelHome)>,
    /// The custom size typed in the game view size menu.
    pub custom_game_size: (u32, u32),
    /// A dock tab title was double-clicked: maximize that panel (or restore)
    /// once the dock is drawn.
    pub maximize_request: Option<Tab>,
    /// No layout was saved for this project: the first frame chooses one
    /// for the screen size (see `gui::layouts::auto_choose`).
    pub layout_auto: bool,
    /// Progress of the automatic layout (see `gui::layouts::auto_choose`).
    pub layout_auto_state: super::layouts::AutoLayout,
    /// This frame's dock tab buttons (see `gui::layouts::reveal_active_tabs`).
    pub dock_tab_rects: Vec<(Tab, Rect)>,
    /// The tabs that were active in their tab bars last frame.
    pub dock_active: Vec<Tab>,
    /// The dock tab the user clicked this frame: its panel opens if it was
    /// collapsed.
    pub expand_request: Option<Tab>,
    /// Panels collapsed to their tab bar (see [`super::dock_fit`]).
    pub collapsed_panels: Vec<super::dock_fit::Collapsed>,
    /// Tabs drawn as an icon only this frame (their tab bar is too narrow).
    pub compact_tabs: Vec<Tab>,
    /// Characters of its name each compact document tab keeps (see
    /// [`super::dock_fit::document_name_chars`]).
    pub compact_name_chars: Vec<(Tab, usize)>,
    /// Each tab's button width with its full title (measured when drawn so).
    pub tab_full_widths: Vec<(Tab, f32)>,
    /// Close buttons, names and hover of the dock's tab bars.
    pub tab_bars: super::dock_fit::TabBars,
    /// Script debugger panel state.
    pub debug: super::debugger::DebugUi,
    /// Game UI handles in the scene view.
    pub ui_tools: super::ui_tools::UiToolsState,
    /// Navmesh overlay cache.
    pub nav_tools: super::nav_tools::NavToolsState,
    /// Vertex/surface snapping state and array-duplicate defaults.
    pub level: super::level_tools::LevelToolState,
    /// Search panel (find in files, usages).
    pub search: super::search_panel::SearchPanelState,
    /// Changed-on-disk banner, autosave errors (see `gui::data_safety`).
    pub safety: super::data_safety::SafetyUi,
    /// Scene-view navigation and level-design aids (ruler, palette,
    /// orbit pivot, blockout handles).
    pub view_tools: super::view_tools::ViewToolsState,
    /// Path point and patrol waypoint dragging (see `gui::spline_edit`).
    pub spline: super::spline_edit::SplineEditState,
    /// Mesh edit mode (see `gui::mesh_edit_ui`).
    pub mesh: super::mesh_edit_ui::MeshEditUi,
    /// The draw-to-create tool (see `gui::draw_tool`).
    pub draw: super::draw_tool::DrawTool,
    /// Which panel owns the keyboard.
    pub focus: super::focus::FocusState,
    /// The effective keymap of the preferences.
    pub keymap: super::keymap::KeymapCache,
    /// The shortcut editor's state (key capture, pending conflict).
    pub keymap_edit: super::keymap_ui::KeymapEditState,
    /// The Input Actions dialog's state.
    pub input_actions: super::input_actions_ui::InputActionsEdit,
    /// The documentation viewer window, when open.
    pub doc_viewer: Option<super::doc_viewer::DocViewer>,
    /// The Rename Symbol window, when open.
    pub rename: Option<super::code_nav::RenameDialog>,
    /// The exported game being zipped (or the last zip made); outlives the
    /// Export dialog (see `export_dialog`).
    pub export_zip: Option<super::export_dialog::ZipJob>,
    /// Rendered previews of materials, models and skies (thumbnails, material inspector).
    pub previews: super::previews::Previews,
    /// The system file dialogs (File → Import); unavailable by default (tests), detected
    /// by the editor app.
    pub native_dialogs: super::native_dialog::NativeDialogs,
    /// The material asset the inspector shows instead of the entity selection.
    pub material_asset: Option<super::material_ui::MaterialAssetEdit>,
    /// The image, HDRI or LUT the inspector shows instead of the entity selection.
    pub texture_asset: Option<super::texture_ui::TextureAssetView>,
    /// The data asset the inspector shows instead of the entity selection.
    pub data_asset: Option<super::data_asset_ui::DataAssetEdit>,
    /// Editor plugins' inspector widgets: what the user did with them this
    /// frame (delivered to the plugins next frame) and fields being edited.
    pub plugins: super::plugins_ui::PluginUi,
}

/// Console filters.
#[derive(Debug)]
pub struct ConsoleState {
    /// Show info messages.
    pub info: bool,
    /// Show warnings.
    pub warn: bool,
    /// Show errors.
    pub error: bool,
    /// Show the `[audio] Playing …` line of every sound the game starts
    /// (off by default: a busy game buries everything else in them; the
    /// toggle shows how many there are).
    pub sounds: bool,
    /// Text filter.
    pub filter: String,
    /// Collapse identical messages (also from different entities) into
    /// one line with a count.
    pub collapse: bool,
    /// Collapsed groups whose entity list is expanded: (level, source,
    /// grouping key).
    pub expanded: std::collections::BTreeSet<(LogLevel, String, String)>,
    /// The line shown in the details pane (same key as `expanded`).
    pub selected: Option<(LogLevel, String, String)>,
    /// Show every message in full (wrapped) instead of its first line.
    pub wrap: bool,
    /// Keep scrolled to the newest entry.
    pub follow: bool,
    /// Log sequence number the user has seen (the tab badge counts newer
    /// errors only).
    pub seen_seq: u64,
}

impl Default for ConsoleState {
    fn default() -> Self {
        Self {
            info: true,
            warn: true,
            error: true,
            sounds: false,
            filter: String::new(),
            collapse: true,
            expanded: Default::default(),
            selected: None,
            wrap: false,
            follow: true,
            seen_seq: 0,
        }
    }
}

/// Asset browser state.
#[derive(Debug, Default)]
pub struct AssetBrowserState {
    /// Current folder ("" = project root).
    pub dir: String,
    /// Search text (searches the whole project when not empty).
    pub filter: String,
    /// Cached file list.
    pub files: Vec<String>,
    /// Cached folder list (including empty folders).
    pub dirs: Vec<String>,
    /// When the list was refreshed.
    pub refreshed: Option<Instant>,
    /// Selected file.
    pub selected: Option<String>,
    /// Tile size in points.
    pub tile: f32,
    /// List (true) or grid (false) view.
    pub list_view: bool,
}

/// Hierarchy state.
#[derive(Debug, Default)]
pub struct HierarchyState {
    /// Name/tag/component filter.
    pub filter: String,
    /// Anchor for Shift-click range selection.
    pub anchor: Option<EntityId>,
    /// Scroll the primary selection into view on the next frame.
    pub reveal: bool,
    /// Scroll this row into view on the next frame instead of the
    /// selection (a folder made active without selecting it).
    pub reveal_target: Option<EntityId>,
    /// Frames the current reveal has scrolled so far: it scrolls again
    /// until the row is fully in view (a row just added lies past the end
    /// the list had last frame), a few times at most.
    pub reveal_tries: u8,
    /// Entities the user collapsed.
    pub collapsed: std::collections::HashSet<EntityId>,
    /// Entities the user expanded that start collapsed (imported models,
    /// prefab instances: see `hierarchy::starts_collapsed`); everything
    /// else not in `collapsed` is expanded.
    pub expanded: std::collections::HashSet<EntityId>,
    /// Entities being dragged.
    pub dragging: Option<Vec<EntityId>>,
    /// The rename (`UiState::renaming`) is typed in a small window over
    /// the scene view instead of the hierarchy row (the hierarchy is
    /// closed, or the scene view maximized).
    pub rename_popup: bool,
    /// The renamed entity's row was drawn this frame.
    pub rename_drawn: bool,
    /// Frames in a row the renamed entity's row was not drawn.
    pub rename_missed: u8,
}

/// Command palette state.
#[derive(Debug, Default)]
pub struct PaletteState {
    /// Query text.
    pub query: String,
    /// Highlighted row.
    pub index: usize,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            dock: default_layout(),
            text_focus_at: None,
            gizmo_mode: GizmoMode::Translate,
            gizmo_space: GizmoSpace::World,
            view: ViewOptions::default(),
            probe_view: super::probe_view::ProbeView::default(),
            scripts: BTreeMap::new(),
            anim_graphs: BTreeMap::new(),
            material_graphs: BTreeMap::new(),
            sequences: BTreeMap::new(),
            active_sequence: None,
            sequence_shown: false,
            sequence_camera: None,
            sequence_render: None,
            status: None,
            lighting_bake_running: false,
            lightmap_bake_running: false,
            dock_window_requests: Vec::new(),
            toasts: Vec::new(),
            error_banner_dismissed: 0,
            dialog: None,
            pending_dialog: None,
            viewport_rect: Rect::from_min_size(Pos2::ZERO, EVec2::new(640.0, 480.0)),
            viewport_pixels: (640, 480),
            game_scale: 1.0,
            game_input: false,
            focus_paused: false,
            control_hint_since: None,
            capture_click: false,
            handover_click: Default::default(),
            input_guard: Default::default(),
            drag: None,
            hovered_axis: None,
            press_axis: None,
            primary_bounds: None,
            inspector: InspectorState::default(),
            actions: Vec::new(),
            console: ConsoleState::default(),
            lut_files: super::lut_files::LutFiles::default(),
            assets: AssetBrowserState {
                tile: 76.0,
                ..Default::default()
            },
            hierarchy: HierarchyState::default(),
            viewport_texture: None,
            renderer_starting: false,
            quad: Default::default(),
            anim_preview: Default::default(),
            retarget: None,
            retarget_preview: Default::default(),
            marquee: None,
            prefs: Prefs::default(),
            prefs_dirty: false,
            prefs_save_now: false,
            prefs_file: Default::default(),
            external_watch: Default::default(),
            detected_editors: None,
            extension_install: Default::default(),
            profiler: Default::default(),
            connections: Default::default(),
            saves: Default::default(),
            tests: Default::default(),
            doc_images: Default::default(),
            clipboard_wanted: None,
            clipboard_text: None,
            palette: None,
            frame_ms: 0.0,
            frame_parts: [0.0; 3],
            render_stats: None,
            model_loads: Vec::new(),
            dragging_asset: None,
            library: Default::default(),
            tour: Default::default(),
            viewport_hover: None,
            renaming: None,
            clipboard: None,
            component_clipboard: None,
            prefab: Default::default(),
            screen: EVec2::new(1280.0, 720.0),
            inspector_world_editing: false,
            tab_requests: Vec::new(),
            tab_close_requests: Vec::new(),
            maximized: None,
            panel_homes: Vec::new(),
            custom_game_size: (1920, 1080),
            layout_auto: false,
            layout_auto_state: Default::default(),
            dock_tab_rects: Vec::new(),
            dock_active: Vec::new(),
            expand_request: None,
            collapsed_panels: Vec::new(),
            compact_tabs: Vec::new(),
            compact_name_chars: Vec::new(),
            tab_full_widths: Vec::new(),
            tab_bars: Default::default(),
            maximize_request: None,
            debug: Default::default(),
            ui_tools: Default::default(),
            nav_tools: Default::default(),
            level: Default::default(),
            search: Default::default(),
            safety: Default::default(),
            view_tools: Default::default(),
            spline: Default::default(),
            mesh: Default::default(),
            draw: Default::default(),
            focus: Default::default(),
            keymap: Default::default(),
            keymap_edit: Default::default(),
            input_actions: Default::default(),
            doc_viewer: None,
            rename: None,
            export_zip: None,
            previews: Default::default(),
            native_dialogs: Default::default(),
            material_asset: None,
            texture_asset: None,
            data_asset: None,
            plugins: Default::default(),
        }
    }
}

impl UiState {
    /// An entity was clicked in the hierarchy or the viewport. An image opened from the
    /// Assets panel gives way to the entity inspector, also when the clicked entity was
    /// already selected and the selection did not change.
    pub fn entity_clicked(&mut self) {
        if let Some(view) = &mut self.texture_asset {
            view.dismiss();
        }
        if let Some(view) = &mut self.data_asset {
            view.dismiss();
        }
    }

    /// Shows a status bar message.
    pub fn status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), false, Instant::now()));
    }

    /// Shows an error in the status bar and as a toast.
    pub fn error(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.toast(LogLevel::Error, msg.clone());
        self.status = Some((msg, true, Instant::now()));
    }

    /// Shows a toast notification.
    pub fn toast(&mut self, level: LogLevel, msg: impl Into<String>) {
        let msg = msg.into();
        // Repeated identical messages refresh the existing toast.
        if let Some(t) = self
            .toasts
            .iter_mut()
            .find(|t| t.text == msg && t.level == level)
        {
            t.at = Instant::now();
            return;
        }
        self.toasts.push(Toast {
            text: msg,
            level,
            at: Instant::now(),
        });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    /// Reports an operation result: errors go to the status bar, successes
    /// show `ok(&value)` when it is not empty.
    pub fn report<T>(
        &mut self,
        r: Result<T, EditorError>,
        ok: impl FnOnce(&T) -> String,
    ) -> Option<T> {
        match r {
            Ok(v) => {
                let msg = ok(&v);
                if !msg.is_empty() {
                    self.status(msg);
                }
                Some(v)
            }
            Err(e) => {
                self.error(e.to_string());
                None
            }
        }
    }

    /// Focuses (or opens) a dock tab once the current frame's dock has
    /// been drawn.
    pub fn focus_tab(&mut self, tab: Tab) {
        self.tab_requests.push(tab);
    }

    /// Opens a tab (deferred like [`UiState::focus_tab`]).
    pub fn open_tab(&mut self, tab: Tab) {
        self.tab_requests.push(tab);
    }

    /// Removes a tab from the dock now, and drops any pending request to
    /// focus it (which would bring it back).
    pub fn close_tab_now(&mut self, tab: &Tab) {
        self.tab_requests.retain(|t| t != tab);
        let path = self
            .dock
            .iter_all_tabs()
            .find(|(_, x)| *x == tab)
            .map(|(p, _)| p);
        if let Some(path) = path {
            self.dock.remove_tab(path);
        }
    }

    /// Applies deferred tab requests.
    pub fn apply_tab_requests(&mut self) {
        for t in std::mem::take(&mut self.tab_close_requests) {
            // A closed script forgets its document, and a tab drawn once
            // more before the close (which reloads a missing document and
            // asks to open itself again) stays closed.
            if let Tab::Script(p) = &t {
                self.scripts.remove(p);
            }
            if let Tab::AnimGraph(p) = &t {
                self.anim_graphs.remove(p);
            }
            if let Tab::MaterialGraph(p) = &t {
                self.material_graphs.remove(p);
            }
            if let Tab::Sequence(p) = &t {
                self.sequences.remove(p);
            }
            self.tab_requests.retain(|r| *r != t);
            let path = self
                .dock
                .iter_all_tabs()
                .find(|(_, x)| **x == t)
                .map(|(p, _)| p);
            if let Some(path) = path {
                self.dock.remove_tab(path);
            }
        }
        for t in std::mem::take(&mut self.tab_requests) {
            self.focus_tab_now(t);
        }
        // A closed panel no longer owns the keyboard.
        super::focus::validate_scope(self);
    }

    /// [`Self::focus_tab_now`] for tests in other modules.
    #[cfg(test)]
    pub(crate) fn focus_tab_now_for_tests(&mut self, tab: Tab) {
        self.focus_tab_now(tab);
    }

    fn focus_tab_now(&mut self, tab: Tab) {
        // A panel brought forward on purpose also gets the keyboard.
        self.focus.scope = Some(tab.clone());
        let found = self
            .dock
            .iter_all_tabs()
            .find(|(_, t)| **t == tab)
            .map(|(p, _)| p);
        if let Some(path) = found {
            let _ = self.dock.set_active_tab(path);
            self.dock.set_focused_node_and_surface(path.node_path());
        } else {
            self.open_tab_now(tab);
        }
    }

    /// Opens a tab in a sensible place: scripts next to the scene view,
    /// panels in the leaf that hosts the most similar panel.
    pub(crate) fn open_tab_now(&mut self, tab: Tab) {
        if self.dock.iter_all_tabs().any(|(_, t)| *t == tab) {
            self.focus_tab_now(tab);
            return;
        }
        // A panel closed earlier goes back where it was.
        if self.maximized.is_none()
            && super::layouts::restore_home(&mut self.dock, &self.panel_homes, &tab)
        {
            self.focus_tab_now(tab);
            return;
        }
        let near = match &tab {
            Tab::Script(_) | Tab::AnimGraph(_) | Tab::MaterialGraph(_) | Tab::Scene => {
                Some(Tab::Scene)
            }
            Tab::Inspector | Tab::World | Tab::Debug | Tab::History => Some(Tab::Inspector),
            Tab::Assets
            | Tab::Console
            | Tab::Search
            | Tab::Library
            | Tab::Profiler
            | Tab::Sequence(_)
            | Tab::Connections
            | Tab::Saves
            | Tab::Tests => Some(Tab::Console),
            // Beside the scene view, so a tutorial is read while it is done.
            Tab::Hierarchy | Tab::Docs => None,
        };
        let target = near.and_then(|n| {
            self.dock
                .iter_all_tabs()
                .find(|(_, t)| {
                    **t == n
                        || matches!(
                            (&n, t),
                            (
                                Tab::Scene,
                                Tab::Script(_) | Tab::AnimGraph(_) | Tab::MaterialGraph(_)
                            )
                        )
                })
                .map(|(p, _)| p.node_path())
        });
        match target {
            Some(node) => {
                if let Ok(leaf) = self.dock.leaf_mut(node) {
                    leaf.append_tab(tab.clone());
                }
                self.focus_tab_now(tab);
            }
            None => {
                // No related panel is open: dock it on its usual side of the
                // scene view (hierarchy left, inspector right, assets and
                // console below) instead of in whatever leaf comes first.
                let scene = self
                    .dock
                    .iter_all_tabs()
                    .find(|(_, t)| {
                        matches!(
                            t,
                            Tab::Scene | Tab::Script(_) | Tab::AnimGraph(_) | Tab::MaterialGraph(_)
                        )
                    })
                    .map(|(p, _)| p.node_path())
                    .filter(|p| p.surface == egui_dock::SurfaceIndex::main());
                match scene {
                    Some(np) => {
                        let tree = self.dock.main_surface_mut();
                        let tabs = vec![tab.clone()];
                        let _ = match &tab {
                            Tab::Hierarchy => tree.split_left(np.node, 0.2, tabs),
                            Tab::Inspector | Tab::World | Tab::Debug => {
                                tree.split_right(np.node, 0.75, tabs)
                            }
                            Tab::Docs => {
                                let width = tree[np.node].rect().map_or(f32::NAN, |r| r.width());
                                tree.split_right(np.node, docs_split(width), tabs)
                            }
                            _ => tree.split_below(np.node, 0.7, tabs),
                        };
                        self.focus_tab_now(tab);
                    }
                    None => self.dock.push_to_first_leaf(tab),
                }
            }
        }
    }

    /// Maximizes the scene view (hiding every other panel) or restores the
    /// previous layout.
    pub fn toggle_maximize(&mut self) {
        self.toggle_maximize_tab(Tab::Scene);
    }

    /// Maximizes `tab` (double-clicking its title does this) or, while a
    /// panel is maximized, restores the previous layout.
    pub fn toggle_maximize_tab(&mut self, tab: Tab) {
        match self.maximized.take() {
            Some(layout) => self.dock = layout,
            None if self.has_tab(&tab) => {
                let full = std::mem::replace(&mut self.dock, DockState::new(vec![tab]));
                self.maximized = Some(full);
            }
            None => {}
        }
        super::focus::validate_scope(self);
    }

    /// Resets the dock layout (keeping open script and graph tabs).
    pub fn reset_layout(&mut self) {
        let scripts: Vec<Tab> = self
            .dock
            .iter_all_tabs()
            .filter(|(_, t)| t.is_document())
            .map(|(_, t)| t.clone())
            .collect();
        self.dock = super::layouts::default_layout_for(self.screen);
        for s in scripts {
            self.open_tab_now(s);
        }
        super::focus::validate_scope(self);
    }

    /// Is any tab of this kind open?
    pub fn has_tab(&self, tab: &Tab) -> bool {
        self.dock.iter_all_tabs().any(|(_, t)| t == tab)
    }

    /// Is `tab` asked to open (or come forward) on the next frame?
    pub fn tab_requested(&self, tab: &Tab) -> bool {
        self.tab_requests.contains(tab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_docs_column_is_a_reading_width() {
        // A wide scene view: 38%, at most 480 px.
        let f = docs_split(1600.0);
        assert!(((1.0 - f) * 1600.0 - 480.0).abs() < 0.5);
        let f = docs_split(1000.0);
        assert!(((1.0 - f) * 1000.0 - 380.0).abs() < 0.5);
        // Narrow: 340 px, but never more than half.
        let f = docs_split(600.0);
        assert!((f - 0.5).abs() < 1e-6 || (1.0 - f) * 600.0 <= 340.5);
        assert_eq!(docs_split(f32::NAN), 0.6);
    }

    #[test]
    fn frame_parts_start_exact_then_smooth() {
        use std::time::Duration;
        let ms = Duration::from_millis;
        let first = smooth_frame_parts([0.0; 3], [ms(2), ms(8), ms(20)]);
        assert_eq!(first, [2.0, 8.0, 20.0]);
        let next = smooth_frame_parts(first, [ms(12), ms(8), ms(20)]);
        assert!((next[0] - 3.0).abs() < 1e-4 && next[1] == 8.0, "{next:?}");
        let healed = smooth_frame_parts([f32::NAN, 1.0, 1.0], [ms(5), ms(1), ms(1)]);
        assert_eq!(healed[0], 5.0, "a broken value restarts from the sample");
    }

    #[test]
    fn default_layout_has_every_panel() {
        let ui = UiState::default();
        for t in [
            Tab::Scene,
            Tab::Hierarchy,
            Tab::Inspector,
            Tab::World,
            Tab::Assets,
            Tab::Library,
            Tab::Console,
        ] {
            assert!(ui.has_tab(&t), "{t:?} in the default layout");
        }
    }

    #[test]
    fn open_tab_puts_scripts_next_to_scene_and_dedups() {
        let mut ui = UiState::default();
        ui.open_tab(Tab::Script("scripts/a.spk".into()));
        ui.open_tab(Tab::Script("scripts/a.spk".into()));
        ui.apply_tab_requests();
        let count = ui
            .dock
            .iter_all_tabs()
            .filter(|(_, t)| matches!(t, Tab::Script(_)))
            .count();
        assert_eq!(count, 1);
        let scene_node = ui
            .dock
            .iter_all_tabs()
            .find(|(_, t)| **t == Tab::Scene)
            .unwrap()
            .0
            .node_path();
        let script_node = ui
            .dock
            .iter_all_tabs()
            .find(|(_, t)| matches!(t, Tab::Script(_)))
            .unwrap()
            .0
            .node_path();
        assert_eq!(scene_node, script_node);
    }

    #[test]
    fn closed_panels_reopen_and_layout_resets() {
        let mut ui = UiState::default();
        let (path, _) = ui
            .dock
            .iter_all_tabs()
            .find(|(_, t)| **t == Tab::Console)
            .unwrap();
        ui.dock.remove_tab(path);
        assert!(!ui.has_tab(&Tab::Console));
        ui.focus_tab(Tab::Console);
        ui.apply_tab_requests();
        assert!(ui.has_tab(&Tab::Console));
        ui.open_tab(Tab::Script("scripts/b.spk".into()));
        ui.apply_tab_requests();
        ui.reset_layout();
        assert!(ui.has_tab(&Tab::Script("scripts/b.spk".into())));
    }

    #[test]
    fn reopened_hierarchy_docks_left_of_the_scene() {
        let mut ui = UiState::default();
        let (path, _) = ui
            .dock
            .iter_all_tabs()
            .find(|(_, t)| **t == Tab::Hierarchy)
            .unwrap();
        ui.dock.remove_tab(path);
        ui.focus_tab(Tab::Hierarchy);
        ui.apply_tab_requests();
        let h = ui
            .dock
            .iter_all_tabs()
            .find(|(_, t)| **t == Tab::Hierarchy)
            .unwrap()
            .0
            .node_path();
        let i = ui
            .dock
            .iter_all_tabs()
            .find(|(_, t)| **t == Tab::Inspector)
            .unwrap()
            .0
            .node_path();
        assert_ne!(h, i, "not stacked into the inspector panel");
    }

    #[test]
    fn maximize_round_trips_the_layout() {
        let mut ui = UiState::default();
        ui.toggle_maximize();
        assert!(ui.has_tab(&Tab::Scene) && !ui.has_tab(&Tab::Inspector));
        ui.toggle_maximize();
        assert!(ui.has_tab(&Tab::Inspector) && ui.maximized.is_none());
    }

    #[test]
    fn prefs_sanitize_and_recent() {
        let mut p = Prefs {
            ui_scale: f32::NAN,
            camera_speed: 1e9,
            ..Default::default()
        };
        p.sanitize();
        assert_eq!(p.ui_scale, 1.0);
        assert_eq!(p.camera_speed, 50.0);
        let dir = tempfile::tempdir().unwrap();
        p.touch_recent(dir.path());
        p.touch_recent(dir.path());
        assert_eq!(p.recent_projects.len(), 1);
    }

    #[test]
    fn prefs_drop_unknown_export_targets() {
        let mut p: Prefs = serde_json::from_value(serde_json::json!({
            "export_target": "beos",
            "export_players": {"windows": "/p/ember-player.exe", "amiga": "/x", "macos": ""},
        }))
        .unwrap();
        p.sanitize();
        assert_eq!(p.export_target, None);
        assert_eq!(p.export_players.len(), 1);
        assert!(p.export_players.contains_key("windows"));
        // Older prefs files without the fields still load.
        let old: Prefs = serde_json::from_value(serde_json::json!({"ui_scale": 1.2})).unwrap();
        assert!(old.export_players.is_empty());
    }

    #[test]
    fn pieces_face_away_from_the_camera_even_with_an_old_saved_default() {
        // Older prefs saved `place_facing_camera: false` because that was
        // the default; it was never a choice, so it must not stick.
        let old: Prefs =
            serde_json::from_value(serde_json::json!({"place_facing_camera": false})).unwrap();
        assert!(!old.place_world_aligned);
        let chosen: Prefs =
            serde_json::from_value(serde_json::json!({"place_world_aligned": true})).unwrap();
        assert!(chosen.place_world_aligned);
    }

    #[test]
    fn session_round_trips_through_json() {
        let s = ProjectSession {
            layout: Some(default_layout()),
            camera: Some([1.0, 2.0, 3.0, 0.5, 0.2, 10.0]),
            camera_ortho: true,
            view: ViewOptions::default(),
            asset_dir: "scripts".into(),
            docs_page: Some("getting-started.md".into()),
            panes: Some(crate::core::view_panes::PaneSession {
                quad: true,
                active: 2,
                cameras: [crate::camera::EditorCamera::default().bookmark(); 4],
            }),
            game_resolution: crate::core::game_resolution::GameResolution::Aspect { w: 4, h: 3 },
        };
        let text = ron::to_string(&s).unwrap();
        let back: ProjectSession = ron::from_str(&text).unwrap();
        assert_eq!(back.asset_dir, "scripts");
        assert_eq!(back.docs_page.as_deref(), Some("getting-started.md"));
        assert_eq!(back.panes.map(|p| (p.quad, p.active)), Some((true, 2)));
        assert!(back.layout.is_some());
        assert!(back.camera_ortho);
        assert_eq!(
            back.game_resolution,
            crate::core::game_resolution::GameResolution::Aspect { w: 4, h: 3 },
            "the game view's size is kept per project"
        );
        // Sessions saved before orthographic views existed still load.
        let old: ProjectSession = ron::from_str("(asset_dir: \"a\")").unwrap();
        assert!(!old.camera_ortho && old.view.dimensions);
        assert_eq!(old.game_resolution, Default::default());
    }
}
