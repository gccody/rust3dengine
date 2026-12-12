//! The editor viewport camera (orbit / pan / zoom / fly), its orthographic
//! axis views, saved views (bookmarks) and screen-ray math.
//!
//! Level designers line pieces up in flat top/front/side views and come
//! back to the same vantage points again and again, so the camera has an
//! orthographic mode whose zoom matches the perspective view at the focus
//! (switching keeps the framing), exact axis views, and a serializable
//! [`CameraBookmark`]. All of it is plain math, unit tested here; the
//! viewport only maps mouse and keys onto these calls.

use ember_runtime::core::glam::{Mat4, Quat, Vec2, Vec3};
use ember_runtime::renderer::CameraDesc;
use serde::{Deserialize, Serialize};

/// The six axis-aligned views (each looks at the focus from the named side).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AxisView {
    /// From +Y looking down (screen up is -Z, screen right is +X).
    Top,
    /// From -Y looking up.
    Bottom,
    /// From +Z looking along -Z (screen right is +X).
    Front,
    /// From -Z looking along +Z.
    Back,
    /// From +X looking along -X.
    Right,
    /// From -X looking along +X.
    Left,
}

impl AxisView {
    /// Every axis view, in menu order.
    pub const ALL: [AxisView; 6] = [
        AxisView::Top,
        AxisView::Front,
        AxisView::Right,
        AxisView::Bottom,
        AxisView::Back,
        AxisView::Left,
    ];

    /// The camera's (yaw, pitch) for this view.
    pub fn angles(self) -> (f32, f32) {
        use std::f32::consts::{FRAC_PI_2, PI};
        match self {
            AxisView::Top => (0.0, FRAC_PI_2),
            AxisView::Bottom => (0.0, -FRAC_PI_2),
            AxisView::Front => (0.0, 0.0),
            AxisView::Back => (PI, 0.0),
            AxisView::Right => (FRAC_PI_2, 0.0),
            AxisView::Left => (-FRAC_PI_2, 0.0),
        }
    }

    /// The side the camera looks from (unit vector from the focus to the eye).
    pub fn side(self) -> Vec3 {
        match self {
            AxisView::Top => Vec3::Y,
            AxisView::Bottom => Vec3::NEG_Y,
            AxisView::Front => Vec3::Z,
            AxisView::Back => Vec3::NEG_Z,
            AxisView::Right => Vec3::X,
            AxisView::Left => Vec3::NEG_X,
        }
    }

    /// Display name ("Top", ...).
    pub fn label(self) -> &'static str {
        match self {
            AxisView::Top => "Top",
            AxisView::Bottom => "Bottom",
            AxisView::Front => "Front",
            AxisView::Back => "Back",
            AxisView::Right => "Right",
            AxisView::Left => "Left",
        }
    }

    /// Parses a view name (`"top"`, `"Front"`, ...; case-insensitive).
    pub fn from_name(name: &str) -> Option<AxisView> {
        AxisView::ALL
            .into_iter()
            .find(|v| v.label().eq_ignore_ascii_case(name))
    }
}

/// How far behind the eye an orthographic view still draws (its near plane
/// is this far *behind* the eye, which reversed-Z orthographic projection
/// allows) and how far beyond the focus it reaches. The eye itself stays at
/// the orbit position so shadows, LOD selection, fog and light importance,
/// which all measure from the camera position, behave as in perspective.
pub const ORTHO_DEPTH: f32 = 1000.0;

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
    /// Orthographic projection: the view shows
    /// [`EditorCamera::ortho_half_height`] world units above and below the
    /// centre, the same framing the perspective view has at the focus.
    pub ortho: bool,
}

impl Default for EditorCamera {
    fn default() -> Self {
        Self {
            focus: Vec3::ZERO,
            yaw: 0.6,
            pitch: 0.45,
            distance: 14.0,
            fov_y_degrees: 60.0,
            ortho: false,
        }
    }
}

const MIN_DISTANCE: f32 = 0.05;
const MAX_DISTANCE: f32 = 5000.0;
const PITCH_LIMIT: f32 = 1.55;
/// Axis views look exactly straight down or up; interactive turning stops
/// at [`PITCH_LIMIT`] to keep the controls predictable.
const AXIS_PITCH: f32 = std::f32::consts::FRAC_PI_2;
/// Views flatter than this (about 11°) count as level when framing.
const LEVEL_PITCH: f32 = 0.2;
/// The downward tilt (about 26°, the default view's) framing gives a level
/// perspective view.
pub const FRAME_PITCH: f32 = 0.45;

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
        if self.ortho {
            return -ORTHO_DEPTH;
        }
        (self.distance * 0.005).clamp(0.01, 1.0)
    }

    /// Far plane.
    pub fn far(&self) -> f32 {
        if self.ortho {
            return self.distance + ORTHO_DEPTH;
        }
        (self.distance * 50.0).max(1000.0)
    }

    /// Half the world height an orthographic view shows: the height the
    /// perspective view covers at the focus distance, so toggling the
    /// projection keeps what is at the focus the same size.
    pub fn ortho_half_height(&self) -> f32 {
        self.distance * (self.fov_y_degrees.to_radians() * 0.5).tan()
    }

    /// Where the renderer's eye is: the orbit position in both projections
    /// (orthographic views clip behind it with a negative near plane, see
    /// [`ORTHO_DEPTH`]).
    pub fn eye(&self) -> Vec3 {
        self.position()
    }

    /// Renderer camera description.
    pub fn desc(&self) -> CameraDesc {
        let eye = self.eye();
        let view = Mat4::from_rotation_translation(self.rotation(), eye).inverse();
        CameraDesc {
            view,
            position: eye,
            fov_y_radians: self.fov_y_degrees.to_radians(),
            near: self.near(),
            far: self.far(),
            ortho_half_height: self.ortho.then(|| self.ortho_half_height()),
            exposure_compensation: 0.0,
            grading: None,
            // The editor view stays sharp; depth of field belongs to game cameras.
            depth_of_field: None,
        }
    }

    /// World units one viewport pixel covers at the focus.
    pub fn world_per_pixel(&self, viewport_height: f32) -> f32 {
        2.0 * self.ortho_half_height() / viewport_height.max(1.0)
    }

    /// Orbits around the focus by mouse movement (pixels).
    pub fn orbit(&mut self, delta: Vec2) {
        let pivot = self.focus;
        self.orbit_around(pivot, delta);
    }

    /// Orbits around `pivot` by mouse movement (pixels): the eye and the
    /// focus turn around the pivot together, so the pivot keeps its place
    /// on screen (orbiting around a selected object that is not at the
    /// centre of the view does not swing the view onto it). Leaving an
    /// axis view by orbiting switches back to perspective, like Blender's
    /// auto-perspective. A non-finite pivot orbits around the focus.
    pub fn orbit_around(&mut self, pivot: Vec3, delta: Vec2) {
        if !delta.is_finite() || delta == Vec2::ZERO {
            return;
        }
        let pivot = if pivot.is_finite() { pivot } else { self.focus };
        if self.ortho && self.axis_view().is_some() {
            self.ortho = false;
        }
        let d_yaw = -delta.x * 0.008;
        let start_pitch = self.pitch.clamp(-PITCH_LIMIT, PITCH_LIMIT);
        let new_pitch = (start_pitch + delta.y * 0.008).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        let d_pitch = new_pitch - self.pitch;
        // Pitching turns about the camera's right axis, yawing about world
        // up: R' = Ry(d_yaw) * R_right(-d_pitch) * R.
        let turn = Quat::from_rotation_y(d_yaw) * Quat::from_axis_angle(self.right(), -d_pitch);
        self.focus = pivot + turn * (self.focus - pivot);
        self.yaw += d_yaw;
        self.pitch = new_pitch;
    }

    /// Pans the focus by mouse movement (pixels) in a viewport of `height` pixels.
    pub fn pan(&mut self, delta: Vec2, viewport_height: f32) {
        let world_per_pixel = self.world_per_pixel(viewport_height);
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
    /// around it. A perspective view keeps its direction unless it looks
    /// (almost) level: then it tilts down to [`FRAME_PITCH`], keeping the
    /// heading, so a floor is not seen edge-on and the eye does not end up
    /// at floor height inside a large model (a level view is what an axis
    /// view leaves behind after switching back to perspective).
    /// Orthographic views keep their axis.
    pub fn frame(&mut self, center: Vec3, radius: f32) {
        if !center.is_finite() || !radius.is_finite() {
            return;
        }
        if !self.ortho && self.pitch.abs() < LEVEL_PITCH {
            self.pitch = FRAME_PITCH;
        }
        self.focus = center;
        let r = radius.max(0.6);
        self.distance = (r / (self.fov_y_degrees.to_radians() * 0.5).sin() * 1.6)
            .clamp(MIN_DISTANCE, MAX_DISTANCE);
    }

    /// Frames a box (a whole level) so each of its corners is in view with a margin, from
    /// the current heading (a level perspective view tilts down as in [`Self::frame`]),
    /// in a view `aspect` (width / height) wide. Wide, flat levels fill the view instead
    /// of sitting small inside the much larger sphere around them. Orthographic views
    /// frame the box's sphere.
    pub fn frame_box(&mut self, lo: Vec3, hi: Vec3, aspect: f32) {
        if !lo.is_finite() || !hi.is_finite() {
            return;
        }
        let center = (lo + hi) * 0.5;
        if self.ortho {
            self.frame(center, ((hi - lo).length() * 0.5).max(0.25));
            return;
        }
        if self.pitch.abs() < LEVEL_PITCH {
            self.pitch = FRAME_PITCH;
        }
        self.focus = center;
        let (right, up, forward) = (self.right(), self.up(), self.forward());
        // 85 % of the half-angle: a margin around the corners.
        let t = ((self.fov_y_degrees.to_radians() * 0.5).tan() * 0.85).max(1e-3);
        let aspect = if aspect.is_finite() {
            aspect.clamp(0.25, 4.0)
        } else {
            1.0
        };
        let mut distance: f32 = 1.0;
        for i in 0..8 {
            let corner = Vec3::new(
                if i & 1 == 0 { lo.x } else { hi.x },
                if i & 2 == 0 { lo.y } else { hi.y },
                if i & 4 == 0 { lo.z } else { hi.z },
            ) - center;
            let (x, y, z) = (corner.dot(right), corner.dot(up), corner.dot(forward));
            // The corner's depth is `distance + z`; it must cover |x| and |y| at the
            // view's slope, and stay in front of the camera.
            distance = distance
                .max(x.abs() / (t * aspect) - z)
                .max(y.abs() / t - z)
                .max(0.5 - z);
        }
        self.distance = distance.clamp(MIN_DISTANCE, MAX_DISTANCE);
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

    /// Places the camera at `eye` looking along `rotation`'s forward axis,
    /// in perspective (looking through a game camera or a light shows what
    /// it sees, not a flat layout view).
    pub fn look_from(&mut self, eye: Vec3, rotation: Quat) {
        let fwd = (rotation * Vec3::NEG_Z).normalize_or_zero();
        if fwd == Vec3::ZERO || !eye.is_finite() {
            return;
        }
        self.ortho = false;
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
        self.pitch = pitch.clamp(-AXIS_PITCH, AXIS_PITCH);
    }

    /// Looks at the focus from an axis side, orthographic when `ortho`
    /// (keeping focus and distance, so the framing stays the same).
    pub fn set_axis_view(&mut self, view: AxisView, ortho: bool) {
        let (yaw, pitch) = view.angles();
        self.yaw = yaw;
        self.pitch = pitch;
        self.ortho = ortho;
    }

    /// The axis view the camera currently looks along, if it is aligned
    /// with one (within about a tenth of a degree).
    pub fn axis_view(&self) -> Option<AxisView> {
        let back = self.rotation() * Vec3::Z;
        AxisView::ALL
            .into_iter()
            .find(|v| back.dot(v.side()) > 1.0 - 1e-6)
    }

    /// Switches between perspective and orthographic projection.
    pub fn toggle_ortho(&mut self) {
        self.ortho = !self.ortho;
    }

    /// A short name for the current view: "Top", "Front", ... for
    /// orthographic axis views, "Perspective" or "Orthographic" otherwise.
    pub fn view_name(&self) -> &'static str {
        match (self.axis_view(), self.ortho) {
            (Some(v), true) => v.label(),
            (None, true) => "Orthographic",
            (_, false) => "Perspective",
        }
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
            self.pitch = a[4].clamp(-AXIS_PITCH, AXIS_PITCH);
            self.distance = a[5].clamp(MIN_DISTANCE, MAX_DISTANCE);
        }
    }

    /// The view as a bookmark.
    pub fn bookmark(&self) -> CameraBookmark {
        CameraBookmark {
            focus: self.focus.to_array(),
            yaw: self.yaw,
            pitch: self.pitch,
            distance: self.distance,
            ortho: self.ortho,
        }
    }

    /// Restores a bookmark (ignored when it holds non-finite values; the
    /// field of view stays the user's). Returns whether it was applied.
    pub fn apply_bookmark(&mut self, b: &CameraBookmark) -> bool {
        if !b.is_valid() {
            return false;
        }
        self.set_from_array([
            b.focus[0], b.focus[1], b.focus[2], b.yaw, b.pitch, b.distance,
        ]);
        self.ortho = b.ortho;
        true
    }
}

/// A saved editor view (Ctrl+1..9 saves one, 1..9 restores it).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraBookmark {
    /// Orbit focus.
    pub focus: [f32; 3],
    /// Horizontal angle in radians.
    pub yaw: f32,
    /// Vertical angle in radians (positive looks down).
    pub pitch: f32,
    /// Distance from the focus (also the orthographic zoom).
    pub distance: f32,
    /// Orthographic projection.
    #[serde(default)]
    pub ortho: bool,
}

impl CameraBookmark {
    /// Every value finite and the distance positive (bookmark files are
    /// user-editable).
    pub fn is_valid(&self) -> bool {
        self.focus.iter().all(|v| v.is_finite())
            && self.yaw.is_finite()
            && self.pitch.is_finite()
            && self.distance.is_finite()
            && self.distance > 0.0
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
        c.set_axis_view(AxisView::Top, true);
        let rot = Quat::from_rotation_y(0.7) * Quat::from_rotation_x(-0.3);
        let eye = Vec3::new(3.0, 2.0, 1.0);
        c.look_from(eye, rot);
        assert!(!c.ortho, "looking through a camera is perspective");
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
    fn axis_views_look_from_their_side() {
        let mut c = EditorCamera {
            focus: Vec3::new(1.0, 2.0, 3.0),
            ..EditorCamera::default()
        };
        for v in AxisView::ALL {
            c.set_axis_view(v, true);
            let back = (c.position() - c.focus).normalize();
            assert!(back.abs_diff_eq(v.side(), 1e-5), "{v:?}: {back}");
            assert_eq!(c.axis_view(), Some(v));
            assert_eq!(c.view_name(), v.label());
            assert_eq!(AxisView::from_name(&v.label().to_lowercase()), Some(v));
        }
        // Screen axes of the flat views: top has +X right and -Z up, front
        // has +X right and +Y up, right has -Z right.
        c.set_axis_view(AxisView::Top, true);
        assert!(c.right().abs_diff_eq(Vec3::X, 1e-5));
        assert!(c.up().abs_diff_eq(Vec3::NEG_Z, 1e-5));
        c.set_axis_view(AxisView::Front, true);
        assert!(c.up().abs_diff_eq(Vec3::Y, 1e-5));
        c.set_axis_view(AxisView::Right, true);
        assert!(c.right().abs_diff_eq(Vec3::NEG_Z, 1e-5));
        assert_eq!(AxisView::from_name("diagonal"), None);
        // A free view has no axis and names its projection.
        let free = EditorCamera::default();
        assert_eq!(free.axis_view(), None);
        assert_eq!(free.view_name(), "Perspective");
        let mut o = free;
        o.toggle_ortho();
        assert_eq!(o.view_name(), "Orthographic");
    }

    #[test]
    fn orthographic_keeps_the_framing_at_the_focus() {
        let mut c = EditorCamera::default();
        let size = Vec2::new(800.0, 600.0);
        // A point beside the focus lands on the same pixel in both
        // projections (the focus plane has the same scale).
        let p = c.focus + c.right() * 2.0 + c.up() * 1.0;
        let persp = world_to_screen(&c.desc(), p, size).unwrap();
        c.ortho = true;
        let d = c.desc();
        // Not bit-exact: at opt-level 1 LLVM may constant-fold one `tan`
        // and leave the other to the C library, which rounds differently.
        let half = d.ortho_half_height.unwrap();
        assert!((half - c.ortho_half_height()).abs() < 1e-4, "{half}");
        let ortho = world_to_screen(&d, p, size).unwrap();
        assert!(persp.abs_diff_eq(ortho, 0.5), "{persp} vs {ortho}");
        // The eye stays at the orbit position (shadows, LOD and fog measure
        // from it); the near plane lies behind it so nothing in front of
        // the focus is clipped, and rays are parallel to the view direction.
        assert!((d.position - c.position()).length() < 1e-4);
        assert!(d.near < -c.distance);
        let (behind, _) = screen_ray(&d, size * 0.5, size);
        assert!((behind - c.position()).dot(c.forward()) < -c.distance);
        let (o1, d1) = screen_ray(&d, Vec2::new(10.0, 10.0), size);
        let (o2, d2) = screen_ray(&d, Vec2::new(700.0, 500.0), size);
        assert!(d1.abs_diff_eq(d2, 1e-4));
        assert!(d1.abs_diff_eq(c.forward(), 1e-4));
        assert!(o1.distance(o2) > 1.0);
        // Pan speed matches the cursor in both projections.
        let wpp = c.world_per_pixel(600.0);
        let f0 = c.focus;
        c.pan(Vec2::new(100.0, 0.0), 600.0);
        assert!(((c.focus - f0).length() - 100.0 * wpp).abs() < 1e-4);
        assert!(c.near() < 0.0 && c.far() > c.distance + ORTHO_DEPTH * 0.5);
        c.ortho = false;
        assert!(c.near() > 0.0);
    }

    #[test]
    fn orbit_around_a_pivot_keeps_it_on_screen() {
        let mut c = EditorCamera::default();
        let size = Vec2::new(800.0, 600.0);
        let pivot = Vec3::new(3.0, 0.5, -2.0);
        let before = world_to_screen(&c.desc(), pivot, size).unwrap();
        let dist = c.position().distance(pivot);
        c.orbit_around(pivot, Vec2::new(40.0, 15.0));
        let after = world_to_screen(&c.desc(), pivot, size).unwrap();
        assert!(before.abs_diff_eq(after, 0.05), "{before} vs {after}");
        assert!((c.position().distance(pivot) - dist).abs() < 1e-3);
        // The camera still looks at its own focus.
        let to_focus = (c.focus - c.position()).normalize();
        assert!(c.forward().abs_diff_eq(to_focus, 1e-5));
        // Pitch stays within the limit; a zero or non-finite move is ignored.
        c.orbit_around(pivot, Vec2::new(0.0, 1.0e6));
        assert_eq!(c.pitch, PITCH_LIMIT);
        let keep = c;
        c.orbit_around(pivot, Vec2::new(f32::NAN, 0.0));
        c.orbit_around(pivot, Vec2::ZERO);
        assert_eq!(c, keep);
        // A non-finite pivot orbits around the focus.
        let focus = c.focus;
        c.orbit_around(Vec3::splat(f32::INFINITY), Vec2::new(10.0, 0.0));
        assert!(c.focus.abs_diff_eq(focus, 1e-4));
    }

    #[test]
    fn orbiting_out_of_an_axis_view_returns_to_perspective() {
        let mut c = EditorCamera::default();
        c.set_axis_view(AxisView::Top, true);
        assert!(c.ortho);
        c.orbit(Vec2::new(0.0, 0.0));
        assert!(c.ortho, "no movement, no change");
        c.orbit(Vec2::new(5.0, -5.0));
        assert!(!c.ortho);
        // An orthographic free view stays orthographic.
        let mut c = EditorCamera {
            ortho: true,
            ..EditorCamera::default()
        };
        c.orbit(Vec2::new(5.0, 5.0));
        assert!(c.ortho);
    }

    #[test]
    fn bookmarks_round_trip_and_reject_garbage() {
        let mut c = EditorCamera::default();
        c.set_axis_view(AxisView::Front, true);
        c.focus = Vec3::new(4.0, 1.0, -6.0);
        c.distance = 9.0;
        let b = c.bookmark();
        let ron = ron::to_string(&b).unwrap();
        let back: CameraBookmark = ron::from_str(&ron).unwrap();
        assert_eq!(back, b);
        let mut d = EditorCamera {
            fov_y_degrees: 45.0,
            ..EditorCamera::default()
        };
        assert!(d.apply_bookmark(&b));
        assert_eq!(d.focus, c.focus);
        assert_eq!(d.axis_view(), Some(AxisView::Front));
        assert!(d.ortho);
        assert_eq!(d.fov_y_degrees, 45.0, "field of view is not part of a view");
        let bad = CameraBookmark {
            distance: -1.0,
            ..b
        };
        assert!(!d.apply_bookmark(&bad));
        let bad = CameraBookmark { yaw: f32::NAN, ..b };
        assert!(!bad.is_valid());
        // Older files without the projection flag load as perspective.
        let old: CameraBookmark =
            ron::from_str("(focus: (0, 0, 0), yaw: 0, pitch: 0.5, distance: 10)").unwrap();
        assert!(!old.ortho);
        // A restored top view keeps its exact pitch.
        let mut e = EditorCamera::default();
        e.set_axis_view(AxisView::Top, false);
        let mut f = EditorCamera::default();
        f.set_from_array(e.to_array());
        assert_eq!(f.axis_view(), Some(AxisView::Top));
    }

    #[test]
    fn frame_fits_sphere() {
        let mut c = EditorCamera::default();
        c.frame(Vec3::new(5.0, 0.0, 0.0), 2.0);
        assert_eq!(c.focus, Vec3::new(5.0, 0.0, 0.0));
        assert!(c.distance > 2.0);
    }

    #[test]
    fn framing_a_box_keeps_every_corner_in_view_and_fills_it() {
        let mut c = EditorCamera::default();
        let (lo, hi) = (Vec3::new(-25.0, 0.0, -10.0), Vec3::new(25.0, 3.0, 10.0));
        c.frame_box(lo, hi, 1.0);
        let t = (c.fov_y_degrees.to_radians() * 0.5).tan();
        let (eye, f, r, u) = (c.position(), c.forward(), c.right(), c.up());
        let mut widest: f32 = 0.0;
        for i in 0..8 {
            let p = Vec3::new(
                if i & 1 == 0 { lo.x } else { hi.x },
                if i & 2 == 0 { lo.y } else { hi.y },
                if i & 4 == 0 { lo.z } else { hi.z },
            ) - eye;
            let depth = p.dot(f);
            assert!(depth > 0.0);
            let (sx, sy) = (p.dot(r) / (depth * t), p.dot(u) / (depth * t));
            assert!(
                sx.abs() <= 0.86 && sy.abs() <= 0.86,
                "corner {i} at {sx} {sy}"
            );
            widest = widest.max(sx.abs()).max(sy.abs());
        }
        // Fills the view (a corner near the margin), unlike the level's bounding sphere.
        assert!(widest > 0.8, "{widest}");
        let mut sphere = EditorCamera::default();
        sphere.frame((lo + hi) * 0.5, (hi - lo).length() * 0.5);
        assert!(
            c.distance < sphere.distance * 0.8,
            "{} vs {}",
            c.distance,
            sphere.distance
        );
        // A wide view needs less distance for a wide level.
        let mut wide = EditorCamera::default();
        wide.frame_box(lo, hi, 16.0 / 9.0);
        assert!(
            wide.distance < c.distance,
            "{} vs {}",
            wide.distance,
            c.distance
        );
    }

    #[test]
    fn framing_a_level_view_looks_down_on_the_object() {
        // Front (orthographic), then back to perspective: the view is level.
        let mut c = EditorCamera::default();
        c.set_axis_view(AxisView::Front, true);
        c.ortho = false;
        c.yaw = 1.0;
        c.frame(Vec3::new(0.0, 0.0, 0.0), 10.0);
        assert_eq!(c.pitch, FRAME_PITCH);
        assert_eq!(c.yaw, 1.0, "the heading stays");
        // The eye is above the object's bounding sphere, outside it.
        let eye = c.position();
        assert!(eye.y > 10.0, "{eye}");
        assert!(eye.length() > 10.0);

        // A view that already looks down (or up) keeps its angle.
        let mut c = EditorCamera {
            pitch: -0.8,
            ..EditorCamera::default()
        };
        c.frame(Vec3::ZERO, 1.0);
        assert_eq!(c.pitch, -0.8);

        // Orthographic axis views keep their axis.
        let mut c = EditorCamera::default();
        c.set_axis_view(AxisView::Front, true);
        c.frame(Vec3::ZERO, 1.0);
        assert_eq!(c.axis_view(), Some(AxisView::Front));

        // Bad input changes nothing.
        let before = EditorCamera::default();
        let mut c = before;
        c.frame(Vec3::NAN, 1.0);
        c.frame(Vec3::ZERO, f32::INFINITY);
        assert_eq!(c, before);
    }
}
