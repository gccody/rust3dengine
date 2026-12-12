//! Draw-to-create: drag a footprint on a surface, let go and move the
//! mouse to pull the height, click to finish (SketchUp, ProBuilder's shape
//! tool, Unreal's box brush drawing). Boxes, walls, platforms, ramps,
//! stairs and cylinders, snapped to the grid, with exact sizes typed while
//! drawing (Tab between width, depth and height, Enter creates) and Esc
//! to cancel. The new object is one undo step.
//!
//! Testers placed a default piece and then fought the scale and handles to
//! get the size they had in mind. Drawing puts it where the mouse is, at
//! the size it is drawn. Walls, platforms, ramps and stairs become
//! parametric blockout pieces (their size stays editable without
//! stretching steps); boxes and cylinders become editable meshes ready for
//! face edits. The footprint and placement maths are plain functions
//! tested below.
//!
//! Each shape remembers the sizes the drag does not decide (a wall's
//! thickness and height, a ramp's width, every shape's height): typed once,
//! they are filled in for the next one of that shape until cleared, and
//! Enter on a bare footprint uses the shape's last height. A level built
//! from 0.3 m walls 2.8 m high is drawn wall after wall without typing the
//! same numbers again (ProBuilder and SketchUp keep their last values the
//! same way).

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Stroke};
use ember_runtime::core::glam::{Quat, Vec2, Vec3};
use ember_runtime::core::{Blockout, BlockoutShape, EditableMesh, EntityId, Transform};
use ember_runtime::renderer::CameraDesc;

use super::icons;
use super::state::UiState;
use super::theme::PALETTE;
use crate::camera::{screen_ray, world_to_screen};
use crate::core::EditorCore;
use crate::gizmo::{closest_line_param, ray_plane};

/// The smallest drawn size (m): thinner footprints count as a line.
pub const MIN_SIZE: f32 = 0.05;
/// Wall thickness when a wall is drawn as a line (m).
pub const LINE_WALL_THICKNESS: f32 = 0.2;
/// Ramp and stair width when drawn as a line (m).
pub const LINE_WIDTH: f32 = 2.0;
/// Sides of a drawn cylinder.
pub const CYLINDER_SIDES: u32 = 16;

/// What the tool draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DrawShape {
    /// A box (an editable mesh).
    #[default]
    Box,
    /// A wall piece: drawn along its length.
    Wall,
    /// A platform piece.
    Platform,
    /// A ramp piece rising in the drag direction.
    Ramp,
    /// A flight of stairs rising in the drag direction.
    Stairs,
    /// A cylinder (an editable mesh).
    Cylinder,
}

impl DrawShape {
    /// Every shape, in menu order.
    pub const ALL: [DrawShape; 6] = [
        DrawShape::Box,
        DrawShape::Wall,
        DrawShape::Platform,
        DrawShape::Ramp,
        DrawShape::Stairs,
        DrawShape::Cylinder,
    ];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            DrawShape::Box => "Box",
            DrawShape::Wall => "Wall",
            DrawShape::Platform => "Platform",
            DrawShape::Ramp => "Ramp",
            DrawShape::Stairs => "Stairs",
            DrawShape::Cylinder => "Cylinder",
        }
    }

    /// The names of the three typed sizes (across, along the drag, up).
    pub fn field_names(self) -> [&'static str; 3] {
        match self {
            DrawShape::Wall => ["Thick", "Length", "H"],
            DrawShape::Ramp | DrawShape::Stairs => ["W", "Length", "H"],
            _ => ["W", "D", "H"],
        }
    }

    /// Does the shape turn to follow the drag (walls, ramps, stairs)?
    pub fn follows_drag(self) -> bool {
        matches!(self, DrawShape::Wall | DrawShape::Ramp | DrawShape::Stairs)
    }

    /// Its position in [`DrawShape::ALL`].
    pub fn index(self) -> usize {
        DrawShape::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    /// Which typed sizes are kept for the next shape of this kind: those the
    /// drag does not decide (across for shapes drawn along a line, height
    /// for all).
    pub fn remembers(self) -> [bool; 3] {
        [self.follows_drag(), false, true]
    }

    /// The height a footprint gets when Enter finishes it before a height
    /// was pulled.
    pub fn default_height(self) -> f32 {
        match self {
            DrawShape::Platform => 0.5,
            DrawShape::Wall => 3.0,
            _ => 1.0,
        }
    }
}

/// A drawn shape: where it stands and how big it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    /// The middle of its footprint (world).
    pub base: Vec3,
    /// Turn about +Y: local +Z points along the drag.
    pub yaw: f32,
    /// Size across the drag (local X).
    pub across: f32,
    /// Size along the drag (local Z).
    pub along: f32,
    /// Height.
    pub height: f32,
}

impl Drawn {
    /// The sizes in field order (across, along, height).
    pub fn sizes(&self) -> [f32; 3] {
        [self.across, self.along, self.height]
    }

    /// With typed sizes (`None` keeps the drawn one).
    pub fn with_sizes(mut self, typed: [Option<f32>; 3]) -> Self {
        if let Some(v) = typed[0] {
            self.across = v;
        }
        if let Some(v) = typed[1] {
            self.along = v;
        }
        if let Some(v) = typed[2] {
            self.height = v;
        }
        self
    }
}

/// The footprint from `a` to `b` (both on the drawing plane): axis-aligned
/// boxes, platforms and cylinders; walls run from `a` to `b` as a line at
/// any angle (the way a wall tool draws a centre line), [`LINE_WALL_THICKNESS`]
/// thick unless one is typed; ramps and stairs along the longer side of the
/// drag, rising towards `b`, [`LINE_WIDTH`] wide when the drag is thinner
/// than [`MIN_SIZE`].
pub fn footprint(shape: DrawShape, a: Vec3, b: Vec3, height: f32) -> Drawn {
    let d = b - a;
    let mid = (a + b) * 0.5;
    if shape == DrawShape::Wall {
        let flat = Vec2::new(d.x, d.z);
        let length = flat.length();
        return Drawn {
            base: Vec3::new(mid.x, a.y, mid.z),
            // Local +Z turned onto the line (along +Z while it has no
            // length yet).
            yaw: if length > 0.0 { d.x.atan2(d.z) } else { 0.0 },
            across: LINE_WALL_THICKNESS,
            along: length,
            height,
        };
    }
    if !shape.follows_drag() {
        return Drawn {
            base: Vec3::new(mid.x, a.y, mid.z),
            yaw: 0.0,
            across: d.x.abs(),
            along: d.z.abs(),
            height,
        };
    }
    let along_x = d.x.abs() >= d.z.abs();
    let (along, across, dir) = if along_x {
        (d.x.abs(), d.z.abs(), Vec3::X * d.x.signum())
    } else {
        (d.z.abs(), d.x.abs(), Vec3::Z * d.z.signum())
    };
    let across = if across < MIN_SIZE {
        LINE_WIDTH
    } else {
        across
    };
    Drawn {
        base: Vec3::new(mid.x, a.y, mid.z),
        // Local +Z turned onto `dir`.
        yaw: dir.x.atan2(dir.z),
        across,
        along,
        height,
    }
}

/// What a drawn shape creates.
#[derive(Clone, Debug, PartialEq)]
pub enum Created {
    /// A parametric blockout piece at a transform.
    Piece(BlockoutShape, Transform),
    /// An editable mesh object (name, mesh, transform).
    Mesh(&'static str, EditableMesh, Transform),
}

/// The object `drawn` makes, or why it cannot (sizes out of range).
pub fn created(shape: DrawShape, drawn: &Drawn) -> Result<Created, String> {
    let Drawn {
        base,
        yaw,
        across,
        along,
        height,
    } = *drawn;
    for (name, v) in [("width", across), ("depth", along), ("height", height)] {
        if !v.is_finite() || v < MIN_SIZE * 0.5 {
            return Err(format!("the {name} is too small to build ({v:.3} m)"));
        }
    }
    let rotation = Quat::from_rotation_y(yaw);
    let piece = |s: BlockoutShape, rotation: Quat| -> Result<Created, String> {
        crate::core::blockout::validate(&s)?;
        // Put the piece's footprint centre on the drawn one, whatever its
        // pivot.
        let (lo, hi) = super::blockout_handles::local_box(&Blockout::new(s));
        let local = Vec3::new((lo.x + hi.x) * 0.5, lo.y, (lo.z + hi.z) * 0.5);
        let t = Transform {
            translation: base - rotation * local,
            rotation,
            scale: Vec3::ONE,
        };
        Ok(Created::Piece(s, t))
    };
    match shape {
        DrawShape::Platform => piece(
            BlockoutShape::Platform {
                width: across,
                depth: along,
                height,
            },
            rotation,
        ),
        // Walls run along their local X: a quarter turn puts that along
        // the drag.
        DrawShape::Wall => piece(
            BlockoutShape::Wall {
                length: along,
                height,
                thickness: across,
                opening_width: 0.0,
                opening_height: 0.0,
                sill: 0.0,
                offset: 0.0,
            },
            rotation * Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
        ),
        DrawShape::Ramp => piece(
            BlockoutShape::Ramp {
                height,
                length: along,
                width: across,
            },
            rotation,
        ),
        DrawShape::Stairs => piece(
            BlockoutShape::Stairs {
                height,
                length: along,
                width: across,
                steps: 0,
            },
            rotation,
        ),
        DrawShape::Box => Ok(Created::Mesh(
            "Box",
            EditableMesh::cuboid(
                Vec3::new(-across * 0.5, 0.0, -along * 0.5),
                Vec3::new(across * 0.5, height, along * 0.5),
            ),
            Transform::from_translation(base),
        )),
        DrawShape::Cylinder => Ok(Created::Mesh(
            "Cylinder",
            EditableMesh::cylinder(Vec2::new(across * 0.5, along * 0.5), height, CYLINDER_SIDES),
            Transform::from_translation(base),
        )),
    }
}

/// The world-space wireframe of what `drawn` would create (for the
/// preview), as line segments.
pub fn preview_lines(shape: DrawShape, drawn: &Drawn) -> Vec<(Vec3, Vec3)> {
    let flat = Drawn {
        height: drawn.height.max(0.001),
        ..*drawn
    };
    let mesh_and_t = match created(shape, &flat) {
        Ok(Created::Mesh(_, mesh, t)) => Some((mesh, t)),
        Ok(Created::Piece(s, t)) => crate::core::mesh_edit::convert::blockout(&Blockout::new(s))
            .ok()
            .map(|m| (m, t)),
        Err(_) => None,
    };
    match mesh_and_t {
        Some((mesh, t)) => {
            let m = t.to_affine();
            mesh.edges()
                .into_iter()
                .map(|[a, b]| {
                    (
                        m.transform_point3(mesh.vertices[a as usize]),
                        m.transform_point3(mesh.vertices[b as usize]),
                    )
                })
                .collect()
        }
        None => {
            // Just the footprint rectangle.
            let r = Quat::from_rotation_y(drawn.yaw);
            let (x, z) = (drawn.across * 0.5, drawn.along * 0.5);
            let c = [
                Vec3::new(-x, 0.0, -z),
                Vec3::new(x, 0.0, -z),
                Vec3::new(x, 0.0, z),
                Vec3::new(-x, 0.0, z),
            ]
            .map(|p| drawn.base + r * p);
            (0..4).map(|i| (c[i], c[(i + 1) % 4])).collect()
        }
    }
}

/// Rounds `v` to the step `step` (unchanged without snapping).
fn snapped(v: f32, step: Option<f32>) -> f32 {
    match step {
        Some(s) if s > 0.0 => (v / s).round() * s,
        _ => v,
    }
}

/// A point on the drawing plane snapped to the grid in X and Z.
pub fn snap_xz(p: Vec3, step: Option<f32>) -> Vec3 {
    Vec3::new(snapped(p.x, step), p.y, snapped(p.z, step))
}

/// The height the cursor ray `ray` points at above the corner `corner`
/// (the closest point of the vertical line there), snapped, at least
/// [`MIN_SIZE`].
pub fn pulled_height(corner: Vec3, ray: (Vec3, Vec3), step: Option<f32>) -> Option<f32> {
    let t = closest_line_param(corner, Vec3::Y, ray.0, ray.1)?;
    let h = snapped(t, step);
    Some(h.max(step.unwrap_or(MIN_SIZE).max(MIN_SIZE)))
}

// --------------------------------------------------------------- the tool

/// What the tool is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    /// Waiting for a drag on a surface.
    #[default]
    Idle,
    /// Dragging the footprint from `a` (the press) to `b`.
    Footprint {
        /// Where the drag began (snapped).
        a: Vec3,
        /// Where the cursor is (snapped).
        b: Vec3,
    },
    /// Pulling the height; a click finishes.
    Height {
        /// The footprint's first corner.
        a: Vec3,
        /// Its opposite corner.
        b: Vec3,
        /// The height so far.
        height: f32,
    },
}

/// State of the draw tool.
#[derive(Clone, Debug, Default)]
pub struct DrawTool {
    /// The shape being drawn while the tool is on.
    pub shape: Option<DrawShape>,
    /// The shape the tool starts with next time.
    pub last: DrawShape,
    /// What it is doing.
    pub phase: Phase,
    /// Typed sizes (across, along, height); empty: as drawn.
    pub fields: [String; 3],
    /// Focus the first field on the next frame.
    focus_first: bool,
    /// Per shape ([`DrawShape::index`]): the sizes typed last time that it
    /// keeps ([`DrawShape::remembers`]).
    pub memory: [[Option<f32>; 3]; DrawShape::ALL.len()],
    /// Per shape: the height of the last one made.
    pub last_height: [Option<f32>; DrawShape::ALL.len()],
}

impl DrawTool {
    /// The fields a new drawing of `shape` starts with: the sizes it
    /// remembers, the rest empty (as drawn).
    pub fn remembered_fields(&self, shape: DrawShape) -> [String; 3] {
        self.memory[shape.index()].map(|v| v.map(format_size).unwrap_or_default())
    }

    /// Keeps what `shape` remembers of the sizes just used: the typed ones
    /// it keeps ([`DrawShape::remembers`]; an emptied field forgets) and
    /// the height.
    pub fn remember(&mut self, shape: DrawShape, typed: [Option<f32>; 3], height: f32) {
        let keep = shape.remembers();
        let m = &mut self.memory[shape.index()];
        for i in 0..3 {
            m[i] = if keep[i] { typed[i] } else { None };
        }
        self.last_height[shape.index()] = Some(height);
    }

    /// The height Enter gives a footprint of `shape` before one is pulled:
    /// the last one's, else the shape's default.
    pub fn enter_height(&self, shape: DrawShape) -> f32 {
        self.last_height[shape.index()].unwrap_or_else(|| shape.default_height())
    }

    /// Starts over with `shape`'s remembered sizes in the fields.
    pub fn reset_fields(&mut self) {
        self.fields = self
            .shape
            .map(|s| self.remembered_fields(s))
            .unwrap_or_default();
    }
    /// Typed sizes that parse to a usable number.
    pub fn typed(&self) -> [Option<f32>; 3] {
        self.fields
            .clone()
            .map(|t| super::brush_tools::parse_size(&t).filter(|v| *v >= MIN_SIZE * 0.5))
    }

    /// The shape as drawn and typed so far.
    pub fn drawn(&self) -> Option<Drawn> {
        let shape = self.shape?;
        let d = match self.phase {
            Phase::Idle => return None,
            Phase::Footprint { a, b } => footprint(shape, a, b, 0.0),
            Phase::Height { a, b, height } => footprint(shape, a, b, height),
        };
        Some(d.with_sizes(self.typed()))
    }
}

/// Turns the tool on with `shape` (or off when it already draws it).
pub fn toggle(core: &mut EditorCore, ui: &mut UiState, shape: DrawShape) {
    if ui.draw.shape == Some(shape) {
        stop(ui);
        ui.status("Drawing off");
        return;
    }
    if core.is_playing() {
        ui.error("Stop the game to draw new shapes");
        return;
    }
    super::mesh_edit_ui::exit(core, ui);
    ui.view_tools.placing = None;
    ui.view_tools.ruler_on = false;
    ui.draw = DrawTool {
        shape: Some(shape),
        last: shape,
        memory: ui.draw.memory,
        last_height: ui.draw.last_height,
        ..DrawTool::default()
    };
    ui.draw.reset_fields();
    ui.status(format!(
        "Draw {}: drag on a surface for the footprint, let go and move up for the height, click to finish · type sizes, Tab for the next · Esc cancels",
        shape.label()
    ));
}

/// Turns the tool off.
pub fn stop(ui: &mut UiState) {
    let last = ui.draw.shape.unwrap_or(ui.draw.last);
    ui.draw = DrawTool {
        last,
        memory: ui.draw.memory,
        last_height: ui.draw.last_height,
        ..DrawTool::default()
    };
}

/// Esc: cancels the drawing in progress, or turns the tool off. Called
/// before the keymap while the scene has the keyboard (or a size field,
/// which Esc leaves).
pub fn handle_keys(ctx: &egui::Context, ui: &mut UiState) {
    if ui.draw.shape.is_none() {
        return;
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        if ui.draw.phase == Phase::Idle {
            stop(ui);
            ui.status("Drawing off");
        } else {
            ui.draw.phase = Phase::Idle;
            ui.draw.reset_fields();
            ui.status("Drawing cancelled");
        }
    }
}

/// The point on the drawing surface under the view pixel `at`: the
/// nearest surface the ray hits, else the grid plane.
fn surface_point(core: &mut EditorCore, ray: (Vec3, Vec3)) -> Option<Vec3> {
    if let Some(hit) = core.raycast_surface(ray.0, ray.1, &[], false)
        && hit.normal.y > 0.5
    {
        return Some(hit.point);
    }
    ray_plane(ray.0, ray.1, Vec3::Y * core.grid_height(), Vec3::Y)
        .filter(|p| (*p - ray.0).length() < 2000.0)
}

/// Scene-view input of the tool. Returns `true` while it is on (it owns
/// the left button).
#[allow(clippy::too_many_arguments)]
pub fn input(
    core: &mut EditorCore,
    ui: &mut UiState,
    response: &egui::Response,
    cam: &CameraDesc,
    size: Vec2,
    rect: Rect,
    pointer: Option<Pos2>,
    snap: Option<f32>,
) -> bool {
    let Some(shape) = ui.draw.shape else {
        return false;
    };
    if core.is_playing() {
        stop(ui);
        return false;
    }
    let to_local = |p: Pos2| Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    let ctx = &response.ctx;
    let (primary_down, press) = ctx.input(|i| (i.pointer.primary_down(), i.pointer.press_origin()));
    match ui.draw.phase {
        Phase::Idle => {
            if response.drag_started_by(egui::PointerButton::Primary)
                && let Some(p) = press.or(pointer)
                && let Some(a) = surface_point(core, screen_ray(cam, to_local(p), size))
            {
                let a = snap_xz(a, snap);
                ui.draw.phase = Phase::Footprint { a, b: a };
                ui.draw.reset_fields();
                ui.draw.focus_first = true;
            } else if response.clicked_by(egui::PointerButton::Primary) {
                ui.status(format!(
                    "Drag to draw the {}'s footprint (a click alone does not draw)",
                    shape.label().to_lowercase()
                ));
            }
        }
        Phase::Footprint { a, .. } => {
            if let Some(p) = pointer
                && let Some(b) =
                    ray_plane_at(screen_ray(cam, to_local(p), size), a.y).map(|b| snap_xz(b, snap))
            {
                ui.draw.phase = Phase::Footprint { a, b };
            }
            if !primary_down {
                let Phase::Footprint { a, b } = ui.draw.phase else {
                    return true;
                };
                let d = footprint(shape, a, b, 0.0).with_sizes(ui.draw.typed());
                let long_enough = d.across.max(d.along) >= MIN_SIZE;
                if long_enough {
                    ui.draw.phase = Phase::Height {
                        a,
                        b,
                        height: MIN_SIZE,
                    };
                } else {
                    ui.draw.phase = Phase::Idle;
                    ui.status("Too small: drag further to draw a footprint");
                }
            }
        }
        Phase::Height { a, b, .. } => {
            if let Some(p) = pointer
                && let Some(h) = pulled_height(b, screen_ray(cam, to_local(p), size), snap)
            {
                ui.draw.phase = Phase::Height { a, b, height: h };
            }
            if response.clicked_by(egui::PointerButton::Primary)
                || response.drag_started_by(egui::PointerButton::Primary)
            {
                finish(core, ui);
            }
        }
    }
    true
}

/// A size as typed in a field: "0.3", "2.75", "3".
pub fn format_size(v: f32) -> String {
    let t = format!("{v:.3}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn ray_plane_at(ray: (Vec3, Vec3), y: f32) -> Option<Vec3> {
    ray_plane(ray.0, ray.1, Vec3::Y * y, Vec3::Y)
}

/// Creates the drawn shape (one undo step) and starts the next drawing.
pub fn finish(core: &mut EditorCore, ui: &mut UiState) {
    let Some(shape) = ui.draw.shape else {
        return;
    };
    let Some(mut drawn) = ui.draw.drawn() else {
        return;
    };
    if matches!(ui.draw.phase, Phase::Footprint { .. }) && ui.draw.typed()[2].is_none() {
        drawn.height = ui.draw.enter_height(shape);
    }
    let typed = ui.draw.typed();
    ui.draw.phase = Phase::Idle;
    ui.draw.remember(shape, typed, drawn.height);
    ui.draw.reset_fields();
    match created(shape, &drawn) {
        Ok(c) => {
            if let Some(id) = create(core, ui, c) {
                core.selection.set(Some(id));
                super::hierarchy::reveal(core.active_world(), ui, id);
                let [w, d, h] = drawn.sizes();
                ui.status(format!(
                    "{} {w:.2} × {d:.2} × {h:.2} m — draw the next one, or Esc",
                    shape.label()
                ));
            }
        }
        Err(e) => ui.error(format!(
            "Cannot build that {}: {e}",
            shape.label().to_lowercase()
        )),
    }
}

/// Makes `c` in the scene where placed objects go (one undo step).
pub fn create(core: &mut EditorCore, ui: &mut UiState, c: Created) -> Option<EntityId> {
    let nest = core.placement_nest();
    let r = match c {
        Created::Piece(shape, t) => core.create_blockout_in(shape, t, nest),
        Created::Mesh(name, mesh, t) => core.create_editable_mesh(name, mesh, t, nest),
    };
    ui.report(r, |_| String::new())
}

/// Draws the preview and its sizes.
pub fn draw(painter: &egui::Painter, ui: &UiState, cam: &CameraDesc, rect: Rect) {
    let (Some(shape), Some(drawn)) = (ui.draw.shape, ui.draw.drawn()) else {
        return;
    };
    let size = Vec2::new(rect.width(), rect.height());
    let to_screen = |p: Vec3| {
        world_to_screen(cam, p, size).map(|s| Pos2::new(s.x + rect.min.x, s.y + rect.min.y))
    };
    let color = Color32::from_rgb(255, 180, 60);
    for (a, b) in preview_lines(shape, &drawn) {
        if let (Some(a), Some(b)) = (to_screen(a), to_screen(b)) {
            painter.line_segment([a, b], Stroke::new(1.8, color));
        }
    }
    if let Some(p) = to_screen(drawn.base + Vec3::Y * drawn.height) {
        let names = shape.field_names();
        let s = drawn.sizes();
        let text = format!(
            "{} {:.2}  {} {:.2}  {} {:.2}",
            names[0], s[0], names[1], s[1], names[2], s[2]
        );
        painter.text(
            p + egui::vec2(0.0, -14.0),
            Align2::CENTER_BOTTOM,
            text,
            FontId::monospace(12.0),
            Color32::WHITE,
        );
    }
}

/// The tool's panel over the bottom left of the view: the shape, the
/// typed sizes and the keys.
pub fn panel(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, rect: Rect) {
    let Some(shape) = ui.draw.shape else {
        return;
    };
    let drawn = ui.draw.drawn();
    let mut pick: Option<DrawShape> = None;
    let mut enter = false;
    let ids: [egui::Id; 3] = [0, 1, 2].map(|i| egui::Id::unique(("draw_size", i)));
    let focus_first = std::mem::take(&mut ui.draw.focus_first);
    egui::Area::new(egui::Id::unique("draw_tool_panel"))
        .order(egui::Order::Foreground)
        // Anchored by its bottom: the "sizes kept" line grows it upwards.
        .pivot(Align2::LEFT_BOTTOM)
        .fixed_pos(rect.left_bottom() + egui::vec2(8.0, -8.0))
        .show(ctx, |a| {
            super::viewport::overlay_frame().show(a, |a| {
                a.horizontal(|a| {
                    a.label(RichText::new(format!("{}  Draw", icons::PENCIL_SIMPLE)).strong());
                    for s in DrawShape::ALL {
                        if a.selectable_label(s == shape, s.label()).clicked() && s != shape {
                            pick = Some(s);
                        }
                    }
                });
                a.horizontal(|a| {
                    let names = shape.field_names();
                    for i in 0..3 {
                        a.label(RichText::new(names[i]).color(PALETTE.text_dim));
                        let hint = drawn
                            .map(|d| format!("{:.2}", d.sizes()[i]))
                            .unwrap_or_default();
                        let r = a.add(
                            egui::TextEdit::singleline(&mut ui.draw.fields[i])
                                .id(ids[i])
                                .hint_text(hint)
                                .desired_width(48.0),
                        );
                        if i == 0 && focus_first {
                            r.request_focus();
                        }
                        if r.lost_focus() && a.input(|inp| inp.key_pressed(egui::Key::Enter)) {
                            enter = true;
                        }
                    }
                    a.label(RichText::new("m").color(PALETTE.text_dim));
                });
                a.label(
                    RichText::new(if drawn.is_some() {
                        "Type sizes (Tab: next) · Enter or click creates · Esc cancels"
                    } else {
                        "Drag on a surface for the footprint · Esc turns drawing off"
                    })
                    .small()
                    .color(PALETTE.text_dim),
                );
                let kept = ui.draw.memory[shape.index()];
                if kept.iter().any(Option::is_some) {
                    a.label(
                        RichText::new(format!(
                            "Sizes kept from the last {}: empty a field to draw it instead",
                            shape.label().to_lowercase()
                        ))
                        .small()
                        .color(PALETTE.text_faint),
                    );
                }
            });
        });
    if let Some(s) = pick {
        ui.draw.shape = Some(s);
        ui.draw.last = s;
        ui.draw.reset_fields();
    }
    if enter {
        if drawn.is_some() {
            finish(core, ui);
        } else {
            ui.status("Drag a footprint first; the typed sizes then apply");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn boxes_fill_the_dragged_rectangle() {
        let d = footprint(
            DrawShape::Box,
            Vec3::new(1.0, 0.5, 2.0),
            Vec3::new(4.0, 0.5, 0.0),
            2.0,
        );
        assert_eq!(d.base, Vec3::new(2.5, 0.5, 1.0));
        assert!(close(d.across, 3.0) && close(d.along, 2.0) && d.yaw == 0.0);
        let Ok(Created::Mesh(_, mesh, t)) = created(DrawShape::Box, &d) else {
            panic!("a box mesh");
        };
        let (lo, hi) = mesh.bounds().unwrap();
        let (lo, hi) = (t.translation + lo, t.translation + hi);
        assert!((lo - Vec3::new(1.0, 0.5, 0.0)).length() < 1e-4, "{lo}");
        assert!((hi - Vec3::new(4.0, 2.5, 2.0)).length() < 1e-4, "{hi}");
    }

    #[test]
    fn walls_run_along_the_drag_and_lines_get_a_thickness() {
        // A line along -Z, 5 m.
        let d = footprint(DrawShape::Wall, Vec3::ZERO, Vec3::new(0.0, 0.0, -5.0), 3.0);
        assert!(close(d.along, 5.0));
        assert!(close(d.across, LINE_WALL_THICKNESS));
        let Ok(Created::Piece(shape, t)) = created(DrawShape::Wall, &d) else {
            panic!("a wall piece");
        };
        assert!(
            matches!(shape, BlockoutShape::Wall { length, height, .. } if close(length, 5.0) && close(height, 3.0))
        );
        // The piece's box in the world spans z -5..0 around x = 0.
        let (lo, hi) = super::super::blockout_handles::local_box(&Blockout::new(shape));
        let m = t.to_affine();
        let (a, b) = (m.transform_point3(lo), m.transform_point3(hi));
        let (zmin, zmax) = (a.z.min(b.z), a.z.max(b.z));
        assert!(close(zmin, -5.0) && close(zmax, 0.0), "{a} {b}");
        assert!(close((a.x + b.x) * 0.5, 0.0));
        assert!(close(a.y.min(b.y), 0.0));
    }

    #[test]
    fn a_diagonal_drag_draws_the_wall_along_the_line() {
        // From (1, 0, 2) to (4, 0, 6): a 5 m line at an angle.
        let (a, b) = (Vec3::new(1.0, 0.0, 2.0), Vec3::new(4.0, 0.0, 6.0));
        let d = footprint(DrawShape::Wall, a, b, 3.0);
        assert!(close(d.along, 5.0), "{d:?}");
        assert!(close(d.across, LINE_WALL_THICKNESS));
        let Ok(Created::Piece(shape, t)) = created(DrawShape::Wall, &d) else {
            panic!("a wall piece");
        };
        // Both ends of the wall's centre line sit on the drag's ends.
        let (lo, hi) = super::super::blockout_handles::local_box(&Blockout::new(shape));
        let m = t.to_affine();
        let mid_z = (lo.z + hi.z) * 0.5;
        let ends = [
            m.transform_point3(Vec3::new(lo.x, lo.y, mid_z)),
            m.transform_point3(Vec3::new(hi.x, lo.y, mid_z)),
        ];
        let at = |p: Vec3| ends.iter().any(|e| e.distance(p) < 1e-3);
        assert!(at(a) && at(b), "{ends:?}");
        // A typed thickness still applies to a diagonal wall.
        let thick = d.with_sizes([Some(0.5), None, None]);
        let Ok(Created::Piece(BlockoutShape::Wall { thickness, .. }, _)) =
            created(DrawShape::Wall, &thick)
        else {
            panic!("a wall piece");
        };
        assert!(close(thickness, 0.5));
        // The preview is the rotated wall too, not an axis-aligned box.
        let lines = preview_lines(DrawShape::Wall, &d);
        assert!(
            lines
                .iter()
                .any(|(p, q)| p.distance(a) < 0.2 || q.distance(a) < 0.2)
        );
        assert!(
            lines
                .iter()
                .any(|(p, q)| p.distance(b) < 0.2 || q.distance(b) < 0.2)
        );
    }

    #[test]
    fn ramps_rise_towards_where_the_drag_ended() {
        for (end, dir) in [
            (Vec3::new(6.0, 0.0, 1.0), Vec3::X),
            (Vec3::new(-6.0, 0.0, 1.0), -Vec3::X),
            (Vec3::new(1.0, 0.0, 6.0), Vec3::Z),
            (Vec3::new(1.0, 0.0, -6.0), -Vec3::Z),
        ] {
            let d = footprint(DrawShape::Ramp, Vec3::ZERO, end, 1.0);
            let Ok(Created::Piece(shape, t)) = created(DrawShape::Ramp, &d) else {
                panic!("a ramp");
            };
            assert!(
                matches!(shape, BlockoutShape::Ramp { length, width, .. } if close(length, 6.0) && close(width, 1.0))
            );
            // Local +Z (uphill) points along the drag.
            let up = t.rotation * Vec3::Z;
            assert!((up - dir).length() < 1e-4, "{end}: {up}");
            // The footprint's middle is the drag's middle.
            let (lo, hi) = super::super::blockout_handles::local_box(&Blockout::new(shape));
            let c = t.to_affine().transform_point3((lo + hi) * 0.5);
            assert!(close(c.x, end.x * 0.5) && close(c.z, end.z * 0.5), "{c}");
        }
    }

    #[test]
    fn typed_sizes_override_the_drawn_ones() {
        let mut tool = DrawTool {
            shape: Some(DrawShape::Platform),
            phase: Phase::Height {
                a: Vec3::ZERO,
                b: Vec3::new(2.0, 0.0, 2.0),
                height: 1.0,
            },
            ..DrawTool::default()
        };
        tool.fields[1] = "7.5".into();
        tool.fields[2] = "nonsense".into();
        let d = tool.drawn().unwrap();
        assert_eq!(d.sizes(), [2.0, 7.5, 1.0]);
    }

    #[test]
    fn heights_follow_the_cursor_and_snap() {
        // A ray towards the vertical line at x = 0, aimed 1.3 m up.
        let ray = (Vec3::new(0.0, 1.3, 10.0), -Vec3::Z);
        assert!(close(pulled_height(Vec3::ZERO, ray, None).unwrap(), 1.3));
        assert!(close(
            pulled_height(Vec3::ZERO, ray, Some(0.5)).unwrap(),
            1.5
        ));
        // Never below the smallest size.
        let low = (Vec3::new(0.0, -3.0, 10.0), -Vec3::Z);
        assert!(pulled_height(Vec3::ZERO, low, None).unwrap() >= MIN_SIZE);
    }

    #[test]
    fn impossible_shapes_explain_why() {
        // A 10 m high ramp over 1 m is far too steep.
        let d = footprint(DrawShape::Ramp, Vec3::ZERO, Vec3::new(0.0, 0.0, 1.0), 10.0);
        let e = created(DrawShape::Ramp, &d).unwrap_err();
        assert!(e.contains("steep"), "{e}");
        let flat = footprint(DrawShape::Box, Vec3::ZERO, Vec3::new(0.01, 0.0, 0.01), 1.0);
        assert!(created(DrawShape::Box, &flat).is_err());
    }
}
