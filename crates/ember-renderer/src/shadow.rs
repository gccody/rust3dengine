//! Cascaded shadow map math: split distribution, stable (texel-snapped) light matrices.
//!
//! Each cascade is fitted with a bounding *sphere* of its view-frustum slice. Because the
//! sphere radius depends only on the projection parameters, the cascade size is invariant
//! under camera rotation, and snapping the sphere center to whole shadow-map texels in light
//! space removes shimmering under camera translation.

use glam::{Mat4, Vec3};

/// Maximum number of shadow cascades supported by the renderer.
pub const MAX_CASCADES: usize = 4;

/// Maximum distance (world units) shadow casters may lie in front of a cascade before they are
/// clipped. Bounds the depth range so precision stays good.
const MAX_CASTER_EXTENSION: f32 = 1000.0;

/// One fitted cascade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cascade {
    /// World to shadow clip space (orthographic, depth `[0, 1]` with 0 nearest the light).
    pub view_proj: Mat4,
    /// View-space distance (positive) at which this cascade ends.
    pub split_far: f32,
    /// World-space size of one shadow-map texel.
    pub texel_world_size: f32,
    /// World-space depth range covered by the cascade's projection.
    pub depth_range: f32,
}

/// Inputs to [`compute_cascades`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CascadeParams {
    /// Camera world-to-view matrix.
    pub view: Mat4,
    /// Camera vertical field of view (radians).
    pub fov_y: f32,
    /// Viewport aspect ratio (width / height).
    pub aspect: f32,
    /// Camera near plane distance. Orthographic cameras may pass a negative
    /// near plane: the first cascade then also covers what lies behind the
    /// eye, up to `shadow_far` back.
    pub near: f32,
    /// Distance at which shadows end (`min(camera far, max shadow distance)`).
    pub shadow_far: f32,
    /// Direction the light travels (normalized internally).
    pub light_dir: Vec3,
    /// Cascade count (clamped to `1..=MAX_CASCADES`).
    pub count: u32,
    /// Shadow map resolution per cascade.
    pub resolution: u32,
    /// Logarithmic/uniform split blend factor in `[0, 1]`.
    pub split_lambda: f32,
    /// Smallest `dot(p, normalize(light_dir))` over all shadow-caster bounds, if any. Used to
    /// extend each cascade towards the light so off-screen casters still cast shadows.
    pub caster_min_depth: Option<f32>,
    /// `Some(half height)` for orthographic cameras: frustum slices are boxes of constant
    /// size instead of growing with the distance (`fov_y` is then ignored).
    pub ortho_half_height: Option<f32>,
}

/// Practical split scheme: blend of logarithmic and uniform distributions.
/// Returns `count` far distances; the last one always equals `far`.
#[must_use]
pub fn compute_splits(near: f32, far: f32, count: u32, lambda: f32) -> Vec<f32> {
    let count = count.clamp(1, MAX_CASCADES as u32);
    let lambda = lambda.clamp(0.0, 1.0);
    let near = near.max(1e-4);
    let far = far.max(near * 1.0001);
    (1..=count)
        .map(|i| {
            if i == count {
                return far;
            }
            let f = i as f32 / count as f32;
            let log = near * (far / near).powf(f);
            let uni = near + (far - near) * f;
            lambda * log + (1.0 - lambda) * uni
        })
        .collect()
}

/// Rotation-only light view matrix looking along `dir`.
#[must_use]
pub fn light_rotation(dir: Vec3) -> Mat4 {
    let dir = dir.normalize_or(Vec3::NEG_Y);
    let up = if dir.cross(Vec3::Y).length_squared() < 1e-6 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    glam::camera::rh::view::look_to_mat4(Vec3::ZERO, dir, up)
}

/// Bounding sphere `(center distance along the view axis, radius)` of a symmetric frustum
/// slice between `near` and `far` with tangent half-extents `tx`, `ty`.
#[must_use]
pub fn slice_bounding_sphere(near: f32, far: f32, tx: f32, ty: f32) -> (f32, f32) {
    let k2 = tx * tx + ty * ty;
    let c = (far + near) * (1.0 + k2) * 0.5;
    let c = c.min(far);
    let r_near = ((c - near).powi(2) + near * near * k2).sqrt();
    let r_far = ((far - c).powi(2) + far * far * k2).sqrt();
    (c, r_near.max(r_far))
}

/// Fits all cascades for the given camera and light.
#[must_use]
pub fn compute_cascades(p: &CascadeParams) -> Vec<Cascade> {
    let count = p.count.clamp(1, MAX_CASCADES as u32);
    let resolution = p.resolution.max(1) as f32;
    let dir = p.light_dir.normalize_or(Vec3::NEG_Y);
    let light_view = light_rotation(dir);
    let inv_view = p.view.inverse();
    let ty = (p.fov_y * 0.5).tan();
    let tx = ty * p.aspect.max(1e-4);
    let splits = compute_splits(p.near, p.shadow_far, count, p.split_lambda);

    let mut cascades = Vec::with_capacity(count as usize);
    let mut slice_near = if p.ortho_half_height.is_some() && p.near < 0.0 {
        p.near.max(-p.shadow_far.abs())
    } else {
        p.near.max(1e-4)
    };
    for &split_far in &splits {
        let (c, radius) = match p.ortho_half_height {
            Some(h) => {
                let hy = h.max(1e-4);
                let hx = hy * p.aspect.max(1e-4);
                let half_depth = (split_far - slice_near) * 0.5;
                (
                    (split_far + slice_near) * 0.5,
                    (half_depth * half_depth + hx * hx + hy * hy).sqrt(),
                )
            }
            None => slice_bounding_sphere(slice_near, split_far, tx, ty),
        };
        // Quantize the radius so floating point noise never changes the cascade size.
        let radius = (radius * 16.0).ceil() / 16.0;
        let center_ws = inv_view.transform_point3(Vec3::new(0.0, 0.0, -c));
        let center_ls = light_view.transform_point3(center_ws);
        // Snapping moves the projection by up to one texel, so pad the extent by one texel on
        // each side: the bounding sphere then always stays inside the shadow map.
        let extent = radius * resolution / (resolution - 2.0).max(1.0);
        let texel = 2.0 * extent / resolution;
        let x = (center_ls.x / texel).floor() * texel;
        let y = (center_ls.y / texel).floor() * texel;
        // Light space looks down -Z: depth along the light direction is -z.
        let center_depth = -center_ls.z;
        let mut near_d = center_depth - radius;
        if let Some(min_depth) = p.caster_min_depth {
            let extended = (min_depth - texel * 4.0).max(near_d - MAX_CASTER_EXTENSION);
            near_d = near_d.min(extended);
        }
        let far_d = center_depth + radius;
        let proj = glam::camera::rh::proj::directx::orthographic(
            x - extent,
            x + extent,
            y - extent,
            y + extent,
            near_d,
            far_d,
        );
        cascades.push(Cascade {
            view_proj: proj * light_view,
            split_far,
            texel_world_size: texel,
            depth_range: far_d - near_d,
        });
        slice_near = split_far;
    }
    cascades
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(view: Mat4) -> CascadeParams {
        CascadeParams {
            view,
            fov_y: 1.0,
            aspect: 16.0 / 9.0,
            near: 0.1,
            shadow_far: 80.0,
            light_dir: Vec3::new(-0.3, -1.0, -0.4),
            count: 4,
            resolution: 2048,
            split_lambda: 0.8,
            caster_min_depth: None,
            ortho_half_height: None,
        }
    }

    #[test]
    fn splits_are_monotonic_and_end_at_far() {
        for count in 1..=4 {
            for lambda in [0.0, 0.5, 1.0] {
                let s = compute_splits(0.1, 100.0, count, lambda);
                assert_eq!(s.len(), count as usize);
                assert_eq!(*s.last().unwrap(), 100.0);
                assert!(s.windows(2).all(|w| w[0] < w[1]), "{s:?}");
                assert!(s[0] > 0.1);
            }
        }
        let uniform = compute_splits(0.0001, 100.0, 4, 0.0);
        assert!((uniform[0] - 25.0).abs() < 0.01);
        let log = compute_splits(1.0, 10_000.0, 4, 1.0);
        assert!((log[0] - 10.0).abs() < 1e-3 && (log[1] - 100.0).abs() < 1e-2);
        assert_eq!(compute_splits(0.1, 50.0, 9, 0.5).len(), MAX_CASCADES);
        assert_eq!(compute_splits(0.1, 50.0, 0, 0.5).len(), 1);
    }

    #[test]
    fn bounding_sphere_contains_slice_corners() {
        for (n, f) in [(0.1, 5.0), (5.0, 20.0), (20.0, 200.0), (1.0, 1.1)] {
            let (tx, ty) = (0.9, 0.5);
            let (c, r) = slice_bounding_sphere(n, f, tx, ty);
            for d in [n, f] {
                for sx in [-1.0, 1.0] {
                    for sy in [-1.0, 1.0] {
                        let p = Vec3::new(sx * d * tx, sy * d * ty, -d);
                        let dist = (p - Vec3::new(0.0, 0.0, -c)).length();
                        assert!(dist <= r * 1.0001, "corner outside sphere: {dist} > {r}");
                    }
                }
            }
        }
    }

    #[test]
    fn cascades_cover_their_frustum_slices() {
        let view = glam::camera::rh::view::look_at_mat4(
            Vec3::new(3.0, 4.0, 10.0),
            Vec3::new(0.0, 0.0, -5.0),
            Vec3::Y,
        );
        let p = params(view);
        let cascades = compute_cascades(&p);
        assert_eq!(cascades.len(), 4);
        let inv_view = view.inverse();
        let ty = (p.fov_y * 0.5).tan();
        let tx = ty * p.aspect;
        let mut near = p.near;
        for c in &cascades {
            for d in [near, c.split_far] {
                for sx in [-1.0, 1.0] {
                    for sy in [-1.0, 1.0] {
                        let ws = inv_view.transform_point3(Vec3::new(sx * d * tx, sy * d * ty, -d));
                        let clip = c.view_proj.project_point3(ws);
                        assert!(
                            clip.x.abs() <= 1.0 + 1e-3 && clip.y.abs() <= 1.0 + 1e-3,
                            "{clip}"
                        );
                        assert!((-1e-4..=1.0 + 1e-4).contains(&clip.z), "{clip}");
                    }
                }
            }
            assert!(c.texel_world_size > 0.0 && c.depth_range > 0.0);
            near = c.split_far;
        }
        // Cascades grow with distance.
        assert!(
            cascades
                .windows(2)
                .all(|w| w[0].texel_world_size < w[1].texel_world_size)
        );
    }

    #[test]
    fn snapped_cascades_keep_a_texel_margin() {
        // Whatever the sub-texel camera offset, the slice corners stay strictly inside.
        for k in 0..20 {
            let offset = Vec3::new(k as f32 * 0.0137, 0.0, k as f32 * -0.0291);
            let view = glam::camera::rh::view::look_to_mat4(
                Vec3::new(0.3, 1.7, 0.0) + offset,
                Vec3::new(0.2, -0.4, -1.0),
                Vec3::Y,
            );
            let p = params(view);
            let inv_view = view.inverse();
            let ty = (p.fov_y * 0.5).tan();
            let tx = ty * p.aspect;
            let mut near = p.near;
            for c in compute_cascades(&p) {
                for d in [near, c.split_far] {
                    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                        let ws = inv_view.transform_point3(Vec3::new(sx * d * tx, sy * d * ty, -d));
                        let clip = c.view_proj.project_point3(ws);
                        assert!(
                            clip.x.abs() <= 1.0 + 1e-5 && clip.y.abs() <= 1.0 + 1e-5,
                            "{clip}"
                        );
                    }
                }
                near = c.split_far;
            }
        }
    }

    #[test]
    fn cascade_size_is_rotation_invariant() {
        let eye = Vec3::new(1.0, 2.0, 3.0);
        let a = compute_cascades(&params(glam::camera::rh::view::look_to_mat4(
            eye,
            Vec3::NEG_Z,
            Vec3::Y,
        )));
        let b = compute_cascades(&params(glam::camera::rh::view::look_to_mat4(
            eye,
            Vec3::new(0.7, -0.2, 0.3),
            Vec3::Y,
        )));
        for (ca, cb) in a.iter().zip(&b) {
            assert_eq!(ca.texel_world_size, cb.texel_world_size);
        }
    }

    #[test]
    fn cascades_are_texel_snapped() {
        // Moving the camera by sub-texel amounts must move the shadow map projection only by
        // whole texels (or not at all): the projected world origin lands on the same sub-texel
        // phase.
        let base = Vec3::new(0.0, 1.5, 0.0);
        let phase = |offset: Vec3| -> Vec<(f32, f32)> {
            let view = glam::camera::rh::view::look_to_mat4(
                base + offset,
                Vec3::new(0.0, -0.3, -1.0),
                Vec3::Y,
            );
            compute_cascades(&params(view))
                .iter()
                .map(|c| {
                    let ndc = c.view_proj.project_point3(Vec3::ZERO);
                    let px = (ndc.x * 0.5 + 0.5) * 2048.0;
                    let py = (ndc.y * 0.5 + 0.5) * 2048.0;
                    (px.rem_euclid(1.0), py.rem_euclid(1.0))
                })
                .collect()
        };
        let reference = phase(Vec3::ZERO);
        for offset in [
            Vec3::new(0.013, 0.0, 0.0),
            Vec3::new(0.0, 0.021, -0.007),
            Vec3::new(1.37, 0.0, 2.11),
        ] {
            for (a, b) in reference.iter().zip(phase(offset)) {
                let dx = (a.0 - b.0).abs();
                let dy = (a.1 - b.1).abs();
                assert!(
                    dx.min(1.0 - dx) < 0.02 && dy.min(1.0 - dy) < 0.02,
                    "{a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn casters_extend_depth_range_towards_light() {
        let view =
            glam::camera::rh::view::look_to_mat4(Vec3::new(0.0, 2.0, 0.0), Vec3::NEG_Z, Vec3::Y);
        let mut p = params(view);
        let plain = compute_cascades(&p);
        let dir = p.light_dir.normalize();
        // A caster high above the scene (far towards the light).
        let caster = Vec3::new(0.0, 60.0, -5.0);
        p.caster_min_depth = Some(caster.dot(dir));
        let extended = compute_cascades(&p);
        for (a, b) in plain.iter().zip(&extended) {
            assert!(b.depth_range >= a.depth_range);
        }
        let z = extended[0].view_proj.project_point3(caster).z;
        assert!(
            (0.0..=1.0).contains(&z),
            "caster depth {z} must be inside the cascade range"
        );

        // Extension is bounded.
        p.caster_min_depth = Some(-1.0e9);
        let bounded = compute_cascades(&p);
        assert!(bounded[0].depth_range < MAX_CASTER_EXTENSION + 200.0);
    }

    #[test]
    fn orthographic_cascades_reach_behind_the_eye() {
        let view =
            glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO, Vec3::Z);
        let mut p = params(view);
        p.ortho_half_height = Some(6.0);
        p.near = -40.0;
        let cascades = compute_cascades(&p);
        let ws = view.inverse().transform_point3(Vec3::new(2.0, 1.0, 30.0));
        let clip = cascades[0].view_proj.project_point3(ws);
        assert!(clip.x.abs() <= 1.0 && clip.y.abs() <= 1.0, "{clip}");
        // The behind-the-eye reach is bounded by the shadow distance.
        p.near = -1.0e6;
        let far = compute_cascades(&p);
        assert!(far[0].texel_world_size.is_finite());
        assert!(far[0].texel_world_size < cascades[0].texel_world_size * 10.0);
    }

    #[test]
    fn orthographic_cascades_cover_box_slices() {
        let view =
            glam::camera::rh::view::look_at_mat4(Vec3::new(0.0, 10.0, 10.0), Vec3::ZERO, Vec3::Y);
        let mut p = params(view);
        p.ortho_half_height = Some(6.0);
        let cascades = compute_cascades(&p);
        let inv_view = view.inverse();
        let (hy, hx) = (6.0, 6.0 * p.aspect);
        let mut near = p.near;
        for c in &cascades {
            for d in [near, c.split_far] {
                for sx in [-1.0, 1.0] {
                    for sy in [-1.0, 1.0] {
                        let ws = inv_view.transform_point3(Vec3::new(sx * hx, sy * hy, -d));
                        let clip = c.view_proj.project_point3(ws);
                        assert!(
                            clip.x.abs() <= 1.0 + 1e-3 && clip.y.abs() <= 1.0 + 1e-3,
                            "{clip}"
                        );
                    }
                }
            }
            near = c.split_far;
        }
    }

    #[test]
    fn vertical_light_direction_is_handled() {
        let view = glam::camera::rh::view::look_to_mat4(Vec3::ZERO, Vec3::NEG_Z, Vec3::Y);
        let mut p = params(view);
        p.light_dir = Vec3::NEG_Y;
        let c = compute_cascades(&p);
        assert!(
            c.iter()
                .all(|c| c.view_proj.to_cols_array().iter().all(|v| v.is_finite()))
        );
        p.light_dir = Vec3::ZERO;
        let c = compute_cascades(&p);
        assert!(
            c.iter()
                .all(|c| c.view_proj.to_cols_array().iter().all(|v| v.is_finite()))
        );
    }
}
