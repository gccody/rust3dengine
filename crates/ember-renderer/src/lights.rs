//! Per-frame light preparation on the CPU: culling and selection of point and spot lights,
//! additional directional lights, and the local-light shadow budget.
//!
//! Local lights are shaded in one forward loop, so the renderer bounds how many reach the
//! GPU ([`MAX_POINT_LIGHTS`] + [`MAX_SPOT_LIGHTS`], nearest first). Shadows for local lights
//! share one depth atlas: a spot light needs one perspective tile, a point light six (one per
//! cube face, rendered as 2D frusta so a single comparison sampler and texture serve both).
//! Shadow maps are expensive, so each frame only the most *important* shadow-casting lights
//! get tiles, within the budget of [`crate::ShadowSettings::max_local_shadows`] lights and
//! the atlas capacity; the others are shaded unshadowed. Importance is the light's luminous
//! intensity attenuated by the squared distance from the camera to its influence sphere, so
//! the light the camera stands in and bright nearby lights win, and the choice is stable
//! while nothing moves.
//!
//! Tiles come in up to three sizes (the configured tile edge, its half and its quarter; see
//! `shadow_atlas`), chosen per light from how large its influence sphere appears on screen:
//! a light gets the smallest size with at least as many texels as the sphere's diameter in
//! pixels, so distant lights stop costing as much as the one the camera stands under. The
//! size changes with hysteresis (a quarter of a size step either way) so a light near a
//! threshold does not flip sizes, and with them its cached depth, every frame. When the atlas
//! is full, less important lights take smaller tiles before they lose their shadow.
//! Everything here is deterministic (ties keep submission order).
//!
//! Shadowed area lights ([`AreaShadowRequest`]) compete for the same budget and atlas: each
//! takes a wide perspective tile per emitting face (two faces for two-sided lights), which
//! the area shader filters with a penumbra that grows with the light's size (PCSS). A strip
//! light is cut into up to [`AREA_MAX_SEGMENTS`] segments along its length, each with its
//! own tiles from its own centre ([`area_segments`]): one view from the middle of a long
//! strip cannot see around a caster as its ends do, and its penumbra along the strip would
//! be far wider than the kernel can reach. Every tile is turned so its axes follow the
//! light's width and height, which lets the shader stretch the kernel along the strip. When
//! the atlas or the tile table has no room for the segments, the light takes one view. The
//! forward shader has no texture slot left, so area lights share the point and spot lights'
//! atlas texture and 64-entry tile table.

use glam::{Mat4, Quat, Vec3};

use crate::color::luminance;
use crate::frame::{DirectionalLightDesc, PointLightDesc, SpotLightDesc};
use crate::math::Frustum;
use crate::shadow_atlas::{AtlasAllocator, AtlasRect};
use crate::uniforms::{
    GpuDirLight, GpuLocalLight, GpuShadowTile, MAX_DIRECTIONAL_LIGHTS, MAX_POINT_LIGHTS,
    MAX_SHADOW_TILES, MAX_SPOT_LIGHTS, clamp_radiance,
};

/// How the frame's camera projects onto the screen (to size shadow tiles by coverage).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScreenProjection {
    /// Camera position.
    pub position: Vec3,
    /// Height of the view in pixels.
    pub height: f32,
    /// Vertical scale of the projection: `1 / tan(fov_y / 2)` for a perspective camera,
    /// `1 / half height` for an orthographic one.
    pub scale_y: f32,
    /// Orthographic projection (coverage does not shrink with distance).
    pub orthographic: bool,
}

impl ScreenProjection {
    /// Diameter in pixels of the sphere `(center, radius)` on screen (infinite when the
    /// camera is inside it).
    fn sphere_pixels(&self, center: Vec3, radius: f32) -> f32 {
        let half = if self.orthographic {
            radius * self.scale_y
        } else {
            let d2 = (center - self.position).length_squared();
            let r2 = radius * radius;
            if d2 <= r2 {
                return f32::INFINITY;
            }
            radius * self.scale_y / (d2 - r2).sqrt()
        };
        half * self.height
    }
}

/// Local shadow configuration of a frame (`None` disables local shadows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LocalShadowConfig {
    /// Most lights that get shadows.
    pub budget: u32,
    /// Atlas edge in texels.
    pub atlas: u32,
    /// Largest tile edge in texels.
    pub tile: u32,
    /// PCF radius in texels (widens the projections so filtering stays inside a tile).
    pub pcf_radius: f32,
    /// Receiver depth bias in texels.
    pub depth_bias: f32,
    /// Receiver normal offset in texels.
    pub normal_bias: f32,
    /// The camera, for sizing tiles by screen coverage.
    pub screen: ScreenProjection,
}

/// Smallest tile edge the atlas hands out.
const MIN_TILE: u32 = 64;
/// Most tile sizes (the largest and its halvings).
const MAX_LEVELS: u32 = 3;
/// How far (in size steps) a light's coverage must pass a threshold before its tile
/// changes size.
const SIZE_HYSTERESIS: f32 = 0.25;

impl LocalShadowConfig {
    /// Number of tile sizes: the largest tile halved while it stays at least [`MIN_TILE`].
    fn levels(&self) -> u32 {
        let mut levels = 1;
        while levels < MAX_LEVELS && self.tile >> levels >= MIN_TILE {
            levels += 1;
        }
        levels
    }

    /// Edge of the smallest tile, the atlas grid cell.
    fn cell(&self) -> u32 {
        (self.tile >> (self.levels() - 1)).max(1)
    }

    /// Tile edge of size level `level` (0 = largest).
    fn tile_size(&self, level: u32) -> u32 {
        self.cell() << (self.levels() - 1 - level.min(self.levels() - 1))
    }

    /// The size level for a light whose influence sphere covers `pixels` on screen: the
    /// smallest tile with at least that many texels, kept at `previous` while the coverage
    /// stays within [`SIZE_HYSTERESIS`] of its range.
    fn level_for(&self, pixels: f32, previous: Option<u32>) -> u32 {
        let last = self.levels() - 1;
        // Continuous level: 0 at the largest tile's edge, +1 per halving.
        let f = if pixels.is_finite() && pixels > 0.0 {
            (self.tile_size(0) as f32 / pixels).log2()
        } else if pixels > 0.0 {
            f32::NEG_INFINITY
        } else {
            f32::INFINITY
        };
        if let Some(p) = previous.filter(|p| *p <= last) {
            let lo_ok = p == 0 || f > p as f32 - SIZE_HYSTERESIS;
            let hi_ok = p == last || f < (p + 1) as f32 + SIZE_HYSTERESIS;
            if lo_ok && hi_ok {
                return p;
            }
        }
        if f.is_nan() || f <= 0.0 {
            0
        } else {
            (f.floor() as u32).min(last)
        }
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
    /// Where the tile lies in the atlas.
    pub rect: AtlasRect,
}

/// An area light that asks for a shadow (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AreaShadowRequest {
    /// The light's slot in the area light uniform.
    pub slot: usize,
    /// Centre of the light.
    pub position: Vec3,
    /// Unit normal of the emitting face.
    pub normal: Vec3,
    /// Half the light's width, along its width (the shader's `right`).
    pub right: Vec3,
    /// Half the light's height, along its height (the shader's `up`, perpendicular to
    /// `right`).
    pub up: Vec3,
    /// A disc (never cut into segments).
    pub disc: bool,
    /// Emits (and so shadows) on both faces.
    pub two_sided: bool,
    /// How far the light reaches from its centre (range plus half diagonal).
    pub reach: f32,
    /// Colour × intensity (for the importance ranking).
    pub color: Vec3,
}

/// Half the field of view of an area light's shadow tile (the hemisphere in front of the
/// light up to 75° off its normal; grazing light beyond is weak, and a wider perspective
/// tile wastes its resolution at the edges).
pub(crate) const AREA_SHADOW_HALF_ANGLE: f32 = 75.0 * std::f32::consts::PI / 180.0;

/// Most segments (shadow views per face) of one strip light. The shader decodes the count
/// from the light's first tile (`first + 64 · (segments − 1)`), and filters each segment
/// it sees.
pub(crate) const AREA_MAX_SEGMENTS: usize = 4;

/// The segments a rectangle light of half sizes `right` and `up` is cut into along its
/// longer side: one per two lengths of its shorter side, so each segment is at most twice
/// as long as it is wide up to [`AREA_MAX_SEGMENTS`] (a square light takes one view, a
/// 1 × 8 strip four). The shader's kernel follows the rest of the segment's elongation.
pub(crate) fn area_segments(right: f32, up: f32, disc: bool) -> usize {
    let (long, short) = (right.max(up), right.min(up));
    if disc || !long.is_finite() || long <= 0.0 {
        return 1;
    }
    if short <= 0.0 {
        return AREA_MAX_SEGMENTS;
    }
    let n = (long / (2.0 * short)).ceil();
    if n.is_finite() {
        (n as usize).clamp(1, AREA_MAX_SEGMENTS)
    } else {
        AREA_MAX_SEGMENTS
    }
}

/// Result of [`plan_local_lights`].
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LocalLightPlan {
    /// Lights in GPU order.
    pub lights: Vec<GpuLocalLight>,
    /// Shadowed area lights: (uniform slot, index of the first tile + 64 × (segments −
    /// 1)). A light's tiles are its segments' front faces along its length, then their back
    /// faces when it is two-sided.
    pub area_tiles: Vec<(usize, usize)>,
    /// GPU description of the tiles, light by light (a point light's six faces are
    /// consecutive; a light's `color_shadow.w` is the index of its first).
    pub tiles: Vec<GpuShadowTile>,
    /// Render information of every tile, in the same order as `tiles`.
    pub views: Vec<ShadowTileView>,
}

/// Where a candidate light's shadow comes from.
#[derive(Clone, Copy, Debug)]
enum ShadowShape {
    Point,
    Spot {
        direction: Vec3,
        outer: f32,
    },
    /// An area light: a wide tile in front of each segment, and one behind when
    /// two-sided.
    Area {
        normal: Vec3,
        /// Half the light's length along the axis it is cut along (zero for one segment).
        along: Vec3,
        /// The light's height direction (the tiles' up).
        up: Vec3,
        two_sided: bool,
        segments: usize,
    },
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
    /// The area light's uniform slot (area candidates only ask for shadows; they are not
    /// local lights).
    area: Option<usize>,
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

/// A light texture index as the shader reads it (−1 for none).
fn texture_layer(id: Option<crate::frame::LightTextureId>) -> f32 {
    id.map_or(-1.0, |t| t.0 as f32)
}

/// A light's (nadir, right) axes from its rotation: `nadir` and +X turned by `rotation`
/// (identity for a rotation that is not finite).
pub(crate) fn light_basis(rotation: Quat, nadir: Vec3) -> (Vec3, Vec3) {
    let r = if rotation.is_finite() && rotation.length_squared() > 1e-6 {
        rotation.normalize()
    } else {
        Quat::IDENTITY
    };
    (r * nadir, r * Vec3::X)
}

/// A spot light's right axis: its rotation's +X made square to the axis `dir` (any
/// square direction when they are parallel).
pub(crate) fn spot_right(rotation: Quat, dir: Vec3) -> Vec3 {
    let x = light_basis(rotation, Vec3::NEG_Z).1;
    (x - dir * x.dot(dir))
        .try_normalize()
        .unwrap_or_else(|| dir.any_orthonormal_vector())
}

/// The primary sun's cookie as the shader reads it: (u row, v row), where
/// `u = dot(world, row.xyz) + row.w`. `None` when the cookie is unusable: a texture the
/// renderer does not hold (`count`), a size that is not positive, an origin that is not
/// finite or a degenerate direction `dir` (the way the light travels).
pub(crate) fn sun_cookie_rows(
    cookie: &crate::frame::SunCookie,
    dir: Vec3,
    count: u32,
) -> Option<([f32; 4], [f32; 4])> {
    let size = cookie.size;
    if cookie.texture.0 >= count || !size.is_finite() || size < 1e-3 || !cookie.origin.is_finite() {
        return None;
    }
    let d = dir.try_normalize()?;
    let right = spot_right(cookie.rotation, d);
    // The image's up: square to the right and the travel direction (+Y of a light
    // looking along -Z).
    let up = right.cross(d);
    let row = |axis: Vec3| {
        let a = axis / size;
        a.extend(-a.dot(cookie.origin)).to_array()
    };
    // v runs down the image.
    Some((row(right), row(-up)))
}

/// Turns light texture layers the renderer does not hold (`count` and up) off.
pub(crate) fn drop_missing_textures(lights: &mut [GpuLocalLight], count: u32) {
    for l in lights {
        for layer in &mut l.cone[2..4] {
            if *layer >= count as f32 {
                *layer = -1.0;
            }
        }
    }
}

/// Selects the local lights of a frame and assigns shadow tiles, to them and to the
/// shadowed area lights `areas` (already selected by the area pass; their tiles are in
/// [`LocalLightPlan::area_tiles`]). `previous` holds the tiles of the atlas with the
/// view-projection last rendered into each (see [`assign_shadows`]).
pub(crate) fn plan_local_lights(
    points: &[PointLightDesc],
    spots: &[SpotLightDesc],
    areas: &[AreaShadowRequest],
    frustum: &Frustum,
    camera: Vec3,
    shadows: Option<&LocalShadowConfig>,
    previous: &[(AtlasRect, Mat4)],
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
                        // The profile's nadir is the light's local -Y.
                        direction_kind: light_basis(l.rotation, Vec3::NEG_Y)
                            .0
                            .extend(0.0)
                            .to_array(),
                        cone: [0.0, 1.0, texture_layer(l.profile), -1.0],
                        basis: light_basis(l.rotation, Vec3::NEG_Y)
                            .1
                            .extend(0.0)
                            .to_array(),
                    },
                    position: l.position,
                    range: l.range,
                    center: l.position,
                    radius: l.range,
                    importance: importance(color, l.position, l.range, camera),
                    shadow: l.cast_shadows.then_some(ShadowShape::Point),
                    area: None,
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
                        cone: [
                            scale,
                            -cos_outer * scale,
                            texture_layer(l.profile),
                            texture_layer(l.cookie),
                        ],
                        basis: spot_right(l.rotation, dir)
                            .extend(1.0 / outer.tan().max(1e-4))
                            .to_array(),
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
                    area: None,
                },
            ))
        })
        .collect();
    let mut candidates = keep_nearest(point_candidates, camera, MAX_POINT_LIGHTS);
    candidates.extend(keep_nearest(spot_candidates, camera, MAX_SPOT_LIGHTS));
    // Area lights were selected by the area pass; here they only compete for shadows.
    candidates.extend(
        areas
            .iter()
            .filter(|a| {
                a.position.is_finite()
                    && a.normal.is_finite()
                    && a.normal.length_squared() > 1e-12
                    && a.right.is_finite()
                    && a.up.is_finite()
                    && a.reach.is_finite()
                    && a.reach > 0.0
                    && a.color.is_finite()
            })
            .map(|a| {
                let normal = a.normal.normalize();
                // The tiles' up: the light's height, square to the normal (any direction
                // square to it for a degenerate light).
                let up = (a.up - normal * a.up.dot(normal))
                    .try_normalize()
                    .unwrap_or_else(|| normal.any_orthonormal_vector());
                let (r, u) = (a.right.length(), a.up.length());
                let segments = area_segments(r, u, a.disc);
                let along = if segments == 1 {
                    Vec3::ZERO
                } else if r >= u {
                    a.right
                } else {
                    a.up
                };
                (a, normal, up, along, segments)
            })
            .map(|(a, normal, up, along, segments)| Candidate {
                light: GpuLocalLight {
                    position_range: [0.0; 4],
                    color_shadow: [0.0, 0.0, 0.0, -1.0],
                    direction_kind: [0.0; 4],
                    cone: [0.0, 0.0, -1.0, -1.0],
                    basis: [0.0; 4],
                },
                position: a.position,
                range: a.reach,
                center: a.position,
                radius: a.reach,
                importance: importance(a.color.max(Vec3::ZERO), a.position, a.reach, camera),
                shadow: Some(ShadowShape::Area {
                    normal,
                    along,
                    up,
                    two_sided: a.two_sided,
                    segments,
                }),
                area: Some(a.slot),
            }),
    );

    let mut plan = LocalLightPlan::default();
    if let Some(cfg) = shadows {
        assign_shadows(&mut candidates, cfg, previous, &mut plan);
    }
    for c in &candidates {
        if let Some(slot) = c.area
            && c.light.color_shadow[3] >= 0.0
        {
            let segments = match c.shadow {
                Some(ShadowShape::Area { segments, .. }) => segments,
                _ => 1,
            };
            plan.area_tiles.push((
                slot,
                c.light.color_shadow[3] as usize + 64 * (segments.max(1) - 1),
            ));
        }
    }
    plan.lights = candidates
        .into_iter()
        .filter(|c| c.area.is_none())
        .map(|c| c.light)
        .collect();
    plan
}

/// One shadowed light's faces at its chosen tile size.
#[derive(Clone, Debug)]
struct ChosenLight {
    candidate: usize,
    /// Tile edge of every face.
    size: u32,
    /// View-projection and field of view of each face.
    faces: Vec<(Mat4, f32)>,
}

/// The faces of a shadowed light rendered into tiles of `size` texels: each projection is
/// widened so a PCF kernel at the cone/face edge stays inside the tile.
fn shadow_faces(c: &Candidate, shape: ShadowShape, size: u32, pcf_radius: f32) -> Vec<(Mat4, f32)> {
    let margin = 2.0 * (pcf_radius.max(0.0) + 1.5) / size as f32;
    let near = shadow_near(c.range);
    let proj = |fov: f32| glam::camera::rh::proj::directx::perspective(fov, 1.0, near, c.range);
    let face = |dir: Vec3, fov: f32| (proj(fov) * look_to(c.position, dir), fov);
    match shape {
        ShadowShape::Point => CUBE_FACES
            .iter()
            .map(|d| face(*d, 2.0 * (1.0 + margin).atan()))
            .collect(),
        ShadowShape::Spot { direction, outer } => {
            let half = (outer.tan() * (1.0 + margin)).atan();
            vec![face(direction, (2.0 * half).min(170f32.to_radians()))]
        }
        ShadowShape::Area {
            normal,
            along,
            up,
            two_sided,
            segments,
        } => {
            let half = (AREA_SHADOW_HALF_ANGLE.tan() * (1.0 + margin)).atan();
            let fov = (2.0 * half).min(170f32.to_radians());
            // Each segment's centre; the tiles' x follows the light's width, y its height
            // (the shader stretches its kernel along them).
            let segments = segments.max(1);
            let centre =
                |i: usize| c.position + along * ((2 * i + 1) as f32 / segments as f32 - 1.0);
            let sides: &[f32] = if two_sided { &[1.0, -1.0] } else { &[1.0] };
            sides
                .iter()
                .flat_map(|side| {
                    (0..segments).map(move |i| {
                        let view =
                            glam::camera::rh::view::look_to_mat4(centre(i), normal * *side, up);
                        (proj(fov) * view, fov)
                    })
                })
                .collect()
        }
    }
}

/// Gives the most important shadow casters atlas tiles (in importance order) until the
/// light budget or the atlas runs out.
///
/// Each light's tile size follows its screen coverage ([`LocalShadowConfig::level_for`]);
/// when the atlas cannot hold that size any more, the light takes a smaller one, and only
/// when even the smallest does not fit does it go unshadowed (a spot light may still fit
/// after a point light did not).
///
/// Tile placement is stable: a light whose faces would show exactly what tiles of the
/// previous frame showed (`previous`: tile and the view-projection last rendered into it)
/// keeps those tiles, so the renderer can reuse their depth instead of rendering them again
/// (see `shadow_cache`). The other lights take free tiles, largest first; if the free space
/// is too fragmented for one of them, everything is placed again from an empty atlas.
fn assign_shadows(
    candidates: &mut [Candidate],
    cfg: &LocalShadowConfig,
    previous: &[(AtlasRect, Mat4)],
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
    let levels = cfg.levels();
    let mut allocator = AtlasAllocator::new(cfg.atlas, cfg.cell());
    let capacity = allocator.capacity();
    let was_rendered = |size: u32, view_proj: &Mat4| {
        previous
            .iter()
            .any(|(rect, vp)| rect.size == size && vp == view_proj)
    };
    let mut chosen: Vec<ChosenLight> = Vec::new();
    let (mut cells_used, mut tiles_used) = (0, 0);
    for i in order {
        if chosen.len() as u32 >= cfg.budget {
            break;
        }
        let c = candidates[i];
        let Some(full) = c.shadow else { continue };
        // A strip light that does not fit with its segments takes one view.
        let one_view = match full {
            ShadowShape::Area {
                normal,
                up,
                two_sided,
                segments,
                ..
            } if segments > 1 => Some(ShadowShape::Area {
                normal,
                along: Vec3::ZERO,
                up,
                two_sided,
                segments: 1,
            }),
            _ => None,
        };
        for shape in std::iter::once(full).chain(one_view) {
            let face_count = match shape {
                ShadowShape::Point => 6,
                ShadowShape::Spot { .. } => 1,
                ShadowShape::Area {
                    two_sided,
                    segments,
                    ..
                } => segments.max(1) * (1 + usize::from(two_sided)),
            };
            if tiles_used + face_count > MAX_SHADOW_TILES {
                continue;
            }
            // The size this light was rendered at last frame (its first face's view at
            // that size is in the previous tiles), for hysteresis.
            let previous_level = (0..levels).find(|&level| {
                let size = cfg.tile_size(level);
                shadow_faces(&c, shape, size, cfg.pcf_radius)
                    .first()
                    .is_some_and(|(vp, _)| was_rendered(size, vp))
            });
            let wanted =
                cfg.level_for(cfg.screen.sphere_pixels(c.center, c.radius), previous_level);
            let Some(level) = (wanted..levels).find(|&level| {
                cells_used + face_count as u32 * allocator.cells(cfg.tile_size(level)) <= capacity
            }) else {
                continue;
            };
            let size = cfg.tile_size(level);
            cells_used += face_count as u32 * allocator.cells(size);
            tiles_used += face_count;
            candidates[i].shadow = Some(shape);
            chosen.push(ChosenLight {
                candidate: i,
                size,
                faces: shadow_faces(&c, shape, size, cfg.pcf_radius),
            });
            break;
        }
    }

    let rects = place_tiles(&chosen, &mut allocator, previous);
    let atlas = cfg.atlas as f32;
    for (light, rects) in chosen.iter().zip(rects) {
        let Some(rects) = rects else { continue };
        let c = &candidates[light.candidate];
        let first = plan.tiles.len();
        for (&(view_proj, fov), rect) in light.faces.iter().zip(rects) {
            plan.tiles.push(GpuShadowTile {
                view_proj: view_proj.to_cols_array_2d(),
                // w: the projection's far and near planes (area light shadows linearize
                // depth for their penumbra).
                rect: [
                    rect.x as f32 / atlas,
                    rect.y as f32 / atlas,
                    rect.size as f32 / atlas,
                    c.range,
                ],
                params: [
                    2.0 * (fov * 0.5).tan() / rect.size as f32,
                    cfg.depth_bias,
                    cfg.normal_bias,
                    shadow_near(c.range),
                ],
            });
            plan.views.push(ShadowTileView {
                view_proj,
                frustum: Frustum::from_view_proj(&view_proj),
                light_position: c.position,
                light_range: c.range,
                rect,
            });
        }
        candidates[light.candidate].light.color_shadow[3] = first as f32;
    }
}

/// The atlas tiles of every chosen light's faces (see [`assign_shadows`]): lights whose
/// faces all match tiles of `previous` keep them, the rest take free tiles largest first;
/// when one does not fit, all are placed again on an empty atlas. `None`: the light could
/// not be placed even then (only possible when the atlas edge is not a power-of-two multiple
/// of the smallest tile), it goes unshadowed.
fn place_tiles(
    chosen: &[ChosenLight],
    allocator: &mut AtlasAllocator,
    previous: &[(AtlasRect, Mat4)],
) -> Vec<Option<Vec<AtlasRect>>> {
    let mut placed: Vec<Option<Vec<AtlasRect>>> = vec![None; chosen.len()];
    // Lights whose faces are all where they were keep them.
    for (slot, light) in placed.iter_mut().zip(chosen) {
        let mut kept = Vec::with_capacity(light.faces.len());
        for (vp, _) in &light.faces {
            let tile = previous
                .iter()
                .find(|(r, p)| r.size == light.size && p == vp)
                .map(|(r, _)| *r);
            match tile {
                Some(r) if allocator.reserve(&r) => kept.push(r),
                _ => break,
            }
        }
        if kept.len() == light.faces.len() {
            *slot = Some(kept);
        } else {
            for r in &kept {
                allocator.release(r);
            }
        }
    }
    // The others, largest tiles first.
    let mut rest: Vec<usize> = (0..chosen.len()).filter(|&i| placed[i].is_none()).collect();
    rest.sort_by(|&a, &b| chosen[b].size.cmp(&chosen[a].size).then(a.cmp(&b)));
    let fits = rest.iter().all(|&i| {
        let tiles: Option<Vec<AtlasRect>> = chosen[i]
            .faces
            .iter()
            .map(|_| allocator.allocate(chosen[i].size))
            .collect();
        placed[i] = tiles;
        placed[i].is_some()
    });
    if fits {
        return placed;
    }
    // Fragmented: place everything again, largest first.
    allocator.clear();
    let mut all: Vec<usize> = (0..chosen.len()).collect();
    all.sort_by(|&a, &b| chosen[b].size.cmp(&chosen[a].size).then(a.cmp(&b)));
    let mut placed = vec![None; chosen.len()];
    for i in all {
        let mut tiles = Vec::with_capacity(chosen[i].faces.len());
        for _ in &chosen[i].faces {
            match allocator.allocate(chosen[i].size) {
                Some(r) => tiles.push(r),
                None => break,
            }
        }
        if tiles.len() == chosen[i].faces.len() {
            placed[i] = Some(tiles);
        } else {
            for r in &tiles {
                allocator.release(r);
            }
        }
    }
    placed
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
            pcf_radius: 1.5,
            depth_bias: 1.0,
            normal_bias: 1.5,
            // A 90° camera at the origin, 1000 pixels high.
            screen: ScreenProjection {
                position: Vec3::ZERO,
                height: 1000.0,
                scale_y: 1.0,
                orthographic: false,
            },
        }
    }

    /// The tile edge of every shadowed light, in light order (`None`: unshadowed).
    fn tile_sizes(plan: &LocalLightPlan) -> Vec<Option<u32>> {
        plan.lights
            .iter()
            .map(|l| {
                let first = l.color_shadow[3];
                (first >= 0.0).then(|| plan.views[first as usize].rect.size)
            })
            .collect()
    }

    fn assert_disjoint(plan: &LocalLightPlan, atlas: u32) {
        for (i, a) in plan.views.iter().enumerate() {
            assert!(a.rect.x + a.rect.size <= atlas && a.rect.y + a.rect.size <= atlas);
            for b in &plan.views[i + 1..] {
                assert!(!a.rect.overlaps(&b.rect), "{:?} {:?}", a.rect, b.rect);
            }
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
        let plan = plan_local_lights(&lights, &[], &[], &frustum(), Vec3::ZERO, None, &[]);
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
            &[],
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
        let plan = plan_local_lights(
            &lights,
            &[],
            &[],
            &frustum(),
            Vec3::ZERO,
            Some(&config(2)),
            &[],
        );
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
        // Tiles are listed light by light, most important first; the GPU rectangles match
        // the render viewports.
        assert_eq!(plan.lights[3].color_shadow[3], 0.0);
        assert_eq!(plan.lights[0].color_shadow[3], 6.0);
        for (tile, view) in plan.tiles.iter().zip(&plan.views) {
            let r = view.rect;
            assert_eq!(
                tile.rect[..3],
                [
                    r.x as f32 / 2048.0,
                    r.y as f32 / 2048.0,
                    r.size as f32 / 2048.0
                ]
            );
            // Texel footprint at unit distance: the widened face's 2·tan(fov / 2) over the
            // tile's texels (tan(atan(1 + margin)) = 1 + margin, margin = 2 · (1.5 + 1.5)).
            let expected = 2.0 * (1.0 + 6.0 / r.size as f32) / r.size as f32;
            assert!(
                (tile.params[0] - expected).abs() < 1e-6,
                "{}",
                tile.params[0]
            );
        }
        assert_disjoint(&plan, 2048);
        // The light 5 m away covers ~440 pixels and gets the largest tile, the one 35 m away
        // ~57 pixels and the smallest.
        assert_eq!(tile_sizes(&plan), vec![Some(512), None, None, Some(128)]);
        // A zero budget shadows nothing.
        let none = plan_local_lights(
            &lights,
            &[],
            &[],
            &frustum(),
            Vec3::ZERO,
            Some(&config(0)),
            &[],
        );
        assert!(none.tiles.is_empty());
    }

    #[test]
    fn tile_sizes_follow_screen_coverage_with_hysteresis() {
        let cfg = config(8);
        assert_eq!(cfg.levels(), 3);
        assert_eq!(
            (cfg.cell(), cfg.tile_size(0), cfg.tile_size(2)),
            (128, 512, 128)
        );
        // At least as many texels as pixels covered, down to the smallest tile.
        assert_eq!(cfg.level_for(f32::INFINITY, None), 0);
        assert_eq!(cfg.level_for(2000.0, None), 0);
        assert_eq!(cfg.level_for(300.0, None), 0);
        assert_eq!(cfg.level_for(250.0, None), 1);
        assert_eq!(cfg.level_for(100.0, None), 2);
        assert_eq!(cfg.level_for(1.0, None), 2);
        assert_eq!(cfg.level_for(0.0, None), 2);
        assert_eq!(cfg.level_for(f32::NAN, None), 2);
        // Near a threshold the previous size stays (a quarter step either way).
        assert_eq!(cfg.level_for(250.0, Some(0)), 0);
        assert_eq!(cfg.level_for(200.0, Some(0)), 1);
        assert_eq!(cfg.level_for(270.0, Some(1)), 1);
        assert_eq!(cfg.level_for(330.0, Some(1)), 0);
        assert_eq!(cfg.level_for(110.0, Some(1)), 1);
        assert_eq!(cfg.level_for(1.0, Some(2)), 2);
        assert_eq!(cfg.level_for(5000.0, Some(2)), 0);
        // Small largest tiles have fewer sizes, never below 64 texels.
        let small = LocalShadowConfig { tile: 128, ..cfg };
        assert_eq!((small.levels(), small.cell()), (2, 64));
        assert_eq!(small.level_for(1.0, None), 1);
        let tiny = LocalShadowConfig { tile: 64, ..cfg };
        assert_eq!((tiny.levels(), tiny.tile_size(0)), (1, 64));
        // Screen coverage: inside the sphere is everything; orthographic ignores distance.
        let s = cfg.screen;
        assert_eq!(s.sphere_pixels(Vec3::ZERO, 1.0), f32::INFINITY);
        let far = s.sphere_pixels(Vec3::new(0.0, 0.0, -10.0), 1.0);
        assert!((far - 1000.0 / 99f32.sqrt()).abs() < 1e-3, "{far}");
        let ortho = ScreenProjection {
            orthographic: true,
            scale_y: 0.1,
            ..s
        };
        assert_eq!(ortho.sphere_pixels(Vec3::new(0.0, 0.0, -100.0), 2.0), 200.0);
    }

    #[test]
    fn full_atlases_shrink_less_important_tiles_before_dropping_shadows() {
        // 1024² atlas of 128-texel cells (64): a near point light wants six 512 tiles
        // (96 cells) and takes 256s; the spots behind it fill the rest.
        let cfg = LocalShadowConfig {
            atlas: 1024,
            ..config(8)
        };
        let p = PointLightDesc {
            cast_shadows: true,
            intensity: 100.0,
            range: 3.0,
            ..point(-2.0)
        };
        let s = SpotLightDesc {
            position: Vec3::new(0.0, 1.0, -3.0),
            direction: Vec3::NEG_Y,
            range: 3.0,
            cast_shadows: true,
            ..SpotLightDesc::default()
        };
        let spots = vec![s; 10];
        let plan = plan_local_lights(&[p], &spots, &[], &frustum(), Vec3::ZERO, Some(&cfg), &[]);
        let sizes = tile_sizes(&plan);
        assert_eq!(sizes[0], Some(256), "the point light shrank to fit");
        // 64 cells - 24: two spots at 512 (32 cells), two at 256 (8); the rest go
        // unshadowed.
        assert_eq!(
            &sizes[1..6],
            &[Some(512), Some(512), Some(256), Some(256), None]
        );
        let cells: u32 = plan.views.iter().map(|v| (v.rect.size / 128).pow(2)).sum();
        assert_eq!(cells, 64);
        assert_disjoint(&plan, 1024);
        // A smaller atlas: the point light's faces shrink further.
        let tight = LocalShadowConfig {
            atlas: 512,
            tile: 256,
            ..cfg
        };
        let plan = plan_local_lights(
            &[p],
            &[s, s],
            &[],
            &frustum(),
            Vec3::ZERO,
            Some(&tight),
            &[],
        );
        assert_eq!(tile_sizes(&plan), vec![Some(128), Some(256), Some(256)]);
        assert_disjoint(&plan, 512);
        // Room for four tiles only: the point light goes unshadowed, the spots still fit.
        let tiny = LocalShadowConfig {
            atlas: 128,
            tile: 64,
            ..cfg
        };
        let plan = plan_local_lights(&[p], &[s, s], &[], &frustum(), Vec3::ZERO, Some(&tiny), &[]);
        assert_eq!(tile_sizes(&plan), vec![None, Some(64), Some(64)]);
        assert_eq!(plan.tiles.len(), 2);
    }

    fn previous_tiles(plan: &LocalLightPlan) -> Vec<(AtlasRect, Mat4)> {
        plan.views.iter().map(|v| (v.rect, v.view_proj)).collect()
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
        let plan = |lights: &[PointLightDesc], camera: Vec3, previous: &[(AtlasRect, Mat4)]| {
            let cfg = LocalShadowConfig {
                screen: ScreenProjection {
                    position: camera,
                    ..cfg.screen
                },
                ..cfg
            };
            plan_local_lights(lights, &[], &[], &frustum(), camera, Some(&cfg), previous)
        };
        let rects = |plan: &LocalLightPlan, first: usize| -> Vec<AtlasRect> {
            plan.views[first..first + 6]
                .iter()
                .map(|v| v.rect)
                .collect()
        };
        let first = plan(&[a, b], Vec3::ZERO, &[]);
        assert_eq!(first.lights[0].color_shadow[3], 0.0);
        assert_eq!(first.lights[1].color_shadow[3], 6.0);
        let (a_tiles, b_tiles) = (rects(&first, 0), rects(&first, 6));
        // Brighter, `b` becomes the most important light (listed first), but both keep
        // their tiles and sizes.
        let bright_b = PointLightDesc {
            intensity: 100.0,
            ..b
        };
        let brighter = plan(&[a, bright_b], Vec3::ZERO, &previous_tiles(&first));
        assert_eq!(brighter.lights[1].color_shadow[3], 0.0);
        assert_eq!(brighter.lights[0].color_shadow[3], 6.0);
        assert_eq!(rects(&brighter, 0), b_tiles);
        assert_eq!(rects(&brighter, 6), a_tiles);
        // A light that moved takes free tiles; the unchanged one stays put.
        let a2 = PointLightDesc {
            position: Vec3::new(0.0, 0.0, -4.5),
            ..a
        };
        let next = plan(&[a2, b], Vec3::ZERO, &previous_tiles(&first));
        assert_eq!(rects(&next, 6), b_tiles);
        assert!(rects(&next, 0).iter().all(|r| !b_tiles.contains(r)));
        assert_disjoint(&next, 2048);
        // Alone, `a` keeps its tiles; the list is compact.
        let only_a = plan(&[a], Vec3::ZERO, &previous_tiles(&first));
        assert_eq!(only_a.lights[0].color_shadow[3], 0.0);
        assert_eq!(only_a.tiles.len(), 6);
        assert_eq!(rects(&only_a, 0), a_tiles);
        // `a` covers ~258 pixels, just over half its 512 tile. A little further away it
        // would take a 256 tile, but within the hysteresis keeps its size; further still it
        // shrinks.
        assert_eq!(a_tiles[0].size, 512);
        let away = plan(&[a], Vec3::new(0.0, 0.0, 0.2), &previous_tiles(&only_a));
        assert_eq!(rects(&away, 0), a_tiles);
        let gone = plan(&[a], Vec3::new(0.0, 0.0, 3.0), &previous_tiles(&only_a));
        assert_eq!(gone.views[0].rect.size, 256);
        // The camera inside the light's sphere takes the largest tile.
        let inside = plan(&[b], Vec3::new(0.0, 0.0, -7.5), &previous_tiles(&first));
        assert_eq!(inside.views[0].rect.size, 512);
    }

    #[test]
    fn fragmented_atlases_are_packed_again() {
        let m = |x: f32| Mat4::from_translation(Vec3::splat(x));
        let light = |candidate: usize, size: u32, faces: usize, base: f32| ChosenLight {
            candidate,
            size,
            faces: (0..faces).map(|i| (m(base + i as f32), 1.0)).collect(),
        };
        let spot = light(0, 256, 1, 1.0);
        let big = light(1, 512, 1, 10.0);
        // A 1024 atlas of 256 cells: a spot kept from last frame blocks one 512 block.
        let kept = AtlasRect {
            x: 256,
            y: 0,
            size: 256,
        };
        let previous = vec![(kept, m(1.0))];
        let mut allocator = AtlasAllocator::new(1024, 256);
        let placed = place_tiles(&[spot.clone(), big.clone()], &mut allocator, &previous);
        assert_eq!(placed[0].as_ref().unwrap()[0], kept, "kept");
        let big_tile = AtlasRect {
            x: 512,
            y: 0,
            size: 512,
        };
        assert_eq!(placed[1].as_ref().unwrap()[0], big_tile);
        // Two kept spots in different 512 blocks leave room for two big tiles, not three
        // (though the area fits): everything is placed again, big tiles first.
        let other = AtlasRect {
            x: 512,
            y: 512,
            size: 256,
        };
        let previous = vec![(kept, m(1.0)), (other, m(2.0))];
        let mut chosen = vec![spot.clone(), light(4, 256, 1, 2.0)];
        chosen.extend((0..3).map(|i| light(i + 1, 512, 1, 10.0 + i as f32)));
        let mut allocator = AtlasAllocator::new(1024, 256);
        let placed: Vec<AtlasRect> = place_tiles(&chosen, &mut allocator, &previous)
            .into_iter()
            .map(|p| p.unwrap()[0])
            .collect();
        assert_eq!(placed[2].size, 512);
        assert_eq!(
            placed[2],
            AtlasRect {
                x: 0,
                y: 0,
                size: 512
            }
        );
        assert_eq!(
            placed[0],
            AtlasRect {
                x: 512,
                y: 512,
                size: 256
            }
        );
        for (i, a) in placed.iter().enumerate() {
            for b in &placed[i + 1..] {
                assert!(!a.overlaps(b));
            }
        }
    }

    #[test]
    fn shadow_tiles_project_the_light_volume() {
        let s = SpotLightDesc {
            position: Vec3::new(0.0, 4.0, -6.0),
            direction: Vec3::NEG_Y,
            range: 10.0,
            ..SpotLightDesc::default()
        };
        let plan = plan_local_lights(
            &[],
            &[s],
            &[],
            &frustum(),
            Vec3::ZERO,
            Some(&config(4)),
            &[],
        );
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
        let plan = plan_local_lights(
            &[p],
            &[],
            &[],
            &frustum(),
            Vec3::ZERO,
            Some(&config(4)),
            &[],
        );
        for dir in CUBE_FACES {
            let target = Vec3::new(0.0, 0.0, -5.0) + dir * 0.5;
            let covered = plan.views.iter().any(|v| {
                let q = v.view_proj.project_point3(target);
                q.x.abs() <= 1.0 && q.y.abs() <= 1.0 && (0.0..=1.0).contains(&q.z)
            });
            assert!(covered, "{dir}");
        }
    }

    fn area(slot: usize, z: f32, two_sided: bool) -> AreaShadowRequest {
        AreaShadowRequest {
            slot,
            position: Vec3::new(0.0, 3.0, z),
            normal: Vec3::NEG_Y,
            // right × up = −Y.
            right: Vec3::X * 0.5,
            up: Vec3::Z * 0.5,
            disc: false,
            two_sided,
            reach: 8.0,
            color: Vec3::splat(10.0),
        }
    }

    #[test]
    fn area_lights_take_one_tile_per_face_and_are_not_local_lights() {
        let p = PointLightDesc {
            cast_shadows: true,
            ..point(-5.0)
        };
        let areas = [area(3, -4.0, false), area(7, -6.0, true)];
        let plan = plan_local_lights(
            &[p],
            &[],
            &areas,
            &frustum(),
            Vec3::ZERO,
            Some(&config(8)),
            &[],
        );
        // Only the point light is a local light; it and both area lights are shadowed.
        assert_eq!(plan.lights.len(), 1);
        assert!(plan.lights[0].color_shadow[3] >= 0.0);
        assert_eq!(plan.views.len(), 6 + 1 + 2);
        assert_eq!(plan.area_tiles.len(), 2);
        assert_disjoint(&plan, 2048);
        let tiles: std::collections::HashMap<usize, usize> =
            plan.area_tiles.iter().copied().collect();
        // The one-sided light looks along its normal: the floor below its centre projects
        // to the middle of its tile.
        let below = Vec3::new(0.0, 0.0, -4.0);
        let q = plan.views[tiles[&3]].view_proj.project_point3(below);
        assert!(
            q.truncate().length() < 1e-4 && q.z > 0.0 && q.z < 1.0,
            "{q}"
        );
        // 75° off the normal is still inside the tile, above the light is not.
        let slanted = Vec3::new(0.0, 3.0, -4.0)
            + Vec3::new(75f32.to_radians().sin(), -75f32.to_radians().cos(), 0.0) * 2.0;
        let q = plan.views[tiles[&3]].view_proj.project_point3(slanted);
        assert!(q.x.abs() < 1.0, "{q}");
        // The two-sided light's second tile looks up.
        let first = tiles[&7];
        let above = Vec3::new(0.0, 5.0, -6.0);
        let q = plan.views[first + 1].view_proj.project_point3(above);
        assert!(
            q.truncate().length() < 1e-4 && q.z > 0.0 && q.z < 1.0,
            "{q}"
        );
        // Each tile carries its projection's depth range (for the penumbra estimate).
        let tile = plan.tiles[first];
        assert_eq!(tile.rect[3], 8.0);
        assert_eq!(tile.params[3], shadow_near(8.0));
        // Nothing is shadowed without the shadow configuration.
        let none = plan_local_lights(&[p], &[], &areas, &frustum(), Vec3::ZERO, None, &[]);
        assert!(none.area_tiles.is_empty() && none.views.is_empty());
    }

    #[test]
    fn area_lights_share_the_shadow_budget_and_skip_bad_values() {
        let near = area(0, -3.0, false);
        let far = area(1, -80.0, false);
        let mut bad = area(2, -2.0, false);
        bad.normal = Vec3::ZERO;
        let mut dark = area(3, -2.0, false);
        dark.reach = f32::NAN;
        let p = PointLightDesc {
            cast_shadows: true,
            ..point(-20.0)
        };
        // A budget of two lights: the near area light and the point light win.
        let plan = plan_local_lights(
            &[p],
            &[],
            &[far, near, bad, dark],
            &frustum(),
            Vec3::ZERO,
            Some(&config(2)),
            &[],
        );
        assert_eq!(plan.area_tiles.len(), 1);
        assert_eq!(plan.area_tiles[0].0, 0);
        assert!(plan.lights[0].color_shadow[3] >= 0.0);
    }

    #[test]
    fn strips_are_cut_into_segments_of_at_most_two_to_one() {
        assert_eq!(area_segments(0.5, 0.5, false), 1);
        assert_eq!(area_segments(1.0, 0.5, false), 1);
        assert_eq!(area_segments(1.5, 0.5, false), 2);
        assert_eq!(area_segments(0.5, 1.5, false), 2);
        assert_eq!(area_segments(4.0, 0.5, false), 4);
        assert_eq!(area_segments(40.0, 0.01, false), AREA_MAX_SEGMENTS);
        // A line light, a disc and nonsense.
        assert_eq!(area_segments(2.0, 0.0, false), AREA_MAX_SEGMENTS);
        assert_eq!(area_segments(4.0, 0.5, true), 1);
        assert_eq!(area_segments(f32::NAN, 0.5, false), 1);
        assert_eq!(area_segments(f32::INFINITY, 0.5, false), 1);
        assert_eq!(area_segments(0.0, 0.0, false), 1);
    }

    #[test]
    fn strip_lights_take_a_tile_per_segment_turned_along_the_strip() {
        // A 4 × 0.5 strip along X, 3 m above the floor.
        let strip = AreaShadowRequest {
            right: Vec3::X * 2.0,
            up: Vec3::Z * 0.25,
            ..area(5, -4.0, true)
        };
        let plan = plan_local_lights(
            &[],
            &[],
            &[strip],
            &frustum(),
            Vec3::ZERO,
            Some(&config(8)),
            &[],
        );
        // Four segments, front then back faces, and the count encoded with the first tile.
        assert_eq!(plan.views.len(), 8);
        assert_disjoint(&plan, 2048);
        assert_eq!(plan.area_tiles.len(), 1);
        let (slot, code) = plan.area_tiles[0];
        assert_eq!(slot, 5);
        let (first, segments) = (code % 64, code / 64 + 1);
        assert_eq!(segments, 4);
        for i in 0..4 {
            // The floor below each segment's centre is the middle of its front tile, the
            // ceiling above it the middle of its back tile.
            let x = -1.5 + i as f32;
            let below = Vec3::new(x, 0.0, -4.0);
            let front = plan.views[first + i].view_proj;
            let q = front.project_point3(below);
            assert!(
                q.truncate().length() < 1e-4 && q.z > 0.0 && q.z < 1.0,
                "{i}: {q}"
            );
            let above = Vec3::new(x, 6.0, -4.0);
            let q = plan.views[first + 4 + i].view_proj.project_point3(above);
            assert!(
                q.truncate().length() < 1e-4 && q.z > 0.0 && q.z < 1.0,
                "{i}: {q}"
            );
            // The tile's x follows the strip, its y the strip's width.
            let along = front.project_point3(below + Vec3::X * 0.5) - front.project_point3(below);
            let across = front.project_point3(below + Vec3::Z * 0.5) - front.project_point3(below);
            assert!(along.x.abs() > 0.01 && along.y.abs() < 1e-5, "{along}");
            assert!(across.y.abs() > 0.01 && across.x.abs() < 1e-5, "{across}");
        }
        // Square lights and discs keep one view per face.
        let square = plan_local_lights(
            &[],
            &[],
            &[AreaShadowRequest {
                disc: true,
                ..strip
            }],
            &frustum(),
            Vec3::ZERO,
            Some(&config(8)),
            &[],
        );
        assert_eq!(square.views.len(), 2);
        assert!(square.area_tiles[0].1 < 64);
    }

    #[test]
    fn strip_lights_fall_back_to_one_view_when_the_tiles_run_out() {
        // Ten shadowed point lights take 60 of the 64 tiles (in an atlas large enough for
        // all); the farther two-sided strip needs 8 and takes one view per face instead of
        // going unshadowed.
        let points: Vec<PointLightDesc> = (0..10)
            .map(|i| PointLightDesc {
                cast_shadows: true,
                ..point(-2.0 - i as f32)
            })
            .collect();
        let strip = AreaShadowRequest {
            right: Vec3::X * 2.0,
            up: Vec3::Z * 0.25,
            color: Vec3::splat(0.01),
            ..area(0, -40.0, true)
        };
        let plan = plan_local_lights(
            &points,
            &[],
            &[strip],
            &frustum(),
            Vec3::ZERO,
            Some(&LocalShadowConfig {
                atlas: 8192,
                ..config(16)
            }),
            &[],
        );
        assert!(plan.lights.iter().all(|l| l.color_shadow[3] >= 0.0));
        assert_eq!(plan.area_tiles.len(), 1);
        assert_eq!(plan.views.len(), 60 + 2);
        assert!(
            plan.area_tiles[0].1 < 64,
            "one segment: {:?}",
            plan.area_tiles
        );
        assert_disjoint(&plan, 8192);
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
