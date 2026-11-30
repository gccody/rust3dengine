//! Transform gizmos (translate / rotate / scale): hit-testing and drag math.
//!
//! The math is independent of egui so it can be unit-tested; the GUI draws
//! the handles described by [`Gizmo::handles`] and feeds mouse rays into
//! [`GizmoDrag`].

use ember_runtime::core::Transform;
use ember_runtime::core::glam::{Affine3A, Quat, Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;

use crate::camera::world_to_screen;

/// Which transform the gizmo edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GizmoMode {
    /// Move along world axes.
    #[default]
    Translate,
    /// Rotate around world axes.
    Rotate,
    /// Scale along local axes (centre handle: uniform).
    Scale,
}

/// One gizmo axis (or the centre handle).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// X axis (red).
    X,
    /// Y axis (green).
    Y,
    /// Z axis (blue).
    Z,
    /// Centre handle (uniform scale / screen-plane move).
    Center,
}

impl Axis {
    /// The three principal axes.
    pub const XYZ: [Axis; 3] = [Axis::X, Axis::Y, Axis::Z];

    /// Unit vector.
    pub fn unit(self) -> Vec3 {
        match self {
            Axis::X => Vec3::X,
            Axis::Y => Vec3::Y,
            Axis::Z => Vec3::Z,
            Axis::Center => Vec3::ZERO,
        }
    }

    /// Display color (linear RGB in 0..1).
    pub fn color(self) -> [f32; 3] {
        match self {
            Axis::X => [0.92, 0.25, 0.25],
            Axis::Y => [0.35, 0.85, 0.3],
            Axis::Z => [0.3, 0.5, 0.95],
            Axis::Center => [0.9, 0.9, 0.9],
        }
    }
}

/// Screen-space size of the gizmo in pixels.
pub const GIZMO_PIXELS: f32 = 90.0;
/// Pick tolerance in pixels.
pub const PICK_PIXELS: f32 = 9.0;
const RING_SEGMENTS: usize = 48;

/// A gizmo placed at an entity.
#[derive(Clone, Copy, Debug)]
pub struct Gizmo {
    /// Mode.
    pub mode: GizmoMode,
    /// World-space centre.
    pub origin: Vec3,
    /// World rotation of the entity (scale handles follow it).
    pub rotation: Quat,
    /// World length of an axis handle.
    pub length: f32,
}

/// A drawable handle: a polyline in screen space.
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
    /// Creates a gizmo whose handles cover about [`GIZMO_PIXELS`] on screen.
    pub fn new(
        mode: GizmoMode,
        origin: Vec3,
        rotation: Quat,
        camera: &CameraDesc,
        viewport: Vec2,
    ) -> Self {
        let dist = (camera.position - origin).length().max(1e-3);
        let world_per_pixel = 2.0 * dist * (camera.fov_y_radians * 0.5).tan() / viewport.y.max(1.0);
        Self {
            mode,
            origin,
            rotation,
            length: GIZMO_PIXELS * world_per_pixel,
        }
    }

    /// The world direction an axis handle points to.
    pub fn axis_dir(&self, axis: Axis) -> Vec3 {
        match self.mode {
            GizmoMode::Scale => self.rotation * axis.unit(),
            _ => axis.unit(),
        }
    }

    /// Screen-space handles for drawing and picking.
    pub fn handles(&self, camera: &CameraDesc, viewport: Vec2) -> Vec<Handle> {
        let project = |p: Vec3| world_to_screen(camera, p, viewport);
        let mut out = Vec::new();
        for axis in Axis::XYZ {
            let dir = self.axis_dir(axis);
            let points: Option<Vec<Vec2>> = match self.mode {
                GizmoMode::Translate | GizmoMode::Scale => {
                    [self.origin, self.origin + dir * self.length]
                        .into_iter()
                        .map(project)
                        .collect()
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
        if self.mode == GizmoMode::Scale
            && let Some(c) = project(self.origin)
        {
            out.push(Handle {
                axis: Axis::Center,
                points: vec![c],
            });
        }
        out
    }

    /// The handle under the cursor, if any.
    pub fn hit(&self, camera: &CameraDesc, viewport: Vec2, cursor: Vec2) -> Option<Axis> {
        let mut best: Option<(f32, Axis)> = None;
        for h in self.handles(camera, viewport) {
            let d = if h.points.len() == 1 {
                h.points[0].distance(cursor) - 4.0
            } else {
                h.points
                    .windows(2)
                    .map(|w| segment_distance(cursor, w[0], w[1]))
                    .fold(f32::INFINITY, f32::min)
            };
            if d < PICK_PIXELS && best.is_none_or(|(bd, _)| d < bd) {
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
    /// Axis parameter / plane vector / cursor at drag start.
    start_param: f32,
    start_vec: Vec3,
    start_cursor: Vec2,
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
            start_param: 0.0,
            start_vec: Vec3::ZERO,
            start_cursor: cursor,
        };
        match (gizmo.mode, axis) {
            (_, Axis::Center) => {}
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

    /// The new local transform for the current mouse ray. `snap` enables
    /// increments (0.25 units, 15°, 0.1 scale).
    pub fn update(&self, ray: (Vec3, Vec3), cursor: Vec2, snap: bool) -> Transform {
        let g = &self.gizmo;
        let mut world = Transform::from_affine(&self.start_world);
        match (g.mode, self.axis) {
            (GizmoMode::Translate, Axis::Center) | (GizmoMode::Rotate, Axis::Center) => {}
            (GizmoMode::Translate, a) => {
                if let Some(t) = closest_line_param(g.origin, g.axis_dir(a), ray.0, ray.1) {
                    let mut delta = t - self.start_param;
                    if snap {
                        delta = (delta / 0.25).round() * 0.25;
                    }
                    world.translation += g.axis_dir(a) * delta;
                }
            }
            (GizmoMode::Rotate, a) => {
                let n = g.axis_dir(a);
                if let Some(p) = ray_plane(ray.0, ray.1, g.origin, n) {
                    let v = (p - g.origin).normalize_or_zero();
                    if v != Vec3::ZERO {
                        let mut angle = self.start_vec.cross(v).dot(n).atan2(self.start_vec.dot(v));
                        if snap {
                            let step = 15f32.to_radians();
                            angle = (angle / step).round() * step;
                        }
                        world.rotation =
                            (Quat::from_axis_angle(n, angle) * world.rotation).normalize();
                    }
                }
            }
            (GizmoMode::Scale, Axis::Center) => {
                let factor = (1.0 + (cursor.x - self.start_cursor.x) / 100.0).max(0.01);
                let factor = if snap {
                    (factor * 10.0).round() / 10.0
                } else {
                    factor
                };
                let mut local = self.start_local;
                local.scale *= factor.max(0.01);
                return local;
            }
            (GizmoMode::Scale, a) => {
                if let Some(t) = closest_line_param(g.origin, g.axis_dir(a), ray.0, ray.1)
                    && self.start_param.abs() > 1e-6
                {
                    let mut ratio = (t / self.start_param).max(0.01);
                    if snap {
                        ratio = ((ratio * 10.0).round() / 10.0).max(0.1);
                    }
                    let mut local = self.start_local;
                    match a {
                        Axis::X => local.scale.x *= ratio,
                        Axis::Y => local.scale.y *= ratio,
                        Axis::Z => local.scale.z *= ratio,
                        Axis::Center => {}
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
        let handles = g.handles(&cam, size);
        assert_eq!(handles.len(), 3);
        for h in &handles {
            let len = h.points[0].distance(h.points[1]);
            assert!(len > 20.0 && len <= GIZMO_PIXELS * 1.05, "{len}");
        }
    }

    #[test]
    fn hit_testing_finds_axes() {
        let (cam, size, g) = setup(GizmoMode::Translate);
        for h in g.handles(&cam, size) {
            let mid = (h.points[0] + h.points[1]) * 0.5;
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
}
