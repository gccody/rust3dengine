//! Cascaded shadow map math: split distribution, stable (texel-snapped) light matrices.
//!
//! Each cascade is fitted with a bounding *sphere* of its view-frustum slice. Because the
//! sphere radius depends only on the projection parameters, the cascade size is invariant
//! under camera rotation, and snapping the sphere center to whole shadow-map texels in light
//! space removes shimmering under camera translation.
//!
//! Captures (reflection probes, irradiance bakes) render six 90° views from one point.
//! Cascades fitted to each view would make every face render its own shadow maps, so a
//! capture fits *omnidirectional* cascades instead ([`CascadeParams::omni`]): spheres of
//! the split distances around the capture point, which every face shares (the shader picks
//! the cascade by distance instead of view depth). Their centres snap to a world grid of a
//! quarter of their radius (the radius grows to cover the snap), so neighbouring probes of a
//! bake share the outer cascades too, and the renderer keeps a cascade's depth while its
//! projection and casters stay the same.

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
    /// Omnidirectional cascades for captures: cascade `i` covers the sphere of radius
    /// `split_far` around the eye, whatever the view direction (`fov_y`, `aspect` and
    /// `ortho_half_height` are then ignored). See the module docs.
    pub omni: bool,
    /// Omnidirectional cascades only: how much further the last cascade reaches (an
    /// irradiance relight's, whose cascades are centred on the volume's box: its finer
    /// cascades are picked per probe like a bake's, and the last covers every probe's
    /// shadow distance). Non-finite or negative values count as 0.
    pub omni_reach: f32,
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
    let eye = inv_view.transform_point3(Vec3::ZERO);
    let last = splits.len().saturating_sub(1);
    let reach = if p.omni_reach.is_finite() {
        p.omni_reach.clamp(0.0, 1e7)
    } else {
        0.0
    };
    for (i, &split_far) in splits.iter().enumerate() {
        if p.omni {
            // A world grid of a quarter radius; the grown sphere covers the eye's sphere
            // from anywhere in the grid cell (half a cell diagonal away at most).
            let step = (split_far * 0.25).max(1e-3);
            let center = ((eye / step).floor() + 0.5) * step;
            let extra = if i == last { reach } else { 0.0 };
            let radius = split_far + step * 3f32.sqrt() * 0.5 + extra;
            cascades.push(fit_cascade(
                p, light_view, center, radius, split_far, resolution,
            ));
            continue;
        }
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
        let center_ws = inv_view.transform_point3(Vec3::new(0.0, 0.0, -c));
        cascades.push(fit_cascade(
            p, light_view, center_ws, radius, split_far, resolution,
        ));
        slice_near = split_far;
    }
    cascades
}

/// One cascade: an orthographic light projection around the bounding sphere (`center`,
/// `radius`), texel-snapped, its depth range extended towards the casters.
fn fit_cascade(
    p: &CascadeParams,
    light_view: Mat4,
    center_ws: Vec3,
    radius: f32,
    split_far: f32,
    resolution: f32,
) -> Cascade {
    // Quantize the radius so floating point noise never changes the cascade size.
    let radius = (radius * 16.0).ceil() / 16.0;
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
    Cascade {
        view_proj: proj * light_view,
        split_far,
        texel_world_size: texel,
        depth_range: far_d - near_d,
    }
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
            omni: false,
            omni_reach: 0.0,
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

    /// The six cube-face views of a capture at `eye`.
    fn face_views(eye: Vec3) -> Vec<Mat4> {
        [
            (Vec3::X, Vec3::NEG_Y),
            (Vec3::NEG_X, Vec3::NEG_Y),
            (Vec3::Y, Vec3::Z),
            (Vec3::NEG_Y, Vec3::NEG_Z),
            (Vec3::Z, Vec3::NEG_Y),
            (Vec3::NEG_Z, Vec3::NEG_Y),
        ]
        .into_iter()
        .map(|(f, up)| glam::camera::rh::view::look_to_mat4(eye, f, up))
        .collect()
    }

    fn omni(view: Mat4) -> CascadeParams {
        CascadeParams {
            fov_y: std::f32::consts::FRAC_PI_2,
            aspect: 1.0,
            near: 0.05,
            omni: true,
            omni_reach: 0.0,
            ..params(view)
        }
    }

    #[test]
    fn omni_cascades_are_shared_by_every_face() {
        let eye = Vec3::new(3.3, 1.7, -12.9);
        let faces: Vec<_> = face_views(eye)
            .into_iter()
            .map(|v| compute_cascades(&omni(v)))
            .collect();
        assert!(faces.iter().all(|c| *c == faces[0]), "view independent");
        // Each cascade holds the whole sphere of its split distance around the eye, so a
        // point is shadowed by the cascade its distance selects, in every direction.
        for c in &faces[0] {
            for i in 0..64 {
                let t = i as f32 * 0.618_034;
                let z = 1.0 - 2.0 * (i as f32 + 0.5) / 64.0;
                let r = (1.0 - z * z).sqrt();
                let dir = Vec3::new(
                    r * (t * std::f32::consts::TAU).cos(),
                    z,
                    r * (t * std::f32::consts::TAU).sin(),
                );
                let clip = c.view_proj.project_point3(eye + dir * c.split_far);
                assert!(clip.x.abs() < 1.0 && clip.y.abs() < 1.0, "{clip}");
                assert!((0.0..=1.0).contains(&clip.z), "{clip}");
            }
        }
    }

    #[test]
    fn nearby_captures_share_their_outer_omni_cascades() {
        let a = compute_cascades(&omni(face_views(Vec3::new(10.2, 2.0, 5.1))[0]));
        let b = compute_cascades(&omni(face_views(Vec3::new(11.0, 2.4, 5.9))[0]));
        assert_eq!(a.len(), 4);
        assert_eq!(a[3], b[3], "the largest cascade is shared");
        assert_ne!(a[0], b[0], "the smallest one follows the eye");
        // The snap grows the cascade by less than a quarter.
        assert!(a[3].texel_world_size < 1.25 * 2.0 * a[3].split_far / 2048.0 * 1.01);
    }

    #[test]
    fn omni_reach_grows_only_the_last_cascade() {
        let view = face_views(Vec3::new(1.0, 2.0, 3.0))[0];
        let plain = compute_cascades(&omni(view));
        let grown = compute_cascades(&CascadeParams {
            omni_reach: 7.5,
            ..omni(view)
        });
        let last = plain.len() - 1;
        assert_eq!(plain[..last], grown[..last], "finer cascades are untouched");
        assert!(grown[last].texel_world_size > plain[last].texel_world_size);
        // The grown cascade holds the split's sphere grown by the reach.
        let eye = Vec3::new(1.0, 2.0, 3.0);
        let far = grown[last].split_far + 7.5;
        for dir in [
            Vec3::X,
            Vec3::NEG_Y,
            Vec3::Z,
            Vec3::new(-1.0, 1.0, -1.0).normalize(),
        ] {
            let clip = grown[last].view_proj.project_point3(eye + dir * far);
            assert!(clip.x.abs() < 1.0 && clip.y.abs() < 1.0, "{clip}");
            assert!((0.0..=1.0).contains(&clip.z), "{clip}");
        }
        for bad in [f32::NAN, f32::INFINITY, -3.0] {
            let c = compute_cascades(&CascadeParams {
                omni_reach: bad,
                ..omni(view)
            });
            assert_eq!(c, plain, "{bad} counts as no reach");
        }
    }

    #[test]
    fn omni_cascades_of_one_split_share_a_texel_grid() {
        // A relight's cascades are centred on the volume's box, a bake's on each probe:
        // with the same split they have the same texel size and their texels line up, so
        // the relight samples shadows through the bake's own texels.
        let a = compute_cascades(&omni(face_views(Vec3::new(0.3, 1.1, -0.4))[0]));
        let b = compute_cascades(&omni(face_views(Vec3::new(4.9, 2.6, 3.7))[0]));
        let resolution = params(Mat4::IDENTITY).resolution as f32;
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(a.texel_world_size, b.texel_world_size);
            for p in [Vec3::new(2.0, 1.5, 1.0), Vec3::new(2.7, 2.1, 1.9)] {
                let (pa, pb) = (a.view_proj.project_point3(p), b.view_proj.project_point3(p));
                let shift = (pa.truncate() - pb.truncate()) * resolution * 0.5;
                let off = (shift - shift.round()).abs();
                assert!(off.max_element() < 1e-2, "texels offset by {off}");
            }
        }
    }
}
