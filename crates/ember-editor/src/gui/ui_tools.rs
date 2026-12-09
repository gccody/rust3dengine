//! Game UI tools of the editor GUI: rect handles in the scene view, the anchor preset grid,
//! the UI Rect inspector, picking UI elements by clicking them, and the titles and icons of
//! the UI components.
//!
//! The scene view lays the UI out exactly as the game will at the view's size, with
//! world-space canvases projected by the *editor* camera, so the outlines and handles sit on
//! what the edit-mode preview draws (see `gui::mod`, which renders the preview with the same
//! parameters through [`ViewMap`]). Laying out a large UI is not free, so it happens about
//! once per frame: the preview stores the layout it drew as a [`ViewLayout`], and the next
//! frame's handles, picking and UI Rect inspector reuse it while it still matches the view
//! (the scene view lays out again only when the preview is off and a UI element is
//! selected, or when the camera moved a world-space canvas).
//!
//! Handles live in the element's *parent space* ([`EditSpace`]): the space its `ui_rect` is
//! stored in, before its own rotation and scale. Its corners are projected through the
//! parent's transform and the canvas (rotated parents, tilted world-space canvases) to draw
//! and hit-test the handles on screen, and the pointer is mapped back into that space while
//! dragging, so a drag moves and resizes along the element's axes exactly as stored. Each
//! drag step computes the element's new `ui_rect` with [`EditorCore::ui_rect_for_local`]
//! (the solver behind the `ui.set_rect` RPC method), applies it live, and records the whole
//! drag as one undo step. Everything that can be decided without egui (handle hit testing, drag arithmetic,
//! snapping, preset matching, picking, the drag's undo step) is a plain function with unit
//! tests.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Ui};
use ember_runtime::core::glam::{Affine2, Vec2};
use ember_runtime::core::scene::EntityRecord;
use ember_runtime::core::ui::{
    UiButton, UiCanvas, UiImage, UiLayout, UiRect, UiScrollView, UiSlider, UiText, UiTextField,
    UiToggle,
};
use ember_runtime::core::{EntityId, World};
use ember_runtime::renderer::CameraDesc;
use ember_runtime::ui::layout::{AnchorPreset, CanvasMap, ComputedLayout, Rect2, UiNode};

use super::commands::Command;
use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::{EditorCore, UiSnap};

/// A part of a selected element's rect that can be dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// Inside the rect: moves it.
    Move,
    /// Left edge.
    Left,
    /// Right edge.
    Right,
    /// Top edge.
    Top,
    /// Bottom edge.
    Bottom,
    /// Top-left corner.
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom-right corner.
    BottomRight,
}

impl Handle {
    /// Which edges the handle drags: `[left, top, right, bottom]`.
    pub fn edges(self) -> [bool; 4] {
        match self {
            Handle::Move => [true; 4],
            Handle::Left => [true, false, false, false],
            Handle::Top => [false, true, false, false],
            Handle::Right => [false, false, true, false],
            Handle::Bottom => [false, false, false, true],
            Handle::TopLeft => [true, true, false, false],
            Handle::TopRight => [false, true, true, false],
            Handle::BottomLeft => [true, false, false, true],
            Handle::BottomRight => [false, false, true, true],
        }
    }

    /// Is this a corner handle?
    pub fn is_corner(self) -> bool {
        matches!(
            self,
            Handle::TopLeft | Handle::TopRight | Handle::BottomLeft | Handle::BottomRight
        )
    }

    /// The mouse cursor shown over the handle.
    pub fn cursor(self) -> egui::CursorIcon {
        use egui::CursorIcon as C;
        match self {
            Handle::Move => C::Move,
            Handle::Left | Handle::Right => C::ResizeHorizontal,
            Handle::Top | Handle::Bottom => C::ResizeVertical,
            Handle::TopLeft | Handle::BottomRight => C::ResizeNwSe,
            Handle::TopRight | Handle::BottomLeft => C::ResizeNeSw,
        }
    }

    /// Undo label of a drag with this handle.
    pub fn label(self) -> &'static str {
        if self == Handle::Move {
            "Move UI element"
        } else {
            "Resize UI element"
        }
    }
}

/// The eight resize handles and their positions on `r`.
pub fn handle_points(r: Rect2) -> [(Handle, Vec2); 8] {
    let c = r.center();
    [
        (Handle::TopLeft, r.min),
        (Handle::Top, Vec2::new(c.x, r.min.y)),
        (Handle::TopRight, Vec2::new(r.max.x, r.min.y)),
        (Handle::Right, Vec2::new(r.max.x, c.y)),
        (Handle::BottomRight, r.max),
        (Handle::Bottom, Vec2::new(c.x, r.max.y)),
        (Handle::BottomLeft, Vec2::new(r.min.x, r.max.y)),
        (Handle::Left, Vec2::new(r.min.x, c.y)),
    ]
}

/// The corners of `r` in [`Quad`] order.
pub fn rect_quad(r: Rect2) -> Quad {
    [
        r.min,
        Vec2::new(r.max.x, r.min.y),
        r.max,
        Vec2::new(r.min.x, r.max.y),
    ]
}

/// A rect as seen on screen: its top-left, top-right, bottom-right and bottom-left corners
/// (any parallelogram or perspective quad once projected).
pub type Quad = [Vec2; 4];

/// Distance from `p` to the segment `a`–`b`.
fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let t = if ab.length_squared() > 1e-12 {
        ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p - (a + ab * t)).length()
}

/// Is `p` inside the convex quad `q` (either winding)?
fn quad_contains(q: &Quad, p: Vec2) -> bool {
    let mut pos = false;
    let mut neg = false;
    for k in 0..4 {
        let (a, b) = (q[k], q[(k + 1) % 4]);
        let c = (b - a).perp_dot(p - a);
        pos |= c > 0.0;
        neg |= c < 0.0;
    }
    !(pos && neg)
}

/// The handle of the rect drawn as quad `q` (screen space) under point `p`, within `grab` of
/// a corner or an edge. Corners win over edges, edges over the inside; on a rect too small
/// to grab its edges apart, the inside wins so it can still be moved.
pub fn handle_hit(q: Quad, p: Vec2, grab: f32) -> Option<Handle> {
    if !(p.is_finite() && q.iter().all(|c| c.is_finite())) {
        return None;
    }
    let [tl, tr, br, bl] = q;
    let short = (tr - tl)
        .length()
        .min((br - tr).length())
        .min((bl - br).length())
        .min((tl - bl).length());
    let inside = quad_contains(&q, p);
    if short < grab * 3.0 && inside {
        return Some(Handle::Move);
    }
    for (h, c) in [
        (Handle::TopLeft, tl),
        (Handle::TopRight, tr),
        (Handle::BottomRight, br),
        (Handle::BottomLeft, bl),
    ] {
        if (p - c).abs().max_element() <= grab {
            return Some(h);
        }
    }
    for (h, a, b) in [
        (Handle::Left, bl, tl),
        (Handle::Right, tr, br),
        (Handle::Top, tl, tr),
        (Handle::Bottom, br, bl),
    ] {
        if segment_distance(p, a, b) <= grab {
            return Some(h);
        }
    }
    inside.then_some(Handle::Move)
}

/// Options of a handle drag (modifier keys).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DragMods {
    /// Resize about the centre (the opposite edges move the other way; Alt).
    pub symmetric: bool,
    /// Corner drags keep the aspect ratio (Shift).
    pub keep_aspect: bool,
}

/// The rect after dragging `h` of `start` by `delta`. The rect never turns inside out: an
/// edge dragged past its opposite stops there (zero size).
pub fn drag_rect(start: Rect2, h: Handle, delta: Vec2, mods: DragMods) -> Rect2 {
    if !delta.is_finite() {
        return start;
    }
    if h == Handle::Move {
        return start.translate(delta);
    }
    let [l, t, r, b] = h.edges();
    let mut d = delta;
    if mods.keep_aspect && h.is_corner() {
        let size = start.size();
        if size.x > 1e-3 && size.y > 1e-3 {
            // Grow along the diagonal: the larger relative change wins.
            let sx = if r { d.x } else { -d.x } / size.x;
            let sy = if b { d.y } else { -d.y } / size.y;
            let s = if sx.abs() > sy.abs() { sx } else { sy };
            d = Vec2::new(
                if r { s * size.x } else { -s * size.x },
                if b { s * size.y } else { -s * size.y },
            );
        }
    }
    let mut min = start.min;
    let mut max = start.max;
    let mirror = mods.symmetric;
    if l {
        min.x += d.x;
        if mirror {
            max.x -= d.x;
        }
    }
    if r {
        max.x += d.x;
        if mirror {
            min.x -= d.x;
        }
    }
    if t {
        min.y += d.y;
        if mirror {
            max.y -= d.y;
        }
    }
    if b {
        max.y += d.y;
        if mirror {
            min.y -= d.y;
        }
    }
    // Clamp instead of flipping, keeping the edge that was not dragged in place.
    let c = start.center();
    for axis in 0..2 {
        if min[axis] > max[axis] {
            let dragged_min = if axis == 0 { l } else { t };
            let dragged_max = if axis == 0 { r } else { b };
            let v = if mirror {
                c[axis]
            } else if dragged_min && !dragged_max {
                max[axis]
            } else {
                min[axis]
            };
            min[axis] = v;
            max[axis] = v;
        }
    }
    Rect2 { min, max }
}

/// How a drag with handle `h` rounds to `step` canvas units: a move rounds the position and
/// keeps the size, a resize rounds the edges that move (both edges of an axis in a symmetric
/// resize), so nothing the user did not drag changes.
pub fn drag_snap(h: Handle, mods: DragMods, step: f32) -> UiSnap {
    if h == Handle::Move {
        return UiSnap::Move(step);
    }
    let [mut l, mut t, mut r, mut b] = h.edges();
    if mods.symmetric {
        (l, r) = (l || r, l || r);
        (t, b) = (t || b, t || b);
    }
    UiSnap::Edges(step, [l, t, r, b])
}

/// The anchor preset `rect` currently uses, if its anchors match one exactly.
pub fn preset_of(rect: &UiRect) -> Option<AnchorPreset> {
    AnchorPreset::ALL
        .into_iter()
        .find(|p| p.anchors() == (rect.anchor_min, rect.anchor_max))
}

/// Human-readable preset name ("Top left", "Stretch all").
pub fn preset_label(p: AnchorPreset) -> String {
    super::reflect::pretty(p.name())
}

/// The space a UI element's rect is edited in: its parent's space (where its `ui_rect` is
/// stored, before its own rotation and scale), mapped to the screen through the parent's
/// transform and the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditSpace {
    parent: Affine2,
    inverse: Affine2,
    map: CanvasMap,
}

impl EditSpace {
    /// The edit space of node `i` of `l`; `None` when its parent is scaled to nothing.
    pub fn of(l: &ComputedLayout, i: usize) -> Option<Self> {
        let n = l.nodes.get(i)?;
        let parent = n.parent.map_or(Affine2::IDENTITY, |p| l.nodes[p].xform);
        if !parent.matrix2.determinant().is_finite() || parent.matrix2.determinant().abs() <= 1e-9 {
            return None;
        }
        Some(Self {
            parent,
            inverse: parent.inverse(),
            map: l.canvases.get(n.canvas)?.map,
        })
    }

    /// Screen pixel of a parent-space point (`None` behind a world-space canvas' camera).
    pub fn to_screen(&self, p: Vec2) -> Option<Vec2> {
        self.map.to_screen(self.parent.transform_point2(p))
    }

    /// Parent-space point under a screen pixel (`None` when the view ray misses the canvas).
    pub fn to_local(&self, s: Vec2) -> Option<Vec2> {
        self.map
            .from_screen(s)
            .map(|c| self.inverse.transform_point2(c))
    }

    /// The screen quad of a parent-space rect.
    pub fn quad(&self, r: Rect2) -> Option<Quad> {
        let [a, b, c, d] = rect_quad(r);
        Some([
            self.to_screen(a)?,
            self.to_screen(b)?,
            self.to_screen(c)?,
            self.to_screen(d)?,
        ])
    }
}

/// What handles edit for one element: its rect in its [`EditSpace`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditFrame {
    /// The element's rect before its own rotation and scale, in its parent's space.
    pub rect: Rect2,
    /// Its mapping to the screen.
    pub space: EditSpace,
}

/// The edit frame of node `i`, or `None` when its rect cannot be handled on screen: a parent
/// scaled to nothing, a corner behind the camera, or a canvas seen edge-on (a sliver of a
/// pixel, where no drag could be mapped back reliably).
pub fn edit_frame(l: &ComputedLayout, i: usize) -> Option<EditFrame> {
    let n = l.nodes.get(i)?;
    let space = EditSpace::of(l, i)?;
    let q = space.quad(n.rect)?;
    // Twice the projected area, from the two triangles.
    let area = (q[1] - q[0]).perp_dot(q[2] - q[0]) + (q[2] - q[0]).perp_dot(q[3] - q[0]);
    let size = n.rect.size();
    (area.abs() >= 1.0 || size.x * size.y < 1e-6).then_some(EditFrame {
        rect: n.rect,
        space,
    })
}

/// Maps between the scene view (egui points) and the UI layout's screen space (the game's
/// logical pixels at the view's size), the same mapping the preview is rendered with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewMap {
    /// Top-left corner of the view in points.
    pub origin: Pos2,
    /// Points per layout pixel.
    pub points_per_px: f32,
    /// Layout screen size (logical pixels).
    pub screen: Vec2,
    /// Display scale factor the layout uses.
    pub dpi: f32,
}

impl ViewMap {
    /// The mapping for a view occupying `rect` (points), rendered at `pixels` physical
    /// pixels on a display with scale factor `game_scale`.
    pub fn new(rect: Rect, pixels: (u32, u32), game_scale: f32) -> Self {
        let scale = if game_scale.is_finite() {
            game_scale.max(0.25)
        } else {
            1.0
        };
        let screen = (Vec2::new(pixels.0 as f32, pixels.1 as f32) / scale).max(Vec2::ONE);
        let points_per_px = if rect.width() > 0.0 {
            rect.width() / screen.x
        } else {
            1.0
        };
        Self {
            origin: rect.min,
            points_per_px,
            screen,
            dpi: scale,
        }
    }

    /// Layout pixel → view point.
    pub fn to_points(&self, p: Vec2) -> Pos2 {
        Pos2::new(
            self.origin.x + p.x * self.points_per_px,
            self.origin.y + p.y * self.points_per_px,
        )
    }

    /// View point → layout pixel.
    pub fn to_px(&self, p: Pos2) -> Vec2 {
        Vec2::new(p.x - self.origin.x, p.y - self.origin.y) / self.points_per_px.max(1e-6)
    }

    /// A layout rect as a view rect.
    pub fn rect_to_points(&self, r: Rect2) -> Rect {
        Rect::from_min_max(self.to_points(r.min), self.to_points(r.max))
    }
}

/// An active handle drag. Rects and points are in the element's [`EditSpace`].
#[derive(Clone, Debug, PartialEq)]
pub struct RectDrag {
    /// The element.
    pub entity: EntityId,
    /// The dragged handle.
    pub handle: Handle,
    /// The element's rect when the drag started.
    pub start_rect: Rect2,
    /// Pointer position when the drag started.
    pub start_pointer: Vec2,
    /// The rect as stored at the last update (drawn instead of the stale layout).
    pub current: Rect2,
    /// Did this drag open the pending undo step? Only then does it close it.
    pub owns_edit: bool,
}

/// A layout of the game UI for the scene view, kept for reuse within about a frame.
#[derive(Debug)]
pub struct ViewLayout {
    /// The layout.
    pub layout: ComputedLayout,
    /// The view it was computed for.
    pub map: ViewMap,
    /// The camera world-space canvases were projected with.
    pub camera: CameraDesc,
    /// [`UiToolsState::frame`] when it was computed.
    pub frame: u64,
}

impl ViewLayout {
    /// Is the layout still right for `map` and `camera` in frame `frame`? It must come from
    /// this frame or the previous one (the preview of the previous frame laid out the world
    /// after that frame's edits), for the same view, and for the same camera unless no
    /// world-space canvas depends on it.
    pub fn fits(&self, map: &ViewMap, camera: &CameraDesc, frame: u64) -> bool {
        self.frame + 1 >= frame
            && self.frame <= frame
            && self.map == *map
            && (self.camera == *camera
                || self
                    .layout
                    .canvases
                    .iter()
                    .all(|c| matches!(c.map, CanvasMap::Screen { .. })))
    }
}

/// Scene-view state of the UI tools.
#[derive(Debug, Default)]
pub struct UiToolsState {
    /// Handle drag in progress.
    pub drag: Option<RectDrag>,
    /// Handle under the pointer.
    pub hovered: Option<Handle>,
    /// The latest scene-view layout (see [`ViewLayout::fits`]).
    pub view: Option<ViewLayout>,
    /// The scene view's mapping as last drawn (the inspector's anchor presets use it).
    pub map: Option<ViewMap>,
    /// Frame counter, advanced once per editor frame by `gui::App`.
    pub frame: u64,
}

impl UiToolsState {
    /// The cached layout if it fits `map` and `camera` this frame, else a new one (which is
    /// kept for the rest of the frame). The caller puts it back into [`UiToolsState::view`]
    /// when done.
    pub fn take_view(
        &mut self,
        core: &EditorCore,
        map: ViewMap,
        camera: &CameraDesc,
    ) -> ViewLayout {
        match self.view.take() {
            Some(v) if v.fits(&map, camera, self.frame) => v,
            _ => ViewLayout {
                layout: core.ui_layout_with(map.screen, map.dpi, camera),
                map,
                camera: *camera,
                frame: self.frame,
            },
        }
    }

    /// Ends a handle drag: closes its undo step if it opened it and the step is still open.
    pub fn finish_drag(&mut self, core: &mut EditorCore) {
        if let Some(d) = self.drag.take()
            && d.owns_edit
            && core.is_editing()
        {
            core.end_edit();
        }
    }
}

/// Starts a drag: closes a pending inspector edit first (so both keep their own undo step
/// and label), then opens the drag's step.
pub fn start_drag(core: &mut EditorCore, ui: &mut UiState, mut drag: RectDrag) {
    ui.inspector.end_edit(core);
    let open = core.is_editing();
    core.begin_edit(drag.handle.label());
    drag.owns_edit = !open && core.is_editing();
    ui.ui_tools.drag = Some(drag);
}

/// Can the drag keep writing? Not once its undo step was closed behind its back (Ctrl+Z
/// mid-drag, play mode starting): its writes would be neither undoable nor saved.
pub fn drag_alive(core: &EditorCore, d: &RectDrag) -> bool {
    d.owns_edit && core.is_editing() && !core.is_playing()
}

/// Is `id` a UI element placed inside a canvas (as opposed to a canvas root or a 3D
/// object)? Its 3D gizmo is replaced by rect handles.
pub fn is_ui_element(world: &World, id: EntityId) -> bool {
    world.has::<UiRect>(id) && ember_runtime::bindings_ui::canvas_of(world, id).is_some()
}

/// Alpha below which an element counts as invisible for picking.
const INVISIBLE: f32 = 0.01;

/// Does the element visibly draw something in the edit view (so clicking it should select
/// it)? Faded-out groups, fully transparent images and texts, and entities that no longer
/// exist are skipped, so an invisible overlay cannot swallow clicks meant for the scene. An
/// empty text counts: the edit view draws its name as a placeholder (a script fills it in
/// the game), and it has to be selectable to be placed.
fn pickable(world: &World, n: &UiNode) -> bool {
    let id = n.entity;
    if n.alpha <= INVISIBLE || !world.contains(id) || !world.is_active(id) {
        return false;
    }
    world
        .get::<UiImage>(id)
        .is_some_and(|i| i.color.w > INVISIBLE)
        || world
            .get::<UiText>(id)
            .is_some_and(|t| t.color.w > INVISIBLE)
        || ember_runtime::ui::is_widget(world, id)
        || world.has::<UiScrollView>(id)
}

/// The UI element a click at layout pixel `p` selects: the topmost element that visibly
/// draws something there, except that a click on a widget's part (a button's label, a
/// slider's handle) selects the widget first, and a second click drills down to the part
/// (the way a click on a model selects the model before its pieces).
pub fn pick(world: &World, l: &ComputedLayout, p: Vec2, selected: &[EntityId]) -> Option<EntityId> {
    let i = l.hit_test(p, |n| pickable(world, n))?;
    let chain: Vec<EntityId> = l.chain(i).into_iter().map(|j| l.nodes[j].entity).collect();
    let hit = chain[0];
    let widget = chain
        .iter()
        .copied()
        .find(|&e| ember_runtime::ui::is_widget(world, e));
    match widget {
        Some(w) if w != hit && !selected.contains(&w) && !selected.contains(&hit) => Some(w),
        _ => Some(hit),
    }
}

/// Does the scene view need the UI layout every frame (to outline and handle a selected UI
/// element)? Picking needs it only on a click.
pub fn layout_needed(core: &EditorCore) -> bool {
    let world = core.active_world();
    core.selection
        .ids()
        .iter()
        .any(|&id| world.contains(id) && is_ui_element(world, id))
}

/// Why an element without handles has none, shown while hovering it.
pub fn no_handles_reason(l: &ComputedLayout, i: usize) -> &'static str {
    let n = &l.nodes[i];
    if n.controlled {
        return "Placed by its parent's layout: size it with a UI Layout Element";
    }
    let world_canvas = l
        .canvases
        .get(n.canvas)
        .is_some_and(|c| matches!(c.map, CanvasMap::World(_)));
    if world_canvas {
        "Its world-space canvas is seen edge-on: turn the view, or edit its rect in the Inspector"
    } else {
        "Its parent is scaled to nothing: edit its rect in the Inspector"
    }
}

/// The per-frame inputs of [`viewport_tools`].
#[derive(Debug)]
pub struct ViewInput<'a> {
    /// The scene view's response.
    pub response: &'a egui::Response,
    /// Pointer position.
    pub pointer: Option<Pos2>,
    /// Where the primary button went down.
    pub press_origin: Option<Pos2>,
    /// Modifier keys.
    pub modifiers: egui::Modifiers,
    /// Primary button held.
    pub primary_down: bool,
    /// Snapping on (toolbar toggle or Ctrl).
    pub snap: bool,
    /// The current press belongs to the view (false: it began on, or
    /// closed, a popup above it, so it must not start a handle drag).
    pub press_ok: bool,
}

/// Draws the selection's UI outlines, anchors and handles and runs handle drags. Returns
/// true while the tools own the pointer (a handle is hovered or dragged), so the scene view
/// does not start a gizmo drag, a box selection or a pick.
pub fn viewport_tools(
    painter: &egui::Painter,
    core: &mut EditorCore,
    ui: &mut UiState,
    l: &ComputedLayout,
    map: &ViewMap,
    input: &ViewInput<'_>,
) -> bool {
    let grab = 6.0 / map.points_per_px.max(1e-3);
    // Outlines of every selected UI element.
    for &id in core.selection.ids() {
        if let Some(i) = l.index_of(id)
            && Some(id) != core.selection.primary()
            && let Some(c) = l.screen_corners(i)
        {
            let pts: Vec<Pos2> = c.iter().map(|p| map.to_points(*p)).collect();
            painter.add(egui::Shape::closed_line(
                pts,
                Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.6)),
            ));
        }
    }
    let primary = core.selection.primary();
    let node = primary.and_then(|id| l.index_of(id).map(|i| (id, i)));
    // A drag ends when its element is no longer the primary selection, and is dropped when
    // its undo step was closed behind its back (undo, play).
    if let Some(d) = &ui.ui_tools.drag {
        if !drag_alive(core, d) {
            ui.ui_tools.drag = None;
        } else if primary != Some(d.entity) || node.is_none() {
            ui.ui_tools.finish_drag(core);
        }
    }
    let Some((id, i)) = node else {
        ui.ui_tools.hovered = None;
        return false;
    };
    let n = &l.nodes[i];
    let editable = !n.controlled;
    let frame = editable.then(|| edit_frame(l, i)).flatten();
    let space = EditSpace::of(l, i);
    let to_points = |q: Quad| -> Vec<Pos2> { q.iter().map(|p| map.to_points(*p)).collect() };

    // Parent rect (dashed) and anchor markers, in the element's own edit space: the parent's
    // rect there is `parent_rect` (the canvas for a root element).
    if let Some(space) = space
        && let Some(pq) = space.quad(n.parent_rect)
    {
        let mut pts = to_points(pq);
        pts.push(pts[0]);
        painter.add(egui::Shape::dashed_line(
            &pts,
            Stroke::new(1.0, PALETTE.text_faint),
            5.0,
            4.0,
        ));
        if let Some(ur) = core.active_world().get::<UiRect>(id).map(|r| (*r).clone()) {
            let (amin, amax) = l
                .drives
                .anchors
                .get(&id)
                .copied()
                .unwrap_or((ur.anchor_min, ur.anchor_max));
            for (corner, a) in [
                amin,
                Vec2::new(amax.x, amin.y),
                amax,
                Vec2::new(amin.x, amax.y),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(p) = space.to_screen(n.parent_rect.at(a)) {
                    anchor_marker(painter, map.to_points(p), corner);
                }
            }
        }
    }

    // Hover.
    let pointer_px = input.pointer.map(|p| map.to_px(p));
    let quad = frame.and_then(|f| f.space.quad(f.rect));
    ui.ui_tools.hovered = None;
    if ui.ui_tools.drag.is_none()
        && !input.modifiers.alt
        && let (Some(q), Some(p)) = (quad, pointer_px)
        && input.response.hovered()
    {
        ui.ui_tools.hovered = handle_hit(q, p, grab);
    }

    // Start a drag.
    if ui.ui_tools.drag.is_none()
        && input.press_ok
        && input.response.drag_started_by(egui::PointerButton::Primary)
        && !input.modifiers.alt
        && let (Some(f), Some(q), Some(origin)) =
            (frame, quad, input.press_origin.or(input.pointer))
        && let Some(h) = handle_hit(q, map.to_px(origin), grab)
        && let Some(start) = f.space.to_local(map.to_px(origin))
    {
        start_drag(
            core,
            ui,
            RectDrag {
                entity: id,
                handle: h,
                start_rect: f.rect,
                start_pointer: start,
                current: f.rect,
                owns_edit: false,
            },
        );
        if !ui
            .ui_tools
            .drag
            .as_ref()
            .is_some_and(|d| drag_alive(core, d))
        {
            // No undo step could be opened: do not edit at all.
            ui.ui_tools.drag = None;
        }
    }

    // Apply the drag while the button is held: the pointer is mapped into the element's
    // parent space, so the rect moves and resizes along its own axes.
    let mut readout = None;
    if let Some(d) = &mut ui.ui_tools.drag {
        if input.primary_down
            && let Some(p) = pointer_px
            && let Some(local) = space.and_then(|s| s.to_local(p))
        {
            let mods = DragMods {
                symmetric: input.modifiers.alt,
                keep_aspect: input.modifiers.shift,
            };
            let target = drag_rect(d.start_rect, d.handle, local - d.start_pointer, mods);
            let step = if input.snap { 10.0 } else { 1.0 };
            let snap = drag_snap(d.handle, mods, step);
            match core.ui_rect_for_local(l, d.entity, target, Some(snap)) {
                Ok(new_rect) => {
                    d.current = core
                        .ui_local_rect_for(l, d.entity, &new_rect)
                        .unwrap_or(target);
                    if let Err(e) = core.world.insert(d.entity, new_rect) {
                        log::debug!("ui handle drag: {e}");
                    }
                    readout = Some((p, d.current.size()));
                }
                Err(e) => log::debug!("ui handle drag: {e}"),
            }
        }
        if !input.primary_down {
            ui.ui_tools.finish_drag(core);
        }
    }

    // Outline (as drawn, including rotation) and handles.
    let dragged = ui.ui_tools.drag.as_ref().map(|d| d.current);
    let outline = match (dragged, space) {
        (Some(r), Some(space)) => space.quad(r).map(to_points).unwrap_or_default(),
        _ => l.screen_corners(i).map(to_points).unwrap_or_default(),
    };
    let color = if editable {
        PALETTE.accent
    } else {
        PALETTE.text_dim
    };
    if outline.len() == 4 {
        painter.add(egui::Shape::closed_line(
            outline.clone(),
            Stroke::new(1.5, color),
        ));
    }
    let handle_rect = dragged.or(frame.map(|f| f.rect));
    if let (Some(r), Some(space)) = (handle_rect.filter(|_| frame.is_some()), space) {
        let active = ui
            .ui_tools
            .drag
            .as_ref()
            .map(|d| d.handle)
            .or(ui.ui_tools.hovered);
        for (h, q) in handle_points(r) {
            let Some(p) = space.to_screen(q) else {
                continue;
            };
            let hot = active == Some(h);
            painter.rect(
                Rect::from_center_size(map.to_points(p), egui::vec2(7.0, 7.0)),
                CornerRadius::same(1),
                if hot { PALETTE.accent } else { Color32::WHITE },
                Stroke::new(1.0, PALETTE.accent),
                egui::StrokeKind::Middle,
            );
        }
        // Pivot.
        if let Some(ur) = core.active_world().get::<UiRect>(id)
            && let Some(pivot) = space.to_screen(r.at(ur.pivot))
        {
            painter.circle_stroke(map.to_points(pivot), 4.0, Stroke::new(1.5, PALETTE.axis_z));
        }
    } else if outline.len() == 4
        && let Some(p) = input.pointer
        && Rect::from_points(&outline).contains(p)
    {
        // Explain the missing handles while the pointer is over the element.
        let why = no_handles_reason(l, i);
        let galley =
            painter.layout_no_wrap(why.to_string(), FontId::proportional(11.5), Color32::WHITE);
        let r = Rect::from_min_size(
            p + egui::vec2(14.0, 14.0),
            galley.size() + egui::vec2(10.0, 6.0),
        );
        painter.rect_filled(r, CornerRadius::same(4), Color32::from_black_alpha(200));
        painter.galley(r.min + egui::vec2(5.0, 3.0), galley, Color32::WHITE);
    }
    if let Some((p, size)) = readout {
        painter.text(
            map.to_points(p) + egui::vec2(16.0, 16.0),
            Align2::LEFT_TOP,
            format!("{:.0} × {:.0}", size.x, size.y),
            FontId::monospace(12.0),
            Color32::WHITE,
        );
    }
    let cursor = ui
        .ui_tools
        .drag
        .as_ref()
        .map(|d| d.handle)
        .or(ui.ui_tools.hovered);
    if let Some(h) = cursor {
        painter.ctx().set_cursor_icon(h.cursor());
    }
    ui.ui_tools.drag.is_some() || ui.ui_tools.hovered.is_some()
}

/// A small triangle with its tip on an anchor point, pointing away from the element (the
/// anchor "flower" other editors draw). `corner` is 0 top-left, 1 top-right, 2 bottom-right,
/// 3 bottom-left.
fn anchor_marker(painter: &egui::Painter, p: Pos2, corner: usize) {
    let d = egui::vec2(
        if matches!(corner, 0 | 3) { -1.0 } else { 1.0 },
        if matches!(corner, 0 | 1) { -1.0 } else { 1.0 },
    )
    .normalized();
    let side = egui::vec2(-d.y, d.x);
    let base = p + d * 9.0;
    painter.add(egui::Shape::convex_polygon(
        vec![p, base + side * 4.0, base - side * 4.0],
        Color32::WHITE,
        Stroke::new(1.0, Color32::from_black_alpha(160)),
    ));
}

/// Paints the icon of an anchor preset into `r` (a parent box with the element's extent and
/// its anchor points).
pub fn paint_preset(
    painter: &egui::Painter,
    r: Rect,
    p: AnchorPreset,
    set_pivot: bool,
    snap: bool,
) {
    let parent = r.shrink(7.0);
    painter.rect_stroke(
        parent,
        CornerRadius::same(1),
        Stroke::new(1.0, PALETTE.text_faint),
        egui::StrokeKind::Middle,
    );
    let (amin, amax) = p.anchors();
    let at = |a: Vec2| {
        Pos2::new(
            parent.min.x + a.x * parent.width(),
            parent.min.y + a.y * parent.height(),
        )
    };
    let extent = |lo: f32, hi: f32, min: f32, len: f32| -> (f32, f32) {
        if lo == hi {
            let c = min + lo * len;
            let half = if snap { 3.0 } else { 4.5 };
            let c = c.clamp(min + half, min + len - half);
            (c - half, c + half)
        } else if snap {
            (min, min + len)
        } else {
            (min + 2.5, min + len - 2.5)
        }
    };
    let (x0, x1) = extent(amin.x, amax.x, parent.min.x, parent.width());
    let (y0, y1) = extent(amin.y, amax.y, parent.min.y, parent.height());
    let child = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1));
    painter.rect_filled(child, CornerRadius::same(1), PALETTE.text_dim);
    for a in [amin, amax] {
        painter.circle_filled(at(a), 2.0, PALETTE.accent);
    }
    if set_pivot {
        let pv = p.pivot();
        painter.circle_filled(
            Pos2::new(
                child.min.x + pv.x * child.width(),
                child.min.y + pv.y * child.height(),
            ),
            1.8,
            PALETTE.axis_z,
        );
    }
}

/// The 4×4 anchor preset grid (Unity's layout). Clicking a cell returns the preset, and
/// whether Shift (also set the pivot) and Alt (also move onto the anchors) were held.
pub fn anchor_grid(
    u: &mut Ui,
    current: Option<AnchorPreset>,
) -> Option<(AnchorPreset, bool, bool)> {
    let mods = u.input(|i| i.modifiers);
    u.label(
        egui::RichText::new("Anchor presets")
            .strong()
            .color(PALETTE.text),
    );
    u.label(
        egui::RichText::new("Shift: also set pivot · Alt: also set position")
            .small()
            .color(PALETTE.text_faint),
    );
    let mut picked = None;
    egui::Grid::new("anchor_grid")
        .spacing(egui::vec2(3.0, 3.0))
        .show(u, |u| {
            for (k, p) in AnchorPreset::ALL.into_iter().enumerate() {
                let (r, resp) = u.allocate_exact_size(egui::vec2(38.0, 38.0), Sense::click());
                let fill = if current == Some(p) {
                    PALETTE.accent_bg
                } else if resp.hovered() {
                    PALETTE.bg_hover
                } else {
                    PALETTE.bg_deep
                };
                u.painter().rect(
                    r,
                    CornerRadius::same(3),
                    fill,
                    Stroke::new(
                        1.0,
                        if current == Some(p) {
                            PALETTE.accent
                        } else {
                            PALETTE.border
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                paint_preset(u.painter(), r, p, mods.shift, mods.alt);
                if resp.on_hover_text(preset_label(p)).clicked() {
                    picked = Some((p, mods.shift, mods.alt));
                }
                if k % 4 == 3 {
                    u.end_row();
                }
            }
        });
    picked
}

/// A button showing the current anchor preset that opens the preset grid.
pub fn anchor_button(
    u: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    current: Option<AnchorPreset>,
) -> Option<(AnchorPreset, bool, bool)> {
    let (r, resp) = u.allocate_exact_size(egui::vec2(34.0, 34.0), Sense::click());
    u.painter().rect(
        r,
        CornerRadius::same(4),
        if resp.hovered() {
            PALETTE.bg_hover
        } else {
            PALETTE.bg_deep
        },
        Stroke::new(1.0, PALETTE.border),
        egui::StrokeKind::Inside,
    );
    match current {
        Some(p) => paint_preset(u.painter(), r, p, false, false),
        None => {
            u.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                icons::ANCHOR,
                FontId::proportional(15.0),
                PALETTE.text_dim,
            );
        }
    }
    let resp =
        resp.on_hover_text("Anchor presets: where the element sits and stretches in its parent");
    let mut picked = None;
    let popup_id = u.make_persistent_id(id).with("anchor_popup");
    egui::Popup::from_toggle_button_response(&resp)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|p| {
            picked = anchor_grid(p, current);
            if picked.is_some() {
                egui::Popup::close_id(p.ctx(), popup_id);
            }
        });
    picked
}

/// A drag value whose range limits dragging only: a value already outside it (from a
/// script or a file) is shown as is instead of being clamped and written back.
fn drag_unclamped(
    u: &mut Ui,
    v: &mut f32,
    speed: f64,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    u.add(
        egui::DragValue::new(v)
            .speed(speed)
            .range(range)
            .clamp_existing_to_range(false)
            .fixed_decimals(widgets::decimals(speed))
            .update_while_editing(false),
    )
    .changed()
}

/// Two drag values in one row.
fn vec2_row(
    u: &mut Ui,
    label: &str,
    tip: &str,
    v: &mut Vec2,
    speed: f64,
    range: std::ops::RangeInclusive<f32>,
) -> bool {
    row_with_tip(u, label, Some(tip), |u| {
        let mut c = false;
        for x in [&mut v.x, &mut v.y] {
            c |= drag_unclamped(u, x, speed, range.clone());
        }
        c
    })
}

/// The layout the UI Rect inspector works on: the scene view's own (so anchor presets keep
/// the rect where the scene view shows it), laid out again for the scene view's size when
/// the cached one is stale, or for the editor's reference game view
/// ([`EditorCore::ui_default_screen`]) before the scene view was ever drawn.
pub fn inspector_layout<'a>(
    core: &EditorCore,
    tools: &'a UiToolsState,
    owned: &'a mut Option<ComputedLayout>,
) -> &'a ComputedLayout {
    let camera = core.editor_camera.desc();
    if let (Some(v), Some(map)) = (&tools.view, &tools.map)
        && v.fits(map, &camera, tools.frame)
    {
        return &v.layout;
    }
    owned.insert(match &tools.map {
        Some(map) => core.ui_layout_with(map.screen, map.dpi, &camera),
        None => core.ui_layout(core.ui_default_screen(), core.ui_default_dpi()),
    })
}

/// The UI Rect inspector body; `layout` is [`inspector_layout`]'s.
pub fn rect_body(
    u: &mut Ui,
    core: &EditorCore,
    layout: &ComputedLayout,
    id: EntityId,
    rect: &mut UiRect,
) -> bool {
    let mut c = false;
    let node = layout.node(id);
    let driven = core.ui_anchors_driven(layout, id);
    if node.is_some_and(|n| n.controlled) {
        widgets::hint(
            u,
            "Placed by the parent's Layout Group: its anchors and size come from there (use a Layout Element to change its size).",
        );
    } else if driven {
        widgets::hint(
            u,
            "Its anchors follow the slider's value: position and size are offsets from there.",
        );
    }
    let current = preset_of(rect);
    let mut picked = None;
    row_with_tip(
        u,
        "Anchors",
        Some("Where the element sits in its parent and on which axes it stretches with it."),
        |u| {
            u.horizontal(|u| {
                u.add_enabled_ui(!driven, |u| {
                    picked = anchor_button(u, ("anchors", id.0), current);
                });
                u.label(
                    egui::RichText::new(current.map_or("Custom".to_string(), preset_label))
                        .color(PALETTE.text_dim),
                );
            });
        },
    );
    if let Some((preset, set_pivot, snap)) = picked {
        if node.is_none() {
            // Not laid out (hidden, inactive or outside a canvas): set the anchors only.
            let (a, b) = preset.anchors();
            rect.anchor_min = a;
            rect.anchor_max = b;
            if set_pivot {
                rect.pivot = preset.pivot();
            }
            c = true;
        } else {
            match core.ui_anchor_preset_rect(layout, id, preset, set_pivot, snap) {
                Ok(r) => {
                    *rect = r;
                    c = true;
                }
                Err(e) => log::debug!("anchor preset: {e}"),
            }
        }
    }
    c |= vec2_row(
        u,
        "Position",
        "Offset of the pivot from the anchors, in canvas units (+Y down).",
        &mut rect.position,
        1.0,
        -1e6..=1e6,
    );
    let stretched = [
        rect.anchor_min.x != rect.anchor_max.x,
        rect.anchor_min.y != rect.anchor_max.y,
    ];
    let size_tip = if stretched.iter().any(|s| *s) {
        "On stretched axes this is added to the distance between the anchors (negative = margins); on fixed axes it is the size."
    } else {
        "Width and height in canvas units."
    };
    c |= vec2_row(u, "Size", size_tip, &mut rect.size, 1.0, -1e6..=1e6);
    egui::CollapsingHeader::new(
        egui::RichText::new(format!("{}  Anchors, pivot & rotation", icons::ANCHOR))
            .color(PALETTE.text_dim),
    )
    .id_salt(("ui_rect_more", id.0))
    .show(u, |u| {
        c |= vec2_row(
            u,
            "Anchor min",
            "Top-left anchor in the parent (0..1).",
            &mut rect.anchor_min,
            0.005,
            0.0..=1.0,
        );
        c |= vec2_row(
            u,
            "Anchor max",
            "Bottom-right anchor in the parent (0..1).",
            &mut rect.anchor_max,
            0.005,
            0.0..=1.0,
        );
        c |= vec2_row(
            u,
            "Pivot",
            "Point of the element at Position, and the centre of rotation and scale (0..1).",
            &mut rect.pivot,
            0.005,
            -1.0..=2.0,
        );
        c |= row_with_tip(
            u,
            "Rotation",
            Some("Clockwise, in degrees (visual only)."),
            |u| drag_unclamped(u, &mut rect.rotation, 0.5, -36000.0..=36000.0),
        );
        c |= vec2_row(
            u,
            "Scale",
            "Visual scale about the pivot.",
            &mut rect.scale,
            0.01,
            -1000.0..=1000.0,
        );
        c |= row_with_tip(
            u,
            "Z order",
            Some("Higher draws above its siblings."),
            |u| {
                u.add(
                    egui::DragValue::new(&mut rect.z_order)
                        .range(-10000..=10000)
                        .clamp_existing_to_range(false),
                )
                .changed()
            },
        );
    });
    c |= row_with_tip(
        u,
        "Visible",
        Some("Hidden elements and their children are not drawn, hit or laid out."),
        |u| u.checkbox(&mut rect.visible, "").changed(),
    );
    c |= row_with_tip(
        u,
        "Clip children",
        Some("Children are cut off at this rect (masks, scroll views)."),
        |u| u.checkbox(&mut rect.clip_children, "").changed(),
    );
    if !(rect.position.is_finite()
        && rect.size.is_finite()
        && rect.anchor_min.is_finite()
        && rect.anchor_max.is_finite()
        && rect.pivot.is_finite()
        && rect.scale.is_finite()
        && rect.rotation.is_finite())
    {
        return false;
    }
    c
}

/// Inspector body of a UI component kind handled here (`ui_rect`). Returns `None` for
/// other kinds.
pub fn component_body(
    u: &mut Ui,
    core: &EditorCore,
    tools: &UiToolsState,
    id: EntityId,
    kind: &str,
    rec: &mut EntityRecord,
) -> Option<bool> {
    match kind {
        "ui_rect" => {
            let rect = rec.ui_rect.as_mut()?;
            let mut owned = None;
            let layout = inspector_layout(core, tools, &mut owned);
            Some(rect_body(u, core, layout, id, rect))
        }
        _ => None,
    }
}

/// Extra rows under the generic editor of a UI component (helper actions), returned as
/// commands so they run through [`super::commands`].
pub fn extra_rows(
    u: &mut Ui,
    core: &EditorCore,
    id: EntityId,
    kind: &str,
    commands: &mut Vec<Command>,
) {
    if kind == "ui_image" {
        let has_texture = core
            .active_world()
            .get::<UiImage>(id)
            .is_some_and(|i| !i.image.is_empty());
        if u.add_enabled(
            has_texture,
            egui::Button::new(
                format!("{}  Set Native Size", Command::UiNativeSize.icon()).as_str(),
            )
            .small(),
        )
        .on_hover_text("Size the element to its texture's pixel size")
        .on_disabled_hover_text("Choose an image first")
        .clicked()
        {
            commands.push(Command::UiNativeSize);
        }
    }
}

/// Can the primary selection be set to its image's native size?
pub fn can_set_native_size(core: &EditorCore) -> bool {
    let world = core.active_world();
    core.selection.primary().is_some_and(|id| {
        world.has::<UiRect>(id)
            && world
                .get::<UiImage>(id)
                .is_some_and(|i| !i.image.is_empty())
    })
}

/// Sets the primary selection to its image's native size.
pub fn set_native_size(core: &mut EditorCore, ui: &mut UiState) {
    if let Some(id) = core.selection.primary() {
        let r = core.ui_native_size(id);
        ui.report(r, |s| format!("Native size {:.0} × {:.0}", s.x, s.y));
    }
}

/// Display metadata `(title, icon, category, description)` of the UI components.
pub fn component_info(
    name: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    const C: &str = "Game UI";
    Some(match name {
        "ui_canvas" => (
            "UI Canvas",
            icons::SQUARES_FOUR,
            C,
            "Root of a game UI: drawn over the screen, or as a panel in the world.",
        ),
        "ui_rect" => (
            "UI Rect",
            icons::SELECTION,
            C,
            "Position, size and anchors of a UI element inside its parent.",
        ),
        "ui_image" => (
            "UI Image",
            icons::IMAGE,
            C,
            "Draws a color, a texture, a 9-slice frame or a fill bar.",
        ),
        "ui_text" => (
            "UI Text",
            icons::TEXT_T,
            C,
            "Draws text with a font, alignment, wrapping and outlines.",
        ),
        "ui_button" => (
            "UI Button",
            icons::CURSOR_CLICK,
            C,
            "A clickable button with hover and press colors.",
        ),
        "ui_toggle" => (
            "UI Toggle",
            icons::CHECK_CIRCLE,
            C,
            "A checkbox or radio button (with a group).",
        ),
        "ui_slider" => (
            "UI Slider",
            icons::SLIDERS_HORIZONTAL,
            C,
            "Drags a value between a minimum and a maximum.",
        ),
        "ui_text_field" => (
            "UI Text Field",
            icons::PENCIL_SIMPLE,
            C,
            "Single-line text input.",
        ),
        "ui_dropdown" => (
            "UI Dropdown",
            icons::CARET_DOWN,
            C,
            "Picks one option from a list that opens on click.",
        ),
        "ui_scroll_view" => (
            "UI Scroll View",
            icons::LIST,
            C,
            "Scrolls and clips a content element.",
        ),
        "ui_layout" => (
            "UI Layout Group",
            icons::LIST_BULLETS,
            C,
            "Arranges the children in a row, column or grid.",
        ),
        "ui_layout_element" => (
            "UI Layout Element",
            icons::FRAME_CORNERS,
            C,
            "Size hints for a parent's Layout Group.",
        ),
        "ui_content_fit" => (
            "UI Content Fit",
            icons::CORNERS_OUT,
            C,
            "Sizes the element to its content.",
        ),
        "ui_group" => (
            "UI Group",
            icons::STACK,
            C,
            "Fades and disables a whole subtree.",
        ),
        "ui_navigation" => (
            "UI Navigation",
            icons::COMPASS,
            C,
            "Gamepad and keyboard focus navigation between widgets.",
        ),
        _ => return None,
    })
}

/// Hierarchy icon of a UI entity.
pub fn entity_icon(world: &World, id: EntityId) -> Option<&'static str> {
    Some(if world.has::<UiCanvas>(id) {
        icons::SQUARES_FOUR
    } else if world.has::<UiButton>(id) {
        icons::CURSOR_CLICK
    } else if world.has::<UiToggle>(id) {
        icons::CHECK_CIRCLE
    } else if world.has::<UiSlider>(id) {
        icons::SLIDERS_HORIZONTAL
    } else if world.has::<UiTextField>(id) {
        icons::PENCIL_SIMPLE
    } else if world.has::<ember_runtime::core::ui::UiDropdown>(id) {
        icons::CARET_DOWN
    } else if world.has::<UiScrollView>(id) {
        icons::LIST
    } else if world.has::<UiLayout>(id) {
        icons::LIST_BULLETS
    } else if world.has::<UiText>(id) {
        icons::TEXT_T
    } else if world.has::<UiImage>(id) {
        icons::IMAGE
    } else if world.has::<UiRect>(id) {
        icons::SELECTION
    } else {
        return None;
    })
}

/// The floating UI toolbar of the scene view (anchor presets and native size of the
/// selected element), under the transform tools. Its buttons run [`super::commands`].
pub fn overlay(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    let Some(id) = core.selection.primary() else {
        return;
    };
    if !is_ui_element(core.active_world(), id) {
        return;
    }
    let Some(ur) = core.active_world().get::<UiRect>(id).map(|r| (*r).clone()) else {
        return;
    };
    let current = preset_of(&ur);
    let preset_enabled = Command::UiAnchorPreset(AnchorPreset::Center, false, false).enabled(core);
    let mut picked = None;
    let mut native = false;
    let overlay = egui::Area::new(egui::Id::unique("viewport_ui_tools"))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min + egui::vec2(8.0, 46.0))
        .show(ctx, |a| {
            super::viewport::overlay_frame().show(a, |a| {
                a.horizontal(|a| {
                    a.label(
                        egui::RichText::new(format!("{}  UI", icons::SQUARES_FOUR))
                            .color(PALETTE.text_dim),
                    );
                    let label = current.map_or("Custom anchors".to_string(), preset_label);
                    a.add_enabled_ui(preset_enabled, |a| {
                        a.menu_button(format!("{}  {label}", icons::ANCHOR), |m| {
                            picked = anchor_grid(m, current);
                            if picked.is_some() {
                                m.close();
                            }
                        })
                        .response
                        .on_hover_text(
                            "Anchor presets (Shift: also set pivot, Alt: also set position)",
                        )
                        .on_disabled_hover_text(
                            "Its anchors follow its slider's value (or it is not laid out)",
                        );
                    });
                    if can_set_native_size(core)
                        && widgets::icon_button(
                            a,
                            Command::UiNativeSize.icon(),
                            "Set native size (texture pixel size)",
                        )
                        .clicked()
                    {
                        native = true;
                    }
                });
            });
        });
    super::focus::record_scene_overlay(ui, overlay.response.layer_id);
    if let Some((preset, set_pivot, snap)) = picked {
        super::commands::run(
            Command::UiAnchorPreset(preset, set_pivot, snap),
            ctx,
            core,
            ui,
        );
    }
    if native {
        super::commands::run(Command::UiNativeSize, ctx, core, ui);
    }
}

/// Applies an anchor preset to the primary selection, keeping its rect where the scene
/// view shows it (`snap` moves it onto the anchors instead, `set_pivot` moves the pivot).
pub fn apply_anchor_preset(
    core: &mut EditorCore,
    ui: &mut UiState,
    preset: AnchorPreset,
    set_pivot: bool,
    snap: bool,
) {
    let Some(id) = core.selection.primary() else {
        return;
    };
    let (screen, dpi) = ui
        .ui_tools
        .map
        .map_or((core.ui_default_screen(), core.ui_default_dpi()), |m| {
            (m.screen, m.dpi)
        });
    let r = core.ui_anchor_preset(id, preset, set_pivot, snap, screen, dpi);
    ui.report(r, |_| format!("Anchors: {}", preset_label(preset)));
}

/// Can an anchor preset be applied to the primary selection (a UI element whose anchors no
/// slider drives)? Cheap enough for every frame: it lays nothing out.
pub fn can_apply_anchor_preset(core: &EditorCore) -> bool {
    let world = core.active_world();
    !core.is_playing()
        && core
            .selection
            .primary()
            .is_some_and(|id| is_ui_element(world, id) && !slider_part(world, id))
}

/// Is `id` a slider's fill or handle (whose anchors the slider's value drives)?
pub fn slider_part(world: &World, id: EntityId) -> bool {
    world
        .ecs()
        .query::<&UiSlider>()
        .iter()
        .any(|s| s.fill == id || s.handle == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::{Quat, Vec3};

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect2 {
        Rect2::from_min_size(Vec2::new(x, y), Vec2::new(w, h))
    }

    #[test]
    fn handles_are_hit_by_priority() {
        let rect = r(100.0, 100.0, 200.0, 100.0);
        assert_eq!(
            handle_hit(rect_quad(rect), Vec2::new(101.0, 99.0), 6.0),
            Some(Handle::TopLeft)
        );
        assert_eq!(
            handle_hit(rect_quad(rect), Vec2::new(300.0, 200.0), 6.0),
            Some(Handle::BottomRight)
        );
        assert_eq!(
            handle_hit(rect_quad(rect), Vec2::new(200.0, 97.0), 6.0),
            Some(Handle::Top)
        );
        assert_eq!(
            handle_hit(rect_quad(rect), Vec2::new(304.0, 150.0), 6.0),
            Some(Handle::Right)
        );
        assert_eq!(
            handle_hit(rect_quad(rect), Vec2::new(150.0, 150.0), 6.0),
            Some(Handle::Move)
        );
        assert_eq!(
            handle_hit(rect_quad(rect), Vec2::new(50.0, 150.0), 6.0),
            None
        );
        assert_eq!(
            handle_hit(rect_quad(rect), Vec2::new(f32::NAN, 150.0), 6.0),
            None
        );
        // A tiny rect is moved, not resized.
        let tiny = r(10.0, 10.0, 8.0, 8.0);
        assert_eq!(
            handle_hit(rect_quad(tiny), Vec2::new(11.0, 11.0), 6.0),
            Some(Handle::Move)
        );
        assert_eq!(
            handle_hit(rect_quad(tiny), Vec2::new(5.0, 11.0), 6.0),
            Some(Handle::TopLeft)
        );
        // A rotated (projected) rect: the edges follow the quad, not the screen axes.
        let c = Vec2::new(200.0, 200.0);
        let rot = |p: Vec2| c + Vec2::from_angle(0.5).rotate(p - c);
        let q = rect_quad(r(100.0, 150.0, 200.0, 100.0)).map(rot);
        assert_eq!(
            handle_hit(q, rot(Vec2::new(300.0, 200.0)), 6.0),
            Some(Handle::Right)
        );
        assert_eq!(
            handle_hit(q, rot(Vec2::new(100.0, 150.0)), 6.0),
            Some(Handle::TopLeft)
        );
        assert_eq!(
            handle_hit(q, rot(Vec2::new(200.0, 252.0)), 6.0),
            Some(Handle::Bottom)
        );
        assert_eq!(handle_hit(q, c, 6.0), Some(Handle::Move));
        // Outside the rotated quad, though inside its screen bounding box.
        assert_eq!(
            handle_hit(q, rot(Vec2::new(290.0, 140.0)) + Vec2::new(0.0, -20.0), 6.0),
            None
        );
    }

    #[test]
    fn drags_move_and_resize() {
        let start = r(100.0, 100.0, 200.0, 100.0);
        let none = DragMods::default();
        assert_eq!(
            drag_rect(start, Handle::Move, Vec2::new(5.0, -5.0), none),
            r(105.0, 95.0, 200.0, 100.0)
        );
        assert_eq!(
            drag_rect(start, Handle::Right, Vec2::new(50.0, 99.0), none),
            r(100.0, 100.0, 250.0, 100.0)
        );
        assert_eq!(
            drag_rect(start, Handle::TopLeft, Vec2::new(10.0, 20.0), none),
            r(110.0, 120.0, 190.0, 80.0)
        );
        // Symmetric: the opposite edge mirrors the drag.
        let sym = DragMods {
            symmetric: true,
            keep_aspect: false,
        };
        assert_eq!(
            drag_rect(start, Handle::Right, Vec2::new(10.0, 0.0), sym),
            r(90.0, 100.0, 220.0, 100.0)
        );
        // Keep aspect on a corner.
        let aspect = DragMods {
            symmetric: false,
            keep_aspect: true,
        };
        let out = drag_rect(start, Handle::BottomRight, Vec2::new(100.0, 0.0), aspect);
        assert_eq!(out, r(100.0, 100.0, 300.0, 150.0));
        // Past the opposite edge: clamps at zero size on the untouched edge.
        let out = drag_rect(start, Handle::Left, Vec2::new(500.0, 0.0), none);
        assert_eq!((out.min.x, out.max.x), (300.0, 300.0));
        let out = drag_rect(start, Handle::Bottom, Vec2::new(0.0, -500.0), none);
        assert_eq!((out.min.y, out.max.y), (100.0, 100.0));
        // Non-finite deltas are ignored.
        assert_eq!(
            drag_rect(start, Handle::Move, Vec2::new(f32::INFINITY, 0.0), none),
            start
        );
    }

    #[test]
    fn snapping_and_presets() {
        let none = DragMods::default();
        assert_eq!(drag_snap(Handle::Move, none, 10.0), UiSnap::Move(10.0));
        assert_eq!(
            drag_snap(Handle::TopRight, none, 1.0),
            UiSnap::Edges(1.0, [false, true, true, false])
        );
        // A symmetric resize moves (and rounds) both edges of the dragged axis.
        let sym = DragMods {
            symmetric: true,
            keep_aspect: false,
        };
        assert_eq!(
            drag_snap(Handle::Right, sym, 10.0),
            UiSnap::Edges(10.0, [true, false, true, false])
        );
        assert_eq!(preset_of(&UiRect::default()), Some(AnchorPreset::Center));
        assert_eq!(
            preset_of(&UiRect::stretch()),
            Some(AnchorPreset::StretchAll)
        );
        let odd = UiRect {
            anchor_min: Vec2::splat(0.3),
            ..UiRect::default()
        };
        assert_eq!(preset_of(&odd), None);
        assert_eq!(preset_label(AnchorPreset::StretchAll), "Stretch all");
        for p in AnchorPreset::ALL {
            let rect = UiRect {
                anchor_min: p.anchors().0,
                anchor_max: p.anchors().1,
                ..UiRect::default()
            };
            assert_eq!(preset_of(&rect), Some(p));
        }
    }

    #[test]
    fn view_map_round_trips() {
        let rect = Rect::from_min_size(Pos2::new(200.0, 50.0), egui::vec2(800.0, 450.0));
        // A 2x display: 1600x900 physical pixels are 800x450 logical.
        let m = ViewMap::new(rect, (1600, 900), 2.0);
        assert_eq!(m.screen, Vec2::new(800.0, 450.0));
        assert_eq!(m.dpi, 2.0);
        assert!((m.points_per_px - 1.0).abs() < 1e-6);
        let p = Vec2::new(10.0, 20.0);
        assert_eq!(m.to_points(p), Pos2::new(210.0, 70.0));
        assert!((m.to_px(m.to_points(p)) - p).length() < 1e-4);
        // Degenerate inputs stay finite.
        let z = ViewMap::new(Rect::NOTHING, (0, 0), f32::NAN);
        assert!(z.screen.is_finite() && z.points_per_px.is_finite());
    }

    #[test]
    fn clicks_select_widgets_before_their_parts() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let button = core.create_ui(crate::core::UiPreset::Button, None).unwrap();
        let label = core.world.children(button)[0];
        let screen = Vec2::new(1920.0, 1080.0);
        let l = core.ui_layout(screen, 1.0);
        let center = l.screen_rect(l.index_of(button).unwrap()).center();
        let world = core.active_world();
        assert_eq!(pick(world, &l, center, &[]), Some(button), "widget first");
        assert_eq!(
            pick(world, &l, center, &[button]),
            Some(label),
            "then its part"
        );
        assert_eq!(pick(world, &l, center, &[label]), Some(label));
        assert_eq!(
            pick(world, &l, Vec2::new(5.0, 5.0), &[]),
            None,
            "empty canvas"
        );
        assert!(is_ui_element(world, label));
        let canvas = world.parent(button).unwrap();
        assert!(
            !is_ui_element(world, canvas),
            "canvas roots keep the 3D gizmo"
        );
        // The edit frame of an upright element on a screen canvas is its screen rect.
        let i = l.index_of(button).unwrap();
        let f = edit_frame(&l, i).unwrap();
        assert_eq!(
            Rect2::bounding(&f.space.quad(f.rect).unwrap()),
            l.screen_rect(i)
        );
        assert_eq!(
            preset_of(&world.get::<UiRect>(button).unwrap()),
            Some(AnchorPreset::Center)
        );
        assert_eq!(entity_icon(world, button), Some(icons::CURSOR_CLICK));
        assert_eq!(entity_icon(world, canvas), Some(icons::SQUARES_FOUR));
    }

    /// Drags handle `h` of `id` on screen from `from` to `to` (layout pixels) the way the
    /// scene view does, applies the result and returns the new layout.
    fn drag_on_screen(
        core: &mut EditorCore,
        l: &ComputedLayout,
        id: EntityId,
        h: Handle,
        from: Vec2,
        to: Vec2,
        relayout: impl Fn(&EditorCore) -> ComputedLayout,
    ) -> ComputedLayout {
        let f = edit_frame(l, l.index_of(id).unwrap()).expect("handles");
        let delta = f.space.to_local(to).unwrap() - f.space.to_local(from).unwrap();
        let target = drag_rect(f.rect, h, delta, DragMods::default());
        let rect = core.ui_rect_for_local(l, id, target, None).unwrap();
        core.world.insert(id, rect).unwrap();
        relayout(core)
    }

    #[test]
    fn handles_work_inside_rotated_parents() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let panel = core.create_ui(crate::core::UiPreset::Panel, None).unwrap();
        let text = core
            .create_ui(crate::core::UiPreset::Text, Some(panel))
            .unwrap();
        core.edit("rotate", |w, _| {
            w.get_mut::<UiRect>(panel).unwrap().rotation = 30.0;
            Ok(())
        })
        .unwrap();
        let screen = Vec2::new(1920.0, 1080.0);
        let l = core.ui_layout(screen, 1.0);
        let ti = l.index_of(text).unwrap();
        let f = edit_frame(&l, ti).expect("handles inside a rotated parent");
        let before = f.rect;
        // The handles sit on the rotated rect as drawn.
        let q = f.space.quad(f.rect).unwrap();
        let drawn = l.screen_corners(ti).unwrap();
        for k in 0..4 {
            assert!((q[k] - drawn[k]).length() < 0.01, "{q:?} vs {drawn:?}");
        }
        let right = (q[1] + q[2]) * 0.5;
        assert_eq!(handle_hit(q, right, 6.0), Some(Handle::Right));
        // Dragging the right edge 50 px along the parent's (rotated) x axis widens the text by
        // 50 units; the part of the motion across that axis does nothing.
        let along = (q[1] - q[0]).normalize();
        let across = along.perp();
        let to = right + along * 50.0 + across * 30.0;
        let l = drag_on_screen(&mut core, &l, text, Handle::Right, right, to, |c| {
            c.ui_layout(screen, 1.0)
        });
        let after = edit_frame(&l, l.index_of(text).unwrap()).unwrap().rect;
        assert!(
            (after.size().x - before.size().x - 50.0).abs() < 0.05,
            "{after:?}"
        );
        assert!((after.size().y - before.size().y).abs() < 0.05);
        assert!(
            (after.min - before.min).length() < 0.05,
            "the left edge stays"
        );
        // A move follows the pointer exactly, in any direction.
        let c = l.screen_rect(l.index_of(text).unwrap()).center();
        let l = drag_on_screen(
            &mut core,
            &l,
            text,
            Handle::Move,
            c,
            c + Vec2::new(-40.0, 25.0),
            |c| c.ui_layout(screen, 1.0),
        );
        let moved = l.screen_rect(l.index_of(text).unwrap()).center();
        assert!(
            (moved - (c + Vec2::new(-40.0, 25.0))).length() < 0.05,
            "{moved}"
        );
    }

    fn ui_project() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    #[test]
    fn invisible_elements_are_not_picked() {
        use ember_runtime::core::ui::UiGroup;
        let (_dir, mut core) = ui_project();
        let button = core.create_ui(crate::core::UiPreset::Button, None).unwrap();
        let canvas = core.world.parent(button).unwrap();
        let overlay = core
            .create_ui(crate::core::UiPreset::Panel, Some(canvas))
            .unwrap();
        core.edit("cover", |w, _| {
            *w.get_mut::<UiRect>(overlay).unwrap() = UiRect::stretch();
            Ok(())
        })
        .unwrap();
        let screen = Vec2::new(1280.0, 720.0);
        let at = |core: &EditorCore| {
            let l = core.ui_layout(screen, 1.0);
            let p = l.screen_rect(l.index_of(button).unwrap()).center();
            pick(core.active_world(), &l, p, &[])
        };
        assert_eq!(at(&core), Some(overlay), "a visible overlay is picked");
        // A faded-out group draws nothing: clicks go through it.
        core.edit("fade", |w, _| {
            w.insert(
                overlay,
                UiGroup {
                    alpha: 0.0,
                    ..UiGroup::default()
                },
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(at(&core), Some(button));
        // So does a fully transparent image.
        core.edit("clear", |w, _| {
            w.remove::<UiGroup>(overlay);
            w.get_mut::<UiImage>(overlay).unwrap().color.w = 0.0;
            Ok(())
        })
        .unwrap();
        assert_eq!(at(&core), Some(button));
        // And an inactive one.
        core.edit("opaque", |w, _| {
            w.get_mut::<UiImage>(overlay).unwrap().color.w = 1.0;
            w.set_active(overlay, false).unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(at(&core), Some(button));
    }

    #[test]
    fn view_layouts_are_reused_only_while_they_fit() {
        let (_dir, core) = ui_project();
        let mut tools = UiToolsState::default();
        let map = ViewMap::new(
            Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 450.0)),
            (800, 450),
            1.0,
        );
        let cam = core.editor_camera.desc();
        tools.frame = 5;
        let v = tools.take_view(&core, map, &cam);
        assert_eq!((v.frame, v.layout.screen), (5, map.screen));
        tools.view = Some(v);
        // The next frame reuses it (the preview's layout of the previous frame).
        tools.frame = 6;
        let v = tools.take_view(&core, map, &cam);
        assert_eq!(v.frame, 5, "reused");
        assert!(v.fits(&map, &cam, 6));
        assert!(!v.fits(&map, &cam, 7), "two frames old");
        let other = ViewMap {
            screen: Vec2::new(640.0, 360.0),
            ..map
        };
        assert!(!v.fits(&other, &cam, 6), "another view size");
        // Screen canvases do not depend on the camera; world-space canvases do.
        let moved = CameraDesc {
            position: cam.position + Vec3::X,
            ..cam
        };
        assert!(v.fits(&map, &moved, 6), "no world-space canvas");
        tools.view = Some(v);
        tools.frame = 8;
        assert_eq!(
            tools.take_view(&core, map, &cam).frame,
            8,
            "stale: laid out again"
        );
    }

    #[test]
    fn the_inspector_uses_the_scene_views_layout() {
        let (_dir, core) = ui_project();
        let mut tools = UiToolsState::default();
        let mut owned = None;
        let l = inspector_layout(&core, &tools, &mut owned);
        assert_eq!(l.screen, core.ui_default_screen(), "no scene view yet");
        let map = ViewMap::new(
            Rect::from_min_size(Pos2::ZERO, egui::vec2(640.0, 360.0)),
            (640, 360),
            1.0,
        );
        tools.map = Some(map);
        let mut owned = None;
        assert_eq!(
            inspector_layout(&core, &tools, &mut owned).screen,
            map.screen
        );
        assert!(owned.is_some(), "laid out for the scene view's size");
        tools.view = Some(tools.take_view(&core, map, &core.editor_camera.desc()));
        let mut owned = None;
        assert_eq!(
            inspector_layout(&core, &tools, &mut owned).screen,
            map.screen
        );
        assert!(owned.is_none(), "the cached layout is reused");
    }

    #[test]
    fn the_rect_inspector_does_not_rewrite_out_of_range_values() {
        let (_dir, mut core) = ui_project();
        let panel = core.create_ui(crate::core::UiPreset::Panel, None).unwrap();
        let mut rect = UiRect {
            size: Vec2::new(2.0e6, 10.0),
            anchor_min: Vec2::new(-0.5, 0.0),
            anchor_max: Vec2::new(1.5, 1.0),
            rotation: 50_000.0,
            z_order: 20_000,
            ..UiRect::default()
        };
        let before = rect.clone();
        let layout = core.ui_layout(Vec2::new(1280.0, 720.0), 1.0);
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(Default::default(), |u| {
                assert!(!rect_body(u, &core, &layout, panel, &mut rect));
                // The rows of the collapsed section use the same drag value.
                let mut anchor = -0.5;
                assert!(!drag_unclamped(u, &mut anchor, 0.005, 0.0..=1.0));
                assert_eq!(anchor, -0.5);
            });
            out.textures_delta.clear();
        }
        assert_eq!(rect, before);
    }

    #[test]
    fn drags_own_their_undo_step() {
        let (_dir, mut core) = ui_project();
        let mut ui = UiState::default();
        let panel = core.create_ui(crate::core::UiPreset::Panel, None).unwrap();
        core.selection.set(Some(panel));
        let r = Rect2::from_min_size(Vec2::ZERO, Vec2::ONE);
        let drag = |h| RectDrag {
            entity: panel,
            handle: h,
            start_rect: r,
            start_pointer: Vec2::ZERO,
            current: r,
            owns_edit: false,
        };
        let nudge = |core: &mut EditorCore| {
            core.world.get_mut::<UiRect>(panel).unwrap().position.x += 5.0;
        };
        // Another tool's open step is neither joined nor closed by the drag.
        core.begin_edit("Other tool");
        start_drag(&mut core, &mut ui, drag(Handle::Move));
        let d = ui.ui_tools.drag.clone().unwrap();
        assert!(!d.owns_edit && !drag_alive(&core, &d));
        ui.ui_tools.finish_drag(&mut core);
        assert!(core.is_editing(), "the other step stays open");
        nudge(&mut core);
        core.end_edit();
        assert_eq!(core.history.undo_label(), Some("Other tool"));
        // A normal drag is one step under its own label.
        start_drag(&mut core, &mut ui, drag(Handle::Right));
        assert!(drag_alive(&core, ui.ui_tools.drag.as_ref().unwrap()));
        nudge(&mut core);
        ui.ui_tools.finish_drag(&mut core);
        assert!(!core.is_editing() && ui.ui_tools.drag.is_none());
        assert_eq!(core.history.undo_label(), Some("Resize UI element"));
        // Undo mid-drag closes (and undoes) the step: the drag must stop writing.
        start_drag(&mut core, &mut ui, drag(Handle::Move));
        nudge(&mut core);
        core.undo().unwrap();
        assert!(!drag_alive(&core, ui.ui_tools.drag.as_ref().unwrap()));
        ui.ui_tools.finish_drag(&mut core);
        assert!(!core.is_editing());
    }

    #[test]
    fn anchor_presets_run_as_commands() {
        let (_dir, mut core) = ui_project();
        let mut ui = UiState::default();
        let ctx = egui::Context::default();
        let panel = core.create_ui(crate::core::UiPreset::Panel, None).unwrap();
        let cmd = Command::UiAnchorPreset(AnchorPreset::TopLeft, false, false);
        assert!(!cmd.enabled(&core), "nothing selected");
        core.selection.set(Some(panel));
        assert!(cmd.enabled(&core));
        ui.ui_tools.map = Some(ViewMap::new(
            Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 450.0)),
            (800, 450),
            1.0,
        ));
        super::super::commands::run(cmd, &ctx, &mut core, &mut ui);
        let r = (*core.world.get::<UiRect>(panel).unwrap()).clone();
        assert_eq!((r.anchor_min, r.anchor_max), (Vec2::ZERO, Vec2::ZERO));
        assert_eq!(core.history.undo_label(), Some("Anchor preset"));
        // A slider's handle follows its value: presets are unavailable.
        let slider = core.create_ui(crate::core::UiPreset::Slider, None).unwrap();
        let handle = core.world.get::<UiSlider>(slider).unwrap().handle;
        core.selection.set(Some(handle));
        assert!(!cmd.enabled(&core));
    }

    #[test]
    fn handles_work_on_tilted_world_canvases() {
        let (_dir, mut core) = ui_project();
        let canvas = core
            .create_ui(crate::core::UiPreset::WorldCanvas, None)
            .unwrap();
        let panel = core.world.children(canvas)[0];
        core.edit("tilt", |w, _| {
            let mut t = w.get_mut::<ember_runtime::core::Transform>(canvas).unwrap();
            t.rotation = Quat::from_rotation_y(0.9);
            Ok(())
        })
        .unwrap();
        // The panel fills the canvas: make it smaller so it can move inside it.
        core.edit("shrink", |w, _| {
            *w.get_mut::<UiRect>(panel).unwrap() =
                UiRect::centered(Vec2::ZERO, Vec2::new(200.0, 100.0));
            Ok(())
        })
        .unwrap();
        let screen = Vec2::new(1280.0, 720.0);
        let camera = core.editor_camera.desc();
        let relayout = move |c: &EditorCore| c.ui_layout_with(screen, 1.0, &camera);
        let l = relayout(&core);
        let i = l.index_of(panel).expect("visible");
        let f = edit_frame(&l, i).expect("handles on a tilted canvas");
        let q = f.space.quad(f.rect).unwrap();
        // Perspective: the projected quad is not a rectangle, yet its corners are handles.
        assert_eq!(handle_hit(q, q[2], 6.0), Some(Handle::BottomRight));
        // Moving the panel keeps the point under the pointer under the pointer.
        let c = f.space.to_screen(f.rect.center()).unwrap();
        let to = c + Vec2::new(30.0, -12.0);
        let l = drag_on_screen(&mut core, &l, panel, Handle::Move, c, to, relayout);
        let f2 = edit_frame(&l, l.index_of(panel).unwrap()).unwrap();
        let now = f2.space.to_screen(f2.rect.center()).unwrap();
        assert!((now - to).length() < 0.5, "{now} vs {to}");
        assert!(
            (f2.rect.size() - f.rect.size()).length() < 1e-3,
            "a move keeps the size"
        );
        // Dragging the bottom-right corner resizes in canvas units, along the canvas axes.
        let corner = f2.space.quad(f2.rect).unwrap()[2];
        let target = f2
            .space
            .to_screen(f2.rect.max + Vec2::new(40.0, 20.0))
            .unwrap();
        let l = drag_on_screen(
            &mut core,
            &l,
            panel,
            Handle::BottomRight,
            corner,
            target,
            relayout,
        );
        let f3 = edit_frame(&l, l.index_of(panel).unwrap()).unwrap();
        let grown = f3.rect.size() - f2.rect.size();
        assert!((grown - Vec2::new(40.0, 20.0)).length() < 0.1, "{grown}");
    }

    #[test]
    fn missing_handles_are_explained() {
        let (_dir, mut core) = ui_project();
        let canvas = core
            .create_ui(crate::core::UiPreset::WorldCanvas, None)
            .unwrap();
        let panel = core.world.children(canvas)[0];
        // Turned edge-on to a camera level with it: no handles.
        core.edit("turn", |w, _| {
            let mut t = w.get_mut::<ember_runtime::core::Transform>(canvas).unwrap();
            t.translation = Vec3::new(0.0, 2.0, 0.0);
            t.rotation = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
            Ok(())
        })
        .unwrap();
        let camera = CameraDesc::look_at(
            Vec3::new(0.0, 2.0, 6.0),
            Vec3::new(0.0, 2.0, 0.0),
            1.0,
            0.1,
            100.0,
        );
        let l = core.ui_layout_with(Vec2::new(1280.0, 720.0), 1.0, &camera);
        let i = l.index_of(panel).expect("laid out edge-on");
        assert!(edit_frame(&l, i).is_none(), "edge-on");
        assert!(no_handles_reason(&l, i).contains("edge-on"));
        // Inside a layout group: placed by the layout.
        let list = core
            .create_ui(crate::core::UiPreset::VerticalLayout, None)
            .unwrap();
        let button = core
            .create_ui(crate::core::UiPreset::Button, Some(list))
            .unwrap();
        let l = core.ui_layout(Vec2::new(1280.0, 720.0), 1.0);
        let i = l.index_of(button).unwrap();
        assert!(no_handles_reason(&l, i).contains("layout"));
    }

    #[test]
    fn titles_and_icons_cover_every_ui_component() {
        // Every engine component whose name starts with `ui_`.
        let names: Vec<&str> = ember_runtime::core::ComponentKind::ALL
            .iter()
            .map(|k| k.name())
            .filter(|n| n.starts_with("ui_"))
            .collect();
        assert!(names.len() >= 15 && names.contains(&"ui_dropdown"));
        for name in names {
            let (title, icon, cat, desc) = component_info(name).unwrap_or_else(|| panic!("{name}"));
            assert!(!title.is_empty() && !icon.is_empty() && !desc.is_empty());
            assert_eq!(cat, "Game UI");
            assert!(
                ember_runtime::core::ComponentKind::from_name(name).is_some(),
                "{name}"
            );
        }
        assert!(component_info("nav_agent").is_none());
    }
}
