//! Transform gizmos (translate / rotate / scale): hit-testing and drag math.
//!
//! The math is independent of egui so it can be unit-tested; the GUI draws
//! the handles described by [`Gizmo::handles`] and feeds mouse rays into
//! [`GizmoDrag`]. Translation has single-axis arrows, two-axis plane handles
//! and a screen-plane centre handle; every mode works in world or local
//! space, like the gizmos of mainstream editors.

use ember_runtime::core::Transform;
use ember_runtime::core::glam::{Affine3A, Quat, Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;

use crate::camera::world_to_screen;

/// Which transform the gizmo edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GizmoMode {
    /// Move along axes / planes.
    #[default]
    Translate,
    /// Rotate around axes.
    Rotate,
    /// Scale along local axes (centre handle: uniform).
    Scale,
    /// Resize by dragging the faces of the object's bounding box: the
    /// opposite face stays put (greyboxing walls, floors and steps).
    Resize,
}

/// The orientation of the gizmo axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GizmoSpace {
    /// World axes.
    #[default]
    World,
    /// The entity's own axes.
    Local,
}

/// One gizmo handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// X axis (red).
    X,
    /// Y axis (green).
    Y,
    /// Z axis (blue).
    Z,
    /// The XY plane (translate).
    XY,
    /// The XZ plane (translate).
    XZ,
    /// The YZ plane (translate).
    YZ,
    /// Centre handle (uniform scale / screen-plane move).
    Center,
    /// A bounding-box face (resize mode): 0 = +X, 1 = -X, 2 = +Y, 3 = -Y,
    /// 4 = +Z, 5 = -Z.
    Face(u8),
}

impl Axis {
    /// The three principal axes.
    pub const XYZ: [Axis; 3] = [Axis::X, Axis::Y, Axis::Z];
    /// The three plane handles.
    pub const PLANES: [Axis; 3] = [Axis::XY, Axis::XZ, Axis::YZ];

    /// Unit vector of a principal axis (the plane normal for planes).
    pub fn unit(self) -> Vec3 {
        match self {
            Axis::X | Axis::YZ => Vec3::X,
            Axis::Y | Axis::XZ => Vec3::Y,
            Axis::Z | Axis::XY => Vec3::Z,
            Axis::Center => Vec3::ZERO,
            Axis::Face(f) => face_normal(f),
        }
    }

    /// Is this a two-axis plane handle?
    pub fn is_plane(self) -> bool {
        matches!(self, Axis::XY | Axis::XZ | Axis::YZ)
    }

    /// Display color (linear RGB in 0..1). Planes take the colour of their
    /// normal axis, like Unity.
    pub fn color(self) -> [f32; 3] {
        match self {
            Axis::X | Axis::YZ => [0.92, 0.25, 0.25],
            Axis::Y | Axis::XZ => [0.35, 0.85, 0.3],
            Axis::Z | Axis::XY => [0.3, 0.5, 0.95],
            Axis::Center => [0.9, 0.9, 0.9],
            Axis::Face(f) => match f / 2 {
                0 => [0.92, 0.25, 0.25],
                1 => [0.35, 0.85, 0.3],
                _ => [0.3, 0.5, 0.95],
            },
        }
    }
}

/// Local unit normal of a bounding-box face (see [`Axis::Face`]).
pub fn face_normal(f: u8) -> Vec3 {
    let n = match f / 2 {
        0 => Vec3::X,
        1 => Vec3::Y,
        _ => Vec3::Z,
    };
    if f.is_multiple_of(2) { n } else { -n }
}

/// The local (unscaled) bounding box of the edited object, for resize mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GizmoBounds {
    /// Local minimum corner.
    pub min: Vec3,
    /// Local maximum corner.
    pub max: Vec3,
    /// World scale of the object.
    pub scale: Vec3,
}

/// Screen-space size of the gizmo in pixels.
pub const GIZMO_PIXELS: f32 = 100.0;
/// Pick tolerance of axis handles in pixels (at handle size 1; generous
/// enough for a touchpad).
pub const PICK_PIXELS: f32 = 12.0;
/// Pick radius of the centre handle in pixels (at handle size 1).
pub const CENTER_PICK_PIXELS: f32 = 10.0;
/// Pick radius of the resize tool's face handles in pixels (at handle
/// size 1).
pub const FACE_PICK_PIXELS: f32 = 13.0;
/// Range of the handle size preference (a factor on the gizmo's screen
/// size and pick radii).
pub const HANDLE_SCALE_RANGE: std::ops::RangeInclusive<f32> = 0.75..=2.5;
const RING_SEGMENTS: usize = 64;
/// Plane handles span this fraction of an axis, starting at `PLANE_START`.
const PLANE_START: f32 = 0.22;
const PLANE_END: f32 = 0.42;
/// Axes whose on-screen length falls below this fraction of the gizmo size
/// point (almost) at the camera and are hidden: dragging them would make
/// tiny mouse motions move the object very far.
const MIN_AXIS_SCREEN_FRACTION: f32 = 0.12;

/// Snap increments.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snap {
    /// Translation step in world units.
    pub translate: f32,
    /// Rotation step in degrees.
    pub rotate_degrees: f32,
    /// Scale factor step.
    pub scale: f32,
}

impl Default for Snap {
    fn default() -> Self {
        Self {
            translate: 0.25,
            rotate_degrees: 15.0,
            scale: 0.1,
        }
    }
}

fn snap_to(v: f32, step: f32) -> f32 {
    if step > 0.0 && step.is_finite() {
        (v / step).round() * step
    } else {
        v
    }
}

/// A gizmo placed at an entity.
#[derive(Clone, Copy, Debug)]
pub struct Gizmo {
    /// Mode.
    pub mode: GizmoMode,
    /// Orientation.
    pub space: GizmoSpace,
    /// World-space centre.
    pub origin: Vec3,
    /// World rotation of the entity (local-space and scale handles follow it).
    pub rotation: Quat,
    /// World length of an axis handle.
    pub length: f32,
    /// Camera position (for screen-plane moves).
    pub eye: Vec3,
    /// Bounding box for resize mode.
    pub bounds: Option<GizmoBounds>,
    /// Handle size factor (the user's preference): scales the pick radii
    /// (the length is scaled by [`Gizmo::with_handle_scale`]).
    pub handle_scale: f32,
}

/// A drawable handle: a polyline (or filled quad for planes) in screen space.
#[derive(Clone, Debug, PartialEq)]
pub struct Handle {
    /// Axis.
    pub axis: Axis,
    /// Screen points (pixels, viewport-relative).
    pub points: Vec<Vec2>,
}

fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let t = if ab.length_squared() > 0.0 {
        ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (a + ab * t).distance(p)
}

fn point_in_quad(p: Vec2, q: &[Vec2]) -> bool {
    if q.len() != 4 {
        return false;
    }
    let mut sign = 0.0f32;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let c = (b - a).perp_dot(p - a);
        if c.abs() < 1e-6 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

/// Closest-point parameter on line (`p0`, `dir`) to the ray (`o`, `d`).
/// Returns `None` when the lines are (nearly) parallel.
pub fn closest_line_param(p0: Vec3, dir: Vec3, o: Vec3, d: Vec3) -> Option<f32> {
    let w0 = p0 - o;
    let a = dir.dot(dir);
    let b = dir.dot(d);
    let c = d.dot(d);
    let dd = dir.dot(w0);
    let e = d.dot(w0);
    let denom = a * c - b * b;
    if denom.abs() < 1e-8 {
        return None;
    }
    Some((b * e - c * dd) / denom)
}

/// Intersects a ray with a plane; returns the hit point.
pub fn ray_plane(o: Vec3, d: Vec3, point: Vec3, normal: Vec3) -> Option<Vec3> {
    let denom = normal.dot(d);
    if denom.abs() < 1e-8 {
        return None;
    }
    let t = normal.dot(point - o) / denom;
    (t >= 0.0).then(|| o + d * t)
}

impl Gizmo {
    /// Creates a world-space gizmo whose handles cover about
    /// [`GIZMO_PIXELS`] on screen.
    pub fn new(
        mode: GizmoMode,
        origin: Vec3,
        rotation: Quat,
        camera: &CameraDesc,
        viewport: Vec2,
    ) -> Self {
        Self::with_space(mode, GizmoSpace::World, origin, rotation, camera, viewport)
    }

    /// Creates a gizmo in the given space.
    pub fn with_space(
        mode: GizmoMode,
        space: GizmoSpace,
        origin: Vec3,
        rotation: Quat,
        camera: &CameraDesc,
        viewport: Vec2,
    ) -> Self {
        let dist = (camera.position - origin).length().max(1e-3);
        // An orthographic view has the same scale everywhere, and its "eye"
        // for view-facing handles is straight back along the view direction
        // (the renderer's eye is far behind the scene).
        let (world_per_pixel, eye) = match camera.ortho_half_extent() {
            Some(half) => {
                let back = camera.view.inverse().transform_vector3(Vec3::Z);
                let back = back.normalize_or(Vec3::Z);
                (2.0 * half / viewport.y.max(1.0), origin + back * dist)
            }
            None => (
                2.0 * dist * (camera.fov_y_radians * 0.5).tan() / viewport.y.max(1.0),
                camera.position,
            ),
        };
        Self {
            mode,
            space,
            origin,
            rotation: rotation.normalize(),
            length: GIZMO_PIXELS * world_per_pixel,
            eye,
            bounds: None,
            handle_scale: 1.0,
        }
    }

    /// Makes the handles `scale` times bigger on screen and easier to hit
    /// (clamped to [`HANDLE_SCALE_RANGE`]).
    pub fn with_handle_scale(mut self, scale: f32) -> Self {
        let s = if scale.is_finite() {
            scale.clamp(*HANDLE_SCALE_RANGE.start(), *HANDLE_SCALE_RANGE.end())
        } else {
            1.0
        };
        self.length *= s / self.handle_scale;
        self.handle_scale = s;
        self
    }

    /// Supplies the object's bounds (required for resize handles).
    pub fn with_bounds(mut self, bounds: Option<GizmoBounds>) -> Self {
        self.bounds = bounds;
        self
    }

    /// World position of a bounding-box face centre.
    pub fn face_center(&self, f: u8) -> Option<Vec3> {
        let b = self.bounds?;
        let center = (b.min + b.max) * 0.5;
        let half = (b.max - b.min) * 0.5;
        let n = face_normal(f);
        let local = (center + n * half) * b.scale;
        Some(self.origin + self.rotation * local)
    }

    /// The world direction of a principal axis (the normal of a plane).
    pub fn axis_dir(&self, axis: Axis) -> Vec3 {
        let local = matches!(self.mode, GizmoMode::Scale | GizmoMode::Resize)
            || self.space == GizmoSpace::Local
            || matches!(axis, Axis::Face(_));
        if local {
            self.rotation * axis.unit()
        } else {
            axis.unit()
        }
    }

    /// The two in-plane directions of a plane handle.
    fn plane_dirs(&self, axis: Axis) -> (Vec3, Vec3) {
        let (a, b) = match axis {
            Axis::XY => (Axis::X, Axis::Y),
            Axis::XZ => (Axis::X, Axis::Z),
            _ => (Axis::Y, Axis::Z),
        };
        (self.axis_dir(a), self.axis_dir(b))
    }

    /// Screen-space handles for drawing and picking.
    pub fn handles(&self, camera: &CameraDesc, viewport: Vec2) -> Vec<Handle> {
        let project = |p: Vec3| world_to_screen(camera, p, viewport);
        let mut out = Vec::new();
        if self.mode == GizmoMode::Resize {
            for f in 0..6u8 {
                if let Some(p) = self.face_center(f).and_then(project) {
                    out.push(Handle {
                        axis: Axis::Face(f),
                        points: vec![p],
                    });
                }
            }
            return out;
        }
        let center = project(self.origin);
        for axis in Axis::XYZ {
            let dir = self.axis_dir(axis);
            let points: Option<Vec<Vec2>> = match self.mode {
                GizmoMode::Translate | GizmoMode::Scale | GizmoMode::Resize => {
                    let pts: Option<Vec<Vec2>> = [self.origin, self.origin + dir * self.length]
                        .into_iter()
                        .map(project)
                        .collect();
                    pts.filter(|p| p[0].distance(p[1]) >= GIZMO_PIXELS * MIN_AXIS_SCREEN_FRACTION)
                }
                GizmoMode::Rotate => {
                    let (u, v) = dir.any_orthonormal_pair();
                    (0..=RING_SEGMENTS)
                        .map(|i| {
                            let a = i as f32 / RING_SEGMENTS as f32 * std::f32::consts::TAU;
                            project(self.origin + (u * a.cos() + v * a.sin()) * self.length * 0.85)
                        })
                        .collect()
                }
            };
            if let Some(points) = points {
                out.push(Handle { axis, points });
            }
        }
        if self.mode == GizmoMode::Translate {
            for plane in Axis::PLANES {
                let (a, b) = self.plane_dirs(plane);
                // Hide planes seen edge-on.
                if (self.eye - self.origin)
                    .normalize_or_zero()
                    .dot(self.axis_dir(plane))
                    .abs()
                    < 0.15
                {
                    continue;
                }
                let (s, e) = (PLANE_START * self.length, PLANE_END * self.length);
                let quad: Option<Vec<Vec2>> = [
                    self.origin + a * s + b * s,
                    self.origin + a * e + b * s,
                    self.origin + a * e + b * e,
                    self.origin + a * s + b * e,
                ]
                .into_iter()
                .map(project)
                .collect();
                if let Some(points) = quad {
                    out.push(Handle {
                        axis: plane,
                        points,
                    });
                }
            }
        }
        if matches!(self.mode, GizmoMode::Scale | GizmoMode::Translate)
            && let Some(c) = center
        {
            out.push(Handle {
                axis: Axis::Center,
                points: vec![c],
            });
        }
        out
    }

    /// The handle under the cursor, if any. The centre and plane handles win
    /// over axes when the cursor is on them.
    pub fn hit(&self, camera: &CameraDesc, viewport: Vec2, cursor: Vec2) -> Option<Axis> {
        let handles = self.handles(camera, viewport);
        if self.mode == GizmoMode::Resize {
            return handles
                .iter()
                .map(|h| (h.points[0].distance(cursor), h.axis))
                .filter(|(d, _)| *d <= FACE_PICK_PIXELS * self.handle_scale)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, a)| a);
        }
        for h in &handles {
            if h.axis == Axis::Center
                && h.points[0].distance(cursor) <= CENTER_PICK_PIXELS * self.handle_scale
            {
                return Some(Axis::Center);
            }
        }
        for h in &handles {
            if h.axis.is_plane() && point_in_quad(cursor, &h.points) {
                return Some(h.axis);
            }
        }
        let mut best: Option<(f32, Axis)> = None;
        for h in &handles {
            if h.axis.is_plane() || h.axis == Axis::Center {
                continue;
            }
            let d = h
                .points
                .windows(2)
                .map(|w| segment_distance(cursor, w[0], w[1]))
                .fold(f32::INFINITY, f32::min);
            if d < PICK_PIXELS * self.handle_scale && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, h.axis));
            }
        }
        best.map(|(_, a)| a)
    }
}

/// State of an active gizmo drag.
#[derive(Clone, Copy, Debug)]
pub struct GizmoDrag {
    /// The gizmo at drag start.
    pub gizmo: Gizmo,
    /// Dragged handle.
    pub axis: Axis,
    /// Entity world transform at drag start.
    pub start_world: Affine3A,
    /// Parent world transform (identity for roots).
    pub parent_world: Affine3A,
    /// Local transform at drag start.
    pub start_local: Transform,
    /// Snap increments used when snapping is on.
    pub snap: Snap,
    /// Axis parameter / plane point / cursor at drag start.
    start_param: f32,
    start_vec: Vec3,
    start_cursor: Vec2,
    /// Screen pixels per world unit along the dragged axis (single-axis
    /// translate/scale). When set, motion is measured along the axis's
    /// on-screen direction, which stays well-behaved when the axis is
    /// foreshortened (a ray/line intersection explodes near grazing angles).
    screen_axis: Option<Vec2>,
}

impl GizmoDrag {
    /// Starts a drag from the initial mouse ray. Returns `None` if the ray
    /// is degenerate for this handle (e.g. axis pointing at the camera).
    pub fn begin(
        gizmo: Gizmo,
        axis: Axis,
        start_local: Transform,
        start_world: Affine3A,
        parent_world: Affine3A,
        ray: (Vec3, Vec3),
        cursor: Vec2,
    ) -> Option<Self> {
        let mut drag = Self {
            gizmo,
            axis,
            start_world,
            parent_world,
            start_local,
            snap: Snap::default(),
            start_param: 0.0,
            start_vec: Vec3::ZERO,
            start_cursor: cursor,
            screen_axis: None,
        };
        match (gizmo.mode, axis) {
            (GizmoMode::Translate, Axis::Center) => {
                let n = (gizmo.eye - gizmo.origin).normalize_or_zero();
                drag.start_vec = ray_plane(ray.0, ray.1, gizmo.origin, n)?;
            }
            (GizmoMode::Translate, a) if a.is_plane() => {
                drag.start_vec = ray_plane(ray.0, ray.1, gizmo.origin, gizmo.axis_dir(a))?;
            }
            (_, Axis::Center) => {}
            (GizmoMode::Resize, Axis::Face(f)) => {
                let c = gizmo.face_center(f)?;
                drag.start_param =
                    closest_line_param(c, gizmo.axis_dir(Axis::Face(f)), ray.0, ray.1)?;
            }
            (GizmoMode::Resize, _) => return None,
            (GizmoMode::Rotate, a) => {
                let n = gizmo.axis_dir(a);
                let p = ray_plane(ray.0, ray.1, gizmo.origin, n)?;
                drag.start_vec = (p - gizmo.origin).normalize_or_zero();
                if drag.start_vec == Vec3::ZERO {
                    return None;
                }
            }
            (_, a) => {
                drag.start_param =
                    closest_line_param(gizmo.origin, gizmo.axis_dir(a), ray.0, ray.1)?;
            }
        }
        Some(drag)
    }

    /// Uses custom snap increments.
    pub fn with_screen_axis(mut self, camera: &CameraDesc, viewport: Vec2) -> Self {
        if self.axis.is_plane() || self.axis == Axis::Center || self.gizmo.mode == GizmoMode::Rotate
        {
            return self;
        }
        let g = &self.gizmo;
        let dir = g.axis_dir(self.axis);
        let base = match self.axis {
            Axis::Face(f) => g.face_center(f).unwrap_or(g.origin),
            _ => g.origin,
        };
        if let (Some(p0), Some(p1)) = (
            world_to_screen(camera, base, viewport),
            world_to_screen(camera, base + dir * g.length, viewport),
        ) {
            let s = (p1 - p0) / g.length.max(1e-6);
            // Below ~4 px per handle length the axis points at the camera.
            if (s * g.length).length() > 4.0 && s.is_finite() {
                self.screen_axis = Some(s);
            }
        }
        self
    }

    /// Axis displacement (world units) of the cursor since the drag began,
    /// measured along the axis on screen; `None` without a screen axis.
    fn screen_param_delta(&self, cursor: Vec2) -> Option<f32> {
        let s = self.screen_axis?;
        let d = cursor - self.start_cursor;
        let len2 = s.length_squared();
        (len2 > 1e-9).then(|| d.dot(s) / len2)
    }

    /// Uses custom snap increments.
    pub fn with_snap(mut self, snap: Snap) -> Self {
        self.snap = snap;
        self
    }

    /// The world-space translation delta of a translate drag (zero for
    /// other modes); used to move several selected entities together.
    pub fn translation_delta(&self, ray: (Vec3, Vec3), cursor: Vec2, snap: bool) -> Vec3 {
        let g = &self.gizmo;
        let step = |v: Vec3| {
            if snap {
                Vec3::new(
                    snap_to(v.x, self.snap.translate),
                    snap_to(v.y, self.snap.translate),
                    snap_to(v.z, self.snap.translate),
                )
            } else {
                v
            }
        };
        match (g.mode, self.axis) {
            (GizmoMode::Translate, Axis::Center) => {
                let n = (g.eye - g.origin).normalize_or_zero();
                ray_plane(ray.0, ray.1, g.origin, n)
                    .map(|p| step(p - self.start_vec))
                    .unwrap_or(Vec3::ZERO)
            }
            (GizmoMode::Translate, a) if a.is_plane() => {
                let n = g.axis_dir(a);
                match ray_plane(ray.0, ray.1, g.origin, n) {
                    Some(p) => {
                        let d = p - self.start_vec;
                        // Snap along the plane's own axes.
                        let (u, v) = g.plane_dirs(a);
                        let (du, dv) = (d.dot(u), d.dot(v));
                        let (du, dv) = if snap {
                            (
                                snap_to(du, self.snap.translate),
                                snap_to(dv, self.snap.translate),
                            )
                        } else {
                            (du, dv)
                        };
                        u * du + v * dv
                    }
                    None => Vec3::ZERO,
                }
            }
            (GizmoMode::Translate, a) => {
                let param = self
                    .screen_param_delta(cursor)
                    .map(|d| self.start_param + d)
                    .or_else(|| closest_line_param(g.origin, g.axis_dir(a), ray.0, ray.1));
                match param {
                    Some(t) => {
                        let mut delta = t - self.start_param;
                        if snap {
                            delta = snap_to(delta, self.snap.translate);
                        }
                        g.axis_dir(a) * delta
                    }
                    None => Vec3::ZERO,
                }
            }
            _ => Vec3::ZERO,
        }
    }

    /// The new local transform for the current mouse ray. `snap` applies
    /// the drag's [`Snap`] increments.
    pub fn update(&self, ray: (Vec3, Vec3), cursor: Vec2, snap: bool) -> Transform {
        let g = &self.gizmo;
        let mut world = Transform::from_affine(&self.start_world);
        match (g.mode, self.axis) {
            (GizmoMode::Translate, a) => {
                // World-space snapping lands on the grid (absolute values,
                // so a crate at 0.13 snaps to 0.25, not to 0.38); local-space
                // snapping moves in whole increments along the local axes.
                let world_snap = snap && g.space == GizmoSpace::World;
                world.translation += self.translation_delta(ray, cursor, snap && !world_snap);
                if world_snap {
                    let step = self.snap.translate;
                    let t = &mut world.translation;
                    let (x, y, z) = match a {
                        Axis::X => (true, false, false),
                        Axis::Y => (false, true, false),
                        Axis::Z => (false, false, true),
                        Axis::XY => (true, true, false),
                        Axis::XZ => (true, false, true),
                        Axis::YZ => (false, true, true),
                        Axis::Center | Axis::Face(_) => (true, true, true),
                    };
                    if x {
                        t.x = snap_to(t.x, step);
                    }
                    if y {
                        t.y = snap_to(t.y, step);
                    }
                    if z {
                        t.z = snap_to(t.z, step);
                    }
                }
            }
            (GizmoMode::Resize, Axis::Face(f)) => {
                let Some(b) = g.bounds else {
                    return self.start_local;
                };
                let c = g.face_center(f).unwrap_or(g.origin);
                let n = g.axis_dir(Axis::Face(f));
                let param = self
                    .screen_param_delta(cursor)
                    .map(|d| self.start_param + d)
                    .or_else(|| closest_line_param(c, n, ray.0, ray.1));
                let Some(t) = param else {
                    return self.start_local;
                };
                let mut delta = t - self.start_param;
                if snap {
                    delta = snap_to(delta, self.snap.translate);
                }
                let ax = (f / 2) as usize;
                let size = (b.max - b.min)[ax] * b.scale[ax].abs();
                if size <= 1e-6 {
                    return self.start_local;
                }
                let new_size = (size + delta).max(0.01);
                let ratio = new_size / size;
                // Keep the opposite face fixed: the centre moves half the
                // growth along the face normal.
                let shift = n * (new_size - size) * 0.5;
                let new_world_t = world.translation + shift;
                let mut local = self.start_local;
                local.scale[ax] *= ratio;
                local.translation = self.parent_world.inverse().transform_point3(new_world_t);
                return local;
            }
            (GizmoMode::Resize, _) => return self.start_local,
            (GizmoMode::Rotate, Axis::Center) => {}
            (GizmoMode::Rotate, a) => {
                let n = g.axis_dir(a);
                if let Some(p) = ray_plane(ray.0, ray.1, g.origin, n) {
                    let v = (p - g.origin).normalize_or_zero();
                    if v != Vec3::ZERO {
                        let mut angle = self.start_vec.cross(v).dot(n).atan2(self.start_vec.dot(v));
                        if snap {
                            angle = snap_to(angle, self.snap.rotate_degrees.to_radians());
                        }
                        world.rotation =
                            (Quat::from_axis_angle(n, angle) * world.rotation).normalize();
                    }
                }
            }
            (GizmoMode::Scale, Axis::Center) => {
                let factor = (1.0 + (cursor.x - self.start_cursor.x) / 100.0).max(0.01);
                let factor = if snap {
                    snap_to(factor, self.snap.scale).max(self.snap.scale.max(0.01))
                } else {
                    factor
                };
                let mut local = self.start_local;
                local.scale *= factor.max(0.01);
                return local;
            }
            (GizmoMode::Scale, a) => {
                let param = self
                    .screen_param_delta(cursor)
                    .map(|d| self.start_param + d)
                    .or_else(|| closest_line_param(g.origin, g.axis_dir(a), ray.0, ray.1));
                if let Some(t) = param
                    && self.start_param.abs() > 1e-6
                {
                    let mut ratio = (t / self.start_param).max(0.01);
                    if snap {
                        ratio = snap_to(ratio, self.snap.scale).max(self.snap.scale.max(0.01));
                    }
                    let mut local = self.start_local;
                    match a {
                        Axis::X => local.scale.x *= ratio,
                        Axis::Y => local.scale.y *= ratio,
                        Axis::Z => local.scale.z *= ratio,
                        _ => {}
                    }
                    return local;
                }
                return self.start_local;
            }
        }
        // Convert the new world pose back into the parent's space.
        let world_affine = Affine3A::from_scale_rotation_translation(
            Transform::from_affine(&self.start_world).scale,
            world.rotation,
            world.translation,
        );
        let mut local = Transform::from_affine(&(self.parent_world.inverse() * world_affine));
        local.scale = self.start_local.scale;
        local
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{EditorCamera, screen_ray};

    fn setup(mode: GizmoMode) -> (CameraDesc, Vec2, Gizmo) {
        let cam = EditorCamera {
            focus: Vec3::ZERO,
            yaw: 0.4,
            pitch: 0.3,
            distance: 10.0,
            fov_y_degrees: 60.0,
            ortho: false,
        }
        .desc();
        let size = Vec2::new(800.0, 600.0);
        let g = Gizmo::new(mode, Vec3::ZERO, Quat::IDENTITY, &cam, size);
        (cam, size, g)
    }

    #[test]
    fn closest_param_and_plane() {
        let t =
            closest_line_param(Vec3::ZERO, Vec3::X, Vec3::new(3.0, 5.0, 0.0), Vec3::NEG_Y).unwrap();
        assert!((t - 3.0).abs() < 1e-5);
        assert!(closest_line_param(Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::X).is_none());
        let p = ray_plane(Vec3::new(1.0, 5.0, 2.0), Vec3::NEG_Y, Vec3::ZERO, Vec3::Y).unwrap();
        assert!(p.abs_diff_eq(Vec3::new(1.0, 0.0, 2.0), 1e-5));
        assert!(ray_plane(Vec3::new(1.0, 5.0, 2.0), Vec3::Y, Vec3::ZERO, Vec3::Y).is_none());
    }

    #[test]
    fn gizmo_has_constant_screen_size() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        let handles: Vec<Handle> = g
            .handles(&cam, size)
            .into_iter()
            .filter(|h| Axis::XYZ.contains(&h.axis))
            .collect();
        assert_eq!(handles.len(), 3);
        for h in &handles {
            let len = h.points[0].distance(h.points[1]);
            assert!(len > 20.0 && len <= GIZMO_PIXELS * 1.05, "{len}");
        }
    }

    #[test]
    fn hit_testing_finds_axes() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        for h in g
            .handles(&cam, size)
            .into_iter()
            .filter(|h| Axis::XYZ.contains(&h.axis))
        {
            let mid = h.points[0] + (h.points[1] - h.points[0]) * 0.75;
            assert_eq!(g.hit(&cam, size, mid), Some(h.axis));
        }
        assert_eq!(g.hit(&cam, size, Vec2::new(5.0, 5.0)), None);
        let (cam, size, g) = setup(GizmoMode::Scale);
        let c = world_to_screen(&cam, Vec3::ZERO, size).unwrap();
        assert_eq!(
            g.hit(&cam, size, c + Vec2::new(1.0, 1.0)),
            Some(Axis::Center)
        );
        let (cam, size, g) = setup(GizmoMode::Rotate);
        let ring = g
            .handles(&cam, size)
            .into_iter()
            .find(|h| h.axis == Axis::Y)
            .unwrap();
        assert!(g.hit(&cam, size, ring.points[7]).is_some());
    }

    #[test]
    fn translate_drag_follows_mouse_along_axis() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        let start = world_to_screen(&cam, Vec3::new(0.5, 0.0, 0.0) * g.length, size).unwrap();
        let end = world_to_screen(&cam, Vec3::new(2.5, 0.0, 0.0), size).unwrap();
        let drag = GizmoDrag::begin(
            g,
            Axis::X,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, start, size),
            start,
        )
        .unwrap();
        let t = drag.update(screen_ray(&cam, end, size), end, false);
        let expected = 2.5 - 0.5 * g.length;
        assert!(
            (t.translation.x - expected).abs() < 1e-2,
            "{} vs {expected}",
            t.translation.x
        );
        assert!(t.translation.y.abs() < 1e-4 && t.translation.z.abs() < 1e-4);
        let snapped = drag.update(screen_ray(&cam, end, size), end, true);
        assert!((snapped.translation.x / 0.25).fract().abs() < 1e-4);
    }

    #[test]
    fn translate_respects_parent_space() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        let parent = Affine3A::from_scale_rotation_translation(
            Vec3::splat(2.0),
            Quat::IDENTITY,
            Vec3::new(10.0, 0.0, 0.0),
        );
        let start = world_to_screen(&cam, Vec3::new(0.5, 0.0, 0.0) * g.length, size).unwrap();
        let end = world_to_screen(&cam, Vec3::new(1.0, 0.0, 0.0) * g.length, size).unwrap();
        let drag = GizmoDrag::begin(
            g,
            Axis::X,
            Transform::from_translation(Vec3::new(-5.0, 0.0, 0.0)),
            Affine3A::IDENTITY,
            parent,
            screen_ray(&cam, start, size),
            start,
        )
        .unwrap();
        let t = drag.update(screen_ray(&cam, end, size), end, false);
        // World moved by 0.5*len; in parent space (scale 2) that's 0.25*len.
        let expected = (-10.0 + 0.5 * g.length) / 2.0;
        assert!(
            (t.translation.x - expected).abs() < 1e-2,
            "{} vs {expected}",
            t.translation.x
        );
    }

    #[test]
    fn rotate_drag_produces_rotation_about_axis() {
        let (cam, size, g) = setup(GizmoMode::Rotate);
        let ring = g
            .handles(&cam, size)
            .into_iter()
            .find(|h| h.axis == Axis::Y)
            .unwrap();
        let start = ring.points[0];
        let end = ring.points[RING_SEGMENTS / 4];
        let drag = GizmoDrag::begin(
            g,
            Axis::Y,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, start, size),
            start,
        )
        .unwrap();
        let t = drag.update(screen_ray(&cam, end, size), end, false);
        let (axis, angle) = t.rotation.to_axis_angle();
        assert!(
            (angle - std::f32::consts::FRAC_PI_2).abs() < 0.05,
            "{angle}"
        );
        assert!(axis.abs().abs_diff_eq(Vec3::Y, 1e-3));
        let snapped = drag.update(screen_ray(&cam, end, size), end, true);
        let (_, a) = snapped.rotation.to_axis_angle();
        assert!(
            (a.to_degrees() / 15.0).fract().abs() < 1e-3 || (a.to_degrees() / 15.0).fract() > 0.999
        );
    }

    #[test]
    fn scale_drag() {
        let (cam, size, g) = setup(GizmoMode::Scale);
        let start = world_to_screen(&cam, Vec3::new(0.5, 0.0, 0.0) * g.length, size).unwrap();
        let end = world_to_screen(&cam, Vec3::new(1.0, 0.0, 0.0) * g.length, size).unwrap();
        let drag = GizmoDrag::begin(
            g,
            Axis::X,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, start, size),
            start,
        )
        .unwrap();
        let t = drag.update(screen_ray(&cam, end, size), end, false);
        assert!((t.scale.x - 2.0).abs() < 0.02, "{}", t.scale.x);
        assert_eq!(t.scale.y, 1.0);
        let center = world_to_screen(&cam, Vec3::ZERO, size).unwrap();
        let drag = GizmoDrag::begin(
            g,
            Axis::Center,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, center, size),
            center,
        )
        .unwrap();
        let t = drag.update(
            screen_ray(&cam, center, size),
            center + Vec2::new(100.0, 0.0),
            false,
        );
        assert!(t.scale.abs_diff_eq(Vec3::splat(2.0), 1e-4));
    }

    #[test]
    fn plane_handle_moves_in_plane() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        let xz = g
            .handles(&cam, size)
            .into_iter()
            .find(|h| h.axis == Axis::XZ)
            .expect("XZ plane visible from above");
        let c = (xz.points[0] + xz.points[2]) * 0.5;
        assert_eq!(g.hit(&cam, size, c), Some(Axis::XZ));
        let drag = GizmoDrag::begin(
            g,
            Axis::XZ,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, c, size),
            c,
        )
        .unwrap();
        let end = c + Vec2::new(40.0, 25.0);
        let t = drag.update(screen_ray(&cam, end, size), end, false);
        assert!(t.translation.y.abs() < 1e-4, "stays on the plane");
        assert!(t.translation.length() > 0.01);
    }

    #[test]
    fn center_translate_moves_in_screen_plane() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        let c = world_to_screen(&cam, Vec3::ZERO, size).unwrap();
        assert_eq!(g.hit(&cam, size, c), Some(Axis::Center));
        let drag = GizmoDrag::begin(
            g,
            Axis::Center,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, c, size),
            c,
        )
        .unwrap();
        let end = c + Vec2::new(30.0, 0.0);
        let t = drag.update(screen_ray(&cam, end, size), end, false);
        let back = world_to_screen(&cam, t.translation, size).unwrap();
        assert!(back.distance(end) < 0.5, "{back:?} vs {end:?}");
    }

    #[test]
    fn local_space_axes_follow_rotation() {
        let (cam, size, _) = setup(GizmoMode::Translate);
        let rot = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let world = Gizmo::with_space(
            GizmoMode::Translate,
            GizmoSpace::World,
            Vec3::ZERO,
            rot,
            &cam,
            size,
        );
        let local = Gizmo::with_space(
            GizmoMode::Translate,
            GizmoSpace::Local,
            Vec3::ZERO,
            rot,
            &cam,
            size,
        );
        assert!(world.axis_dir(Axis::X).abs_diff_eq(Vec3::X, 1e-5));
        assert!(local.axis_dir(Axis::X).abs_diff_eq(Vec3::NEG_Z, 1e-5));
    }

    #[test]
    fn axes_pointing_at_the_camera_are_hidden() {
        let cam = EditorCamera {
            focus: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            distance: 10.0,
            fov_y_degrees: 60.0,
            ortho: false,
        }
        .desc();
        let size = Vec2::new(800.0, 600.0);
        let g = Gizmo::new(GizmoMode::Translate, Vec3::ZERO, Quat::IDENTITY, &cam, size);
        let axes: Vec<Axis> = g.handles(&cam, size).iter().map(|h| h.axis).collect();
        let view_axis = if (cam.position.normalize().dot(Vec3::Z)).abs() > 0.9 {
            Axis::Z
        } else {
            Axis::X
        };
        assert!(!axes.contains(&view_axis), "{axes:?}");
    }

    #[test]
    fn orthographic_views_size_the_gizmo_by_zoom_not_eye_distance() {
        let mut ec = EditorCamera::default();
        ec.set_axis_view(crate::camera::AxisView::Top, true);
        let cam = ec.desc();
        let size = Vec2::new(800.0, 600.0);
        let g = Gizmo::new(GizmoMode::Translate, Vec3::ZERO, Quat::IDENTITY, &cam, size);
        let expected = GIZMO_PIXELS * ec.world_per_pixel(size.y);
        assert!(
            (g.length - expected).abs() < 1e-4,
            "{} vs {expected}",
            g.length
        );
        // View-facing handles face straight up out of a top view.
        assert!((g.eye - g.origin).normalize().abs_diff_eq(Vec3::Y, 1e-4));
        // The X axis of a top view is drawn and draggable.
        let axes: Vec<Axis> = g.handles(&cam, size).iter().map(|h| h.axis).collect();
        assert!(
            axes.contains(&Axis::X) && axes.contains(&Axis::Z),
            "{axes:?}"
        );
        assert!(!axes.contains(&Axis::Y), "Y points at the viewer: {axes:?}");
    }

    #[test]
    fn screen_axis_drag_is_linear_and_bounded_at_grazing_angles() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        let start = world_to_screen(&cam, Vec3::new(0.5, 0.0, 0.0) * g.length, size).unwrap();
        let drag = GizmoDrag::begin(
            g,
            Axis::X,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, start, size),
            start,
        )
        .unwrap()
        .with_screen_axis(&cam, size);
        let p_axis =
            world_to_screen(&cam, Vec3::new(0.5 * g.length + 1.0, 0.0, 0.0), size).unwrap();
        let step = p_axis - start;
        let a = drag.update(screen_ray(&cam, start + step, size), start + step, false);
        let b = drag.update(
            screen_ray(&cam, start + step * 2.0, size),
            start + step * 2.0,
            false,
        );
        assert!((a.translation.x - 1.0).abs() < 0.05, "{}", a.translation.x);
        assert!(
            (b.translation.x - 2.0 * a.translation.x).abs() < 1e-3,
            "linear"
        );
        // Moving perpendicular to the on-screen axis does nothing.
        let perp = Vec2::new(-step.y, step.x);
        let c = drag.update(screen_ray(&cam, start + perp, size), start + perp, false);
        assert!(c.translation.x.abs() < 1e-3);
    }

    #[test]
    fn resize_face_keeps_the_opposite_face_fixed() {
        let (cam, size, _) = setup(GizmoMode::Resize);
        let g = Gizmo::new(GizmoMode::Resize, Vec3::ZERO, Quat::IDENTITY, &cam, size).with_bounds(
            Some(GizmoBounds {
                min: Vec3::splat(-0.5),
                max: Vec3::splat(0.5),
                scale: Vec3::new(2.0, 1.0, 1.0),
            }),
        );
        assert_eq!(g.handles(&cam, size).len(), 6);
        let px = world_to_screen(&cam, Vec3::new(1.0, 0.0, 0.0), size).unwrap();
        assert_eq!(g.hit(&cam, size, px), Some(Axis::Face(0)));
        let start_local = Transform {
            scale: Vec3::new(2.0, 1.0, 1.0),
            ..Transform::IDENTITY
        };
        let drag = GizmoDrag::begin(
            g,
            Axis::Face(0),
            start_local,
            start_local.to_affine(),
            Affine3A::IDENTITY,
            screen_ray(&cam, px, size),
            px,
        )
        .unwrap()
        .with_screen_axis(&cam, size);
        let target = world_to_screen(&cam, Vec3::new(2.0, 0.0, 0.0), size).unwrap();
        let t = drag.update(screen_ray(&cam, target, size), target, false);
        // Width 2 -> 3 (face moved from x=1 to x=2); the -X face stays at -1.
        assert!((t.scale.x - 3.0).abs() < 0.05, "{}", t.scale.x);
        let left = t.translation.x - t.scale.x * 0.5;
        assert!((left + 1.0).abs() < 0.03, "left face at {left}");
        assert_eq!(t.scale.y, 1.0);
        // Without bounds there are no handles.
        let none = Gizmo::new(GizmoMode::Resize, Vec3::ZERO, Quat::IDENTITY, &cam, size);
        assert!(none.handles(&cam, size).is_empty());
    }

    #[test]
    fn custom_snap_increments() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        let start = world_to_screen(&cam, Vec3::new(0.5, 0.0, 0.0) * g.length, size).unwrap();
        let end = world_to_screen(&cam, Vec3::new(2.3, 0.0, 0.0), size).unwrap();
        let drag = GizmoDrag::begin(
            g,
            Axis::X,
            Transform::IDENTITY,
            Affine3A::IDENTITY,
            Affine3A::IDENTITY,
            screen_ray(&cam, start, size),
            start,
        )
        .unwrap()
        .with_snap(Snap {
            translate: 1.0,
            ..Snap::default()
        });
        let t = drag.update(screen_ray(&cam, end, size), end, true);
        assert!((t.translation.x - t.translation.x.round()).abs() < 1e-4);
        // Absolute snapping: an object starting off-grid lands on the grid.
        let off = GizmoDrag::begin(
            g,
            Axis::X,
            Transform::from_translation(Vec3::new(0.13, 0.0, 0.0)),
            Affine3A::from_translation(Vec3::new(0.13, 0.0, 0.0)),
            Affine3A::IDENTITY,
            screen_ray(&cam, start, size),
            start,
        )
        .unwrap();
        let t = off.update(screen_ray(&cam, end, size), end, true);
        assert!(
            (t.translation.x / 0.25 - (t.translation.x / 0.25).round()).abs() < 1e-4,
            "{}",
            t.translation.x
        );
        assert!(snap_to(1.3, 0.0) == 1.3, "zero step disables snapping");
    }
}
