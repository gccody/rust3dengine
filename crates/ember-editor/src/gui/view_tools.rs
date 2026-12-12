//! Scene-view navigation and level-design aids: orthographic axis views,
//! saved camera views (bookmarks), the orbit pivot and the mouse schemes,
//! the grid (height, orthographic planes, snap spacing), the ruler,
//! selection dimension labels, and keeping the hierarchy and inspector in
//! step with the selection.
//!
//! Level designers asked for exactly what other editors give them: flat
//! top/front/side views on one key, orbiting around what they work on (also
//! when the window manager grabs Alt+drag), returning to saved vantage
//! points, measuring, and seeing sizes. The commands live in [`ViewCmd`]
//! and run through [`super::commands`] like every other operation; the math
//! is in plain functions tested below and in [`crate::camera`]; the
//! operations automation also needs are in [`crate::core::viewport`].

use egui::{Color32, FontId, Key, KeyboardShortcut, Modifiers, Pos2, Rect, Stroke, Ui};
use egui_dock::DockState;
use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Vec2, Vec3, Vec4};
use ember_runtime::renderer::{CameraDesc, DebugLine};
use serde::{Deserialize, Serialize};

use super::commands::Command;
use super::icons;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use crate::camera::{AxisView, EditorCamera, screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::core::viewport::{BOOKMARK_SLOTS, measure};

/// What the middle mouse button does when dragged in the scene view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MiddleDrag {
    /// Pans (Unity, Godot). Shift+middle orbits, so orbiting never needs
    /// Alt (which many window managers take); Alt+left drag orbits too.
    #[default]
    Pan,
    /// Orbits; Shift+middle pans and Ctrl+middle zooms (Blender). Use this
    /// when the window manager takes Alt+drag for moving windows.
    Orbit,
}

impl MiddleDrag {
    /// Display name for menus.
    pub fn label(self) -> &'static str {
        match self {
            MiddleDrag::Pan => "Pan (Unity/Godot; Shift+middle or Alt+middle drag orbits)",
            MiddleDrag::Orbit => "Orbit (Blender; Shift pans, Ctrl zooms)",
        }
    }
}

/// The modifier that turns a left drag into an orbit and a right drag
/// into a zoom (Unity, Unreal and Maya use Alt). Many Linux window
/// managers take Alt+drag for moving windows; [`OrbitModifier::Auto`] (the
/// default) then orbits with Ctrl+Alt instead (see [`super::wm_drag`]).
/// Alt+middle drag orbits whatever this is, and so does dragging the
/// orientation widget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrbitModifier {
    /// Alt, or Ctrl+Alt where the window manager takes Alt+drag. Written
    /// `Alt` in preference files, as the old default was: files saved
    /// before this choice existed mean this, and keep reading back
    /// unchanged (no "replaced value" warning, no backup copy).
    #[default]
    #[serde(rename = "Alt", alias = "Auto")]
    Auto,
    /// Alt (Unity, Unreal, Maya) even where the window manager takes it.
    #[serde(rename = "AltAlways")]
    Alt,
    /// Ctrl+Alt.
    CtrlAlt,
    /// Shift+Alt.
    ShiftAlt,
}

impl OrbitModifier {
    /// Every choice, in menu order.
    pub const ALL: [OrbitModifier; 4] = [
        OrbitModifier::Auto,
        OrbitModifier::Alt,
        OrbitModifier::CtrlAlt,
        OrbitModifier::ShiftAlt,
    ];

    /// Display name (`"Ctrl+Alt"`).
    pub fn label(self) -> &'static str {
        match self {
            OrbitModifier::Auto => "Automatic",
            OrbitModifier::Alt => "Alt",
            OrbitModifier::CtrlAlt => "Ctrl+Alt",
            OrbitModifier::ShiftAlt => "Shift+Alt",
        }
    }

    /// The combination in effect: [`OrbitModifier::Auto`] is Alt unless
    /// the window manager takes Alt+drag (`wm_takes_alt`), then Ctrl+Alt.
    pub fn resolve(self, wm_takes_alt: bool) -> OrbitModifier {
        match self {
            OrbitModifier::Auto if wm_takes_alt => OrbitModifier::CtrlAlt,
            OrbitModifier::Auto => OrbitModifier::Alt,
            other => other,
        }
    }

    /// The combination in effect on this desktop.
    pub fn effective(self) -> OrbitModifier {
        self.resolve(super::wm_drag::takes_alt())
    }

    /// Whether exactly this modifier combination is held (on this desktop).
    pub fn held(self, m: Modifiers) -> bool {
        self.effective().held_exactly(m)
    }

    /// Whether exactly this (resolved) combination is held.
    pub fn held_exactly(self, m: Modifiers) -> bool {
        m.alt
            && match self {
                OrbitModifier::Auto | OrbitModifier::Alt => !m.command && !m.shift,
                OrbitModifier::CtrlAlt => m.command && !m.shift,
                OrbitModifier::ShiftAlt => m.shift && !m.command,
            }
    }

    /// The hint shown while it is held over the scene view without a drag
    /// (the window manager may be about to take the drag).
    pub fn hint(self) -> String {
        format!(
            "{}+drag orbits · if the window moves instead, use Alt+middle drag, drag the orientation widget, or choose another orbit modifier in Preferences › Scene View",
            self.effective().label()
        )
    }
}

/// Whether an Alt drag on a gizmo handle duplicates the selection in this
/// gizmo mode: move, rotate and scale (Unreal); the resize tool's faces
/// extrude with Shift instead.
pub fn alt_duplicates(mode: crate::gizmo::GizmoMode) -> bool {
    use crate::gizmo::GizmoMode;
    matches!(
        mode,
        GizmoMode::Translate | GizmoMode::Rotate | GizmoMode::Scale
    )
}

/// The handle a primary press grabs for an Alt+drag duplicate: the handle
/// under the cursor when the press comes with the duplicate gesture's
/// modifiers (`gesture`: the orbit modifier in effect, Alt unless the
/// window manager takes Alt+drag, then Ctrl+Alt) in a mode that
/// duplicates; `None` leaves the press to the camera (orbit). Orbit and
/// duplicate share one combination: on a handle it copies, elsewhere it
/// orbits, so a desktop that steals Alt+drag loses neither.
pub fn alt_duplicate_press(
    pressed: bool,
    modifiers: Modifiers,
    gesture: OrbitModifier,
    mode: crate::gizmo::GizmoMode,
    handle: Option<crate::gizmo::Axis>,
) -> Option<crate::gizmo::Axis> {
    (pressed && gesture.held_exactly(modifiers) && alt_duplicates(mode))
        .then_some(handle)
        .flatten()
}

/// The modifiers of the duplicate drag in effect, for hints and menus
/// (`"Alt"`, or `"Ctrl+Alt"` where the window manager takes Alt+drag).
pub fn duplicate_drag_label(orbit: OrbitModifier) -> &'static str {
    orbit.effective().label()
}

/// What a mouse drag in the scene view does to the camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavMode {
    /// Nothing (the drag selects or moves objects).
    None,
    /// Right button: look around and fly with WASD.
    Fly,
    /// Turn around the orbit pivot.
    Orbit,
    /// Slide the view.
    Pan,
    /// Dolly in and out.
    Zoom,
}

/// Mouse buttons and modifiers held over the scene view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NavInput {
    /// Left button.
    pub primary: bool,
    /// Right button.
    pub secondary: bool,
    /// Middle button.
    pub middle: bool,
    /// Alt held.
    pub alt: bool,
    /// Shift held.
    pub shift: bool,
    /// Ctrl (Cmd) held.
    pub ctrl: bool,
    /// The orbit modifier ([`OrbitModifier`], Alt by default) held.
    pub orbit: bool,
}

/// The camera action for the buttons held: right drag flies (pans in an
/// orthographic view, where looking around would leave it), the orbit
/// modifier (Alt) with left orbits and with right zooms, and the middle
/// button follows `scheme`.
/// Alt+middle orbits in every scheme: many Linux window managers take
/// Alt+left drag to move windows but leave Alt+middle alone.
pub fn nav_mode(scheme: MiddleDrag, b: NavInput, ortho: bool) -> NavMode {
    if b.secondary && !b.alt && !b.orbit {
        return if ortho { NavMode::Pan } else { NavMode::Fly };
    }
    if (b.orbit && b.primary) || (b.alt && b.middle) {
        return NavMode::Orbit;
    }
    if b.orbit && b.secondary {
        return NavMode::Zoom;
    }
    if b.middle {
        return match scheme {
            MiddleDrag::Pan if b.shift => NavMode::Orbit,
            MiddleDrag::Pan if b.ctrl => NavMode::Zoom,
            MiddleDrag::Pan => NavMode::Pan,
            MiddleDrag::Orbit if b.shift => NavMode::Pan,
            MiddleDrag::Orbit if b.ctrl => NavMode::Zoom,
            MiddleDrag::Orbit => NavMode::Orbit,
        };
    }
    NavMode::None
}

/// The point an orbit turns around: the centre of the selection's bounds
/// when orbiting around the selection is on and that centre is in view,
/// else the camera focus.
pub fn orbit_pivot(
    cam: &EditorCamera,
    selection_bounds: Option<(Vec3, Vec3)>,
    around_selection: bool,
    viewport: Vec2,
) -> Vec3 {
    if around_selection && let Some((lo, hi)) = selection_bounds {
        let c = (lo + hi) * 0.5;
        let in_view = world_to_screen(&cam.desc(), c, viewport)
            .is_some_and(|s| s.x >= 0.0 && s.y >= 0.0 && s.x <= viewport.x && s.y <= viewport.y);
        // Behind the camera (orthographic views project everything).
        let in_front = (c - cam.eye()).dot(cam.forward()) > 0.0;
        if c.is_finite() && in_view && in_front {
            return c;
        }
    }
    cam.focus
}

// ------------------------------------------------------------------ commands

/// Scene-view commands (one [`super::commands::Command::View`] each).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCmd {
    /// Orthographic view from an axis side.
    Axis(AxisView),
    /// Back to a perspective projection, keeping the angle.
    Perspective,
    /// Switch between perspective and orthographic.
    ToggleOrtho,
    /// Save the view in slot 1..=9.
    SaveView(u8),
    /// Restore the view in slot 1..=9.
    RestoreView(u8),
    /// Toggle the ruler.
    Ruler,
    /// Show or hide the placement palette.
    Palette,
    /// Place the palette's active piece under the cursor.
    PlaceActive,
    /// Toggle the selection's dimension labels.
    Dimensions,
    /// Raise the grid by one snap step.
    GridUp,
    /// Lower the grid by one snap step.
    GridDown,
    /// Put the grid at the bottom of the selection.
    GridToSelection,
    /// Turn the pieces placed next a quarter turn about +Y.
    PlaceRotate,
    /// Four panes (perspective, Top, Front, Side) or one.
    QuadView,
    /// Show or hide the baked GI of irradiance volumes in the edit view.
    ShowBakedGi,
    /// Show or hide screen-space GI in the edit view.
    ShowScreenSpaceGi,
}

const SAVE_LABELS: [&str; BOOKMARK_SLOTS] = [
    "Save Camera View 1",
    "Save Camera View 2",
    "Save Camera View 3",
    "Save Camera View 4",
    "Save Camera View 5",
    "Save Camera View 6",
    "Save Camera View 7",
    "Save Camera View 8",
    "Save Camera View 9",
];
const RESTORE_LABELS: [&str; BOOKMARK_SLOTS] = [
    "Go to Camera View 1",
    "Go to Camera View 2",
    "Go to Camera View 3",
    "Go to Camera View 4",
    "Go to Camera View 5",
    "Go to Camera View 6",
    "Go to Camera View 7",
    "Go to Camera View 8",
    "Go to Camera View 9",
];
const DIGITS: [Key; BOOKMARK_SLOTS] = [
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
];

/// Ends the ruler or placement when a key bound to Deselect in the keymap
/// (Escape by default) is pressed, and consumes the key so the selection
/// survives (the global Deselect shortcut runs after the viewport). Runs
/// whatever the mouse does (Alt held, flying), since a rebound key may use
/// any modifier. Returns whether a tool ended.
pub fn cancel_tools(ctx: &egui::Context, ui: &mut UiState) -> bool {
    let t = &ui.view_tools;
    if !(t.ruler_on || t.placing.is_some() || t.scatter.on || t.paint.on)
        || !consume_cancel(ctx, ui)
    {
        return false;
    }
    let t = &mut ui.view_tools;
    let msg = if t.paint.on {
        "Paint tool off"
    } else if t.scatter.on {
        "Scatter brush off"
    } else if t.ruler_on {
        "Ruler off"
    } else {
        "Placement ended"
    };
    t.scatter.on = false;
    t.paint.on = false;
    t.ruler_on = false;
    t.ruler = None;
    t.ruler_drag = false;
    t.placing = None;
    ui.status(msg);
    true
}

/// Consumes a press of the keys bound to Deselect in the keymap. Nothing
/// happens while a text field has the keyboard or the scene does not
/// ([`super::focus::scene_keys_active`]).
fn consume_cancel(ctx: &egui::Context, ui: &UiState) -> bool {
    if ctx.memory(|m| m.focused().is_some()) || !super::focus::scene_keys_active(ctx, ui) {
        return false;
    }
    let map = super::keymap::current(ctx);
    ctx.input_mut(|i| {
        map.bindings(Command::Deselect)
            .iter()
            .any(|s| super::keymap::consume_exact(i, s))
    })
}

/// The text of `cmd`'s first key in the effective keymap, for status
/// hints that must not name a key the user has rebound.
fn key_hint(ui: &mut UiState, cmd: Command) -> Option<String> {
    let map = ui.keymap.get(&ui.prefs.keymap);
    map.primary(cmd).map(|s| super::keymap::format_binding(&s))
}

impl ViewCmd {
    /// Display name.
    pub fn label(self) -> &'static str {
        let slot = |n: u8| usize::from(n.clamp(1, BOOKMARK_SLOTS as u8)) - 1;
        match self {
            ViewCmd::Axis(AxisView::Top) => "Top View",
            ViewCmd::Axis(AxisView::Bottom) => "Bottom View",
            ViewCmd::Axis(AxisView::Front) => "Front View",
            ViewCmd::Axis(AxisView::Back) => "Back View",
            ViewCmd::Axis(AxisView::Right) => "Right View",
            ViewCmd::Axis(AxisView::Left) => "Left View",
            ViewCmd::Perspective => "Perspective View",
            ViewCmd::ToggleOrtho => "Toggle Orthographic / Perspective",
            ViewCmd::SaveView(n) => SAVE_LABELS[slot(n)],
            ViewCmd::RestoreView(n) => RESTORE_LABELS[slot(n)],
            ViewCmd::Ruler => "Ruler (Measure Distances)",
            ViewCmd::Palette => "Placement Palette",
            ViewCmd::PlaceActive => "Place Active Piece Under Cursor",
            ViewCmd::Dimensions => "Show Selection Dimensions",
            ViewCmd::GridUp => "Raise Grid",
            ViewCmd::GridDown => "Lower Grid",
            ViewCmd::GridToSelection => "Grid to Selection Bottom",
            ViewCmd::PlaceRotate => "Rotate Placement 90°",
            ViewCmd::QuadView => "Quad View (Perspective, Top, Front, Side)",
            ViewCmd::ShowBakedGi => "Show Baked GI (Irradiance Volumes)",
            ViewCmd::ShowScreenSpaceGi => "Show Screen-space GI",
        }
    }

    /// The stable id in the keymap preferences (`"view_top"`,
    /// `"save_view_3"`, ...): one per command, unlike the derived ids of
    /// [`super::keymap::command_id`], which stop at the variant name.
    pub fn id(self) -> String {
        match self {
            ViewCmd::Axis(v) => format!("view_{}", v.label().to_ascii_lowercase()),
            ViewCmd::Perspective => "view_perspective".into(),
            ViewCmd::ToggleOrtho => "toggle_ortho".into(),
            ViewCmd::SaveView(n) => format!("save_view_{n}"),
            ViewCmd::RestoreView(n) => format!("restore_view_{n}"),
            ViewCmd::Ruler => "ruler".into(),
            ViewCmd::Palette => "placement_palette".into(),
            ViewCmd::PlaceActive => "place_active".into(),
            ViewCmd::Dimensions => "selection_dimensions".into(),
            ViewCmd::GridUp => "grid_up".into(),
            ViewCmd::GridDown => "grid_down".into(),
            ViewCmd::GridToSelection => "grid_to_selection".into(),
            ViewCmd::PlaceRotate => "place_rotate".into(),
            ViewCmd::QuadView => "quad_view".into(),
            ViewCmd::ShowBakedGi => "show_baked_gi".into(),
            ViewCmd::ShowScreenSpaceGi => "show_screen_space_gi".into(),
        }
    }

    /// Menu / palette icon.
    pub fn icon(self) -> &'static str {
        match self {
            ViewCmd::Axis(_) | ViewCmd::ToggleOrtho => icons::SQUARE,
            ViewCmd::Perspective => icons::PERSPECTIVE,
            ViewCmd::SaveView(_) => icons::FLAG,
            ViewCmd::RestoreView(_) => icons::CAMERA,
            ViewCmd::Ruler => icons::ARROWS_LEFT_RIGHT,
            ViewCmd::Palette | ViewCmd::PlaceActive => icons::PACKAGE,
            ViewCmd::Dimensions => icons::BOUNDING_BOX,
            ViewCmd::GridUp => icons::ARROW_UP,
            ViewCmd::GridDown => icons::ARROW_DOWN,
            ViewCmd::GridToSelection => icons::GRID_FOUR,
            ViewCmd::PlaceRotate => icons::ARROWS_CLOCKWISE,
            ViewCmd::QuadView => icons::SQUARES_FOUR,
            ViewCmd::ShowBakedGi | ViewCmd::ShowScreenSpaceGi => icons::LIGHTBULB,
        }
    }

    /// Keyboard shortcut: Alt+J/H/K top/front/right (Unreal), with Shift
    /// for the opposite sides, Alt+G perspective, Ctrl+1..9 / 1..9 saved
    /// views, M ruler, B place, `.` turns placed pieces, Page Up / Page
    /// Down grid height, Alt+Q quad view.
    pub fn shortcut(self) -> Option<KeyboardShortcut> {
        let alt = Modifiers::ALT;
        let alt_shift = Modifiers::ALT | Modifiers::SHIFT;
        let k = |m: Modifiers, key: Key| Some(KeyboardShortcut::new(m, key));
        let digit = |n: u8| DIGITS[usize::from(n.clamp(1, BOOKMARK_SLOTS as u8)) - 1];
        match self {
            ViewCmd::Axis(AxisView::Top) => k(alt, Key::J),
            ViewCmd::Axis(AxisView::Front) => k(alt, Key::H),
            ViewCmd::Axis(AxisView::Right) => k(alt, Key::K),
            ViewCmd::Axis(AxisView::Bottom) => k(alt_shift, Key::J),
            ViewCmd::Axis(AxisView::Back) => k(alt_shift, Key::H),
            ViewCmd::Axis(AxisView::Left) => k(alt_shift, Key::K),
            ViewCmd::Perspective => k(alt, Key::G),
            ViewCmd::SaveView(n) => k(Modifiers::COMMAND, digit(n)),
            ViewCmd::RestoreView(n) => k(Modifiers::NONE, digit(n)),
            ViewCmd::Ruler => k(Modifiers::NONE, Key::M),
            ViewCmd::PlaceActive => k(Modifiers::NONE, Key::B),
            ViewCmd::GridUp => k(Modifiers::NONE, Key::PageUp),
            ViewCmd::GridDown => k(Modifiers::NONE, Key::PageDown),
            ViewCmd::PlaceRotate => k(Modifiers::NONE, Key::Period),
            ViewCmd::QuadView => k(alt, Key::Q),
            ViewCmd::ToggleOrtho
            | ViewCmd::ShowBakedGi
            | ViewCmd::ShowScreenSpaceGi
            | ViewCmd::Palette
            | ViewCmd::Dimensions
            | ViewCmd::GridToSelection => None,
        }
    }

    /// Can the command run now?
    pub fn enabled(self, core: &EditorCore) -> bool {
        match self {
            ViewCmd::RestoreView(n) => core
                .viewport_state()
                .bookmarks
                .get(usize::from(n).wrapping_sub(1))
                .is_some_and(Option::is_some),
            ViewCmd::PlaceActive => !core.is_playing(),
            ViewCmd::GridToSelection => !core.selection.is_empty(),
            _ => true,
        }
    }

    /// Runs the command.
    pub fn run(self, core: &mut EditorCore, ui: &mut UiState) {
        match self {
            ViewCmd::Axis(v) => {
                core.set_axis_view(v, true);
                let back = match key_hint(ui, Command::View(ViewCmd::Perspective)) {
                    Some(k) => format!(" — {k} for perspective"),
                    None => String::new(),
                };
                ui.status(format!("{} view (orthographic){back}", v.label()));
            }
            ViewCmd::Perspective => core.editor_camera.ortho = false,
            ViewCmd::ToggleOrtho => core.editor_camera.toggle_ortho(),
            ViewCmd::SaveView(n) => {
                let r = core.save_bookmark(usize::from(n));
                let back = match key_hint(ui, Command::View(ViewCmd::RestoreView(n))) {
                    Some(k) => format!(" — press {k} to come back"),
                    None => String::new(),
                };
                ui.report(r, |_| format!("Saved camera view {n}{back}"));
            }
            ViewCmd::RestoreView(n) => {
                let r = core.restore_bookmark(usize::from(n));
                ui.report(r, |_| format!("Camera view {n}"));
            }
            ViewCmd::Ruler => {
                let t = &mut ui.view_tools;
                t.ruler_on = !t.ruler_on;
                t.ruler = None;
                t.ruler_drag = false;
                if t.ruler_on {
                    t.placing = None;
                }
                if ui.view_tools.ruler_on {
                    let end = [Command::View(ViewCmd::Ruler), Command::Deselect]
                        .into_iter()
                        .filter_map(|c| key_hint(ui, c))
                        .collect::<Vec<_>>()
                        .join(" or ");
                    ui.status(format!(
                        "Ruler: drag in the scene view to measure (V snaps to vertices, Ctrl to the grid); {} ends",
                        if end.is_empty() { "a right click".into() } else { format!("{end} or a right click") }
                    ));
                } else {
                    ui.status("Ruler off");
                }
            }
            ViewCmd::Palette => {
                ui.view_tools.palette_open = !ui.view_tools.palette_open;
                if !ui.view_tools.palette_open {
                    ui.view_tools.placing = None;
                }
            }
            ViewCmd::PlaceActive => super::place_palette::place_under_cursor(core, ui),
            ViewCmd::PlaceRotate => super::place_palette::rotate_placement(ui),
            ViewCmd::Dimensions => ui.view.dimensions = !ui.view.dimensions,
            ViewCmd::GridUp | ViewCmd::GridDown => {
                let step = ui.prefs.snap_translate.max(0.01);
                let dir = if self == ViewCmd::GridUp { 1.0 } else { -1.0 };
                let h = grid_step_height(core.grid_height(), step, dir);
                let r = core.set_grid_height(h);
                ui.report(r, |_| format!("Grid height {}", fmt_m(h)));
            }
            ViewCmd::QuadView => {
                let quad = !core.view_panes().quad;
                core.set_quad_view(quad);
                let key = key_hint(ui, Command::View(ViewCmd::QuadView))
                    .map(|k| format!("; {k} shows the active one alone"))
                    .unwrap_or_default();
                ui.status(if quad {
                    format!("Quad view: click or scroll in a pane to work in it{key}")
                } else {
                    "Single view".to_string()
                });
            }
            ViewCmd::GridToSelection => {
                let ids = core.selection.ids().to_vec();
                if let Some((lo, _)) = core.world_bounds(&ids) {
                    let r = core.set_grid_height(lo.y);
                    ui.report(r, |_| format!("Grid height {}", fmt_m(lo.y)));
                }
            }
            ViewCmd::ShowBakedGi => {
                let mut f = core.show_flags();
                f.baked_gi = !f.baked_gi;
                core.set_show_flags(f);
                ui.status(if f.baked_gi {
                    "Scene view: baked GI shown"
                } else {
                    "Scene view: without baked GI (as before the bake)"
                });
            }
            ViewCmd::ShowScreenSpaceGi => {
                let mut f = core.show_flags();
                f.screen_space_gi = !f.screen_space_gi;
                core.set_show_flags(f);
                ui.status(if f.screen_space_gi {
                    "Scene view: screen-space GI shown"
                } else {
                    "Scene view: without screen-space GI (the baked GI on its own)"
                });
            }
        }
    }
}

/// The grid height one snap `step` up (`dir` > 0) or down from `height`,
/// landing on a multiple of the step.
pub fn grid_step_height(height: f32, step: f32, dir: f32) -> f32 {
    let step = if step.is_finite() && step > 0.0 {
        step
    } else {
        1.0
    };
    let base = (height / step).round() * step;
    let next = if (base - height).abs() > 1e-4 {
        // Off the step grid: go to the nearest multiple in that direction.
        if dir > 0.0 {
            (height / step).ceil() * step
        } else {
            (height / step).floor() * step
        }
    } else {
        base + step * dir.signum()
    };
    next.clamp(
        -crate::core::viewport::MAX_GRID_HEIGHT,
        crate::core::viewport::MAX_GRID_HEIGHT,
    )
}

/// A length for labels: `1.25 m`, `12.5 cm` below a metre.
pub fn fmt_m(v: f32) -> String {
    if v.abs() < 1.0 && v != 0.0 {
        format!("{:.1} cm", v * 100.0)
    } else {
        format!("{v:.2} m")
    }
}

/// `v` metres in centimetres (`in_cm`) or metres, without switching
/// unit by size: labels shown together use one unit (see
/// [`dimension_unit_cm`]).
pub fn fmt_len(v: f32, in_cm: bool) -> String {
    if in_cm {
        format!("{:.1} cm", v * 100.0)
    } else {
        format!("{v:.2} m")
    }
}

/// Do the dimension labels of a box of `size` speak centimetres? Only
/// when every side is under a metre (a small prop): one unit for the set.
pub fn dimension_unit_cm(size: Vec3) -> bool {
    size.max_element() < 1.0
}

/// Places label boxes of `sizes` centred at `wanted` points, pushed along
/// their `away` directions (unit or zero) until they overlap neither each
/// other nor the `keep_clear` rectangles, within `bounds`. Returns each
/// label's box, or `None` when it found no free spot (dropped rather than
/// drawn over another).
pub fn place_labels(
    wanted: &[(Pos2, egui::Vec2, egui::Vec2)],
    keep_clear: &[Rect],
    bounds: Rect,
) -> Vec<Option<Rect>> {
    let mut placed: Vec<Rect> = Vec::new();
    let mut out = Vec::with_capacity(wanted.len());
    for &(at, away, size) in wanted {
        let away = if away.length() > 1e-3 {
            away.normalized()
        } else {
            egui::vec2(0.0, -1.0)
        };
        // Along the outward direction, then sideways either way.
        let side = egui::vec2(-away.y, away.x);
        let mut spot = None;
        'search: for step in 0..8 {
            let push = away * (step as f32 * 10.0);
            for shift in [0.0, 1.0, -1.0] {
                let centre = at + push + side * shift * (size.y + 4.0) * (step.min(3) as f32);
                let r = Rect::from_center_size(centre, size);
                let free = placed
                    .iter()
                    .chain(keep_clear)
                    .all(|o| !o.expand(2.0).intersects(r));
                if free && bounds.contains_rect(r) {
                    spot = Some(r);
                    break 'search;
                }
                if step == 0 {
                    break;
                }
            }
        }
        if let Some(r) = spot {
            placed.push(r);
        }
        out.push(spot);
    }
    out
}

// ------------------------------------------------------------------ state

/// The selection's world bounds, recomputed only when [`selection_key`]
/// changes. Bounds walk every mesh of the selected subtrees, far too much
/// to redo every frame for a large selection.
#[derive(Clone, Copy, Debug, Default)]
pub struct BoundsCache {
    key: Option<u64>,
    bounds: Option<(Vec3, Vec3)>,
}

impl BoundsCache {
    /// The bounds for `key`, calling `compute` only when the key changed.
    pub fn get(
        &mut self,
        key: u64,
        compute: impl FnOnce() -> Option<(Vec3, Vec3)>,
    ) -> Option<(Vec3, Vec3)> {
        if self.key != Some(key) {
            self.bounds = compute();
            self.key = Some(key);
        }
        self.bounds
    }

    /// Forgets the cached bounds.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// A fingerprint of everything the selection's bounds depend on: the
/// selected ids, the scene shown, the undo history's length (component
/// edits) and the world transform and activation of every entity in the
/// selected subtrees (gizmo drags, scripted moves). Cheap: no mesh data.
pub fn selection_key(core: &EditorCore) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // The outline follows a previewed sequence's poses.
    let world = super::viewport::shown_world(core);
    world.generation().hash(&mut h);
    core.history.undo_len().hash(&mut h);
    core.history.redo_len().hash(&mut h);
    for &root in core.selection.ids() {
        root.hash(&mut h);
        if !world.contains(root) {
            continue;
        }
        // The root's world transform covers moved ancestors; local
        // transforms cover edits not yet propagated to world transforms.
        for v in world.global_transform(root).matrix().to_cols_array() {
            v.to_bits().hash(&mut h);
        }
        for id in std::iter::once(root).chain(world.descendants(root)) {
            world.is_active(id).hash(&mut h);
            if let Some(t) = world.get::<ember_runtime::core::Transform>(id) {
                let r = t.rotation.to_array();
                for v in t
                    .translation
                    .to_array()
                    .iter()
                    .chain(&r)
                    .chain(&t.scale.to_array())
                {
                    v.to_bits().hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

/// Scene-view tool state (not persisted except through preferences).
#[derive(Clone, Debug, Default)]
pub struct ViewToolsState {
    /// Watches for the window manager taking Alt+drag (see
    /// [`super::wm_drag::AltWatch`]).
    pub alt_watch: super::wm_drag::AltWatch,
    /// World bounds of the selection (orbit pivot, dimension labels), kept
    /// by the app through [`BoundsCache`] while something needs them.
    pub selection_bounds: Option<(Vec3, Vec3)>,
    /// The cache behind `selection_bounds`.
    pub bounds_cache: BoundsCache,
    /// The armed prefab's measured extent (path, (min, max)) for the
    /// placement ghost; filled while drawing.
    pub prefab_extent: std::cell::RefCell<Option<(String, (Vec3, Vec3))>>,
    /// The pivot of the orbit in progress.
    pub orbit_pivot: Option<Vec3>,
    /// The pivot of an orbit by dragging the orientation widget.
    pub widget_pivot: Option<Vec3>,
    /// The ruler is active (drags measure instead of selecting).
    pub ruler_on: bool,
    /// The last measurement (from, to).
    pub ruler: Option<(Vec3, Vec3)>,
    /// A ruler drag is in progress.
    pub ruler_drag: bool,
    /// The placement palette is shown.
    pub palette_open: bool,
    /// The palette piece clicks place.
    pub placing: Option<super::place_palette::PaletteItem>,
    /// The piece last placed (B places it again).
    pub last_placed: Option<super::place_palette::PaletteItem>,
    /// The object the last placement created: while it is still the
    /// selection, the next placement goes into the same folder.
    pub last_stamp: Option<EntityId>,
    /// Palette placement rounds to the grid (on by default).
    pub palette_free: bool,
    /// The primary selection seen last frame (selection changes reveal it).
    pub last_primary: Option<EntityId>,
    /// The user has dropped a selection with S or V: the centre handle's
    /// hint no longer shows.
    pub surface_hint_shown: bool,
    /// The band below the scene image the placement strip is drawn in
    /// (`None` while the strip is hidden).
    pub place_band: Option<Rect>,
    /// How the placement strip laid out last frame (labels or icons, rows).
    pub strip_fit: super::place_palette::StripFit,
    /// Quarter turns about +Y of the pieces placed next, in radians (0:
    /// world-aligned; see [`super::place_palette::placement_yaw`]).
    pub place_yaw: f32,
    /// The blockout handle being dragged.
    pub handle_drag: Option<super::blockout_handles::HandleDrag>,
    /// What the dragged blockout handle can snap to (the other objects'
    /// bounds, gathered when the drag starts with snapping to objects on).
    pub handle_ledges: Vec<(EntityId, crate::snapping::Aabb)>,
    /// The ledge the dragged blockout handle snapped to this frame.
    pub handle_snap: Option<super::blockout_handles::LedgeView>,
    /// The side resized last, whose exact size the view lets you type.
    pub last_resize: Option<super::brush_tools::LastResize>,
    /// The prop scatter brush.
    pub scatter: super::scatter_tool::ScatterToolState,
    /// The mesh paint tool.
    pub paint: super::paint_tool::PaintToolState,
    /// The gizmo handle under the cursor while Alt is held (last frame):
    /// an Alt press there duplicates instead of orbiting.
    pub alt_handle: Option<crate::gizmo::Axis>,
    /// The handle an Alt press grabbed: the drag duplicates the selection
    /// and moves the copies (Unreal's Alt+drag). Cleared on release.
    pub alt_duplicate: Option<crate::gizmo::Axis>,
    /// The box a Shift+drag is extruding and the box it grows from.
    pub extruding: Option<(EntityId, EntityId)>,
    /// Where the scene view's context menu creates objects (the surface
    /// point that was right-clicked).
    pub menu_point: Option<super::place_palette::Placement>,
    /// The object under the right-clicked spot (the menu offers to select
    /// it; a right click never changes the selection itself).
    pub menu_hit: Option<EntityId>,
    /// "Editor camera follows the player" between frames.
    pub follow: super::play_follow::FollowState,
    /// Where the left button last went down over the scene view (a drag
    /// detected after a quick release starts there).
    pub press_pos: Option<Pos2>,
    /// Snapping of the gizmo drag on the last frame the button was down.
    pub drag_snap: bool,
    /// The maximized view's mini-inspector has an undo step open.
    pub mini_editing: bool,
    /// The modal grab / rotate / scale in progress.
    pub modal: Option<super::modal_transform::ModalTransform>,
    /// The mouse button that ended a modal is still held (it must not
    /// click or fly).
    pub modal_release: bool,
}

// ------------------------------------------------------------------ selection sync

/// Should a selection change bring the Inspector forward? Only when it
/// shares a dock leaf with Scene Settings and Scene Settings is the tab on
/// top (the inspector never steals from scripts or the debugger).
pub fn inspector_hidden_by_settings(dock: &DockState<Tab>) -> bool {
    let Some((path, _)) = dock.iter_all_tabs().find(|(_, t)| **t == Tab::Inspector) else {
        return false;
    };
    let Ok(leaf) = dock.leaf(path.node_path()) else {
        return false;
    };
    leaf.tabs
        .get(leaf.active.0)
        .is_some_and(|t| *t == Tab::World)
}

/// Keeps the panels in step with the selection: when the primary selection
/// changes (in the view, the hierarchy, a search or over RPC) the hierarchy
/// expands to reveal it and the Inspector comes forward over Scene
/// Settings.
pub fn sync_selection(core: &EditorCore, ui: &mut UiState) {
    let primary = core.selection.primary();
    if primary == ui.view_tools.last_primary {
        return;
    }
    ui.view_tools.last_primary = primary;
    let Some(id) = primary else {
        return;
    };
    if !core.active_world().contains(id) {
        return;
    }
    super::hierarchy::reveal(core.active_world(), ui, id);
    if inspector_hidden_by_settings(&ui.dock) {
        ui.focus_tab(Tab::Inspector);
    }
}

// ------------------------------------------------------------------ grid

/// Grid spacing: a power of ten that suits the zoom, or the snap step
/// while snapping when it is not much denser than that (the grid then
/// shows exactly where things will snap).
pub fn grid_step(distance: f32, snap: Option<f32>) -> f32 {
    let dist = if distance.is_finite() {
        distance.max(1.0)
    } else {
        10.0
    };
    let auto = 10f32.powf((dist / 10.0).log10().floor()).max(0.1);
    match snap {
        Some(s) if s.is_finite() && s >= auto * 0.25 && s <= auto * 10.0 => s,
        _ => auto,
    }
}

/// Grid spacing for the editor camera. Orthographic views have no
/// perspective foreshortening to thin out distant lines, so they switch to
/// the next power of ten sooner (minor lines never come closer than about
/// a fiftieth of the view height, about 10 px in a 500 px view).
pub fn view_grid_step(cam: &EditorCamera, snap: Option<f32>) -> f32 {
    let distance = if cam.ortho {
        cam.ortho_half_height() * 4.0
    } else {
        cam.distance
    };
    grid_step(distance, snap)
}

/// Where the grid lies: (normal axis 0 = X, 1 = Y, 2 = Z, offset along it).
/// Floors at the grid height, except orthographic front/back and side
/// views, which get a grid upright behind the scene so it never covers
/// what is being looked at.
pub fn grid_plane(cam: &EditorCamera, height: f32) -> (usize, f32) {
    // Well inside the orthographic far plane (focus + ORTHO_DEPTH).
    const BEHIND: f32 = crate::camera::ORTHO_DEPTH * 0.5;
    match (cam.ortho, cam.axis_view()) {
        (true, Some(AxisView::Front | AxisView::Back)) => {
            (2, cam.focus.z + cam.forward().z * BEHIND)
        }
        (true, Some(AxisView::Right | AxisView::Left)) => {
            (0, cam.focus.x + cam.forward().x * BEHIND)
        }
        _ => (1, height),
    }
}

/// The grid's lines, centred on the camera focus, fading towards the
/// edges, with the world axes drawn in their colours.
pub fn grid_lines(lines: &mut Vec<DebugLine>, cam: &EditorCamera, height: f32, snap: Option<f32>) {
    let step = view_grid_step(cam, snap);
    let (axis, offset) = grid_plane(cam, height);
    // The two in-plane axes.
    let (u, v) = match axis {
        0 => (2, 1),
        2 => (0, 1),
        _ => (0, 2),
    };
    // Orthographic views see the grid edge on: draw far enough to fill a
    // wide view at the coarsest zoom of each step.
    let n: i32 = if cam.ortho { 60 } else { 40 };
    let major = step * 10.0;
    let cu = (cam.focus[u] / major).round() * major;
    let cv = (cam.focus[v] / major).round() * major;
    let half = n as f32 * step;
    let axis_color = |a: usize| match a {
        0 => Vec4::new(0.85, 0.3, 0.3, 0.85),
        1 => Vec4::new(0.35, 0.8, 0.35, 0.85),
        _ => Vec4::new(0.3, 0.45, 0.9, 0.85),
    };
    let point = |a: f32, b: f32| {
        let mut p = Vec3::ZERO;
        p[axis] = offset;
        p[u] = a;
        p[v] = b;
        p
    };
    for i in -n..=n {
        let f = i as f32 * step;
        let is_major = (i.rem_euclid(10)) == 0;
        let fade = 1.0 - (i.unsigned_abs() as f32 / n as f32).powi(2);
        let base = Vec4::new(0.42, 0.43, 0.47, if is_major { 0.55 } else { 0.28 } * fade);
        let a = cu + f;
        let b = cv + f;
        // A line of constant u runs along v: it is the v axis where u = 0.
        let along_v = if a.abs() < step * 0.01 {
            axis_color(v)
        } else {
            base
        };
        let along_u = if b.abs() < step * 0.01 {
            axis_color(u)
        } else {
            base
        };
        lines.push(DebugLine {
            a: point(a, cv - half),
            b: point(a, cv + half),
            color: along_v,
            depth_test: true,
        });
        lines.push(DebugLine {
            a: point(cu - half, b),
            b: point(cu + half, b),
            color: along_u,
            depth_test: true,
        });
    }
}

// ------------------------------------------------------------------ ruler

/// The point the ruler measures from or to under `cursor`: a scene vertex
/// within 18 pixels with V held, else the surface (rounded to the grid
/// with `snap`).
pub fn ruler_point(
    core: &mut EditorCore,
    cam: &CameraDesc,
    viewport: Vec2,
    cursor: Vec2,
    vertex: bool,
    snap: Option<f32>,
) -> Option<Vec3> {
    if vertex
        && let Some(v) = core.vertex_under_cursor(
            cam,
            viewport,
            cursor,
            &[],
            crate::snapping::VERTEX_PICK_PIXELS,
        )
    {
        return Some(v);
    }
    let (o, d) = screen_ray(cam, cursor, viewport);
    core.placement_point(o, d, snap, &[]).ok().map(|h| h.point)
}

/// The ruler's text for a measurement: the distance, then the axis deltas.
pub fn ruler_text(from: Vec3, to: Vec3) -> (String, String) {
    let m = measure(from, to);
    (
        fmt_m(m.distance),
        format!(
            "Δx {:.2}  Δy {:.2}  Δz {:.2}  ·  horizontal {:.2} m",
            m.delta.x, m.delta.y, m.delta.z, m.horizontal
        ),
    )
}

/// Handles the ruler's drags in the scene view. Returns `true` when the
/// ruler is active (the view must not select or move objects then).
#[allow(clippy::too_many_arguments)]
pub fn ruler_input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    viewport: Vec2,
    to_local: impl Fn(Pos2) -> Vec2,
    press_origin: Option<Pos2>,
    vertex: bool,
    snap: Option<f32>,
) -> bool {
    if !ui.view_tools.ruler_on || core.is_playing() {
        return false;
    }
    // A right click ends the ruler (like placement) and opens no menu;
    // the Deselect key ends it in `cancel_tools`.
    if response.secondary_clicked() {
        ui.view_tools.ruler_on = false;
        ui.view_tools.ruler = None;
        ui.view_tools.ruler_drag = false;
        ui.status("Ruler off");
        return true;
    }
    if response.drag_started_by(egui::PointerButton::Primary)
        && let Some(p) = press_origin.or(response.interact_pointer_pos())
        && let Some(a) = ruler_point(core, cam, viewport, to_local(p), vertex, snap)
    {
        ui.view_tools.ruler = Some((a, a));
        ui.view_tools.ruler_drag = true;
    }
    if ui.view_tools.ruler_drag {
        let dragging = response.dragged_by(egui::PointerButton::Primary);
        // The release frame counts too, so a quick flick still measures.
        if (dragging || response.drag_stopped_by(egui::PointerButton::Primary))
            && let (Some(p), Some((a, _))) = (response.interact_pointer_pos(), ui.view_tools.ruler)
            && let Some(b) = ruler_point(core, cam, viewport, to_local(p), vertex, snap)
        {
            ui.view_tools.ruler = Some((a, b));
        }
        if !dragging {
            ui.view_tools.ruler_drag = false;
        }
    }
    if response.clicked_by(egui::PointerButton::Primary) {
        ui.view_tools.ruler = None;
    }
    true
}

/// Draws the measurement and the ruler's hint.
pub fn draw_ruler(painter: &egui::Painter, ui: &UiState, cam: &CameraDesc, rect: Rect) {
    if !ui.view_tools.ruler_on {
        return;
    }
    let size = Vec2::new(rect.width(), rect.height());
    let Some((a, b)) = ui.view_tools.ruler else {
        return;
    };
    let to_screen = |p: Vec3| {
        world_to_screen(cam, p, size).map(|s| Pos2::new(s.x + rect.min.x, s.y + rect.min.y))
    };
    let (Some(sa), Some(sb)) = (to_screen(a), to_screen(b)) else {
        return;
    };
    let color = Color32::from_rgb(255, 214, 90);
    painter.line_segment([sa, sb], Stroke::new(2.0, color));
    for s in [sa, sb] {
        painter.circle(s, 4.0, Color32::BLACK, Stroke::new(2.0, color));
    }
    let (main, detail) = ruler_text(a, b);
    let mid = sa + (sb - sa) * 0.5 + egui::vec2(10.0, -10.0);
    label_box(painter, mid, &main, &detail, color);
}

fn label_box(painter: &egui::Painter, at: Pos2, main: &str, detail: &str, color: Color32) {
    let g1 = painter.layout_no_wrap(main.to_string(), FontId::monospace(14.0), color);
    let g2 = painter.layout_no_wrap(detail.to_string(), FontId::monospace(11.0), PALETTE.text);
    let w = g1.size().x.max(g2.size().x) + 12.0;
    let h = g1.size().y + g2.size().y + 8.0;
    let r = Rect::from_min_size(at, egui::vec2(w, h));
    painter.rect_filled(r, 4.0, Color32::from_black_alpha(190));
    let y2 = r.min.y + 4.0 + g1.size().y;
    painter.galley(r.min + egui::vec2(6.0, 4.0), g1, color);
    painter.galley(Pos2::new(r.min.x + 6.0, y2), g2, PALETTE.text);
}

// ------------------------------------------------------------------ dimensions

/// The three edges of a box that show its size, as (from, to, axis): the
/// ones meeting at the bottom corner nearest the eye, so the labels sit on
/// the side facing the camera.
pub fn dimension_edges(lo: Vec3, hi: Vec3, eye: Vec3) -> [(Vec3, Vec3, usize); 3] {
    let corner = Vec3::new(
        if (eye.x - lo.x).abs() < (eye.x - hi.x).abs() {
            lo.x
        } else {
            hi.x
        },
        lo.y,
        if (eye.z - lo.z).abs() < (eye.z - hi.z).abs() {
            lo.z
        } else {
            hi.z
        },
    );
    let other = |axis: usize| {
        let mut p = corner;
        p[axis] = if (corner[axis] - lo[axis]).abs() < 1e-6 {
            hi[axis]
        } else {
            lo[axis]
        };
        p
    };
    [
        (corner, other(0), 0),
        (corner, other(1), 1),
        (corner, other(2), 2),
    ]
}

/// Draws the selection's width/height/depth along its bounds.
pub fn draw_dimensions(
    painter: &egui::Painter,
    core: &EditorCore,
    ui: &UiState,
    cam: &CameraDesc,
    rect: Rect,
) {
    if !ui.view.dimensions || core.is_playing() || core.selection.is_empty() {
        return;
    }
    // While a move snaps to objects, its contact and gap readouts speak
    // instead (the two sets of labels would cover each other).
    if ui.drag.is_some()
        && ui
            .level
            .object_snap
            .as_ref()
            .is_some_and(|v| !v.snaps.is_empty() || !v.gaps.is_empty())
    {
        return;
    }
    let Some((lo, hi)) = ui.view_tools.selection_bounds else {
        return;
    };
    let size = Vec2::new(rect.width(), rect.height());
    let to_screen = |p: Vec3| {
        world_to_screen(cam, p, size).map(|s| Pos2::new(s.x + rect.min.x, s.y + rect.min.y))
    };
    let colors = [PALETTE.axis_x, PALETTE.axis_y, PALETTE.axis_z];
    let names = ["W", "H", "D"];
    let in_cm = dimension_unit_cm(hi - lo);
    // Labels sit just outside the box, away from its centre on screen,
    // never over each other or the gizmo's centre.
    let centre = to_screen((lo + hi) * 0.5);
    let mut wanted = Vec::new();
    let mut galleys = Vec::new();
    for (a, b, axis) in dimension_edges(lo, hi, cam.position) {
        let len = (b - a).abs()[axis];
        if len < 1e-3 {
            continue;
        }
        let (Some(sa), Some(sb)) = (to_screen(a), to_screen(b)) else {
            continue;
        };
        // Edges seen end-on have no room for a label.
        if sa.distance(sb) < 24.0 {
            continue;
        }
        let edge_mid = sa + (sb - sa) * 0.5;
        let out = centre
            .map(|c| (edge_mid - c).normalized())
            .filter(|v| v.is_finite())
            .unwrap_or(egui::Vec2::ZERO);
        let mid = edge_mid + out * 16.0;
        if !rect.contains(mid) {
            continue;
        }
        let text = format!("{} {}", names[axis], fmt_len(len, in_cm));
        let g = painter.layout_no_wrap(text, FontId::monospace(11.0), Color32::WHITE);
        wanted.push((mid, out, g.size() + egui::vec2(8.0, 4.0)));
        galleys.push((g, axis));
    }
    // The move gizmo's centre handle sits on the primary object's origin.
    let gizmo = core
        .selection
        .primary()
        .filter(|&id| core.active_world().contains(id))
        .and_then(|id| to_screen(core.active_world().global_transform(id).translation()))
        .map(|c| Rect::from_center_size(c, egui::vec2(28.0, 28.0)));
    let spots = place_labels(&wanted, gizmo.as_slice(), rect);
    for ((g, axis), spot) in galleys.into_iter().zip(spots) {
        let Some(r) = spot else {
            continue;
        };
        painter.rect_filled(r, 3.0, Color32::from_black_alpha(170));
        painter.rect_stroke(
            r,
            3.0,
            Stroke::new(1.0, colors[axis].gamma_multiply(0.8)),
            egui::StrokeKind::Inside,
        );
        painter.galley(r.min + egui::vec2(4.0, 2.0), g, Color32::WHITE);
    }
}

// ------------------------------------------------------------------ menus

/// The view picker in the scene view's toolbar: the current view's name;
/// the menu switches projection and axis views and lists saved views.
pub fn view_picker(a: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let ctx = a.ctx().clone();
    let name = core.editor_camera.view_name();
    let icon = if core.editor_camera.ortho {
        icons::SQUARE
    } else {
        icons::PERSPECTIVE
    };
    let quad = core.view_panes().quad;
    a.menu_button(format!("{icon}  {name}"), |m| {
        let cam = core.editor_camera;
        let mut item = |m: &mut Ui, cmd: ViewCmd, selected: bool| {
            let text = cmd.label();
            let shortcut = Command::View(cmd).shortcut_text(&ctx);
            let b = egui::Button::new(text)
                .selected(selected)
                .shortcut_text(shortcut);
            if m.add_enabled(cmd.enabled(core), b).clicked() {
                cmd.run(core, ui);
                m.close();
            }
        };
        item(m, ViewCmd::Perspective, !cam.ortho);
        for v in AxisView::ALL {
            item(m, ViewCmd::Axis(v), cam.ortho && cam.axis_view() == Some(v));
        }
        item(m, ViewCmd::ToggleOrtho, false);
        item(m, ViewCmd::QuadView, quad);
        m.separator();
        m.label(
            egui::RichText::new("Saved views")
                .small()
                .color(PALETTE.text_faint),
        );
        for n in 1..=BOOKMARK_SLOTS as u8 {
            let saved = core.viewport_state().bookmarks[usize::from(n) - 1];
            m.horizontal(|m| {
                let text = match saved {
                    Some(b) => format!(
                        "{n}  {}",
                        if b.ortho {
                            "orthographic"
                        } else {
                            "perspective"
                        }
                    ),
                    None => format!("{n}  (empty)"),
                };
                let go = m.add_enabled(
                    saved.is_some(),
                    egui::Button::new(text).min_size(egui::vec2(150.0, 0.0)),
                );
                let restore = Command::View(ViewCmd::RestoreView(n));
                if go
                    .on_hover_text(restore.tip(&ctx, restore.label()))
                    .clicked()
                {
                    ViewCmd::RestoreView(n).run(core, ui);
                    m.close();
                }
                let save = Command::View(ViewCmd::SaveView(n));
                if m.small_button("Save here")
                    .on_hover_text(save.tip(&ctx, save.label()))
                    .clicked()
                {
                    ViewCmd::SaveView(n).run(core, ui);
                }
            });
        }
    })
    .response
    .on_hover_text("View: perspective, orthographic axis views and saved views");
}

/// Grid and navigation rows of the scene view's View menu.
pub fn view_menu_rows(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    m.checkbox(&mut ui.view.dimensions, "Selection dimensions");
    m.horizontal(|m| {
        m.label("Grid height");
        let mut h = core.grid_height();
        let resp = m.add(
            egui::DragValue::new(&mut h)
                .speed(0.05)
                .range(
                    -crate::core::viewport::MAX_GRID_HEIGHT
                        ..=crate::core::viewport::MAX_GRID_HEIGHT,
                )
                .suffix(" m"),
        );
        // Dragging previews the height; it is saved once, on release.
        if resp.changed() {
            let r = if resp.dragged() {
                core.preview_grid_height(h)
            } else {
                core.set_grid_height(h)
            };
            ui.report(r, |_| String::new());
        }
        if resp.drag_stopped() || resp.lost_focus() {
            core.commit_viewport_state();
        }
        let keys =
            [ViewCmd::GridUp, ViewCmd::GridDown].map(|c| Command::View(c).shortcut_text(m.ctx()));
        resp.on_hover_text(if keys.iter().all(|k| !k.is_empty()) {
            format!("{} / {} move the grid by one snap step", keys[0], keys[1])
        } else {
            "Raise Grid / Lower Grid (command palette) move the grid by one snap step".into()
        });
        if m.small_button("To selection").clicked() {
            ViewCmd::GridToSelection.run(core, ui);
        }
    });
}

/// The mouse options of the View menu: orbit pivot and middle drag.
pub fn mouse_rows(m: &mut Ui, ui: &mut UiState) {
    m.label(
        egui::RichText::new("Mouse")
            .small()
            .color(PALETTE.text_faint),
    );
    if m.checkbox(&mut ui.prefs.orbit_selection, "Orbit around the selection")
        .changed()
    {
        ui.prefs_dirty = true;
    }
    m.horizontal(|m| {
        m.label("Middle drag");
        for s in [MiddleDrag::Pan, MiddleDrag::Orbit] {
            let short = match s {
                MiddleDrag::Pan => "Pan",
                MiddleDrag::Orbit => "Orbit",
            };
            if m.add(egui::Button::new(short).selected(ui.prefs.middle_drag == s))
                .on_hover_text(s.label())
                .clicked()
            {
                ui.prefs.middle_drag = s;
                ui.prefs_dirty = true;
            }
        }
    });
}

/// Fly speed in metres per second: 6 m/s at the default orbit distance
/// (14 m) times the user's multiplier, slower when the view is close to
/// what it looks at (framed on a crate: about 1 m/s) and faster far out,
/// three times faster with Shift.
pub fn fly_speed(multiplier: f32, distance: f32, shift: bool) -> f32 {
    let near = if distance.is_finite() {
        (distance / 14.0).clamp(0.15, 3.0)
    } else {
        1.0
    };
    6.0 * multiplier * near * if shift { 3.0 } else { 1.0 }
}

/// The hint for the orbit pivot while orbiting: a small cross.
pub fn draw_pivot(painter: &egui::Painter, ui: &UiState, cam: &CameraDesc, rect: Rect) {
    let Some(p) = ui.view_tools.orbit_pivot else {
        return;
    };
    let size = Vec2::new(rect.width(), rect.height());
    if let Some(s) = world_to_screen(cam, p, size) {
        let c = Pos2::new(s.x + rect.min.x, s.y + rect.min.y);
        let col = Color32::from_rgb(255, 214, 90);
        painter.circle_stroke(c, 6.0, Stroke::new(1.5, col));
        painter.line_segment(
            [c - egui::vec2(10.0, 0.0), c + egui::vec2(10.0, 0.0)],
            Stroke::new(1.0, col),
        );
        painter.line_segment(
            [c - egui::vec2(0.0, 10.0), c + egui::vec2(0.0, 10.0)],
            Stroke::new(1.0, col),
        );
    }
}

/// A badge text naming the orthographic view in its corner.
pub fn draw_view_name(painter: &egui::Painter, core: &EditorCore, rect: Rect, snap: Option<f32>) {
    if !core.editor_camera.ortho || core.is_playing() {
        return;
    }
    let text = format!(
        "{} · orthographic · grid {}",
        core.editor_camera.view_name(),
        fmt_m(view_grid_step(&core.editor_camera, snap))
    );
    let g = painter.layout_no_wrap(text, FontId::proportional(12.0), PALETTE.text);
    let r = Rect::from_min_size(
        Pos2::new(rect.min.x + 8.0, rect.min.y + 46.0),
        g.size() + egui::vec2(10.0, 4.0),
    );
    painter.rect_filled(r, 4.0, Color32::from_black_alpha(150));
    painter.galley(r.min + egui::vec2(5.0, 2.0), g, PALETTE.text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(f: impl FnOnce(&mut NavInput)) -> NavInput {
        let mut b = NavInput::default();
        f(&mut b);
        b
    }

    #[test]
    fn mouse_schemes_map_buttons_to_camera_actions() {
        let right = held(|b| b.secondary = true);
        assert_eq!(nav_mode(MiddleDrag::Pan, right, false), NavMode::Fly);
        assert_eq!(
            nav_mode(MiddleDrag::Pan, right, true),
            NavMode::Pan,
            "ortho pans"
        );
        let alt_left = held(|b| {
            b.alt = true;
            b.orbit = true;
            b.primary = true;
        });
        assert_eq!(nav_mode(MiddleDrag::Pan, alt_left, false), NavMode::Orbit);
        let alt_right = held(|b| {
            b.alt = true;
            b.orbit = true;
            b.secondary = true;
        });
        assert_eq!(nav_mode(MiddleDrag::Pan, alt_right, false), NavMode::Zoom);
        // Alt alone while another orbit modifier is chosen: a left drag
        // is no orbit (it is the gizmo's or the selection's).
        let alt_only_left = held(|b| {
            b.alt = true;
            b.primary = true;
        });
        assert_eq!(
            nav_mode(MiddleDrag::Pan, alt_only_left, false),
            NavMode::None
        );
        // Alt+middle orbits in both schemes (window managers rarely take it).
        let alt_mid = held(|b| {
            b.alt = true;
            b.middle = true;
        });
        assert_eq!(nav_mode(MiddleDrag::Pan, alt_mid, false), NavMode::Orbit);
        assert_eq!(nav_mode(MiddleDrag::Orbit, alt_mid, false), NavMode::Orbit);
        let mid = held(|b| b.middle = true);
        assert_eq!(nav_mode(MiddleDrag::Pan, mid, false), NavMode::Pan);
        // Blender scheme: works without Alt.
        assert_eq!(nav_mode(MiddleDrag::Orbit, mid, false), NavMode::Orbit);
        let shift_mid = held(|b| {
            b.middle = true;
            b.shift = true;
        });
        assert_eq!(nav_mode(MiddleDrag::Orbit, shift_mid, false), NavMode::Pan);
        // Unity scheme: Shift+middle orbits, so no binding needs Alt.
        assert_eq!(nav_mode(MiddleDrag::Pan, shift_mid, false), NavMode::Orbit);
        let ctrl_mid = held(|b| {
            b.middle = true;
            b.ctrl = true;
        });
        assert_eq!(nav_mode(MiddleDrag::Orbit, ctrl_mid, false), NavMode::Zoom);
        assert_eq!(nav_mode(MiddleDrag::Pan, ctrl_mid, false), NavMode::Zoom);
        let left = held(|b| b.primary = true);
        assert_eq!(nav_mode(MiddleDrag::Orbit, left, false), NavMode::None);
        assert_eq!(
            nav_mode(MiddleDrag::Pan, NavInput::default(), false),
            NavMode::None
        );
    }

    #[test]
    fn an_alt_press_on_a_handle_duplicates_instead_of_orbiting() {
        use crate::gizmo::{Axis, GizmoMode};
        let alt = Modifiers::ALT;
        let ctrl_alt = alt | Modifiers::COMMAND;
        let on = Some(Axis::X);
        let a = OrbitModifier::Alt;
        assert_eq!(
            alt_duplicate_press(true, alt, a, GizmoMode::Translate, on),
            on
        );
        assert_eq!(alt_duplicate_press(true, alt, a, GizmoMode::Rotate, on), on);
        assert_eq!(alt_duplicate_press(true, alt, a, GizmoMode::Scale, on), on);
        // Off a handle, without Alt, with Ctrl+Alt, in the resize tool or
        // without a press: the camera's (or nothing).
        assert_eq!(
            alt_duplicate_press(true, alt, a, GizmoMode::Translate, None),
            None
        );
        assert_eq!(
            alt_duplicate_press(true, Modifiers::NONE, a, GizmoMode::Translate, on),
            None
        );
        assert_eq!(
            alt_duplicate_press(true, ctrl_alt, a, GizmoMode::Translate, on),
            None
        );
        assert_eq!(
            alt_duplicate_press(true, alt, a, GizmoMode::Resize, on),
            None
        );
        assert_eq!(
            alt_duplicate_press(false, alt, a, GizmoMode::Translate, on),
            None
        );
        // Where the window manager takes Alt+drag the gesture is Ctrl+Alt,
        // like orbiting, and a plain Alt press does nothing here.
        let ca = OrbitModifier::Auto.resolve(true);
        assert_eq!(
            alt_duplicate_press(true, ctrl_alt, ca, GizmoMode::Translate, on),
            on
        );
        assert_eq!(
            alt_duplicate_press(true, alt, ca, GizmoMode::Translate, on),
            None
        );
    }

    #[test]
    fn the_orbit_modifier_is_matched_exactly() {
        let m = |alt, command, shift| Modifiers {
            alt,
            command,
            ctrl: command,
            shift,
            ..Default::default()
        };
        assert!(OrbitModifier::Alt.held(m(true, false, false)));
        assert!(!OrbitModifier::Alt.held(m(true, true, false)));
        assert!(!OrbitModifier::Alt.held(m(false, false, false)));
        assert!(OrbitModifier::CtrlAlt.held(m(true, true, false)));
        assert!(!OrbitModifier::CtrlAlt.held(m(true, false, false)));
        assert!(OrbitModifier::ShiftAlt.held(m(true, false, true)));
        assert!(!OrbitModifier::ShiftAlt.held(m(false, false, true)));
        for o in OrbitModifier::ALL {
            assert!(o.hint().starts_with(o.effective().label()), "{o:?}");
        }
    }

    #[test]
    fn automatic_orbit_avoids_a_window_manager_that_takes_alt() {
        let auto = OrbitModifier::default();
        assert_eq!(auto, OrbitModifier::Auto);
        assert_eq!(auto.resolve(false), OrbitModifier::Alt);
        assert_eq!(auto.resolve(true), OrbitModifier::CtrlAlt);
        assert_eq!(OrbitModifier::Alt.resolve(true), OrbitModifier::Alt);
        assert_eq!(
            OrbitModifier::ShiftAlt.resolve(true),
            OrbitModifier::ShiftAlt
        );
        // Preferences saved with the old default mean "automatic"; an
        // explicit Alt keeps its own name.
        let old: OrbitModifier = serde_json::from_str("\"Alt\"").unwrap();
        assert_eq!(old, OrbitModifier::Auto);
        let alt = serde_json::to_string(&OrbitModifier::Alt).unwrap();
        assert_eq!(
            serde_json::from_str::<OrbitModifier>(&alt).unwrap(),
            OrbitModifier::Alt
        );
        // An old preferences file reads back without a "replaced" warning.
        let (prefs, problems) = crate::gui::parse_prefs(r#"{"orbit_modifier":"Alt"}"#);
        assert_eq!(prefs.orbit_modifier, OrbitModifier::Auto);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            crate::gui::state::Prefs::default().orbit_modifier,
            OrbitModifier::Auto,
            "a fresh install avoids the window manager's Alt+drag"
        );
    }

    #[test]
    fn orbit_pivot_prefers_a_visible_selection() {
        let cam = EditorCamera::default();
        let vp = Vec2::new(800.0, 600.0);
        let near = Some((Vec3::new(1.0, 0.0, 1.0), Vec3::new(2.0, 1.0, 2.0)));
        assert_eq!(orbit_pivot(&cam, near, true, vp), Vec3::new(1.5, 0.5, 1.5));
        assert_eq!(orbit_pivot(&cam, near, false, vp), cam.focus);
        assert_eq!(orbit_pivot(&cam, None, true, vp), cam.focus);
        // Off screen or behind the camera: the focus.
        let far = Some((Vec3::splat(400.0), Vec3::splat(401.0)));
        assert_eq!(orbit_pivot(&cam, far, true, vp), cam.focus);
        let behind = cam.eye() - cam.forward() * 5.0;
        assert_eq!(
            orbit_pivot(&cam, Some((behind, behind)), true, vp),
            cam.focus
        );
    }

    #[test]
    fn grid_follows_zoom_snap_and_view() {
        assert_eq!(grid_step(14.0, None), 1.0);
        assert_eq!(grid_step(150.0, None), 10.0);
        assert_eq!(grid_step(2.0, None), 0.1);
        // The snap step shows when it is not far denser than the zoom grid.
        assert_eq!(grid_step(14.0, Some(0.5)), 0.5);
        assert_eq!(grid_step(14.0, Some(0.01)), 1.0);
        assert_eq!(grid_step(f32::NAN, Some(f32::NAN)), 1.0);
        // Orthographic views coarsen sooner: lines stay readable.
        let mut cam = EditorCamera {
            distance: 60.0,
            ..EditorCamera::default()
        };
        assert_eq!(view_grid_step(&cam, None), 1.0);
        cam.set_axis_view(AxisView::Top, true);
        assert_eq!(view_grid_step(&cam, None), 10.0);
        for d in [0.5, 3.0, 17.0, 60.0, 333.0, 4000.0] {
            cam.distance = d;
            let lines = cam.ortho_half_height() * 2.0 / view_grid_step(&cam, None);
            assert!(lines <= 50.0, "{d}: {lines} lines");
        }
        let mut cam = EditorCamera::default();
        assert_eq!(grid_plane(&cam, 2.0), (1, 2.0));
        cam.set_axis_view(AxisView::Top, true);
        assert_eq!(grid_plane(&cam, 2.0), (1, 2.0));
        cam.set_axis_view(AxisView::Front, true);
        let (axis, off) = grid_plane(&cam, 2.0);
        assert_eq!(axis, 2);
        assert!(off < cam.focus.z - 100.0, "behind the scene: {off}");
        let depth = (off - cam.eye().z) * cam.forward().z;
        assert!(depth < cam.far() * 0.9, "inside the far plane: {depth}");
        cam.set_axis_view(AxisView::Left, true);
        let (axis, off) = grid_plane(&cam, 0.0);
        assert_eq!(axis, 0);
        assert!(
            off > 100.0,
            "looking along +X, the grid is far on +X: {off}"
        );
        // Lines lie in the chosen plane.
        let mut lines = Vec::new();
        grid_lines(&mut lines, &cam, 0.0, None);
        assert!(!lines.is_empty());
        assert!(
            lines
                .iter()
                .all(|l| (l.a.x - off).abs() < 1e-3 && (l.b.x - off).abs() < 1e-3)
        );
        let mut floor = Vec::new();
        grid_lines(&mut floor, &EditorCamera::default(), 1.5, Some(0.5));
        assert!(floor.iter().all(|l| l.a.y == 1.5 && l.b.y == 1.5));
    }

    #[test]
    fn grid_height_steps_land_on_the_snap_grid() {
        assert_eq!(grid_step_height(0.0, 0.5, 1.0), 0.5);
        assert_eq!(grid_step_height(0.5, 0.5, -1.0), 0.0);
        assert_eq!(grid_step_height(0.3, 0.5, 1.0), 0.5);
        assert_eq!(grid_step_height(0.3, 0.5, -1.0), 0.0);
        assert_eq!(grid_step_height(0.0, f32::NAN, 1.0), 1.0);
        assert_eq!(
            grid_step_height(1.0e9, 1.0, 1.0),
            crate::core::viewport::MAX_GRID_HEIGHT
        );
    }

    #[test]
    fn labels_and_dimension_edges() {
        assert_eq!(fmt_m(2.5), "2.50 m");
        assert_eq!(fmt_m(0.25), "25.0 cm");
        assert_eq!(fmt_m(0.0), "0.00 m");
        // One unit for a set of labels: metres unless every side is small.
        assert!(!dimension_unit_cm(Vec3::new(2.17, 0.25, 1.0)));
        assert!(dimension_unit_cm(Vec3::new(0.5, 0.25, 0.1)));
        assert_eq!(fmt_len(0.25, false), "0.25 m");
        assert_eq!(fmt_len(0.25, true), "25.0 cm");
        // Overlapping labels are pushed apart, never drawn over each other.
        let bounds = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let size = egui::vec2(60.0, 16.0);
        let spots = place_labels(
            &[
                (Pos2::new(100.0, 100.0), egui::vec2(0.0, 1.0), size),
                (Pos2::new(110.0, 104.0), egui::vec2(1.0, 0.0), size),
                (Pos2::new(5.0, 5.0), egui::vec2(-1.0, 0.0), size),
            ],
            &[Rect::from_center_size(
                Pos2::new(200.0, 200.0),
                egui::vec2(28.0, 28.0),
            )],
            bounds,
        );
        let a = spots[0].unwrap();
        let b = spots[1].unwrap();
        assert!(!a.intersects(b), "{a:?} {b:?}");
        assert_eq!(a.center(), Pos2::new(100.0, 100.0), "the first stays put");
        assert!(spots[2].is_none_or(|r| bounds.contains_rect(r)));
        let (main, detail) = ruler_text(Vec3::ZERO, Vec3::new(3.0, 0.0, 4.0));
        assert_eq!(main, "5.00 m");
        assert!(detail.contains("Δz 4.00") && detail.contains("horizontal 5.00"));
        let lo = Vec3::new(0.0, 0.0, 0.0);
        let hi = Vec3::new(4.0, 2.0, 1.0);
        let edges = dimension_edges(lo, hi, Vec3::new(10.0, 5.0, 10.0));
        for (a, b, axis) in edges {
            assert_eq!(a, Vec3::new(4.0, 0.0, 1.0), "corner nearest the eye");
            assert!(((b - a)[axis]).abs() == (hi - lo)[axis]);
        }
    }

    #[test]
    fn view_commands_have_unique_labels_and_shortcuts() {
        let mut all = vec![
            ViewCmd::Perspective,
            ViewCmd::ToggleOrtho,
            ViewCmd::Ruler,
            ViewCmd::Palette,
            ViewCmd::PlaceActive,
            ViewCmd::Dimensions,
            ViewCmd::GridUp,
            ViewCmd::GridDown,
            ViewCmd::GridToSelection,
            ViewCmd::PlaceRotate,
            ViewCmd::QuadView,
            ViewCmd::ShowBakedGi,
            ViewCmd::ShowScreenSpaceGi,
        ];
        all.extend(AxisView::ALL.map(ViewCmd::Axis));
        for n in 1..=9 {
            all.push(ViewCmd::SaveView(n));
            all.push(ViewCmd::RestoreView(n));
        }
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a.label(), b.label());
                if let (Some(x), Some(y)) = (a.shortcut(), b.shortcut()) {
                    assert_ne!(x, y, "{a:?} and {b:?}");
                }
            }
        }
        assert_eq!(ViewCmd::SaveView(3).label(), "Save Camera View 3");
        // Out-of-range slots never panic.
        let _ = ViewCmd::RestoreView(0).label();
        let _ = ViewCmd::RestoreView(42).shortcut();
    }

    #[test]
    fn commands_drive_the_camera_and_bookmarks() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        ViewCmd::Axis(AxisView::Top).run(&mut core, &mut ui);
        assert_eq!(core.editor_camera.view_name(), "Top");
        assert!(!ViewCmd::RestoreView(4).enabled(&core));
        ViewCmd::SaveView(4).run(&mut core, &mut ui);
        assert!(ViewCmd::RestoreView(4).enabled(&core));
        ViewCmd::Perspective.run(&mut core, &mut ui);
        assert!(!core.editor_camera.ortho);
        ViewCmd::RestoreView(4).run(&mut core, &mut ui);
        assert_eq!(core.editor_camera.view_name(), "Top");
        ViewCmd::ToggleOrtho.run(&mut core, &mut ui);
        assert!(!core.editor_camera.ortho);
        ui.prefs.snap_translate = 0.25;
        ViewCmd::GridUp.run(&mut core, &mut ui);
        ViewCmd::GridUp.run(&mut core, &mut ui);
        assert_eq!(core.grid_height(), 0.5);
        ViewCmd::GridDown.run(&mut core, &mut ui);
        assert_eq!(core.grid_height(), 0.25);
        ViewCmd::Ruler.run(&mut core, &mut ui);
        assert!(ui.view_tools.ruler_on);
        ViewCmd::Ruler.run(&mut core, &mut ui);
        assert!(!ui.view_tools.ruler_on);
        let dims = ui.view.dimensions;
        ViewCmd::Dimensions.run(&mut core, &mut ui);
        assert_ne!(ui.view.dimensions, dims);
    }

    #[test]
    fn new_objects_land_on_the_snap_grid_and_ramps_rise_away() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.new_scene("scenes/empty.scene.ron", "Empty").unwrap();
        let mut ui = UiState::default();
        ui.prefs.snap_translate = 0.5;
        // Look at an off-grid point from an odd angle.
        core.editor_camera.focus = Vec3::new(1.23, 0.0, -0.77);
        core.editor_camera.set_view(0.4, 0.6);
        for preset in [
            "Cube",
            "Ramp",
            "Stairs",
            "Wall",
            "Point Light",
            "Spot Light",
        ] {
            super::super::commands::create_preset(&mut core, &mut ui, preset, None);
            let id = core.selection.primary().unwrap();
            assert!(!core.off_grid(id, 0.5), "{preset} is off the grid");
        }
        // Stairs rise away from the camera (turned in quarter turns), from
        // whatever angle the view looks.
        let stairs = core
            .active_world()
            .entities()
            .into_iter()
            .find(|e| core.active_world().name(*e) == "Stairs")
            .unwrap();
        let rot = core.world.global_transform(stairs).to_transform().rotation;
        let yaw = super::super::commands::facing_yaw(&core.editor_camera);
        assert!(
            rot.abs_diff_eq(glam::Quat::from_rotation_y(yaw), 1e-5),
            "{rot}"
        );
        let fwd = core.editor_camera.forward();
        assert!((rot * Vec3::Z).dot(Vec3::new(fwd.x, 0.0, fwd.z)) > 0.0);
        // A spot light shines down onto what the middle of the view shows
        // (the objects made above), from the camera's side.
        let spot = core.selection.primary().unwrap();
        let t = core.world.global_transform(spot).to_transform();
        let (eye, fwd) = (core.editor_camera.eye(), core.editor_camera.forward());
        let target = core.placement_point(eye, fwd, None, &[spot]).unwrap().point;
        let towards = (target - t.translation).normalize();
        assert!(
            (t.rotation * Vec3::NEG_Z).abs_diff_eq(towards, 1e-4),
            "{towards}"
        );
        assert!(towards.y < -0.5, "{towards}");
        // New objects stand on a raised grid.
        core.set_grid_height(2.0).unwrap();
        super::super::commands::create_preset(&mut core, &mut ui, "Cube", None);
        let cube = core.selection.primary().unwrap();
        let y = core.world.global_transform(cube).translation().y;
        assert!((y - 2.5).abs() < 1e-4, "{y}");
    }

    #[test]
    fn selection_changes_reveal_and_raise_the_inspector() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let group = core.create_entity("Group", None, None).unwrap();
        let child = core.create_entity("Child", Some(group), None).unwrap();
        ui.hierarchy.collapsed.insert(group);
        // Scene Settings on top of the Inspector's leaf.
        ui.focus_tab(Tab::World);
        ui.apply_tab_requests();
        assert!(inspector_hidden_by_settings(&ui.dock));
        core.selection.set(Some(child));
        sync_selection(&core, &mut ui);
        assert!(
            !ui.hierarchy.collapsed.contains(&group),
            "expanded to reveal"
        );
        ui.apply_tab_requests();
        assert!(!inspector_hidden_by_settings(&ui.dock), "inspector raised");
        // Nothing changes while the selection stays.
        ui.focus_tab(Tab::World);
        ui.apply_tab_requests();
        sync_selection(&core, &mut ui);
        ui.apply_tab_requests();
        assert!(inspector_hidden_by_settings(&ui.dock));
    }

    #[test]
    fn escape_ends_the_ruler_and_placement_but_keeps_the_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let cam = core.editor_camera.desc();
        let escape = || egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        };
        let ctx = egui::Context::default();
        for tool in ["ruler", "palette"] {
            match tool {
                "ruler" => ui.view_tools.ruler_on = true,
                _ => {
                    ui.view_tools.placing =
                        Some(super::super::place_palette::PaletteItem::Preset("Cube"))
                }
            }
            let mut left_over = true;
            let mut out = ctx.run_ui(escape(), |root| {
                let r =
                    root.allocate_response(egui::vec2(200.0, 200.0), egui::Sense::click_and_drag());
                let local = |p: Pos2| Vec2::new(p.x, p.y);
                let viewport = Vec2::new(200.0, 200.0);
                assert!(cancel_tools(root.ctx(), &mut ui), "{tool}");
                // The tool's own input sees no Escape any more.
                if tool == "ruler" {
                    ruler_input(
                        &mut core, &mut ui, &r, &cam, viewport, local, None, false, None,
                    );
                } else {
                    super::super::place_palette::input(
                        &mut core, &mut ui, &r, &cam, viewport, local,
                    );
                }
                // What the global Deselect shortcut would see afterwards.
                left_over = root.input(|i| i.key_pressed(Key::Escape));
            });
            out.textures_delta.clear();
            assert!(!left_over, "{tool} consumes Escape");
        }
        assert!(!ui.view_tools.ruler_on && ui.view_tools.ruler.is_none());
        assert!(ui.view_tools.placing.is_none());
    }

    #[test]
    fn selection_bounds_are_cached_until_something_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let t = Some(ember_runtime::core::Transform::default());
        let a = core.create_entity("A", None, t).unwrap();
        let b = core.create_entity("B", None, t).unwrap();
        core.selection.set(Some(a));
        let key = selection_key(&core);
        assert_eq!(selection_key(&core), key, "stable while nothing changes");
        let mut cache = BoundsCache::default();
        let mut runs = 0;
        for _ in 0..3 {
            cache.get(key, || {
                runs += 1;
                Some((Vec3::ZERO, Vec3::ONE))
            });
        }
        assert_eq!(runs, 1, "computed once per key");
        // Moving the selection, changing it, or any edit changes the key.
        if let Some(mut t) = core.world.get_mut::<ember_runtime::core::Transform>(a) {
            t.translation.x = 2.0;
        }
        let moved = selection_key(&core);
        assert_ne!(moved, key);
        core.selection.set(Some(b));
        assert_ne!(selection_key(&core), moved);
        let before = selection_key(&core);
        core.create_entity("C", None, None).unwrap();
        assert_ne!(selection_key(&core), before);
        cache.get(selection_key(&core), || {
            runs += 1;
            None
        });
        assert_eq!(runs, 2);
    }

    #[test]
    fn a_right_click_ends_the_ruler() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        ui.view_tools.ruler_on = true;
        ui.view_tools.ruler = Some((Vec3::ZERO, Vec3::X));
        let cam = core.editor_camera.desc();
        let at = Pos2::new(50.0, 50.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        for events in [
            vec![egui::Event::PointerMoved(at)],
            vec![button(true)],
            vec![button(false)],
        ] {
            let raw = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |root| {
                let r =
                    root.allocate_response(egui::vec2(200.0, 200.0), egui::Sense::click_and_drag());
                let local = |p: Pos2| Vec2::new(p.x, p.y);
                let viewport = Vec2::new(200.0, 200.0);
                ruler_input(
                    &mut core, &mut ui, &r, &cam, viewport, local, None, false, None,
                );
            });
            out.textures_delta.clear();
        }
        assert!(!ui.view_tools.ruler_on && ui.view_tools.ruler.is_none());
    }
}
