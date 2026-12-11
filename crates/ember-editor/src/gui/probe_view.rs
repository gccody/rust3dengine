//! The scene view's light probe overlay (View › Light probes).
//!
//! Baked global illumination is invisible until something goes wrong: a volume
//! whose probes sit inside a wall bakes black, a grid too coarse for a room
//! misses the torch on the far wall, and nothing in the lit image says which.
//! This overlay draws every active irradiance volume's probes where the
//! renderer interpolates them, each as a small diamond whose faces show the
//! light the probe baked from that direction (so a warm wall's bounce reads as
//! the side of the diamond facing it), probes the bake found inside geometry
//! as red crosses, and the probes of a volume not baked yet as grey crosses.
//! Every reflection probe gets its capture point and influence box.
//!
//! Baked files are read once and kept until their size or modification time
//! changes, and the geometry is rebuilt only when a volume, a probe or a file
//! changes. Debug triangles are drawn without writing depth, so each frame keeps
//! only the diamond faces that face the camera (a convex shape's front faces
//! never overlap): otherwise a back face drawn last would show its colour.

use std::collections::HashMap;
use std::time::SystemTime;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::render_features::ReflectionProbe;
use ember_runtime::core::world::Uid;
use ember_runtime::core::{EntityId, GlobalTransform, World};
use ember_runtime::render_lighting::{VolumeEntity, gather_volumes, load_volume};
use ember_runtime::renderer::{CameraDesc, DebugLine, DebugTriangle, IrradianceVolumeData};
use glam::{Mat4, Vec3, Vec4};

use super::lighting_ui::IRRADIANCE_HELPER_COLOR;
use super::render_tools::{PROBE_HELPER_COLOR, box_segments};

/// Most irradiance probes drawn (all volumes together); denser grids show their first
/// probes (in storage order) up to this many.
pub const MAX_DRAWN_PROBES: usize = 32 * 1024;

/// Colour of the crosses of probes the bake found inside geometry (they are skipped
/// when shading).
pub const INVALID_PROBE_COLOR: Vec4 = Vec4::new(1.0, 0.2, 0.15, 0.6);

/// Colour of the crosses of a volume that has no baked data yet.
pub const UNBAKED_PROBE_COLOR: Vec4 = Vec4::new(0.7, 0.7, 0.7, 0.8);

/// The overlay's cached baked data and geometry.
#[derive(Debug, Default)]
pub struct ProbeView {
    /// Baked volumes by path: the file's (size, modification time) when read and its data
    /// (`None` when it could not be read).
    files: HashMap<String, (FileStamp, Option<IrradianceVolumeData>)>,
    /// What the cached geometry was built from.
    key: Option<Vec<KeyPart>>,
    /// Cached lines.
    lines: Vec<DebugLine>,
    /// Cached diamond faces, front and back.
    faces: Vec<Face>,
    /// The faces facing the camera of the last update.
    triangles: Vec<DebugTriangle>,
}

/// One face of a probe diamond.
#[derive(Clone, Copy, Debug)]
struct Face {
    /// The diamond's centre.
    centre: Vec3,
    /// The face's outward normal.
    normal: Vec3,
    /// What is drawn.
    triangle: DebugTriangle,
}

type FileStamp = (Option<u64>, Option<SystemTime>);

/// One volume's or probe's contribution to the cache key.
#[derive(Clone, Debug, PartialEq)]
enum KeyPart {
    Volume {
        id: EntityId,
        transform: [f32; 16],
        counts: [u32; 3],
        file: Option<(String, FileStamp)>,
    },
    Reflection {
        id: EntityId,
        transform: [f32; 16],
        size: [f32; 3],
    },
}

impl ProbeView {
    /// Rebuilds the overlay for `world` if anything it shows changed, reading baked files
    /// from `assets`, and keeps the diamond faces that face `camera`. Call once a frame
    /// while the overlay is on.
    pub fn update(&mut self, world: &World, assets: &dyn AssetSource, camera: &CameraDesc) {
        self.rebuild(world, assets);
        let forward = camera.view.inverse().transform_vector3(Vec3::NEG_Z);
        let ortho = camera.ortho_half_height.is_some();
        self.triangles.clear();
        self.triangles.extend(
            self.faces
                .iter()
                .filter(|f| {
                    let to_eye = if ortho {
                        -forward
                    } else {
                        camera.position - f.centre
                    };
                    f.normal.dot(to_eye) > 0.0
                })
                .map(|f| f.triangle),
        );
    }

    fn rebuild(&mut self, world: &World, assets: &dyn AssetSource) {
        let volumes = gather_volumes(world);
        let reflections = reflection_probes(world);
        let mut key = Vec::with_capacity(volumes.len() + reflections.len());
        for v in &volumes {
            let file = v.volume.data.as_ref().map(|path| {
                let stamp = (assets.size(path), assets.modified(path));
                (path.clone(), stamp)
            });
            key.push(KeyPart::Volume {
                id: v.id,
                transform: v.world.to_cols_array(),
                counts: v.volume.probe_counts_clamped(),
                file,
            });
        }
        for (id, world_m, probe) in &reflections {
            key.push(KeyPart::Reflection {
                id: *id,
                transform: world_m.to_cols_array(),
                size: probe.size_clamped().to_array(),
            });
        }
        if self.key.as_ref() == Some(&key) {
            return;
        }
        // Read changed files; forget those no volume uses any more.
        let mut used = HashMap::new();
        for part in &key {
            if let KeyPart::Volume {
                file: Some((path, stamp)),
                ..
            } = part
            {
                let fresh = self.files.get(path).is_some_and(|(s, _)| s == stamp);
                if !fresh {
                    let data = load_volume(assets, path).ok();
                    self.files.insert(path.clone(), (*stamp, data));
                }
                used.insert(path.clone(), ());
            }
        }
        self.files.retain(|p, _| used.contains_key(p));

        self.lines.clear();
        self.faces.clear();
        let mut budget = MAX_DRAWN_PROBES;
        for v in &volumes {
            let data = v
                .volume
                .data
                .as_ref()
                .and_then(|p| self.files.get(p))
                .and_then(|(_, d)| d.as_ref());
            volume_geometry(v, data, &mut budget, &mut self.lines, &mut self.faces);
        }
        for (_, world_m, probe) in &reflections {
            reflection_geometry(*world_m, probe, &mut self.lines, &mut self.faces);
        }
        self.key = Some(key);
    }

    /// The overlay's lines (as of the last [`Self::update`]).
    pub fn lines(&self) -> &[DebugLine] {
        &self.lines
    }

    /// The overlay's filled triangles facing the camera (as of the last [`Self::update`]).
    pub fn triangles(&self) -> &[DebugTriangle] {
        &self.triangles
    }

    /// Drops the cached data and geometry (the overlay was switched off).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Active reflection probes in ascending id order, with finite world matrices.
fn reflection_probes(world: &World) -> Vec<(EntityId, Mat4, ReflectionProbe)> {
    let mut out: Vec<(EntityId, Mat4, ReflectionProbe)> = world
        .ecs()
        .query::<(&Uid, &ReflectionProbe, Option<&GlobalTransform>)>()
        .iter()
        .map(|(u, p, g)| (u.0, g.map_or(Mat4::IDENTITY, GlobalTransform::matrix), *p))
        .filter(|(_, m, _)| m.is_finite())
        .collect();
    if out.is_empty() {
        return out;
    }
    let inactive = world.inactive_entities();
    out.retain(|(id, _, _)| !inactive.contains(id));
    out.sort_by_key(|(id, _, _)| *id);
    out
}

/// Size of a probe marker for probes `spacing` apart: a tenth of the smallest spacing,
/// between 3 cm and 15 cm (small enough to see the surfaces between them).
fn marker_radius(spacing: Vec3) -> f32 {
    let s = spacing.min_element();
    if s.is_finite() {
        (s / 10.0).clamp(0.03, 0.15)
    } else {
        0.1
    }
}

/// Display luminance of a volume's median probe: dim enough that brighter, warmer or
/// cooler probes keep their colour instead of washing out towards white.
pub const MEDIAN_DISPLAY: f32 = 0.3;

/// Display colour of baked light: luminance-based Reinhard (bright probes stay their
/// hue instead of turning white), opaque. Luminance 1 shows at half brightness.
pub fn display_color(radiance: Vec3) -> Vec4 {
    let c = if radiance.is_finite() {
        radiance.max(Vec3::ZERO)
    } else {
        Vec3::ZERO
    };
    let luma = c.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let mapped = c / (1.0 + luma);
    // A saturated colour too bright in one channel keeps its hue.
    (mapped / mapped.max_element().max(1.0)).extend(1.0)
}

/// Luminance of the volume's median valid probe (its mean light over all directions),
/// or 1 when there is none or it is black: what [`volume_geometry`] shows at
/// [`MEDIAN_DISPLAY`], so a volume's dark corners and bright spots both read whatever its
/// overall level (each volume is exposed on its own).
fn median_luma(data: &IrradianceVolumeData) -> f32 {
    let mut lumas: Vec<f32> = data
        .probes
        .iter()
        .filter(|p| p.validity >= 0.5)
        .map(|p| p.coefficients[0].dot(Vec3::new(0.2126, 0.7152, 0.0722)))
        .filter(|l| l.is_finite())
        .collect();
    if lumas.is_empty() {
        return 1.0;
    }
    lumas.sort_by(f32::total_cmp);
    let m = lumas[lumas.len() / 2];
    if m > 1e-4 { m } else { 1.0 }
}

/// The probes of one volume: diamonds shaded by the baked light where `data` is present
/// (exposed so the volume's median probe shows at [`MEDIAN_DISPLAY`]), crosses otherwise.
/// Uses the baked grid's counts when there is data (the renderer interpolates those), the
/// component's otherwise.
fn volume_geometry(
    v: &VolumeEntity,
    data: Option<&IrradianceVolumeData>,
    budget: &mut usize,
    lines: &mut Vec<DebugLine>,
    faces: &mut Vec<Face>,
) {
    let m = v.box_transform();
    for (a, b) in box_segments(m, Vec3::NEG_ONE, Vec3::ONE, false) {
        lines.push(line(
            a,
            b,
            IRRADIANCE_HELPER_COLOR * Vec4::new(1.0, 1.0, 1.0, 0.5),
        ));
    }
    let counts = data.map_or_else(|| v.volume.probe_counts_clamped(), |d| d.counts);
    let half = v.half_extents();
    let spacing = Vec3::new(
        2.0 * half.x / counts[0].max(1) as f32,
        2.0 * half.y / counts[1].max(1) as f32,
        2.0 * half.z / counts[2].max(1) as f32,
    );
    let r = marker_radius(spacing);
    // display_color maps luminance l to l / (1 + l).
    let median_input = MEDIAN_DISPLAY / (1.0 - MEDIAN_DISPLAY);
    let exposure = data.map_or(1.0, |d| median_input / median_luma(d));
    for z in 0..counts[2] {
        for y in 0..counts[1] {
            for x in 0..counts[0] {
                if *budget == 0 {
                    return;
                }
                *budget -= 1;
                let p = m.transform_point3(IrradianceVolumeData::probe_position(counts, x, y, z));
                let probe = data.and_then(|d| d.probes.get(d.probe_index(x, y, z)));
                match probe {
                    Some(probe) if probe.validity >= 0.5 => {
                        diamond(
                            p,
                            r,
                            |n| display_color(probe.irradiance(n) * exposure),
                            faces,
                        );
                    }
                    Some(_) => cross(p, r, INVALID_PROBE_COLOR, lines),
                    None => cross(p, r, UNBAKED_PROBE_COLOR, lines),
                }
            }
        }
    }
}

/// A reflection probe: its influence box and a diamond at the capture point.
fn reflection_geometry(
    world_m: Mat4,
    probe: &ReflectionProbe,
    lines: &mut Vec<DebugLine>,
    faces: &mut Vec<Face>,
) {
    let half = probe.size_clamped() * 0.5;
    for (a, b) in box_segments(world_m, -half, half, false) {
        lines.push(line(
            a,
            b,
            PROBE_HELPER_COLOR * Vec4::new(1.0, 1.0, 1.0, 0.5),
        ));
    }
    let centre = world_m.transform_point3(Vec3::ZERO);
    // Faces shaded a little by direction so the diamond reads as a solid.
    let base = PROBE_HELPER_COLOR.truncate();
    diamond(
        centre,
        0.2,
        |n| (base * (0.6 + 0.4 * n.y.abs())).extend(1.0),
        faces,
    );
}

/// An octahedron of radius `r` at `p`, each face coloured by `color(face normal)`.
fn diamond(p: Vec3, r: f32, color: impl Fn(Vec3) -> Vec4, out: &mut Vec<Face>) {
    for sx in [-1.0f32, 1.0] {
        for sy in [-1.0f32, 1.0] {
            for sz in [-1.0f32, 1.0] {
                let n = Vec3::new(sx, sy, sz).normalize();
                let mut c = color(n);
                c.w = 1.0;
                out.push(Face {
                    centre: p,
                    normal: n,
                    triangle: DebugTriangle {
                        points: [
                            p + Vec3::X * (sx * r),
                            p + Vec3::Y * (sy * r),
                            p + Vec3::Z * (sz * r),
                        ],
                        color: c,
                    },
                });
            }
        }
    }
}

/// A three-axis cross of half-length `r` at `p`.
fn cross(p: Vec3, r: f32, color: Vec4, out: &mut Vec<DebugLine>) {
    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        out.push(line(p - axis * r, p + axis * r, color));
    }
}

fn line(a: Vec3, b: Vec3, color: Vec4) -> DebugLine {
    ember_runtime::render::line(a, b, color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::assets::FsAssetSource;
    use ember_runtime::core::lighting::IrradianceVolume;
    use ember_runtime::core::{Transform, World};
    use ember_runtime::renderer::ProbeSh;

    fn volume_world(data: Option<&str>) -> (World, EntityId) {
        let mut world = World::new();
        let id = world.spawn_named("GI");
        world
            .insert(
                id,
                IrradianceVolume {
                    size: Vec3::new(4.0, 2.0, 4.0),
                    probe_counts: [2, 2, 2],
                    data: data.map(str::to_string),
                    ..IrradianceVolume::default()
                },
            )
            .unwrap();
        world
            .insert(id, Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)))
            .unwrap();
        world.update_global_transforms();
        (world, id)
    }

    /// Far away along (1, 1, 1), looking back at the volume: four faces of each diamond
    /// face it.
    fn camera() -> CameraDesc {
        CameraDesc::look_at(Vec3::splat(200.0), Vec3::ZERO, 1.0, 0.1, 1000.0)
    }

    #[test]
    fn unbaked_volumes_show_grey_crosses_at_the_probes() {
        let (world, _) = volume_world(None);
        let dir = tempfile::tempdir().unwrap();
        let mut view = ProbeView::default();
        view.update(&world, &FsAssetSource::new(dir.path()), &camera());
        assert!(view.triangles().is_empty());
        let crosses: Vec<_> = view
            .lines()
            .iter()
            .filter(|l| l.color == UNBAKED_PROBE_COLOR)
            .collect();
        assert_eq!(crosses.len(), 8 * 3, "one cross per probe");
        // Probes at the cell centres: x = 10 ± 1, y = ±0.5, z = ±1.
        let centre = (crosses[0].a + crosses[0].b) * 0.5;
        assert!(
            (centre - Vec3::new(9.0, -0.5, -1.0)).length() < 1e-4,
            "{centre}"
        );
    }

    #[test]
    fn baked_probes_show_their_light_and_invalid_ones_red() {
        let mut probes = vec![ProbeSh::uniform(Vec3::new(2.0, 0.5, 0.1)); 8];
        probes[3].validity = 0.0;
        // A probe lit from +x only: its diamond's +x faces are bright, -x faces dark.
        probes[0] = ProbeSh {
            coefficients: [Vec3::splat(0.5), Vec3::splat(0.5), Vec3::ZERO, Vec3::ZERO],
            validity: 1.0,
        };
        let data = IrradianceVolumeData {
            counts: [2, 2, 2],
            probes,
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gi.irradiance"), data.to_bytes()).unwrap();
        let assets = FsAssetSource::new(dir.path());
        let (mut world, id) = volume_world(Some("gi.irradiance"));
        let mut view = ProbeView::default();
        view.update(&world, &assets, &camera());
        assert_eq!(view.faces.len(), 7 * 8, "a diamond per valid probe");
        assert_eq!(view.triangles().len(), 7 * 4, "the faces facing the camera");
        let invalid = view
            .lines()
            .iter()
            .filter(|l| l.color == INVALID_PROBE_COLOR)
            .count();
        assert_eq!(invalid, 3, "the probe inside geometry is a red cross");
        // Warm probes are warm.
        let warm = view.faces[8].triangle.color;
        assert!(warm.x > warm.y && warm.y > warm.z, "{warm}");
        // Exposed so the median probe (a warm one) shows at MEDIAN_DISPLAY.
        let luma = warm.truncate().dot(Vec3::new(0.2126, 0.7152, 0.0722));
        assert!((luma - MEDIAN_DISPLAY).abs() < 0.01, "{luma}");
        // The first diamond: faces towards +x brighter than those towards -x.
        let first = &view.faces[..8];
        let toward = |sign: f32| {
            first
                .iter()
                .filter(|f| f.normal.x * sign > 0.0)
                .map(|f| f.triangle.color.x)
                .sum::<f32>()
        };
        assert!(toward(1.0) > toward(-1.0) + 0.5);

        // Rebuilt when the volume changes, not otherwise.
        let before = view.triangles().len();
        view.update(&world, &assets, &camera());
        assert_eq!(view.triangles().len(), before);
        world.set_active(id, false).unwrap();
        view.update(&world, &assets, &camera());
        assert!(view.triangles().is_empty() && view.lines().is_empty());
    }

    #[test]
    fn reflection_probes_show_their_capture_point_and_box() {
        let mut world = World::new();
        let id = world.spawn_named("Probe");
        world.insert(id, ReflectionProbe::default()).unwrap();
        world.update_global_transforms();
        let dir = tempfile::tempdir().unwrap();
        let mut view = ProbeView::default();
        view.update(&world, &FsAssetSource::new(dir.path()), &camera());
        assert_eq!(view.faces.len(), 8);
        assert_eq!(view.triangles().len(), 4);
        assert_eq!(view.lines().len(), 12);
    }

    #[test]
    fn display_colors_keep_the_hue_of_bright_light() {
        let c = display_color(Vec3::new(40.0, 20.0, 5.0));
        assert!(c.x <= 1.0 && c.x > c.y && c.y > c.z, "{c}");
        assert_eq!(
            display_color(Vec3::splat(f32::NAN)),
            Vec4::new(0.0, 0.0, 0.0, 1.0)
        );
    }
}
