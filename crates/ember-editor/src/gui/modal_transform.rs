//! Modal grab / rotate / scale, the Blender way: press a key (G or
//! Shift+W to move, Shift+E to rotate, Shift+R to scale; remappable in
//! the keymap, Scene scope), move the mouse, optionally press X, Y or Z
//! to lock an axis (again for the object's local axis, a third time to
//! free it), type a number for an exact amount, and confirm with Enter or
//! a left click, or cancel with Escape or a right click.
//!
//! On a laptop the gizmo's handles are small targets for a touchpad; a
//! modal transform needs no target at all, and a typed value makes "move
//! this wall exactly 2 m along X" one gesture. The whole transform is one
//! undo step ([`EditorCore::begin_edit`] / [`EditorCore::end_edit`]) and a
//! cancel restores every object exactly.
//!
//! The geometry ([`ModalTransform::delta`], [`ModalTransform::apply`]) is
//! plain math over a camera, a view size and a cursor so it is unit
//! tested; [`input`] feeds it the scene view's mouse and keys.

use egui::{Align2, Color32, FontId, Painter, Pos2, Stroke};
use ember_runtime::core::glam::{Affine3A, Quat, Vec2, Vec3};
use ember_runtime::core::{EntityId, Transform, World};
use ember_runtime::render::{screen_ray, world_to_screen};
use ember_runtime::renderer::CameraDesc;

use super::state::UiState;
use super::theme::PALETTE;
use crate::core::EditorCore;
use crate::gizmo::Snap;

/// Which transform the modal edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalKind {
    /// Move (grab).
    Move,
    /// Rotate.
    Rotate,
    /// Scale.
    Scale,
}

impl ModalKind {
    /// Undo label and readout title.
    pub fn label(self) -> &'static str {
        match self {
            ModalKind::Move => "Move",
            ModalKind::Rotate => "Rotate",
            ModalKind::Scale => "Scale",
        }
    }
}

/// An axis lock: world axis or the primary object's own (local) axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Constraint {
    /// 0 = X, 1 = Y, 2 = Z.
    pub axis: usize,
    /// The primary object's own axis instead of the world's.
    pub local: bool,
}

/// The next lock after pressing the key of `axis`: world, then local,
/// then free (another axis starts at world).
pub fn cycle(current: Option<Constraint>, axis: usize) -> Option<Constraint> {
    match current {
        Some(c) if c.axis == axis && !c.local => Some(Constraint { axis, local: true }),
        Some(c) if c.axis == axis => None,
        _ => Some(Constraint { axis, local: false }),
    }
}

/// Edits the typed-number buffer with one key: digits and `.` append,
/// `-` flips the sign, Backspace (`'\u{8}'`) removes the last character.
/// Returns whether the key was one of these.
pub fn type_key(buf: &mut String, c: char) -> bool {
    match c {
        '0'..='9' => {
            if buf.trim_start_matches('-').len() < 12 {
                buf.push(c);
            }
        }
        '.' | ',' => {
            if !buf.contains('.') {
                buf.push('.');
            }
        }
        '-' => {
            if let Some(rest) = buf.strip_prefix('-') {
                *buf = rest.to_string();
            } else {
                buf.insert(0, '-');
            }
        }
        '\u{8}' => {
            buf.pop();
            if buf == "-" {
                buf.clear();
            }
        }
        _ => return false,
    }
    true
}

/// The typed number, when there is one (a lone `-` or `.` is not).
pub fn typed_value(buf: &str) -> Option<f32> {
    buf.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// One object being transformed.
#[derive(Clone, Debug)]
struct Item {
    id: EntityId,
    start_local: Transform,
    start_world: Transform,
    parent_world: Affine3A,
}

/// The smallest scale factor (like the gizmo): no zero or mirrored scale.
pub const MIN_SCALE_FACTOR: f32 = 0.01;

/// What the mouse (or typed number) asks for, in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Delta {
    /// Move by this offset.
    Move(Vec3),
    /// Turn by this angle (radians) about this unit axis, around the pivot.
    Rotate(Vec3, f32),
    /// Scale around the pivot: uniformly by `x` without a lock, else by the
    /// component of the locked axis (a world-axis lock scales the object's
    /// own axis that lies closest to it, see
    /// [`ModalTransform::scale_axis`]).
    Scale(Vec3),
}

/// A modal transform in progress.
#[derive(Clone, Debug)]
pub struct ModalTransform {
    /// What it edits.
    pub kind: ModalKind,
    items: Vec<Item>,
    /// World point rotation and scale turn around (the objects' centre).
    pub pivot: Vec3,
    /// The primary object's world rotation (its local axes).
    basis: Quat,
    /// The cursor (view pixels) when it started.
    start_cursor: Vec2,
    /// The axis lock.
    pub constraint: Option<Constraint>,
    /// Typed digits.
    pub typed: String,
    /// The view drew it this frame (a modal whose view went away is
    /// cancelled).
    seen: bool,
}

impl ModalTransform {
    /// Starts transforming `ids` (moved rigidly; the first is the
    /// primary) with the cursor at `cursor`. `None` when none exists.
    pub fn new(world: &World, kind: ModalKind, ids: &[EntityId], cursor: Vec2) -> Option<Self> {
        let items: Vec<Item> = ids
            .iter()
            .filter(|id| world.contains(**id))
            .map(|&id| Item {
                id,
                start_local: world.get::<Transform>(id).map(|t| *t).unwrap_or_default(),
                start_world: world.global_transform(id).to_transform(),
                parent_world: world
                    .parent(id)
                    .map(|p| world.global_transform(p).0)
                    .unwrap_or(Affine3A::IDENTITY),
            })
            .collect();
        let first = items.first()?;
        let basis = first.start_world.rotation;
        let pivot = items
            .iter()
            .map(|i| i.start_world.translation)
            .sum::<Vec3>()
            / items.len() as f32;
        Some(Self {
            kind,
            items,
            pivot,
            basis,
            start_cursor: cursor,
            constraint: None,
            typed: String::new(),
            seen: true,
        })
    }

    /// The objects being transformed.
    pub fn ids(&self) -> Vec<EntityId> {
        self.items.iter().map(|i| i.id).collect()
    }

    /// The locked axis direction in world space.
    pub fn axis_dir(&self) -> Option<Vec3> {
        self.constraint.map(|c| {
            let v = [Vec3::X, Vec3::Y, Vec3::Z][c.axis.min(2)];
            if c.local { self.basis * v } else { v }
        })
    }

    /// The primary object's own axis (0..3) a scale lock stretches: the
    /// locked local axis, or for a world-axis lock the local axis lying
    /// closest to that world axis (scale is per local axis, so a turned
    /// wall locked to world X stretches along world X).
    pub fn scale_axis(&self) -> Option<usize> {
        let c = self.constraint?;
        if c.local {
            return Some(c.axis.min(2));
        }
        let world = [Vec3::X, Vec3::Y, Vec3::Z][c.axis.min(2)];
        (0..3).max_by(|a, b| {
            let along = |i: usize| {
                (self.basis * [Vec3::X, Vec3::Y, Vec3::Z][i])
                    .dot(world)
                    .abs()
            };
            along(*a).total_cmp(&along(*b))
        })
    }

    /// The world direction a scale lock stretches along (the lock line).
    fn scale_dir(&self) -> Option<Vec3> {
        self.scale_axis()
            .map(|i| self.basis * [Vec3::X, Vec3::Y, Vec3::Z][i])
    }

    /// The line the lock draws: the locked axis, or for scale the axis
    /// that actually stretches.
    pub fn lock_line(&self) -> Option<Vec3> {
        match self.kind {
            ModalKind::Scale => self.scale_dir(),
            _ => self.axis_dir(),
        }
    }

    /// What the cursor at `cursor` (view pixels; the view is `size`
    /// pixels through `cam`) or the typed number asks for; `snap` rounds
    /// to its steps.
    pub fn delta(&self, cam: &CameraDesc, size: Vec2, cursor: Vec2, snap: Option<Snap>) -> Delta {
        let typed = typed_value(&self.typed);
        let pivot_px = world_to_screen(cam, self.pivot, size).unwrap_or(size * 0.5);
        match self.kind {
            ModalKind::Move => {
                if let Some(v) = typed {
                    // Like Blender, a number without a lock moves along X.
                    return Delta::Move(self.axis_dir().unwrap_or(Vec3::X) * v);
                }
                let mut d = match self.axis_dir() {
                    Some(dir) => {
                        let along = |c: Vec2| line_param(cam, size, c, self.pivot, dir);
                        match (along(self.start_cursor), along(cursor)) {
                            (Some(a), Some(b)) => {
                                let mut t = b - a;
                                if let Some(s) = snap {
                                    t = round_to(t, s.translate);
                                }
                                return Delta::Move(dir * t);
                            }
                            _ => Vec3::ZERO,
                        }
                    }
                    None => {
                        let fwd = screen_ray(cam, size * 0.5, size).1;
                        let on = |c: Vec2| plane_point(cam, size, c, self.pivot, fwd);
                        match (on(self.start_cursor), on(cursor)) {
                            (Some(a), Some(b)) => b - a,
                            _ => Vec3::ZERO,
                        }
                    }
                };
                if let Some(s) = snap {
                    d = Vec3::new(
                        round_to(d.x, s.translate),
                        round_to(d.y, s.translate),
                        round_to(d.z, s.translate),
                    );
                }
                Delta::Move(d)
            }
            ModalKind::Rotate => {
                let fwd = screen_ray(cam, size * 0.5, size).1;
                let axis = self.axis_dir().unwrap_or(fwd);
                if let Some(v) = typed {
                    return Delta::Rotate(axis, v.to_radians());
                }
                let a = self.start_cursor - pivot_px;
                let b = cursor - pivot_px;
                let mut angle = if a.length() < 1.0 || b.length() < 1.0 {
                    0.0
                } else {
                    // Screen y points down: a growing atan2 turns clockwise
                    // on screen, which is a positive turn about the axis
                    // pointing into the screen.
                    let mut t = b.y.atan2(b.x) - a.y.atan2(a.x);
                    while t > std::f32::consts::PI {
                        t -= std::f32::consts::TAU;
                    }
                    while t < -std::f32::consts::PI {
                        t += std::f32::consts::TAU;
                    }
                    if axis.dot(fwd) < 0.0 { -t } else { t }
                };
                if let Some(s) = snap {
                    angle = round_to(angle.to_degrees(), s.rotate_degrees).to_radians();
                }
                Delta::Rotate(axis, angle)
            }
            ModalKind::Scale => {
                let mut f: f32 = match typed {
                    Some(v) => v,
                    None => {
                        let a = (self.start_cursor - pivot_px).length().max(4.0);
                        (cursor - pivot_px).length() / a
                    }
                };
                if let (Some(s), None) = (snap, typed) {
                    f = round_to(f, s.scale);
                }
                // No zero, negative or NaN scale (NaN.max gives the bound).
                let f = f.max(MIN_SCALE_FACTOR);
                let v = match self.constraint {
                    Some(c) => {
                        let mut v = Vec3::ONE;
                        v[c.axis.min(2)] = f;
                        v
                    }
                    None => Vec3::splat(f),
                };
                Delta::Scale(v)
            }
        }
    }

    /// The local transforms `delta` gives each object (start transforms
    /// for anything non-finite).
    pub fn targets(&self, delta: Delta) -> Vec<(EntityId, Transform)> {
        self.items
            .iter()
            .map(|it| {
                let w = it.start_world;
                let (pos, rot, scale) = match delta {
                    Delta::Move(d) => (w.translation + d, w.rotation, it.start_local.scale),
                    Delta::Rotate(axis, a) => {
                        let q = Quat::from_axis_angle(axis.normalize_or(Vec3::Y), a);
                        (
                            self.pivot + q * (w.translation - self.pivot),
                            (q * w.rotation).normalize(),
                            it.start_local.scale,
                        )
                    }
                    Delta::Scale(f) => {
                        // Positions spread from the pivot along the axis
                        // that stretches (else uniformly).
                        let off = w.translation - self.pivot;
                        match (self.constraint, self.scale_axis(), self.scale_dir()) {
                            (Some(c), Some(i), Some(dir)) => {
                                let k = f[c.axis.min(2)].max(MIN_SCALE_FACTOR);
                                let mut local = Vec3::ONE;
                                local[i] = k;
                                (
                                    self.pivot + off + dir * dir.dot(off) * (k - 1.0),
                                    w.rotation,
                                    it.start_local.scale * local,
                                )
                            }
                            _ => {
                                let k = f.x.max(MIN_SCALE_FACTOR);
                                (self.pivot + off * k, w.rotation, it.start_local.scale * k)
                            }
                        }
                    }
                };
                let parent = Transform::from_affine(&it.parent_world);
                let mut t = it.start_local;
                t.translation = it.parent_world.inverse().transform_point3(pos);
                t.rotation = (parent.rotation.inverse() * rot).normalize();
                t.scale = scale;
                let ok = t.translation.is_finite() && t.rotation.is_finite() && t.scale.is_finite();
                (it.id, if ok { t } else { it.start_local })
            })
            .collect()
    }

    /// Writes `delta` into the world.
    pub fn apply(&self, world: &mut World, delta: Delta) {
        for (id, t) in self.targets(delta) {
            if world.contains(id) {
                let _ = world.insert(id, t);
            }
        }
        world.update_global_transforms();
    }

    /// Puts every object back where it started.
    pub fn restore(&self, world: &mut World) {
        for it in &self.items {
            if world.contains(it.id) {
                let _ = world.insert(it.id, it.start_local);
            }
        }
        world.update_global_transforms();
    }

    /// The readout: "Move  X (local)  1.5" style; a world scale lock
    /// names the object's axis it stretches when that is another one
    /// ("Scale  X → local Z").
    pub fn readout(&self, delta: Delta) -> String {
        let names = ["X", "Y", "Z"];
        let lock = match self.constraint {
            Some(c) => {
                let stretched = match (self.kind, c.local, self.scale_axis()) {
                    (ModalKind::Scale, false, Some(i)) if i != c.axis.min(2) => {
                        format!(" → local {}", names[i])
                    }
                    _ => String::new(),
                };
                format!(
                    "  {}{}{stretched}",
                    names[c.axis.min(2)],
                    if c.local { " (local)" } else { "" }
                )
            }
            None => String::new(),
        };
        let typed = if self.typed.is_empty() {
            String::new()
        } else {
            format!("  [{}]", self.typed)
        };
        let amount = match delta {
            Delta::Move(d) => format!("Δ {:.3}, {:.3}, {:.3}", d.x, d.y, d.z),
            Delta::Rotate(_, a) => format!("{:.1}°", a.to_degrees()),
            Delta::Scale(f) => match self.constraint {
                Some(c) => format!("× {:.3}", f[c.axis.min(2)]),
                None => format!("× {:.3}", f.x),
            },
        };
        format!("{}{lock}{typed}  {amount}", self.kind.label())
    }
}

/// `v` rounded to multiples of `step` (unchanged for a non-positive step).
fn round_to(v: f32, step: f32) -> f32 {
    if step > 0.0 {
        (v / step).round() * step
    } else {
        v
    }
}

/// Where the cursor ray meets the plane through `origin` with `normal`.
fn plane_point(
    cam: &CameraDesc,
    size: Vec2,
    cursor: Vec2,
    origin: Vec3,
    normal: Vec3,
) -> Option<Vec3> {
    let (o, d) = screen_ray(cam, cursor, size);
    let den = d.dot(normal);
    if den.abs() < 1e-6 {
        return None;
    }
    let t = (origin - o).dot(normal) / den;
    t.is_finite().then(|| o + d * t)
}

/// The parameter along the line `origin + t * dir` closest to the cursor
/// ray (`None` when the line points at the camera).
fn line_param(cam: &CameraDesc, size: Vec2, cursor: Vec2, origin: Vec3, dir: Vec3) -> Option<f32> {
    let (o, d) = screen_ray(cam, cursor, size);
    let w = origin - o;
    let a = dir.dot(dir);
    let b = dir.dot(d);
    let c = d.dot(d);
    let den = a * c - b * b;
    if den.abs() < 1e-4 {
        return None;
    }
    let t = (b * d.dot(w) - c * dir.dot(w)) / den;
    // Far off along an axis that nearly points at the camera: clamp.
    t.is_finite().then(|| t.clamp(-1e4, 1e4))
}

// ------------------------------------------------------------------ GUI

/// Starts a modal transform of the selection (the command's action).
pub fn start(core: &mut EditorCore, ui: &mut UiState, kind: ModalKind) {
    if core.is_playing() || core.is_editing() || ui.drag.is_some() {
        return;
    }
    let Some(primary) = core.selection.primary() else {
        ui.status(format!(
            "Select something to {}",
            kind.label().to_lowercase()
        ));
        return;
    };
    let world = core.active_world();
    // Folders only organise the hierarchy (Unreal's outliner folders):
    // they have no place of their own to move.
    let roots: Vec<EntityId> = core
        .selection
        .roots(world)
        .into_iter()
        .filter(|r| !world.is_folder(*r))
        .collect();
    if roots.is_empty() {
        ui.status("Folders have no place in the scene: select the objects in them to move those");
        return;
    }
    // The root holding the primary first: its axes are the local ones.
    let (mut ids, rest): (Vec<EntityId>, Vec<EntityId>) = roots
        .iter()
        .partition(|r| **r == primary || is_ancestor(world, **r, primary));
    ids.extend(rest);
    let rect = ui.viewport_rect;
    let cursor = ui
        .viewport_hover
        .filter(|p| rect.contains(*p))
        .unwrap_or(rect.center());
    let local = Vec2::new(cursor.x - rect.min.x, cursor.y - rect.min.y);
    let Some(m) = ModalTransform::new(core.active_world(), kind, &ids, local) else {
        return;
    };
    core.begin_edit(kind.label());
    ui.view_tools.modal = Some(m);
    ui.focus_tab(super::state::Tab::Scene);
}

fn is_ancestor(world: &World, root: EntityId, id: EntityId) -> bool {
    let mut cur = world.parent(id);
    while let Some(c) = cur {
        if c == root {
            return true;
        }
        cur = world.parent(c);
    }
    false
}

/// Ends the modal: keeps the result (one undo step) or puts everything
/// back.
pub fn finish(core: &mut EditorCore, ui: &mut UiState, keep: bool) {
    if let Some(m) = ui.view_tools.modal.take() {
        if !keep {
            m.restore(&mut core.world);
        }
        core.end_edit();
        // The button that ended it must not also click or fly.
        ui.view_tools.modal_release = true;
        ui.status(if keep {
            format!("{} applied", m.kind.label())
        } else {
            format!("{} cancelled", m.kind.label())
        });
    }
}

/// Once a frame, before the panels: a modal whose scene view was not drawn
/// last frame (the tab was closed or hidden) or that play mode overtook is
/// cancelled, so its undo step never stays open.
pub fn frame_check(core: &mut EditorCore, ui: &mut UiState) {
    let stale = match &mut ui.view_tools.modal {
        Some(m) => {
            let stale =
                !m.seen || core.is_playing() || !m.ids().iter().all(|id| core.world.contains(*id));
            m.seen = false;
            stale
        }
        None => false,
    };
    if stale {
        finish(core, ui, false);
    }
}

/// Does the modal own the mouse (in progress, or its ending button still
/// held)? The view neither selects, drags nor flies then.
pub fn owns_pointer(ctx: &egui::Context, ui: &mut UiState) -> bool {
    // Owned until the frame after the ending button comes up: its release
    // is a click (a pick, the context menu) the view must not act on.
    if ui.view_tools.modal_release
        && ctx.input(|i| !i.pointer.any_down() && !i.pointer.any_released())
    {
        ui.view_tools.modal_release = false;
    }
    ui.view_tools.modal.is_some() || ui.view_tools.modal_release
}

/// Scene-view input while a modal runs: follows the mouse, takes X/Y/Z,
/// typed numbers, Enter/Escape and clicks (keys are consumed so no
/// shortcut fires), and draws the lock line and readout. Returns `true`
/// while it runs.
#[allow(clippy::too_many_arguments)]
pub fn input(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    painter: &Painter,
    cam: &CameraDesc,
    size: Vec2,
    rect: egui::Rect,
    pointer: Option<Pos2>,
) -> bool {
    let Some(mut m) = ui.view_tools.modal.take() else {
        return false;
    };
    m.seen = true;
    let mut confirm = false;
    let mut cancel = false;
    let (ctrl, primary, secondary) = ctx.input_mut(|i| {
        let mut keep = Vec::with_capacity(i.events.len());
        for e in i.events.drain(..) {
            match &e {
                // Ctrl+Z, Alt+X and the like are not axis or number keys
                // (they are swallowed: no undo in the middle of a grab).
                egui::Event::Key {
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.ctrl || modifiers.command || modifiers.alt || modifiers.mac_cmd => {}
                egui::Event::Key {
                    key, pressed: true, ..
                } => match key {
                    egui::Key::X => m.constraint = cycle(m.constraint, 0),
                    egui::Key::Y => m.constraint = cycle(m.constraint, 1),
                    egui::Key::Z => m.constraint = cycle(m.constraint, 2),
                    egui::Key::Enter => confirm = true,
                    egui::Key::Escape => cancel = true,
                    egui::Key::Backspace => {
                        type_key(&mut m.typed, '\u{8}');
                    }
                    egui::Key::Minus => {
                        type_key(&mut m.typed, '-');
                    }
                    _ => {}
                },
                egui::Event::Key { .. } => {}
                egui::Event::Text(t) => {
                    for c in t.chars().filter(|c| *c != '-') {
                        type_key(&mut m.typed, c);
                    }
                }
                _ => keep.push(e),
            }
        }
        i.events = keep;
        (
            i.modifiers.command,
            i.pointer.primary_pressed(),
            i.pointer.secondary_pressed(),
        )
    });
    let to_local = |p: Pos2| Vec2::new(p.x - rect.min.x, p.y - rect.min.y);
    let cursor = pointer.map(to_local).unwrap_or(m.start_cursor);
    let snap = (ui.prefs.snap != ctrl).then_some(Snap {
        translate: ui.prefs.snap_translate,
        rotate_degrees: ui.prefs.snap_rotate,
        scale: ui.prefs.snap_scale,
    });
    let delta = m.delta(cam, size, cursor, snap);
    m.apply(&mut core.world, delta);
    draw(painter, &m, cam, size, rect, pointer, delta);
    ui.view_tools.modal = Some(m);
    if primary || confirm {
        finish(core, ui, true);
    } else if secondary || cancel {
        finish(core, ui, false);
    }
    true
}

fn axis_color(axis: usize) -> Color32 {
    match axis {
        0 => PALETTE.axis_x,
        1 => PALETTE.axis_y,
        _ => PALETTE.axis_z,
    }
}

fn draw(
    painter: &Painter,
    m: &ModalTransform,
    cam: &CameraDesc,
    size: Vec2,
    rect: egui::Rect,
    pointer: Option<Pos2>,
    delta: Delta,
) {
    let to_screen = |p: Vec3| {
        world_to_screen(cam, p, size).map(|s| Pos2::new(rect.min.x + s.x, rect.min.y + s.y))
    };
    if let (Some(c), Some(dir)) = (m.constraint, m.lock_line()) {
        let a = to_screen(m.pivot - dir * 500.0);
        let b = to_screen(m.pivot + dir * 500.0);
        if let (Some(a), Some(b)) = (a, b) {
            painter.line_segment([a, b], Stroke::new(1.5, axis_color(c.axis)));
        }
    }
    if let (Some(center), Some(p), ModalKind::Rotate | ModalKind::Scale) =
        (to_screen(m.pivot), pointer, m.kind)
    {
        painter.line_segment(
            [center, p],
            Stroke::new(1.0, Color32::from_white_alpha(120)),
        );
    }
    let text = m.readout(delta);
    let hint = "X/Y/Z lock an axis · type a value · Ctrl snaps · Enter/click apply · Esc/right-click cancel";
    let galley = painter.layout_no_wrap(text, FontId::monospace(13.0), Color32::WHITE);
    let hint_g = painter.layout_no_wrap(
        hint.to_string(),
        FontId::proportional(11.5),
        PALETTE.text_dim,
    );
    let w = galley.size().x.max(hint_g.size().x) + 16.0;
    let h = galley.size().y + hint_g.size().y + 12.0;
    let r = egui::Rect::from_min_size(
        egui::pos2(rect.center().x - w * 0.5, rect.min.y + 10.0),
        egui::vec2(w, h),
    );
    painter.rect_filled(r, 8.0, Color32::from_black_alpha(190));
    painter.galley(r.min + egui::vec2(8.0, 4.0), galley, Color32::WHITE);
    painter.text(
        egui::pos2(r.min.x + 8.0, r.max.y - 4.0),
        Align2::LEFT_BOTTOM,
        hint,
        FontId::proportional(11.5),
        PALETTE.text_dim,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam() -> (CameraDesc, Vec2) {
        let size = Vec2::new(800.0, 600.0);
        // Looking down -Z from z = 10, at the origin.
        (
            CameraDesc::look_at(
                Vec3::new(0.0, 0.0, 10.0),
                Vec3::ZERO,
                60f32.to_radians(),
                0.1,
                100.0,
            ),
            size,
        )
    }

    fn world_with(positions: &[Vec3]) -> (World, Vec<EntityId>) {
        let mut w = World::new();
        let ids = positions
            .iter()
            .map(|p| {
                let id = w.spawn_named("Box");
                w.insert(id, Transform::from_translation(*p)).unwrap();
                id
            })
            .collect();
        w.update_global_transforms();
        (w, ids)
    }

    #[test]
    fn locks_cycle_world_local_free() {
        let x = cycle(None, 0);
        assert_eq!(
            x,
            Some(Constraint {
                axis: 0,
                local: false
            })
        );
        let xl = cycle(x, 0);
        assert_eq!(
            xl,
            Some(Constraint {
                axis: 0,
                local: true
            })
        );
        assert_eq!(cycle(xl, 0), None);
        assert_eq!(
            cycle(xl, 2),
            Some(Constraint {
                axis: 2,
                local: false
            })
        );
    }

    #[test]
    fn typing_builds_a_signed_number() {
        let mut b = String::new();
        for c in "1.5.2".chars() {
            type_key(&mut b, c);
        }
        assert_eq!(b, "1.52");
        type_key(&mut b, '-');
        assert_eq!(typed_value(&b), Some(-1.52));
        type_key(&mut b, '-');
        assert_eq!(b, "1.52");
        for _ in 0..4 {
            type_key(&mut b, '\u{8}');
        }
        assert_eq!(typed_value(&b), None);
        assert!(!type_key(&mut b, 'q'));
    }

    #[test]
    fn a_typed_move_along_a_lock_is_exact_and_cancel_restores() {
        let (mut w, ids) = world_with(&[Vec3::ZERO, Vec3::new(2.0, 0.0, 0.0)]);
        let (cam, size) = cam();
        let mut m = ModalTransform::new(&w, ModalKind::Move, &ids, size * 0.5).unwrap();
        assert!(m.pivot.abs_diff_eq(Vec3::new(1.0, 0.0, 0.0), 1e-6));
        m.constraint = cycle(None, 1);
        for c in "2.5".chars() {
            type_key(&mut m.typed, c);
        }
        let d = m.delta(&cam, size, Vec2::new(700.0, 100.0), None);
        assert_eq!(d, Delta::Move(Vec3::new(0.0, 2.5, 0.0)));
        m.apply(&mut w, d);
        assert_eq!(
            w.global_transform(ids[1]).translation(),
            Vec3::new(2.0, 2.5, 0.0)
        );
        m.restore(&mut w);
        assert_eq!(
            w.global_transform(ids[1]).translation(),
            Vec3::new(2.0, 0.0, 0.0)
        );
        assert!(m.readout(d).starts_with("Move  Y  [2.5]"));
    }

    #[test]
    fn the_mouse_moves_along_the_lock_and_snaps() {
        let (w, ids) = world_with(&[Vec3::ZERO]);
        let (cam, size) = cam();
        let mut m = ModalTransform::new(&w, ModalKind::Move, &ids, size * 0.5).unwrap();
        // Free: the object follows the cursor in the plane facing the view.
        let right = Vec2::new(500.0, 300.0);
        let Delta::Move(free) = m.delta(&cam, size, right, None) else {
            panic!()
        };
        assert!(
            free.x > 0.5 && free.y.abs() < 1e-4 && free.z.abs() < 1e-4,
            "{free}"
        );
        // Locked to Y: a sideways mouse move does nothing, an upward one
        // lifts it.
        m.constraint = cycle(None, 1);
        let Delta::Move(side) = m.delta(&cam, size, right, None) else {
            panic!()
        };
        assert!(side.length() < 1e-3, "{side}");
        let snap = Snap {
            translate: 0.5,
            rotate_degrees: 15.0,
            scale: 0.1,
        };
        let Delta::Move(up) = m.delta(&cam, size, Vec2::new(400.0, 200.0), Some(snap)) else {
            panic!()
        };
        assert!(up.y > 0.0 && (up.y / 0.5).fract().abs() < 1e-4, "{up}");
        assert_eq!(up.x, 0.0);
    }

    #[test]
    fn rotate_and_scale_turn_around_the_pivot() {
        let (mut w, ids) = world_with(&[Vec3::new(-1.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0)]);
        let (cam, size) = cam();
        let mut m =
            ModalTransform::new(&w, ModalKind::Rotate, &ids, Vec2::new(500.0, 300.0)).unwrap();
        m.constraint = cycle(None, 1);
        for c in "90".chars() {
            type_key(&mut m.typed, c);
        }
        let d = m.delta(&cam, size, Vec2::ZERO, None);
        m.apply(&mut w, d);
        let p = w.global_transform(ids[1]).translation();
        assert!(p.abs_diff_eq(Vec3::new(0.0, 0.0, -1.0), 1e-5), "{p}");
        let r = w.global_transform(ids[1]).to_transform().rotation;
        assert!((r * Vec3::X).abs_diff_eq(Vec3::NEG_Z, 1e-5));
        m.restore(&mut w);

        // Scale: dragging twice as far from the pivot doubles, positions
        // spread from it.
        let m = ModalTransform::new(&w, ModalKind::Scale, &ids, Vec2::new(500.0, 300.0)).unwrap();
        let d = m.delta(&cam, size, Vec2::new(600.0, 300.0), None);
        let Delta::Scale(f) = d else { panic!() };
        assert!((f.x - 2.0).abs() < 1e-3, "{f}");
        m.apply(&mut w, d);
        let p = w.global_transform(ids[1]).translation();
        assert!(p.abs_diff_eq(Vec3::new(2.0, 0.0, 0.0), 1e-2), "{p}");
        assert!(
            w.get::<Transform>(ids[1])
                .unwrap()
                .scale
                .abs_diff_eq(Vec3::splat(2.0), 1e-2)
        );
    }

    #[test]
    fn a_modal_is_one_undo_step_and_a_cancel_leaves_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let mut ui = UiState::default();
        let id = core.create_entity("Box", None, None).unwrap();
        core.selection.set(Some(id));
        let before = core.history.undo_len();
        start(&mut core, &mut ui, ModalKind::Move);
        assert!(core.is_editing());
        let m = ui.view_tools.modal.clone().unwrap();
        m.apply(&mut core.world, Delta::Move(Vec3::X));
        finish(&mut core, &mut ui, true);
        assert_eq!(core.history.undo_len(), before + 1);
        assert_eq!(core.world.global_transform(id).translation(), Vec3::X);
        start(&mut core, &mut ui, ModalKind::Scale);
        let m = ui.view_tools.modal.clone().unwrap();
        m.apply(&mut core.world, Delta::Scale(Vec3::splat(3.0)));
        finish(&mut core, &mut ui, false);
        assert_eq!(
            core.history.undo_len(),
            before + 1,
            "cancel records nothing"
        );
        assert_eq!(core.world.get::<Transform>(id).unwrap().scale, Vec3::ONE);
        assert!(!core.is_editing());
        // A modal whose view stopped drawing is cancelled.
        start(&mut core, &mut ui, ModalKind::Rotate);
        frame_check(&mut core, &mut ui);
        assert!(
            ui.view_tools.modal.is_some(),
            "seen on the frame it started"
        );
        frame_check(&mut core, &mut ui);
        assert!(ui.view_tools.modal.is_none());
        assert!(!core.is_editing());
    }

    #[test]
    fn keys_drive_a_grab_in_the_editor_and_escape_cancels() {
        use super::super::harness::Harness;
        use egui::{Key, Modifiers, PointerButton};
        let mut h = Harness::new();
        let id = h.core.create_entity("Crate", None, None).unwrap();
        h.core.selection.set(Some(id));
        h.idle();
        let centre = h.panel(&super::super::state::Tab::Scene).center();
        h.hover(centre);
        let undo = h.core.history.undo_len();
        // G grabs, X locks to X, "2" is the distance, Enter applies; the
        // keys reach no other command (X is also Toggle Space).
        let space = h.ui.gizmo_space;
        h.key(Key::G, Modifiers::NONE);
        assert!(h.ui.view_tools.modal.is_some(), "G starts a grab");
        h.key(Key::X, Modifiers::NONE);
        h.type_text("2");
        h.hover(centre + egui::vec2(40.0, 25.0));
        h.key(Key::Enter, Modifiers::NONE);
        assert!(h.ui.view_tools.modal.is_none());
        assert_eq!(h.ui.gizmo_space, space, "X locked the axis only");
        let p = h.core.world.global_transform(id).translation();
        assert!(p.abs_diff_eq(Vec3::new(2.0, 0.0, 0.0), 1e-5), "{p}");
        assert_eq!(h.core.history.undo_len(), undo + 1, "one undo step");
        // Shift+E rotates; Escape puts it back and records nothing.
        h.key(Key::E, Modifiers::SHIFT);
        assert_eq!(
            h.ui.view_tools.modal.as_ref().map(|m| m.kind),
            Some(ModalKind::Rotate)
        );
        h.type_text("45");
        h.idle();
        assert!(
            !h.core
                .world
                .global_transform(id)
                .to_transform()
                .rotation
                .abs_diff_eq(Quat::IDENTITY, 1e-4)
        );
        h.key(Key::Escape, Modifiers::NONE);
        assert!(h.ui.view_tools.modal.is_none());
        assert!(
            h.core
                .world
                .global_transform(id)
                .to_transform()
                .rotation
                .abs_diff_eq(Quat::IDENTITY, 1e-6)
        );
        assert_eq!(h.core.history.undo_len(), undo + 1);
        assert_eq!(
            h.core.selection.primary(),
            Some(id),
            "Escape did not deselect"
        );
        // A right click cancels without flying or opening the menu; a left
        // click applies without selecting what is under it. (The harness
        // runs the pick requests the view queues, as the app does: a pick
        // on empty space would clear the selection.)
        h.ui.actions.clear();
        h.key(Key::R, Modifiers::SHIFT);
        h.click_with(centre, PointerButton::Secondary);
        h.idle();
        assert!(h.ui.view_tools.modal.is_none());
        assert_eq!(h.core.world.get::<Transform>(id).unwrap().scale, Vec3::ONE);
        assert!(
            !egui::Popup::is_any_open(&h.ctx),
            "the cancelling right click opened no context menu"
        );
        assert_eq!(h.run_picks(), 0, "nor asked to pick for one");
        assert_eq!(h.core.selection.primary(), Some(id));
        h.key(Key::G, Modifiers::NONE);
        let away = centre + egui::vec2(-300.0, 150.0);
        h.hover(away);
        h.click(away);
        h.idle();
        assert!(h.ui.view_tools.modal.is_none());
        assert_eq!(h.core.history.undo_len(), undo + 2);
        assert_eq!(h.run_picks(), 0, "the confirming click picked nothing");
        assert_eq!(h.core.selection.primary(), Some(id));
        // The same click without a grab does pick (and, on empty space,
        // clears the selection): the assertions above mean something.
        h.click(away);
        h.idle();
        assert_eq!(h.run_picks(), 1);
        assert_ne!(h.core.selection.primary(), Some(id));
    }

    #[test]
    fn modal_scale_never_reaches_zero_or_mirrors() {
        let (mut w, ids) = world_with(&[Vec3::ZERO]);
        let (cam, size) = cam();
        for typed in ["0", "-2", "0.001"] {
            let mut m =
                ModalTransform::new(&w, ModalKind::Scale, &ids, Vec2::new(500.0, 300.0)).unwrap();
            for c in typed.chars() {
                type_key(&mut m.typed, c);
            }
            let d = m.delta(&cam, size, Vec2::ZERO, None);
            m.apply(&mut w, d);
            let s = w.get::<Transform>(ids[0]).unwrap().scale;
            assert!(
                s.abs_diff_eq(Vec3::splat(MIN_SCALE_FACTOR), 1e-6),
                "{typed}: {s}"
            );
            m.restore(&mut w);
        }
        // The cursor on the pivot, with an axis lock.
        let mut m =
            ModalTransform::new(&w, ModalKind::Scale, &ids, Vec2::new(500.0, 300.0)).unwrap();
        m.constraint = cycle(None, 1);
        let pivot = Vec2::new(400.0, 300.0);
        let d = m.delta(&cam, size, pivot, None);
        m.apply(&mut w, d);
        let s = w.get::<Transform>(ids[0]).unwrap().scale;
        assert_eq!(s, Vec3::new(1.0, MIN_SCALE_FACTOR, 1.0));
        // Even a hand-made delta.
        m.apply(&mut w, Delta::Scale(Vec3::new(1.0, -3.0, 1.0)));
        assert!(w.get::<Transform>(ids[0]).unwrap().scale.min_element() > 0.0);
    }

    #[test]
    fn a_world_scale_lock_stretches_along_that_world_axis() {
        let mut w = World::new();
        let id = w.spawn_named("Wall");
        w.insert(
            id,
            Transform::default().with_rotation(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2)),
        )
        .unwrap();
        w.update_global_transforms();
        let mut m = ModalTransform::new(&w, ModalKind::Scale, &[id], Vec2::ZERO).unwrap();
        m.constraint = cycle(None, 0);
        // Turned a quarter about Y, its own Z lies along world X.
        assert_eq!(m.scale_axis(), Some(2));
        let line = m.lock_line().unwrap();
        assert!(line.abs().abs_diff_eq(Vec3::X, 1e-5), "{line}");
        let d = Delta::Scale(Vec3::new(2.0, 1.0, 1.0));
        assert!(m.readout(d).contains("X → local Z"), "{}", m.readout(d));
        m.apply(&mut w, d);
        let g = w.global_transform(id).0;
        let size = g.transform_vector3(Vec3::ONE).abs();
        assert!(size.abs_diff_eq(Vec3::new(2.0, 1.0, 1.0), 1e-4), "{size}");
        // A local lock scales the object's own axis, as before.
        m.constraint = cycle(cycle(None, 0), 0);
        assert_eq!(m.scale_axis(), Some(0));
        m.apply(&mut w, d);
        let size = w.global_transform(id).0.transform_vector3(Vec3::ONE).abs();
        assert!(size.abs_diff_eq(Vec3::new(1.0, 1.0, 2.0), 1e-4), "{size}");
    }

    #[test]
    fn ctrl_and_alt_keys_are_not_axis_keys_during_a_grab() {
        use super::super::harness::Harness;
        use egui::{Key, Modifiers};
        let mut h = Harness::new();
        let id = h.core.create_entity("Crate", None, None).unwrap();
        h.core.selection.set(Some(id));
        h.idle();
        let centre = h.panel(&super::super::state::Tab::Scene).center();
        h.hover(centre);
        let undo = h.core.history.undo_len();
        h.key(Key::G, Modifiers::NONE);
        h.key(Key::Z, Modifiers::COMMAND);
        h.key(Key::X, Modifiers::ALT);
        let m = h.ui.view_tools.modal.as_ref().expect("still grabbing");
        assert_eq!(m.constraint, None, "Ctrl+Z / Alt+X locked no axis");
        assert_eq!(h.core.history.undo_len(), undo, "and undid nothing");
        h.key(Key::Z, Modifiers::NONE);
        assert_eq!(
            h.ui.view_tools.modal.as_ref().and_then(|m| m.constraint),
            cycle(None, 2),
            "a plain Z still locks"
        );
        h.key(Key::Escape, Modifiers::NONE);
        assert!(h.ui.view_tools.modal.is_none());
    }
}
