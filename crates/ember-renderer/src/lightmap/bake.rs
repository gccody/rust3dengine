//! The lightmap bake: a CPU path tracer over the static scene.
//!
//! **What a lightmap holds.** Lights stay real time (their direct light and shadows are
//! drawn every frame, so they can still be moved, dimmed and switched); the lightmap
//! replaces what the shader otherwise takes from irradiance volumes, reflection probes'
//! irradiance and the sky: the *indirect diffuse* light arriving at each texel, as
//! irradiance / π (the convention of the volumes, so a texel open to a uniform sky of
//! radiance `L` holds `L`). That is the sky, shadowed by the level (contact shading, dark
//! interiors), light of the lamps and the sun bounced off walls and floors (one to
//! [`LightmapBakeSettings::bounces`] times), and the glow of emissive surfaces.
//!
//! **Steps.**
//! 1. Every mesh goes to world space; the triangles of all of them (lightmapped or not)
//!    make one [`Bvh`].
//! 2. Lightmapped meshes are cut into charts and packed into pages ([`super::uv`]).
//! 3. Each chart triangle is rasterized in texel space, conservatively (texels a triangle
//!    only grazes take the nearest point of it), giving every texel a position and normal.
//! 4. Per texel, [`LightmapBakeSettings::samples`] cosine-distributed rays (a rotated
//!    R2 sequence per texel, so the result is deterministic) gather radiance: the sky where
//!    they escape, and at surfaces their emission plus direct light from every light
//!    (shadow rays, the forward shader's falloff and cone) times the surface's albedo / π,
//!    continuing in a new direction until the bounces run out (Russian roulette after the
//!    second).
//! 5. A texel whose short rays mostly hit back faces lies inside geometry (a floor under a
//!    wall standing on it): it is dropped and filled from its neighbours, which stops
//!    light leaking from behind walls.
//! 6. An edge-aware à-trous filter (three passes, guided by chart, position and normal)
//!    removes the remaining noise; charts are then dilated into their padding so bilinear
//!    filtering never reads black.
//!
//! Besides the colour each texel records the luminance-weighted mean direction the light
//! came from (its length says how directional it is), which lets normal maps shade baked
//! light (see `sample_lightmap` in `mesh.wgsl`).
//!
//! The work is spread over all cores (rayon) and checks [`BakeControl`] between rows, so
//! a host can show progress and cancel. Light textures (IES profiles, cookies) and area
//! lights are not part of the bake.

use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use glam::{Mat3, Mat4, Vec2, Vec3};
use rayon::prelude::*;

use super::trace::Bvh;
use super::uv::{PackObject, build_charts, chart_texels, pack_atlas};
use super::{
    LightmapData, LightmapError, LightmapMesh, LightmapPage, encode_direction, encode_rgb9e5,
};
use crate::MeshData;
use crate::frame::{DirectionalLightDesc, FrameDesc, PointLightDesc, SpotLightDesc};

/// Padding (texels) around every chart.
pub const CHART_PADDING: u32 = 2;
/// Largest page size.
pub const MAX_PAGE_SIZE: u32 = 4096;
/// Most samples per texel.
pub const MAX_SAMPLES: u32 = 4096;
/// Most bounces.
pub const MAX_BOUNCES: u32 = 8;
/// Most texels a bake may produce (64 pages of 2048²).
pub const MAX_TEXELS: u64 = 64 * 2048 * 2048;

/// How a bake samples the scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightmapBakeSettings {
    /// Lightmap texels per metre of surface (each mesh scales it by its own factor).
    pub texels_per_meter: f32,
    /// Width and height of a page in texels.
    pub page_size: u32,
    /// Rays per texel.
    pub samples: u32,
    /// Surface interactions a ray may have (1: light bounced once).
    pub bounces: u32,
    /// Filters the noise after tracing.
    pub denoise: bool,
}

impl Default for LightmapBakeSettings {
    fn default() -> Self {
        Self {
            texels_per_meter: 8.0,
            page_size: 1024,
            samples: 128,
            bounces: 3,
            denoise: true,
        }
    }
}

impl LightmapBakeSettings {
    /// The settings clamped to their valid ranges (non-finite values become defaults).
    #[must_use]
    pub fn sanitized(self) -> Self {
        let d = Self::default();
        Self {
            texels_per_meter: if self.texels_per_meter.is_finite() {
                self.texels_per_meter.clamp(0.05, 1024.0)
            } else {
                d.texels_per_meter
            },
            page_size: self.page_size.clamp(64, MAX_PAGE_SIZE),
            samples: self.samples.clamp(1, MAX_SAMPLES),
            bounces: self.bounces.clamp(1, MAX_BOUNCES),
            denoise: self.denoise,
        }
    }
}

/// One mesh of the baked scene.
#[derive(Clone, Debug)]
pub struct BakeMesh {
    /// The caller's identity of this mesh (kept in [`LightmapMesh::id`]).
    pub id: u64,
    /// The caller's fingerprint of what was baked (kept in [`LightmapMesh::key`]).
    pub key: u64,
    /// Object-space geometry (rigid; skinning and morph targets are ignored).
    pub mesh: MeshData,
    /// Object-to-world transform.
    pub transform: Mat4,
    /// Diffuse reflectance (linear RGB, each channel below 1).
    pub albedo: Vec3,
    /// Emitted radiance (linear RGB).
    pub emissive: Vec3,
    /// Both faces reflect light (otherwise rays reaching a back face stop there).
    pub double_sided: bool,
    /// Gets lightmap texels. `false`: it only blocks and bounces light.
    pub lightmapped: bool,
    /// Multiplies [`LightmapBakeSettings::texels_per_meter`] for this mesh.
    pub scale: f32,
}

/// A light as the bake sees it: colour already multiplied by intensity, as the forward
/// shader receives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BakeLight {
    /// Parallel light travelling along `direction` (unit).
    Directional {
        /// Direction the light travels.
        direction: Vec3,
        /// Illuminance (RGB).
        color: Vec3,
    },
    /// A point light (inverse-square falloff windowed to `range`).
    Point {
        /// Position.
        position: Vec3,
        /// Intensity (RGB).
        color: Vec3,
        /// Distance where the light reaches zero.
        range: f32,
    },
    /// A spot light: a point light inside a cone.
    Spot {
        /// Position.
        position: Vec3,
        /// Unit cone axis.
        direction: Vec3,
        /// Intensity along the axis (RGB).
        color: Vec3,
        /// Distance where the light reaches zero.
        range: f32,
        /// `1 / (cos inner − cos outer)`.
        cone_scale: f32,
        /// `−cos outer × cone_scale`.
        cone_offset: f32,
    },
}

impl BakeLight {
    /// The lights of a frame: the sun, the other directional lights, point and spot lights
    /// (invalid ones dropped, like the forward shader's).
    #[must_use]
    pub fn from_frame(frame: &FrameDesc<'_>) -> Vec<Self> {
        let mut out = Vec::new();
        let directional = |l: &DirectionalLightDesc| {
            let color = light_color(l.color, l.intensity)?;
            let direction = l.direction.try_normalize()?;
            Some(Self::Directional { direction, color })
        };
        out.extend(frame.sun.as_ref().and_then(directional));
        out.extend(frame.directional_lights.iter().filter_map(directional));
        out.extend(frame.point_lights.iter().filter_map(|l: &PointLightDesc| {
            let color = light_color(l.color, l.intensity)?;
            (l.position.is_finite() && l.range.is_finite() && l.range > 0.0).then_some(
                Self::Point {
                    position: l.position,
                    color,
                    range: l.range,
                },
            )
        }));
        out.extend(frame.spot_lights.iter().filter_map(|l: &SpotLightDesc| {
            let color = light_color(l.color, l.intensity)?;
            let direction = l.direction.try_normalize()?;
            if !(l.position.is_finite() && l.range.is_finite() && l.range > 0.0) {
                return None;
            }
            let (inner, outer) = l.cone_angles();
            let scale = 1.0 / (inner.cos() - outer.cos()).max(1e-4);
            Some(Self::Spot {
                position: l.position,
                direction,
                color,
                range: l.range,
                cone_scale: scale,
                cone_offset: -outer.cos() * scale,
            })
        }));
        out
    }
}

fn light_color(color: Vec3, intensity: f32) -> Option<Vec3> {
    (color.is_finite() && intensity.is_finite() && intensity > 0.0)
        .then(|| crate::uniforms::clamp_radiance(color.max(Vec3::ZERO) * intensity))
}

/// Sky radiance by direction: an equirectangular map in world directions (see
/// [`Self::direction`]), sampled bilinearly.
#[derive(Clone, Debug, PartialEq)]
pub struct SkyMap {
    /// Texels across (longitude).
    pub width: u32,
    /// Texels down (latitude, +Y first).
    pub height: u32,
    /// Linear RGB radiance, rows top to bottom.
    pub texels: Vec<Vec3>,
}

impl SkyMap {
    /// The same radiance in every direction.
    #[must_use]
    pub fn uniform(radiance: Vec3) -> Self {
        Self {
            width: 1,
            height: 1,
            texels: vec![radiance],
        }
    }

    /// The world direction at the centre of texel coordinates `uv` (each in `[0, 1]`):
    /// `u` runs around +Y starting at −Z, `v` from +Y (0) to −Y (1).
    #[must_use]
    pub fn direction(uv: Vec2) -> Vec3 {
        let phi = (uv.x - 0.5) * 2.0 * PI;
        let theta = uv.y * PI;
        Vec3::new(
            theta.sin() * phi.sin(),
            theta.cos(),
            -theta.sin() * phi.cos(),
        )
    }

    /// Radiance arriving from unit direction `dir`.
    #[must_use]
    pub fn radiance(&self, dir: Vec3) -> Vec3 {
        let (w, h) = (self.width as usize, self.height as usize);
        if w == 0 || h == 0 || self.texels.len() != w * h {
            return Vec3::ZERO;
        }
        if w * h == 1 {
            return self.texels[0];
        }
        let u = dir.x.atan2(-dir.z) / (2.0 * PI) + 0.5;
        let v = dir.y.clamp(-1.0, 1.0).acos() / PI;
        let x = u * w as f32 - 0.5;
        let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |xi: i64, yi: i64| {
            let xi = xi.rem_euclid(w as i64) as usize;
            let yi = (yi.clamp(0, h as i64 - 1)) as usize;
            self.texels[yi * w + xi]
        };
        let (xi, yi) = (x0 as i64, y0 as i64);
        let top = at(xi, yi).lerp(at(xi + 1, yi), fx);
        let bottom = at(xi, yi + 1).lerp(at(xi + 1, yi + 1), fx);
        let c = top.lerp(bottom, fy);
        if c.is_finite() {
            c.max(Vec3::ZERO)
        } else {
            Vec3::ZERO
        }
    }
}

/// Everything a bake reads.
#[derive(Clone, Debug)]
pub struct LightmapBakeInput {
    /// The static scene.
    pub meshes: Vec<BakeMesh>,
    /// Lights.
    pub lights: Vec<BakeLight>,
    /// Sky radiance (with the scene's image-based light tint and intensity applied).
    pub sky: SkyMap,
    /// Sampling settings.
    pub settings: LightmapBakeSettings,
}

/// Progress and cancellation of a running bake, shared with the thread that runs it.
#[derive(Debug, Default)]
pub struct BakeControl {
    done: AtomicU64,
    total: AtomicU64,
    cancel: AtomicBool,
}

impl BakeControl {
    /// Texel rows traced so far and in all.
    #[must_use]
    pub fn progress(&self) -> (u64, u64) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    /// Asks the bake to stop (it returns [`LightmapError::Cancelled`] soon after).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Whether [`Self::cancel`] was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// A mesh in world space, ready for tracing.
struct WorldMesh {
    normals: Vec<Vec3>,
    albedo: Vec3,
    emissive: Vec3,
    double_sided: bool,
}

/// Triangle → (mesh, its three vertices) for shading hits.
struct TriRef {
    mesh: u32,
    v: [u32; 3],
}

/// The traced scene.
struct Scene<'a> {
    bvh: Bvh,
    tris: Vec<TriRef>,
    meshes: Vec<WorldMesh>,
    lights: &'a [BakeLight],
    sky: &'a SkyMap,
    bounces: u32,
}

/// One texel's surface point.
#[derive(Clone, Copy, Debug)]
struct Texel {
    position: Vec3,
    normal: Vec3,
    geo_normal: Vec3,
    /// Global chart id + 1 (0: no surface).
    chart: u32,
    /// The centre lies on the triangle (conservative texels only graze one).
    exact: bool,
    /// World size of a texel.
    size: f32,
}

const EMPTY: Texel = Texel {
    position: Vec3::ZERO,
    normal: Vec3::Y,
    geo_normal: Vec3::Y,
    chart: 0,
    exact: false,
    size: 0.0,
};

/// Bakes the scene's lightmaps (see the module docs).
///
/// # Errors
/// [`LightmapError::Cancelled`] when `control` was cancelled, [`LightmapError::Invalid`]
/// when no mesh is lightmapped or a mesh is malformed, [`LightmapError::TooLarge`] when
/// the atlas would exceed [`MAX_TEXELS`].
pub fn bake_lightmaps(
    input: &LightmapBakeInput,
    control: &BakeControl,
) -> Result<LightmapData, LightmapError> {
    let settings = input.settings.sanitized();
    let page_size = settings.page_size;
    // World-space geometry.
    let mut triangles: Vec<[Vec3; 3]> = Vec::new();
    let mut tris = Vec::new();
    let mut world = Vec::with_capacity(input.meshes.len());
    let mut world_positions: Vec<Vec<Vec3>> = Vec::with_capacity(input.meshes.len());
    for (index, m) in input.meshes.iter().enumerate() {
        m.mesh
            .validate()
            .map_err(|e| LightmapError::Invalid(format!("mesh {}: {e}", m.id)))?;
        if !m.transform.is_finite() {
            return Err(LightmapError::Invalid(format!(
                "mesh {}: non-finite transform",
                m.id
            )));
        }
        let normal_matrix = normal_matrix(&m.transform);
        let positions: Vec<Vec3> = m
            .mesh
            .vertices
            .iter()
            .map(|v| m.transform.transform_point3(Vec3::from_array(v.position)))
            .collect();
        let normals: Vec<Vec3> = m
            .mesh
            .vertices
            .iter()
            .map(|v| (normal_matrix * Vec3::from_array(v.normal)).normalize_or(Vec3::Y))
            .collect();
        for t in m.mesh.indices.as_chunks::<3>().0.iter() {
            let v = [t[0], t[1], t[2]];
            triangles.push(v.map(|i| positions[i as usize]));
            tris.push(TriRef {
                mesh: index as u32,
                v,
            });
        }
        let clamp01 = |c: Vec3| {
            if c.is_finite() {
                c.clamp(Vec3::ZERO, Vec3::splat(0.98))
            } else {
                Vec3::splat(0.5)
            }
        };
        world.push(WorldMesh {
            normals,
            albedo: clamp01(m.albedo),
            emissive: if m.emissive.is_finite() {
                crate::uniforms::clamp_radiance(m.emissive.max(Vec3::ZERO))
            } else {
                Vec3::ZERO
            },
            double_sided: m.double_sided,
        });
        world_positions.push(positions);
    }
    let lightmapped: Vec<usize> = (0..input.meshes.len())
        .filter(|&i| input.meshes[i].lightmapped && !input.meshes[i].mesh.indices.is_empty())
        .collect();
    if lightmapped.is_empty() {
        return Err(LightmapError::Invalid(
            "no mesh is lightmapped (turn on Lightmapped on the static meshes)".into(),
        ));
    }
    // Charts and atlas.
    let charts: Vec<_> = lightmapped
        .iter()
        .map(|&i| build_charts(&world_positions[i], &input.meshes[i].mesh.indices))
        .collect();
    let pack: Vec<PackObject> = lightmapped
        .iter()
        .zip(&charts)
        .map(|(&i, c)| {
            let scale = input.meshes[i].scale;
            let scale = if scale.is_finite() && scale > 0.0 {
                scale.clamp(0.01, 100.0)
            } else {
                1.0
            };
            PackObject {
                sizes: c.sizes.clone(),
                density: settings.texels_per_meter * scale,
            }
        })
        .collect();
    let atlas = pack_atlas(&pack, page_size, CHART_PADDING);
    let texels_per_page = u64::from(page_size) * u64::from(page_size);
    if u64::from(atlas.pages) * texels_per_page > MAX_TEXELS {
        return Err(LightmapError::TooLarge(format!(
            "{} pages of {page_size}² texels; lower the texel density or a mesh's scale in lightmap",
            atlas.pages
        )));
    }
    // Output meshes and their UVs; chart ids are global (+1, 0 is empty).
    let mut meshes_out = Vec::with_capacity(lightmapped.len());
    let mut chart_base = 1u32;
    let mut uv_of: Vec<Vec<Vec2>> = Vec::with_capacity(lightmapped.len());
    for ((&i, c), placed) in lightmapped.iter().zip(&charts).zip(&atlas.objects) {
        let src = &input.meshes[i];
        let uvs: Vec<Vec2> = c
            .local
            .iter()
            .zip(&c.chart)
            .map(|(l, &chart)| {
                let o = placed.origins[chart as usize];
                (Vec2::new(o[0] as f32, o[1] as f32) + *l * placed.density) / page_size as f32
            })
            .collect();
        let mesh = MeshData {
            vertices: c
                .source_vertex
                .iter()
                .map(|&v| src.mesh.vertices[v as usize])
                .collect(),
            indices: c.indices.clone(),
            skin: None,
            morph_targets: Vec::new(),
        };
        let texels = c
            .sizes
            .iter()
            .map(|s| {
                let [w, h] = chart_texels(*s, placed.density);
                w * h
            })
            .sum();
        meshes_out.push(LightmapMesh {
            id: src.id,
            key: src.key,
            page: placed.page,
            source_index_count: src.mesh.indices.len() as u32,
            mesh,
            uvs: uvs.iter().map(|u| u.to_array()).collect(),
            texels,
        });
        uv_of.push(uvs);
        chart_base += c.sizes.len() as u32;
    }
    let _ = chart_base;
    // Texel G-buffers.
    let mut gbuffers = vec![vec![EMPTY; texels_per_page as usize]; atlas.pages as usize];
    let mut chart_offset = 1u32;
    for (k, &i) in lightmapped.iter().enumerate() {
        let c = &charts[k];
        let placed = &atlas.objects[k];
        let texel_size = 1.0 / placed.density.max(1e-6);
        let positions = &world_positions[i];
        let normals = &world[i].normals;
        let page = &mut gbuffers[placed.page as usize];
        for t in c.indices.as_chunks::<3>().0.iter() {
            let corner = |j: usize| {
                let v = t[j] as usize;
                let s = c.source_vertex[v] as usize;
                (uv_of[k][v] * page_size as f32, positions[s], normals[s])
            };
            let chart = chart_offset + c.chart[t[0] as usize];
            rasterize(
                page,
                page_size,
                [corner(0), corner(1), corner(2)],
                chart,
                texel_size,
            );
        }
        chart_offset += c.sizes.len() as u32;
    }
    if control.is_cancelled() {
        return Err(LightmapError::Cancelled);
    }
    let scene = Scene {
        bvh: Bvh::build(&triangles),
        tris,
        meshes: world,
        lights: &input.lights,
        sky: &input.sky,
        bounces: settings.bounces,
    };
    control.done.store(0, Ordering::Relaxed);
    control.total.store(
        u64::from(atlas.pages) * u64::from(page_size),
        Ordering::Relaxed,
    );
    let mut pages = Vec::with_capacity(gbuffers.len());
    for (page_index, gbuffer) in gbuffers.iter().enumerate() {
        let rows: Vec<Vec<(Vec3, Vec3, bool)>> = (0..page_size as usize)
            .into_par_iter()
            .map(|y| {
                if control.is_cancelled() {
                    return Vec::new();
                }
                let row = (0..page_size as usize)
                    .map(|x| {
                        let index = y * page_size as usize + x;
                        let texel = &gbuffer[index];
                        if texel.chart == 0 {
                            return (Vec3::ZERO, Vec3::ZERO, false);
                        }
                        let seed = hash(index as u32 ^ hash(page_index as u32 + 0x9e37));
                        trace_texel(&scene, texel, settings.samples, seed)
                    })
                    .collect();
                control.done.fetch_add(1, Ordering::Relaxed);
                row
            })
            .collect();
        if control.is_cancelled() {
            return Err(LightmapError::Cancelled);
        }
        let mut light: Vec<(Vec3, Vec3, bool)> = rows.into_iter().flatten().collect();
        if settings.denoise {
            denoise(&mut light, gbuffer, page_size as usize);
        }
        dilate(
            &mut light,
            page_size as usize,
            CHART_PADDING as usize * 2 + 4,
        );
        pages.push(LightmapPage {
            irradiance: light.iter().map(|l| encode_rgb9e5(l.0)).collect(),
            direction: light.iter().map(|l| encode_direction(l.1)).collect(),
        });
    }
    Ok(LightmapData {
        page_size,
        pages,
        meshes: meshes_out,
    })
}

/// Inverse transpose of the upper 3×3 (falls back to the matrix itself when singular).
fn normal_matrix(m: &Mat4) -> Mat3 {
    let m3 = Mat3::from_mat4(*m);
    let det = m3.determinant();
    if det.abs() > 1e-20 && det.is_finite() {
        m3.inverse().transpose()
    } else {
        m3
    }
}

/// Writes the texels a triangle covers (see the module docs, step 3). Corners are (texel
/// position, world position, world normal).
fn rasterize(
    page: &mut [Texel],
    size: u32,
    corners: [(Vec2, Vec3, Vec3); 3],
    chart: u32,
    texel_size: f32,
) {
    let [a, b, c] = corners.map(|c| c.0);
    let area = (b - a).perp_dot(c - a);
    if area.abs() < 1e-12 || !area.is_finite() {
        return;
    }
    let geo = (corners[1].1 - corners[0].1)
        .cross(corners[2].1 - corners[0].1)
        .normalize_or_zero();
    if geo == Vec3::ZERO {
        return;
    }
    let lo = a.min(b).min(c).floor() - Vec2::ONE;
    let hi = a.max(b).max(c).ceil() + Vec2::ONE;
    let max = size as f32 - 1.0;
    let (x0, y0) = (lo.x.clamp(0.0, max) as u32, lo.y.clamp(0.0, max) as u32);
    let (x1, y1) = (hi.x.clamp(0.0, max) as u32, hi.y.clamp(0.0, max) as u32);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let q = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
            let w = barycentric(q, a, b, c, area);
            let inside = w.min_element() >= -1e-5;
            let (w, exact) = if inside {
                (w, true)
            } else {
                let (point, w) = closest_on_triangle(q, a, b, c, area);
                // Texels the triangle touches: the centre within half a diagonal.
                if (point - q).length() > 0.75 {
                    continue;
                }
                (w, false)
            };
            let texel = &mut page[(y * size + x) as usize];
            if texel.chart != 0 && (texel.exact || !exact) {
                continue;
            }
            let position = corners[0].1 * w.x + corners[1].1 * w.y + corners[2].1 * w.z;
            let normal =
                (corners[0].2 * w.x + corners[1].2 * w.y + corners[2].2 * w.z).normalize_or(geo);
            // The shading normal must face the triangle's front.
            let geo_normal = if normal.dot(geo) < 0.0 { -geo } else { geo };
            *texel = Texel {
                position,
                normal,
                geo_normal,
                chart,
                exact,
                size: texel_size,
            };
        }
    }
}

/// Barycentric weights of `q` in triangle `a b c` (signed area `area`).
fn barycentric(q: Vec2, a: Vec2, b: Vec2, c: Vec2, area: f32) -> Vec3 {
    let wa = (b - q).perp_dot(c - q) / area;
    let wb = (c - q).perp_dot(a - q) / area;
    Vec3::new(wa, wb, 1.0 - wa - wb)
}

/// The point of triangle `a b c` nearest to `q` and its barycentric weights.
fn closest_on_triangle(q: Vec2, a: Vec2, b: Vec2, c: Vec2, area: f32) -> (Vec2, Vec3) {
    let w = barycentric(q, a, b, c, area);
    if w.min_element() >= 0.0 {
        return (q, w);
    }
    let seg = |p0: Vec2, p1: Vec2| {
        let d = p1 - p0;
        let t = ((q - p0).dot(d) / d.length_squared().max(1e-20)).clamp(0.0, 1.0);
        (p0 + d * t, t)
    };
    let (pab, tab) = seg(a, b);
    let (pbc, tbc) = seg(b, c);
    let (pca, tca) = seg(c, a);
    let candidates = [
        (pab, Vec3::new(1.0 - tab, tab, 0.0)),
        (pbc, Vec3::new(0.0, 1.0 - tbc, tbc)),
        (pca, Vec3::new(tca, 0.0, 1.0 - tca)),
    ];
    candidates
        .into_iter()
        .min_by(|x, y| {
            (x.0 - q)
                .length_squared()
                .total_cmp(&(y.0 - q).length_squared())
        })
        .unwrap_or((a, Vec3::X))
}

/// 32-bit integer hash (lowbias32).
fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

/// A small deterministic random sequence.
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = hash(self.0.wrapping_add(0x9e37_79b9));
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }
}

/// A cosine-distributed direction around `n` for the unit-square point `r`.
fn cosine_direction(n: Vec3, r: Vec2) -> Vec3 {
    let (t, b) = n.any_orthonormal_pair();
    let phi = 2.0 * PI * r.x;
    let radius = r.y.sqrt();
    let local = Vec3::new(
        radius * phi.cos(),
        radius * phi.sin(),
        (1.0 - r.y).max(0.0).sqrt(),
    );
    (t * local.x + b * local.y + n * local.z).normalize_or(n)
}

/// Moves `dir` above the plane of `geo` (shading normals can point rays into the surface).
fn above(dir: Vec3, geo: Vec3) -> Vec3 {
    let d = dir.dot(geo);
    if d < 1e-3 {
        (dir - geo * (d - 1e-3) * 2.0).normalize_or(geo)
    } else {
        dir
    }
}

/// Mean incoming radiance (irradiance / π) and luminance-weighted mean direction of a
/// texel, and whether it is usable (not inside geometry).
fn trace_texel(scene: &Scene<'_>, texel: &Texel, samples: u32, seed: u32) -> (Vec3, Vec3, bool) {
    let offset = 1e-3 + texel.size * 0.01;
    let origin = texel.position + texel.geo_normal * offset;
    let rotation = Vec2::new(
        (seed & 0xffff) as f32 / 65_536.0,
        (seed >> 16) as f32 / 65_536.0,
    );
    let mut sum = Vec3::ZERO;
    let mut dir_sum = Vec3::ZERO;
    let mut weight_sum = 0.0;
    let mut inside = 0;
    for s in 0..samples {
        // R2 low-discrepancy sequence, rotated per texel.
        let r = (Vec2::new(s as f32 * 0.754_877_7, s as f32 * 0.569_840_3) + rotation).fract();
        let dir = above(cosine_direction(texel.normal, r), texel.geo_normal);
        let mut rng = Rng(hash(seed ^ s.wrapping_mul(0x2c1b_3c6d)));
        let (l, back_near) = radiance(scene, origin, dir, texel.size, &mut rng);
        if back_near {
            inside += 1;
        }
        sum += l;
        let lum = luminance(l);
        dir_sum += dir * lum;
        weight_sum += lum;
    }
    let n = samples.max(1) as f32;
    let valid = (inside as f32) < n * 0.25;
    let direction = if weight_sum > 1e-8 {
        dir_sum / weight_sum
    } else {
        Vec3::ZERO
    };
    (sum / n, direction, valid)
}

fn luminance(c: Vec3) -> f32 {
    c.dot(Vec3::new(0.2126, 0.7152, 0.0722))
}

/// Radiance arriving along the ray, and whether its first hit was a back face closer than
/// `near` (the texel is inside geometry).
fn radiance(scene: &Scene<'_>, origin: Vec3, dir: Vec3, near: f32, rng: &mut Rng) -> (Vec3, bool) {
    let mut throughput = Vec3::ONE;
    let mut light = Vec3::ZERO;
    let mut o = origin;
    let mut d = dir;
    let mut back_near = false;
    for bounce in 0..scene.bounces {
        let Some(hit) = scene.bvh.intersect(o, d, f32::INFINITY) else {
            light += throughput * scene.sky.radiance(d);
            break;
        };
        let tri = &scene.tris[hit.triangle as usize];
        let mesh = &scene.meshes[tri.mesh as usize];
        if hit.back && !mesh.double_sided {
            if bounce == 0 && hit.t < near {
                back_near = true;
            }
            break;
        }
        let x = o + d * hit.t;
        let w = Vec3::new(1.0 - hit.u - hit.v, hit.u, hit.v);
        let [a, b, c] = tri.v.map(|i| mesh.normals[i as usize]);
        let mut n = (a * w.x + b * w.y + c * w.z).normalize_or(-d);
        // The geometric normal, facing the ray.
        let mut geo = -d;
        if hit.back {
            n = -n;
        }
        if n.dot(d) > 0.0 {
            n = -n;
        }
        if n.dot(geo) < 0.0 {
            geo = n;
        }
        light += throughput * mesh.emissive;
        let p = x + geo * 1e-3;
        let direct = direct_light(scene, p, n);
        light += throughput * mesh.albedo / PI * direct;
        throughput *= mesh.albedo;
        if bounce >= 1 {
            let survive = throughput.max_element().min(0.95);
            if survive <= 0.0 || rng.next() > survive {
                break;
            }
            throughput /= survive;
        }
        d = cosine_direction(n, Vec2::new(rng.next(), rng.next()));
        o = p;
    }
    (light, back_near)
}

/// Irradiance from the scene's lights at `p` with normal `n`, shadowed.
fn direct_light(scene: &Scene<'_>, p: Vec3, n: Vec3) -> Vec3 {
    let mut e = Vec3::ZERO;
    for light in scene.lights {
        match *light {
            BakeLight::Directional { direction, color } => {
                let l = -direction;
                let cos = n.dot(l);
                if cos > 0.0 && !scene.bvh.occluded(p, l, f32::INFINITY) {
                    e += color * cos;
                }
            }
            BakeLight::Point {
                position,
                color,
                range,
            } => {
                e += local_light(scene, p, n, position, color, range, 1.0, None);
            }
            BakeLight::Spot {
                position,
                direction,
                color,
                range,
                cone_scale,
                cone_offset,
            } => {
                e += local_light(
                    scene,
                    p,
                    n,
                    position,
                    color,
                    range,
                    1.0,
                    Some((direction, cone_scale, cone_offset)),
                );
            }
        }
    }
    e
}

#[allow(clippy::too_many_arguments)]
fn local_light(
    scene: &Scene<'_>,
    p: Vec3,
    n: Vec3,
    position: Vec3,
    color: Vec3,
    range: f32,
    scale: f32,
    cone: Option<(Vec3, f32, f32)>,
) -> Vec3 {
    let to = position - p;
    let dist = to.length();
    if dist >= range || dist <= 1e-5 {
        return Vec3::ZERO;
    }
    let l = to / dist;
    let cos = n.dot(l);
    if cos <= 0.0 {
        return Vec3::ZERO;
    }
    let mut factor = range_attenuation(dist, range) * scale;
    if let Some((axis, s, o)) = cone {
        let t = (axis.dot(-l) * s + o).clamp(0.0, 1.0);
        factor *= t * t;
    }
    if factor <= 0.0 || scene.bvh.occluded(p, l, dist - 1e-3) {
        return Vec3::ZERO;
    }
    color * factor * cos
}

/// The forward shader's point-light falloff (`range_attenuation` in `mesh.wgsl`).
fn range_attenuation(distance: f32, range: f32) -> f32 {
    let r = distance / range.max(1e-4);
    let w = (1.0 - r * r * r * r).clamp(0.0, 1.0);
    w * w / (distance * distance).max(1e-4)
}

/// Edge-aware à-trous filter (three passes) over a page's texels, within charts.
fn denoise(light: &mut [(Vec3, Vec3, bool)], gbuffer: &[Texel], size: usize) {
    const KERNEL: [f32; 5] = [1.0 / 16.0, 1.0 / 4.0, 3.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];
    for step in [1usize, 2, 4] {
        let source = light.to_vec();
        light.par_chunks_mut(size).enumerate().for_each(|(y, row)| {
            for (x, out) in row.iter_mut().enumerate() {
                let center = &gbuffer[y * size + x];
                let here = source[y * size + x];
                if center.chart == 0 || !here.2 {
                    continue;
                }
                let sigma = center.size * step as f32 * 2.0;
                let mut sum = (Vec3::ZERO, Vec3::ZERO);
                let mut wsum = 0.0;
                for (j, ky) in KERNEL.iter().enumerate() {
                    let sy = y as i64 + (j as i64 - 2) * step as i64;
                    if sy < 0 || sy >= size as i64 {
                        continue;
                    }
                    for (i, kx) in KERNEL.iter().enumerate() {
                        let sx = x as i64 + (i as i64 - 2) * step as i64;
                        if sx < 0 || sx >= size as i64 {
                            continue;
                        }
                        let k = sy as usize * size + sx as usize;
                        let other = &gbuffer[k];
                        let value = source[k];
                        if other.chart != center.chart || !value.2 {
                            continue;
                        }
                        let wn = center.normal.dot(other.normal).max(0.0).powi(16);
                        let dp = (center.position - other.position).length_squared();
                        let wp = (-dp / (2.0 * sigma * sigma).max(1e-12)).exp();
                        let w = kx * ky * wn * wp;
                        sum.0 += value.0 * w;
                        sum.1 += value.1 * w;
                        wsum += w;
                    }
                }
                if wsum > 1e-12 {
                    *out = (sum.0 / wsum, sum.1 / wsum, true);
                }
            }
        });
    }
}

/// Fills texels without a usable value (padding, texels inside geometry) from their valid
/// neighbours, `passes` rings deep.
fn dilate(light: &mut [(Vec3, Vec3, bool)], size: usize, passes: usize) {
    for _ in 0..passes {
        let source = light.to_vec();
        let mut changed = false;
        for y in 0..size {
            for x in 0..size {
                if source[y * size + x].2 {
                    continue;
                }
                let mut sum = (Vec3::ZERO, Vec3::ZERO);
                let mut count = 0.0;
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (sx, sy) = (x as i64 + dx, y as i64 + dy);
                        if sx < 0 || sy < 0 || sx >= size as i64 || sy >= size as i64 {
                            continue;
                        }
                        let v = source[sy as usize * size + sx as usize];
                        if v.2 {
                            sum.0 += v.0;
                            sum.1 += v.1;
                            count += 1.0;
                        }
                    }
                }
                if count > 0.0 {
                    light[y * size + x] = (sum.0 / count, sum.1 / count, true);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lightmap::{decode_direction, decode_rgb9e5};

    fn settings(samples: u32, bounces: u32) -> LightmapBakeSettings {
        LightmapBakeSettings {
            texels_per_meter: 4.0,
            page_size: 128,
            samples,
            bounces,
            denoise: true,
        }
    }

    fn plane(id: u64, size: f32, at: Vec3) -> BakeMesh {
        BakeMesh {
            id,
            key: 7,
            mesh: MeshData::plane(Vec2::splat(size), 1),
            transform: Mat4::from_translation(at),
            albedo: Vec3::splat(0.5),
            emissive: Vec3::ZERO,
            double_sided: false,
            lightmapped: true,
            scale: 1.0,
        }
    }

    /// The baked value at the texel under mesh vertex-space point (via its UVs).
    fn sample_at(data: &LightmapData, mesh: usize, uv: Vec2) -> (Vec3, Vec3) {
        let page = &data.pages[data.meshes[mesh].page as usize];
        let s = data.page_size as f32;
        let x = ((uv.x * s) as usize).min(data.page_size as usize - 1);
        let y = ((uv.y * s) as usize).min(data.page_size as usize - 1);
        let i = y * data.page_size as usize + x;
        (
            decode_rgb9e5(page.irradiance[i]),
            decode_direction(page.direction[i]),
        )
    }

    /// UV of the centroid of the first triangle of mesh `mesh`.
    fn centroid_uv(data: &LightmapData, mesh: usize) -> Vec2 {
        let m = &data.meshes[mesh];
        let t = &m.mesh.indices[..3];
        t.iter()
            .map(|&i| Vec2::from_array(m.uvs[i as usize]))
            .sum::<Vec2>()
            / 3.0
    }

    #[test]
    fn an_open_floor_under_a_uniform_sky_holds_the_sky_radiance() {
        let input = LightmapBakeInput {
            meshes: vec![plane(1, 4.0, Vec3::ZERO)],
            lights: vec![],
            sky: SkyMap::uniform(Vec3::new(1.0, 0.5, 0.25)),
            settings: settings(64, 2),
        };
        let data = bake_lightmaps(&input, &BakeControl::default()).unwrap();
        assert_eq!(data.meshes.len(), 1);
        let (light, dir) = sample_at(&data, 0, centroid_uv(&data, 0));
        assert!(
            (light - Vec3::new(1.0, 0.5, 0.25)).abs().max_element() < 0.02,
            "{light}"
        );
        // The light comes from above.
        assert!(dir.y > 0.5, "{dir}");
    }

    #[test]
    fn a_roof_shades_the_floor_and_the_sun_bounces_off_a_lit_wall() {
        // A floor under a roof (lightmapped floor, roof only blocks).
        let mut roof = plane(2, 40.0, Vec3::new(0.0, 0.5, 0.0));
        roof.lightmapped = false;
        roof.double_sided = true;
        let sky = SkyMap::uniform(Vec3::ONE);
        let covered = LightmapBakeInput {
            meshes: vec![plane(1, 2.0, Vec3::ZERO), roof],
            lights: vec![],
            sky: sky.clone(),
            settings: settings(64, 1),
        };
        let data = bake_lightmaps(&covered, &BakeControl::default()).unwrap();
        let (light, _) = sample_at(&data, 0, centroid_uv(&data, 0));
        assert!(
            light.max_element() < 0.1,
            "a roofed floor sees little sky: {light}"
        );

        // A slanted sun lights a large floor; a small lightmapped ceiling above it (its
        // shadow falls far to the side) receives the floor's bounce.
        let mut floor = plane(1, 40.0, Vec3::ZERO);
        floor.albedo = Vec3::splat(0.8);
        floor.lightmapped = false;
        let mut ceiling = plane(2, 0.5, Vec3::new(0.0, 1.0, 0.0));
        ceiling.transform =
            Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)) * Mat4::from_rotation_x(PI);
        let input = LightmapBakeInput {
            meshes: vec![floor, ceiling],
            lights: vec![BakeLight::Directional {
                direction: Vec3::new(60f32.to_radians().sin(), -0.5, 0.0),
                color: Vec3::splat(3.0),
            }],
            sky: SkyMap::uniform(Vec3::ZERO),
            settings: LightmapBakeSettings {
                texels_per_meter: 16.0,
                ..settings(256, 1)
            },
        };
        let data = bake_lightmaps(&input, &BakeControl::default()).unwrap();
        let (light, dir) = sample_at(&data, 0, centroid_uv(&data, 0));
        // The floor's radiance is albedo / π × 3 × cos 60°; the ceiling sees nearly all
        // of it.
        let expected = 0.8 * 1.5 / PI;
        assert!(
            (light.x - expected).abs() < 0.1 * expected,
            "{light} vs {expected}"
        );
        assert!(dir.y < -0.5, "bounce comes from below: {dir}");
    }

    #[test]
    fn white_furnace_converges_to_the_closed_form() {
        // Inside a closed sphere of albedo a emitting L everywhere, radiance is
        // L / (1 − a) (all bounces).
        let mut sphere = BakeMesh {
            id: 1,
            key: 0,
            mesh: MeshData::uv_sphere(5.0, 24, 12),
            transform: Mat4::IDENTITY,
            albedo: Vec3::splat(0.5),
            emissive: Vec3::splat(1.0),
            double_sided: true,
            lightmapped: false,
            scale: 1.0,
        };
        // A small lightmapped disc in the middle measures it (it sees the sphere above).
        let probe = plane(2, 0.5, Vec3::ZERO);
        sphere.lightmapped = false;
        let input = LightmapBakeInput {
            meshes: vec![sphere, probe],
            lights: vec![],
            sky: SkyMap::uniform(Vec3::ZERO),
            settings: LightmapBakeSettings {
                bounces: 8,
                ..settings(512, 8)
            },
        };
        let data = bake_lightmaps(&input, &BakeControl::default()).unwrap();
        let (light, _) = sample_at(&data, 0, centroid_uv(&data, 0));
        // The probe disc itself (albedo 0.5, single-sided) bounces little back: the
        // sphere's radiance seen by it is close to the closed form.
        assert!((light.x - 2.0).abs() < 0.15, "{light}");
    }

    #[test]
    fn bakes_are_deterministic_and_cancellable() {
        let input = LightmapBakeInput {
            meshes: vec![plane(1, 3.0, Vec3::ZERO)],
            lights: vec![],
            sky: SkyMap::uniform(Vec3::ONE),
            settings: settings(16, 2),
        };
        let a = bake_lightmaps(&input, &BakeControl::default()).unwrap();
        let b = bake_lightmaps(&input, &BakeControl::default()).unwrap();
        assert_eq!(a, b);
        let control = BakeControl::default();
        control.cancel();
        assert!(matches!(
            bake_lightmaps(&input, &control),
            Err(LightmapError::Cancelled)
        ));
    }

    #[test]
    fn a_floor_under_a_closed_box_does_not_leak() {
        // A box standing on a lightmapped floor: the texels under it are inside geometry
        // and take their neighbours' light instead of the box interior's darkness, and the
        // box's own lightmap is lit by the sky on top.
        let floor = plane(1, 4.0, Vec3::ZERO);
        let boxed = BakeMesh {
            id: 2,
            key: 0,
            mesh: MeshData::cube(1.0),
            transform: Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)),
            albedo: Vec3::splat(0.5),
            emissive: Vec3::ZERO,
            double_sided: false,
            lightmapped: true,
            scale: 1.0,
        };
        let input = LightmapBakeInput {
            meshes: vec![floor, boxed],
            lights: vec![],
            sky: SkyMap::uniform(Vec3::ONE),
            settings: settings(64, 2),
        };
        let data = bake_lightmaps(&input, &BakeControl::default()).unwrap();
        // The box's top face looks at the open sky.
        let m = &data.meshes[1];
        let top = m
            .mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .find(|t| {
                t.iter()
                    .all(|&i| m.mesh.vertices[i as usize].position[1] > 0.49)
            })
            .unwrap();
        let uv = top
            .iter()
            .map(|&i| Vec2::from_array(m.uvs[i as usize]))
            .sum::<Vec2>()
            / 3.0;
        let (light, _) = sample_at(&data, 1, uv);
        assert!(light.x > 0.9, "{light}");
    }

    #[test]
    fn sky_map_lookup_matches_its_directions() {
        let (w, h) = (16u32, 8u32);
        let texels = (0..h)
            .flat_map(|y| {
                (0..w).map(move |x| {
                    SkyMap::direction(Vec2::new(
                        (x as f32 + 0.5) / w as f32,
                        (y as f32 + 0.5) / h as f32,
                    ))
                })
            })
            .map(|d| d * 0.5 + 0.5)
            .collect();
        let sky = SkyMap {
            width: w,
            height: h,
            texels,
        };
        for d in [
            Vec3::Y,
            Vec3::X,
            Vec3::NEG_Z,
            Vec3::new(0.3, -0.5, 0.8).normalize(),
        ] {
            let got = sky.radiance(d) * 2.0 - 1.0;
            assert!(got.dot(d) > 0.9, "{d} -> {got}");
        }
    }
}
