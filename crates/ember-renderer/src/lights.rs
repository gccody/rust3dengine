//! Per-frame light preparation on the CPU: culling and selection of point and spot lights,
//! additional directional lights, and the local-light shadow budget.
//!
//! Local lights are shaded in one forward loop, so the renderer bounds how many reach the
//! GPU ([`MAX_POINT_LIGHTS`] + [`MAX_SPOT_LIGHTS`], nearest first). Shadows for local lights
//! share one depth atlas of equally sized tiles: a spot light needs one perspective tile, a
//! point light six (one per cube face, rendered as 2D frusta so a single comparison sampler
//! and texture serve both). Shadow maps are expensive, so each frame only the most
//! *important* shadow-casting lights get tiles, within the budget of
//! [`crate::ShadowSettings::max_local_shadows`] lights and the atlas capacity; the others are
//! shaded unshadowed. Importance is the light's luminous intensity attenuated by the squared
//! distance from the camera to its influence sphere, so the light the camera stands in and
//! bright nearby lights win, and the choice is stable while nothing moves. Everything here is
//! deterministic (ties keep submission order).

use glam::{Mat4, Vec3};

use crate::color::luminance;
use crate::frame::{DirectionalLightDesc, PointLightDesc, SpotLightDesc};
use crate::math::Frustum;
use crate::uniforms::{
    GpuDirLight, GpuLocalLight, GpuShadowTile, MAX_DIRECTIONAL_LIGHTS, MAX_POINT_LIGHTS,
    MAX_SHADOW_TILES, MAX_SPOT_LIGHTS, clamp_radiance,
};

/// Local shadow configuration of a frame (`None` disables local shadows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LocalShadowConfig {
    /// Most lights that get shadows.
    pub budget: u32,
    /// Atlas edge in texels.
    pub atlas: u32,
    /// Tile edge in texels.
    pub tile: u32,
    /// Tiles per atlas row.
    pub per_row: u32,
    /// PCF radius in texels (widens the projections so filtering stays inside a tile).
    pub pcf_radius: f32,
    /// Receiver depth bias in texels.
    pub depth_bias: f32,
    /// Receiver normal offset in texels.
    pub normal_bias: f32,
}

impl LocalShadowConfig {
    fn tile_count(&self) -> usize {
        ((self.per_row * self.per_row) as usize).min(MAX_SHADOW_TILES)
    }
}

/// One atlas tile to render this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ShadowTileView {
    /// World to tile clip space.
    pub view_proj: Mat4,
    /// Frustum of the tile (caster culling).
    pub frustum: Frustum,
    /// Light position and range (casters outside the sphere are skipped).
    pub light_position: Vec3,
    pub light_range: f32,
    /// Pixel viewport `(x, y, size)` in the atlas.
    pub viewport: (u32, u32, u32),
    /// Tile index in the atlas.
    pub tile: u32,
}

/// Result of [`plan_local_lights`].
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LocalLightPlan {
    /// Lights in GPU order.
    pub lights: Vec<GpuLocalLight>,
    /// GPU description of the atlas tiles up to the last used one (index = tile index;
    /// unused tiles in between are zeroed).
    pub tiles: Vec<GpuShadowTile>,
    /// Render information of every used atlas tile, light by light.
    pub views: Vec<ShadowTileView>,
}

/// Where a candidate light's shadow comes from.
#[derive(Clone, Copy, Debug)]
enum ShadowShape {
    Point,
    Spot { direction: Vec3, outer: f32 },
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    light: GpuLocalLight,
    position: Vec3,
    range: f32,
    /// Bounding sphere of the light's influence.
    center: Vec3,
    radius: f32,
    importance: f32,
    shadow: Option<ShadowShape>,
}

fn valid_common(position: Vec3, color: Vec3, intensity: f32, range: f32) -> bool {
    position.is_finite()
        && color.is_finite()
        && intensity.is_finite()
        && intensity > 0.0
        && range.is_finite()
        && range > 0.0
}

/// Tight bounding sphere of a cone with apex `p`, unit axis `d`, half-angle `angle` and
/// height (range) `r`.
pub(crate) fn cone_bounding_sphere(p: Vec3, d: Vec3, angle: f32, r: f32) -> (Vec3, f32) {
    if angle > std::f32::consts::FRAC_PI_4 {
        (p + d * (angle.cos() * r), angle.sin() * r)
    } else {
        let half = r / (2.0 * angle.cos());
        (p + d * half, half)
    }
}

fn importance(color: Vec3, center: Vec3, radius: f32, camera: Vec3) -> f32 {
    let d = ((center - camera).length() - radius).max(0.0);
    luminance(color) / (1.0 + d * d)
}

/// Keeps the `max` candidates nearest to the camera (by distance to their influence
/// sphere), preserving submission order among the kept ones.
fn keep_nearest(mut list: Vec<(usize, Candidate)>, camera: Vec3, max: usize) -> Vec<Candidate> {
    if list.len() > max {
        list.sort_by(|a, b| {
            let da = (a.1.center - camera).length() - a.1.radius;
            let db = (b.1.center - camera).length() - b.1.radius;
            da.total_cmp(&db).then(a.0.cmp(&b.0))
        });
        list.truncate(max);
        list.sort_by_key(|(i, _)| *i);
    }
    list.into_iter().map(|(_, c)| c).collect()
}

/// A light looking along `dir` (up vector chosen to avoid degeneracy).
fn look_to(position: Vec3, dir: Vec3) -> Mat4 {
    let up = if dir.cross(Vec3::Y).length_squared() < 1e-6 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    glam::camera::rh::view::look_to_mat4(position, dir, up)
}

/// Near plane of a local light's shadow projection.
fn shadow_near(range: f32) -> f32 {
    (range * 0.01).clamp(0.02, 0.5)
}

/// The six cube-face directions of a point light shadow (+X, −X, +Y, −Y, +Z, −Z); the
/// shader picks the face by the major axis of the light-to-fragment vector in this order.
const CUBE_FACES: [Vec3; 6] = [
    Vec3::X,
    Vec3::NEG_X,
    Vec3::Y,
    Vec3::NEG_Y,
    Vec3::Z,
    Vec3::NEG_Z,
];

/// Selects the local lights of a frame and assigns shadow tiles. `previous` holds the
/// view-projection last rendered into each atlas tile (see [`assign_shadows`]).
pub(crate) fn plan_local_lights(
    points: &[PointLightDesc],
    spots: &[SpotLightDesc],
    frustum: &Frustum,
    camera: Vec3,
    shadows: Option<&LocalShadowConfig>,
    previous: &[Option<Mat4>],
) -> LocalLightPlan {
    let point_candidates: Vec<(usize, Candidate)> = points
        .iter()
        .enumerate()
        .filter(|(_, l)| valid_common(l.position, l.color, l.intensity, l.range))
        .filter(|(_, l)| frustum.intersects_sphere(l.position, l.range))
        .map(|(i, l)| {
            let color = clamp_radiance(l.color.max(Vec3::ZERO) * l.intensity);
            (
                i,
                Candidate {
                    light: GpuLocalLight {
                        position_range: l.position.extend(l.range).to_array(),
                        color_shadow: color.extend(-1.0).to_array(),
                        direction_kind: [0.0, -1.0, 0.0, 0.0],
                        cone: [0.0, 1.0, 0.0, 0.0],
                    },
                    position: l.position,
                    range: l.range,
                    center: l.position,
                    radius: l.range,
                    importance: importance(color, l.position, l.range, camera),
                    shadow: l.cast_shadows.then_some(ShadowShape::Point),
                },
            )
        })
        .collect();
    let spot_candidates: Vec<(usize, Candidate)> = spots
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            valid_common(l.position, l.color, l.intensity, l.range)
                && l.direction.is_finite()
                && l.direction.length_squared() > 1e-12
        })
        .filter_map(|(i, l)| {
            let dir = l.direction.normalize();
            let (inner, outer) = l.cone_angles();
            let (center, radius) = cone_bounding_sphere(l.position, dir, outer, l.range);
            if !frustum.intersects_sphere(center, radius) {
                return None;
            }
            let (cos_inner, cos_outer) = (inner.cos(), outer.cos());
            let scale = 1.0 / (cos_inner - cos_outer).max(1e-4);
            let color = clamp_radiance(l.color.max(Vec3::ZERO) * l.intensity);
            Some((
                i,
                Candidate {
                    light: GpuLocalLight {
                        position_range: l.position.extend(l.range).to_array(),
                        color_shadow: color.extend(-1.0).to_array(),
                        direction_kind: dir.extend(1.0).to_array(),
                        cone: [scale, -cos_outer * scale, 0.0, 0.0],
                    },
                    position: l.position,
                    range: l.range,
                    center,
                    radius,
                    importance: importance(color, center, radius, camera),
                    shadow: l.cast_shadows.then_some(ShadowShape::Spot {
                        direction: dir,
                        outer,
                    }),
                },
            ))
        })
        .collect();
    let mut candidates = keep_nearest(point_candidates, camera, MAX_POINT_LIGHTS);
    candidates.extend(keep_nearest(spot_candidates, camera, MAX_SPOT_LIGHTS));

    let mut plan = LocalLightPlan::default();
    if let Some(cfg) = shadows {
        assign_shadows(&mut candidates, cfg, previous, &mut plan);
    }
    plan.lights = candidates.into_iter().map(|c| c.light).collect();
    plan
}

/// Gives the most important shadow casters atlas tiles (in importance order) until the
/// light budget or the atlas runs out.
///
/// Tile placement is stable: a light whose tiles would show exactly what tiles of the
/// previous frame showed (`previous[i]`, the view-projection last rendered into tile `i`)
/// keeps those tiles, so the renderer can reuse their depth instead of rendering them again
/// (see `shadow_cache`). The other lights take the first free run of tiles; if the free
/// space is too fragmented, everything is packed from tile 0 again.
fn assign_shadows(
    candidates: &mut [Candidate],
    cfg: &LocalShadowConfig,
    previous: &[Option<Mat4>],
    plan: &mut LocalLightPlan,
) {
    let mut order: Vec<usize> = (0..candidates.len())
        .filter(|&i| candidates[i].shadow.is_some())
        .collect();
    order.sort_by(|&a, &b| {
        candidates[b]
            .importance
            .total_cmp(&candidates[a].importance)
            .then(a.cmp(&b))
    });
    let capacity = cfg.tile_count();
    // Widen each projection so a PCF kernel at the cone/face edge stays in the tile.
    let margin = 2.0 * (cfg.pcf_radius.max(0.0) + 1.5) / cfg.tile as f32;
    // (candidate, faces as (view-projection, field of view)) of the shadowed lights.
    let mut chosen: Vec<(usize, Vec<(Mat4, f32)>)> = Vec::new();
    let mut tiles_needed = 0;
    for i in order {
        if chosen.len() as u32 >= cfg.budget {
            break;
        }
        let c = candidates[i];
        let Some(shape) = c.shadow else { continue };
        let needed = match shape {
            ShadowShape::Point => 6,
            ShadowShape::Spot { .. } => 1,
        };
        if tiles_needed + needed > capacity {
            // A spot light may still fit after a point light did not.
            continue;
        }
        tiles_needed += needed;
        let near = shadow_near(c.range);
        let faces: Vec<(Vec3, f32)> = match shape {
            ShadowShape::Point => CUBE_FACES
                .iter()
                .map(|d| (*d, 2.0 * (1.0 + margin).atan()))
                .collect(),
            ShadowShape::Spot { direction, outer } => {
                let half = (outer.tan() * (1.0 + margin)).atan();
                vec![(direction, (2.0 * half).min(170f32.to_radians()))]
            }
        };
        let faces = faces
            .into_iter()
            .map(|(dir, fov)| {
                let proj = glam::camera::rh::proj::directx::perspective(fov, 1.0, near, c.range);
                (proj * look_to(c.position, dir), fov)
            })
            .collect();
        chosen.push((i, faces));
    }

    let firsts = place_tiles(&chosen, capacity, previous);
    let used = chosen
        .iter()
        .zip(&firsts)
        .map(|((_, faces), first)| first + faces.len())
        .max()
        .unwrap_or(0);
    plan.tiles = vec![GpuShadowTile::default(); used];
    let atlas = cfg.atlas as f32;
    for ((i, faces), &first) in chosen.iter().zip(&firsts) {
        let c = &candidates[*i];
        for (face, &(view_proj, fov)) in faces.iter().enumerate() {
            let index = (first + face) as u32;
            let (tx, ty) = (index % cfg.per_row, index / cfg.per_row);
            plan.tiles[index as usize] = GpuShadowTile {
                view_proj: view_proj.to_cols_array_2d(),
                rect: [
                    (tx * cfg.tile) as f32 / atlas,
                    (ty * cfg.tile) as f32 / atlas,
                    cfg.tile as f32 / atlas,
                    0.0,
                ],
                params: [
                    2.0 * (fov * 0.5).tan() / cfg.tile as f32,
                    cfg.depth_bias,
                    cfg.normal_bias,
                    0.0,
                ],
            };
            plan.views.push(ShadowTileView {
                view_proj,
                frustum: Frustum::from_view_proj(&view_proj),
                light_position: c.position,
                light_range: c.range,
                viewport: (tx * cfg.tile, ty * cfg.tile, cfg.tile),
                tile: index,
            });
        }
        candidates[*i].light.color_shadow[3] = first as f32;
    }
}

/// The first tile of every chosen light (see [`assign_shadows`]): lights whose faces match
/// a run of `previous` tiles keep it, the rest take the first free run that fits.
fn place_tiles(
    chosen: &[(usize, Vec<(Mat4, f32)>)],
    capacity: usize,
    previous: &[Option<Mat4>],
) -> Vec<usize> {
    let mut used = vec![false; capacity];
    let mut firsts: Vec<Option<usize>> = vec![None; chosen.len()];
    for (slot, (_, faces)) in firsts.iter_mut().zip(chosen) {
        let n = faces.len();
        *slot = (0..(capacity + 1).saturating_sub(n)).find(|&start| {
            (0..n).all(|f| {
                !used[start + f] && previous.get(start + f).copied().flatten() == Some(faces[f].0)
            })
        });
        if let Some(start) = *slot {
            used[start..start + n].fill(true);
        }
    }
    for (slot, (_, faces)) in firsts.iter_mut().zip(chosen) {
        if slot.is_some() {
            continue;
        }
        let n = faces.len();
        *slot = (0..(capacity + 1).saturating_sub(n))
            .find(|&start| used[start..start + n].iter().all(|u| !u));
        match *slot {
            Some(start) => used[start..start + n].fill(true),
            None => {
                // Fragmented: pack everything again (the total always fits).
                let mut next = 0;
                return chosen
                    .iter()
                    .map(|(_, faces)| {
                        let first = next;
                        next += faces.len();
                        first
                    })
                    .collect();
            }
        }
    }
    firsts.into_iter().map(|f| f.unwrap_or(0)).collect()
}

/// Packs the additional directional lights (invalid ones are skipped, at most
/// [`MAX_DIRECTIONAL_LIGHTS`]).
pub(crate) fn directional_lights(lights: &[DirectionalLightDesc]) -> Vec<GpuDirLight> {
    lights
        .iter()
        .filter(|l| {
            l.direction.is_finite()
                && l.direction.length_squared() > 1e-12
                && l.color.is_finite()
                && l.intensity.is_finite()
                && l.intensity > 0.0
        })
        .take(MAX_DIRECTIONAL_LIGHTS)
        .map(|l| GpuDirLight {
            direction: (-l.direction.normalize()).extend(0.0).to_array(),
            color: clamp_radiance(l.color.max(Vec3::ZERO) * l.intensity)
                .extend(0.0)
                .to_array(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::CameraDesc;

    fn frustum() -> Frustum {
        let cam = CameraDesc::look_at(Vec3::ZERO, Vec3::NEG_Z, 1.0, 0.1, 100.0);
        Frustum::from_view_proj(&(cam.projection(1.0) * cam.view))
    }

    fn point(z: f32) -> PointLightDesc {
        PointLightDesc {
            position: Vec3::new(0.0, 0.0, z),
            range: 1.0,
            intensity: 1.0,
            ..PointLightDesc::default()
        }
    }

    fn config(budget: u32) -> LocalShadowConfig {
        LocalShadowConfig {
            budget,
            atlas: 2048,
            tile: 512,
            per_row: 4,
            pcf_radius: 1.5,
            depth_bias: 1.0,
            normal_bias: 1.5,
        }
    }

    #[test]
    fn point_lights_are_culled_and_capped_nearest_first() {
        let mut lights: Vec<PointLightDesc> =
            (0..100).map(|i| point(-2.0 - i as f32 * 0.5)).collect();
        lights.push(point(50.0)); // behind the camera
        lights.push(PointLightDesc {
            intensity: f32::NAN,
            ..point(-3.0)
        });
        lights.push(PointLightDesc {
            range: 0.0,
            ..point(-3.0)
        });
        let plan = plan_local_lights(&lights, &[], &frustum(), Vec3::ZERO, None, &[]);
        assert_eq!(plan.lights.len(), MAX_POINT_LIGHTS);
        let max_z = plan
            .lights
            .iter()
            .map(|l| -l.position_range[2])
            .fold(0.0, f32::max);
        assert!(max_z <= 2.0 + 0.5 * (MAX_POINT_LIGHTS as f32 - 1.0) + 1e-3);
        assert!(plan.lights.iter().all(|l| l.position_range[2] < 0.0));
        assert!(plan.lights.iter().all(|l| l.color_shadow[3] < 0.0));
        assert!(plan.tiles.is_empty());
        // Submission order is preserved among the kept lights.
        assert!(
            plan.lights
                .windows(2)
                .all(|w| w[0].position_range[2] > w[1].position_range[2])
        );
    }

    #[test]
    fn spot_lights_get_cone_parameters_and_culling() {
        let spot = SpotLightDesc {
            position: Vec3::new(0.0, 2.0, -5.0),
            direction: Vec3::new(0.0, -2.0, 0.0),
            inner_angle: 0.2,
            outer_angle: 0.4,
            ..SpotLightDesc::default()
        };
        // Pointing away from the frustum and far behind: culled.
        let behind = SpotLightDesc {
            position: Vec3::new(0.0, 0.0, 40.0),
            direction: Vec3::Z,
            range: 5.0,
            ..spot
        };
        let degenerate = SpotLightDesc {
            direction: Vec3::ZERO,
            ..spot
        };
        let plan = plan_local_lights(
            &[],
            &[spot, behind, degenerate],
            &frustum(),
            Vec3::ZERO,
            None,
            &[],
        );
        assert_eq!(plan.lights.len(), 1);
        let l = plan.lights[0];
        assert_eq!(l.direction_kind, [0.0, -1.0, 0.0, 1.0]);
        // cone(cos θ) = saturate(cos θ · scale + offset): 1 inside the inner cone, 0 outside.
        let cone = |angle: f32| (angle.cos() * l.cone[0] + l.cone[1]).clamp(0.0, 1.0);
        assert!((cone(0.1) - 1.0).abs() < 1e-5);
        assert!(cone(0.45) == 0.0);
        let mid = cone(0.3);
        assert!(mid > 0.0 && mid < 1.0);
    }

    #[test]
    fn cone_spheres_contain_the_cone() {
        for angle in [0.1f32, 0.5, 0.8, 1.2, 1.5] {
            let (p, d, r) = (Vec3::new(1.0, 2.0, 3.0), Vec3::Y, 4.0);
            let (c, radius) = cone_bounding_sphere(p, d, angle, r);
            let rim = p + d * r * angle.cos() + Vec3::X * r * angle.sin();
            for q in [p, p + d * r * angle.cos(), rim] {
                assert!((q - c).length() <= radius + 1e-4, "angle {angle}");
            }
        }
    }

    #[test]
    fn shadow_budget_prefers_important_lights() {
        let mut lights: Vec<PointLightDesc> = (0..4)
            .map(|i| PointLightDesc {
                cast_shadows: true,
                range: 2.0,
                ..point(-5.0 - 10.0 * i as f32)
            })
            .collect();
        // A bright light far away beats a dim one nearby only when it is bright enough.
        lights[3].intensity = 1e6;
        let plan = plan_local_lights(&lights, &[], &frustum(), Vec3::ZERO, Some(&config(2)), &[]);
        let shadowed: Vec<usize> = plan
            .lights
            .iter()
            .enumerate()
            .filter(|(_, l)| l.color_shadow[3] >= 0.0)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(shadowed, vec![0, 3], "the nearest and the brightest");
        assert_eq!(plan.tiles.len(), 12, "two point lights, six faces each");
        assert_eq!(plan.views.len(), 12);
        // Tiles are laid out row by row without overlap.
        assert_eq!(plan.views[5].viewport, (512, 512, 512));
        assert_eq!(plan.tiles[5].rect[..3], [0.25, 0.25, 0.25]);
        // A zero budget shadows nothing.
        let none = plan_local_lights(&lights, &[], &frustum(), Vec3::ZERO, Some(&config(0)), &[]);
        assert!(none.tiles.is_empty());
    }

    #[test]
    fn atlas_capacity_limits_shadows_and_spots_fill_gaps() {
        // 2x2 tiles: one point light (6) does not fit, two spots do.
        let cfg = LocalShadowConfig {
            atlas: 1024,
            tile: 512,
            per_row: 2,
            ..config(8)
        };
        let p = PointLightDesc {
            cast_shadows: true,
            intensity: 100.0,
            ..point(-4.0)
        };
        let s = SpotLightDesc {
            position: Vec3::new(0.0, 3.0, -6.0),
            ..SpotLightDesc::default()
        };
        let plan = plan_local_lights(&[p], &[s, s], &frustum(), Vec3::ZERO, Some(&cfg), &[]);
        assert_eq!(
            plan.lights[0].color_shadow[3], -1.0,
            "point light does not fit"
        );
        assert_eq!(plan.lights[1].color_shadow[3], 0.0);
        assert_eq!(plan.lights[2].color_shadow[3], 1.0);
        assert_eq!(plan.tiles.len(), 2);
    }

    fn previous_tiles(plan: &LocalLightPlan) -> Vec<Option<Mat4>> {
        let mut v = vec![None; 16];
        for view in &plan.views {
            v[view.tile as usize] = Some(view.view_proj);
        }
        v
    }

    #[test]
    fn lights_keep_their_tiles_while_their_view_is_unchanged() {
        let a = PointLightDesc {
            cast_shadows: true,
            ..point(-4.0)
        };
        let b = PointLightDesc {
            cast_shadows: true,
            ..point(-8.0)
        };
        let cfg = config(8);
        let plan = |lights: &[PointLightDesc], camera: Vec3, previous: &[Option<Mat4>]| {
            plan_local_lights(lights, &[], &frustum(), camera, Some(&cfg), previous)
        };
        let first = plan(&[a, b], Vec3::ZERO, &[]);
        assert_eq!(first.lights[0].color_shadow[3], 0.0);
        assert_eq!(first.lights[1].color_shadow[3], 6.0);
        // Next to `b` it becomes the most important light, but both keep their tiles.
        let moved = plan(&[a, b], Vec3::new(0.0, 0.0, -8.0), &previous_tiles(&first));
        assert_eq!(moved.lights[0].color_shadow[3], 0.0);
        assert_eq!(moved.lights[1].color_shadow[3], 6.0);
        assert_eq!(moved.views[0].tile, 6, "views are listed light by light");
        // A light that moved takes free tiles; the unchanged one stays put.
        let a2 = PointLightDesc {
            position: Vec3::new(0.0, 0.0, -4.5),
            ..a
        };
        let next = plan(&[a2, b], Vec3::ZERO, &previous_tiles(&first));
        assert_eq!(next.lights[0].color_shadow[3], 0.0);
        assert_eq!(next.lights[1].color_shadow[3], 6.0);
        // Tiles before a kept light are zeroed when nothing uses them.
        let only_b = plan(&[b], Vec3::ZERO, &previous_tiles(&first));
        assert_eq!(only_b.lights[0].color_shadow[3], 6.0);
        assert_eq!(only_b.tiles.len(), 12);
        assert_eq!(only_b.tiles[0], GpuShadowTile::default());
        assert_eq!(only_b.views.len(), 6);
    }

    #[test]
    fn fragmented_atlases_are_packed_again() {
        let m = |x: f32| Mat4::from_translation(Vec3::splat(x));
        let spot = (0, vec![(m(1.0), 1.0)]);
        let point = (1, (0..6).map(|i| (m(10.0 + i as f32), 1.0)).collect());
        let mut previous = vec![None; 8];
        previous[3] = Some(m(1.0));
        // The spot keeps tile 3; the point light fits neither before nor after it.
        assert_eq!(
            place_tiles(&[spot.clone(), point.clone()], 8, &previous),
            vec![0, 1]
        );
        previous[3] = None;
        previous[7] = Some(m(1.0));
        assert_eq!(place_tiles(&[spot, point], 8, &previous), vec![7, 0]);
    }

    #[test]
    fn shadow_tiles_project_the_light_volume() {
        let s = SpotLightDesc {
            position: Vec3::new(0.0, 4.0, -6.0),
            direction: Vec3::NEG_Y,
            range: 10.0,
            ..SpotLightDesc::default()
        };
        let plan = plan_local_lights(&[], &[s], &frustum(), Vec3::ZERO, Some(&config(4)), &[]);
        let vp = plan.views[0].view_proj;
        // A point on the axis projects to the tile center with depth in (0, 1).
        let q = vp.project_point3(Vec3::new(0.0, 0.0, -6.0));
        assert!(
            q.truncate().length() < 1e-4 && q.z > 0.0 && q.z < 1.0,
            "{q}"
        );
        // The cone's rim (outer angle) stays inside the projection.
        let (_, outer) = s.cone_angles();
        let rim = vp.project_point3(Vec3::new(4.0 * outer.tan(), 0.0, -6.0));
        assert!(rim.x.abs() < 1.0, "{rim}");
        // Point light faces cover all directions.
        let p = PointLightDesc {
            cast_shadows: true,
            ..point(-5.0)
        };
        let plan = plan_local_lights(&[p], &[], &frustum(), Vec3::ZERO, Some(&config(4)), &[]);
        for dir in CUBE_FACES {
            let target = Vec3::new(0.0, 0.0, -5.0) + dir * 0.5;
            let covered = plan.views.iter().any(|v| {
                let q = v.view_proj.project_point3(target);
                q.x.abs() <= 1.0 && q.y.abs() <= 1.0 && (0.0..=1.0).contains(&q.z)
            });
            assert!(covered, "{dir}");
        }
    }

    #[test]
    fn extra_directional_lights_are_validated() {
        let good = DirectionalLightDesc::default();
        let bad = DirectionalLightDesc {
            direction: Vec3::ZERO,
            ..good
        };
        let dark = DirectionalLightDesc {
            intensity: 0.0,
            ..good
        };
        let list = directional_lights(&[bad, good, dark, good, good, good, good]);
        assert_eq!(list.len(), MAX_DIRECTIONAL_LIGHTS);
        let d = Vec3::from_slice(&list[0].direction[..3]);
        assert!(
            (d.length() - 1.0).abs() < 1e-5 && d.y > 0.0,
            "points towards the light"
        );
    }
}
