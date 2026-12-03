//! The editor viewport camera (orbit / pan / zoom / fly) and screen-ray math.

use ember_runtime::core::glam::{Mat4, Quat, Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;

/// An orbit camera around a focus point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorCamera {
    /// Point the camera orbits around.
    pub focus: Vec3,
    /// Horizontal angle in radians.
    pub yaw: f32,
    /// Vertical angle in radians (positive looks down).
    pub pitch: f32,
    /// Distance from the focus.
    pub distance: f32,
    /// Vertical field of view in degrees.
    pub fov_y_degrees: f32,
}

impl Default for EditorCamera {
    fn default() -> Self {
        Self {
            focus: Vec3::ZERO,
            yaw: 0.6,
            pitch: 0.45,
            distance: 14.0,
            fov_y_degrees: 60.0,
        }
    }
}

const MIN_DISTANCE: f32 = 0.05;
const MAX_DISTANCE: f32 = 5000.0;
const PITCH_LIMIT: f32 = 1.55;

impl EditorCamera {
    /// Rotation of the camera.
    pub fn rotation(&self) -> Quat {
        Quat::from_rotation_y(self.yaw) * Quat::from_rotation_x(-self.pitch)
    }

    /// Camera position in world space.
    pub fn position(&self) -> Vec3 {
        self.focus + self.rotation() * Vec3::new(0.0, 0.0, self.distance)
    }

    /// Unit forward vector.
    pub fn forward(&self) -> Vec3 {
        self.rotation() * Vec3::NEG_Z
    }

    /// Unit right vector.
    pub fn right(&self) -> Vec3 {
        self.rotation() * Vec3::X
    }

    /// Unit up vector.
    pub fn up(&self) -> Vec3 {
        self.rotation() * Vec3::Y
    }

    /// Near plane scaled with distance for depth precision.
    pub fn near(&self) -> f32 {
        (self.distance * 0.005).clamp(0.01, 1.0)
    }

    /// Far plane.
    pub fn far(&self) -> f32 {
        (self.distance * 50.0).max(1000.0)
    }

    /// Renderer camera description.
    pub fn desc(&self) -> CameraDesc {
        let view = Mat4::from_rotation_translation(self.rotation(), self.position()).inverse();
        CameraDesc {
            view,
            position: self.position(),
            fov_y_radians: self.fov_y_degrees.to_radians(),
            near: self.near(),
            far: self.far(),
            ortho_half_height: None,
            exposure_compensation: 0.0,
            grading: None,
            // The editor view stays sharp; depth of field belongs to game cameras.
            depth_of_field: None,
        }
    }

    /// Orbits by mouse movement (pixels).
    pub fn orbit(&mut self, delta: Vec2) {
        self.yaw -= delta.x * 0.008;
        self.pitch = (self.pitch + delta.y * 0.008).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Pans the focus by mouse movement (pixels) in a viewport of `height` pixels.
    pub fn pan(&mut self, delta: Vec2, viewport_height: f32) {
        let world_per_pixel = 2.0 * self.distance * (self.fov_y_degrees.to_radians() * 0.5).tan()
            / viewport_height.max(1.0);
        self.focus += (-self.right() * delta.x + self.up() * delta.y) * world_per_pixel;
    }

    /// Zooms by scroll lines (positive zooms in).
    pub fn zoom(&mut self, lines: f32) {
        self.distance = (self.distance * 0.88f32.powf(lines)).clamp(MIN_DISTANCE, MAX_DISTANCE);
    }

    /// Flies (moves focus and camera together) in camera space.
    pub fn fly(&mut self, local: Vec3, amount: f32) {
        let world = self.right() * local.x + self.up() * local.y + self.forward() * -local.z;
        self.focus += world * amount;
    }

    /// Frames a sphere so it fills about half the view, leaving context
    /// around it.
    pub fn frame(&mut self, center: Vec3, radius: f32) {
        self.focus = center;
        let r = radius.max(0.6);
        self.distance = (r / (self.fov_y_degrees.to_radians() * 0.5).sin() * 2.2)
            .clamp(MIN_DISTANCE, MAX_DISTANCE);
    }

    /// Free-look: turns the camera in place (the eye stays put and the focus
    /// moves), like holding the right mouse button in Unity or Godot.
    pub fn look(&mut self, delta: Vec2, sensitivity: f32, invert_y: bool) {
        let eye = self.position();
        let dy = if invert_y { -delta.y } else { delta.y };
        self.yaw -= delta.x * 0.004 * sensitivity;
        self.pitch = (self.pitch + dy * 0.004 * sensitivity).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        self.focus = eye + self.forward() * self.distance;
    }

    /// Places the camera at `eye` looking along `rotation`'s forward axis.
    pub fn look_from(&mut self, eye: Vec3, rotation: Quat) {
        let fwd = (rotation * Vec3::NEG_Z).normalize_or_zero();
        if fwd == Vec3::ZERO || !eye.is_finite() {
            return;
        }
        self.yaw = (-fwd.x).atan2(-fwd.z);
        self.pitch = (-fwd.y)
            .clamp(-1.0, 1.0)
            .asin()
            .clamp(-PITCH_LIMIT, PITCH_LIMIT);
        self.focus = eye + self.forward() * self.distance;
    }

    /// Snaps to an axis-aligned view (keeping focus and distance).
    pub fn set_view(&mut self, yaw: f32, pitch: f32) {
        self.yaw = yaw;
        self.pitch = pitch.clamp(-PITCH_LIMIT, PITCH_LIMIT);
    }

    /// Serializable state: focus, yaw, pitch, distance.
    pub fn to_array(&self) -> [f32; 6] {
        [
            self.focus.x,
            self.focus.y,
            self.focus.z,
            self.yaw,
            self.pitch,
            self.distance,
        ]
    }

    /// Restores [`EditorCamera::to_array`] (ignores non-finite values).
    pub fn set_from_array(&mut self, a: [f32; 6]) {
        if a.iter().all(|v| v.is_finite()) {
            self.focus = Vec3::new(a[0], a[1], a[2]);
            self.yaw = a[3];
            self.pitch = a[4].clamp(-PITCH_LIMIT, PITCH_LIMIT);
            self.distance = a[5].clamp(MIN_DISTANCE, MAX_DISTANCE);
        }
    }
}

pub use ember_runtime::render::{screen_ray, world_to_screen};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_keeps_the_eye_in_place() {
        let mut c = EditorCamera::default();
        let eye = c.position();
        c.look(Vec2::new(40.0, -25.0), 1.0, false);
        assert!(c.position().abs_diff_eq(eye, 1e-3));
        let yaw = c.yaw;
        c.look(Vec2::new(10.0, 0.0), 1.0, false);
        assert!(c.yaw < yaw);
    }

    #[test]
    fn look_from_matches_rotation() {
        let mut c = EditorCamera::default();
        let rot = Quat::from_rotation_y(0.7) * Quat::from_rotation_x(-0.3);
        let eye = Vec3::new(3.0, 2.0, 1.0);
        c.look_from(eye, rot);
        assert!(c.position().abs_diff_eq(eye, 1e-3));
        assert!(c.forward().abs_diff_eq(rot * Vec3::NEG_Z, 1e-4));
        c.look_from(Vec3::splat(f32::NAN), rot);
        assert!(c.position().is_finite());
    }

    #[test]
    fn array_round_trip() {
        let c = EditorCamera {
            focus: Vec3::new(1.0, 2.0, 3.0),
            ..EditorCamera::default()
        };
        let a = c.to_array();
        let mut d = EditorCamera::default();
        d.set_from_array(a);
        assert_eq!(c, d);
        d.set_from_array([f32::NAN; 6]);
        assert_eq!(c, d);
    }

    #[test]
    fn default_camera_looks_at_focus() {
        let c = EditorCamera::default();
        let to_focus = (c.focus - c.position()).normalize();
        assert!(c.forward().abs_diff_eq(to_focus, 1e-5));
        assert!((c.position() - c.focus).length() - c.distance < 1e-4);
    }

    #[test]
    fn orbit_pan_zoom() {
        let mut c = EditorCamera::default();
        let d0 = c.distance;
        c.zoom(1.0);
        assert!(c.distance < d0);
        c.zoom(-100.0);
        assert_eq!(c.distance, MAX_DISTANCE);
        c.zoom(1000.0);
        assert_eq!(c.distance, MIN_DISTANCE);
        c.orbit(Vec2::new(0.0, 10_000.0));
        assert_eq!(c.pitch, PITCH_LIMIT);
        let f0 = c.focus;
        c.pan(Vec2::new(10.0, 0.0), 600.0);
        assert!(
            (c.focus - f0).dot(c.right()) < 0.0,
            "dragging right moves the world right"
        );
        c.fly(Vec3::new(0.0, 0.0, -1.0), 2.0);
    }

    #[test]
    fn screen_ray_round_trip() {
        let c = EditorCamera::default().desc();
        let size = Vec2::new(800.0, 600.0);
        let p = Vec3::new(1.0, 0.5, -2.0);
        let s = world_to_screen(&c, p, size).unwrap();
        let (o, d) = screen_ray(&c, s, size);
        // The ray passes through the point.
        let t = (p - o).dot(d);
        assert!((o + d * t).abs_diff_eq(p, 1e-3), "{} vs {p}", o + d * t);
        // The centre pixel looks straight ahead.
        let (_, d) = screen_ray(&c, size * 0.5, size);
        assert!(d.abs_diff_eq(EditorCamera::default().forward(), 1e-4));
    }

    #[test]
    fn points_behind_camera_are_not_projected() {
        let cam = EditorCamera::default();
        let behind = cam.position() - cam.forward() * 5.0;
        assert!(world_to_screen(&cam.desc(), behind, Vec2::new(100.0, 100.0)).is_none());
    }

    #[test]
    fn frame_fits_sphere() {
        let mut c = EditorCamera::default();
        c.frame(Vec3::new(5.0, 0.0, 0.0), 2.0);
        assert_eq!(c.focus, Vec3::new(5.0, 0.0, 0.0));
        assert!(c.distance > 2.0);
    }
}
