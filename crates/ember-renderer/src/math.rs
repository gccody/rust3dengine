//! Small geometric helpers: view frustum extraction and culling tests.

use glam::{Mat4, Vec3, Vec4, Vec4Swizzles};

use crate::mesh::Aabb;

/// Six clip planes extracted from a view-projection matrix (WebGPU depth range `[0, 1]`,
/// works for both standard and reversed Z). Plane equations satisfy `dot(n, p) + d >= 0` for
/// points inside the frustum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frustum {
    /// Planes in the order left, right, bottom, top, z >= 0, z <= w.
    pub planes: [Vec4; 6],
}

impl Frustum {
    /// Extracts the planes using the Gribb-Hartmann method.
    #[must_use]
    pub fn from_view_proj(m: &Mat4) -> Self {
        let r0 = m.row(0);
        let r1 = m.row(1);
        let r2 = m.row(2);
        let r3 = m.row(3);
        let planes = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2].map(|p| {
            let len = p.xyz().length();
            if len > 0.0 { p / len } else { p }
        });
        Self { planes }
    }

    /// Conservative AABB test: returns `false` only when the box is fully outside a plane.
    #[must_use]
    pub fn intersects_aabb(&self, aabb: &Aabb) -> bool {
        self.planes.iter().all(|plane| {
            let n = plane.xyz();
            let positive = Vec3::select(n.cmpge(Vec3::ZERO), aabb.max, aabb.min);
            n.dot(positive) + plane.w >= 0.0
        })
    }

    /// Sphere test: returns `false` only when the sphere is fully outside a plane.
    #[must_use]
    pub fn intersects_sphere(&self, center: Vec3, radius: f32) -> bool {
        self.planes
            .iter()
            .all(|plane| plane.xyz().dot(center) + plane.w >= -radius)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::CameraDesc;

    #[test]
    fn frustum_culls_boxes_behind_and_beside() {
        let cam = CameraDesc::look_at(Vec3::ZERO, Vec3::NEG_Z, 1.0, 0.1, 100.0);
        let vp = cam.projection(1.0) * cam.view;
        let f = Frustum::from_view_proj(&vp);
        let unit = |c: Vec3| Aabb::new(c - Vec3::splat(0.5), c + Vec3::splat(0.5));
        assert!(f.intersects_aabb(&unit(Vec3::new(0.0, 0.0, -10.0))));
        assert!(
            !f.intersects_aabb(&unit(Vec3::new(0.0, 0.0, 10.0))),
            "behind"
        );
        assert!(
            !f.intersects_aabb(&unit(Vec3::new(100.0, 0.0, -10.0))),
            "right"
        );
        assert!(
            !f.intersects_aabb(&unit(Vec3::new(0.0, -100.0, -10.0))),
            "below"
        );
        assert!(
            !f.intersects_aabb(&unit(Vec3::new(0.0, 0.0, -200.0))),
            "beyond far"
        );
        // Straddling the near plane counts as visible.
        assert!(f.intersects_aabb(&unit(Vec3::new(0.0, 0.0, 0.0))));
        assert!(f.intersects_sphere(Vec3::new(0.0, 0.0, -5.0), 1.0));
        assert!(!f.intersects_sphere(Vec3::new(0.0, 0.0, 5.0), 1.0));
        assert!(f.intersects_sphere(Vec3::new(0.0, 0.0, 0.5), 1.0));
    }

    #[test]
    fn frustum_works_for_orthographic() {
        let vp = glam::camera::rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.0, 10.0);
        let f = Frustum::from_view_proj(&vp);
        assert!(f.intersects_aabb(&Aabb::new(Vec3::new(-0.1, -0.1, -5.1), Vec3::splat(0.1))));
        assert!(!f.intersects_aabb(&Aabb::new(
            Vec3::new(2.0, 0.0, -5.0),
            Vec3::new(3.0, 1.0, -4.0)
        )));
        assert!(!f.intersects_aabb(&Aabb::new(
            Vec3::new(0.0, 0.0, -20.0),
            Vec3::new(0.1, 0.1, -11.0)
        )));
    }
}
