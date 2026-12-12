//! Editor commands: every user-facing operation in one place, shared by the
//! menus, keyboard shortcuts and the command palette, so a command always
//! has the same name, shortcut and behaviour wherever it is invoked.

use egui::{Key, KeyboardShortcut, Modifiers, Ui};
use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::core::{
    AudioSource, BlockoutShape, BodyType, Camera, CharacterController, Collider, ColliderShape,
    DirectionalLight, EntityId, Material, MeshRenderer, PointLight, Primitive, RigidBody, Script,
    SpotLight, Tags, Transform, World,
};

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::lighting::{AreaLight, AreaLightShape, IrradianceVolume};
use ember_runtime::core::render_features::{PostProcessVolume, ReflectionProbe};

use super::icons;
use super::mesh_edit_ui::MeshCmd;
use super::modal_transform::{self, ModalKind};
use super::place_palette::Placement;
use super::state::{Action, Dialog, PendingAction, Tab, UiState};
use super::view_tools::ViewCmd;
use crate::camera::AxisView;
use crate::core::arrange::Arrange;
use crate::core::light_defaults::NewLightKind;
use crate::core::placement::{Nest, apply_nest};
use crate::core::{EditorCore, EditorError};
use crate::gizmo::{GizmoMode, GizmoSpace};

/// A named editor command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Save the scene (or the focused script).
    Save,
    /// Save every modified script and the scene (or the prefab being
    /// edited).
    SaveAll,
    /// Save the scene under a new path.
    SaveAs,
    /// Replace the open document with its file on disk (undoable).
    ReloadFromDisk,
    /// Offer the unsaved work of sessions that crashed.
    RecoverWork,
    /// New scene.
    NewScene,
    /// New script.
    NewScript,
    /// Export the game.
    Export,
    /// Import files from outside the project.
    Import,
    /// New material asset.
    NewMaterial,
    /// New animation graph asset.
    NewAnimGraph,
    /// Open the Retarget Animations window (one model's clips on another's skeleton).
    RetargetAnimations,
    /// New material graph asset (node material).
    NewMaterialGraph,
    /// New material function asset (a reusable piece of graphs, or a material layer).
    NewMaterialFunction,
    /// New sequence asset (cinematic timeline).
    NewSequence,
    /// New data asset (values of a script struct).
    NewDataAsset,
    /// Render a sequence to an image sequence or a video.
    RenderSequence,
    /// Quit.
    Quit,
    /// Undo.
    Undo,
    /// Redo.
    Redo,
    /// Copy selection.
    Copy,
    /// Cut selection.
    Cut,
    /// Paste at the root.
    Paste,
    /// Paste as children of the primary selection.
    PasteAsChild,
    /// Duplicate selection.
    Duplicate,
    /// Delete selection.
    Delete,
    /// Select everything.
    SelectAll,
    /// Clear the selection.
    Deselect,
    /// Rename the primary selection.
    Rename,
    /// Hide or show the selected entities' meshes.
    ToggleVisibility,
    /// Frame the selection.
    Frame,
    /// Show only the selection in the scene view (local view), or leave it.
    LocalView,
    /// Group the selection under a new empty entity.
    Group,
    /// Create an empty hierarchy folder.
    NewFolder,
    /// Move the selection into a new hierarchy folder.
    MoveToNewFolder,
    /// Make the selected folder the active folder new objects go into.
    SetActiveFolder,
    /// Clear the active folder: new objects go to the scene root again.
    ClearActiveFolder,
    /// Lock the selection against viewport picking, or unlock it.
    ToggleLock,
    /// Mark the selection as selection roots (a click on a part selects
    /// the whole), or clear the mark.
    ToggleSelectAsGroup,
    /// Align selection X to the primary.
    AlignX,
    /// Align selection Y to the primary.
    AlignY,
    /// Align selection Z to the primary.
    AlignZ,
    /// Distribute selection evenly along X.
    DistributeX,
    /// Distribute selection evenly along Y.
    DistributeY,
    /// Distribute selection evenly along Z.
    DistributeZ,
    /// Drop the selection onto the surface below.
    DropToFloor,
    /// Round the selection's origins (pivots) to the move snap grid.
    SnapToGrid,
    /// Rest the selection on the surface below it, turned to its slope.
    AlignToSurface,
    /// Start playing with the player placed at the camera's view.
    PlayFromHere,
    /// Maximize / restore the scene view.
    ToggleMaximize,
    /// Toggle play mode.
    PlayToggle,
    /// Stop play mode.
    Stop,
    /// Pause / resume.
    Pause,
    /// Advance one frame.
    Step,
    /// Toggle pausing the game while the editor window is in the
    /// background (off by default, like Unity).
    TogglePauseOnFocusLoss,
    /// Move gizmo.
    ToolMove,
    /// Rotate gizmo.
    ToolRotate,
    /// Scale gizmo.
    ToolScale,
    /// Resize (bounding-box faces) gizmo.
    ToolResize,
    /// Modal move: follow the mouse, X/Y/Z lock, type a distance.
    ModalMove,
    /// Modal rotate: turn with the mouse, X/Y/Z lock, type degrees.
    ModalRotate,
    /// Modal scale: scale with the mouse, X/Y/Z lock, type a factor.
    ModalScale,
    /// Toggle world/local space.
    ToggleSpace,
    /// Toggle snapping.
    ToggleSnap,
    /// Halve the active tool's snap step.
    SnapStepHalve,
    /// Double the active tool's snap step.
    SnapStepDouble,
    /// Toggle surface snapping of the move gizmo's centre handle.
    ToggleSurfaceSnap,
    /// Close every open row of the hierarchy.
    CollapseAll,
    /// Close every hierarchy row but the ones leading to the selection.
    CollapseOthers,
    /// Switch the hierarchy between its normal and compact row height.
    ToggleCompactHierarchy,
    /// Toggle turning dropped and surface-snapped objects' up axis to the
    /// surface normal.
    ToggleSurfaceAlign,
    /// Toggle snapping moved objects to their neighbours' faces and edges.
    ToggleObjectSnap,
    /// Turn the prop scatter brush on or off.
    ScatterTool,
    /// Turn the mesh paint tool (vertex colours, textures) on or off.
    PaintTool,
    /// Duplicate the selection several times with an offset.
    DuplicateArray,
    /// Save the selected prefab instance as a variant of its prefab.
    CreatePrefabVariant,
    /// Lock or unlock the children of the selected prefab instance
    /// (Godot's Editable Children).
    EditableChildren,
    /// Open the command palette.
    Palette,
    /// Reset the dock layout.
    ResetLayout,
    /// Switch to the compact (big scene view) layout.
    CompactLayout,
    /// Collapse the panel under the scene view to its tabs, or open it again.
    ToggleBottomPanel,
    /// Save the current dock layout under a name.
    SaveLayoutAs,
    /// Preferences window.
    Preferences,
    /// Shortcut list.
    Shortcuts,
    /// The project's input actions.
    InputActions,
    /// The project's settings (name, version, Escape menu).
    ProjectSettings,
    /// Reload every editor plugin from disk (restarting stopped ones).
    ReloadPlugins,
    /// Toggle grid.
    ToggleGrid,
    /// Toggle viewport statistics.
    ToggleStats,
    /// Draw every collider while the game runs (solid, trigger, deadly).
    ToggleCollisionShapes,
    /// Toggle per-draw GPU timings in the statistics.
    ToggleDrawTiming,
    /// Toggle the game UI preview in the edit view.
    ToggleGameUi,
    /// Toggle the navmesh overlay.
    ToggleNavMesh,
    /// Toggle the light probe overlay (irradiance volume probes and reflection probes).
    ToggleLightProbes,
    /// Bake the scene's navmesh.
    NavBake,
    /// Delete the scene's baked navmesh.
    NavClear,
    /// Fit every navmesh surface's bake box to the scene's geometry.
    NavFitBounds,
    /// Add a point to the selected path after its selected point.
    SplineAddPoint,
    /// Put every point of the selected path on the surface under it.
    SplineDropToGround,
    /// Create a path starting at the selected object and make it follow it.
    NewPathForSelection,
    /// Add a waypoint to the selected object's patrol.
    PatrolAddWaypoint,
    /// Size the selected UI image to its texture.
    UiNativeSize,
    /// Apply an anchor preset to the selected UI element: `(preset, also set the pivot,
    /// also move it onto the anchors)`. Picked from a grid, so it is not in [`Command::ALL`].
    UiAnchorPreset(ember_runtime::ui::layout::AnchorPreset, bool, bool),
    /// Toggle the live particle preview of the edited scene.
    ToggleParticlePreview,
    /// Switch the Inspector and Scene Settings between the beginner's
    /// Simple view and the full one (see [`super::simple_mode`]).
    ToggleSimpleInspector,
    /// Recapture every reflection probe (after their surroundings changed).
    BakeReflectionProbes,
    /// Bake every active irradiance volume of the scene.
    BakeLighting,
    /// Stop the running lighting bake.
    CancelLightingBake,
    /// Bake the scene's lightmaps (meshes with Lightmapped on).
    BakeLightmaps,
    /// Stop the running lightmap bake.
    CancelLightmapBake,
    /// Show the scene viewport.
    ShowScene,
    /// Show the hierarchy.
    ShowHierarchy,
    /// Show the inspector.
    ShowInspector,
    /// Show scene settings.
    ShowWorld,
    /// Show the asset browser.
    ShowAssets,
    /// Focus the Starter Content panel (built-in models, materials, sounds, music).
    ShowStarterContent,
    /// Show the console.
    ShowConsole,
    /// Debugger: continue the paused script.
    DebugContinue,
    /// Debugger: run to the next line of the paused function.
    DebugStepOver,
    /// Debugger: run to the next line, entering calls.
    DebugStepInto,
    /// Debugger: run until the paused function returns.
    DebugStepOut,
    /// Debugger: pause at the next script line.
    DebugPause,
    /// Debugger: toggle the breakpoint on the script editor's cursor line.
    DebugToggleBreakpoint,
    /// Show the Debug panel.
    ShowDebug,
    /// Show the Profiler window (frame timeline, call tree, hot spots).
    ShowProfiler,
    /// Show the Connections panel (every signal connection of the scene
    /// and the prefabs).
    ShowConnections,
    /// Show the Saves panel (the play-mode save slots and preferences, and
    /// the running game's working save).
    ShowSaves,
    /// Show the Test Runner panel (the project's Spark tests).
    ShowTests,
    /// Run every Spark test of the project.
    RunAllTests,
    /// Run the Spark tests of the script open in the editor.
    RunScriptTests,
    /// Show the Undo History panel (every step; click one to go back to it).
    ShowHistory,
    /// Start or stop recording profiler frames.
    ProfilerRecord,
    /// Save the recorded profiler frames as a Chrome/Perfetto trace.
    ProfilerExport,
    /// Close the active script tab (asking about unsaved edits).
    CloseTab,
    /// Open the Getting Started tutorial in the documentation viewer.
    GettingStarted,
    /// Start (or resume) the guided tour of the editor.
    InteractiveTutorial,
    /// Find in the active script.
    Find,
    /// Find and replace in the active script.
    Replace,
    /// Find in every project script.
    FindInFiles,
    /// Replace in every project script, with a preview.
    ReplaceInFiles,
    /// List where the selected asset is used.
    FindUsages,
    /// Script editor: jump to a line (and column).
    GoToLine,
    /// Script editor: go to the definition of the name under the caret.
    GoToDefinition,
    /// Script editor: list every use of the name under the caret in the
    /// project's scripts.
    FindReferences,
    /// Script editor: rename the symbol under the caret everywhere, with a
    /// preview.
    RenameSymbol,
    /// Script editor: show the signature of the call around the caret.
    SignatureHelp,
    /// Script editor: comment or uncomment the selected lines.
    ToggleComment,
    /// Script editor: wrap long lines at the panel's edge (or scroll
    /// sideways).
    ToggleSoftWrap,
    /// Script editor: draw `->`, `!=`, `>=` … as ligatures (never inside
    /// strings or comments).
    ToggleCodeLigatures,
    /// Script editor: delete the selected lines.
    DeleteLine,
    /// Script editor: move the selected lines up one line.
    MoveLineUp,
    /// Script editor: move the selected lines down one line.
    MoveLineDown,
    /// Script editor: copy the selected lines above themselves.
    CopyLineUp,
    /// Script editor: copy the selected lines below themselves.
    CopyLineDown,
    /// Script editor: select the line (again: the next one too).
    SelectLine,
    /// Script editor: select the word, then add the next occurrence as
    /// another cursor.
    SelectNextOccurrence,
    /// A scene-view command (axis views, saved views, ruler, placement
    /// palette, grid height): see [`super::view_tools::ViewCmd`].
    View(ViewCmd),
    /// A mesh editing command (edit mode, element operations, booleans):
    /// see [`super::mesh_edit_ui::MeshCmd`].
    Mesh(MeshCmd),
}

impl Command {
    /// Every command, in palette order.
    pub const ALL: &'static [Command] = &[
        Command::Save,
        Command::SaveAll,
        Command::SaveAs,
        Command::ReloadFromDisk,
        Command::RecoverWork,
        Command::NewScene,
        Command::NewScript,
        Command::NewMaterial,
        Command::NewAnimGraph,
        Command::RetargetAnimations,
        Command::NewMaterialGraph,
        Command::NewMaterialFunction,
        Command::NewSequence,
        Command::NewDataAsset,
        Command::RenderSequence,
        Command::Import,
        Command::Export,
        Command::Undo,
        Command::Redo,
        Command::Copy,
        Command::Cut,
        Command::Paste,
        Command::PasteAsChild,
        Command::Duplicate,
        Command::DuplicateArray,
        Command::Delete,
        Command::SelectAll,
        Command::Deselect,
        Command::Rename,
        Command::ToggleVisibility,
        Command::Frame,
        Command::LocalView,
        Command::Group,
        Command::NewFolder,
        Command::MoveToNewFolder,
        Command::SetActiveFolder,
        Command::ClearActiveFolder,
        Command::ToggleLock,
        Command::ToggleSelectAsGroup,
        Command::AlignX,
        Command::AlignY,
        Command::AlignZ,
        Command::DistributeX,
        Command::DistributeY,
        Command::DistributeZ,
        Command::DropToFloor,
        Command::SnapToGrid,
        Command::AlignToSurface,
        Command::DebugContinue,
        Command::DebugStepOver,
        Command::DebugStepInto,
        Command::DebugStepOut,
        Command::DebugPause,
        Command::DebugToggleBreakpoint,
        Command::PlayToggle,
        Command::Stop,
        Command::PlayFromHere,
        Command::ToggleMaximize,
        Command::Pause,
        Command::Step,
        Command::TogglePauseOnFocusLoss,
        Command::ToolMove,
        Command::ToolRotate,
        Command::ToolScale,
        Command::ToolResize,
        Command::ModalMove,
        Command::ModalRotate,
        Command::ModalScale,
        Command::ToggleSpace,
        Command::ToggleSnap,
        Command::SnapStepHalve,
        Command::SnapStepDouble,
        Command::ToggleSurfaceSnap,
        Command::ToggleSurfaceAlign,
        Command::ToggleObjectSnap,
        Command::ScatterTool,
        Command::PaintTool,
        Command::CreatePrefabVariant,
        Command::EditableChildren,
        Command::CollapseAll,
        Command::CollapseOthers,
        Command::ToggleCompactHierarchy,
        Command::ToggleGrid,
        Command::View(ViewCmd::Axis(AxisView::Top)),
        Command::View(ViewCmd::Axis(AxisView::Front)),
        Command::View(ViewCmd::Axis(AxisView::Right)),
        Command::View(ViewCmd::Axis(AxisView::Bottom)),
        Command::View(ViewCmd::Axis(AxisView::Back)),
        Command::View(ViewCmd::Axis(AxisView::Left)),
        Command::View(ViewCmd::Perspective),
        Command::View(ViewCmd::ToggleOrtho),
        Command::View(ViewCmd::RestoreView(1)),
        Command::View(ViewCmd::RestoreView(2)),
        Command::View(ViewCmd::RestoreView(3)),
        Command::View(ViewCmd::RestoreView(4)),
        Command::View(ViewCmd::RestoreView(5)),
        Command::View(ViewCmd::RestoreView(6)),
        Command::View(ViewCmd::RestoreView(7)),
        Command::View(ViewCmd::RestoreView(8)),
        Command::View(ViewCmd::RestoreView(9)),
        Command::View(ViewCmd::SaveView(1)),
        Command::View(ViewCmd::SaveView(2)),
        Command::View(ViewCmd::SaveView(3)),
        Command::View(ViewCmd::SaveView(4)),
        Command::View(ViewCmd::SaveView(5)),
        Command::View(ViewCmd::SaveView(6)),
        Command::View(ViewCmd::SaveView(7)),
        Command::View(ViewCmd::SaveView(8)),
        Command::View(ViewCmd::SaveView(9)),
        Command::View(ViewCmd::Ruler),
        Command::View(ViewCmd::Dimensions),
        Command::View(ViewCmd::Palette),
        Command::View(ViewCmd::PlaceActive),
        Command::View(ViewCmd::GridUp),
        Command::View(ViewCmd::GridDown),
        Command::View(ViewCmd::GridToSelection),
        Command::View(ViewCmd::PlaceRotate),
        Command::View(ViewCmd::QuadView),
        Command::View(ViewCmd::ShowBakedGi),
        Command::View(ViewCmd::ShowScreenSpaceGi),
        Command::Mesh(MeshCmd::ALL[0]),
        Command::Mesh(MeshCmd::ALL[1]),
        Command::Mesh(MeshCmd::ALL[2]),
        Command::Mesh(MeshCmd::ALL[3]),
        Command::Mesh(MeshCmd::ALL[4]),
        Command::Mesh(MeshCmd::ALL[5]),
        Command::Mesh(MeshCmd::ALL[6]),
        Command::Mesh(MeshCmd::ALL[7]),
        Command::Mesh(MeshCmd::ALL[8]),
        Command::Mesh(MeshCmd::ALL[9]),
        Command::Mesh(MeshCmd::ALL[10]),
        Command::Mesh(MeshCmd::ALL[11]),
        Command::Mesh(MeshCmd::ALL[12]),
        Command::Mesh(MeshCmd::ALL[13]),
        Command::Mesh(MeshCmd::ALL[14]),
        Command::Mesh(MeshCmd::ALL[15]),
        Command::Mesh(MeshCmd::ALL[16]),
        Command::Mesh(MeshCmd::ALL[17]),
        Command::Mesh(MeshCmd::ALL[18]),
        Command::Mesh(MeshCmd::ALL[19]),
        Command::Mesh(MeshCmd::ALL[20]),
        Command::Mesh(MeshCmd::ALL[21]),
        Command::Mesh(MeshCmd::ALL[22]),
        Command::Mesh(MeshCmd::ALL[23]),
        Command::ToggleStats,
        Command::ToggleCollisionShapes,
        Command::ToggleDrawTiming,
        Command::ToggleGameUi,
        Command::ToggleNavMesh,
        Command::ToggleLightProbes,
        Command::NavBake,
        Command::NavClear,
        Command::NavFitBounds,
        Command::SplineAddPoint,
        Command::SplineDropToGround,
        Command::NewPathForSelection,
        Command::PatrolAddWaypoint,
        Command::UiNativeSize,
        Command::ToggleParticlePreview,
        Command::ToggleSimpleInspector,
        Command::BakeReflectionProbes,
        Command::BakeLighting,
        Command::CancelLightingBake,
        Command::BakeLightmaps,
        Command::CancelLightmapBake,
        Command::ShowScene,
        Command::ShowHierarchy,
        Command::ShowInspector,
        Command::ShowWorld,
        Command::ShowAssets,
        Command::ShowStarterContent,
        Command::ShowConsole,
        Command::ShowDebug,
        Command::ShowProfiler,
        Command::ShowConnections,
        Command::ShowSaves,
        Command::ShowTests,
        Command::RunAllTests,
        Command::RunScriptTests,
        Command::ShowHistory,
        Command::ProfilerRecord,
        Command::ProfilerExport,
        Command::Find,
        Command::Replace,
        Command::FindInFiles,
        Command::ReplaceInFiles,
        Command::FindUsages,
        Command::GoToLine,
        Command::GoToDefinition,
        Command::FindReferences,
        Command::RenameSymbol,
        Command::SignatureHelp,
        Command::ToggleComment,
        Command::ToggleSoftWrap,
        Command::ToggleCodeLigatures,
        Command::DeleteLine,
        Command::MoveLineUp,
        Command::MoveLineDown,
        Command::CopyLineUp,
        Command::CopyLineDown,
        Command::SelectLine,
        Command::SelectNextOccurrence,
        Command::CloseTab,
        Command::ResetLayout,
        Command::CompactLayout,
        Command::ToggleBottomPanel,
        Command::SaveLayoutAs,
        Command::Preferences,
        Command::Shortcuts,
        Command::InputActions,
        Command::ProjectSettings,
        Command::ReloadPlugins,
        Command::GettingStarted,
        Command::InteractiveTutorial,
        Command::Palette,
        Command::Quit,
    ];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            Command::Save => "Save",
            Command::SaveAll => "Save All",
            Command::SaveAs => "Save Scene As…",
            Command::ReloadFromDisk => "Reload from Disk",
            Command::RecoverWork => "Recover Unsaved Work…",
            Command::NewScene => "New Scene…",
            Command::NewScript => "New Script…",
            Command::Export => "Export Game…",
            Command::Import => "Import…",
            Command::NewMaterial => "New Material…",
            Command::NewAnimGraph => "New Animation Graph…",
            Command::RetargetAnimations => "Retarget Animations…",
            Command::NewMaterialGraph => "New Material Graph…",
            Command::NewMaterialFunction => "New Material Function…",
            Command::NewSequence => "New Sequence…",
            Command::NewDataAsset => "New Data Asset…",
            Command::RenderSequence => "Render Sequence…",
            Command::Quit => "Quit",
            Command::Undo => "Undo",
            Command::Redo => "Redo",
            Command::Copy => "Copy",
            Command::Cut => "Cut",
            Command::Paste => "Paste",
            Command::PasteAsChild => "Paste as Child",
            Command::Duplicate => "Duplicate",
            Command::Delete => "Delete",
            Command::SelectAll => "Select All",
            Command::Deselect => "Deselect",
            Command::Rename => "Rename",
            Command::ToggleVisibility => "Hide / Show Selection",
            Command::Frame => "Frame Selection",
            Command::LocalView => "Local View (Isolate Selection)",
            Command::Group => "Group Selection",
            Command::NewFolder => "New Folder",
            Command::MoveToNewFolder => "Move to New Folder",
            Command::SetActiveFolder => "Set as Active Folder",
            Command::ClearActiveFolder => "Clear Active Folder",
            Command::ToggleLock => "Lock / Unlock Picking",
            Command::ToggleSelectAsGroup => "Select as Group",
            Command::AlignX => "Align X to Active",
            Command::AlignY => "Align Y to Active",
            Command::AlignZ => "Align Z to Active",
            Command::DistributeX => "Distribute Along X",
            Command::DistributeY => "Distribute Along Y",
            Command::DistributeZ => "Distribute Along Z",
            Command::DropToFloor => "Drop to Floor",
            Command::SnapToGrid => "Snap Pivot to Grid",
            Command::AlignToSurface => "Align Bottom to Surface",
            Command::PlayFromHere => "Play From Here",
            Command::ToggleMaximize => "Maximize Scene View",
            Command::PlayToggle => "Play / Stop",
            Command::Stop => "Stop Playing",
            Command::Pause => "Pause / Resume",
            Command::Step => "Step One Frame",
            Command::TogglePauseOnFocusLoss => "Pause When the Editor Loses Focus",
            Command::ToolMove => "Move Tool",
            Command::ToolRotate => "Rotate Tool",
            Command::ToolScale => "Scale Tool",
            Command::ToolResize => "Resize Tool (drag faces)",
            Command::ModalMove => "Grab (Move with the Mouse)",
            Command::ModalRotate => "Rotate with the Mouse",
            Command::ModalScale => "Scale with the Mouse",
            Command::ToggleSpace => "Toggle Local / World Space",
            Command::ToggleSnap => "Toggle Snapping",
            Command::SnapStepHalve => "Halve Snap Step",
            Command::SnapStepDouble => "Double Snap Step",
            Command::ToggleSurfaceSnap => "Toggle Surface Snapping",
            Command::CollapseAll => "Collapse All",
            Command::CollapseOthers => "Collapse Others",
            Command::ToggleCompactHierarchy => "Compact Hierarchy Rows",
            Command::ToggleSurfaceAlign => "Toggle Align to Surface Normal",
            Command::ToggleObjectSnap => "Toggle Snap to Objects",
            Command::ScatterTool => "Scatter Props",
            Command::PaintTool => "Paint Mesh",
            Command::CreatePrefabVariant => "Create Prefab Variant…",
            Command::EditableChildren => "Toggle Editable Children",
            Command::DuplicateArray => "Duplicate Array…",
            Command::Palette => "Command Palette…",
            Command::ResetLayout => "Reset Layout to Default",
            Command::CompactLayout => "Compact Layout (Big Scene View)",
            Command::ToggleBottomPanel => "Collapse / Open Bottom Panel",
            Command::SaveLayoutAs => "Save Layout As…",
            Command::Preferences => "Preferences…",
            Command::Shortcuts => "Keyboard Shortcuts…",
            Command::InputActions => "Input Actions…",
            Command::ProjectSettings => "Project Settings…",
            Command::ReloadPlugins => "Reload Editor Plugins",
            Command::ToggleGrid => "Toggle Grid",
            Command::ToggleStats => "Toggle Statistics",
            Command::ToggleCollisionShapes => "Show Collision Shapes While Playing",
            Command::ToggleDrawTiming => "Toggle Per-Draw GPU Timings",
            Command::ToggleGameUi => "Toggle Game UI in Scene View",
            Command::ToggleNavMesh => "Toggle Navigation Mesh",
            Command::ToggleLightProbes => "Toggle Light Probes in Scene View",
            Command::NavBake => "Bake Navigation Mesh",
            Command::NavClear => "Clear Baked Navigation Mesh",
            Command::NavFitBounds => "Fit Navigation Bounds to Scene",
            Command::SplineAddPoint => "Add Point to Path",
            Command::SplineDropToGround => "Drop Path Points to Ground",
            Command::NewPathForSelection => "New Path for Selection",
            Command::PatrolAddWaypoint => "Add Patrol Waypoint",
            Command::UiNativeSize => "Set UI Image to Native Size",
            Command::UiAnchorPreset(..) => "Apply Anchor Preset",
            Command::ToggleParticlePreview => "Toggle Particle Preview",
            Command::ToggleSimpleInspector => "Toggle Simple Inspector",
            Command::BakeReflectionProbes => "Bake Reflection Probes",
            Command::BakeLighting => "Bake Lighting",
            Command::CancelLightingBake => "Cancel Lighting Bake",
            Command::BakeLightmaps => "Bake Lightmaps",
            Command::CancelLightmapBake => "Cancel Lightmap Bake",
            Command::ShowScene => "Show Scene View",
            Command::ShowHierarchy => "Show Hierarchy",
            Command::ShowInspector => "Show Inspector",
            Command::ShowWorld => "Show Scene Settings",
            Command::ShowAssets => "Show Assets",
            Command::ShowStarterContent => "Show Starter Content",
            Command::ShowConsole => "Show Console",
            Command::DebugContinue => "Continue",
            Command::DebugStepOver => "Step Over",
            Command::DebugStepInto => "Step Into",
            Command::DebugStepOut => "Step Out",
            Command::DebugPause => "Pause Scripts (Break)",
            Command::DebugToggleBreakpoint => "Toggle Breakpoint",
            Command::ShowDebug => "Show Debugger",
            Command::ShowProfiler => "Profiler",
            Command::ShowConnections => "Connections",
            Command::ShowSaves => "Saves Inspector",
            Command::ShowTests => "Test Runner",
            Command::RunAllTests => "Run All Tests",
            Command::RunScriptTests => "Run Tests in This Script",
            Command::ShowHistory => "Undo History",
            Command::ProfilerRecord => "Start/Stop Profiler Recording",
            Command::ProfilerExport => "Export Profiler Trace",
            Command::Find => "Find in Script…",
            Command::Replace => "Replace in Script…",
            Command::FindInFiles => "Find in Files…",
            Command::ReplaceInFiles => "Replace in Files…",
            Command::FindUsages => "Find Usages of Selected Asset",
            Command::GoToLine => "Go to Line…",
            Command::GoToDefinition => "Go to Definition",
            Command::FindReferences => "Find All References",
            Command::RenameSymbol => "Rename Symbol…",
            Command::SignatureHelp => "Show Parameter Info",
            Command::ToggleComment => "Toggle Line Comment",
            Command::DeleteLine => "Delete Line",
            Command::MoveLineUp => "Move Line Up",
            Command::MoveLineDown => "Move Line Down",
            Command::CopyLineUp => "Copy Line Up",
            Command::CopyLineDown => "Copy Line Down",
            Command::SelectLine => "Select Line",
            Command::SelectNextOccurrence => "Add Selection to Next Find Match",
            Command::ToggleSoftWrap => "Toggle Soft Wrap (Script Editor)",
            Command::ToggleCodeLigatures => "Toggle Font Ligatures (Script Editor)",
            Command::View(v) => v.label(),
            Command::Mesh(m) => m.label(),
            Command::CloseTab => "Close Script Tab",
            Command::GettingStarted => "Getting Started Tutorial",
            Command::InteractiveTutorial => "Interactive Tutorial",
        }
    }

    /// Other names the command palette finds this command by: the words
    /// people bring from other engines and tools ("profiler", "outliner",
    /// "build"), so they land on the command instead of on files whose
    /// names merely contain the letters.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            Command::SaveAs => &["save scene", "save level"],
            Command::RecoverWork => &["autosave", "backup", "crash", "restore"],
            Command::NewScene => &["level", "map", "create scene"],
            Command::NewScript => &["create script", "code", "add script"],
            Command::Export => &["build", "package", "publish", "ship", "release"],
            Command::ToggleSimpleInspector => &[
                "simple mode",
                "beginner",
                "basic",
                "advanced settings",
                "show advanced",
                "hide advanced",
            ],
            Command::Import => &["add asset", "model", "gltf", "glb", "fbx", "obj"],
            Command::ToggleSurfaceAlign => &[
                "drop",
                "place",
                "slope",
                "rotate to surface",
                "orient",
                "normal",
            ],
            Command::NewMaterial => &["create material", "shader"],
            Command::NewMaterialGraph => {
                &["node material", "shader graph", "material editor", "nodes"]
            }
            Command::NewDataAsset => &[
                "scriptable object",
                "resource",
                "item definition",
                "struct",
                "config",
                "table",
            ],
            Command::PaintTool => &[
                "vertex paint",
                "vertex colors",
                "vertex colours",
                "texture paint",
                "mask",
                "mesh paint",
                "brush",
            ],
            Command::NewMaterialFunction => &[
                "material layer",
                "sub graph",
                "subgraph",
                "reusable nodes",
                "layered material",
            ],
            Command::NewSequence => &[
                "cinematic",
                "cutscene",
                "timeline",
                "sequencer",
                "keyframe",
                "animation",
            ],
            Command::RenderSequence => &[
                "movie",
                "video",
                "record",
                "export video",
                "cinematic",
                "frames",
                "movie render queue",
            ],
            Command::RetargetAnimations => &[
                "retarget",
                "ik retargeter",
                "avatar",
                "humanoid",
                "bone map",
                "mixamo",
                "bake animations",
            ],
            Command::NewAnimGraph => &[
                "state machine",
                "animator",
                "blend space",
                "animation blueprint",
            ],
            Command::Quit => &["exit", "close editor"],
            Command::Duplicate => &["clone", "instance"],
            Command::Delete => &["remove", "destroy"],
            Command::Frame => &[
                "focus",
                "zoom to selection",
                "look at",
                "frame all",
                "view all",
            ],
            Command::Group => &["parent", "empty", "folder"],
            Command::SetActiveFolder | Command::ClearActiveFolder => &[
                "current folder",
                "active collection",
                "new objects go into",
                "place into folder",
            ],
            Command::CreatePrefabVariant => &["inherit", "derived prefab", "child prefab"],
            Command::EditableChildren => &[
                "lock prefab children",
                "lock prefab parts",
                "unlock prefab children",
                "prefab contents",
            ],
            Command::PlayToggle => &["run", "start game", "test game"],
            Command::ToolMove => &["translate", "position"],
            Command::ModalMove => &["grab"],
            Command::ToggleSpace => &["local", "global", "pivot", "coordinates"],
            Command::ToggleMaximize => &["fullscreen", "maximise"],
            Command::ResetLayout => &[
                "reset layout",
                "default layout",
                "revert factory settings",
                "lost panel",
                "windows",
                "panels",
            ],
            Command::CompactLayout => &["small screen", "laptop"],
            Command::ToggleBottomPanel => &[
                "hide assets",
                "hide console",
                "drawer",
                "more room",
                "small screen",
                "laptop",
            ],
            Command::Preferences => &["settings", "options", "config", "editor settings"],
            Command::Shortcuts => &["keymap", "hotkeys", "keybindings", "key bindings"],
            Command::InputActions => &["input map", "controls", "bindings", "gamepad"],
            Command::ProjectSettings => &[
                "game name",
                "version",
                "escape",
                "pause menu",
                "manifest",
                "plugins",
                "icon",
                "splash",
                "company",
                "publisher",
                "copyright",
                "window mode",
                "fullscreen",
                "resolution",
                "vsync",
                "run in background",
                "player settings",
            ],
            Command::ReloadPlugins => &["plugins", "addons", "editor scripts", "tool scripts"],
            Command::ToggleStats => &[
                "performance",
                "perf",
                "fps",
                "frame rate",
                "frame time",
                "stats",
                "monitor",
            ],
            Command::ToggleDrawTiming => &["performance", "perf", "gpu", "draw calls"],
            Command::ToggleCollisionShapes => &[
                "colliders",
                "hitboxes",
                "triggers",
                "kill zone",
                "why did i die",
                "debug physics",
                "show collisions",
            ],
            Command::ToggleNavMesh => &["navmesh", "pathfinding"],
            Command::NavBake => &["navmesh", "pathfinding", "ai"],
            Command::NavClear => &["navmesh"],
            Command::NavFitBounds => &["navmesh", "bounds", "fit", "volume", "extent"],
            Command::SplineAddPoint => &["spline", "curve", "path", "point", "knot", "waypoint"],
            Command::SplineDropToGround => {
                &["spline", "path", "snap", "ground", "floor", "surface"]
            }
            Command::NewPathForSelection => {
                &["spline", "move along", "rail", "track", "moving platform"]
            }
            Command::PatrolAddWaypoint => {
                &["patrol", "waypoint", "move to", "ai", "guard", "enemy"]
            }
            Command::BakeLighting => &["gi", "global illumination", "irradiance", "probes"],
            Command::BakeLightmaps => &[
                "lightmap",
                "gi",
                "global illumination",
                "static",
                "lightmass",
            ],
            Command::BakeReflectionProbes => &["cubemap", "reflections"],
            Command::ShowScene => &["viewport", "3d view"],
            Command::ShowHierarchy => &["outliner", "scene tree", "entities"],
            Command::ShowInspector => &["details", "properties", "components"],
            Command::ShowWorld => &[
                "environment",
                "world settings",
                "sky",
                "fog",
                "post processing",
            ],
            Command::ShowAssets => &["project", "content browser", "filesystem", "files"],
            Command::ShowStarterContent => &[
                "library",
                "toolbox",
                "free assets",
                "sounds",
                "music",
                "models",
                "materials",
            ],
            Command::ShowConsole => &["log", "output", "errors", "messages"],
            Command::ShowDebug => &["breakpoints", "watch", "call stack", "variables"],
            Command::ShowHistory => &[
                "history",
                "undo list",
                "undo steps",
                "go back",
                "revert to",
                "edit history",
            ],
            Command::ShowProfiler => &[
                "profiler",
                "profiling",
                "unity profiler",
                "godot profiler",
                "godot monitors",
                "unreal insights",
                "deep profile",
                "hot spots",
                "flame graph",
                "frame timeline",
                "cpu usage",
            ],
            Command::ShowConnections => &[
                "signals",
                "signal connections",
                "events",
                "godot signals",
                "node signals",
                "unity events",
                "unityevent",
                "event dispatchers",
                "broken connections",
            ],
            Command::ShowTests | Command::RunAllTests | Command::RunScriptTests => &[
                "tests",
                "unit tests",
                "unit testing",
                "test runner",
                "run tests",
                "assert",
                "test framework",
                "gut",
            ],
            Command::ShowSaves => &[
                "save inspector",
                "saves",
                "save games",
                "save data",
                "save slots",
                "player prefs",
                "playerprefs",
                "preferences data",
                "prefs",
            ],
            Command::ProfilerRecord => &["profile", "record frames", "capture"],
            Command::ProfilerExport => &["perfetto", "chrome tracing", "trace file"],
            Command::DebugToggleBreakpoint => &["break"],
            Command::DebugPause => &["break all"],
            Command::FindUsages => &["references", "used by", "dependencies"],
            Command::GoToLine => &["line number"],
            Command::GoToDefinition => &["declaration", "peek"],
            Command::FindReferences => &["usages", "callers"],
            Command::RenameSymbol => &["refactor"],
            Command::SignatureHelp => &["parameter hints", "arguments"],
            Command::ToggleComment => &["comment out", "uncomment"],
            Command::DeleteLine => &["remove line", "cut line"],
            Command::MoveLineUp | Command::MoveLineDown => &["swap lines", "reorder lines"],
            Command::CopyLineUp | Command::CopyLineDown => &["duplicate line"],
            Command::SelectLine => &["expand selection"],
            Command::SelectNextOccurrence => {
                &["multi-cursor", "multiple cursors", "select occurrence"]
            }
            Command::ToggleSoftWrap => &["word wrap", "line wrap", "long lines"],
            Command::ToggleCodeLigatures => &["ligatures", "arrow", "font"],
            Command::GettingStarted => &["tutorial", "help", "learn", "docs"],
            Command::InteractiveTutorial => {
                &["tour", "walkthrough", "onboarding", "learn", "first game"]
            }
            Command::Palette => &["search", "commands"],
            _ => &[],
        }
    }

    /// Icon shown in menus and the palette.
    pub fn icon(self) -> &'static str {
        match self {
            Command::Save | Command::SaveAll | Command::SaveAs => icons::FLOPPY_DISK,
            Command::ReloadFromDisk => icons::ARROW_CLOCKWISE,
            Command::RecoverWork => icons::ARROW_COUNTER_CLOCKWISE,
            Command::NewScene => icons::FILE_PLUS,
            Command::NewScript => icons::FILE_CODE,
            Command::Export => icons::EXPORT,
            Command::Import => icons::DOWNLOAD_SIMPLE,
            Command::NewMaterial => icons::PALETTE,
            Command::NewAnimGraph => icons::GRAPH,
            Command::RetargetAnimations => icons::PERSON_SIMPLE_RUN,
            Command::NewMaterialGraph | Command::NewMaterialFunction => icons::CIRCLE_HALF,
            Command::NewSequence => icons::FILM_STRIP,
            Command::NewDataAsset => icons::LIST_BULLETS,
            Command::RenderSequence => icons::RECORD,
            Command::Quit => icons::X,
            Command::Undo => icons::ARROW_U_UP_LEFT,
            Command::Redo => icons::ARROW_U_UP_RIGHT,
            Command::Copy | Command::Duplicate => icons::COPY,
            Command::Cut => icons::SELECTION,
            Command::Paste | Command::PasteAsChild => icons::CLIPBOARD,
            Command::Delete => icons::TRASH,
            Command::SelectAll => icons::SELECTION_ALL,
            Command::Deselect => icons::SELECTION,
            Command::Rename => icons::PENCIL_SIMPLE,
            Command::ToggleVisibility => icons::EYE_SLASH,
            Command::Frame => icons::FRAME_CORNERS,
            Command::LocalView => icons::CROSSHAIR,
            Command::Group => icons::STACK,
            Command::NewFolder => icons::FOLDER_PLUS,
            Command::MoveToNewFolder => icons::FOLDER_SIMPLE,
            Command::SetActiveFolder => icons::FOLDER_OPEN,
            Command::ClearActiveFolder => icons::FOLDER_SIMPLE,
            Command::ToggleLock => icons::LOCK,
            Command::ToggleSelectAsGroup => icons::SELECTION_ALL,
            Command::AlignX | Command::AlignY | Command::AlignZ => icons::ARROWS_LEFT_RIGHT,
            Command::DistributeX | Command::DistributeY | Command::DistributeZ => icons::DOTS_THREE,
            Command::DropToFloor => icons::DOWNLOAD_SIMPLE,
            Command::SnapToGrid => icons::GRID_FOUR,
            Command::AlignToSurface => icons::STACK_SIMPLE,
            Command::PlayFromHere => icons::PERSON_SIMPLE_RUN,
            Command::ToggleMaximize => icons::CORNERS_OUT,
            Command::PlayToggle => icons::PLAY,
            Command::Stop => icons::STOP,
            Command::Pause => icons::PAUSE,
            Command::Step => icons::SKIP_FORWARD,
            Command::TogglePauseOnFocusLoss => icons::PAUSE,
            Command::ToolMove => icons::ARROWS_OUT_CARDINAL,
            Command::ToolRotate => icons::ARROWS_CLOCKWISE,
            Command::ToolScale => icons::CORNERS_OUT,
            Command::ToolResize => icons::BOUNDING_BOX,
            Command::ModalMove => icons::HAND_GRABBING,
            Command::ModalRotate => icons::ARROWS_CLOCKWISE,
            Command::ModalScale => icons::CORNERS_OUT,
            Command::ToggleSpace => icons::GLOBE,
            Command::ToggleSnap | Command::SnapStepHalve | Command::SnapStepDouble => icons::MAGNET,
            Command::ToggleSurfaceSnap => icons::STACK_SIMPLE,
            Command::CollapseAll => icons::CARET_RIGHT,
            Command::CollapseOthers => icons::TREE_STRUCTURE,
            Command::ToggleCompactHierarchy => icons::LIST,
            Command::ToggleSurfaceAlign => icons::ARROW_FAT_UP,
            Command::ToggleObjectSnap => icons::BOUNDING_BOX,
            Command::ScatterTool => icons::PAINT_BRUSH,
            Command::PaintTool => icons::PALETTE,
            Command::CreatePrefabVariant => icons::PACKAGE,
            Command::EditableChildren => icons::LOCK,
            Command::DuplicateArray => icons::DOTS_THREE,
            Command::Palette => icons::MAGNIFYING_GLASS,
            Command::ResetLayout => icons::SQUARES_FOUR,
            Command::CompactLayout => icons::FRAME_CORNERS,
            Command::ToggleBottomPanel => icons::CARET_DOWN,
            Command::SaveLayoutAs => icons::FLOPPY_DISK,
            Command::Preferences => icons::GEAR,
            Command::Shortcuts => icons::KEYBOARD,
            Command::InputActions => icons::GAME_CONTROLLER,
            Command::ProjectSettings => icons::GEAR,
            Command::ReloadPlugins => icons::PUZZLE_PIECE,
            Command::ToggleGrid => icons::GRID_FOUR,
            Command::ToggleStats => icons::GAUGE,
            Command::ToggleCollisionShapes => icons::CUBE_TRANSPARENT,
            Command::ToggleDrawTiming => icons::GAUGE,
            Command::ToggleGameUi => icons::SQUARES_FOUR,
            Command::ToggleNavMesh => icons::MOUNTAINS,
            Command::ToggleLightProbes => icons::LIGHTBULB,
            Command::NavBake => icons::FIRE,
            Command::NavClear => icons::TRASH,
            Command::NavFitBounds => icons::BOUNDING_BOX,
            Command::SplineAddPoint => icons::PLUS,
            Command::SplineDropToGround => icons::ARROW_DOWN,
            Command::NewPathForSelection => icons::PATH,
            Command::PatrolAddWaypoint => icons::MAP_PIN,
            Command::UiNativeSize => icons::FRAME_CORNERS,
            Command::UiAnchorPreset(..) => icons::ANCHOR,
            Command::ToggleParticlePreview => icons::FIRE,
            Command::ToggleSimpleInspector => icons::SLIDERS_HORIZONTAL,
            Command::BakeReflectionProbes => icons::SPHERE,
            Command::BakeLighting => icons::LIGHTBULB,
            Command::CancelLightingBake => icons::STOP,
            Command::BakeLightmaps => icons::GRID_FOUR,
            Command::CancelLightmapBake => icons::STOP,
            Command::ShowScene => icons::CUBE,
            Command::ShowHierarchy => icons::TREE_STRUCTURE,
            Command::ShowInspector => icons::SLIDERS_HORIZONTAL,
            Command::ShowWorld => icons::GLOBE_HEMISPHERE_WEST,
            Command::ShowAssets => icons::FOLDER_OPEN,
            Command::ShowStarterContent => icons::PACKAGE,
            Command::ShowConsole => icons::TERMINAL_WINDOW,
            Command::DebugContinue => icons::PLAY,
            Command::DebugStepOver => icons::ARROW_CLOCKWISE,
            Command::DebugStepInto => icons::ARROW_SQUARE_IN,
            Command::DebugStepOut => icons::ARROW_SQUARE_OUT,
            Command::DebugPause => icons::PAUSE,
            Command::DebugToggleBreakpoint => icons::RECORD,
            Command::ShowDebug => icons::BUG,
            Command::ShowProfiler => icons::CHART_BAR,
            Command::ShowConnections => icons::LINK,
            Command::ShowSaves => icons::FLOPPY_DISK,
            Command::ShowTests => icons::CHECK_CIRCLE,
            Command::RunAllTests | Command::RunScriptTests => icons::PLAY_CIRCLE,
            Command::ShowHistory => icons::CLOCK,
            Command::ProfilerRecord => icons::RECORD,
            Command::ProfilerExport => icons::EXPORT,
            Command::Find | Command::FindInFiles => icons::MAGNIFYING_GLASS,
            Command::Replace | Command::ReplaceInFiles => icons::ARROWS_LEFT_RIGHT,
            Command::FindUsages | Command::FindReferences => icons::LINK,
            Command::GoToLine => icons::ARROW_DOWN,
            Command::GoToDefinition => icons::ARROW_SQUARE_IN,
            Command::RenameSymbol => icons::PENCIL_SIMPLE,
            Command::SignatureHelp => icons::INFO,
            Command::ToggleComment => icons::CODE,
            Command::DeleteLine => icons::TRASH,
            Command::MoveLineUp => icons::ARROW_UP,
            Command::MoveLineDown => icons::ARROW_DOWN,
            Command::CopyLineUp | Command::CopyLineDown => icons::COPY,
            Command::SelectLine | Command::SelectNextOccurrence => icons::SELECTION,
            Command::ToggleSoftWrap => icons::ARROW_U_UP_LEFT,
            Command::ToggleCodeLigatures => icons::TEXT_AA,
            Command::View(v) => v.icon(),
            Command::Mesh(m) => m.icon(),
            Command::CloseTab => icons::X,
            Command::GettingStarted => icons::BOOK_OPEN,
            Command::InteractiveTutorial => icons::CURSOR_CLICK,
        }
    }

    /// Keyboard shortcut, if any.
    pub fn shortcut(self) -> Option<KeyboardShortcut> {
        let c = Modifiers::COMMAND;
        let cs = Modifiers::COMMAND | Modifiers::SHIFT;
        let n = Modifiers::NONE;
        let k = |m: Modifiers, key: Key| Some(KeyboardShortcut::new(m, key));
        match self {
            Command::Save => k(c, Key::S),
            Command::SaveAll => k(c | Modifiers::ALT, Key::S),
            Command::ToggleBottomPanel => k(c, Key::J),
            Command::SaveAs => k(cs, Key::S),
            Command::NewScene => k(c, Key::N),
            Command::Export => k(cs, Key::B),
            Command::Import => k(cs, Key::I),
            Command::Quit => k(c, Key::Q),
            Command::Undo => k(c, Key::Z),
            Command::Redo => k(c, Key::Y),
            Command::Copy => k(c, Key::C),
            Command::Cut => k(c, Key::X),
            Command::Paste => k(c, Key::V),
            Command::PasteAsChild => k(cs, Key::V),
            Command::Duplicate => k(c, Key::D),
            Command::DuplicateArray => k(cs, Key::D),
            Command::SnapStepHalve => k(n, Key::OpenBracket),
            Command::SnapStepDouble => k(n, Key::CloseBracket),
            Command::Delete => k(n, Key::Delete),
            Command::SelectAll => k(c, Key::A),
            Command::Deselect => k(n, Key::Escape),
            Command::Rename => k(n, Key::F2),
            Command::ToggleVisibility => k(n, Key::H),
            Command::Frame => k(n, Key::F),
            Command::LocalView => k(Modifiers::SHIFT, Key::H),
            Command::Group => k(c, Key::G),
            Command::DropToFloor => k(n, Key::End),
            Command::ToggleMaximize => k(Modifiers::SHIFT, Key::Space),
            Command::PlayFromHere => k(Modifiers::COMMAND | Modifiers::SHIFT, Key::F5),
            Command::PlayToggle => k(c, Key::P),
            Command::Stop => k(Modifiers::SHIFT, Key::F5),
            Command::Pause => k(cs, Key::P),
            Command::Step => k(Modifiers::COMMAND | Modifiers::ALT, Key::P),
            Command::ToolMove => k(n, Key::W),
            Command::ToolRotate => k(n, Key::E),
            Command::ToolScale => k(n, Key::R),
            Command::ToolResize => k(n, Key::T),
            Command::ModalMove => k(n, Key::G),
            Command::ModalRotate => k(Modifiers::SHIFT, Key::E),
            Command::ModalScale => k(Modifiers::SHIFT, Key::R),
            Command::ToggleSpace => k(n, Key::X),
            Command::Palette => k(c, Key::K),
            Command::DebugContinue => k(n, Key::F5),
            Command::DebugStepOver => k(n, Key::F10),
            Command::DebugStepInto => k(n, Key::F11),
            Command::DebugStepOut => k(Modifiers::SHIFT, Key::F11),
            Command::DebugPause => k(n, Key::F6),
            Command::DebugToggleBreakpoint => k(n, Key::F9),
            Command::Find => k(c, Key::F),
            Command::Replace => k(c, Key::H),
            Command::FindInFiles => k(cs, Key::F),
            Command::ReplaceInFiles => k(cs, Key::H),
            Command::View(v) => v.shortcut(),
            Command::Mesh(m) => m.shortcut(),
            Command::CloseTab => k(c, Key::W),
            Command::GoToLine => k(c, Key::G),
            Command::GoToDefinition => k(n, Key::F12),
            Command::FindReferences => k(Modifiers::SHIFT, Key::F12),
            Command::RenameSymbol => k(n, Key::F2),
            Command::SignatureHelp => k(cs, Key::Space),
            Command::ToggleComment => k(c, Key::Slash),
            // VS Code's View: Toggle Word Wrap.
            Command::ToggleSoftWrap => k(Modifiers::ALT, Key::Z),
            // VS Code's line commands.
            Command::DeleteLine => k(cs, Key::K),
            Command::MoveLineUp => k(Modifiers::ALT, Key::ArrowUp),
            Command::MoveLineDown => k(Modifiers::ALT, Key::ArrowDown),
            Command::CopyLineUp => k(Modifiers::ALT | Modifiers::SHIFT, Key::ArrowUp),
            Command::CopyLineDown => k(Modifiers::ALT | Modifiers::SHIFT, Key::ArrowDown),
            Command::SelectLine => k(c, Key::L),
            Command::SelectNextOccurrence => k(c, Key::D),
            _ => None,
        }
    }

    /// Extra shortcuts that also trigger the command (Godot/VS Code habits).
    pub fn alt_shortcuts(self) -> &'static [(Modifiers, Key)] {
        match self {
            Command::PlayToggle => &[(Modifiers::NONE, Key::F5)],
            Command::Step => &[(Modifiers::NONE, Key::F10)],
            Command::Redo => &[(
                Modifiers {
                    alt: false,
                    ctrl: false,
                    shift: true,
                    mac_cmd: false,
                    command: true,
                },
                Key::Z,
            )],
            Command::Palette => &[(Modifiers::NONE, Key::F1)],
            Command::ModalMove => &[(Modifiers::SHIFT, Key::W)],
            Command::Delete => &[(Modifiers::NONE, Key::Backspace)],
            _ => &[],
        }
    }

    /// Text of the command's effective bindings for menus and tooltips
    /// (`"Ctrl+P, F5"`; empty when unbound). Reads the keymap installed in
    /// `ctx` (see [`super::keymap`]), so remapped keys show everywhere.
    pub fn shortcut_text(self, ctx: &egui::Context) -> String {
        super::keymap::current(ctx).text(ctx, self)
    }

    /// `text` followed by the command's keys in brackets (`"Save (Ctrl+S)"`),
    /// or just `text` when the command is unbound: for tooltips of buttons
    /// that run the command.
    pub fn tip(self, ctx: &egui::Context, text: &str) -> String {
        let keys = self.shortcut_text(ctx);
        if keys.is_empty() {
            text.to_owned()
        } else {
            format!("{text} ({keys})")
        }
    }

    /// A menu button with `text` showing the command's effective keys on
    /// the right (for menus that run the command their own way).
    pub fn button(
        self,
        ctx: &egui::Context,
        text: impl Into<egui::WidgetText>,
    ) -> egui::Button<'static> {
        egui::Button::new(text).shortcut_text(self.shortcut_text(ctx))
    }

    /// The script editor's line command this command runs, if it is one.
    pub fn line_edit(self) -> Option<super::line_edits::LineEdit> {
        use super::line_edits::LineEdit;
        Some(match self {
            Command::DeleteLine => LineEdit::DeleteLines,
            Command::MoveLineUp => LineEdit::MoveUp,
            Command::MoveLineDown => LineEdit::MoveDown,
            Command::CopyLineUp => LineEdit::CopyUp,
            Command::CopyLineDown => LineEdit::CopyDown,
            Command::SelectLine => LineEdit::SelectLine,
            Command::SelectNextOccurrence => LineEdit::SelectNextOccurrence,
            _ => return None,
        })
    }

    /// Where the command's keyboard shortcuts work (see [`CommandScope`]).
    pub fn scope(self) -> CommandScope {
        match self {
            Command::Copy
            | Command::Cut
            | Command::Paste
            | Command::PasteAsChild
            | Command::Duplicate
            | Command::DuplicateArray
            | Command::Delete
            | Command::SelectAll
            | Command::Deselect
            | Command::Rename
            | Command::ToggleVisibility
            | Command::Frame
            | Command::LocalView
            | Command::Group
            | Command::NewFolder
            | Command::MoveToNewFolder
            | Command::ToggleLock
            | Command::ToggleSelectAsGroup
            | Command::AlignX
            | Command::AlignY
            | Command::AlignZ
            | Command::DistributeX
            | Command::DistributeY
            | Command::DistributeZ
            | Command::DropToFloor
            | Command::SnapToGrid
            | Command::AlignToSurface
            | Command::ToolMove
            | Command::ToolRotate
            | Command::ToolScale
            | Command::ToolResize
            | Command::ModalMove
            | Command::ModalRotate
            | Command::ModalScale
            | Command::ToggleSpace
            | Command::ToggleSnap
            | Command::SnapStepHalve
            | Command::SnapStepDouble
            | Command::ToggleSurfaceSnap
            | Command::ToggleSurfaceAlign
            | Command::ToggleObjectSnap
            | Command::ScatterTool
            | Command::PaintTool
            | Command::UiNativeSize
            | Command::UiAnchorPreset(..)
            // Camera views, bookmarks, ruler, placement, grid height.
            | Command::View(_)
            | Command::Mesh(_) => CommandScope::Scene,
            Command::GoToLine
            | Command::GoToDefinition
            | Command::FindReferences
            | Command::RenameSymbol
            | Command::SignatureHelp
            | Command::ToggleComment
            | Command::ToggleSoftWrap
            | Command::DeleteLine
            | Command::MoveLineUp
            | Command::MoveLineDown
            | Command::CopyLineUp
            | Command::CopyLineDown
            | Command::SelectLine
            | Command::SelectNextOccurrence => CommandScope::Script,
            _ => CommandScope::Global,
        }
    }

    /// Scene commands whose keys also work while the Inspector owns the
    /// keyboard (see [`super::focus::selection_keys_active`]): they act on
    /// the selection the inspector shows. Select All, the tools and the
    /// view keys stay with the scene view and the hierarchy.
    pub fn works_from_inspector(self) -> bool {
        matches!(
            self,
            Command::Copy
                | Command::Cut
                | Command::Paste
                | Command::PasteAsChild
                | Command::Duplicate
                | Command::Delete
                | Command::Frame
                | Command::Rename
        )
    }

    /// Commands that change the scene (and record an undo step): they wait
    /// while another edit is open (a drag in progress).
    pub fn edits_scene(self) -> bool {
        matches!(
            self,
            Command::Undo
                | Command::Redo
                | Command::Cut
                | Command::Paste
                | Command::PasteAsChild
                | Command::Duplicate
                | Command::DuplicateArray
                | Command::Delete
                | Command::Group
                | Command::NewFolder
                | Command::MoveToNewFolder
                | Command::ToggleLock
                | Command::ToggleSelectAsGroup
                | Command::AlignX
                | Command::AlignY
                | Command::AlignZ
                | Command::DistributeX
                | Command::DistributeY
                | Command::DistributeZ
                | Command::DropToFloor
                | Command::SnapToGrid
                | Command::AlignToSurface
                | Command::ModalMove
                | Command::ModalRotate
                | Command::ModalScale
                | Command::PlayToggle
                | Command::PlayFromHere
                | Command::View(ViewCmd::PlaceActive)
        ) || matches!(self, Command::Mesh(m) if m.edits_scene())
    }

    /// Whether binding `s` of this command reaches the editor while the
    /// running game has the keyboard. The play controls' keys do, as Ctrl+P
    /// does in Unity's game view and F8 in Godot's, so stopping or pausing
    /// never needs a click out of the game first: chords (Shift+F5,
    /// Ctrl+P, Alt+P) and the function keys of Stop, Pause and Step (F8,
    /// F7, F10). A binding a game would play with
    /// ([`super::keymap::is_game_key`]) stays the game's, and so does Play /
    /// Stop's plain F5 (games quick-save with it; Stop has its own key in
    /// every preset).
    pub fn takes_key_from_game(self, s: &KeyboardShortcut) -> bool {
        self.controls_play()
            && !super::keymap::is_game_key(s)
            && (self != Command::PlayToggle || !s.modifiers.is_none())
    }

    /// Play mode controls (Play/Stop, Stop, Pause, Step).
    pub fn controls_play(self) -> bool {
        matches!(
            self,
            Command::PlayToggle | Command::Stop | Command::Pause | Command::Step
        )
    }

    /// Debugger commands: their function keys also work while a text field
    /// (the script editor) has focus, and they leave their keys to other
    /// commands while disabled (F5 plays and F10 steps a frame unless a
    /// script is paused).
    pub fn is_debug(self) -> bool {
        matches!(
            self,
            Command::DebugContinue
                | Command::DebugStepOver
                | Command::DebugStepInto
                | Command::DebugStepOut
                | Command::DebugPause
                | Command::DebugToggleBreakpoint
        )
    }

    /// Can the command run now?
    pub fn enabled(self, core: &EditorCore) -> bool {
        let has_sel = !core.selection.is_empty();
        let playing = core.is_playing();
        match self {
            Command::Undo => !playing && core.history.undo_len() > 0,
            Command::Redo => !playing && core.history.redo_len() > 0,
            Command::Copy | Command::Cut | Command::Duplicate | Command::Delete => has_sel,
            // With nothing selected it frames the whole scene.
            Command::Frame => true,
            Command::Group
            | Command::MoveToNewFolder
            | Command::ToggleLock
            | Command::ToggleSelectAsGroup
            | Command::DropToFloor
            | Command::DuplicateArray
            | Command::SnapToGrid
            | Command::AlignToSurface
            | Command::ModalMove
            | Command::ModalRotate
            | Command::ModalScale => has_sel && !playing,
            Command::CreatePrefabVariant | Command::EditableChildren => {
                !playing && variant_source(core).is_some()
            }
            Command::AlignX
            | Command::AlignY
            | Command::AlignZ
            | Command::DistributeX
            | Command::DistributeY
            | Command::DistributeZ => core.selection.len() > 1 && !playing,
            Command::Rename => core.selection.len() == 1,
            Command::ToggleVisibility => !playing && has_sel,
            Command::LocalView => !playing && (has_sel || core.local_view().is_some()),
            Command::Pause | Command::Step => playing,
            Command::SaveAs | Command::Export => !playing && core.prefab_mode().is_none(),
            Command::NewScene | Command::ReloadFromDisk | Command::NewFolder => !playing,
            Command::SetActiveFolder => {
                let world = core.active_world();
                core.selection.len() == 1
                    && core.selection.primary().is_some_and(|f| {
                        world.is_folder(f) && world.is_active(f) && core.active_folder() != Some(f)
                    })
            }
            Command::ClearActiveFolder => core.active_folder().is_some(),
            Command::Import
            | Command::NewMaterial
            | Command::NewAnimGraph
            | Command::NewMaterialGraph
            | Command::NewMaterialFunction
            | Command::NewSequence
            | Command::NewDataAsset
            | Command::RenderSequence => !playing,
            Command::PlayToggle | Command::PlayFromHere => playing || core.prefab_mode().is_none(),
            Command::Stop => playing,
            Command::DebugContinue
            | Command::DebugStepOver
            | Command::DebugStepInto
            | Command::DebugStepOut => core.is_debug_paused(),
            Command::DebugPause => playing && !core.is_debug_paused(),
            Command::ProfilerExport => !core.profiler.frames().is_empty(),
            Command::NavBake | Command::NavClear => super::nav_tools::can_bake(core),
            Command::NavFitBounds => super::nav_tools::can_bake(core) && !core.is_playing(),
            Command::SplineAddPoint | Command::SplineDropToGround => {
                !playing && super::spline_edit::selected_spline(core).is_some()
            }
            Command::NewPathForSelection => {
                !playing
                    && core.selection.len() == 1
                    && core.selection.primary().is_some_and(|id| {
                        core.world.contains(id)
                            && !core.world.has::<ember_runtime::core::Spline>(id)
                    })
            }
            Command::PatrolAddWaypoint => !playing && core.selection.len() == 1,
            Command::BakeReflectionProbes => crate::core::probe_count(core.active_world()) > 0,
            Command::BakeLighting => {
                super::lighting_ui::bake_blocked_reason(playing, &core.world).is_none()
            }
            Command::CancelLightingBake => core.irradiance_bake_state().is_active(),
            Command::BakeLightmaps => {
                super::lightmap_ui::lightmap_bake_blocked_reason(playing, &core.world).is_none()
            }
            Command::CancelLightmapBake => core.lightmap_bake_state().is_active(),
            Command::UiNativeSize => super::ui_tools::can_set_native_size(core),
            Command::UiAnchorPreset(..) => super::ui_tools::can_apply_anchor_preset(core),
            Command::View(v) => v.enabled(core),
            Command::Mesh(m) => m.enabled_core(core),
            _ => true,
        }
    }
}

/// The script whose editor owns the keyboard (the last panel pressed in
/// is its tab), if its document is loaded: script commands and Undo/Redo
/// act on it.
pub fn script_scope(ui: &UiState) -> Option<String> {
    match &ui.focus.scope {
        Some(Tab::Script(p)) if ui.scripts.contains_key(p) => Some(p.clone()),
        _ => None,
    }
}

/// The script a script-editor command acts on: the one owning the
/// keyboard, else the active script tab (the palette, a menu).
pub fn script_target(ui: &mut UiState) -> Option<String> {
    script_scope(ui).or_else(|| active_script(ui))
}

/// Can the command run now, as the menus and the palette show it? Like
/// [`Command::enabled`], but Undo and Redo follow the keyboard: in a
/// script tab they act on its text.
pub fn enabled_in(cmd: Command, ctx: &egui::Context, core: &EditorCore, ui: &UiState) -> bool {
    match cmd {
        Command::Undo | Command::Redo => match script_scope(ui) {
            Some(p) => {
                let redo = cmd == Command::Redo;
                super::code_nav::history_owns_undo(core, ui, &p, redo)
                    || super::script_editor::can_undo_text(ctx, ui, &p, redo)
            }
            None => cmd.enabled(core),
        },
        Command::Mesh(m) => m.enabled(core, ui),
        _ => cmd.enabled(core),
    }
}

/// The prefab instance root a new variant would be made from: the
/// selection's instance (any entity of it), when one instance is selected.
pub fn variant_source(core: &EditorCore) -> Option<(EntityId, String)> {
    let mut roots = core
        .selection
        .ids()
        .iter()
        .filter_map(|&id| core.prefab_info(id).map(|m| (m.root, m.path)));
    let first = roots.next()?;
    roots.all(|r| r.0 == first.0).then_some(first)
}

/// Locks or unlocks the children of the selected prefab instance
/// (Godot's Editable Children; see
/// [`ember_runtime::core::PrefabInstance::children_locked`]).
pub fn toggle_children_locked(core: &mut EditorCore, ui: &mut UiState) {
    match variant_source(core) {
        Some((root, _)) => {
            let locked = !super::hierarchy::children_locked(core.active_world(), root);
            set_children_locked(core, ui, root, locked);
        }
        None => ui.status("Select a prefab instance to lock or unlock its children"),
    }
}

/// Locks (`true`) or unlocks the children of the instance `root`, as one
/// undo step, and says what that means.
pub fn set_children_locked(core: &mut EditorCore, ui: &mut UiState, root: EntityId, locked: bool) {
    let r = core.set_prefab_children_locked(root, locked);
    if r.is_ok() {
        ui.prefab.invalidate();
    }
    let name = core.active_world().name(root).to_string();
    ui.report(r, |_| {
        if locked {
            format!(
                "\"{name}\" is now edited as one piece: its parts are hidden in the Hierarchy and a click selects the whole instance (Prefab › Editable Children unlocks them)"
            )
        } else {
            format!("The parts of \"{name}\" can be selected and edited again (changes are overrides)")
        }
    });
}

/// Restores prefab parts an instance deleted (the hierarchy's deleted-parts
/// chip): reverts each one's deletion, its deleted children with it.
pub fn restore_removed_parts(
    core: &mut EditorCore,
    ui: &mut UiState,
    parts: &[ember_runtime::core::prefab::RemovedChild],
) {
    let mut restored = Vec::new();
    for part in parts {
        match core.revert_prefab_overrides(part.root, Some(&part.key), None) {
            Ok(_) => restored.push(part.label.clone()),
            Err(e) => {
                ui.report::<()>(Err(e), |_| String::new());
                break;
            }
        }
    }
    if !restored.is_empty() {
        ui.prefab.invalidate();
        ui.status(format!("Restored {} from the prefab", restored.join(", ")));
    }
}

/// Asks where to save a variant of the selected instance's prefab (the
/// Save as Prefab dialog, suggesting `<prefab>_variant.prefab.ron`). The
/// saved prefab's root is a linked instance of the original, keeping the
/// instance's overrides, and the instance becomes an instance of it.
pub fn create_prefab_variant(core: &mut EditorCore, ui: &mut UiState) {
    match variant_source(core) {
        Some((root, path)) => open_variant_dialog(core, ui, root, &path),
        None => ui.status("Select a prefab instance to make a variant of its prefab"),
    }
}

/// Opens the Save as Prefab Variant dialog for the instance rooted at
/// `root` (an instance of the prefab at `path`).
pub fn open_variant_dialog(core: &EditorCore, ui: &mut UiState, root: EntityId, path: &str) {
    let stem = path.strip_suffix(".prefab.ron").unwrap_or(path);
    let mut suggested = format!("{stem}_variant.prefab.ron");
    let mut n = 2;
    while core.project_dir.join(&suggested).exists() && n < 1000 {
        suggested = format!("{stem}_variant_{n}.prefab.ron");
        n += 1;
    }
    ui.dialog = Some(Dialog::CreatePrefab(root, suggested));
}

/// Runs a command.
pub fn run(cmd: Command, ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    // Undo and Redo in a script tab undo its text, never the scene, also
    // while the editor's text field lost focus (Escape, a click on the tab).
    if matches!(cmd, Command::Undo | Command::Redo)
        && let Some(path) = script_scope(ui)
    {
        let redo = cmd == Command::Redo;
        // A rename or replace across files that wrote this script (and
        // nothing since) is undone everywhere at once.
        if super::code_nav::history_owns_undo(core, ui, &path, redo) && !core.is_playing() {
            super::code_nav::undo_project_step(core, ui, redo);
            ctx.memory_mut(|m| m.request_focus(super::script_editor::editor_id(&path)));
        } else {
            super::script_editor::undo_text(ctx, ui, &path, redo);
        }
        return;
    }
    if !cmd.enabled(core) {
        return;
    }
    match cmd {
        Command::Save => save(core, ui),
        Command::SaveAll => save_all(core, ui),
        Command::SaveAs => ui.dialog = Some(Dialog::SaveAs(core.scene_path.clone())),
        Command::ReloadFromDisk => {
            let r = core.reload_from_disk();
            ui.report(r, |p| {
                format!("Reloaded {p} from disk (Undo brings your version back)")
            });
        }
        Command::RecoverWork => {
            if !super::data_safety::offer_recovery(core, ui) {
                ui.status("No unsaved work to recover");
            }
        }
        Command::NewScene => request(core, ui, PendingAction::NewScene),
        Command::NewScript => {
            // Like the inspector's button: attach to the selected entity.
            let attach_to = core
                .selection
                .primary()
                .filter(|_| core.selection.len() == 1);
            let name = attach_to
                .map(|id| script_name_for(&core.active_world().name(id)))
                .filter(|n| n != "untitled")
                .unwrap_or_else(|| "new_script".into());
            ui.dialog = Some(Dialog::NewScript {
                name,
                dir: super::dialogs::default_script_dir(&ui.assets.dir, false),
                template: 0,
                attach_to,
            })
        }
        // Imports default to a folder per type (assets/models,
        // assets/materials, ...), not to whatever folder the browser shows.
        // The system file dialog (when there is one) opens right away over the Import
        // dialog, whose built-in browser stays usable.
        Command::Import => {
            let mut d = super::import_dialog::ImportDialog::new(Vec::new(), "");
            d.browse(super::import_dialog::start_dir(
                ui.prefs.last_import_dir.as_deref(),
                &core.project_dir,
            ));
            ui.native_dialogs
                .request(super::native_dialog::PickKind::Files, &d.browse_dir);
            ui.dialog = Some(Dialog::Import(Box::new(d)))
        }
        Command::NewMaterial => {
            ui.dialog = Some(Dialog::NewMaterial {
                dir: super::dialogs::default_material_dir(&ui.assets.dir),
                name: "New Material".into(),
            })
        }
        Command::NewDataAsset => {
            ui.dialog = Some(super::dialogs::new_data_asset(&ui.assets.dir));
        }
        Command::NewSequence => {
            ui.dialog = Some(Dialog::NewSequence {
                dir: super::dialogs::default_sequence_dir(&ui.assets.dir),
                name: "New Sequence".into(),
            })
        }
        Command::RenderSequence => {
            super::sequence_ui::commit_all(core, ui);
            ui.dialog = Some(Dialog::RenderSequence(Box::new(
                super::sequence_render::RenderDialog::new(core, ui),
            )));
        }
        Command::NewMaterialGraph => {
            ui.dialog = Some(Dialog::NewMaterialGraph {
                dir: super::dialogs::default_material_dir(&ui.assets.dir),
                name: "New Material Graph".into(),
            })
        }
        Command::NewMaterialFunction => {
            ui.dialog = Some(Dialog::NewMaterialFunction {
                dir: super::dialogs::default_material_dir(&ui.assets.dir),
                name: "New Material Function".into(),
                layer: false,
            })
        }
        Command::RetargetAnimations => super::retarget_ui::open(core, ui),
        Command::NewAnimGraph => {
            // From a selected animated model: a graph for its clips, assigned to it.
            let animated = core.selection.primary().and_then(|id| {
                let a = core
                    .active_world()
                    .get::<ember_runtime::core::Animator>(id)?;
                Some((id, a.source.clone()))
            });
            let (model, attach) = match &animated {
                Some((id, src)) => (src.as_str(), Some(*id)),
                None => ("", None),
            };
            ui.dialog = Some(super::dialogs::new_anim_graph(
                &super::dialogs::default_anim_graph_dir(&ui.assets.dir, &ui.assets.dirs),
                model,
                attach,
            ));
        }
        Command::Export => {
            ui.dialog = Some(Dialog::Export(Box::new(
                super::export_dialog::ExportDialog::open(default_export_dir(core), &ui.prefs),
            )))
        }
        // Every way out asks about unsaved work (menu, Ctrl+Q, window close).
        Command::Quit => request(core, ui, PendingAction::Quit),
        Command::Undo | Command::Redo => {
            let redo = cmd == Command::Redo;
            let was_dirty = core.history.is_dirty();
            let r = if redo { core.redo() } else { core.undo() };
            if let Some(Some(label)) = ui.report(r, |_| String::new()) {
                let note = undo_note(redo, &label, was_dirty, core.history.is_dirty());
                if note.crossed {
                    ui.toast(ember_runtime::LogLevel::Warn, note.text.clone());
                }
                ui.status(note.text);
            }
        }
        Command::ShowHistory => ui.focus_tab(Tab::History),
        Command::Copy => copy_selection(core, ui, ctx),
        Command::Cut => cut_selection(core, ui, ctx),
        Command::Paste => paste(core, ui, ctx, None),
        Command::PasteAsChild => {
            let p = core.selection.primary();
            paste(core, ui, ctx, p);
        }
        Command::Duplicate => duplicate_selection(core, ui),
        Command::Delete => delete_selection(core, ui),
        Command::SelectAll => super::focus::select_all(core, ui),
        Command::Deselect => core.selection.clear(),
        Command::Rename => {
            if let Some(id) = core.selection.primary() {
                super::hierarchy::start_rename(core, ui, id);
            }
        }
        Command::ToggleVisibility => toggle_visibility(core, ui),
        Command::Frame => ui.actions.push(Action::FrameSelection),
        Command::LocalView => toggle_local_view(core, ui),
        Command::Group => group_selection(core, ui),
        Command::NewFolder => new_folder(core, ui, false),
        Command::MoveToNewFolder => new_folder(core, ui, true),
        Command::SetActiveFolder => {
            if let Some(f) = core.selection.primary() {
                set_active_folder(core, ui, Some(f));
            }
        }
        Command::ClearActiveFolder => set_active_folder(core, ui, None),
        Command::ToggleLock => toggle_flag(core, ui, Flag::Locked),
        Command::ToggleSelectAsGroup => toggle_flag(core, ui, Flag::SelectAsGroup),
        Command::AlignX => align_selection(core, ui, Arrange::Align(0)),
        Command::AlignY => align_selection(core, ui, Arrange::Align(1)),
        Command::AlignZ => align_selection(core, ui, Arrange::Align(2)),
        Command::DistributeX => align_selection(core, ui, Arrange::Distribute(0)),
        Command::DistributeY => align_selection(core, ui, Arrange::Distribute(1)),
        Command::DistributeZ => align_selection(core, ui, Arrange::Distribute(2)),
        Command::DropToFloor => align_selection(core, ui, Arrange::DropToFloor),
        Command::SnapToGrid => {
            let step = ui.prefs.snap_translate;
            align_selection(core, ui, Arrange::SnapToGrid(step))
        }
        Command::AlignToSurface => align_selection(core, ui, Arrange::AlignToSurface),
        Command::PlayFromHere => play_from_here(core, ui),
        Command::ToggleMaximize => ui.toggle_maximize(),
        Command::PlayToggle => toggle_play(core, ui),
        Command::Stop => stop_play(core, ui),
        Command::Pause => {
            let paused = core.play.as_ref().is_some_and(|p| p.paused);
            let _ = core.set_paused(!paused);
            ui.focus_paused = false;
        }
        Command::TogglePauseOnFocusLoss => {
            ui.prefs.pause_on_focus_loss = !ui.prefs.pause_on_focus_loss;
            ui.prefs_save_now = true;
            ui.status(if ui.prefs.pause_on_focus_loss {
                "The game pauses while the editor is in the background"
            } else {
                "The game keeps running while the editor is in the background"
            });
        }
        Command::Step => {
            let _ = core.set_paused(true);
            let r = core.step(1, 1.0 / 60.0);
            ui.report(r, |_| String::new());
        }
        Command::ToolMove => ui.gizmo_mode = GizmoMode::Translate,
        Command::ToolRotate => ui.gizmo_mode = GizmoMode::Rotate,
        Command::ToolScale => ui.gizmo_mode = GizmoMode::Scale,
        Command::ToolResize => ui.gizmo_mode = GizmoMode::Resize,
        Command::ModalMove => modal_transform::start(core, ui, ModalKind::Move),
        Command::ModalRotate => modal_transform::start(core, ui, ModalKind::Rotate),
        Command::ModalScale => modal_transform::start(core, ui, ModalKind::Scale),
        Command::ToggleSpace => {
            ui.gizmo_space = match ui.gizmo_space {
                GizmoSpace::World => GizmoSpace::Local,
                GizmoSpace::Local => GizmoSpace::World,
            }
        }
        Command::ToggleSnap => {
            ui.prefs.snap = !ui.prefs.snap;
            ui.prefs_dirty = true;
            ui.status(if ui.prefs.snap {
                "Snapping on (hold Ctrl while dragging to move freely)"
            } else {
                "Snapping off (hold Ctrl while dragging to snap)"
            });
        }
        Command::SnapStepHalve => super::level_tools::step_snap(ui, false),
        Command::SnapStepDouble => super::level_tools::step_snap(ui, true),
        Command::ToggleSurfaceSnap => {
            ui.prefs.surface_snap = !ui.prefs.surface_snap;
            ui.prefs_dirty = true;
        }
        Command::CollapseAll => super::hierarchy::collapse_all(core.active_world(), ui),
        Command::CollapseOthers => {
            let keep = core.selection.ids().to_vec();
            super::hierarchy::collapse_others(core.active_world(), ui, &keep);
        }
        Command::ToggleCompactHierarchy => {
            ui.prefs.hierarchy_compact = !ui.prefs.hierarchy_compact;
            ui.prefs_dirty = true;
        }
        Command::ToggleSurfaceAlign => {
            ui.prefs.surface_align = !ui.prefs.surface_align;
            ui.prefs_dirty = true;
            ui.status(if ui.prefs.surface_align {
                "Align to surface normal on: dropped and surface-snapped objects stand up from the surface"
            } else {
                "Align to surface normal off: dropped and surface-snapped objects keep their rotation"
            });
        }
        Command::ScatterTool => super::scatter_tool::toggle(core, ui),
        Command::PaintTool => super::paint_tool::toggle(core, ui),
        Command::CreatePrefabVariant => create_prefab_variant(core, ui),
        Command::EditableChildren => toggle_children_locked(core, ui),
        Command::ToggleObjectSnap => {
            ui.prefs.snap_to_objects = !ui.prefs.snap_to_objects;
            ui.prefs_dirty = true;
            ui.status(if ui.prefs.snap_to_objects {
                "Snap to objects on: moved pieces meet their neighbours' faces and edges"
            } else {
                "Snap to objects off"
            });
        }
        Command::DuplicateArray => super::level_tools::open_array_dialog(core, ui),
        Command::Palette => ui.palette = Some(Default::default()),
        Command::ResetLayout => {
            ui.reset_layout();
            ui.view.orientation = true;
        }
        Command::CompactLayout => super::layouts::apply(ui, super::layouts::LayoutPreset::Compact),
        Command::ToggleBottomPanel => match super::dock_fit::bottom_panel_tab(&ui.dock) {
            Some(tab) => {
                super::dock_fit::toggle(ui, &tab);
            }
            None => ui.status("This layout has no panel under the scene view"),
        },
        Command::SaveLayoutAs => {
            ui.dialog = Some(Dialog::SaveLayout {
                name: String::new(),
            })
        }
        Command::Preferences => ui.dialog = Some(Dialog::Preferences),
        Command::Shortcuts => ui.dialog = Some(Dialog::Shortcuts),
        Command::InputActions => {
            ui.input_actions.reload();
            ui.dialog = Some(Dialog::InputActions);
        }
        Command::ProjectSettings => {
            ui.dialog = Some(Dialog::ProjectSettings(Box::new(
                super::project_settings_ui::ProjectSettingsDraft::new(core.project_settings()),
            )));
        }
        Command::ReloadPlugins => {
            let n = core.reload_all_plugins();
            ui.status(format!("Reloaded {n} editor plugin(s)"));
        }
        Command::ToggleGrid => ui.view.grid = !ui.view.grid,
        Command::ToggleStats => ui.view.stats = !ui.view.stats,
        Command::ToggleCollisionShapes => {
            ui.view.play_collision = !ui.view.play_collision;
            ui.status(if ui.view.play_collision {
                "Collision shapes show while playing: solid green, triggers blue, kill zones and hazards red"
            } else {
                "Collision shapes hidden"
            });
        }
        Command::ToggleDrawTiming => {
            // Draw timings show in the statistics overlay: turning them on shows it.
            ui.view.draw_timing = !ui.view.draw_timing;
            ui.view.stats |= ui.view.draw_timing;
        }
        Command::ToggleGameUi => {
            ui.view.game_ui_always = !ui.view.game_ui_always;
            ui.status(if ui.view.game_ui_always {
                "Game UI always shown in the scene view"
            } else {
                "Game UI shown only while a UI canvas or element is selected"
            });
        }
        Command::ToggleNavMesh => ui.view.navmesh = !ui.view.navmesh,
        Command::ToggleLightProbes => ui.view.probes = !ui.view.probes,
        Command::NavBake => super::nav_tools::bake(core, ui),
        Command::NavClear => super::nav_tools::clear(core, ui),
        Command::NavFitBounds => super::nav_tools::fit_bounds(core, ui),
        Command::SplineAddPoint
        | Command::SplineDropToGround
        | Command::NewPathForSelection
        | Command::PatrolAddWaypoint => super::spline_edit::run(cmd, ctx, core, ui),
        Command::UiNativeSize => super::ui_tools::set_native_size(core, ui),
        Command::UiAnchorPreset(preset, set_pivot, snap) => {
            super::ui_tools::apply_anchor_preset(core, ui, preset, set_pivot, snap)
        }
        Command::BakeReflectionProbes => {
            let count = core.bake_reflection_probes();
            ui.status(format!("Baking {count} reflection probe(s)"));
        }
        Command::BakeLighting => {
            let r = core.bake_irradiance_volumes(None);
            ui.report(r, |ids| {
                format!("Baking {} irradiance volume(s)", ids.len())
            });
        }
        Command::CancelLightingBake => {
            if core.cancel_irradiance_bake() {
                ui.status("Lighting bake cancelled");
            }
        }
        Command::BakeLightmaps => {
            let r = core.bake_lightmaps();
            ui.report(r, |n| {
                format!(
                    "Baking lightmaps of {n} object{}",
                    if *n == 1 { "" } else { "s" }
                )
            });
        }
        Command::CancelLightmapBake => {
            if core.cancel_lightmap_bake() {
                ui.status("Lightmap bake cancelled");
            }
        }
        Command::ToggleSimpleInspector => {
            ui.prefs.inspector_simple = !ui.prefs.inspector_simple;
            ui.prefs_dirty = true;
            ui.status(if ui.prefs.inspector_simple {
                "Simple inspector: advanced settings at their defaults are hidden"
            } else {
                "Full inspector: every setting is shown"
            });
        }
        Command::ToggleParticlePreview => {
            let on = !core.particle_preview_enabled();
            core.set_particle_preview(on);
            ui.status(if on {
                "Particle preview on: emitters play in the scene view"
            } else {
                "Particle preview off"
            });
        }
        Command::ShowScene => ui.focus_tab(Tab::Scene),
        Command::ShowHierarchy => ui.focus_tab(Tab::Hierarchy),
        Command::ShowInspector => ui.focus_tab(Tab::Inspector),
        Command::ShowWorld => ui.focus_tab(Tab::World),
        Command::ShowAssets => ui.focus_tab(Tab::Assets),
        Command::ShowStarterContent => ui.focus_tab(Tab::Library),
        Command::ShowConsole => ui.focus_tab(Tab::Console),
        Command::DebugContinue
        | Command::DebugStepOver
        | Command::DebugStepInto
        | Command::DebugStepOut
        | Command::DebugPause
        | Command::DebugToggleBreakpoint
        | Command::ShowDebug => super::debugger::run(cmd, ctx, core, ui),
        Command::ShowConnections => super::connections_panel::run(cmd, ui),
        Command::ShowSaves => super::saves_panel::run(cmd, ui),
        Command::ShowTests | Command::RunAllTests | Command::RunScriptTests => {
            super::test_panel::run(cmd, core, ui);
        }
        Command::ShowProfiler | Command::ProfilerRecord | Command::ProfilerExport => {
            super::profiler_panel::run(cmd, core, ui);
        }
        Command::Find => super::search_panel::request_find(ui, super::find::FindRequest::Find),
        Command::Replace => {
            super::search_panel::request_find(ui, super::find::FindRequest::Replace)
        }
        Command::FindInFiles => super::search_panel::open_find_in_files(ctx, core, ui),
        Command::ReplaceInFiles => {
            super::replace_files::open_replace_in_files(ctx, core, ui);
        }
        Command::FindUsages => match ui.assets.selected.clone() {
            Some(path) => super::search_panel::show_usages(core, ui, &path),
            None => ui.status("Select an asset in the Assets panel first"),
        },
        Command::View(v) => v.run(core, ui),
        Command::Mesh(m) => m.run(core, ui),
        Command::GoToLine
        | Command::GoToDefinition
        | Command::FindReferences
        | Command::RenameSymbol
        | Command::SignatureHelp
        | Command::ToggleComment
        | Command::DeleteLine
        | Command::MoveLineUp
        | Command::MoveLineDown
        | Command::CopyLineUp
        | Command::CopyLineDown
        | Command::SelectLine
        | Command::SelectNextOccurrence => match script_target(ui) {
            Some(path) => super::code_nav::run(cmd, ctx, core, ui, &path),
            None => ui.status(format!("{} works in a script tab", cmd.label())),
        },
        Command::ToggleSoftWrap => {
            ui.prefs.code_soft_wrap = !ui.prefs.code_soft_wrap;
            ui.prefs_save_now = true;
            ui.status(if ui.prefs.code_soft_wrap {
                "Soft wrap on: long lines wrap at the script editor's edge"
            } else {
                "Soft wrap off: long lines scroll sideways"
            });
        }
        Command::ToggleCodeLigatures => {
            ui.prefs.code_ligatures = !ui.prefs.code_ligatures;
            ui.prefs_save_now = true;
            ui.status(if ui.prefs.code_ligatures {
                "Font ligatures on (never inside strings or comments)"
            } else {
                "Font ligatures off: every character draws as typed"
            });
        }
        Command::CloseTab => match active_script(ui) {
            Some(path) => super::script_editor::request_close(ui, &path),
            None => ui.status("No script tab is active"),
        },
        Command::GettingStarted => super::doc_viewer::open(ui, "getting-started.md"),
        Command::InteractiveTutorial => super::tour::start(core, ui),
    }
}

/// Where a command's keyboard shortcuts work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandScope {
    /// From every panel (Save, Undo, Play, the palette).
    Global,
    /// Acts on the scene selection or the viewport: only while the Scene
    /// view or the Hierarchy owns the keyboard or is under the pointer
    /// (see [`super::focus`]), so a key pressed in the inspector never
    /// changes the scene.
    Scene,
    /// Acts on the script editor: only while a script tab owns the keyboard
    /// (keys shared with scene commands, such as Ctrl+G or F2, go to the
    /// script there and to the scene elsewhere).
    Script,
}

/// The script of the active tab in the focused dock leaf.
pub fn active_script(ui: &mut UiState) -> Option<String> {
    match ui.dock.find_active_focused() {
        Some((_, Tab::Script(p))) => Some(p.clone()),
        _ => None,
    }
}

/// A menu entry for a command (icon, label, shortcut, enabled state).
pub fn menu_item(m: &mut Ui, cmd: Command, core: &mut EditorCore, ui: &mut UiState) {
    let text = format!("{}  {}", cmd.icon(), cmd.label());
    let b = egui::Button::new(text).shortcut_text(cmd.shortcut_text(m.ctx()));
    if m.add_enabled(enabled_in(cmd, m.ctx(), core, ui), b)
        .clicked()
    {
        let ctx = m.ctx().clone();
        run(cmd, &ctx, core, ui);
        m.close();
    }
}

/// Remembers whether a menu or popup was open as the frame started: the
/// Esc that closes it (egui does, while drawing it) must not also deselect.
pub fn note_open_menus(ctx: &egui::Context) {
    let open = egui::Popup::is_any_open(ctx);
    ctx.data_mut(|d| d.insert_temp(menu_open_id(), open));
}

fn menu_open_id() -> egui::Id {
    egui::Id::unique("menu_open_at_frame_start")
}

/// Handles the keyboard shortcuts of every command, with the effective
/// keymap (see [`super::keymap`]):
///
/// * While a text field has focus, plain keys and text-editing chords
///   (Ctrl+A/C/V/X/Z, …) belong to the field; function keys of global
///   commands still work (F5 plays from the script editor).
/// * Scene commands only run while the Scene view or the Hierarchy owns
///   the keyboard or is under the pointer ([`super::focus`]).
/// * Flying the camera (right mouse held) keeps the plain keys for WASD.
pub fn handle_shortcuts(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    flying: bool,
) {
    if ui.dialog.is_some() || ui.palette.is_some() || ui.view_tools.modal.is_some() {
        return;
    }
    // While the game has the keyboard only the debugger's keys (Break, ...)
    // and the play controls' chords (Shift+F5, ...) reach the editor.
    let game = ui.game_input;
    // A rename that has not reached its text field yet (the hierarchy
    // row or the rename window appears next frame) already owns the
    // keys: what the user types is the new name, never a scene shortcut.
    let text_focus = ctx.memory(|m| m.focused().is_some()) || ui.renaming.is_some();
    let now = ctx.input(|i| i.time);
    if text_focus {
        ui.text_focus_at = Some(now);
    }
    let backspace_for_text = backspace_meant_for_text(ui, now);
    let scene_ok = super::focus::scene_keys_active(ctx, ui);
    let script_ok = script_scope(ui).is_some();
    let selection_ok = super::focus::selection_keys_active(ctx, ui);
    let allowed = |cmd: Command| match cmd.scope() {
        CommandScope::Global => true,
        CommandScope::Script => script_ok,
        CommandScope::Scene => scene_ok || (selection_ok && cmd.works_from_inspector()),
    };
    // Esc cancels a shape being drawn (also from its size fields).
    if !game {
        super::draw_tool::handle_keys(ctx, ui);
    }
    // Mesh edit mode's own keys (1 / 2 / 3, Delete, Esc) come first.
    if scene_ok && !text_focus && !flying && !game {
        super::mesh_edit_ui::handle_keys(ctx, core, ui);
    }
    let keymap = super::keymap::current(ctx);
    // Keys of script commands, which scene commands leave alone while a
    // script owns the keyboard.
    let script_keys: Vec<KeyboardShortcut> = keymap
        .match_order()
        .into_iter()
        .filter(|(c, _, _)| c.scope() == CommandScope::Script)
        .map(|(_, s, _)| s)
        .collect();
    let mut fire = Vec::new();
    let mut refused: Option<(Command, KeyboardShortcut)> = None;
    let mut refused_backspace = false;
    let menu_open = ctx.data(|d| d.get_temp::<bool>(menu_open_id())) == Some(true);
    let mut plugin_fire: Vec<String> = Vec::new();
    ctx.input_mut(|i| {
        // Keys given to editor plugins' menu items and commands (Keyboard
        // Shortcuts > Editor plugins) work like global commands: not while
        // the game or a fly camera has the keyboard, not as typing in a
        // text field, not inside an open edit.
        if !game && !core.is_editing() {
            for (id, keys) in keymap.plugin_entries() {
                for shortcut in keys {
                    let fly_key =
                        shortcut.modifiers.is_none() || shortcut.modifiers == Modifiers::SHIFT;
                    if (text_focus && blocked_by_text(Command::ReloadPlugins, shortcut))
                        || (flying && fly_key)
                    {
                        continue;
                    }
                    if super::keymap::consume_exact(i, shortcut) && !plugin_fire.contains(id) {
                        plugin_fire.push(id.clone());
                    }
                }
            }
        }
        for (cmd, shortcut, _) in keymap.match_order() {
            // Esc closing a menu (a right-click menu, say) does only that.
            if menu_open && shortcut.logical_key == Key::Escape && shortcut.modifiers.is_none() {
                continue;
            }
            // The play controls' keys stop, pause and step the game from
            // inside it in every preset (Godot's F8, Unity's Ctrl+P,
            // Unreal's Alt+P); see `Command::takes_key_from_game`.
            let play_key = cmd.takes_key_from_game(&shortcut);
            if (cmd.is_debug() && !cmd.enabled(core)) || (game && !cmd.is_debug() && !play_key) {
                continue;
            }
            // Flying takes the letter keys, with Shift for speed.
            let fly_key = shortcut.modifiers.is_none() || shortcut.modifiers == Modifiers::SHIFT;
            if (text_focus && blocked_by_text(cmd, &shortcut)) || (flying && fly_key) {
                continue;
            }
            // Backspace just after typing in a search box (or while the
            // Hierarchy is filtered) was meant for the text: it never
            // deletes objects then; Delete still does.
            if cmd == Command::Delete
                && shortcut.logical_key == Key::Backspace
                && backspace_for_text
            {
                if super::keymap::consume_exact(i, &shortcut) {
                    refused_backspace = true;
                }
                continue;
            }
            // A gizmo, handle or field drag has its undo step open: a
            // second edit inside it would be recorded twice.
            if core.is_editing() && cmd.edits_scene() {
                continue;
            }
            if cmd.scope() == CommandScope::Script && !script_ok {
                continue;
            }
            if cmd.scope() == CommandScope::Scene
                && !scene_ok
                && script_ok
                && script_keys.contains(&shortcut)
            {
                continue;
            }
            if !allowed(cmd) {
                // Swallow the key so nothing else acts on it, and explain
                // chords (a stray letter needs no message).
                if super::keymap::consume_exact(i, &shortcut)
                    && (!shortcut.modifiers.is_none() || cmd == Command::Delete)
                {
                    refused = Some((cmd, shortcut));
                }
                continue;
            }
            if super::keymap::consume_exact(i, &shortcut) && !fire.contains(&cmd) {
                fire.push(cmd);
            }
        }
        // The windowing layer turns Ctrl+C / Ctrl+X / Ctrl+V into clipboard
        // events instead of key presses; outside text fields they run what
        // the keymap binds to those chords (nothing when unbound).
        if !text_focus {
            for (cmd, op) in clipboard_commands(&i.events, &keymap) {
                if (cmd.is_debug() && !cmd.enabled(core)) || (game && !cmd.is_debug()) {
                    continue;
                }
                if !allowed(cmd) {
                    refused = Some((cmd, op.chords()[0]));
                    continue;
                }
                if core.is_editing() && cmd.edits_scene() {
                    continue;
                }
                // A paste event carries the system clipboard: entities
                // (copied here, or in another editor) replace the internal
                // clipboard; anything else (text copied elsewhere since) is
                // not mistaken for the entities copied before it.
                if op == super::keymap::ClipboardOp::Paste
                    && let Some(system) = paste_event_text(&i.events)
                {
                    if !paste_allowed(cmd, system) {
                        ui.status("The clipboard holds no entities to paste");
                        continue;
                    }
                    if crate::core::is_entity_clipboard(system) {
                        ui.clipboard = Some(system.to_string());
                    }
                }
                if !fire.contains(&cmd) {
                    fire.push(cmd);
                }
            }
        }
    });
    if refused_backspace {
        ui.status(format!(
            "Backspace did not delete anything: it was likely meant for the search text. Press {} to delete the selection.",
            Command::Delete.shortcut_text(ctx)
        ));
    }
    if let Some((cmd, shortcut)) = refused {
        ui.status(format!(
            "{} ({}) works in the Scene view or the Hierarchy; the {} has the keyboard. Click the scene or the hierarchy first.",
            cmd.label(),
            ctx.format_shortcut(&shortcut),
            super::focus::scope_name(ui)
        ));
    }
    for cmd in fire {
        run(cmd, ctx, core, ui);
    }
    for id in plugin_fire {
        run_plugin_key(core, ui, &id);
    }
}

/// Runs the plugin action a key is bound to (`plugin::function`), or says
/// why it cannot: its plugin is not running (deleted, failed to load,
/// switched off) or no longer has that menu item.
fn run_plugin_key(core: &mut EditorCore, ui: &mut UiState, id: &str) {
    let Some((plugin, function)) = id.rsplit_once("::") else {
        return;
    };
    let found = super::plugins_ui::actions(core)
        .into_iter()
        .any(|a| a.plugin == plugin && a.function == function);
    if found {
        super::plugins_ui::run_action(core, ui, plugin, function);
    } else {
        ui.status(format!(
            "The key is bound to {function} of {plugin}, which is not running. Fix the plugin and use Tools > Reload Editor Plugins, or change the key in Keyboard Shortcuts."
        ));
    }
}

/// How long after a text field loses the keyboard Backspace still counts
/// as meant for its text.
pub const BACKSPACE_TEXT_GRACE: f64 = 3.0;

/// Is a Backspace at `now` likely meant for text rather than for deleting
/// the selection? Yes within [`BACKSPACE_TEXT_GRACE`] seconds of a text
/// field having the keyboard, and while the Hierarchy's search box holds
/// text (the user clears it with Backspace; Lena's Ctrl+A, Backspace
/// deleted 50 objects instead).
pub fn backspace_meant_for_text(ui: &UiState, now: f64) -> bool {
    !ui.hierarchy.filter.is_empty()
        || ui
            .text_focus_at
            .is_some_and(|t| now - t <= BACKSPACE_TEXT_GRACE)
}

/// Does a focused text field own this key? Plain keys and the text-editing
/// chords do; function keys of global commands (F5, F1, …) type nothing and
/// stay the editor's, and a chord bound to Close Script Tab (Ctrl+W)
/// closes the tab from its code.
pub fn blocked_by_text(cmd: Command, shortcut: &KeyboardShortcut) -> bool {
    // Script commands work from the script editor's text: function keys
    // and chords type nothing there.
    if cmd.scope() == CommandScope::Script {
        let plain = shortcut.modifiers.is_none() || shortcut.modifiers == Modifiers::SHIFT;
        return plain && !super::keymap::is_function_key(shortcut.logical_key);
    }
    if cmd.scope() == CommandScope::Global
        && super::keymap::is_function_key(shortcut.logical_key)
        && !shortcut.modifiers.command
    {
        return false;
    }
    if cmd == Command::CloseTab && !shortcut.modifiers.is_none() {
        return false;
    }
    // A Shift-only chord types a capital letter or symbol (Shift+E is "E"
    // in a name field, not Rotate with the Mouse).
    let types_text = shortcut.modifiers.is_none() || shortcut.modifiers == Modifiers::SHIFT;
    types_text
        || matches!(
            cmd,
            Command::Undo
                | Command::Redo
                | Command::Copy
                | Command::Cut
                | Command::Paste
                | Command::PasteAsChild
                | Command::SelectAll
                | Command::Duplicate
                | Command::DuplicateArray
                | Command::ToggleMaximize
                // Alt+J types a character on macOS; Ctrl+1 in a field
                // must not overwrite a saved view.
                | Command::View(_)
        )
}

/// Runs the shortcuts that text fields would otherwise swallow, before the
/// panels are drawn: egui's text widgets treat Ctrl+H as Backspace and
/// Ctrl+W as "delete word", which would edit the script instead of opening
/// Replace or closing the tab. The user's keymap decides the keys.
pub fn intercept_text_shortcuts(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    if ui.game_input || ui.dialog.is_some() || ui.palette.is_some() {
        return;
    }
    // Only inside a script editor: elsewhere Ctrl+H stays the text field's
    // own (or, with nothing focused, the normal shortcut pass handles it).
    let focused = ctx.memory(|m| m.focused());
    let script = focused.and_then(|f| {
        ui.scripts
            .keys()
            .find(|p| super::script_editor::owns_focus(p, f))
            .cloned()
    });
    let Some(script) = script else {
        return;
    };
    let keymap = super::keymap::current(ctx);
    // Undo right after a rename or replace across files that wrote this
    // script takes the whole step back, before the text field's own undo
    // sees the key.
    for (cmd, redo) in [(Command::Undo, false), (Command::Redo, true)] {
        if core.is_playing() || !super::code_nav::history_owns_undo(core, ui, &script, redo) {
            continue;
        }
        let hit = keymap
            .bindings(cmd)
            .iter()
            .any(|s| ctx.input_mut(|i| super::keymap::consume_exact(i, s)));
        if hit {
            super::code_nav::undo_project_step(core, ui, redo);
        }
    }
    for cmd in [Command::Replace, Command::CloseTab] {
        // Exact modifiers (Ctrl+Shift+W is not Ctrl+W), and the text-field
        // rule: a plain key bound here types into the script instead.
        let hit = keymap
            .bindings(cmd)
            .iter()
            .filter(|s| !blocked_by_text(cmd, s))
            .any(|s| ctx.input_mut(|i| super::keymap::consume_exact(i, s)));
        if hit && cmd.enabled(core) {
            run(cmd, ctx, core, ui);
        }
    }
}

// ---------------------------------------------------------------- helpers

/// Every default binding of every command (`true`: not its first one) in
/// the order they are matched (see [`super::keymap::Keymap::match_order`]).
pub fn shortcut_order() -> Vec<(Command, KeyboardShortcut, bool)> {
    super::keymap::Keymap::default().match_order()
}

/// The text of the frame's paste event (Ctrl+V), if any.
pub fn paste_event_text(events: &[egui::Event]) -> Option<&str> {
    events.iter().find_map(|e| match e {
        egui::Event::Paste(t) => Some(t.as_str()),
        _ => None,
    })
}

/// May the command the keymap binds to the paste chord run for a paste
/// event carrying `system` (the system clipboard)? The entity pastes only
/// when it holds entities; any other command bound there runs as usual.
pub fn paste_allowed(cmd: Command, system: &str) -> bool {
    !matches!(cmd, Command::Paste | Command::PasteAsChild)
        || crate::core::is_entity_clipboard(system)
}

/// Editor commands for the clipboard events of a frame (`Copy`, `Cut`,
/// `Paste`): the commands the keymap binds to the chords that produce them
/// (by default Copy, Cut and Paste; nothing when the user unbound them).
pub fn clipboard_commands(
    events: &[egui::Event],
    keymap: &super::keymap::Keymap,
) -> Vec<(Command, super::keymap::ClipboardOp)> {
    let mut out: Vec<(Command, super::keymap::ClipboardOp)> = Vec::new();
    for e in events {
        let Some(op) = super::keymap::ClipboardOp::of_event(e) else {
            continue;
        };
        if let Some(cmd) = keymap.clipboard_command(op)
            && !out.iter().any(|(c, _)| *c == cmd)
        {
            out.push((cmd, op));
        }
    }
    out
}

/// Opens a file, folder or URL with the desktop's default application.
pub fn open_external(target: &str) -> Result<(), String> {
    let os = if cfg!(windows) {
        DesktopOs::Windows
    } else if cfg!(target_os = "macos") {
        DesktopOs::MacOs
    } else {
        DesktopOs::Other
    };
    let (program, args) = open_command_for(os, target);
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    spawn_detached(cmd).map_err(|e| format!("cannot open {target}: {e}"))
}

/// The desktop family [`open_command_for`] builds a command for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopOs {
    /// Windows: Explorer.
    Windows,
    /// macOS: `open`.
    MacOs,
    /// Linux and other freedesktop systems: `xdg-open`.
    Other,
}

/// The program and arguments that open `target` on `os`. On Windows this is
/// `explorer.exe <target>`, never `cmd /C start`: cmd re-parses the line,
/// so a path with `&`, `^` or `%` would run something else or be split.
/// Explorer gets the path with backslashes (it does not accept `/`); URLs
/// pass unchanged and open in the default browser.
pub fn open_command_for(os: DesktopOs, target: &str) -> (&'static str, Vec<String>) {
    match os {
        DesktopOs::Windows => {
            let is_url = target.contains("://");
            let arg = if is_url {
                target.to_string()
            } else {
                target.replace('/', "\\")
            };
            ("explorer.exe", vec![arg])
        }
        DesktopOs::MacOs => ("open", vec![target.to_string()]),
        DesktopOs::Other => ("xdg-open", vec![target.to_string()]),
    }
}

/// Starts `cmd` without its standard streams and without waiting for it;
/// a background thread waits for it to exit so it does not linger as a
/// zombie process.
pub fn spawn_detached(mut cmd: std::process::Command) -> std::io::Result<()> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::Builder::new()
        .name("reap-child".into())
        .spawn(move || {
            if let Err(e) = child.wait() {
                log::warn!("waiting for a started program failed: {e}");
            }
        })?;
    Ok(())
}

/// Default export folder: next to the project (`<project>-build`), so
/// builds never end up inside the project or its version control.
pub fn default_export_dir(core: &EditorCore) -> String {
    let dir = core
        .project_dir
        .canonicalize()
        .unwrap_or_else(|_| core.project_dir.clone());
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "game".into());
    match dir.parent() {
        Some(parent) => parent.join(format!("{name}-build")).display().to_string(),
        None => dir.join("build").display().to_string(),
    }
}

/// Saves the active document: the focused script, else the scene (or the
/// prefab being edited). Like every code editor, Save in a script tab
/// leaves the scene alone (the status bar says when it has unsaved
/// changes); [`save_all`] saves everything.
pub fn save(core: &mut EditorCore, ui: &mut UiState) {
    if let Some((_, Tab::Script(path))) = ui.dock.find_active_focused().map(|(r, t)| (r, t.clone()))
    {
        super::script_editor::save(core, ui, &path);
        return;
    }
    if core.is_playing() {
        ui.error("Stop play mode before saving the scene");
        return;
    }
    let r = core.save_scene(None);
    super::data_safety::report_save(core, ui, r, None, |p| format!("Saved {p}"));
}

/// Saves every modified script and the scene (or the prefab being edited)
/// when it has unsaved changes (not while playing).
pub fn save_all(core: &mut EditorCore, ui: &mut UiState) {
    let scripts = super::script_editor::dirty_scripts(ui);
    for p in &scripts {
        super::script_editor::save(core, ui, p);
    }
    let saved = scripts.len() - super::script_editor::dirty_scripts(ui).len();
    let scripts_text = match saved {
        0 => String::new(),
        1 => "1 script".to_string(),
        n => format!("{n} scripts"),
    };
    if core.has_unsaved_changes() {
        if core.is_playing() {
            ui.error("Stop play mode before saving the scene");
            return;
        }
        let r = core.save_scene(None);
        super::data_safety::report_save(core, ui, r, None, |p| {
            if scripts_text.is_empty() {
                format!("Saved {p}")
            } else {
                format!("Saved {scripts_text} and {p}")
            }
        });
    } else if saved > 0 {
        ui.status(format!("Saved {scripts_text}"));
    } else if scripts.is_empty() {
        ui.status("Everything is saved");
    }
}

/// Runs `action` now, or asks first when the scene has unsaved changes.
pub fn request(core: &mut EditorCore, ui: &mut UiState, action: PendingAction) {
    let scripts_dirty = !super::script_editor::dirty_scripts(ui).is_empty();
    let leaves_app = matches!(action, PendingAction::Quit | PendingAction::OpenProject(_));
    if core.has_unsaved_changes() || (leaves_app && scripts_dirty) {
        ui.dialog = Some(Dialog::UnsavedChanges(action));
    } else {
        perform(core, ui, action);
    }
}

/// Prepares for the action the user chose "Don't save" for: a prefab open
/// for editing is closed without saving. The scene is left as it is, still
/// marked unsaved: the action replaces it (opening another scene, starting
/// a new one, switching projects), and if that fails or is cancelled the
/// unsaved work is still there and still protected.
pub fn discard_changes(core: &mut EditorCore) {
    if core.prefab_mode().is_some() {
        let _ = core.close_prefab(false);
    }
}

/// Performs a pending action without asking.
pub fn perform(core: &mut EditorCore, ui: &mut UiState, action: PendingAction) {
    match action {
        PendingAction::Quit => ui.actions.push(Action::Quit),
        PendingAction::OpenScene(path) => {
            let r = core.open_scene(&path);
            ui.report(r, |_| format!("Opened {path}"));
        }
        PendingAction::OpenProject(dir) => {
            let exe = std::env::current_exe()
                .ok()
                .filter(|p| p.exists())
                .or_else(|| std::env::args_os().next().map(std::path::PathBuf::from));
            let Some(exe) = exe else {
                ui.error("cannot locate the editor executable");
                return;
            };
            let mut cmd = std::process::Command::new(exe);
            match &dir {
                Some(d) => cmd.arg("--project").arg(d),
                None => cmd.arg("--launcher"),
            };
            match cmd.spawn() {
                // The new process takes over; this one closes.
                Ok(_) => {
                    discard_changes(core);
                    ui.actions.push(Action::Quit);
                }
                Err(e) => {
                    // This editor stays: what it discarded is unsaved again.
                    ui.safety.discarded = false;
                    ui.error(format!("cannot start the editor: {e}"));
                }
            }
        }
        PendingAction::NewScene => {
            ui.dialog = Some(Dialog::NewScene {
                name: "New Scene".into(),
            })
        }
        // "Don't save" already closed it (see `discard_changes`).
        PendingAction::ClosePrefab if core.prefab_mode().is_none() => ui.prefab.invalidate(),
        PendingAction::ClosePrefab => super::prefab_ui::close(core, ui, false),
    }
}

/// Starts or stops play mode. Starting with script errors asks first.
pub fn toggle_play(core: &mut EditorCore, ui: &mut UiState) {
    if core.is_playing() {
        stop_play(core, ui);
        return;
    }
    // Only scripts the scene actually uses can break play mode.
    let used: std::collections::BTreeSet<String> = core
        .world
        .ecs()
        .query::<&Script>()
        .iter()
        .filter(|s| !s.disabled && !s.path.is_empty())
        .map(|s| s.path.clone())
        .collect();
    let mut problems: Vec<(String, usize, usize, String)> = Vec::new();
    for p in &used {
        match core.assets.read_string(p) {
            Ok(src) => {
                for d in core
                    .check_script_source(p, &src)
                    .into_iter()
                    .filter(|d| d.is_error())
                {
                    problems.push((p.clone(), d.line as usize, d.col as usize, d.message));
                }
            }
            Err(_) => problems.push((p.clone(), 0, 0, "file not found".into())),
        }
    }
    if !problems.is_empty() {
        ui.dialog = Some(Dialog::PlayWithErrors(problems));
        return;
    }
    start_play(core, ui);
}

/// Leaves play mode (the scene returns to its edited state).
pub fn stop_play(core: &mut EditorCore, ui: &mut UiState) {
    if !core.is_playing() {
        return;
    }
    core.stop_play();
    ui.game_input = false;
    ui.focus_paused = false;
    ui.status("Stopped");
}

/// What the status bar says after an undo or redo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoNote {
    /// The message.
    pub text: String,
    /// The step left the saved state: the scene no longer matches its file
    /// (also shown as a warning toast).
    pub crossed: bool,
}

/// The note for undoing (or, with `redo`, redoing) the step `label`, given
/// whether the scene differed from its file before and after. Leaving the
/// saved state is a warning, like the save-point marks of Photoshop's and
/// Unity's history lists; coming back to it is said too.
pub fn undo_note(redo: bool, label: &str, was_dirty: bool, now_dirty: bool) -> UndoNote {
    let verb = if redo { "Redid" } else { "Undid" };
    let back = if redo { "Undo" } else { "Redo" };
    let (text, crossed) = match (was_dirty, now_dirty) {
        (false, true) => (
            format!(
                "{verb} {label}: past the last save, the scene no longer matches its file ({back} goes back to it)"
            ),
            true,
        ),
        (true, false) => (format!("{verb} {label}: back to the saved scene"), false),
        _ => (format!("{verb} {label}"), false),
    };
    UndoNote { text, crossed }
}

/// Follows the editor window's focus: with **Pause When the Editor Loses
/// Focus** on, a running game pauses when the window goes to the
/// background and resumes when it comes back, unless the user paused or
/// resumed it in between (then their choice stands). The status bar says
/// why the game stopped ([`focus_pause_note`]).
pub fn window_focus_changed(core: &mut EditorCore, ui: &mut UiState, focused: bool) {
    let running = core
        .play
        .as_ref()
        .is_some_and(|p| !p.paused && !p.sim.is_debug_paused());
    if !focused {
        if ui.prefs.pause_on_focus_loss && running && core.set_paused(true).is_ok() {
            ui.focus_paused = true;
        }
        return;
    }
    if std::mem::take(&mut ui.focus_paused) && core.play.as_ref().is_some_and(|p| p.paused) {
        let _ = core.set_paused(false);
    }
}

/// The status bar's note while the game is paused because the editor is
/// in the background, `None` otherwise.
pub fn focus_pause_note(core: &EditorCore, ui: &UiState) -> Option<&'static str> {
    (ui.focus_paused && core.play.as_ref().is_some_and(|p| p.paused))
        .then_some("paused while the editor is in the background")
}

/// Enters play mode unconditionally.
pub fn start_play(core: &mut EditorCore, ui: &mut UiState) {
    // The game reads graphs from disk: an edit still being made is written first.
    super::anim_graph_ui::commit_all(core, ui);
    super::material_graph_ui::commit_all(core, ui);
    super::sequence_ui::commit_all(core, ui);
    core.end_sequence_preview();
    if ui.prefs.console_clear_on_play {
        core.log.clear();
    }
    let r = core.start_play();
    if ui
        .report(r, |_| {
            "Playing · the game has the keyboard and mouse (Shift+Esc or a click on another panel gives them back)".into()
        })
        .is_some()
    {
        ui.focus_tab(Tab::Scene);
        // Like Unity's Game view on Play: the game has the keyboard and
        // mouse at once, with no click into the view first. The click on
        // the Play button that started it is still in flight (its release
        // may come this frame or the next): it must neither reach the game
        // nor count as a click elsewhere that takes the input back.
        super::viewport::capture_game_input(core, ui);
        ui.capture_click = true;
    }
}

/// Copies the selection to the system clipboard (and an internal buffer).
pub fn copy_selection(core: &mut EditorCore, ui: &mut UiState, ctx: &egui::Context) {
    let roots = core.selection.roots(core.active_world());
    match core.copy_entities(&roots) {
        Ok(text) => {
            ctx.copy_text(text.clone());
            ui.clipboard = Some(text);
            ui.status(format!(
                "Copied {} entit{}",
                roots.len(),
                if roots.len() == 1 { "y" } else { "ies" }
            ));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// Cuts the selected subtrees: a later paste into this scene moves them
/// back with their ids (see [`EditorCore::cut_entities`]).
pub fn cut_selection(core: &mut EditorCore, ui: &mut UiState, ctx: &egui::Context) {
    let roots = core.selection.roots(core.active_world());
    if roots.is_empty() {
        return;
    }
    match core.cut_entities(&roots) {
        Ok(text) => {
            ctx.copy_text(text.clone());
            ui.clipboard = Some(text);
            ui.status(format!(
                "Cut {} entit{}",
                roots.len(),
                if roots.len() == 1 { "y" } else { "ies" }
            ));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// Pastes the internal clipboard under `parent`.
pub fn paste(
    core: &mut EditorCore,
    ui: &mut UiState,
    _ctx: &egui::Context,
    parent: Option<EntityId>,
) {
    let Some(text) = ui.clipboard.clone() else {
        ui.status("Nothing to paste");
        return;
    };
    let r = core.paste_entities(&text, parent);
    if let Some(ids) = ui.report(r, |ids| {
        format!(
            "Pasted {} entit{}",
            ids.len(),
            if ids.len() == 1 { "y" } else { "ies" }
        )
    }) {
        core.selection.set_many(ids);
    }
}

/// Duplicates the selected subtrees and selects the copies.
pub fn duplicate_selection(core: &mut EditorCore, ui: &mut UiState) {
    let roots = core.selection.roots(core.active_world());
    if roots.is_empty() {
        return;
    }
    let r = core.duplicate_entities(&roots);
    if let Some(ids) = ui.report(r, |_| String::new()) {
        let last = ids.last().copied();
        core.selection.set_many(ids);
        // The copies are shown (and scrolled to) in the hierarchy, so the
        // user sees what was duplicated.
        if let Some(last) = last {
            super::hierarchy::reveal(core.active_world(), ui, last);
        }
    }
}

/// Deletes the selected subtrees.
pub fn delete_selection(core: &mut EditorCore, ui: &mut UiState) {
    let roots = core.selection.roots(core.active_world());
    if roots.is_empty() {
        return;
    }
    if needs_delete_confirmation(core.active_world(), &roots) {
        let world = core.active_world();
        let entities = roots.iter().map(|r| 1 + world.descendants(*r).len()).sum();
        ui.dialog = Some(Dialog::DeleteObjects {
            ids: roots,
            entities,
        });
        return;
    }
    delete_roots(core, ui, roots);
}

/// Deleting more root objects than this at once asks first.
pub const CONFIRM_DELETE_OVER: usize = 10;

/// Does deleting `roots` ask first? More than [`CONFIRM_DELETE_OVER`]
/// objects, or every top-level object of a scene that has several (a
/// Select All followed by a stray Delete), while editing; in play mode
/// deletions are temporary and never ask.
pub fn needs_delete_confirmation(world: &World, roots: &[EntityId]) -> bool {
    if roots.len() > CONFIRM_DELETE_OVER {
        return true;
    }
    let top: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|e| world.parent(*e).is_none())
        .collect();
    top.len() >= 3 && top.iter().all(|t| roots.contains(t))
}

/// Deletes `roots` (and their subtrees) as one undo step and reports it.
pub fn delete_roots(core: &mut EditorCore, ui: &mut UiState, roots: Vec<EntityId>) {
    let roots: Vec<EntityId> = roots
        .into_iter()
        .filter(|r| core.active_world().contains(*r))
        .collect();
    if roots.is_empty() {
        return;
    }
    let n = roots.len();
    // Prefab parts deleted from an instance: say it is an override and
    // where to get them back (Unity records a removed object the same way).
    let world = core.active_world();
    let parts: Vec<(String, String)> = roots
        .iter()
        .filter_map(|&r| {
            let m = ember_runtime::core::prefab::membership_of(world, r)?;
            (!m.is_root).then(|| {
                (
                    world.name(r).to_string(),
                    super::prefab_ui::short_name(&m.path).to_string(),
                )
            })
        })
        .collect();
    let r = core.delete_entities(&roots);
    if r.is_ok() {
        ui.prefab.invalidate();
    }
    ui.report(r, |removed| {
        if let [(name, prefab)] = parts.as_slice()
            && n == 1
        {
            format!(
                "Deleted \"{name}\" from this instance of {prefab}: an override, marked {} on the row it was under (click there to restore it; Prefab › Apply deletes it from the prefab)",
                icons::MINUS
            )
        } else if !parts.is_empty() {
            format!(
                "Deleted {n} object(s), {} of them prefab parts (overrides of their instances, marked {} in the Hierarchy)",
                parts.len(),
                icons::MINUS
            )
        } else if n == 1 {
            format!(
                "Deleted {} entit{}",
                removed.len(),
                if removed.len() == 1 { "y" } else { "ies" }
            )
        } else {
            format!("Deleted {n} objects ({} entities)", removed.len())
        }
    });
}

/// Groups the selected roots under a new empty entity placed at the centre
/// of their current world positions (see [`EditorCore::group_entities`]).
pub fn group_selection(core: &mut EditorCore, ui: &mut UiState) {
    let roots = core.selection.roots(core.active_world());
    if roots.is_empty() {
        return;
    }
    // With snapping on, the pivot lands on the move grid (and so do the
    // positions of pieces placed on it, inside the group).
    let step = if ui.prefs.snap {
        ui.prefs.snap_translate
    } else {
        0.0
    };
    let r = core.group_entities_on_grid(&roots, "Group", step);
    if let Some(g) = ui.report(r, |_| "Grouped".into()) {
        core.selection.set(Some(g));
        super::hierarchy::start_rename(core, ui, g);
    }
}

/// Makes `folder` the active folder new objects go into, or clears it
/// (Set as Active Folder, a click on a folder row, the ✕ of the
/// hierarchy's "Adding to" bar), saying so in the status bar.
pub fn set_active_folder(core: &mut EditorCore, ui: &mut UiState, folder: Option<EntityId>) {
    if core.active_folder() == folder {
        return;
    }
    let r = core.set_active_folder(folder);
    if r.is_ok()
        && let Some(f) = folder
    {
        // Where new objects will go is in view (and stays open).
        super::hierarchy::reveal_row(core.active_world(), ui, f);
        super::hierarchy::set_open(ui, f, true);
    }
    let name = folder.map(|f| core.active_world().name(f).to_string());
    ui.report(r, |_| match name {
        Some(n) => format!("New objects now go into the folder \"{n}\""),
        None => "New objects now go to the scene root".into(),
    });
}

/// Creates a hierarchy folder (New Folder) or moves the selection into a
/// new one (Move to New Folder). The folder goes where the selection is
/// when that is a folder or the scene root, else at the root; it is
/// selected and renamed at once.
pub fn new_folder(core: &mut EditorCore, ui: &mut UiState, with_selection: bool) {
    let world = core.active_world();
    let roots = if with_selection {
        core.selection.roots(world)
    } else {
        Vec::new()
    };
    let parent = if with_selection {
        let mut parents: Vec<Option<EntityId>> = roots.iter().map(|&r| world.parent(r)).collect();
        parents.dedup();
        match parents.as_slice() {
            [p] if world.may_hold_folder(*p) => *p,
            _ => None,
        }
    } else {
        // Inside the active or selected folder, else at the root.
        core.placement_nest().parent
    };
    let r = core.create_scene_folder("", parent, &roots);
    if let Some(f) = ui.report(r, |_| String::new()) {
        core.selection.set(Some(f));
        super::hierarchy::reveal(core.active_world(), ui, f);
        super::hierarchy::start_rename(core, ui, f);
    }
}

/// An editor flag the hierarchy toggles per object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    /// Not pickable in the scene view (see [`ember_runtime::core::EditorFlags::locked`]).
    Locked,
    /// Picked as a whole (see [`ember_runtime::core::EditorFlags::select_as_group`]).
    SelectAsGroup,
}

impl Flag {
    /// Is the flag set on `id`?
    pub fn get(self, world: &World, id: EntityId) -> bool {
        let f = world.editor_flags(id);
        match self {
            Flag::Locked => f.locked,
            Flag::SelectAsGroup => f.select_as_group,
        }
    }
}

/// Sets `flag` on `ids` (`on`), as one undo step named after the change.
pub fn set_flag(core: &mut EditorCore, ui: &mut UiState, ids: &[EntityId], flag: Flag, on: bool) {
    let label = match (flag, on) {
        (Flag::Locked, true) => "Lock Picking",
        (Flag::Locked, false) => "Unlock Picking",
        (Flag::SelectAsGroup, true) => "Select as Group",
        (Flag::SelectAsGroup, false) => "Select Parts Directly",
    };
    let r = core.set_editor_flags(ids, label, |f| match flag {
        Flag::Locked => f.locked = on,
        Flag::SelectAsGroup => f.select_as_group = on,
    });
    let n = ids.len();
    ui.report(r, |_| match (flag, on) {
        (Flag::Locked, true) => format!(
            "Locked {n} object(s): the scene view no longer picks them (unlock with the lock icon in the Hierarchy)"
        ),
        (Flag::Locked, false) => format!("Unlocked {n} object(s)"),
        (Flag::SelectAsGroup, true) => {
            "A click in the scene view now selects the whole group; click again for a part".into()
        }
        (Flag::SelectAsGroup, false) => "A click in the scene view now selects the parts".into(),
    });
}

/// Toggles `flag` on the selection: set on all when the primary entity
/// has it off, cleared otherwise.
pub fn toggle_flag(core: &mut EditorCore, ui: &mut UiState, flag: Flag) {
    let Some(primary) = core.selection.primary() else {
        return;
    };
    let on = !flag.get(core.active_world(), primary);
    let ids = core.selection.ids().to_vec();
    set_flag(core, ui, &ids, flag, on);
}

/// Hides the selection's meshes when the primary entity's mesh is shown,
/// shows them otherwise (the Hide / Show Selection command, H).
pub fn toggle_visibility(core: &mut EditorCore, ui: &mut UiState) {
    let roots = core.selection.roots(core.active_world());
    let world = core.active_world();
    let meshes: Vec<EntityId> = roots
        .iter()
        .flat_map(|&r| subtree_meshes(world, r))
        .collect();
    if meshes.is_empty() {
        ui.status("Nothing to hide: the selection has no meshes");
        return;
    }
    // Anything showing: hide it all; all hidden: show it all.
    let any_visible = meshes
        .iter()
        .any(|&id| world.get::<MeshRenderer>(id).is_some_and(|m| m.visible));
    set_visible(core, ui, &meshes, !any_visible);
}

/// Enters the scene view's local view on the selection and frames it, or leaves the
/// local view that is on (the camera goes back): Blender's numpad `/`, Unity's Shift+H.
pub fn toggle_local_view(core: &mut EditorCore, ui: &mut UiState) {
    if core.leave_local_view() {
        ui.status("Local view off: the whole scene shows again");
        return;
    }
    let ids = core.selection.ids().to_vec();
    match core.enter_local_view(&ids) {
        Ok(shown) => {
            ui.actions.push(Action::FrameSelection);
            ui.status(format!(
                "Local view: {shown} object{} shown, the rest hidden from the view only (the scene is unchanged)",
                if shown == 1 { "" } else { "s" }
            ));
        }
        Err(e) => ui.error(e.to_string()),
    }
}

/// The meshes of `id` and everything under it, in id order: what its eye
/// in the hierarchy shows and hides (a folder's, a group's or a model's
/// whole content, as hiding a parent does in Godot).
pub fn subtree_meshes(world: &World, id: EntityId) -> Vec<EntityId> {
    let mut ids = vec![id];
    ids.extend(world.descendants(id));
    ids.sort();
    ids.retain(|&e| world.has::<MeshRenderer>(e));
    ids
}

/// How many meshes of `id`'s subtree show and how many are hidden (`None`:
/// no meshes).
pub fn subtree_visibility(world: &World, id: EntityId) -> Option<(usize, usize)> {
    let meshes = subtree_meshes(world, id);
    if meshes.is_empty() {
        return None;
    }
    let shown = meshes
        .iter()
        .filter(|&&e| world.get::<MeshRenderer>(e).is_some_and(|m| m.visible))
        .count();
    Some((shown, meshes.len() - shown))
}

/// Shows or hides meshes (one undo step).
pub fn set_visible(core: &mut EditorCore, ui: &mut UiState, ids: &[EntityId], visible: bool) {
    let label = if visible { "Show" } else { "Hide" };
    let r = core.edit(label, |w, _| {
        for &id in ids {
            if let Some(mut m) = w.get_mut::<MeshRenderer>(id) {
                m.visible = visible;
            }
        }
        Ok(())
    });
    ui.report(r, |_| String::new());
}

/// The point the camera looks at on the grid (see [`spawn_point_snapped`]),
/// not rounded to a snap step.
pub fn spawn_point(core: &EditorCore) -> Vec3 {
    spawn_point_snapped(core, 0.0)
}

/// Where new objects appear: on the grid (at the grid height) under the
/// centre of the view (within 60 m), else in front of the camera at the
/// focus distance clamped to 2..12 m (orthographic views: the middle of
/// the view); moved clear of other objects ([`free_spot`]) and rounded to
/// the move snap step `step` so new objects line up with the snap grid.
pub fn spawn_point_snapped(core: &EditorCore, step: f32) -> Vec3 {
    let cam = &core.editor_camera;
    let eye = cam.eye();
    let fwd = cam.forward();
    let ground = core.grid_height();
    let mut p = if cam.ortho {
        // Orthographic views: the middle of the view, on the grid when
        // looking down at it.
        let mut f = cam.focus;
        if fwd.y < -0.05 {
            f.y = ground;
        }
        f
    } else {
        cam.position() + fwd * cam.distance.clamp(2.0, 12.0)
    };
    if !cam.ortho && fwd.y < -0.05 {
        let t = (ground - eye.y) / fwd.y;
        if t > 0.0 && t < 60.0 {
            p = eye + fwd * t;
        }
    }
    let p = free_spot(core, p);
    snap_xz(p, step)
}

/// `p` with X and Z rounded to `step` (unchanged for an invalid step).
pub fn snap_xz(p: Vec3, step: f32) -> Vec3 {
    if !(step.is_finite() && step > 0.0) {
        return p;
    }
    Vec3::new(
        (p.x / step).round() * step,
        p.y,
        (p.z / step).round() * step,
    )
}

/// The yaw (about +Y) that turns a piece's local +Z away from the camera,
/// snapped to 90°: ramps and stairs then rise away from the viewer, the
/// way one would walk up them. Looking (almost) straight down, "away" is
/// the top of the screen.
pub fn facing_yaw(cam: &crate::camera::EditorCamera) -> f32 {
    let flat = |v: Vec3| Vec3::new(v.x, 0.0, v.z);
    let fwd = cam.forward();
    let f = if flat(fwd).length() > 0.1 {
        flat(fwd)
    } else {
        flat(cam.up())
    };
    if f.length_squared() < 1e-8 {
        return 0.0;
    }
    let yaw = f.x.atan2(f.z);
    let q = (yaw / std::f32::consts::FRAC_PI_2).round() * std::f32::consts::FRAC_PI_2;
    // -0.0 and ±π are the same orientation; keep results canonical.
    if q <= -std::f32::consts::PI + 1e-4 {
        std::f32::consts::PI
    } else if q == 0.0 {
        0.0
    } else {
        q
    }
}

/// Nudges `p` sideways (along the camera's right, alternating sides) until
/// no existing object's origin is within a metre, so new objects don't
/// appear inside others.
pub fn free_spot(core: &EditorCore, p: Vec3) -> Vec3 {
    let world = core.active_world();
    let occupied: Vec<Vec3> = world
        .entities()
        .into_iter()
        .filter(|&e| world.has::<MeshRenderer>(e))
        .filter(|&e| {
            // Ignore large objects such as floors: compare horizontal size.
            world.global_transform(e).to_transform().scale.max_element() < 4.0
        })
        .map(|e| world.global_transform(e).translation())
        .collect();
    let right = {
        let r = core.editor_camera.right();
        Vec3::new(r.x, 0.0, r.z).normalize_or(Vec3::X)
    };
    let clear = |q: Vec3| {
        occupied
            .iter()
            .all(|o| Vec2::new(o.x - q.x, o.z - q.z).length() > 1.1)
    };
    for i in 0..16 {
        let k = ((i + 1) / 2) as f32 * 1.5 * if i % 2 == 0 { 1.0 } else { -1.0 };
        let q = p + right * k;
        if clear(q) {
            return q;
        }
    }
    p
}

/// The group of [`PRESETS`] with the ready-to-play gameplay pieces.
pub const GAMEPLAY_GROUP: &str = "Gameplay";

/// The group of [`PRESETS`] with the ready-made particle effects.
pub const EFFECTS_GROUP: &str = "Effects";

/// Preset entities offered by the create menus: (group, icon of the
/// group's submenu, [(label, icon)]). The unnamed first group is shown
/// flat at the top; the others are submenus, so the menu fits a
/// 768-pixel-high screen however many presets there are.
pub const PRESETS: &[(&str, &str, &[(&str, &str)])] = &[
    ("", "", &[("Empty", icons::CROSSHAIR)]),
    (
        "3D Objects",
        icons::CUBE,
        &[
            ("Cube", icons::CUBE),
            ("Sphere", icons::SPHERE),
            ("Plane", icons::SQUARE),
            ("Cylinder", icons::CYLINDER),
            ("Capsule", icons::CYLINDER),
            ("Cone", icons::TRIANGLE),
        ],
    ),
    (
        "Blockout",
        icons::HOUSE,
        &[
            ("Wall", icons::SQUARE),
            ("Wall with Door", icons::HOUSE),
            ("Wall with Window", icons::FRAME_CORNERS),
            ("Platform", icons::SQUARES_FOUR),
            ("Ramp", icons::TRIANGLE),
            ("Stairs", icons::STACK),
            ("Pillar", icons::SQUARE),
            ("Round Pillar", icons::CYLINDER),
        ],
    ),
    (
        "Physics",
        icons::ATOM,
        &[
            ("Physics Cube", icons::CUBE),
            ("Physics Sphere", icons::SPHERE),
            ("Player Character", icons::PERSON_SIMPLE_RUN),
            ("Static Floor", icons::SQUARE),
        ],
    ),
    (
        // Ready-to-play pieces with their scripts (`crate::core::GameplayPreset` labels).
        GAMEPLAY_GROUP,
        icons::FLAG,
        &[
            ("Spawn Point", icons::MAP_PIN),
            ("Checkpoint", icons::FLAG),
            ("Kill Zone", icons::SKULL),
            ("Jump Pad", icons::ARROW_FAT_UP),
            ("Goal", icons::FLAG_CHECKERED),
            ("Coin", icons::COINS),
            ("Moving Platform", icons::ARROWS_HORIZONTAL),
            ("Disappearing Platform", icons::CUBE_TRANSPARENT),
            ("Spinner", icons::ARROWS_CLOCKWISE),
            ("Spinning Platform", icons::CIRCLE),
            ("Enemy", icons::GHOST),
            ("Game Rules + HUD", icons::TROPHY),
            ("Title Screen", icons::GAME_CONTROLLER),
            ("Multiplayer", icons::GLOBE),
        ],
    ),
    (
        "Lights",
        icons::LIGHTBULB,
        &[
            ("Directional Light", icons::SUN),
            ("Point Light", icons::LIGHTBULB),
            ("Spot Light", icons::FLASHLIGHT),
            ("Area Light", icons::SQUARE),
            ("Disc Light", icons::CIRCLE),
            ("Light Strip", icons::MINUS),
        ],
    ),
    (
        // Ready-made particle effects; the labels are `EffectPreset::label`s.
        EFFECTS_GROUP,
        icons::FIRE,
        &[
            ("Sparkles", icons::SPARKLE),
            ("Sparkle Burst", icons::SNOWFLAKE),
            ("Fire", icons::FIRE),
            ("Smoke", icons::CLOUD),
            ("Dust", icons::WIND),
            ("Magic Swirl", icons::ARROWS_CLOCKWISE),
            ("Decal", icons::PAINT_BRUSH),
        ],
    ),
    (
        "Volumes",
        icons::BOUNDING_BOX,
        &[
            ("Trigger Zone", icons::SELECTION),
            ("Post-process Volume", icons::FILM_STRIP),
            ("Reflection Probe", icons::PLANET),
            ("Irradiance Volume", icons::CUBE_TRANSPARENT),
        ],
    ),
    (
        "Navigation",
        icons::MOUNTAINS,
        &[
            ("NavMesh Surface", icons::MOUNTAINS),
            // A spline for path followers and patrols (`core::splines`).
            ("Path", icons::PATH),
        ],
    ),
    (
        "Audio",
        icons::SPEAKER_HIGH,
        &[("Audio Source", icons::SPEAKER_HIGH)],
    ),
    (
        "Camera",
        icons::VIDEO_CAMERA,
        &[("Camera", icons::VIDEO_CAMERA)],
    ),
];

/// The "create entity" menu body.
pub fn create_menu(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState, parent: Option<EntityId>) {
    create_menu_at(m, core, ui, parent, None);
}

/// The "create entity" menu body creating at `at` (the scene view's
/// right-clicked spot) instead of the spawn point: Empty and Folder, then
/// one submenu per kind of object (the Game UI submenu after Effects).
/// Without a `parent` and with one object selected, "Empty Child" adds an
/// empty under it (the hierarchy's "Create child" menu offers every
/// preset as a child).
pub fn create_menu_at(
    m: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    parent: Option<EntityId>,
    at: Option<Placement>,
) {
    // Where the new object goes, when that is a folder.
    if parent.is_none()
        && let Some(f) = core.placement_nest().parent
    {
        m.label(
            egui::RichText::new(format!(
                "{}  Into {}",
                icons::FOLDER_OPEN,
                core.active_world().name(f)
            ))
            .color(super::theme::PALETTE.accent)
            .size(12.0),
        )
        .on_hover_text(if core.active_folder() == Some(f) {
            "The active folder receives new objects (right-click it in the Hierarchy to clear)"
        } else {
            "The selected folder receives new objects"
        });
        m.separator();
    }
    for (group, icon, items) in PRESETS {
        if group.is_empty() {
            for (name, icon) in *items {
                if m.button(format!("{icon}  {name}")).clicked() {
                    let id = create_preset_at(core, ui, name, parent, at);
                    rename_created(core, ui, id);
                    m.close();
                }
            }
            // Folders and child empties right after Empty, before the kinds.
            create_menu_organise(m, core, ui, parent, at);
            m.separator();
            continue;
        }
        m.menu_button(format!("{icon}  {group}"), |m| {
            for (name, icon) in *items {
                if m.button(format!("{icon}  {name}")).clicked() {
                    let id = create_preset_at(core, ui, name, parent, at);
                    rename_created(core, ui, id);
                    m.close();
                }
            }
            if *group == EFFECTS_GROUP {
                project_effects_menu(m, core, ui, parent, at);
            }
        });
        if *group == EFFECTS_GROUP {
            m.menu_button(format!("{}  Game UI", icons::SQUARES_FOUR), |m| {
                for preset in crate::core::UiPreset::ALL {
                    if m.button(preset.label()).clicked() {
                        let parent = parent.or_else(|| core.selection.primary());
                        let r = core.create_ui(preset, parent);
                        if let Some(id) = ui.report(r, |_| format!("Created {}", preset.label())) {
                            core.selection.set(Some(id));
                            super::hierarchy::reveal(core.active_world(), ui, id);
                            rename_created(core, ui, Some(id));
                        }
                        m.close();
                    }
                }
            });
        }
    }
}

/// The project's shared effect assets at the end of Create → Effects: each
/// creates an emitter following that asset (see
/// [`EditorCore::create_effect_from_asset`]).
fn project_effects_menu(
    m: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    parent: Option<EntityId>,
    at: Option<Placement>,
) {
    let paths = core.effect_assets();
    if paths.is_empty() {
        return;
    }
    m.separator();
    m.label(
        egui::RichText::new("Project effects")
            .color(super::theme::PALETTE.text_dim)
            .size(11.0),
    );
    for path in paths {
        let name = ember_runtime::core::effect_asset::effect_name(&path).to_string();
        if m.button(format!("{}  {name}", icons::FIRE))
            .on_hover_text(format!(
                "{path}: a shared effect; the new emitter follows its changes"
            ))
            .clicked()
        {
            create_effect_asset_at(core, ui, &path, parent, at);
            m.close();
        }
    }
}

/// Creates an emitter following the effect asset `path` where Create puts new
/// objects (a little above the ground), selected.
pub fn create_effect_asset_at(
    core: &mut EditorCore,
    ui: &mut UiState,
    path: &str,
    parent: Option<EntityId>,
    at: Option<Placement>,
) -> Option<EntityId> {
    let at = at.unwrap_or_else(|| {
        Placement::upright(
            spawn_point_snapped(core, ui.prefs.snap_translate),
            super::place_palette::placement_yaw(core, ui),
        )
    });
    let parent = parent.or_else(|| core.placement_nest().parent);
    let r = core.create_effect_from_asset(path, at.ground + at.up() * 0.05, parent);
    let id = ui.report(r, |_| {
        format!(
            "Created {} (follows {path})",
            ember_runtime::core::effect_asset::effect_name(path)
        )
    })?;
    core.selection.set(Some(id));
    super::hierarchy::reveal(core.active_world(), ui, id);
    Some(id)
}

/// The Folder and Empty Child entries of the create menus.
fn create_menu_organise(
    m: &mut Ui,
    core: &mut EditorCore,
    ui: &mut UiState,
    parent: Option<EntityId>,
    at: Option<Placement>,
) {
    let world = core.active_world();
    // Folders hold placed objects without moving them, so they go at the
    // root or in other folders only.
    if world.may_hold_folder(parent)
        && !core.is_playing()
        && m.button(format!("{}  Folder", icons::FOLDER_PLUS))
            .clicked()
    {
        let parent = parent.or_else(|| core.placement_nest().parent);
        let r = core.create_scene_folder("", parent, &[]);
        if let Some(f) = ui.report(r, |_| String::new()) {
            core.selection.set(Some(f));
            super::hierarchy::reveal(core.active_world(), ui, f);
            super::hierarchy::start_rename(core, ui, f);
        }
        m.close();
    }
    // Always listed (the entries below keep their places), enabled with
    // one object selected.
    if parent.is_none() {
        let sel = (core.selection.len() == 1)
            .then(|| core.selection.primary())
            .flatten();
        let hover = match sel {
            Some(sel) => format!(
                "An empty object under {}",
                super::inspector::entity_label(core.active_world(), sel)
            ),
            None => "Select one object to add an empty object under it".to_string(),
        };
        let r = m
            .add_enabled(
                sel.is_some(),
                egui::Button::new(format!("{}  Empty Child", icons::CROSSHAIR)),
            )
            .on_hover_text(&hover)
            .on_disabled_hover_text(&hover);
        if r.clicked()
            && let Some(sel) = sel
        {
            let id = create_preset_at(core, ui, "Empty", Some(sel), at);
            rename_created(core, ui, id);
            m.close();
        }
    }
}

/// Starts the inline rename of an object just made from a Create menu
/// (Unity): what the user types next is its name, never a scene shortcut.
/// Not in play mode (play-mode objects are temporary).
pub fn rename_created(core: &EditorCore, ui: &mut UiState, id: Option<EntityId>) {
    if let Some(id) = id
        && !core.is_playing()
        && core.active_world().contains(id)
        && core.selection.primary() == Some(id)
    {
        super::hierarchy::start_rename(core, ui, id);
    }
}

fn primitive_of(preset: &str) -> Option<Primitive> {
    Some(match preset {
        "Cube" | "Physics Cube" => Primitive::Cube,
        "Sphere" | "Physics Sphere" => Primitive::Sphere,
        "Plane" => Primitive::Plane,
        "Cylinder" => Primitive::Cylinder,
        "Capsule" | "Player Character" => Primitive::Capsule,
        "Cone" => Primitive::Cone,
        "Static Floor" => Primitive::Cube,
        _ => return None,
    })
}

/// The collider that matches a primitive mesh (in the mesh's local space).
pub fn fitted_collider(p: Primitive) -> ColliderShape {
    match p {
        Primitive::Sphere => ColliderShape::Sphere { radius: 0.5 },
        Primitive::Capsule => ColliderShape::Capsule {
            half_height: 0.5,
            radius: 0.5,
        },
        Primitive::Cylinder | Primitive::Cone => ColliderShape::Cylinder {
            half_height: 0.5,
            radius: 0.5,
        },
        Primitive::Plane => ColliderShape::Box {
            half_extents: Vec3::new(0.5, 0.01, 0.5),
        },
        // A wedge's exact shape is a convex hull (a `MeshCollider`, which
        // blockout ramps get); its box is the closest simple shape.
        Primitive::Cube | Primitive::Wedge => ColliderShape::Box {
            half_extents: Vec3::splat(0.5),
        },
    }
}

/// Creates a preset entity at the spawn point (or under `parent`).
pub fn create_preset(
    core: &mut EditorCore,
    ui: &mut UiState,
    preset: &str,
    parent: Option<EntityId>,
) {
    create_preset_at(core, ui, preset, parent, None);
}

/// Whether a Create preset is a blockout piece (always stands upright).
pub fn is_blockout_preset(preset: &str) -> bool {
    matches!(
        preset,
        "Wall"
            | "Wall with Door"
            | "Wall with Window"
            | "Platform"
            | "Ramp"
            | "Stairs"
            | "Pillar"
            | "Round Pillar"
    )
}

/// Creates a preset entity standing at `at` (the placement palette), or
/// at the spawn point; selects it and returns it. Without a `parent` the
/// new object goes where placed pieces go (the end of the scene root, or
/// a selected hierarchy folder, under a numbered name: see
/// [`crate::core::placement`]); with one it becomes its child.
pub fn create_preset_at(
    core: &mut EditorCore,
    ui: &mut UiState,
    preset: &str,
    parent: Option<EntityId>,
    at: Option<Placement>,
) -> Option<EntityId> {
    let nest = parent.is_none().then(|| core.placement_nest());
    create_preset_nested(core, ui, preset, parent, at, nest)
}

/// [`create_preset_at`] with an explicit hierarchy spot: with `nest` the
/// object keeps its world placement there and gets a unique name; else it
/// goes under `parent` (at its origin unless `at` places it). A Player
/// Character also wears the Starter Content humanoid
/// ([`EditorCore::dress_default_character`]); one undo step either way.
pub fn create_preset_nested(
    core: &mut EditorCore,
    ui: &mut UiState,
    preset: &str,
    parent: Option<EntityId>,
    at: Option<Placement>,
    nest: Option<Nest>,
) -> Option<EntityId> {
    core.as_one_step(|core| {
        let id = create_preset_object(core, ui, preset, parent, at, nest)?;
        if preset == "Player Character" && !core.is_playing() {
            if let Err(e) = core.dress_default_character(id) {
                core.log.warn(
                    "editor",
                    format!("the new player keeps its capsule look: {e}"),
                );
            }
            core.selection.set(Some(id));
        }
        Some(id)
    })
}

/// The object of [`create_preset_nested`] (without the player's model).
fn create_preset_object(
    core: &mut EditorCore,
    ui: &mut UiState,
    preset: &str,
    parent: Option<EntityId>,
    at: Option<Placement>,
    nest: Option<Nest>,
) -> Option<EntityId> {
    let placed = at.is_some();
    let at = at.unwrap_or_else(|| {
        Placement::upright(
            spawn_point_snapped(core, ui.prefs.snap_translate),
            super::place_palette::placement_yaw(core, ui),
        )
    });
    if is_blockout_preset(preset) {
        return create_blockout(core, ui, preset, parent, at, nest);
    }
    if let Some(effect) = ember_runtime::core::EffectPreset::from_label(preset) {
        return create_effect(core, ui, effect, parent, at);
    }
    if preset == "Path" {
        let name = match nest {
            Some(_) => crate::core::unique_instance_name(core.active_world(), "Path"),
            None => "Path".to_string(),
        };
        let parent = nest.map_or(parent, |n| n.parent);
        // A little above the ground so the curve is not hidden in it.
        let r = core.create_path(&name, at.ground + Vec3::Y * 0.05, None, false, parent);
        let id = ui.report(r, |_| {
            "Created a path — drag its points, Ctrl+click to add more; give an object a Path Follower to ride it".to_string()
        })?;
        core.selection.set(Some(id));
        super::hierarchy::reveal(core.active_world(), ui, id);
        return Some(id);
    }
    if let Some(piece) = crate::core::GameplayPreset::from_name(preset) {
        let script = core.gameplay_script_path(piece);
        let nest = nest.unwrap_or(Nest {
            parent,
            index: None,
        });
        let r = core.create_gameplay_in(piece, at.ground, nest);
        let id = ui.report(r, |_| {
            format!(
                "Created {} with {script} attached — tune it in the Inspector",
                piece.label()
            )
        })?;
        core.selection.set(Some(id));
        super::hierarchy::reveal(core.active_world(), ui, id);
        super::assets::refresh(core, ui, true);
        return Some(id);
    }
    let ground = at.ground;
    // Objects stand off the surface along its normal (on a wall, against
    // the wall), lights a little further out.
    let up = at.up();
    let prim = primitive_of(preset);
    // Rest primitives on the ground instead of half inside it.
    let lift = match prim {
        Some(Primitive::Plane) => 0.0,
        // The 1.8 m player stands on its feet.
        Some(_) if preset == "Player Character" => PLAYER_HEIGHT * 0.5,
        Some(_) => 0.5,
        None => 0.0,
    };
    // Spot and area lights made from the menu (no surface picked) hang
    // between the camera and what it looks at, aimed at it: lit where the
    // user is looking, never behind the wall the view looks over.
    let aimed = (!placed && (preset == "Spot Light" || area_light_preset(preset).is_some()))
        .then(|| aimed_light_pose(core, ui.prefs.snap_translate))
        .flatten();
    // New lights are sized for the scene's exposure and how far they are
    // from what they light (see `core::light_defaults`).
    let light_kind = new_light_kind(preset);
    let light_intensity = light_kind.map(|kind| {
        let distance = aimed.map_or(kind.default_distance(), |(_, _, d)| d);
        core.new_light_intensity(kind, distance)
    });
    let pos = if let Some((p, _, _)) = aimed {
        p
    } else if matches!(preset, "Directional Light") {
        ground + Vec3::new(0.0, 6.0, 0.0)
    } else if matches!(preset, "Point Light") {
        ground + up * 2.0
    } else if matches!(preset, "Spot Light") {
        ground + up * 3.0
    } else if area_light_preset(preset).is_some() {
        ground + up * 2.5
    } else if let Some(height) = volume_preset_height(preset) {
        // The box stands on the ground around the spot.
        ground + up * (height * 0.5)
    } else {
        ground + up * lift
    };
    let display = match preset {
        "Physics Cube" => "Crate",
        "Physics Sphere" => "Ball",
        "Static Floor" => "Floor",
        "Player Character" => "Player",
        p => p,
    };
    let result = core.edit(&format!("Create {display}"), |w, _| {
        let id = match nest {
            Some(_) => w.spawn_named(crate::core::unique_instance_name(w, display)),
            None => w.spawn_named(display),
        };
        let mut t = Transform::from_translation(pos);
        if preset == "Static Floor" {
            t.scale = Vec3::new(10.0, 0.2, 10.0);
            t.translation.y = ground.y - 0.1;
        }
        if preset == "Trigger Zone" {
            t.scale = Vec3::splat(2.0);
            t.translation = ground + up;
        }
        if preset == "Directional Light" {
            t = Transform::from_translation(pos)
                .looking_at(ground + Vec3::new(-0.4, 0.0, -0.6), Vec3::Y);
        }
        if let Some((_, rotation, _)) = aimed {
            t.rotation = rotation;
        } else if preset == "Spot Light" || preset == "Decal" || area_light_preset(preset).is_some()
        {
            // Shining back onto the spot it was placed at (straight down on
            // a floor); spot and area lights and decals project along their -Z.
            t.rotation = Quat::from_rotation_arc(Vec3::NEG_Z, -up);
        }
        w.insert(id, t)
            .map_err(|e| EditorError::Invalid(e.to_string()))?;
        if let Some(p) = prim
            && preset != "Player Character"
        {
            let color = match preset {
                "Static Floor" => Vec3::new(0.55, 0.57, 0.6),
                _ => Vec3::splat(0.8),
            };
            w.insert(id, MeshRenderer::primitive(p, Material::color(color)))
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
        }
        match preset {
            "Physics Cube" | "Physics Sphere" => {
                let _ = w.insert(id, RigidBody::default());
                if let Some(p) = prim {
                    let _ = w.insert(
                        id,
                        Collider {
                            shape: fitted_collider(p),
                            ..Collider::default()
                        },
                    );
                }
            }
            "Static Floor" => {
                let _ = w.insert(
                    id,
                    RigidBody {
                        body_type: BodyType::Fixed,
                        ..RigidBody::default()
                    },
                );
                let _ = w.insert(id, Collider::default());
            }
            "Player Character" => {
                // A kinematic capsule of a standard 1.8 m character moved by
                // the character controller (the Player controller script
                // template drives it), with its look on a child the way
                // Godot and Unreal build characters: the body stays
                // unscaled, so anything parented to it (a camera, a model)
                // is too.
                let _ = w.insert(
                    id,
                    RigidBody {
                        body_type: BodyType::KinematicPosition,
                        ..RigidBody::default()
                    },
                );
                let _ = w.insert(
                    id,
                    Collider {
                        shape: ColliderShape::Capsule {
                            half_height: PLAYER_HEIGHT * 0.5 - PLAYER_RADIUS,
                            radius: PLAYER_RADIUS,
                        },
                        ..Collider::default()
                    },
                );
                let _ = w.insert(id, CharacterController::default());
                let _ = w.insert(id, Tags(vec!["player".into()]));
                let body = w.spawn_named("Body");
                let mut look = Transform::IDENTITY;
                // The unit capsule (2 m × 1 m) scaled to the collider.
                look.scale = Vec3::new(
                    PLAYER_RADIUS * 2.0,
                    PLAYER_HEIGHT * 0.5,
                    PLAYER_RADIUS * 2.0,
                );
                let _ = w.insert(body, look);
                let _ = w.insert(
                    body,
                    MeshRenderer::primitive(
                        Primitive::Capsule,
                        Material::color(Vec3::new(0.22, 0.5, 0.95)),
                    ),
                );
                w.set_parent(body, Some(id))
                    .map_err(|e| EditorError::Invalid(e.to_string()))?;
            }
            "Trigger Zone" => {
                let _ = w.insert(
                    id,
                    Collider {
                        is_sensor: true,
                        ..Collider::default()
                    },
                );
            }
            "Point Light" => {
                let mut light = new_point_light();
                light.intensity = light_intensity.unwrap_or(light.intensity);
                let _ = w.insert(id, light);
            }
            "Spot Light" => {
                let mut light = SpotLight::default();
                light.intensity = light_intensity.unwrap_or(light.intensity);
                let _ = w.insert(id, light);
            }
            "Directional Light" => {
                let mut light = DirectionalLight::default();
                light.intensity = light_intensity.unwrap_or(light.intensity);
                let _ = w.insert(id, light);
            }
            p if area_light_preset(p).is_some() => {
                if let Some(mut light) = area_light_preset(p) {
                    light.intensity = light_intensity.unwrap_or(light.intensity);
                    let _ = w.insert(id, light);
                }
            }
            "Camera" => {
                let primary = !w.ecs().query::<&Camera>().iter().any(|c| c.primary);
                let _ = w.insert(
                    id,
                    Camera {
                        primary,
                        ..Camera::default()
                    },
                );
            }
            "Audio Source" => {
                let _ = w.insert(id, AudioSource::default());
            }
            "Decal" => {
                // Centred on the surface it was placed on, so the box reaches both
                // sides of it.
                let _ = w.insert(id, ember_runtime::core::Decal::default());
            }
            "Post-process Volume" => {
                let _ = w.insert(id, PostProcessVolume::default());
            }
            "Reflection Probe" => {
                let _ = w.insert(id, ReflectionProbe::default());
            }
            "Irradiance Volume" => {
                let _ = w.insert(id, IrradianceVolume::default());
            }
            "NavMesh Surface" => {
                let _ = w.insert(id, ember_runtime::core::NavMeshSurface::default());
            }
            _ => {}
        }
        if let Some(p) = parent {
            w.set_parent_keep_world(id, Some(p))
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            // "Create child" puts it at the parent's origin; a placed
            // object stays where it was put.
            if preset != "Static Floor" && !placed {
                let _ = w.insert(id, Transform::default());
            }
        }
        if let Some(n) = nest {
            apply_nest(w, id, n).map_err(|e| EditorError::Invalid(e.to_string()))?;
        }
        Ok(id)
    });
    let id = ui.report(result, |_| format!("Created {display}"))?;
    core.selection.set(Some(id));
    super::hierarchy::reveal(core.active_world(), ui, id);
    Some(id)
}

/// Height of the Player Character preset (m): a standard human, like
/// Unreal's 1.76 m mannequin; doors and stairs made with the blockout
/// pieces fit it with room to spare.
pub const PLAYER_HEIGHT: f32 = 1.8;
/// Radius of the Player Character preset's capsule (m).
pub const PLAYER_RADIUS: f32 = 0.35;

/// Height of the box of a Create › Volumes preset (its default size), which
/// is placed standing on the ground; `None` for other presets.
/// Where a spot or area light made from the Create menu goes: aimed at
/// what the middle of the view shows (the nearest mesh, else the grid),
/// hung [`aimed_light_offset`] from it towards the camera and above it, so
/// it lights the side the user sees. With snapping on (`step` > 0) it
/// stands on the snap grid like every new object and is re-aimed from
/// there. Returns the position, the rotation and the distance to the
/// target; `None` when the view ray is degenerate.
fn aimed_light_pose(core: &mut EditorCore, step: f32) -> Option<(Vec3, Quat, f32)> {
    let cam = &core.editor_camera;
    let (eye, fwd) = (cam.eye(), cam.forward());
    let target = core.placement_point(eye, fwd, None, &[]).ok()?.point;
    let (mut pos, rotation) = aimed_light_offset(eye, target)?;
    if !(step > 0.0 && step.is_finite()) {
        return Some((pos, rotation, pos.distance(target)));
    }
    pos.x = (pos.x / step).round() * step;
    pos.z = (pos.z / step).round() * step;
    Some((pos, aim_rotation(pos, target)?, pos.distance(target)))
}

/// The kind of light a Create preset makes, if it makes one.
pub fn new_light_kind(preset: &str) -> Option<NewLightKind> {
    match preset {
        "Point Light" => Some(NewLightKind::Point),
        "Spot Light" => Some(NewLightKind::Spot),
        "Directional Light" => Some(NewLightKind::Directional),
        p if area_light_preset(p).is_some() => Some(NewLightKind::Area),
        _ => None,
    }
}

/// The light pose of [`aimed_light_pose`] for a camera at `eye` looking at
/// `target`: back towards the camera by up to 2.5 m (at most two thirds of
/// the way, so it stays in front of the camera) and up to 1.5 m higher,
/// its -Z pointing at `target`.
pub fn aimed_light_offset(eye: Vec3, target: Vec3) -> Option<(Vec3, Quat)> {
    let to_eye = eye - target;
    let dist = to_eye.length();
    if !dist.is_finite() || dist < 1e-3 {
        return None;
    }
    let back = to_eye / dist * (dist * 0.66).min(2.5);
    let lift = (dist * 0.5).min(1.5);
    let pos = target + back + Vec3::Y * lift;
    Some((pos, aim_rotation(pos, target)?))
}

/// The rotation turning a light's -Z from `pos` onto `target`, level (no
/// roll) unless it looks straight down or up. `None` when they coincide.
fn aim_rotation(pos: Vec3, target: Vec3) -> Option<Quat> {
    let dir = (target - pos).normalize_or_zero();
    if dir == Vec3::ZERO {
        return None;
    }
    Some(if dir.cross(Vec3::Y).length() > 1e-3 {
        Transform::from_translation(pos)
            .looking_at(target, Vec3::Y)
            .rotation
    } else {
        Quat::from_rotation_arc(Vec3::NEG_Z, dir)
    })
}

fn volume_preset_height(preset: &str) -> Option<f32> {
    match preset {
        "Post-process Volume" => Some(PostProcessVolume::default().size.y),
        "Reflection Probe" => Some(ReflectionProbe::default().size.y),
        "Irradiance Volume" => Some(IrradianceVolume::default().size.y),
        _ => None,
    }
}

/// The point light Create and Add Component make: the data default (what
/// saved scenes rely on) with shadows on, like Unity, Godot and Unreal; the
/// scene's local-shadow budget (Scene Settings › Shadows) picks which
/// lights get a shadow map when there are many.
pub fn new_point_light() -> PointLight {
    PointLight {
        cast_shadows: true,
        ..PointLight::default()
    }
}

/// The area light a Create-menu preset makes: a 2 × 1 m panel, a 1 m disc or a
/// 2 m strip (a thin panel, like a fluorescent tube or an LED strip), with
/// soft shadows on (budgeted like [`new_point_light`]'s). Its intensity is
/// the data default; Create and Add Component size it for the scene with
/// [`EditorCore::new_light_intensity`].
pub fn area_light_preset(preset: &str) -> Option<AreaLight> {
    let (shape, width, height) = match preset {
        "Area Light" => (AreaLightShape::Rectangle, 2.0, 1.0),
        "Disc Light" => (AreaLightShape::Disc, 1.0, 1.0),
        "Light Strip" => (AreaLightShape::Rectangle, 2.0, 0.05),
        _ => return None,
    };
    Some(AreaLight {
        shape,
        width,
        height,
        cast_shadows: true,
        ..AreaLight::default()
    })
}

/// Creates a ready-made particle effect at `at`: sparkles float at chest height, fire,
/// smoke and dust start on the surface. Selects it.
fn create_effect(
    core: &mut EditorCore,
    ui: &mut UiState,
    effect: ember_runtime::core::EffectPreset,
    parent: Option<EntityId>,
    at: Placement,
) -> Option<EntityId> {
    use ember_runtime::core::EffectPreset as E;
    let lift = match effect {
        E::Sparkles | E::SparkleBurst | E::MagicSwirl => 1.0,
        E::Fire | E::Smoke | E::Dust => 0.05,
    };
    let result = core.create_effect(effect, at.ground + at.up() * lift, parent);
    let id = ui.report(result, |_| format!("Created {}", effect.label()))?;
    core.selection.set(Some(id));
    Some(id)
}

/// Level blockout pieces: static, collidable, sized in whole metres and
/// resting on the ground, so greyboxing never needs typed numbers or
/// trigonometry. Stairs (8 steps of 15 cm rise, 30 cm run) and ramps (1 m
/// rise over 4 m) are parametric [`BlockoutShape`] pieces whose parts the
/// inspector regenerates when a parameter changes.
pub fn create_blockout(
    core: &mut EditorCore,
    ui: &mut UiState,
    preset: &str,
    parent: Option<EntityId>,
    at: Placement,
    nest: Option<Nest>,
) -> Option<EntityId> {
    let ground = at.ground;
    // Ramps and stairs rise along local +Z: away from the camera.
    let facing = Quat::from_rotation_y(at.yaw);
    // Stairs, ramps and walls (plain or with an opening) are parametric
    // pieces (regenerated from the inspector when a parameter changes).
    let parametric = match preset {
        "Stairs" => Some(BlockoutShape::DEFAULT_STAIRS),
        "Ramp" => Some(BlockoutShape::DEFAULT_RAMP),
        "Wall" => Some(BlockoutShape::DEFAULT_WALL),
        "Wall with Door" => Some(BlockoutShape::DEFAULT_DOOR_WALL),
        "Wall with Window" => Some(BlockoutShape::DEFAULT_WINDOW_WALL),
        "Platform" => Some(BlockoutShape::DEFAULT_PLATFORM),
        "Pillar" => Some(BlockoutShape::DEFAULT_PILLAR),
        "Round Pillar" => Some(BlockoutShape::Pillar {
            width: 0.6,
            depth: 0.6,
            height: 3.0,
            round: true,
        }),
        _ => None,
    };
    if let Some(shape) = parametric {
        let mut t = Transform::from_translation(ground);
        t.rotation = facing;
        let r = match nest {
            Some(n) => core.create_blockout_in(shape, t, n),
            None => core.create_blockout(shape, parent, t),
        };
        let id = ui.report(r, |_| match shape {
            BlockoutShape::Wall { .. } if preset == "Wall" => {
                format!("Created {preset} — set its length, height and opening in the inspector")
            }
            BlockoutShape::Wall { .. } => {
                format!("Created {preset} — size the opening in the inspector")
            }
            BlockoutShape::Platform { .. } | BlockoutShape::Pillar { .. } => {
                format!("Created {preset} — drag its handles or set width, depth and height")
            }
            _ => format!(
                "Created {preset} — it climbs from where you placed it; the arrow points uphill"
            ),
        })?;
        core.selection.set(Some(id));
        super::hierarchy::reveal(core.active_world(), ui, id);
        return Some(id);
    }
    let r = core.edit(&format!("Create {preset}"), |w, _| {
        let root = match nest {
            Some(_) => w.spawn_named(crate::core::unique_instance_name(w, preset)),
            None => w.spawn_named(preset),
        };
        let mut t = Transform::from_translation(ground);
        t.rotation = facing;
        w.insert(root, t)
            .map_err(|e| EditorError::Invalid(e.to_string()))?;
        if let Some(p) = parent {
            w.set_parent_keep_world(root, Some(p))
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
        }
        if let Some(n) = nest {
            apply_nest(w, root, n).map_err(|e| EditorError::Invalid(e.to_string()))?;
        }
        Ok(root)
    });
    let id = ui.report(r, |_| format!("Created {preset}"))?;
    core.selection.set(Some(id));
    super::hierarchy::reveal(core.active_world(), ui, id);
    Some(id)
}

/// Arranges the selected objects (see [`crate::core::arrange`]) as one
/// undo step; the primary selection is the object others align to.
pub fn align_selection(core: &mut EditorCore, ui: &mut UiState, how: Arrange) {
    let Some(primary) = core.selection.primary() else {
        return;
    };
    let mut ids = vec![primary];
    ids.extend(
        core.selection
            .ids()
            .iter()
            .copied()
            .filter(|&i| i != primary),
    );
    if core.selection.roots(core.active_world()).len() < how.min_objects() {
        ui.status(format!(
            "Select {} or more objects to {}",
            how.min_objects(),
            how.label().to_lowercase()
        ));
        return;
    }
    let r = core.arrange(&ids, how);
    let resting = matches!(how, Arrange::DropToFloor | Arrange::AlignToSurface);
    ui.report(r, |n| match n {
        0 if resting => "Already resting on the surface below".to_string(),
        0 => "Already in place".to_string(),
        1 => format!("{}: moved 1 object", how.label()),
        n => format!("{}: moved {n} objects", how.label()),
    });
}

/// Play From Here: starts (or restarts) the game with the player standing
/// on the surface under the mouse pointer when it is over the scene view
/// (in edit mode), else on the spot the editor camera looks at.
pub fn play_from_here(core: &mut EditorCore, ui: &mut UiState) {
    let spot = (!core.is_playing())
        .then(|| cursor_ground(core, ui))
        .flatten()
        .unwrap_or_else(|| spawn_point(core));
    play_from_spot(core, ui, spot);
}

/// The surface point under the mouse pointer when it is over the scene
/// view.
fn cursor_ground(core: &mut EditorCore, ui: &UiState) -> Option<Vec3> {
    let rect = ui.viewport_rect;
    let p = ui.viewport_hover.filter(|p| rect.contains(*p))?;
    let cam = core.editor_camera.desc();
    let size = Vec2::new(rect.width(), rect.height());
    let local = Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    super::place_palette::placement_at(core, &cam, size, local, None).map(|h| h.point)
}

/// Starts (or restarts) the game with the player standing on `spot`
/// ([`EditorCore::start_play_from`]); the outcome goes to the status bar.
pub fn play_from_spot(core: &mut EditorCore, ui: &mut UiState, spot: Vec3) {
    let r = core.start_play_from(spot, ui.prefs.play_from_restarts_on_spot);
    match ui.report(r, |_| String::new()) {
        Some(Some(_)) => ui.status(format!(
            "Playing from ({:.1}, {:.1}, {:.1}) · the game has the keyboard and mouse (Shift+Esc releases them)",
            spot.x, spot.y, spot.z
        )),
        Some(None) => ui.status(
            "Playing — tag your player entity `player` (or give it a Character Controller) \
             to start it here",
        ),
        None => return,
    }
    ui.focus_tab(Tab::Scene);
    // Playing from a spot is for trying it out at once: the game takes
    // the keyboard and mouse without a click into the view first.
    super::viewport::capture_game_input(core, ui);
}

/// Handles an asset dropped onto the scene (viewport, hierarchy) or an
/// entity: prefabs and models are instantiated, scripts attached, materials
/// assigned, HDRIs set as the sky, audio clips become sound sources. `drop`
/// is the surface point and normal under the cursor (scene view drops).
pub fn drop_asset(
    core: &mut EditorCore,
    ui: &mut UiState,
    path: &str,
    drop: Option<(Vec3, Vec3)>,
    onto: Option<EntityId>,
) {
    let at = drop.map(|(p, _)| p);
    let lower = path.to_lowercase();
    if lower.ends_with(".prefab.ron") {
        let pos = if onto.is_some() {
            None
        } else {
            Some(at.unwrap_or_else(|| spawn_point_snapped(core, ui.prefs.snap_translate)))
        };
        // Dropped instances get distinct names ("Crate", "Crate (2)", ...);
        // into the active (or selected) folder when dropped on no entity.
        let nest = core.placement_nest();
        let r = match pos {
            Some(p) if nest != Nest::ROOT => core.drop_prefab_in(path, p, nest),
            _ => core.instantiate_prefab_named(path, onto, pos, true),
        };
        if let Some(id) = ui.report(r, |_| format!("Instantiated {path}")) {
            core.selection.set(Some(id));
        }
    } else if lower.ends_with(".glb") || lower.ends_with(".gltf") {
        // Onto a player character (or its current model): the model becomes its look.
        // Not in play mode (a character's look is edited in the scene): imported as usual.
        if let Some(character) = onto
            .filter(|_| !core.is_playing())
            .and_then(|o| crate::core::character_drop_target(core.active_world(), o))
        {
            let r = core.set_character_model(character, path);
            if ui
                .report(r, |m| {
                    let clips = m.clips.count();
                    if clips == 0 {
                        format!("{path} is now the look of {}", core.world.name(character))
                    } else {
                        format!(
                            "{path} is now the look of {}, with {clips} animations wired",
                            core.world.name(character)
                        )
                    }
                })
                .is_some()
            {
                core.selection.set(Some(character));
            }
            return;
        }
        // Starter Content coins, flags and spikes arrive as the gameplay
        // piece they picture (a collectible, the goal, a hazard).
        if onto.is_none()
            && !core.is_playing()
            && crate::core::starter_gameplay::starter_role(path).is_some()
        {
            let at = at.unwrap_or_else(|| spawn_point_snapped(core, ui.prefs.snap_translate));
            let nest = core.placement_nest();
            let r = core.place_starter_piece(path, at, nest);
            if let Some(Some(id)) = ui.report(r, |id| {
                let piece = id.map_or_else(String::new, |id| core.world.name(id).to_string());
                format!(
                    "Placed {piece}, ready to play: it has its trigger and script. To use the model \
                     as scenery, remove the Script in the inspector"
                )
            }) {
                core.selection.set(Some(id));
                super::hierarchy::reveal(core.active_world(), ui, id);
            }
            return;
        }
        ui.actions.push(Action::ImportModel(
            path.to_string(),
            drop.or_else(|| Some((spawn_point_snapped(core, ui.prefs.snap_translate), Vec3::Y))),
        ));
    } else if lower.ends_with(".spk") {
        // Only the entity the asset was dropped on: a drop on empty space
        // never falls back to the selection (the user may not even see it).
        // The inspector's script and material fields are the explicit way
        // to set them on the selection.
        let Some(target) = onto else {
            ui.error("Drop the script onto an entity to attach it");
            return;
        };
        attach_script(core, ui, target, path);
    } else if ember_runtime::core::effect_asset::is_effect_path(&lower) {
        // Onto an entity: its emitter (added when missing) follows the effect;
        // on empty space: a new emitter where it was dropped.
        if let Some(target) = onto {
            let r = core.link_effect(target, path);
            if ui
                .report(r, |_| {
                    format!("{} now uses the effect {path}", core.world.name(target))
                })
                .is_some()
            {
                core.selection.set(Some(target));
            }
        } else {
            let at = at.map(|p| Placement::upright(p, 0.0));
            create_effect_asset_at(core, ui, path, None, at);
        }
    } else if lower.ends_with(ember_runtime::core::lookdev::MATERIAL_EXTENSION) {
        let Some(target) = onto else {
            ui.error("Drop the material onto a mesh to use it");
            return;
        };
        assign_material(core, ui, target, path);
    } else if lower.ends_with(".hdr") {
        let p = path.to_string();
        let r = core.edit("Set sky", move |_, s| {
            s.environment.hdri = Some(p);
            Ok(())
        });
        ui.report(r, |_| "Sky changed".into());
    } else if lower.ends_with(".scene.ron") {
        request(core, ui, PendingAction::OpenScene(path.to_string()));
    } else if [".wav", ".ogg", ".mp3", ".flac"]
        .iter()
        .any(|e| lower.ends_with(e))
    {
        let p = path.to_string();
        let target = onto;
        // Music (by its folder or name, or a clip of half a minute or more)
        // plays for the whole level: looping, not 3D, on the music bus,
        // from the start. Everything else is a 3D sound where it was dropped.
        let music = core.sound_is_music(path);
        let pos = if music && target.is_none() {
            Vec3::ZERO
        } else {
            at.unwrap_or_else(|| spawn_point_snapped(core, ui.prefs.snap_translate)) + Vec3::Y
        };
        let title = if music {
            "Music".to_string()
        } else {
            display_title(path)
        };
        let name = crate::core::unique_instance_name(core.active_world(), &title);
        let nest = core.placement_nest();
        let label = if music { "Add music" } else { "Add sound" };
        let r = core.edit(label, move |w, _| {
            let id = match target {
                Some(t) => t,
                None => {
                    let id = w.spawn_named(name);
                    let _ = w.insert(id, Transform::from_translation(pos));
                    apply_nest(w, id, nest).map_err(|e| EditorError::Invalid(e.to_string()))?;
                    id
                }
            };
            let source = if music {
                crate::core::music_source(p)
            } else {
                AudioSource {
                    path: p,
                    ..AudioSource::default()
                }
            };
            w.insert(id, source)
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
            Ok(id)
        });
        let done = if music {
            "Added music: it loops for the whole level from the start (not 3D, on the music bus). \
             For a 3D sound instead, tick Spatial in its Audio Source"
        } else {
            "Added audio source"
        };
        if let Some(id) = ui.report(r, |_| done.into()) {
            core.selection.set(Some(id));
        }
    } else {
        ui.status(format!("Nothing to do with {path} here"));
    }
}

/// Makes a material asset the material of an entity's mesh renderer. Per-primitive
/// material slots (from "Extract materials") would win over it, so they are cleared in the
/// same undo step: the dropped material is what the mesh shows.
pub fn assign_material(core: &mut EditorCore, ui: &mut UiState, id: EntityId, path: &str) {
    let r = core.assign_material(id, path);
    ui.report(r, |slots| match slots {
        0 => format!("{path} assigned"),
        n => format!("{path} assigned (replaces {n} material slot(s))"),
    });
}

/// A material dropped on one primitive of a model (the part under the
/// cursor): it goes into that primitive's material slot, so the rest of the
/// model keeps its materials. Holding Shift while dropping (`primitive`
/// `None`), a mesh with one primitive, or a built-in shape takes it as the
/// whole mesh's material ([`assign_material`]).
pub fn drop_material(
    core: &mut EditorCore,
    ui: &mut UiState,
    id: EntityId,
    primitive: Option<usize>,
    path: &str,
) {
    let Some(primitive) = primitive else {
        assign_material(core, ui, id, path);
        return;
    };
    let r = core.assign_material_slot(id, primitive, path);
    let name = core.active_world().name(id);
    ui.report(r, |slot| {
        if *slot {
            format!(
                "{path} assigned to primitive {primitive} of {name} (hold Shift while dropping for the whole mesh)"
            )
        } else {
            format!("{path} assigned")
        }
    });
}

/// Whether a dropped asset of this path applies to the object under the
/// cursor (scripts, materials and sounds) rather than being placed at the
/// drop point.
pub fn drop_applies_to_hit(path: &str) -> bool {
    let lower = path.to_lowercase();
    lower.ends_with(".spk")
        || lower.ends_with(ember_runtime::core::lookdev::MATERIAL_EXTENSION)
        || [".wav", ".ogg", ".mp3", ".flac"]
            .iter()
            .any(|e| lower.ends_with(e))
}

/// Attaches a script to an entity, reporting what changed in the status bar.
///
/// An entity that already runs other scripts gets this one added to the
/// end of its list (scripts combine, like components); one that already
/// runs it is left alone.
pub fn attach_script(core: &mut EditorCore, ui: &mut UiState, id: EntityId, path: &str) {
    let name = core.active_world().name(id);
    let current = core
        .active_world()
        .get::<Script>(id)
        .map(|s| (*s).clone())
        .filter(|s| !(s.path.is_empty() && s.more.is_empty()));
    match current {
        Some(s) if s.index_of(path).is_some() => {
            ui.status(format!("{name} already runs {path}"));
        }
        Some(_) => {
            let r = core.add_script(id, path);
            ui.report(r, |(index, out)| {
                out.message(path, &name).replacen("Attached", "Added", 1)
                    + &format!(
                        " (script {} of its list; scripts run in list order)",
                        index + 1
                    )
            });
        }
        None => {
            let r = core.attach_script(id, path);
            ui.report(r, |out| out.message(path, &name));
        }
    }
}

/// A file-name-safe stem for an entity or asset name ("Big Crate" → "big_crate").
pub fn file_stem(name: &str) -> String {
    let mut out = String::new();
    let mut last_us = false;
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_us = false;
        } else if !last_us && !out.is_empty() {
            out.push('_');
            last_us = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "untitled".into()
    } else {
        out
    }
}

/// Default script name for an entity ("Player" → "player").
pub fn script_name_for(entity_name: &str) -> String {
    file_stem(entity_name)
}

/// "assets/audio/Hit Sound.wav" → "Hit Sound".
pub fn file_title(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    if stem.is_empty() {
        file.to_string()
    } else {
        stem.to_string()
    }
}

/// A display name for an object made from the file at `path` (an
/// imported model, a sound): the file title with underscores and dashes
/// as spaces and all-lowercase words capitalised (`crate.glb` becomes
/// "Crate", `wooden_crate.glb` "Wooden Crate"); names the artist cased
/// (`SM_Barrel`, `GreenTree`) stay as they are, as Unity and Godot keep
/// file names.
pub fn display_title(path: &str) -> String {
    let title = file_title(path);
    let words: Vec<String> = title
        .split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            if w.chars().any(char::is_uppercase) {
                return w.to_string();
            }
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect(),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        title
    } else {
        words.join(" ")
    }
}

/// Search score for the command palette (None = no match). Characters must
/// appear in order, in runs: the first run may start anywhere (a plain
/// substring matches), every later run must start a word ("ns" finds
/// "New Script", "cf" finds "camera_follow", "gp" finds "getPos"). Letters
/// scattered through unrelated words do not match ("perf" is not in
/// "prefabs/crate.prefab.ron"). Contiguous and word-start matches score
/// higher; of several alignments the best scores.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if q.is_empty() {
        return Some(0);
    }
    let orig: Vec<char> = text.chars().collect();
    // Lowercase per char so indices line up with `orig`.
    let t: Vec<char> = orig
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let starts: Vec<bool> = (0..t.len())
        .map(|i| {
            i == 0
                || !orig[i - 1].is_alphanumeric()
                || (orig[i - 1].is_lowercase() && orig[i].is_uppercase())
                || (orig[i - 1].is_alphabetic() && orig[i].is_numeric())
        })
        .collect();
    // best[qi][ti][run]: best score for q[qi..] in t[ti..], `run` = the
    // previous query char matched t[ti - 1]. Filled backwards.
    let (n, m) = (q.len(), t.len());
    let idx = |qi: usize, ti: usize, run: usize| (qi * (m + 1) + ti) * 2 + run;
    let mut best: Vec<Option<i32>> = vec![None; (n + 1) * (m + 1) * 2];
    for ti in 0..=m {
        best[idx(n, ti, 0)] = Some(0);
        best[idx(n, ti, 1)] = Some(0);
    }
    for qi in (0..n).rev() {
        for ti in (0..m).rev() {
            for run in 0..2 {
                let in_run = run == 1;
                // Skipping a character ends the current run.
                let mut b = best[idx(qi, ti + 1, 0)];
                // The first run may start anywhere; later ones at words.
                let may_start = in_run || starts[ti] || qi == 0;
                if t[ti] == q[qi]
                    && may_start
                    && let Some(rest) = best[idx(qi + 1, ti + 1, 1)]
                {
                    let mut s = 10 + rest;
                    if in_run {
                        s += 15;
                    }
                    if starts[ti] {
                        s += 20;
                    }
                    b = Some(b.map_or(s, |x| x.max(s)));
                }
                best[idx(qi, ti, run)] = b;
            }
        }
    }
    best[idx(0, 0, 0)].map(|s| s - m as i32 / 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_paths_open_without_a_shell() {
        let path = r"C:\Games\Tom & Jerry\build";
        let (program, args) = open_command_for(DesktopOs::Windows, path);
        assert_eq!(program, "explorer.exe");
        assert_eq!(args, vec![path.to_string()], "passed as one argument");
        let (_, args) = open_command_for(DesktopOs::Windows, "C:/Games/a&b");
        assert_eq!(args, vec![r"C:\Games\a&b".to_string()]);
        let url = "https://example.com/docs/a.md";
        assert_eq!(
            open_command_for(DesktopOs::Windows, url).1,
            vec![url.to_string()]
        );
        assert_eq!(open_command_for(DesktopOs::MacOs, "/x y").0, "open");
        assert_eq!(
            open_command_for(DesktopOs::Other, "/x & y"),
            ("xdg-open", vec!["/x & y".to_string()])
        );
    }

    #[test]
    fn detached_programs_are_reaped() {
        // A program that exits at once (this test binary listing its
        // tests); the reaper thread collects it.
        let exe = std::env::current_exe().unwrap();
        let mut cmd = std::process::Command::new(exe);
        cmd.args(["--list", "--exact", "no-such-test"]);
        spawn_detached(cmd).unwrap();
        let missing = std::process::Command::new("/nonexistent/ember-no-such-program");
        assert!(spawn_detached(missing).is_err());
    }

    #[test]
    fn materials_scripts_and_sounds_drop_onto_the_mesh_under_the_cursor() {
        for p in [
            "assets/materials/Moss.material.ron",
            "a/b.MATERIAL.RON",
            "scripts/p.spk",
            "sfx/hit.wav",
        ] {
            assert!(drop_applies_to_hit(p), "{p}");
        }
        for p in [
            "m/rock.glb",
            "p/crate.prefab.ron",
            "sky.hdr",
            "main.scene.ron",
        ] {
            assert!(!drop_applies_to_hit(p), "{p}");
        }
        // The scene view says where a material goes.
        let part = super::super::viewport::drop_badge("m/Moss.material.ron", false, false);
        assert!(
            part.contains("part under the cursor") && part.contains("Shift"),
            "{part}"
        );
        let whole = super::super::viewport::drop_badge("m/Moss.material.ron", true, true);
        assert!(whole.contains("whole mesh"), "{whole}");
        assert!(
            super::super::viewport::drop_badge("m/rock.glb", true, false)
                .contains("Drop to place rock.glb")
        );
        let tilted = super::super::viewport::drop_badge("p/crate.prefab.ron", false, true);
        assert!(tilted.contains("tilted with the surface"), "{tilted}");
        assert!(
            !super::super::viewport::drop_badge("s/hit.wav", false, true).contains("tilted"),
            "sounds are not tilted"
        );
    }

    #[test]
    fn a_dropped_material_reports_the_slot_it_filled() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        core.create_material("art/red.material.ron", None, false)
            .unwrap();
        let cube = core
            .edit("cube", |w, _| {
                let id = w.spawn_named("Cube");
                w.insert(
                    id,
                    MeshRenderer::primitive(Primitive::Cube, Material::default()),
                )
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
                Ok(id)
            })
            .unwrap();
        // A built-in shape has one part: the material goes on whole.
        drop_material(&mut core, &mut ui, cube, Some(0), "art/red.material.ron");
        let (msg, err, _) = ui.status.clone().unwrap();
        assert!(!err && msg == "art/red.material.ron assigned", "{msg}");
        // A primitive the mesh does not have is reported, nothing changes.
        let depth = core.history.undo_len();
        drop_material(&mut core, &mut ui, cube, Some(3), "art/red.material.ron");
        assert!(ui.status.clone().unwrap().1);
        assert_eq!(core.history.undo_len(), depth);
    }

    #[test]
    fn import_and_new_material_open_their_dialogs_and_materials_drop_onto_meshes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        ui.assets.dir = "art".into();
        run(Command::Import, &ctx, &mut core, &mut ui);
        assert!(
            matches!(&ui.dialog, Some(Dialog::Import(d)) if d.dest_dir.is_empty() && d.files.is_empty()),
            "imports go to a folder per type by default"
        );
        run(Command::NewMaterial, &ctx, &mut core, &mut ui);
        assert!(
            matches!(&ui.dialog, Some(Dialog::NewMaterial { dir, .. }) if dir == "assets/materials"),
            "new materials default to the materials folder"
        );
        assert!(Command::ALL.contains(&Command::Import));
        assert!(Command::ALL.contains(&Command::NewMaterial));

        core.create_material("art/red.material.ron", None, false)
            .unwrap();
        let cube = core
            .edit("cube", |w, _| {
                let id = w.spawn_named("Cube");
                w.insert(
                    id,
                    MeshRenderer::primitive(Primitive::Cube, Material::default()),
                )
                .map_err(|e| EditorError::Invalid(e.to_string()))?;
                Ok(id)
            })
            .unwrap();
        let empty = core
            .edit("empty", |w, _| Ok(w.spawn_named("Empty")))
            .unwrap();
        drop_asset(&mut core, &mut ui, "art/red.material.ron", None, Some(cube));
        assert_eq!(
            core.world
                .get::<MeshRenderer>(cube)
                .unwrap()
                .material_asset
                .as_deref(),
            Some("art/red.material.ron")
        );
        assert_eq!(core.material_users("art/red.material.ron"), 1);
        drop_asset(
            &mut core,
            &mut ui,
            "art/red.material.ron",
            None,
            Some(empty),
        );
        assert!(
            core.world.get::<MeshRenderer>(empty).is_none(),
            "no mesh: nothing is added"
        );
        // A drop on empty space never assigns to the selection.
        core.create_material("art/blue.material.ron", None, false)
            .unwrap();
        core.selection.set(Some(cube));
        let depth = core.history.undo_len();
        drop_asset(&mut core, &mut ui, "art/blue.material.ron", None, None);
        assert_eq!(
            core.world
                .get::<MeshRenderer>(cube)
                .unwrap()
                .material_asset
                .as_deref(),
            Some("art/red.material.ron"),
            "the selection keeps its material"
        );
        assert_eq!(core.history.undo_len(), depth);
        drop_asset(&mut core, &mut ui, "scripts/x.spk", None, None);
        assert_eq!(core.history.undo_len(), depth, "nor a script");
        // A typo'd material is refused without touching the mesh.
        drop_asset(
            &mut core,
            &mut ui,
            "art/typo.material.ron",
            None,
            Some(cube),
        );
        assert_eq!(
            core.world
                .get::<MeshRenderer>(cube)
                .unwrap()
                .material_asset
                .as_deref(),
            Some("art/red.material.ron")
        );
        assert_eq!(core.history.undo_len(), depth);
        // Slots would win over the dropped material: they go, in the same undo step.
        core.edit("slots", |w, _| {
            if let Some(mut mr) = w.get_mut::<MeshRenderer>(cube) {
                mr.material_asset = None;
                mr.material_slots = vec![Some("art/old.material.ron".into())];
            }
            Ok(())
        })
        .unwrap();
        drop_asset(&mut core, &mut ui, "art/red.material.ron", None, Some(cube));
        let mr = (*core.world.get::<MeshRenderer>(cube).unwrap()).clone();
        assert!(mr.material_slots.is_empty());
        assert_eq!(mr.material_asset.as_deref(), Some("art/red.material.ron"));
        core.undo().unwrap();
        let mr = (*core.world.get::<MeshRenderer>(cube).unwrap()).clone();
        assert_eq!(mr.material_slots.len(), 1, "one undo step restores both");
        assert!(mr.material_asset.is_none());
    }

    #[test]
    fn shift_shortcuts_win_over_their_unshifted_twins() {
        // The command a key press triggers: the first in `shortcut_order`
        // whose shortcut consumes it. Without a paused script the debugger's
        // commands are disabled and `handle_shortcuts` skips them.
        let fire_with = |key: Key, modifiers: Modifiers, paused: bool| {
            let mut input = egui::InputState::default();
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            });
            shortcut_order()
                .into_iter()
                .filter(|(c, _, _)| paused || !c.is_debug())
                .find(|(_, s, _)| input.consume_shortcut(s))
                .map(|(c, _, _)| c)
        };
        let fire = |key: Key, modifiers: Modifiers| fire_with(key, modifiers, false);
        let cs = Modifiers::COMMAND | Modifiers::SHIFT;
        assert_eq!(fire(Key::D, cs), Some(Command::DuplicateArray));
        assert_eq!(fire(Key::D, Modifiers::COMMAND), Some(Command::Duplicate));
        assert_eq!(fire(Key::S, cs), Some(Command::SaveAs));
        assert_eq!(fire(Key::S, Modifiers::COMMAND), Some(Command::Save));
        assert_eq!(fire(Key::V, cs), Some(Command::PasteAsChild));
        // Alternate shortcuts take part too: Ctrl+Shift+Z is Redo.
        assert_eq!(fire(Key::Z, cs), Some(Command::Redo));
        assert_eq!(fire(Key::Z, Modifiers::COMMAND), Some(Command::Undo));
        assert_eq!(fire(Key::F5, Modifiers::NONE), Some(Command::PlayToggle));
        assert_eq!(fire(Key::F10, Modifiers::NONE), Some(Command::Step));
        assert_eq!(fire(Key::F5, cs), Some(Command::PlayFromHere));
        // While a script is paused the debugger keys win over the commands
        // sharing them, and Shift+F11 is Step Out, not Step Into.
        let paused = |key: Key, modifiers: Modifiers| fire_with(key, modifiers, true);
        let none = Modifiers::NONE;
        assert_eq!(paused(Key::F5, none), Some(Command::DebugContinue));
        assert_eq!(paused(Key::F10, none), Some(Command::DebugStepOver));
        assert_eq!(paused(Key::F11, none), Some(Command::DebugStepInto));
        assert_eq!(
            paused(Key::F11, Modifiers::SHIFT),
            Some(Command::DebugStepOut)
        );
        assert_eq!(paused(Key::F6, none), Some(Command::DebugPause));
        assert_eq!(paused(Key::F9, none), Some(Command::DebugToggleBreakpoint));
        assert_eq!(paused(Key::F5, cs), Some(Command::PlayFromHere));
    }

    #[test]
    fn clipboard_events_map_through_the_keymap() {
        use super::super::keymap::{ClipboardOp, Keymap, KeymapPrefs};
        let map = Keymap::default();
        let evs = vec![
            egui::Event::Copy,
            egui::Event::Copy,
            egui::Event::Cut,
            egui::Event::Paste("x".into()),
        ];
        assert_eq!(
            clipboard_commands(&evs, &map),
            vec![
                (Command::Copy, ClipboardOp::Copy),
                (Command::Cut, ClipboardOp::Cut),
                (Command::Paste, ClipboardOp::Paste)
            ]
        );
        assert!(clipboard_commands(&[egui::Event::Text("c".into())], &map).is_empty());
        let mut prefs = KeymapPrefs::default();
        prefs.set(Command::Copy, &[]);
        let unbound = Keymap::new(&prefs);
        assert!(clipboard_commands(&[egui::Event::Copy], &unbound).is_empty());
    }

    #[test]
    fn ctrl_v_pastes_only_entities_from_the_system_clipboard() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let id = core.create_entity("Crate", None, None).unwrap();
        let copied = core.copy_entities(&[id]).unwrap();
        let evs = [egui::Event::Paste(copied.clone())];
        assert_eq!(paste_event_text(&evs), Some(copied.as_str()));
        assert!(paste_allowed(Command::Paste, &copied));
        assert!(paste_allowed(Command::PasteAsChild, &copied));
        // Text copied in another program since is not the entities.
        let text = "hello from a browser";
        assert!(!paste_allowed(Command::Paste, text));
        assert!(!paste_allowed(Command::PasteAsChild, text));
        // Another command bound to the paste chord runs as bound.
        assert!(paste_allowed(Command::Duplicate, text));
        assert_eq!(paste_event_text(&[egui::Event::Copy]), None);
    }

    #[test]
    fn dont_save_keeps_the_scene_marked_unsaved_until_it_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.create_entity("Unsaved", None, None).unwrap();
        discard_changes(&mut core);
        // If the action that follows fails or is cancelled, the work is
        // still protected.
        assert!(core.dirty);
        assert!(core.has_unsaved_changes());
    }

    #[test]
    fn simple_inspector_toggles_through_the_command_and_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        assert!(!ui.prefs.inspector_simple, "the full view by default");
        assert!(Command::ALL.contains(&Command::ToggleSimpleInspector));
        run(Command::ToggleSimpleInspector, &ctx, &mut core, &mut ui);
        assert!(ui.prefs.inspector_simple);
        assert!(ui.prefs_dirty, "the choice is saved with the preferences");
        run(Command::ToggleSimpleInspector, &ctx, &mut core, &mut ui);
        assert!(!ui.prefs.inspector_simple);
    }

    #[test]
    fn particle_preview_toggles_through_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        assert!(core.particle_preview_enabled());
        assert!(Command::ALL.contains(&Command::ToggleParticlePreview));
        run(Command::ToggleParticlePreview, &ctx, &mut core, &mut ui);
        assert!(!core.particle_preview_enabled());
        run(Command::ToggleParticlePreview, &ctx, &mut core, &mut ui);
        assert!(core.particle_preview_enabled());
    }

    #[test]
    fn bake_reflection_probes_runs_through_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        assert!(Command::ALL.contains(&Command::BakeReflectionProbes));
        assert!(
            !Command::BakeReflectionProbes.enabled(&core),
            "nothing to bake without probes"
        );
        let id = core.world.spawn_named("Probe");
        core.world.insert(id, ReflectionProbe::default()).unwrap();
        assert!(Command::BakeReflectionProbes.enabled(&core));
        let before = core.probe_bake_generation();
        run(Command::BakeReflectionProbes, &ctx, &mut core, &mut ui);
        assert_eq!(core.probe_bake_generation(), before + 1);
    }

    #[test]
    fn lighting_bakes_start_and_cancel_through_commands() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        for c in [Command::BakeLighting, Command::CancelLightingBake] {
            assert!(Command::ALL.contains(&c));
            assert!(!c.enabled(&core), "{c:?}: nothing to bake yet");
        }
        let id = core.world.spawn_named("GI");
        core.world.insert(id, IrradianceVolume::default()).unwrap();
        assert!(Command::BakeLighting.enabled(&core));
        run(Command::BakeLighting, &ctx, &mut core, &mut ui);
        assert_eq!(
            core.irradiance_bake_state(),
            &crate::core::BakeState::Queued { entity: id }
        );
        assert!(Command::CancelLightingBake.enabled(&core));
        run(Command::CancelLightingBake, &ctx, &mut core, &mut ui);
        assert!(!core.irradiance_bake_state().is_active());
    }

    #[test]
    fn lightmap_bakes_start_and_cancel_through_commands() {
        use ember_runtime::core::components::MeshLightmap;
        use ember_runtime::core::{Material, MeshRenderer, Primitive};
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        for c in [Command::BakeLightmaps, Command::CancelLightmapBake] {
            assert!(Command::ALL.contains(&c));
            assert!(!c.enabled(&core), "{c:?}: nothing to bake yet");
        }
        let id = core.world.spawn_named("Floor");
        let mut floor = MeshRenderer::primitive(Primitive::Plane, Material::default());
        floor.lightmap = MeshLightmap {
            enabled: true,
            scale: 1.0,
        };
        core.world.insert(id, floor).unwrap();
        assert!(Command::BakeLightmaps.enabled(&core));
        run(Command::BakeLightmaps, &ctx, &mut core, &mut ui);
        assert_eq!(
            core.lightmap_bake_state(),
            &crate::core::LightmapBakeState::Queued
        );
        assert!(Command::CancelLightmapBake.enabled(&core));
        run(Command::CancelLightmapBake, &ctx, &mut core, &mut ui);
        assert!(!core.lightmap_bake_state().is_active());
        assert!(!Command::CancelLightmapBake.enabled(&core));
    }

    #[test]
    fn blockout_stairs_are_walkable_steps() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        create_preset(&mut core, &mut ui, "Stairs", None);
        let root = core.selection.primary().unwrap();
        let steps = core.world.children(root);
        assert_eq!(steps.len(), 8);
        let heights: Vec<f32> = steps
            .iter()
            .map(|s| core.world.get::<Transform>(*s).unwrap().scale.y)
            .collect();
        // Every step rises at most 15 cm above the previous one.
        let mut prev = 0.0;
        for h in heights {
            assert!(h - prev <= 0.151, "rise {}", h - prev);
            prev = h;
        }
    }

    #[test]
    fn quit_command_asks_about_unsaved_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        core.dirty = true;
        run(Command::Quit, &egui::Context::default(), &mut core, &mut ui);
        assert!(matches!(
            ui.dialog,
            Some(Dialog::UnsavedChanges(PendingAction::Quit))
        ));
        assert!(!ui.actions.contains(&Action::Quit));
        // Nothing to save: quits right away.
        let mut ui = UiState::default();
        core.dirty = false;
        run(Command::Quit, &egui::Context::default(), &mut core, &mut ui);
        assert!(ui.actions.contains(&Action::Quit));
    }

    #[test]
    fn every_command_has_label_and_icon() {
        for &c in Command::ALL {
            assert!(!c.label().is_empty());
            assert!(!c.icon().is_empty());
        }
    }

    #[test]
    fn shortcuts_are_unique() {
        // Unique, except keys a script-editor command shares with a scene
        // command (Ctrl+G, F2): the keyboard's owner decides.
        let mut seen = std::collections::HashMap::new();
        for &c in Command::ALL {
            if let Some(s) = c.shortcut() {
                let key = (
                    s.modifiers.command,
                    s.modifiers.shift,
                    s.modifiers.alt,
                    s.logical_key,
                );
                if let Some(&prev) = seen.get(&key) {
                    assert!(crate::gui::keymap::may_share(prev, c), "{c:?} and {prev:?}");
                }
                seen.insert(key, c);
            }
        }
    }

    #[test]
    fn specific_shortcuts_are_matched_first() {
        let order = shortcut_order();
        let pos = |c: Command, shift: bool| {
            order
                .iter()
                .position(|(x, s, _)| *x == c && s.modifiers.shift == shift)
                .unwrap()
        };
        assert!(pos(Command::FindInFiles, true) < pos(Command::Find, false));
        assert!(pos(Command::SaveAs, true) < pos(Command::Save, false));
        assert!(pos(Command::Redo, true) < pos(Command::Undo, false));
        assert!(pos(Command::PasteAsChild, true) < pos(Command::Paste, false));
        // Ctrl+Shift+F runs Find in Files, not Find.
        let ctx = egui::Context::default();
        let mut fired = Vec::new();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::F,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            ui.input_mut(|i| {
                for (cmd, s, _) in shortcut_order() {
                    if i.consume_shortcut(&s) {
                        fired.push(cmd);
                    }
                }
            });
        });
        out.textures_delta.clear();
        assert_eq!(fired, vec![Command::FindInFiles]);
    }

    #[test]
    fn find_commands_target_the_script_or_the_search_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script("scripts/a.spk", "let hp = 1\n", false)
            .unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        super::super::script_editor::open(&mut core, &mut ui, "scripts/a.spk");
        ui.apply_tab_requests();
        run(Command::Find, &ctx, &mut core, &mut ui);
        assert_eq!(
            ui.scripts["scripts/a.spk"].find_request,
            Some(super::super::find::FindRequest::Find)
        );
        run(Command::FindInFiles, &ctx, &mut core, &mut ui);
        ui.apply_tab_requests();
        assert!(ui.has_tab(&Tab::Search));
        // Find usages works on the asset selected in the Assets panel.
        run(Command::FindUsages, &ctx, &mut core, &mut ui);
        assert!(ui.search.usages.is_none());
        ui.assets.selected = Some("scripts/a.spk".into());
        run(Command::FindUsages, &ctx, &mut core, &mut ui);
        assert_eq!(
            ui.search.usages.as_ref().map(|u| u.0.as_str()),
            Some("scripts/a.spk")
        );
    }

    #[test]
    fn group_is_placed_at_the_selection_centre() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        // Freshly created: no cached global transforms yet.
        let a = core
            .create_entity(
                "A",
                None,
                Some(Transform::from_translation(Vec3::new(2.0, 0.0, 0.0))),
            )
            .unwrap();
        let b = core
            .create_entity(
                "B",
                None,
                Some(Transform::from_translation(Vec3::new(4.0, 2.0, 0.0))),
            )
            .unwrap();
        core.selection.set_many(vec![a, b]);
        group_selection(&mut core, &mut ui);
        let g = core.selection.primary().unwrap();
        assert_ne!(g, a);
        assert_eq!(core.world.parent(a), Some(g));
        assert_eq!(core.world.parent(b), Some(g));
        let t = core.world.get::<Transform>(g).unwrap().translation;
        assert!((t - Vec3::new(3.0, 1.0, 0.0)).length() < 1e-5, "{t}");
        // Children kept their world positions.
        let wa = core.world.live_global_transform(a).translation();
        assert!((wa - Vec3::new(2.0, 0.0, 0.0)).length() < 1e-5);
    }

    #[test]
    fn file_helpers() {
        assert_eq!(file_stem("Big Crate (2)"), "big_crate_2");
        assert_eq!(file_stem("   "), "untitled");
        assert_eq!(file_stem("Ünïcode!"), "n_code");
        assert_eq!(file_title("assets/audio/Hit Sound.wav"), "Hit Sound");
        assert_eq!(file_title("x"), "x");
        assert_eq!(display_title("models/crate.glb"), "Crate");
        assert_eq!(display_title("models/wooden_crate.glb"), "Wooden Crate");
        assert_eq!(display_title("audio/coin-pickup.wav"), "Coin Pickup");
        assert_eq!(display_title("models/SM_Barrel.glb"), "SM Barrel");
        assert_eq!(display_title("models/GreenTree.glb"), "GreenTree");
        assert_eq!(display_title("models/__.glb"), "__");
    }

    #[test]
    fn fuzzy_matching_prefers_word_starts() {
        assert!(fuzzy_score("sav", "Save").is_some());
        assert!(fuzzy_score("zzz", "Save").is_none());
        let a = fuzzy_score("ns", "New Script…").unwrap();
        let b = fuzzy_score("ns", "Pan Settings").unwrap();
        assert!(a > b, "{a} vs {b}");
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        // Runs after the first start words (or camelCase humps).
        assert!(fuzzy_score("cf", "camera_follow").is_some());
        assert!(fuzzy_score("gp", "getPos").is_some());
        assert!(fuzzy_score("spk", "scripts/a.spk").is_some());
        assert!(fuzzy_score("ollow", "camera_follow").is_some(), "substring");
        assert!(fuzzy_score("perf", "prefabs/crate.prefab.ron").is_none());
        assert!(fuzzy_score("perf", "scripts/camera_follow.spk").is_none());
        // The best alignment wins: the word-start "s" of "spk".
        let a = fuzzy_score("sp", "x.spk").unwrap();
        let b = fuzzy_score("sp", "xs.p").unwrap_or(i32::MIN);
        assert!(a > b);
    }

    #[test]
    fn fitted_colliders_match_primitives() {
        assert!(matches!(
            fitted_collider(Primitive::Sphere),
            ColliderShape::Sphere { .. }
        ));
        assert!(matches!(
            fitted_collider(Primitive::Capsule),
            ColliderShape::Capsule { .. }
        ));
        assert!(matches!(
            fitted_collider(Primitive::Cube),
            ColliderShape::Box { .. }
        ));
    }

    #[test]
    fn a_model_dropped_onto_the_player_character_becomes_its_look() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
        core.write_asset_bytes("assets/models/arm.glb", &glb)
            .unwrap();
        create_preset(&mut core, &mut ui, "Player Character", None);
        let player = core.selection.primary().unwrap();
        let before = core.world.len();
        // Dropped onto the player (its hierarchy row or the capsule in the view).
        drop_asset(
            &mut core,
            &mut ui,
            "assets/models/arm.glb",
            Some((Vec3::ZERO, Vec3::Y)),
            Some(player),
        );
        assert!(ui.actions.is_empty(), "not imported as a separate object");
        assert_eq!(core.selection.primary(), Some(player));
        assert!(
            core.world.find_by_name("Body").is_none(),
            "the placeholder capsule look is gone"
        );
        let model = core
            .world
            .children(player)
            .into_iter()
            .find(|c| core.world.has::<ember_runtime::core::Animator>(*c))
            .expect("the model is the player's child");
        assert_ne!(core.world.len(), before, "the humanoid was swapped");
        assert_eq!(
            core.world
                .children(player)
                .into_iter()
                .filter(|c| core.world.has::<ember_runtime::core::Animator>(*c))
                .count(),
            1,
            "one model at a time"
        );
        assert!(
            !core.world.has::<MeshRenderer>(player),
            "the capsule mesh is removed"
        );
        assert_eq!(
            core.world.get::<Script>(model).map(|s| s.path.clone()),
            Some(crate::core::ANIMATION_SCRIPT.to_string())
        );
        // Dropped onto one of the model's parts: swaps the model.
        drop_asset(
            &mut core,
            &mut ui,
            "assets/models/arm.glb",
            None,
            Some(model),
        );
        assert!(!core.world.contains(model));
        let worn = |core: &EditorCore| -> Vec<EntityId> {
            core.world
                .children(player)
                .into_iter()
                .filter(|c| core.world.has::<ember_runtime::core::Animator>(*c))
                .collect()
        };
        let model = worn(&core);
        assert_eq!(model.len(), 1);
        // Dropped onto another child of the player (a camera, a weapon socket): imported
        // as its own object; the player keeps its look.
        let socket = core
            .edit("Socket", |w, _| {
                let s = w.spawn_named("Hand socket");
                w.insert(s, Transform::default()).unwrap();
                w.set_parent(s, Some(player)).unwrap();
                Ok(s)
            })
            .unwrap();
        ui.actions.clear();
        drop_asset(
            &mut core,
            &mut ui,
            "assets/models/arm.glb",
            None,
            Some(socket),
        );
        assert!(matches!(ui.actions.last(), Some(Action::ImportModel(..))));
        assert_eq!(worn(&core), model);
        // Dropped onto anything else (or nothing): imported as its own object.
        let floor = core.world.find_by_name("Floor").unwrap();
        ui.actions.clear();
        drop_asset(
            &mut core,
            &mut ui,
            "assets/models/arm.glb",
            None,
            Some(floor),
        );
        assert!(matches!(ui.actions.last(), Some(Action::ImportModel(..))));
        // While the game runs a drop onto the player imports, as it always did.
        core.start_play().unwrap();
        ui.actions.clear();
        ui.status = None;
        drop_asset(
            &mut core,
            &mut ui,
            "assets/models/arm.glb",
            None,
            Some(player),
        );
        assert!(matches!(ui.actions.last(), Some(Action::ImportModel(..))));
        assert!(
            !ui.status.as_ref().is_some_and(|s| s.1),
            "no \"stop the game first\" error: {:?}",
            ui.status
        );
        core.stop_play();
        assert_eq!(worn(&core), model);
    }

    #[test]
    fn the_effects_menu_creates_every_effect_preset_ready_to_play() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let (_, _, effects) = PRESETS
            .iter()
            .find(|(g, _, _)| *g == EFFECTS_GROUP)
            .unwrap();
        // The particle effects, then the decal.
        let labels: Vec<&str> = effects
            .iter()
            .map(|(n, _)| *n)
            .filter(|n| *n != "Decal")
            .collect();
        let expected: Vec<&str> = ember_runtime::core::EffectPreset::ALL
            .iter()
            .map(|e| e.label())
            .collect();
        assert_eq!(labels, expected, "every preset is in the menu, in order");
        for name in labels {
            let id = create_preset_at(&mut core, &mut ui, name, None, None).unwrap();
            assert_eq!(core.world.name(id), name);
            let e = core
                .world
                .get::<ember_runtime::core::ParticleEmitter>(id)
                .map(|e| (*e).clone());
            let preset = ember_runtime::core::EffectPreset::from_label(name).unwrap();
            assert_eq!(e, Some(preset.emitter()), "{name}");
            let y = core.world.get::<Transform>(id).unwrap().translation.y;
            assert!((0.0..=1.5).contains(&y), "{name} at height {y}");
            assert_eq!(core.selection.primary(), Some(id));
        }
        // One undo step each.
        core.undo().unwrap();
        assert!(core.world.find_by_name("Magic Swirl").is_none());
        assert!(core.world.find_by_name("Dust").is_some());
    }

    #[test]
    fn the_gameplay_menu_lists_every_gameplay_piece() {
        let (_, _, pieces) = PRESETS
            .iter()
            .find(|(g, _, _)| *g == GAMEPLAY_GROUP)
            .unwrap();
        let labels: Vec<&str> = pieces.iter().map(|(n, _)| *n).collect();
        let expected: Vec<&str> = crate::core::GameplayPreset::ALL
            .iter()
            .map(|p| p.label())
            .collect();
        assert_eq!(labels, expected, "every piece is in the menu, in order");
    }

    #[test]
    fn presets_create_entities_at_spawn_point() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        for (_, _, items) in PRESETS {
            for (name, _) in *items {
                let before = core.world.len();
                create_preset(&mut core, &mut ui, name, None);
                let expected = match *name {
                    "Stairs" => 9,
                    // Root and its one generated part.
                    "Ramp" | "Wall" | "Platform" | "Pillar" | "Round Pillar" => 2,
                    // The player and the Starter Content humanoid it wears
                    // (its root, skeleton and meshes).
                    "Player Character" => 24,
                    // Root, wall either side, lintel (and a sill).
                    "Wall with Door" => 4,
                    "Wall with Window" => 5,
                    // Trigger root with pad, pole and flag.
                    "Checkpoint" | "Goal" => 4,
                    // Trigger root with the coin's disc.
                    "Coin" => 2,
                    // Trigger root with its disc and arrow.
                    "Jump Pad" => 3,
                    // Kinematic root with its hub and bar.
                    "Spinner" => 3,
                    // The disc with its stripe.
                    "Spinning Platform" => 2,
                    // Rules, canvas and its three texts.
                    "Game Rules + HUD" => 5,
                    // Canvas, background, title, the column of three buttons
                    // with their labels, the Options panel with its title,
                    // label, slider (track, fill, handle and their areas) and
                    // Back button.
                    "Title Screen" => 21,
                    // Canvas, panel, title, Host, the address field, Join
                    // (each with its text), hint, status text and Leave
                    // (with its label).
                    "Multiplayer" => 13,
                    _ => 1,
                };
                assert_eq!(core.world.len(), before + expected, "{name}");
                let id = core.selection.primary().unwrap();
                let t = core.world.get::<Transform>(id).unwrap().translation;
                assert!(t.is_finite());
            }
        }
        // The lighting, volume and navigation entries make their component.
        for (name, kind) in [
            ("Area Light", "area_light"),
            ("Post-process Volume", "post_process_volume"),
            ("Reflection Probe", "reflection_probe"),
            ("Irradiance Volume", "irradiance_volume"),
            ("NavMesh Surface", "nav_mesh_surface"),
        ] {
            let id = create_preset_at(&mut core, &mut ui, name, None, None).unwrap();
            let kinds = core.world.component_kinds(id).unwrap();
            assert!(kinds.iter().any(|k| k.name() == kind), "{name}");
        }
        // Every group but Empty is a submenu, each short enough to fit a
        // 768-pixel-high screen.
        assert!(
            PRESETS
                .iter()
                .skip(1)
                .all(|(g, icon, items)| { !g.is_empty() && !icon.is_empty() && items.len() <= 14 })
        );
        // Area and spot lights from the menu hang in front of the camera,
        // above what the view looks at, and shine onto it; area lights are
        // bright enough to see and lights cast shadows.
        let (eye, fwd) = (core.editor_camera.eye(), core.editor_camera.forward());
        let target = core.placement_point(eye, fwd, None, &[]).unwrap().point;
        let aimed_at_target = |core: &EditorCore, id: EntityId, name: &str| {
            let t = *core.world.get::<Transform>(id).unwrap();
            let to_target = (target - t.translation).normalize();
            assert!(
                (t.rotation * Vec3::NEG_Z).abs_diff_eq(to_target, 1e-4),
                "{name} shines at what the view shows"
            );
            assert!(t.translation.y > target.y + 0.5, "{name} is above it");
            assert!(
                t.translation.distance(eye) < target.distance(eye),
                "{name} is between the camera and what it looks at"
            );
            // Level, no roll.
            assert!((t.rotation * Vec3::X).y.abs() < 1e-4, "{name}");
        };
        for (name, shape, width, height) in [
            ("Area Light", AreaLightShape::Rectangle, 2.0, 1.0),
            ("Disc Light", AreaLightShape::Disc, 1.0, 1.0),
            ("Light Strip", AreaLightShape::Rectangle, 2.0, 0.05),
        ] {
            create_preset(&mut core, &mut ui, name, None);
            let id = core.selection.primary().unwrap();
            let l = *core.world.get::<AreaLight>(id).unwrap();
            assert_eq!(
                (l.shape, l.width, l.height),
                (shape, width, height),
                "{name}"
            );
            // Sized to light what it is aimed at with about a fifth of the
            // key light of the scene's exposure (the default sun at 0 EV):
            // a fill, not a second sun (`light_defaults::LOCAL_SHARE`).
            let t = *core.world.get::<Transform>(id).unwrap();
            let lit = l.intensity / t.translation.distance_squared(target);
            assert!((0.35..=0.9).contains(&lit), "{name}: {lit}");
            assert!(l.cast_shadows, "{name}");
            aimed_at_target(&core, id, name);
        }
        create_preset(&mut core, &mut ui, "Spot Light", None);
        let spot = core.selection.primary().unwrap();
        assert!(core.world.get::<SpotLight>(spot).unwrap().cast_shadows);
        aimed_at_target(&core, spot, "Spot Light");
        create_preset(&mut core, &mut ui, "Point Light", None);
        let point = core.selection.primary().unwrap();
        assert!(core.world.get::<PointLight>(point).unwrap().cast_shadows);
        // Placed on a surface (the palette, Create here) they still shine
        // straight back onto it.
        let at = Placement::upright(Vec3::new(4.0, 0.0, 4.0), 0.0);
        let id = create_preset_at(&mut core, &mut ui, "Area Light", None, Some(at)).unwrap();
        let t = *core.world.get::<Transform>(id).unwrap();
        assert!((t.rotation * Vec3::NEG_Z).abs_diff_eq(Vec3::NEG_Y, 1e-5));
        assert!(t.translation.abs_diff_eq(Vec3::new(4.0, 2.5, 4.0), 1e-5));
        // Looking straight down, the light hangs above the spot.
        let (p, r) = aimed_light_offset(Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO).unwrap();
        assert!(p.abs_diff_eq(Vec3::new(0.0, 4.0, 0.0), 1e-5), "{p}");
        assert!((r * Vec3::NEG_Z).abs_diff_eq(Vec3::NEG_Y, 1e-5));
        assert!(aimed_light_offset(Vec3::ONE, Vec3::ONE).is_none());
        assert!(area_light_preset("Spot Light").is_none());
        // Create › Volumes: boxes standing on the ground around the spot.
        let ground = spawn_point_snapped(&core, ui.prefs.snap_translate);
        for (name, height) in [
            ("Post-process Volume", 10.0),
            ("Reflection Probe", 10.0),
            ("Irradiance Volume", 4.0),
        ] {
            create_preset(&mut core, &mut ui, name, None);
            let id = core.selection.primary().unwrap();
            let has = match name {
                "Post-process Volume" => core.world.has::<PostProcessVolume>(id),
                "Reflection Probe" => core.world.has::<ReflectionProbe>(id),
                _ => core.world.has::<IrradianceVolume>(id),
            };
            assert!(has, "{name}");
            let t = core.world.get::<Transform>(id).unwrap().translation;
            assert!(
                (t.y - (ground.y + height * 0.5)).abs() < 1e-4,
                "{name}: {t}"
            );
        }
        // A decal projects down onto the ground it was placed on.
        create_preset(&mut core, &mut ui, "Decal", None);
        let id = core.selection.primary().unwrap();
        assert!(core.world.has::<ember_runtime::core::Decal>(id));
        let forward = core.world.get::<Transform>(id).unwrap().rotation * Vec3::NEG_Z;
        assert!(forward.abs_diff_eq(Vec3::NEG_Y, 1e-5), "{forward}");
        // Primitives rest on the ground, physics presets are complete.
        create_preset(&mut core, &mut ui, "Physics Sphere", None);
        let id = core.selection.primary().unwrap();
        assert!(core.world.has::<RigidBody>(id));
        let shape = core.world.get::<Collider>(id).unwrap().shape;
        assert!(matches!(shape, ColliderShape::Sphere { .. }));
        // The player character is a tagged kinematic capsule with a
        // character controller, standing on the ground.
        create_preset(&mut core, &mut ui, "Player Character", None);
        let id = core.selection.primary().unwrap();
        // The loop above made one already: this one is numbered.
        assert_eq!(core.world.name(id), "Player (2)");
        assert!(core.world.has::<CharacterController>(id));
        assert_eq!(
            core.world.get::<RigidBody>(id).unwrap().body_type,
            BodyType::KinematicPosition
        );
        assert!(matches!(
            core.world.get::<Collider>(id).unwrap().shape,
            ColliderShape::Capsule { .. }
        ));
        assert!(
            core.world
                .get::<Tags>(id)
                .unwrap()
                .0
                .contains(&"player".to_string())
        );
        let ball = core.world.find_by_name("Ball").unwrap();
        let ground = core.world.get::<Transform>(ball).unwrap().translation.y - 0.5;
        let feet = core.world.get::<Transform>(id).unwrap().translation.y - PLAYER_HEIGHT * 0.5;
        assert!(
            (feet - ground).abs() < 1e-4,
            "feet {feet} on the ground {ground}"
        );
        // A standard 1.8 m character: the capsule and its look agree.
        let ColliderShape::Capsule {
            half_height,
            radius,
        } = core.world.get::<Collider>(id).unwrap().shape
        else {
            unreachable!()
        };
        assert!(((half_height + radius) * 2.0 - 1.8).abs() < 1e-5);
        let body = core.world.children(id)[0];
        let corners = core.subtree_vertices(&[body]);
        let (lo, hi) = corners.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| {
            (lo.min(p.y), hi.max(p.y))
        });
        assert!((hi - lo - 1.8).abs() < 0.01, "{lo}..{hi}");
        assert!((lo - ground).abs() < 0.01);
        // A click on the look selects the player.
        assert_eq!(
            crate::core::viewport::pick_target(&core.world, body, &[]),
            id
        );
        // One undo step per creation, the humanoid included.
        let n = core.world.len();
        core.undo().unwrap();
        assert_eq!(core.world.len(), n - 24);
    }

    #[test]
    fn new_objects_avoid_existing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let mut placed = Vec::new();
        for _ in 0..4 {
            create_preset(&mut core, &mut ui, "Cube", None);
            let id = core.selection.primary().unwrap();
            placed.push(core.world.global_transform(id).translation());
        }
        for (i, a) in placed.iter().enumerate() {
            for b in &placed[i + 1..] {
                assert!(Vec2::new(a.x - b.x, a.z - b.z).length() > 1.0, "{a} vs {b}");
            }
        }
        // The starter cube at the origin is avoided too.
        let cube = core.world.find_by_name("Cube").unwrap();
        let c = core.world.global_transform(cube).translation();
        assert!(
            placed
                .iter()
                .all(|p| Vec2::new(p.x - c.x, p.z - c.z).length() > 1.0)
        );
    }

    #[test]
    fn blockout_pieces_rest_on_the_ground_and_ramps_rise_one_metre() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        create_preset(&mut core, &mut ui, "Ramp", None);
        let ramp = core.selection.primary().unwrap();
        let slope = crate::core::blockout::parts(&core.world, ramp)[0];
        assert!(core.world.has::<Collider>(slope));
        assert!(core.world.has::<ember_runtime::core::MeshCollider>(slope));
        let m = core.world.global_transform(slope).matrix();
        // The ends of the unit wedge's slope.
        let ys: Vec<f32> = [Vec3::new(0.0, -0.5, -0.5), Vec3::new(0.0, 0.5, 0.5)]
            .iter()
            .map(|c| m.transform_point3(*c).y)
            .collect();
        let ground = spawn_point(&core).y;
        let rise = (ys[0] - ys[1]).abs();
        assert!((rise - 1.0).abs() < 0.02, "rise {rise}");
        let low = ys[0].min(ys[1]) - ground;
        assert!(low.abs() < 1e-3, "low edge sits on the ground: {low}");
        create_preset(&mut core, &mut ui, "Stairs", None);
        let stairs = core.selection.primary().unwrap();
        assert_eq!(core.world.children(stairs).len(), 8);
        // A plain wall is a parametric piece like the door and window walls.
        create_preset(&mut core, &mut ui, "Wall", None);
        let wall = core.selection.primary().unwrap();
        assert_eq!(
            core.world
                .get::<ember_runtime::core::Blockout>(wall)
                .unwrap()
                .shape,
            BlockoutShape::DEFAULT_WALL
        );
        // Greybox pieces wear the world-aligned grid material.
        let platform = {
            create_preset(&mut core, &mut ui, "Platform", None);
            core.selection.primary().unwrap()
        };
        for id in [
            crate::core::blockout::parts(&core.world, platform)[0],
            crate::core::blockout::parts(&core.world, wall)[0],
        ] {
            assert_eq!(
                core.world
                    .get::<MeshRenderer>(id)
                    .unwrap()
                    .material
                    .shader
                    .as_deref(),
                Some(crate::core::blockout::GRID_SHADER)
            );
        }
    }

    /// A Player Character walks through the default doorway, over a seam
    /// between two floor slabs, up the default ramp and onto the platform
    /// it leads to, without getting stuck anywhere.
    #[test]
    fn the_player_walks_through_the_default_door_and_up_the_default_ramp() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/course.scene.ron", "Course").unwrap();
        let mut ui = UiState::default();
        ui.prefs.place_world_aligned = true;
        let slab = |core: &mut EditorCore, name: &str, centre: Vec3, size: Vec3| {
            core.edit(name, |w, _| {
                let id = w.spawn_named(name);
                let mut t = Transform::from_translation(centre);
                t.scale = size;
                w.insert(id, t).unwrap();
                w.insert(
                    id,
                    MeshRenderer::primitive(Primitive::Cube, Material::default()),
                )
                .unwrap();
                w.insert(
                    id,
                    RigidBody {
                        body_type: BodyType::Fixed,
                        ..RigidBody::default()
                    },
                )
                .unwrap();
                w.insert(id, Collider::default()).unwrap();
                Ok(id)
            })
            .unwrap()
        };
        // Two floor slabs meeting at z = -2 (a seam to cross), top at y = 0.
        slab(
            &mut core,
            "Floor A",
            Vec3::new(0.0, -0.5, 3.0),
            Vec3::new(8.0, 1.0, 10.0),
        );
        slab(
            &mut core,
            "Floor B",
            Vec3::new(0.0, -0.5, -12.0),
            Vec3::new(8.0, 1.0, 20.0),
        );
        // The default door wall across the way at z = -4.
        core.create_blockout(
            BlockoutShape::DEFAULT_DOOR_WALL,
            None,
            Transform::from_translation(Vec3::new(0.0, 0.0, -4.0)),
        )
        .unwrap();
        // The default ramp from z = -7 up to z = -11 (rising towards -Z),
        // onto a platform as high as the ramp.
        let mut t = Transform::from_translation(Vec3::new(0.0, 0.0, -7.0));
        t.rotation = Quat::from_rotation_y(std::f32::consts::PI);
        core.create_blockout(BlockoutShape::DEFAULT_RAMP, None, t)
            .unwrap();
        slab(
            &mut core,
            "Platform",
            Vec3::new(0.0, 0.5, -15.0),
            Vec3::new(4.0, 1.0, 8.0),
        );
        core.write_script(
            "scripts/player.spk",
            crate::script_templates::source("Player controller"),
            true,
        )
        .unwrap();
        let at = Placement::upright(Vec3::new(0.0, 0.0, 0.0), 0.0);
        let player =
            create_preset_at(&mut core, &mut ui, "Player Character", None, Some(at)).unwrap();
        core.attach_script(player, "scripts/player.spk").unwrap();
        core.start_play().unwrap();
        let held = ember_runtime::core::input::Key::W;
        core.play.as_mut().unwrap().sim.state.input.press_key(held);
        // 6 m/s for 2.25 s: about 13.5 m, well onto the platform.
        core.step(135, 1.0 / 60.0).unwrap();
        let p = core
            .play
            .as_ref()
            .unwrap()
            .sim
            .state
            .world
            .global_transform(player)
            .translation();
        assert!(p.z < -12.0, "the player got stuck at z = {}: {p}", p.z);
        assert!(
            (p.y - (1.0 + PLAYER_HEIGHT * 0.5)).abs() < 0.15,
            "standing on the platform: {p}"
        );
    }

    #[test]
    fn align_and_distribute() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let ids: Vec<EntityId> = [1.0f32, 7.0, 2.0]
            .iter()
            .map(|x| {
                core.create_entity(
                    "E",
                    None,
                    Some(Transform::from_translation(Vec3::new(*x, *x, 0.0))),
                )
                .unwrap()
            })
            .collect();
        core.selection.set_many(ids.clone());
        align_selection(&mut core, &mut ui, Arrange::Align(1));
        for id in &ids {
            assert_eq!(
                core.world.global_transform(*id).translation().y,
                2.0,
                "aligned to the primary (last)"
            );
        }
        align_selection(&mut core, &mut ui, Arrange::Distribute(0));
        let mut xs: Vec<f32> = ids
            .iter()
            .map(|i| core.world.global_transform(*i).translation().x)
            .collect();
        xs.sort_by(f32::total_cmp);
        assert_eq!(xs, vec![1.0, 4.0, 7.0]);
        core.undo().unwrap();
        assert_eq!(core.world.global_transform(ids[2]).translation().x, 2.0);
    }

    #[test]
    fn play_from_here_moves_the_player() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let mut ui = UiState::default();
        let p = core
            .create_entity(
                "Hero",
                None,
                Some(Transform::from_translation(Vec3::new(50.0, 0.0, 50.0))),
            )
            .unwrap();
        core.world.insert(p, Tags(vec!["player".into()])).unwrap();
        play_from_here(&mut core, &mut ui);
        let pos = core.active_world().global_transform(p).translation();
        let spot = spawn_point(&core);
        assert!(Vec2::new(pos.x - spot.x, pos.z - spot.z).length() < 1e-3);
        assert_eq!(
            core.world.global_transform(p).translation().x,
            50.0,
            "the scene itself is untouched"
        );
    }

    #[test]
    fn export_defaults_next_to_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("coinrun");
        std::fs::create_dir(&proj).unwrap();
        let core = EditorCore::open(&proj, true).unwrap();
        let out = default_export_dir(&core);
        assert!(out.ends_with("coinrun-build"), "{out}");
        assert!(!std::path::Path::new(&out).starts_with(&proj));
    }

    #[test]
    fn spawn_point_is_on_the_ground_in_view() {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        let p = spawn_point(&core);
        assert!(p.is_finite());
        if core.editor_camera.forward().y < -0.05 {
            assert!(p.y.abs() < 1e-3);
        }
    }

    #[test]
    fn ctrl_h_opens_replace_only_inside_a_script_editor() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let path = "scripts/a.spk";
        core.write_script(path, "let hp = 1\n", false).unwrap();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        super::super::script_editor::open(&mut core, &mut ui, path);
        ui.apply_tab_requests();
        // Returns whether the Ctrl+H press was consumed.
        let mut press = |focus: egui::Id, ui: &mut UiState| {
            ctx.memory_mut(|m| m.request_focus(focus));
            let input = egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::H,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::COMMAND,
                }],
                ..Default::default()
            };
            let mut consumed = false;
            let mut out = ctx.run_ui(input, |root| {
                // Focus requests apply when the widget is seen; keep the
                // id alive like a drawn widget would.
                root.memory_mut(|m| m.request_focus(focus));
                intercept_text_shortcuts(root.ctx(), &mut core, ui);
                consumed = root.input(|i| i.events.is_empty());
            });
            out.textures_delta.clear();
            consumed
        };
        // Another text field (e.g. an inspector name): left alone.
        let other = egui::Id::NULL.with("inspector_name");
        assert!(!press(other, &mut ui));
        assert_eq!(ui.scripts[path].find_request, None);
        // The script's code editor and its find field: Replace opens.
        let editor = super::super::script_editor::editor_id(path);
        assert!(press(editor, &mut ui));
        assert_eq!(
            ui.scripts[path].find_request,
            Some(super::super::find::FindRequest::Replace)
        );
        ui.scripts.get_mut(path).unwrap().find_request = None;
        assert!(press(editor.with("find_field"), &mut ui));
        assert_eq!(
            ui.scripts[path].find_request,
            Some(super::super::find::FindRequest::Replace)
        );
        // Weights count Ctrl too: the order is most modifiers first.
        let order = shortcut_order();
        let count =
            |m: &Modifiers| u8::from(m.ctrl || m.command) + u8::from(m.shift) + u8::from(m.alt);
        assert!(
            order
                .windows(2)
                .all(|w| count(&w[0].1.modifiers) >= count(&w[1].1.modifiers))
        );
    }

    #[test]
    fn scene_shortcuts_wait_for_open_edits_and_view_keys_for_typing() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core.create_entity("Box", None, None).unwrap();
        core.selection.set(Some(id));
        let ctx = egui::Context::default();
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let edit_id = egui::Id::unique("field");
        let frame = |core: &mut EditorCore, ui: &mut UiState, events, focus: bool| {
            let raw = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                if focus {
                    root.memory_mut(|m| m.request_focus(edit_id));
                }
                handle_shortcuts(root.ctx(), core, ui, false);
            });
            out.textures_delta.clear();
        };
        // Delete during an open drag edit does nothing; afterwards it works.
        core.begin_edit("Move");
        frame(
            &mut core,
            &mut ui,
            vec![key(Key::Delete, Modifiers::NONE)],
            false,
        );
        assert!(core.world.contains(id), "not deleted inside the drag");
        core.end_edit();
        // Ctrl+1 while typing does not save a view; without focus it does.
        let save = vec![key(Key::Num1, Modifiers::COMMAND)];
        frame(&mut core, &mut ui, vec![], true);
        frame(&mut core, &mut ui, save.clone(), true);
        assert!(core.viewport_state().bookmarks[0].is_none(), "typing");
        ctx.memory_mut(|m| m.surrender_focus(edit_id));
        frame(&mut core, &mut ui, save, false);
        assert!(core.viewport_state().bookmarks[0].is_some());
        frame(
            &mut core,
            &mut ui,
            vec![key(Key::Delete, Modifiers::NONE)],
            false,
        );
        assert!(!core.world.contains(id));
        assert!(Command::View(ViewCmd::PlaceActive).edits_scene());
        assert!(!Command::Save.edits_scene());
    }
}
