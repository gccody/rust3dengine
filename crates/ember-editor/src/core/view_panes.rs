//! The scene view's quad layout: a perspective view and orthographic Top,
//! Front and Side views side by side (Unreal's and 3ds Max's four
//! viewports), and back to one view.
//!
//! Blocking out a level means checking the same piece from above, from the
//! front and in perspective again and again; flipping one view between axis
//! views loses the perspective framing each time. Each pane keeps a camera
//! of its own. One pane is *active*: the one last clicked or scrolled in.
//! Its camera is [`EditorCore::editor_camera`], so every camera operation
//! (navigation, framing, axis views, saved views, `camera.*` over RPC) acts
//! on it without knowing about panes. Activating another pane swaps the
//! cameras. The single layout shows the active pane alone, like Unreal's
//! maximised viewport, and returning to the quad layout brings the other
//! three back where they were.

use serde::{Deserialize, Serialize};

use super::{EditorCore, EditorResult, invalid};
use crate::camera::{AxisView, CameraBookmark, EditorCamera};

/// Number of panes in the quad layout.
pub const PANES: usize = 4;

/// The axis view of each orthographic pane (pane 0 is the perspective one).
pub const PANE_VIEWS: [Option<AxisView>; PANES] = [
    None,
    Some(AxisView::Top),
    Some(AxisView::Front),
    Some(AxisView::Right),
];

/// The panes of the scene view and which one is active.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewPanes {
    /// Four views at once instead of one.
    pub quad: bool,
    /// The pane whose camera is [`EditorCore::editor_camera`].
    active: usize,
    /// The other panes' cameras (the active pane's entry is stale: its live
    /// camera is the editor camera).
    cameras: [EditorCamera; PANES],
    /// The panes' cameras were set up (from the editor camera, the first
    /// time the quad layout opens).
    ready: bool,
}

impl Default for ViewPanes {
    fn default() -> Self {
        Self {
            quad: false,
            active: 0,
            cameras: [EditorCamera::default(); PANES],
            ready: false,
        }
    }
}

impl ViewPanes {
    /// The active pane.
    pub fn active(&self) -> usize {
        self.active
    }
}

/// The saved form of the panes (the GUI session keeps it across restarts).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneSession {
    /// The quad layout was showing.
    pub quad: bool,
    /// The active pane.
    pub active: usize,
    /// Every pane's camera, pane 0 first.
    pub cameras: [CameraBookmark; PANES],
}

/// The cameras the panes start with: the given camera for the pane it
/// matches (perspective, or the axis view it looks along), and the other
/// panes looking at the same focus from the same distance.
fn initial_cameras(current: &EditorCamera) -> ([EditorCamera; PANES], usize) {
    let mut cameras = [*current; PANES];
    let mut active = 0;
    let looking = current.ortho.then(|| current.axis_view()).flatten();
    for (i, view) in PANE_VIEWS.into_iter().enumerate() {
        let c = &mut cameras[i];
        match view {
            None if current.ortho => {
                // A perspective view of the same spot, tilted down.
                c.ortho = false;
                c.set_view(EditorCamera::default().yaw, crate::camera::FRAME_PITCH);
            }
            None => {}
            Some(v) => {
                c.set_axis_view(v, true);
                if looking == Some(v) {
                    active = i;
                }
            }
        }
    }
    // An ortho view along another axis (Left, Back, Bottom) stays the
    // active camera in the pane of the same plane.
    if let Some(v) = looking
        && active == 0
    {
        active = match v {
            AxisView::Top | AxisView::Bottom => 1,
            AxisView::Front | AxisView::Back => 2,
            AxisView::Right | AxisView::Left => 3,
        };
    }
    cameras[active] = *current;
    (cameras, active)
}

impl EditorCore {
    /// The scene view's panes.
    pub fn view_panes(&self) -> &ViewPanes {
        &self.panes
    }

    /// Shows four panes or one. The first time the quad layout opens, the
    /// other panes look at the editor camera's focus from above, the front
    /// and the side (or in perspective); later they come back as they were.
    pub fn set_quad_view(&mut self, quad: bool) {
        if quad {
            self.ensure_panes();
        }
        self.panes.quad = quad;
    }

    /// Sets the panes' cameras up from the editor camera, once.
    fn ensure_panes(&mut self) {
        if !self.panes.ready {
            let (cameras, active) = initial_cameras(&self.editor_camera);
            self.panes.cameras = cameras;
            self.panes.active = active;
            self.panes.ready = true;
        }
    }

    /// Makes a pane the active one: its camera becomes the editor camera.
    /// Panes are only shown in the quad layout but can be activated in
    /// either (the single layout shows the active pane).
    pub fn activate_pane(&mut self, pane: usize) -> EditorResult<()> {
        if pane >= PANES {
            return Err(invalid(format!("pane must be 0..={}", PANES - 1)));
        }
        self.ensure_panes();
        if pane != self.panes.active {
            self.panes.cameras[self.panes.active] = self.editor_camera;
            self.editor_camera = self.panes.cameras[pane];
            self.panes.active = pane;
        }
        Ok(())
    }

    /// A pane's camera (the editor camera for the active pane).
    pub fn pane_camera(&self, pane: usize) -> Option<EditorCamera> {
        if pane == self.panes.active {
            Some(self.editor_camera)
        } else if self.panes.ready {
            self.panes.cameras.get(pane).copied()
        } else {
            None
        }
    }

    /// The panes as the session saves them.
    pub fn pane_session(&self) -> Option<PaneSession> {
        if !self.panes.ready {
            return None;
        }
        let mut cameras = self.panes.cameras;
        cameras[self.panes.active] = self.editor_camera;
        Some(PaneSession {
            quad: self.panes.quad,
            active: self.panes.active,
            cameras: cameras.map(|c| c.bookmark()),
        })
    }

    /// Restores saved panes (after the editor camera was restored, which is
    /// the active pane's). Damaged cameras keep their initial view.
    pub fn restore_panes(&mut self, saved: &PaneSession) {
        if saved.active >= PANES {
            return;
        }
        let (mut cameras, _) = initial_cameras(&self.editor_camera);
        for (c, b) in cameras.iter_mut().zip(&saved.cameras) {
            c.apply_bookmark(b);
        }
        cameras[saved.active] = self.editor_camera;
        self.panes = ViewPanes {
            quad: saved.quad,
            active: saved.active,
            cameras,
            ready: true,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::glam::Vec3;

    fn core() -> (tempfile::TempDir, EditorCore) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core)
    }

    #[test]
    fn the_quad_layout_adds_top_front_and_side_views_of_the_same_spot() {
        let (_d, mut core) = core();
        core.editor_camera.focus = Vec3::new(3.0, 1.0, -2.0);
        let start = core.editor_camera;
        core.set_quad_view(true);
        assert!(core.view_panes().quad);
        assert_eq!(core.view_panes().active(), 0);
        assert_eq!(
            core.editor_camera, start,
            "the perspective pane keeps the view"
        );
        for (i, view) in PANE_VIEWS.into_iter().enumerate().skip(1) {
            let c = core.pane_camera(i).unwrap();
            assert!(c.ortho);
            assert_eq!(c.axis_view(), view);
            assert_eq!(c.focus, start.focus);
        }
    }

    #[test]
    fn activating_a_pane_swaps_cameras_and_each_pane_keeps_its_own() {
        let (_d, mut core) = core();
        core.set_quad_view(true);
        let perspective = core.editor_camera;
        core.activate_pane(1).unwrap();
        assert_eq!(core.editor_camera.axis_view(), Some(AxisView::Top));
        // Navigating the top view moves only it.
        core.editor_camera
            .pan(ember_runtime::core::glam::Vec2::new(40.0, 0.0), 400.0);
        core.editor_camera.zoom(2.0);
        let top = core.editor_camera;
        core.activate_pane(0).unwrap();
        assert_eq!(core.editor_camera, perspective);
        assert_eq!(core.pane_camera(1), Some(top));
        // The single layout shows the active pane; the quad comes back as
        // it was.
        core.activate_pane(2).unwrap();
        core.set_quad_view(false);
        assert_eq!(core.editor_camera.axis_view(), Some(AxisView::Front));
        core.set_quad_view(true);
        assert_eq!(core.pane_camera(1), Some(top));
        assert_eq!(core.pane_camera(0), Some(perspective));
        assert!(core.activate_pane(4).is_err());
    }

    #[test]
    fn an_ortho_camera_opens_the_quad_in_its_own_pane() {
        let (_d, mut core) = core();
        core.editor_camera.set_axis_view(AxisView::Left, true);
        let left = core.editor_camera;
        core.set_quad_view(true);
        assert_eq!(core.view_panes().active(), 3);
        assert_eq!(core.editor_camera, left);
        let p = core.pane_camera(0).unwrap();
        assert!(!p.ortho, "pane 0 is a perspective view");
    }

    #[test]
    fn panes_survive_a_session_round_trip() {
        let (_d, mut core) = core();
        assert_eq!(core.pane_session(), None);
        core.set_quad_view(true);
        core.activate_pane(2).unwrap();
        core.editor_camera.zoom(3.0);
        let saved = core.pane_session().unwrap();
        let ron = ron::to_string(&saved).unwrap();
        let back: PaneSession = ron::from_str(&ron).unwrap();

        let (_d2, mut other) = self::core();
        other.editor_camera = core.editor_camera;
        other.restore_panes(&back);
        assert!(other.view_panes().quad);
        assert_eq!(other.view_panes().active(), 2);
        for i in 0..PANES {
            let (a, b) = (core.pane_camera(i).unwrap(), other.pane_camera(i).unwrap());
            assert!(a.focus.abs_diff_eq(b.focus, 1e-5), "pane {i}");
            assert!((a.distance - b.distance).abs() < 1e-4, "pane {i}");
            assert_eq!(a.ortho, b.ortho, "pane {i}");
        }
        // A damaged session is ignored.
        let mut bad = back;
        bad.active = 9;
        let (_d3, mut third) = self::core();
        third.restore_panes(&bad);
        assert!(!third.view_panes().quad);
    }
}
