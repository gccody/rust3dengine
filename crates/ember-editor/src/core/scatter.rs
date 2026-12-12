//! Prop scattering: paint prefab instances (rocks, grass tufts, crates)
//! onto the surfaces under a brush, or erase them, the way Unreal's
//! foliage tool and Unity's terrain detail brush work.
//!
//! Placing a hundred rocks one by one is what made testers give up on
//! dressing a level. A brush *dab* drops instances at random points of a
//! disc on the surface (as many as the density asks for, never closer
//! together than the density allows, so painting over the same spot does
//! not pile them up), each resting on the surface under its point, with a
//! random turn about its up axis, a random size in a range and optionally
//! tilted to the surface. Shift erases instead. Results go into a
//! hierarchy folder per source ("Scatter: Rock"), tagged [`SCATTER_TAG`]
//! so erasing only ever removes scattered props.
//!
//! A *stroke* is several dabs; the scene view wraps one in a long edit
//! ([`EditorCore::begin_edit`]) so a stroke is one undo step, and RPC
//! clients get the same with [`EditorCore::scatter`]. Randomness comes from
//! a seed, so a stroke replays identically (tests, automation).

use std::collections::BTreeSet;

use ember_runtime::core::assets::normalize_path;
use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::{EditorFlags, EntityId, Name, Tags, Transform, World};
use serde::{Deserialize, Serialize};

use super::{EditorCore, EditorResult, invalid, prefabs::prefab_error};
use crate::snapping::{Aabb, surface_placement};

/// Tag of the folders scattered props are put in.
pub const SCATTER_TAG: &str = "scatter";
/// Largest brush radius (metres).
pub const MAX_RADIUS: f32 = 100.0;
/// The brush's starting density (instances per square metre).
pub const DEFAULT_DENSITY: f32 = 0.1;

/// Largest density (instances per square metre).
pub const MAX_DENSITY: f32 = 20.0;
/// Most instances one dab places.
pub const MAX_PER_DAB: usize = 500;
/// Most prefabs one brush paints with.
pub const MAX_SOURCES: usize = 32;

/// Which surfaces the brush paints on (Unreal's foliage filters).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScatterSurfaces {
    /// Anything under the brush.
    #[default]
    Any,
    /// Only the object the stroke starts on (the ground plane when it
    /// starts there): painting the floor next to a wall leaves the wall's
    /// top alone.
    StrokeStart,
    /// Only the selected objects (and their children).
    Selected,
}

impl ScatterSurfaces {
    /// Every choice, in menu order.
    pub const ALL: [ScatterSurfaces; 3] = [
        ScatterSurfaces::StrokeStart,
        ScatterSurfaces::Selected,
        ScatterSurfaces::Any,
    ];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            ScatterSurfaces::Any => "Anything under the brush",
            ScatterSurfaces::StrokeStart => "Where the stroke starts",
            ScatterSurfaces::Selected => "Selected objects only",
        }
    }
}

/// How the brush scatters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScatterSettings {
    /// Prefab assets to paint (one is picked at random per instance).
    pub prefabs: Vec<String>,
    /// Brush radius in metres.
    pub radius: f32,
    /// Instances per square metre.
    pub density: f32,
    /// Turn each instance a random amount about its up axis.
    pub random_rotation: bool,
    /// Smallest random size factor.
    pub scale_min: f32,
    /// Largest random size factor.
    pub scale_max: f32,
    /// Tilt instances so their up follows the surface normal.
    pub align_to_normal: bool,
    /// Which surfaces it paints on.
    pub surfaces: ScatterSurfaces,
    /// Steepest surface it paints on, in degrees from level (90: any).
    pub max_slope: f32,
    /// Skip spots where the prop would poke into another object (a wall,
    /// a crate already there).
    pub avoid_overlaps: bool,
}

impl Default for ScatterSettings {
    fn default() -> Self {
        Self {
            prefabs: Vec::new(),
            radius: 3.0,
            // A few props per dab (about 3 at the default radius), spaced
            // ~2.4 m: crates, rocks and bushes read as placed, not piled.
            // Grass-like cover wants more; the slider goes to 5 /m².
            density: DEFAULT_DENSITY,
            random_rotation: true,
            scale_min: 0.8,
            scale_max: 1.2,
            align_to_normal: false,
            surfaces: ScatterSurfaces::Any,
            max_slope: 90.0,
            avoid_overlaps: false,
        }
    }
}

impl ScatterSettings {
    /// Checks the settings; normalises the prefab paths.
    pub fn validated(&self) -> EditorResult<ScatterSettings> {
        let mut s = self.clone();
        if !(s.radius.is_finite() && s.radius > 0.0 && s.radius <= MAX_RADIUS) {
            return Err(invalid(format!(
                "radius must be between 0 and {MAX_RADIUS} m"
            )));
        }
        if !(s.density.is_finite() && s.density > 0.0 && s.density <= MAX_DENSITY) {
            return Err(invalid(format!(
                "density must be between 0 and {MAX_DENSITY} per square metre"
            )));
        }
        let ok = |v: f32| v.is_finite() && (0.01..=100.0).contains(&v);
        if !(ok(s.scale_min) && ok(s.scale_max) && s.scale_min <= s.scale_max) {
            return Err(invalid(
                "scale_min and scale_max must be between 0.01 and 100, min ≤ max",
            ));
        }
        if !(s.max_slope.is_finite() && (0.0..=90.0).contains(&s.max_slope)) {
            return Err(invalid("max_slope must be between 0 and 90 degrees"));
        }
        if s.prefabs.len() > MAX_SOURCES {
            return Err(invalid(format!("at most {MAX_SOURCES} prefabs per brush")));
        }
        s.prefabs = s
            .prefabs
            .iter()
            .map(|p| normalize_path(p).map_err(|e| invalid(e.to_string())))
            .collect::<EditorResult<_>>()?;
        Ok(s)
    }

    /// The smallest distance kept between two instances.
    pub fn spacing(&self) -> f32 {
        0.75 / self.density.max(1e-6).sqrt()
    }

    /// How many instances a dab tries to place.
    pub fn per_dab(&self) -> usize {
        let area = std::f32::consts::PI * self.radius * self.radius;
        ((area * self.density).round() as usize).clamp(1, MAX_PER_DAB)
    }
}

/// A small deterministic random source (SplitMix64).
#[derive(Clone, Copy, Debug)]
pub struct Rng(u64);

impl Rng {
    /// A generator for `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A float in `[0, 1)`.
    pub fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// One stroke of the brush: its settings, its random source and the folder
/// its instances go into (made on the first dab).
#[derive(Clone, Debug)]
pub struct ScatterStroke {
    /// Validated settings.
    pub settings: ScatterSettings,
    rng: Rng,
    folder: Option<EntityId>,
    /// The prefabs measured (path, saved root transform, geometry corners
    /// around the pivot), filled on the first dab.
    sources: Vec<(String, Transform, Vec<Vec3>)>,
    /// The surface the stroke paints on with
    /// [`ScatterSurfaces::StrokeStart`]: the object under the first dab
    /// (`Some(None)`: the ground plane); `None` until the first dab.
    start_surface: Option<Option<EntityId>>,
    /// Instances placed so far.
    pub placed: Vec<EntityId>,
    /// Instances erased so far.
    pub erased: usize,
}

impl ScatterStroke {
    /// Starts a stroke (fails on invalid settings).
    pub fn new(settings: &ScatterSettings, seed: u64) -> EditorResult<Self> {
        Ok(Self {
            settings: settings.validated()?,
            rng: Rng::new(seed),
            folder: None,
            sources: Vec::new(),
            start_surface: None,
            placed: Vec::new(),
            erased: 0,
        })
    }
}

/// What a stroke of `settings` scatters, for names and undo labels: the
/// first prefab's display name, with how many others ("Crate +2").
pub fn props_label(settings: &ScatterSettings) -> String {
    props_label_with(settings, crate::gui::commands::display_title)
}

fn props_label_with(settings: &ScatterSettings, title: fn(&str) -> String) -> String {
    let first = settings
        .prefabs
        .first()
        .map(|p| title(p))
        .unwrap_or_else(|| "Props".into());
    match settings.prefabs.len() {
        0 | 1 => first,
        n => format!("{first} +{}", n - 1),
    }
}

/// The folder scattered props of `settings` go into ("Scatter: Crate").
pub fn folder_name(settings: &ScatterSettings) -> String {
    format!("Scatter: {}", props_label(settings))
}

/// The folder name earlier versions gave (the raw file title, "Scatter:
/// crate"): strokes keep filling those folders.
fn legacy_folder_name(settings: &ScatterSettings) -> String {
    format!(
        "Scatter: {}",
        props_label_with(settings, crate::gui::commands::file_title)
    )
}

/// The undo step of a scatter stroke ("Scatter Crate"; the status bar
/// then says "Undid Scatter Crate").
pub fn stroke_label(settings: &ScatterSettings, erase: bool) -> String {
    if erase {
        "Erase Scattered Props".to_string()
    } else {
        format!("Scatter {}", props_label(settings))
    }
}

/// Is `id` a folder scattered props go into?
pub fn is_scatter_folder(world: &World, id: EntityId) -> bool {
    world.is_folder(id)
        && world
            .get::<Tags>(id)
            .is_some_and(|t| t.contains(SCATTER_TAG))
}

/// Every scattered prop: the children of scatter folders.
pub fn scattered(world: &World) -> Vec<EntityId> {
    let mut out: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|&f| is_scatter_folder(world, f))
        .flat_map(|f| world.children(f))
        .collect();
    out.sort();
    out
}

/// The object a hit on `entity` stands for when filtering surfaces: the
/// one a click there selects (a blockout piece rather than its part, a
/// prefab instance's root); `None` is the ground plane.
fn surface_owner(world: &World, entity: Option<EntityId>) -> Option<EntityId> {
    entity.map(|e| super::viewport::pick_target(world, e, &[]))
}

/// Is `entity` (a hit; `None` the ground plane) inside the subtree of one
/// of `roots`?
fn under_any(world: &World, entity: Option<EntityId>, roots: &BTreeSet<EntityId>) -> bool {
    let mut at = entity;
    while let Some(e) = at {
        if roots.contains(&e) {
            return true;
        }
        at = world.parent(e);
    }
    false
}

/// The slope of a surface with unit normal `n`, in degrees from level.
pub fn slope_degrees(n: Vec3) -> f32 {
    n.y.abs().clamp(-1.0, 1.0).acos().to_degrees()
}

/// Does the box `prop` poke into any of `others` (by more than a
/// centimetre, so resting on or touching one does not count)?
fn overlaps_any(prop: Aabb, others: &[(EntityId, Aabb)], skip: Option<EntityId>) -> bool {
    let e = Vec3::splat(0.01);
    let (lo, hi) = (prop.min + e, prop.max - e);
    others.iter().any(|(id, b)| {
        Some(*id) != skip
            && lo.x < b.max.x
            && hi.x > b.min.x
            && lo.y < b.max.y
            && hi.y > b.min.y
            && lo.z < b.max.z
            && hi.z > b.min.z
    })
}

/// A unit vector perpendicular to `n`.
fn tangent(n: Vec3) -> Vec3 {
    let a = if n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    n.cross(a).normalize_or_zero()
}

/// Distance from `p` to the brush axis (the line through `centre` along
/// `normal`): how far from the middle of the disc it lies.
fn off_axis(p: Vec3, centre: Vec3, normal: Vec3) -> f32 {
    let d = p - centre;
    (d - normal * d.dot(normal)).length()
}

impl EditorCore {
    /// The scatter folder of a stroke: one with the same name and tag in
    /// the active folder (where new objects go, see
    /// [`EditorCore::active_folder`]) or at the scene root without one,
    /// else a new one there. Works on the world (part of the stroke's long
    /// edit).
    fn scatter_folder(&mut self, settings: &ScatterSettings) -> EditorResult<EntityId> {
        let name = folder_name(settings);
        let legacy = legacy_folder_name(settings);
        let parent = self.active_folder();
        let world = &mut self.world;
        let existing = world
            .entities()
            .into_iter()
            .filter(|&e| world.parent(e) == parent && is_scatter_folder(world, e))
            .filter(|&e| world.name(e) == name || world.name(e) == legacy)
            .min();
        if let Some(f) = existing {
            return Ok(f);
        }
        let f = world.spawn();
        world
            .insert(f, Name(name))
            .and_then(|_| world.insert(f, Transform::IDENTITY))
            .and_then(|_| world.insert(f, EditorFlags::FOLDER))
            .and_then(|_| world.insert(f, Tags(vec![SCATTER_TAG.into()])))
            .map_err(|e| invalid(e.to_string()))?;
        if let Some(p) = parent {
            world
                .set_parent(f, Some(p))
                .map_err(|e| invalid(e.to_string()))?;
        }
        Ok(f)
    }

    /// One dab of a painting stroke centred on the surface point `centre`
    /// (its normal `normal`): places instances at random points of the
    /// disc, each on the surface under it, keeping the spacing to the
    /// props already there. Changes the edited world without an undo step
    /// of its own (wrap strokes in a long edit). Returns how many it placed.
    pub fn scatter_dab(
        &mut self,
        stroke: &mut ScatterStroke,
        centre: Vec3,
        normal: Vec3,
    ) -> EditorResult<usize> {
        if self.is_playing() {
            return Err(invalid("stop the game to scatter props"));
        }
        let s = stroke.settings.clone();
        if s.prefabs.is_empty() {
            return Err(invalid("pick a prefab to scatter"));
        }
        if stroke.sources.is_empty() {
            // Measured once per stroke: each prefab's saved transform and
            // geometry around its pivot (props rest on their lowest point).
            stroke.sources = s
                .prefabs
                .iter()
                .map(|p| self.prefab_points(p))
                .collect::<EditorResult<_>>()?;
        }
        let n = normal.normalize_or_zero();
        if !centre.is_finite() || n == Vec3::ZERO {
            return Err(invalid("the brush needs a finite point and normal"));
        }
        let folder = match stroke.folder {
            Some(f) if self.world.contains(f) => f,
            _ => {
                let f = self.scatter_folder(&s)?;
                stroke.folder = Some(f);
                f
            }
        };
        let u = tangent(n);
        let v = n.cross(u);
        let spacing = s.spacing();
        let existing: Vec<Vec3> = scattered(&self.world)
            .into_iter()
            .map(|e| self.world.compute_global_transform(e).translation())
            .collect();
        let mut taken: Vec<Vec3> = existing
            .into_iter()
            .filter(|p| p.distance(centre) <= s.radius + spacing * 2.0 + 10.0)
            .collect();
        // Rays start above the tallest bump a brush of this size covers.
        let lift = s.radius.max(1.0) * 2.0;
        let skip: Vec<EntityId> = self
            .world
            .entities()
            .into_iter()
            .filter(|&f| is_scatter_folder(&self.world, f))
            .collect();
        // Surface filters.
        if s.surfaces == ScatterSurfaces::StrokeStart && stroke.start_surface.is_none() {
            let under = self.raycast_surface(centre + n * lift, -n, &skip, true);
            stroke.start_surface = Some(surface_owner(&self.world, under.and_then(|h| h.entity)));
        }
        let selected: BTreeSet<EntityId> = self.selection.ids().iter().copied().collect();
        if s.surfaces == ScatterSurfaces::Selected && selected.is_empty() {
            return Err(invalid(
                "select the objects to paint on (the brush paints on selected objects only)",
            ));
        }
        // Everything a prop must not poke into, props already scattered
        // included (each new one joins the list).
        let mut blockers = if s.avoid_overlaps {
            let reach = Vec3::splat(s.radius + lift);
            let near = Aabb {
                min: centre - reach,
                max: centre + reach,
            };
            self.mesh_boxes_near(&[], near)
        } else {
            Vec::new()
        };
        let mut placed = 0;
        let tries = s.per_dab() * 3;
        for _ in 0..tries {
            if placed >= s.per_dab() {
                break;
            }
            let rng = &mut stroke.rng;
            // Uniform over the disc.
            let r = s.radius * rng.unit().sqrt();
            let a = rng.unit() * std::f32::consts::TAU;
            let yaw = rng.unit() * std::f32::consts::TAU;
            let size = s.scale_min + (s.scale_max - s.scale_min) * rng.unit();
            let pick = (rng.next_u64() % s.prefabs.len() as u64) as usize;
            let off = u * (r * a.cos()) + v * (r * a.sin());
            let from = centre + off + n * lift;
            let Some(hit) = self.raycast_surface(from, -n, &skip, true) else {
                continue;
            };
            // Spacing is measured across the brush (props of different
            // heights still count as neighbours).
            if hit.distance > lift * 2.0
                || taken.iter().any(|p| off_axis(*p, hit.point, n) < spacing)
                || slope_degrees(hit.normal) > s.max_slope + 1e-3
            {
                continue;
            }
            let on_surface = match s.surfaces {
                ScatterSurfaces::Any => true,
                ScatterSurfaces::StrokeStart => {
                    stroke.start_surface == Some(surface_owner(&self.world, hit.entity))
                }
                ScatterSurfaces::Selected => under_any(&self.world, hit.entity, &selected),
            };
            if !on_surface {
                continue;
            }
            let (path, saved, points) = &stroke.sources[pick];
            let turn = if s.random_rotation {
                Quat::from_rotation_y(yaw)
            } else {
                Quat::IDENTITY
            };
            let start = (turn * saved.rotation).normalize();
            let points: Vec<Vec3> = points.iter().map(|p| turn * (*p * size)).collect();
            let (pos, rotation) =
                surface_placement(hit.point, hit.normal, start, s.align_to_normal, &points);
            let mut prop_box = None;
            if s.avoid_overlaps {
                let delta = (rotation * start.inverse()).normalize();
                prop_box = Aabb::from_points(points.iter().map(|p| pos + delta * *p));
                if prop_box.is_some_and(|b| overlaps_any(b, &blockers, hit.entity)) {
                    continue;
                }
            }
            let t = Transform {
                translation: pos,
                rotation,
                scale: saved.scale * size,
            };
            let path = path.clone();
            let root = self
                .prefabs
                .instantiate(&mut self.world, &path, None, Some(t), true)
                .map_err(prefab_error)?;
            self.world
                .set_parent_keep_world(root, Some(folder))
                .map_err(|e| invalid(e.to_string()))?;
            taken.push(pos);
            if let Some(b) = prop_box {
                blockers.push((root, b));
            }
            stroke.placed.push(root);
            placed += 1;
        }
        self.world.update_global_transforms();
        Ok(placed)
    }

    /// One dab of an erasing stroke: removes the scattered props (of the
    /// stroke's prefabs, or any when it has none) whose origin lies within
    /// the brush disc around `centre`. Works like [`Self::scatter_dab`] on
    /// the edited world. Returns how many it removed.
    pub fn scatter_erase_dab(
        &mut self,
        stroke: &mut ScatterStroke,
        centre: Vec3,
        normal: Vec3,
    ) -> EditorResult<usize> {
        if self.is_playing() {
            return Err(invalid("stop the game to erase props"));
        }
        let n = normal.normalize_or_zero();
        if !centre.is_finite() || n == Vec3::ZERO {
            return Err(invalid("the brush needs a finite point and normal"));
        }
        let only: BTreeSet<&str> = stroke.settings.prefabs.iter().map(String::as_str).collect();
        let world = &self.world;
        let doomed: Vec<EntityId> = scattered(world)
            .into_iter()
            .filter(|&e| {
                only.is_empty()
                    || ember_runtime::core::prefab::membership_of(world, e)
                        .is_some_and(|m| m.is_root && only.contains(m.path.as_str()))
            })
            .filter(|&e| {
                let p = world.compute_global_transform(e).translation();
                off_axis(p, centre, n) <= stroke.settings.radius
                    && (p - centre).dot(n).abs() <= stroke.settings.radius * 2.0
            })
            .collect();
        for &e in &doomed {
            self.world
                .despawn(e)
                .map_err(|err| invalid(err.to_string()))?;
        }
        stroke.erased += doomed.len();
        Ok(doomed.len())
    }

    /// Scatters (or with `erase` removes) props with one dab at each of
    /// the surface points `dabs` (point, normal), as one undo step: a
    /// whole brush stroke for RPC clients. Returns (placed instances,
    /// erased count).
    pub fn scatter(
        &mut self,
        settings: &ScatterSettings,
        dabs: &[(Vec3, Vec3)],
        seed: u64,
        erase: bool,
    ) -> EditorResult<(Vec<EntityId>, usize)> {
        if self.is_editing() {
            return Err(invalid("another edit is in progress"));
        }
        let mut stroke = ScatterStroke::new(settings, seed)?;
        let label = stroke_label(&stroke.settings, erase);
        self.begin_edit(&label);
        let mut result = Ok(());
        for &(p, n) in dabs {
            let r = if erase {
                self.scatter_erase_dab(&mut stroke, p, n).map(|_| ())
            } else {
                self.scatter_dab(&mut stroke, p, n).map(|_| ())
            };
            if let Err(e) = r {
                result = Err(e);
                break;
            }
        }
        if let Err(e) = result {
            self.cancel_edit();
            return Err(e);
        }
        self.end_edit();
        Ok((stroke.placed, stroke.erased))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{MeshRenderer, Primitive};

    /// A project with a rock prefab (a cube) and no other meshes.
    fn project() -> (tempfile::TempDir, EditorCore, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.edit("clear", |w, _| {
            for id in w.entities() {
                if w.contains(id) && w.has::<MeshRenderer>(id) {
                    w.despawn(id).map_err(|e| invalid(e.to_string()))?;
                }
            }
            Ok(())
        })
        .unwrap();
        let rock = core.create_entity("Rock", None, None).unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                rock,
                MeshRenderer::primitive(Primitive::Cube, Default::default()),
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        let path = core.create_prefab(rock, "prefabs/rock.prefab.ron").unwrap();
        core.delete_entities(&[rock]).unwrap();
        (dir, core, path)
    }

    fn settings(path: &str) -> ScatterSettings {
        ScatterSettings {
            prefabs: vec![path.to_string()],
            radius: 4.0,
            density: 0.5,
            ..Default::default()
        }
    }

    #[test]
    fn the_default_brush_places_a_few_spaced_props_per_dab() {
        let s = ScatterSettings::default();
        assert!((2..=4).contains(&s.per_dab()), "{}", s.per_dab());
        assert!(s.spacing() > 2.0, "{}", s.spacing());
    }

    #[test]
    fn a_stroke_scatters_into_a_folder_as_one_undo_step() {
        let (_d, mut core, path) = project();
        let s = settings(&path);
        let undo = core.history.undo_len();
        let (placed, _) = core
            .scatter(
                &s,
                &[(Vec3::ZERO, Vec3::Y), (Vec3::new(3.0, 0.0, 0.0), Vec3::Y)],
                7,
                false,
            )
            .unwrap();
        assert_eq!(core.history.undo_len(), undo + 1, "one undo step");
        assert!(placed.len() >= s.per_dab(), "{}", placed.len());
        let folder = core.world.parent(placed[0]).unwrap();
        assert!(is_scatter_folder(&core.world, folder));
        assert_eq!(core.world.name(folder), "Scatter: Rock");
        assert_eq!(
            core.history.undo_label(),
            Some("Scatter Rock"),
            "names the props once"
        );
        // A folder named by an earlier version keeps receiving strokes.
        core.rename_entity(folder, "Scatter: rock").unwrap();
        let (more, _) = core
            .scatter(&s, &[(Vec3::new(30.0, 0.0, 0.0), Vec3::Y)], 3, false)
            .unwrap();
        assert_eq!(core.world.parent(more[0]), Some(folder));
        // With an active folder, a stroke's folder goes inside it.
        let level = core.create_scene_folder("Level", None, &[]).unwrap();
        core.set_active_folder(Some(level)).unwrap();
        let (inside, _) = core
            .scatter(&s, &[(Vec3::new(60.0, 0.0, 0.0), Vec3::Y)], 5, false)
            .unwrap();
        let nested = core.world.parent(inside[0]).unwrap();
        assert_ne!(nested, folder);
        assert!(is_scatter_folder(&core.world, nested));
        assert_eq!(core.world.parent(nested), Some(level));
        core.undo().unwrap();
        core.set_active_folder(None).unwrap();
        core.undo().unwrap();
        core.undo().unwrap();
        core.undo().unwrap();
        for &p in &placed {
            assert_eq!(core.world.parent(p), Some(folder));
            let t = core.world.global_transform(p).to_transform();
            // Resting on the ground, inside the brushes, at the asked sizes.
            assert!(
                (t.translation.y - t.scale.y * 0.5).abs() < 1e-4,
                "{}",
                t.translation
            );
            assert!(t.translation.x.abs() <= 7.01 && t.translation.z.abs() <= 4.01);
            assert!((0.79..=1.21).contains(&t.scale.x), "{}", t.scale);
        }
        // Never closer together than the spacing.
        let pts: Vec<Vec3> = placed
            .iter()
            .map(|&p| core.world.global_transform(p).translation())
            .collect();
        for (i, a) in pts.iter().enumerate() {
            for b in &pts[i + 1..] {
                assert!(a.distance(*b) >= s.spacing() - 1e-4);
            }
        }
        // The same seed replays the same stroke.
        core.undo().unwrap();
        assert!(!core.world.contains(folder));
        let (again, _) = core
            .scatter(
                &s,
                &[(Vec3::ZERO, Vec3::Y), (Vec3::new(3.0, 0.0, 0.0), Vec3::Y)],
                7,
                false,
            )
            .unwrap();
        let pts2: Vec<Vec3> = again
            .iter()
            .map(|&p| core.world.global_transform(p).translation())
            .collect();
        assert_eq!(pts, pts2);
        let folder = core.world.parent(again[0]).unwrap();
        // A second stroke fills the same folder and never piles up.
        let before = scattered(&core.world).len();
        core.scatter(&s, &[(Vec3::ZERO, Vec3::Y)], 8, false)
            .unwrap();
        let all = scattered(&core.world);
        assert!(all.len() >= before);
        assert!(all.iter().all(|&e| core.world.parent(e) == Some(folder)));
    }

    #[test]
    fn props_rest_on_surfaces_and_can_follow_their_slope() {
        let (_d, mut core, path) = project();
        let slab = core
            .create_entity(
                "Slab",
                None,
                Some(Transform {
                    translation: Vec3::new(0.0, 1.0, 0.0),
                    scale: Vec3::new(20.0, 2.0, 20.0),
                    ..Default::default()
                }),
            )
            .unwrap();
        core.edit("mesh", |w, _| {
            w.insert(
                slab,
                MeshRenderer::primitive(Primitive::Cube, Default::default()),
            )
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        let mut s = settings(&path);
        s.random_rotation = false;
        s.scale_min = 1.0;
        s.scale_max = 1.0;
        let (placed, _) = core
            .scatter(&s, &[(Vec3::new(0.0, 2.0, 0.0), Vec3::Y)], 1, false)
            .unwrap();
        for &p in &placed {
            let t = core.world.global_transform(p).to_transform();
            assert!((t.translation.y - 2.5).abs() < 1e-4, "on the slab's top");
            assert!(t.rotation.abs_diff_eq(Quat::IDENTITY, 1e-5));
            assert_eq!(t.scale, Vec3::ONE);
        }
        // Aligned to a wall's normal, they stand out of it.
        s.align_to_normal = true;
        let (side, _) = core
            .scatter(&s, &[(Vec3::new(10.0, 1.0, 0.0), Vec3::X)], 2, false)
            .unwrap();
        assert!(!side.is_empty());
        for &p in &side {
            let t = core.world.global_transform(p).to_transform();
            assert!((t.rotation * Vec3::Y).abs_diff_eq(Vec3::X, 1e-4));
            assert!((t.translation.x - 10.5).abs() < 1e-4, "{}", t.translation);
        }
    }

    #[test]
    fn erasing_removes_only_scattered_props_under_the_brush() {
        let (_d, mut core, path) = project();
        let s = settings(&path);
        let (placed, _) = core
            .scatter(&s, &[(Vec3::ZERO, Vec3::Y)], 3, false)
            .unwrap();
        // A hand-placed rock next to them stays.
        let mine = core
            .instantiate_prefab(&path, None, Some(Vec3::new(0.5, 0.0, 0.5)))
            .unwrap();
        let mut small = s.clone();
        small.radius = 2.0;
        let undo = core.history.undo_len();
        let (_, erased) = core
            .scatter(&small, &[(Vec3::ZERO, Vec3::Y)], 0, true)
            .unwrap();
        assert_eq!(core.history.undo_len(), undo + 1);
        assert!(core.world.contains(mine));
        let left = scattered(&core.world);
        assert_eq!(left.len() + erased, placed.len());
        for &e in &left {
            let p = core.world.global_transform(e).translation();
            assert!(Vec3::new(p.x, 0.0, p.z).length() > 2.0 - 1e-4);
        }
        // Another prefab's brush leaves these alone.
        let other = ScatterSettings {
            prefabs: vec!["prefabs/tree.prefab.ron".into()],
            radius: 50.0,
            ..s.clone()
        };
        let (_, erased) = core
            .scatter(&other, &[(Vec3::ZERO, Vec3::Y)], 0, true)
            .unwrap();
        assert_eq!(erased, 0);
    }

    #[test]
    fn bad_settings_and_failed_strokes_change_nothing() {
        let (_d, mut core, path) = project();
        for bad in [
            ScatterSettings {
                radius: 0.0,
                ..settings(&path)
            },
            ScatterSettings {
                density: f32::NAN,
                ..settings(&path)
            },
            ScatterSettings {
                scale_min: 2.0,
                scale_max: 1.0,
                ..settings(&path)
            },
            ScatterSettings {
                prefabs: vec!["../x.prefab.ron".into()],
                ..settings(&path)
            },
        ] {
            assert!(
                core.scatter(&bad, &[(Vec3::ZERO, Vec3::Y)], 0, false)
                    .is_err()
            );
        }
        let undo = core.history.undo_len();
        let missing = ScatterSettings {
            prefabs: vec!["prefabs/none.prefab.ron".into()],
            ..settings(&path)
        };
        assert!(
            core.scatter(&missing, &[(Vec3::ZERO, Vec3::Y)], 0, false)
                .is_err()
        );
        assert!(
            core.scatter(
                &ScatterSettings::default(),
                &[(Vec3::ZERO, Vec3::Y)],
                0,
                false
            )
            .is_err()
        );
        assert_eq!(core.history.undo_len(), undo);
        assert!(scattered(&core.world).is_empty());
        assert!(!core.is_editing());
    }

    /// A box mesh entity (a unit cube scaled) at `t`.
    fn block(core: &mut EditorCore, name: &str, t: Transform) -> EntityId {
        let id = core.create_entity(name, None, None).unwrap();
        core.edit("block", |w, _| {
            w.insert(
                id,
                MeshRenderer::primitive(Primitive::Cube, Default::default()),
            )
            .and_then(|_| w.insert(id, t))
            .map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        core.world.update_global_transforms();
        id
    }

    #[test]
    fn surface_filters_keep_props_off_walls_slopes_and_other_objects() {
        let (_d, mut core, path) = project();
        // A wall 2 m high beside where the brush paints the ground.
        let wall = block(
            &mut core,
            "Wall",
            Transform {
                translation: Vec3::new(2.0, 1.0, 0.0),
                scale: Vec3::new(1.0, 2.0, 8.0),
                ..Default::default()
            },
        );
        let wall_box = core.subtree_bounds(&[wall]).unwrap();
        let s = ScatterSettings {
            density: 2.0,
            ..settings(&path)
        };
        let paint = |core: &mut EditorCore, s: &ScatterSettings| {
            let (placed, _) = core
                .scatter(s, &[(Vec3::ZERO, Vec3::Y)], 11, false)
                .unwrap();
            let boxes: Vec<Aabb> = placed
                .iter()
                .map(|&p| core.subtree_bounds(&[p]).unwrap())
                .collect();
            core.undo().unwrap();
            boxes
        };
        let on_wall = |b: &Aabb| b.min.y > wall_box.max.y - 0.01;
        let into_wall = |b: &Aabb| overlaps_any(*b, &[(wall, wall_box)], None);
        // Anything under the brush: the wall's top gets props too, and
        // some poke into the wall from the ground.
        let any = paint(&mut core, &s);
        assert!(any.iter().any(on_wall), "the brush covers the wall's top");
        assert!(any.iter().any(|b| !on_wall(b) && into_wall(b)));
        // Where the stroke starts (the ground): never the wall's top.
        let start = ScatterSettings {
            surfaces: ScatterSurfaces::StrokeStart,
            ..s.clone()
        };
        let ground = paint(&mut core, &start);
        assert!(!ground.is_empty());
        assert!(!ground.iter().any(on_wall));
        // Avoiding overlaps: nothing pokes into the wall.
        let clear = paint(
            &mut core,
            &ScatterSettings {
                avoid_overlaps: true,
                ..start.clone()
            },
        );
        assert!(!clear.is_empty());
        assert!(!clear.iter().any(into_wall), "{clear:?}");
        for (i, a) in clear.iter().enumerate() {
            for b in &clear[i + 1..] {
                assert!(
                    !overlaps_any(*a, &[(wall, *b)], None),
                    "props poke into each other: {a:?} {b:?}"
                );
            }
        }
        // Selected objects only: just the wall's top, and a clear error
        // without a selection.
        let selected = ScatterSettings {
            surfaces: ScatterSurfaces::Selected,
            ..s.clone()
        };
        core.selection.set(None);
        let undo = core.history.undo_len();
        assert!(
            core.scatter(&selected, &[(Vec3::ZERO, Vec3::Y)], 1, false)
                .is_err()
        );
        assert_eq!(
            core.history.undo_len(),
            undo,
            "a refused stroke changes nothing"
        );
        core.selection.set(Some(wall));
        let tops = paint(&mut core, &selected);
        assert!(!tops.is_empty());
        assert!(tops.iter().all(on_wall));
        // A 50° slab (its ends slope 40°): painted with any slope, skipped
        // when only gentle slopes are allowed.
        let slab = block(
            &mut core,
            "Slab",
            Transform {
                translation: Vec3::new(40.0, 4.0, 0.0),
                rotation: Quat::from_rotation_z(50f32.to_radians()),
                scale: Vec3::new(8.0, 0.2, 8.0),
            },
        );
        core.selection.set(Some(slab));
        let at = [(Vec3::new(40.0, 4.0, 0.0), Vec3::Y)];
        let (steep, _) = core.scatter(&selected, &at, 2, false).unwrap();
        assert!(!steep.is_empty());
        core.undo().unwrap();
        let level_only = ScatterSettings {
            max_slope: 30.0,
            ..selected.clone()
        };
        let (none, _) = core.scatter(&level_only, &at, 2, false).unwrap();
        assert!(none.is_empty());
        assert!((slope_degrees(Vec3::new(0.0, 1.0, 0.0))).abs() < 1e-3);
        // Bad slopes are refused.
        let bad = ScatterSettings {
            max_slope: f32::NAN,
            ..s
        };
        assert!(bad.validated().is_err());
    }
}
