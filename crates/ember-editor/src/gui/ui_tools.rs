//! Game UI tools of the editor GUI: rect handles in the scene view, the anchor preset grid,
//! the UI Rect inspector, picking UI elements by clicking them, and the titles and icons of
//! the UI components.
//!
//! The scene view lays the UI out exactly as the game will at the view's size, with
//! world-space canvases projected by the *editor* camera, so the outlines and handles sit on
//! what the edit-mode preview draws (see `gui::mod`, which renders the preview with the same
//! parameters through [`ViewMap`]). Dragging a handle computes the element's new `ui_rect`
//! with [`EditorCore::ui_rect_for`], the same solver behind the `ui.set_rect` RPC method,
//! applies it live, and records the whole drag as one undo step. Everything that can be
//! decided without egui (handle hit testing, drag arithmetic, snapping, preset matching) is
//! a plain function with unit tests.

use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Ui};
use ember_runtime::core::glam::{Affine2, Vec2};
use ember_runtime::core::scene::EntityRecord;
use ember_runtime::core::ui::{
    UiButton, UiCanvas, UiImage, UiLayout, UiRect, UiScrollView, UiSlider, UiText, UiTextField,
    UiToggle,
};
use ember_runtime::core::{EntityId, World};
use ember_runtime::ui::layout::{AnchorPreset, ComputedLayout, Rect2};

use super::commands::Command;
use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::EditorCore;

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

/// The handle of rect `r` under point `p` (same space), within `grab` of an edge. Corners
/// win over edges, edges over the inside; on a rect too small to grab its edges apart, the
/// inside wins so it can still be moved.
pub fn handle_hit(r: Rect2, p: Vec2, grab: f32) -> Option<Handle> {
    if !(p.is_finite() && r.min.is_finite() && r.max.is_finite()) {
        return None;
    }
    let size = r.size();
    let tiny = size.x < grab * 3.0 || size.y < grab * 3.0;
    if tiny && r.contains(p) {
        return Some(Handle::Move);
    }
    for (h, q) in handle_points(r) {
        if h.is_corner() && (p - q).abs().max_element() <= grab {
            return Some(h);
        }
    }
    let within_y = p.y >= r.min.y - grab && p.y <= r.max.y + grab;
    let within_x = p.x >= r.min.x - grab && p.x <= r.max.x + grab;
    if within_y && (p.x - r.min.x).abs() <= grab {
        return Some(Handle::Left);
    }
    if within_y && (p.x - r.max.x).abs() <= grab {
        return Some(Handle::Right);
    }
    if within_x && (p.y - r.min.y).abs() <= grab {
        return Some(Handle::Top);
    }
    if within_x && (p.y - r.max.y).abs() <= grab {
        return Some(Handle::Bottom);
    }
    r.contains(p).then_some(Handle::Move)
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

/// Rounds a rect's position and size to multiples of `step` canvas units (`step <= 0`
/// leaves it unchanged).
pub fn snap_rect(rect: &mut UiRect, step: f32) {
    if !(step.is_finite() && step > 0.0) {
        return;
    }
    let snap = |v: f32| (v / step).round() * step;
    rect.position = Vec2::new(snap(rect.position.x), snap(rect.position.y));
    rect.size = Vec2::new(snap(rect.size.x), snap(rect.size.y));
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

/// The screen rect handles operate on for node `i`: its rect before its own rotation and
/// scale, mapped through its ancestors and canvas. `None` when that is not an upright
/// rectangle on screen (a rotated parent, a tilted world-space canvas), where axis handles
/// would not match what moves.
pub fn edit_rect(l: &ComputedLayout, i: usize) -> Option<Rect2> {
    let n = l.nodes.get(i)?;
    let parent = n.parent.map_or(Affine2::IDENTITY, |p| l.nodes[p].xform);
    let map = l.canvases.get(n.canvas)?.map;
    let mut pts = [Vec2::ZERO; 4];
    for (k, c) in n.rect.corners().into_iter().enumerate() {
        pts[k] = map.to_screen(parent.transform_point2(c))?;
    }
    let [tl, tr, br, bl] = pts;
    let tol = 0.5;
    let upright = (tl.y - tr.y).abs() < tol
        && (bl.y - br.y).abs() < tol
        && (tl.x - bl.x).abs() < tol
        && (tr.x - br.x).abs() < tol
        && tl.x <= tr.x + tol
        && tl.y <= bl.y + tol;
    upright.then(|| Rect2::bounding(&pts))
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

/// An active handle drag.
#[derive(Clone, Debug, PartialEq)]
pub struct RectDrag {
    /// The element.
    pub entity: EntityId,
    /// The dragged handle.
    pub handle: Handle,
    /// The element's edit rect when the drag started (layout pixels).
    pub start_rect: Rect2,
    /// Pointer position when the drag started (layout pixels).
    pub start_pointer: Vec2,
    /// The rect at the last update (drawn instead of the stale layout).
    pub current: Rect2,
}

/// Scene-view state of the UI tools.
#[derive(Debug, Default)]
pub struct UiToolsState {
    /// Handle drag in progress.
    pub drag: Option<RectDrag>,
    /// Handle under the pointer.
    pub hovered: Option<Handle>,
}

/// Is `id` a UI element placed inside a canvas (as opposed to a canvas root or a 3D
/// object)? Its 3D gizmo is replaced by rect handles.
pub fn is_ui_element(world: &World, id: EntityId) -> bool {
    world.has::<UiRect>(id) && ember_runtime::bindings_ui::canvas_of(world, id).is_some()
}

/// Does the element draw something (so clicking it in the view should select it)?
fn has_visual(world: &World, id: EntityId) -> bool {
    world.has::<UiImage>(id)
        || world.has::<UiText>(id)
        || ember_runtime::ui::is_widget(world, id)
        || world.has::<UiScrollView>(id)
}

/// The UI element a click at layout pixel `p` selects: the topmost element that draws
/// something there, except that a click on a widget's part (a button's label, a slider's
/// handle) selects the widget first, and a second click drills down to the part (the way a
/// click on a model selects the model before its pieces).
pub fn pick(world: &World, l: &ComputedLayout, p: Vec2, selected: &[EntityId]) -> Option<EntityId> {
    let i = l.hit_test(p, |n| has_visual(world, n.entity))?;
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

/// Lays the active world's UI out for the scene view.
pub fn layout_for_view(core: &EditorCore, map: &ViewMap) -> ComputedLayout {
    core.ui_layout_with(map.screen, map.dpi, &core.editor_camera.desc())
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
    // A drag ends when its element is no longer the primary selection.
    if let Some(d) = &ui.ui_tools.drag
        && (primary != Some(d.entity) || node.is_none())
    {
        ui.ui_tools.drag = None;
        core.end_edit();
    }
    let Some((id, i)) = node else {
        ui.ui_tools.hovered = None;
        return false;
    };
    let n = &l.nodes[i];
    let editable = !n.controlled;
    let rect = editable.then(|| edit_rect(l, i)).flatten();

    // Parent rect (dashed) and anchor markers.
    let parent_rect = n.parent.map_or_else(
        || {
            l.canvases
                .get(n.canvas)
                .and_then(|c| full_canvas_rect(l, c))
        },
        |p| edit_rect(l, p),
    );
    if let Some(pr) = parent_rect {
        let r = map.rect_to_points(pr);
        let pts = [
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            r.left_bottom(),
            r.left_top(),
        ];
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
                anchor_marker(painter, map.to_points(pr.at(a)), corner);
            }
        }
    }

    // Hover.
    let pointer_px = input.pointer.map(|p| map.to_px(p));
    ui.ui_tools.hovered = None;
    if ui.ui_tools.drag.is_none()
        && !input.modifiers.alt
        && let (Some(r), Some(p)) = (rect, pointer_px)
        && input.response.hovered()
    {
        ui.ui_tools.hovered = handle_hit(r, p, grab);
    }

    // Start a drag.
    if ui.ui_tools.drag.is_none()
        && input.response.drag_started_by(egui::PointerButton::Primary)
        && !input.modifiers.alt
        && let (Some(r), Some(origin)) = (rect, input.press_origin.or(input.pointer))
    {
        let start = map.to_px(origin);
        if let Some(h) = handle_hit(r, start, grab) {
            core.begin_edit(h.label());
            ui.ui_tools.drag = Some(RectDrag {
                entity: id,
                handle: h,
                start_rect: r,
                start_pointer: start,
                current: r,
            });
        }
    }

    // Apply the drag while the button is held.
    let mut readout = None;
    if let Some(d) = &mut ui.ui_tools.drag {
        if input.primary_down
            && let Some(p) = pointer_px
        {
            let mods = DragMods {
                symmetric: input.modifiers.alt,
                keep_aspect: input.modifiers.shift,
            };
            let target = drag_rect(d.start_rect, d.handle, p - d.start_pointer, mods);
            match core.ui_rect_for(l, d.entity, target) {
                Ok(mut new_rect) => {
                    if input.snap {
                        snap_rect(&mut new_rect, 10.0);
                    } else {
                        snap_rect(&mut new_rect, 1.0);
                    }
                    let _ = core.world.insert(d.entity, new_rect);
                    d.current = target;
                    let scale = l.canvases.get(n.canvas).map_or(1.0, |c| c.scale.max(1e-6));
                    readout = Some((p, target.size() / scale));
                }
                Err(e) => log::debug!("ui handle drag: {e}"),
            }
        }
        if !input.primary_down {
            ui.ui_tools.drag = None;
            core.end_edit();
        }
    }

    // Outline (as drawn, including rotation) and handles.
    let outline = match &ui.ui_tools.drag {
        Some(d) => {
            let r = map.rect_to_points(d.current);
            vec![
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
            ]
        }
        None => l
            .screen_corners(i)
            .map(|c| c.iter().map(|p| map.to_points(*p)).collect())
            .unwrap_or_default(),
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
    let handle_rect = ui.ui_tools.drag.as_ref().map(|d| d.current).or(rect);
    if let Some(r) = handle_rect {
        let active = ui
            .ui_tools
            .drag
            .as_ref()
            .map(|d| d.handle)
            .or(ui.ui_tools.hovered);
        for (h, q) in handle_points(r) {
            let p = map.to_points(q);
            let hot = active == Some(h);
            painter.rect(
                Rect::from_center_size(p, egui::vec2(7.0, 7.0)),
                CornerRadius::same(1),
                if hot { PALETTE.accent } else { Color32::WHITE },
                Stroke::new(1.0, PALETTE.accent),
                egui::StrokeKind::Middle,
            );
        }
        // Pivot.
        if let Some(ur) = core.active_world().get::<UiRect>(id) {
            let pivot = r.at(ur.pivot);
            painter.circle_stroke(map.to_points(pivot), 4.0, Stroke::new(1.5, PALETTE.axis_z));
        }
    } else if outline.len() == 4
        && let Some(p) = input.pointer
        && Rect::from_points(&outline).contains(p)
    {
        // Explain the missing handles while the pointer is over the element.
        let why = if n.controlled {
            "Placed by its parent's layout: size it with a UI Layout Element"
        } else {
            "Inside a rotated parent: edit its rect in the Inspector"
        };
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

/// The whole-canvas rect on screen, for a canvas that maps upright.
fn full_canvas_rect(
    _l: &ComputedLayout,
    c: &ember_runtime::ui::layout::CanvasInfo,
) -> Option<Rect2> {
    let a = c.map.to_screen(Vec2::ZERO)?;
    let b = c.map.to_screen(c.size)?;
    let tr = c.map.to_screen(Vec2::new(c.size.x, 0.0))?;
    ((a.y - tr.y).abs() < 0.5).then(|| Rect2 {
        min: a.min(b),
        max: a.max(b),
    })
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
            c |= widgets::drag_f32(u, x, speed, range.clone()).changed();
        }
        c
    })
}

/// The UI Rect inspector body. Anchor presets keep the on-screen rect (computed for the
/// editor's reference game view, see [`EditorCore::ui_default_screen`]).
pub fn rect_body(u: &mut Ui, core: &EditorCore, id: EntityId, rect: &mut UiRect) -> bool {
    let mut c = false;
    let screen = core.ui_default_screen();
    let layout = core.ui_layout(screen, core.ui_default_dpi());
    let node = layout.node(id);
    if node.is_some_and(|n| n.controlled) {
        widgets::hint(
            u,
            "Placed by the parent's Layout Group: its anchors and size come from there (use a Layout Element to change its size).",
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
                picked = anchor_button(u, ("anchors", id.0), current);
                u.label(
                    egui::RichText::new(current.map_or("Custom".to_string(), preset_label))
                        .color(PALETTE.text_dim),
                );
            });
        },
    );
    if let Some((preset, set_pivot, snap)) = picked {
        match core.ui_anchor_preset_rect(&layout, id, preset, set_pivot, snap) {
            Ok(r) => {
                *rect = r;
                c = true;
            }
            Err(_) => {
                // Not laid out (hidden, or outside a canvas): set the anchors only.
                let (a, b) = preset.anchors();
                rect.anchor_min = a;
                rect.anchor_max = b;
                if set_pivot {
                    rect.pivot = preset.pivot();
                }
                c = true;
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
            |u| widgets::drag_f32(u, &mut rect.rotation, 0.5, -36000.0..=36000.0).changed(),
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
                u.add(egui::DragValue::new(&mut rect.z_order).range(-10000..=10000))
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
    id: EntityId,
    kind: &str,
    rec: &mut EntityRecord,
) -> Option<bool> {
    match kind {
        "ui_rect" => rec.ui_rect.as_mut().map(|r| rect_body(u, core, id, r)),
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
/// selected element), under the transform tools.
pub fn overlay(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    rect: Rect,
    map: &ViewMap,
) {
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
    let mut picked = None;
    let mut native = false;
    egui::Area::new(egui::Id::unique("viewport_ui_tools"))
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
                    a.menu_button(format!("{}  {label}", icons::ANCHOR), |m| {
                        picked = anchor_grid(m, current);
                        if picked.is_some() {
                            m.close();
                        }
                    })
                    .response
                    .on_hover_text(
                        "Anchor presets (Shift: also set pivot, Alt: also set position)",
                    );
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
    if let Some((preset, set_pivot, snap)) = picked {
        let r = core.ui_anchor_preset(id, preset, set_pivot, snap, map.screen, map.dpi);
        ui.report(r, |_| format!("Anchors: {}", preset_label(preset)));
    }
    if native {
        set_native_size(core, ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect2 {
        Rect2::from_min_size(Vec2::new(x, y), Vec2::new(w, h))
    }

    #[test]
    fn handles_are_hit_by_priority() {
        let rect = r(100.0, 100.0, 200.0, 100.0);
        assert_eq!(
            handle_hit(rect, Vec2::new(101.0, 99.0), 6.0),
            Some(Handle::TopLeft)
        );
        assert_eq!(
            handle_hit(rect, Vec2::new(300.0, 200.0), 6.0),
            Some(Handle::BottomRight)
        );
        assert_eq!(
            handle_hit(rect, Vec2::new(200.0, 97.0), 6.0),
            Some(Handle::Top)
        );
        assert_eq!(
            handle_hit(rect, Vec2::new(304.0, 150.0), 6.0),
            Some(Handle::Right)
        );
        assert_eq!(
            handle_hit(rect, Vec2::new(150.0, 150.0), 6.0),
            Some(Handle::Move)
        );
        assert_eq!(handle_hit(rect, Vec2::new(50.0, 150.0), 6.0), None);
        assert_eq!(handle_hit(rect, Vec2::new(f32::NAN, 150.0), 6.0), None);
        // A tiny rect is moved, not resized.
        let tiny = r(10.0, 10.0, 8.0, 8.0);
        assert_eq!(
            handle_hit(tiny, Vec2::new(11.0, 11.0), 6.0),
            Some(Handle::Move)
        );
        assert_eq!(
            handle_hit(tiny, Vec2::new(5.0, 11.0), 6.0),
            Some(Handle::TopLeft)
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
        let mut rect = UiRect {
            position: Vec2::new(12.4, -7.6),
            size: Vec2::new(99.5, 31.0),
            ..UiRect::default()
        };
        snap_rect(&mut rect, 10.0);
        assert_eq!(rect.position, Vec2::new(10.0, -10.0));
        assert_eq!(rect.size, Vec2::new(100.0, 30.0));
        let before = rect.clone();
        snap_rect(&mut rect, 0.0);
        snap_rect(&mut rect, f32::NAN);
        assert_eq!(rect, before);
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
        // The edit rect of an upright element is its screen rect.
        let i = l.index_of(button).unwrap();
        assert_eq!(edit_rect(&l, i), Some(l.screen_rect(i)));
        assert_eq!(
            preset_of(&world.get::<UiRect>(button).unwrap()),
            Some(AnchorPreset::Center)
        );
        assert_eq!(entity_icon(world, button), Some(icons::CURSOR_CLICK));
        assert_eq!(entity_icon(world, canvas), Some(icons::SQUARES_FOUR));
    }

    #[test]
    fn rotated_parents_have_no_edit_rect() {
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
        let l = core.ui_layout(Vec2::new(1920.0, 1080.0), 1.0);
        // The panel's own rotation does not matter (handles act on its unrotated rect), its
        // child's rotated parent does.
        assert!(edit_rect(&l, l.index_of(panel).unwrap()).is_some());
        assert!(edit_rect(&l, l.index_of(text).unwrap()).is_none());
    }

    #[test]
    fn titles_and_icons_cover_every_ui_component() {
        for name in [
            "ui_canvas",
            "ui_rect",
            "ui_image",
            "ui_text",
            "ui_button",
            "ui_toggle",
            "ui_slider",
            "ui_text_field",
            "ui_scroll_view",
            "ui_layout",
            "ui_layout_element",
            "ui_content_fit",
            "ui_group",
            "ui_navigation",
        ] {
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
