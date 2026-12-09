//! Level of detail in the runtime: how big an object is on screen (the input of
//! [`ember_core::Lod::select`]), and how imported models with `<name>_LOD<n>` meshes become
//! one entity with a [`Lod`] component.
//!
//! The selection itself is plain data logic in `ember-core`; the render bridge
//! ([`crate::render::SceneRenderer`]) measures each object with [`screen_size`] from the
//! view's camera, remembers the previous choice per entity and view (hysteresis) and draws
//! the chosen mesh. Keeping the measurement here (not in the renderer) respects the crate boundary:
//! the renderer only ever sees the mesh that was picked.
//!
//! Cross-fades ([`LodFade`], [`advance_fade`]) are plain state too: the bridge draws both
//! levels of a fading entity with complementary [`ember_renderer::DrawItem::fade`] values
//! ([`LodFade::fades`]) and the renderer dithers them per pixel.

use std::collections::{BTreeMap, BTreeSet};

use ember_core::glam::{Mat4, Vec3};
use ember_core::lod::{default_screen_size, parse_lod_suffix};
use ember_core::{Lod, LodChoice, LodLevel, MeshSource};
use ember_renderer::{Aabb, CameraDesc};

use crate::render::ModelNode;

/// Bounding sphere `(centre, radius)` of a local-space box under `transform` (the radius
/// grows with the largest axis scale, so non-uniform scale stays conservative).
#[must_use]
pub fn bounding_sphere(bounds: &Aabb, transform: &Mat4) -> (Vec3, f32) {
    let centre = transform.transform_point3((bounds.min + bounds.max) * 0.5);
    let half = (bounds.max - bounds.min) * 0.5;
    let scale = transform
        .x_axis
        .truncate()
        .length()
        .max(transform.y_axis.truncate().length())
        .max(transform.z_axis.truncate().length());
    (centre, half.length() * scale)
}

/// `(screen size, distance)` of a sphere seen by `camera`: the fraction of the view height
/// its diameter covers (perspective: `r / (d · tan(fov / 2))`; orthographic: `r / half
/// height`) and its centre's distance from the camera. A camera inside the sphere sees it
/// as infinitely large. Garbage input gives a size of 0 (the coarsest level).
#[must_use]
pub fn screen_size(camera: &CameraDesc, centre: Vec3, radius: f32) -> (f32, f32) {
    let distance = centre.distance(camera.position);
    if !radius.is_finite() || !distance.is_finite() || radius <= 0.0 {
        return (0.0, if distance.is_finite() { distance } else { 0.0 });
    }
    if let Some(h) = camera.ortho_half_extent() {
        return (radius / h, distance);
    }
    if distance <= radius {
        return (f32::INFINITY, distance);
    }
    let fov = if camera.fov_y_radians.is_finite() {
        camera.fov_y_radians.clamp(0.01, 3.1)
    } else {
        std::f32::consts::FRAC_PI_3
    };
    (radius / (distance * (fov * 0.5).tan()), distance)
}

/// A level-of-detail switch being cross-faded in the live view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodFade {
    /// What was drawn before the switch (it fades out).
    pub from: LodChoice,
    /// How far the fade is, in `0..1` (the new level's share of the pixels).
    pub progress: f32,
}

impl LodFade {
    /// The [`ember_renderer::DrawItem::fade`] values `(new level, old level)`: complementary
    /// dither ranges, so every pixel shows exactly one of them. Never 0 (that would draw a
    /// level whole).
    #[must_use]
    pub fn fades(&self) -> (f32, f32) {
        let p = if self.progress.is_finite() {
            self.progress.clamp(1.0 / 256.0, 1.0 - 1.0 / 256.0)
        } else {
            0.5
        };
        (p, -p)
    }
}

/// This frame's cross-fade of an entity that draws `choice` now and drew `previous` (its
/// choice and fade) last frame, `dt` seconds ago; `fade_time` is the sanitized
/// [`Lod::fade_time`]. A new switch starts a fade, a switch back to the level a fade came
/// from reverses it from where it was (no jump), and a fade ends once it is complete. The
/// first frame and a `fade_time` of 0 switch instantly.
#[must_use]
pub fn advance_fade(
    previous: Option<(LodChoice, Option<LodFade>)>,
    choice: LodChoice,
    fade_time: f32,
    dt: f32,
) -> Option<LodFade> {
    if fade_time.is_nan() || fade_time <= 0.0 {
        return None;
    }
    let (last, fade) = previous?;
    let fade = if last == choice {
        fade?
    } else {
        match fade {
            Some(f) if f.from == choice => LodFade {
                from: last,
                progress: 1.0 - f.progress,
            },
            _ => LodFade {
                from: last,
                progress: 0.0,
            },
        }
    };
    let step = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
    let progress = fade.progress + step / fade_time;
    (progress < 1.0).then_some(LodFade { progress, ..fade })
}

/// A level-of-detail group found in a model: node indices of LOD 0 and the coarser levels
/// (in level order).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LodGroup {
    /// The node drawn at full detail (gets the [`Lod`] component).
    pub primary: usize,
    /// Nodes of the coarser levels, finest first.
    pub levels: Vec<usize>,
}

/// Finds the LOD groups of a model: sibling mesh nodes named `<base>_LOD<n>` (siblings
/// named exactly `<base>` count as level 0 when there is no `_LOD0`). Groups need at least
/// two meshes.
///
/// Siblings may share a name (instanced props are often exported as several `Crate`
/// nodes, each with its own `Crate_LOD1`): the k-th node of every level forms group k, in
/// document order, which is also the order [`ember_renderer::mesh_process`] generates
/// levels in. Every mesh node is therefore either drawn on its own, the primary of one
/// group or a level of one group, never drawn twice.
#[must_use]
pub fn lod_groups(nodes: &[ModelNode]) -> Vec<LodGroup> {
    // (parent, base) → level → nodes of that level in document order.
    type Levels = BTreeMap<u32, Vec<usize>>;
    let mut groups: BTreeMap<(Option<usize>, &str), Levels> = BTreeMap::new();
    for (i, node) in nodes.iter().enumerate() {
        if !node.has_mesh {
            continue;
        }
        if let Some((base, level)) = parse_lod_suffix(&node.name) {
            groups
                .entry((node.parent, base))
                .or_default()
                .entry(level)
                .or_default()
                .push(i);
        }
    }
    // Plain `<base>` siblings are level 0 when no `_LOD0` exists.
    let mut plain: BTreeMap<(Option<usize>, &str), Vec<usize>> = BTreeMap::new();
    for (i, node) in nodes.iter().enumerate() {
        let key = (node.parent, node.name.as_str());
        if node.has_mesh && groups.contains_key(&key) {
            plain.entry(key).or_default().push(i);
        }
    }
    for (key, list) in plain {
        if let Some(levels) = groups.get_mut(&key) {
            levels.entry(0).or_insert(list);
        }
    }
    let mut out = Vec::new();
    for levels in groups.into_values() {
        let copies = levels.values().map(Vec::len).max().unwrap_or(0);
        for k in 0..copies {
            let mut members = levels.values().filter_map(|list| list.get(k).copied());
            let Some(primary) = members.next() else {
                continue;
            };
            let rest: Vec<usize> = members.collect();
            if !rest.is_empty() {
                out.push(LodGroup {
                    primary,
                    levels: rest,
                });
            }
        }
    }
    out
}

/// The [`Lod`] component of a group in the model at `path`: each level gets the default
/// screen size of its position (0.5, 0.25, ...); nothing is culled.
#[must_use]
pub fn group_component(group: &LodGroup, path: &str) -> Lod {
    Lod {
        levels: group
            .levels
            .iter()
            .enumerate()
            .map(|(i, &node)| LodLevel {
                mesh: MeshSource::Gltf {
                    path: path.to_string(),
                    node,
                },
                screen_size: default_screen_size(i + 1),
            })
            .collect(),
        ..Lod::default()
    }
}

/// Nodes whose meshes are drawn through another node's [`Lod`] (every non-primary level).
#[must_use]
pub fn lod_level_nodes(groups: &[LodGroup]) -> BTreeSet<usize> {
    groups
        .iter()
        .flat_map(|g| g.levels.iter().copied())
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn fades_start_advance_reverse_and_end() {
        use super::{LodFade, advance_fade};
        use ember_core::LodChoice::{Culled, Level};
        // The first frame and a zero fade time switch instantly.
        assert_eq!(advance_fade(None, Level(1), 0.5, 0.1), None);
        assert_eq!(
            advance_fade(Some((Level(0), None)), Level(1), 0.0, 0.1),
            None
        );
        assert_eq!(
            advance_fade(Some((Level(0), None)), Level(1), f32::NAN, 0.1),
            None
        );
        // A switch starts a fade from the old level, advanced by this frame's time.
        let f = advance_fade(Some((Level(0), None)), Level(1), 0.5, 0.1).unwrap();
        assert_eq!(f.from, Level(0));
        assert!((f.progress - 0.2).abs() < 1e-6);
        // It keeps going while the choice stays, and ends when complete.
        let f = advance_fade(Some((Level(1), Some(f))), Level(1), 0.5, 0.2).unwrap();
        assert!((f.progress - 0.6).abs() < 1e-6);
        assert_eq!(
            advance_fade(Some((Level(1), Some(f))), Level(1), 0.5, 0.2),
            None
        );
        // Switching back mid-fade reverses it from where it was.
        let back = advance_fade(Some((Level(1), Some(f))), Level(0), 0.5, 0.0).unwrap();
        assert_eq!(back.from, Level(1));
        assert!((back.progress - 0.4).abs() < 1e-6);
        // A third level starts over from the level drawn last.
        let other = advance_fade(Some((Level(1), Some(f))), Culled, 0.5, 0.0).unwrap();
        assert_eq!((other.from, other.progress), (Level(1), 0.0));
        // Garbage time does not advance.
        let stuck = advance_fade(Some((Level(1), Some(f))), Level(1), 0.5, f32::NAN).unwrap();
        assert_eq!(stuck.progress, f.progress);
        // The draw fades are complementary and never 0.
        let (new, old) = LodFade {
            from: Level(0),
            progress: 0.0,
        }
        .fades();
        assert!(new > 0.0 && old == -new);
        let (new, _) = LodFade {
            from: Level(0),
            progress: f32::NAN,
        }
        .fades();
        assert_eq!(new, 0.5);
        assert!(
            LodFade {
                from: Level(0),
                progress: 2.0
            }
            .fades()
            .0 < 1.0
        );
    }

    use ember_core::glam::Quat;
    use ember_core::{LodChoice, Transform};

    use super::*;

    fn node(name: &str, parent: Option<usize>, has_mesh: bool) -> ModelNode {
        ModelNode {
            name: name.into(),
            parent,
            transform: Transform::default(),
            has_mesh,
            skin: None,
            bounds: None,
            visible: true,
            physics: None,
        }
    }

    #[test]
    fn screen_size_follows_distance_and_fov() {
        let cam = CameraDesc::look_at(Vec3::ZERO, Vec3::NEG_Z, 1.0, 0.1, 1000.0);
        let (near, d) = screen_size(&cam, Vec3::new(0.0, 0.0, -10.0), 1.0);
        assert!((d - 10.0).abs() < 1e-5);
        assert!((near - 1.0 / (10.0 * 0.5f32.tan())).abs() < 1e-5);
        let (far, _) = screen_size(&cam, Vec3::new(0.0, 0.0, -20.0), 1.0);
        assert!(
            (far - near / 2.0).abs() < 1e-5,
            "half the size at twice the distance"
        );
        assert_eq!(screen_size(&cam, Vec3::ZERO, 1.0).0, f32::INFINITY);
        assert_eq!(screen_size(&cam, Vec3::ONE, f32::NAN).0, 0.0);
        assert_eq!(screen_size(&cam, Vec3::splat(f32::NAN), 1.0), (0.0, 0.0));
        let ortho = CameraDesc::orthographic(Vec3::ZERO, Vec3::NEG_Z, 5.0, 0.1, 100.0);
        assert_eq!(screen_size(&ortho, Vec3::new(0.0, 0.0, -50.0), 1.0).0, 0.2);
    }

    #[test]
    fn spheres_cover_scaled_boxes() {
        let b = Aabb {
            min: Vec3::splat(-0.5),
            max: Vec3::splat(0.5),
        };
        let m = Mat4::from_scale_rotation_translation(
            Vec3::new(1.0, 4.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(3.0, 0.0, 0.0),
        );
        let (c, r) = bounding_sphere(&b, &m);
        assert!(c.abs_diff_eq(Vec3::new(3.0, 0.0, 0.0), 1e-6));
        assert!((r - 3f32.sqrt() * 0.5 * 4.0).abs() < 1e-5);
    }

    #[test]
    fn a_moving_camera_switches_levels() {
        let lod = Lod {
            levels: vec![
                LodLevel {
                    mesh: MeshSource::default(),
                    screen_size: 0.5,
                },
                LodLevel {
                    mesh: MeshSource::default(),
                    screen_size: 0.1,
                },
            ],
            cull_screen_size: 0.02,
            ..Lod::default()
        };
        let mut prev = None;
        let mut seen = Vec::new();
        for z in [2.0, 5.0, 10.0, 60.0, 200.0, 60.0, 2.0] {
            let cam = CameraDesc::look_at(Vec3::new(0.0, 0.0, z), Vec3::ZERO, 1.0, 0.1, 1000.0);
            let (size, d) = screen_size(&cam, Vec3::ZERO, 1.0);
            let c = lod.select(size, d, prev);
            seen.push(c);
            prev = Some(c);
        }
        use LodChoice::*;
        assert_eq!(
            seen,
            vec![
                Level(0),
                Level(1),
                Level(1),
                Level(2),
                Culled,
                Level(2),
                Level(0)
            ]
        );
    }

    #[test]
    fn lod_groups_from_node_names() {
        let nodes = vec![
            node("Root", None, false),
            node("Rock_LOD0", Some(0), true),
            node("Rock_LOD2", Some(0), true),
            node("Rock_LOD1", Some(0), true),
            node("Tree", Some(0), true),
            node("Tree_lod1", Some(0), true),
            node("Lonely_LOD1", Some(0), true),
            node("Empty_LOD0", Some(0), false),
            node("Empty_LOD1", Some(0), true),
            // Same base under another parent: a separate group.
            node("Rock_LOD0", None, true),
            node("Rock_LOD1", None, true),
        ];
        let groups = lod_groups(&nodes);
        assert_eq!(
            groups,
            vec![
                LodGroup {
                    primary: 9,
                    levels: vec![10]
                },
                LodGroup {
                    primary: 1,
                    levels: vec![3, 2]
                },
                LodGroup {
                    primary: 4,
                    levels: vec![5]
                },
            ]
        );
        let lod = group_component(&groups[1], "rock.glb");
        assert_eq!(lod.levels.len(), 2);
        assert_eq!(
            lod.levels[0].mesh,
            MeshSource::Gltf {
                path: "rock.glb".into(),
                node: 3
            }
        );
        assert_eq!(lod.levels[1].screen_size, 0.25);
        assert_eq!(lod_level_nodes(&groups), BTreeSet::from([2, 3, 5, 10]));
        assert!(lod_groups(&[]).is_empty());
    }

    /// Same-named siblings pair up in document order: each copy is drawn once, through
    /// its own group (the generated layout of two `Crate` nodes with two levels).
    #[test]
    fn same_named_siblings_form_one_group_each() {
        let nodes = vec![
            node("Crate", None, true),
            node("Crate", None, true),
            node("Crate_LOD1", None, true),
            node("Crate_LOD1", None, true),
            node("Crate_LOD2", None, true),
            node("Crate_LOD2", None, true),
            // A third copy without levels stays a plain mesh.
            node("Crate", None, true),
        ];
        let groups = lod_groups(&nodes);
        assert_eq!(
            groups,
            vec![
                LodGroup {
                    primary: 0,
                    levels: vec![2, 4]
                },
                LodGroup {
                    primary: 1,
                    levels: vec![3, 5]
                },
            ]
        );
        let levels = lod_level_nodes(&groups);
        let primaries: BTreeSet<usize> = groups.iter().map(|g| g.primary).collect();
        assert!(levels.is_disjoint(&primaries));
        assert!(!levels.contains(&6));
    }
}
