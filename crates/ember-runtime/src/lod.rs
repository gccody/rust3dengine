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
    if !distance.is_finite() {
        return (0.0, 0.0);
    }
    (size_at(camera, distance, radius), distance)
}

/// The screen size [`screen_size`] measures for a sphere of `radius` whose centre is
/// `distance` (finite) from `camera`.
fn size_at(camera: &CameraDesc, distance: f32, radius: f32) -> f32 {
    if !radius.is_finite() || radius <= 0.0 {
        return 0.0;
    }
    if let Some(h) = camera.ortho_half_extent() {
        return radius / h;
    }
    if distance <= radius {
        return f32::INFINITY;
    }
    radius / (distance * half_fov_tan(camera))
}

/// `tan(fov / 2)` of a perspective camera, its field of view sanitized.
fn half_fov_tan(camera: &CameraDesc) -> f32 {
    let fov = if camera.fov_y_radians.is_finite() {
        camera.fov_y_radians.clamp(0.01, 3.1)
    } else {
        std::f32::consts::FRAC_PI_3
    };
    (fov * 0.5).tan()
}

/// How far (metres) `camera` may move from its position before [`Lod::select`] could pick
/// anything but `choice` for a sphere at `centre` of `radius`, when `choice` was picked
/// last (the hysteresis memory), the camera keeps its projection and the sphere stays.
/// 0 when it cannot tell.
///
/// The level depends on the camera only through its projection and the sphere's distance,
/// and the size falls as the distance grows, so `choice` stands over an interval of
/// distances ([`Lod::kept_sizes`] turned into distances, then distance culling). Both ends
/// are checked with `select` itself, a little inside: `select` is monotonic in the
/// distance, so every distance between them picks `choice`, and a camera that moved less
/// than the slack cannot have left the interval (its distance changed by at most as much).
/// So the render bridge can skip choosing again: it is exact, not a heuristic.
#[must_use]
pub fn choice_slack(
    lod: &Lod,
    choice: LodChoice,
    camera: &CameraDesc,
    centre: Vec3,
    radius: f32,
) -> f32 {
    let distance = centre.distance(camera.position);
    if !distance.is_finite() {
        return 0.0;
    }
    let (from, below) = lod.kept_sizes(choice);
    // The distances whose size is in `[from, below)`: beyond `near`, up to `far`.
    let (mut near, mut far) =
        if radius.is_finite() && radius > 0.0 && camera.ortho_half_extent().is_none() {
            let k = half_fov_tan(camera);
            // size < below beyond r / (k · below) (and outside the sphere, which is infinite).
            let near = if below == f32::INFINITY {
                f32::NEG_INFINITY
            } else if below > 0.0 {
                radius.max(radius / (k * below))
            } else {
                f32::INFINITY
            };
            // size >= from up to r / (k · from).
            let far = if from > 0.0 {
                radius / (k * from)
            } else {
                f32::INFINITY
            };
            (near, far)
        } else {
            // The size does not depend on the distance.
            let size = size_at(camera, distance, radius);
            if size >= from && size < below {
                (f32::NEG_INFINITY, f32::INFINITY)
            } else {
                (f32::INFINITY, f32::NEG_INFINITY)
            }
        };
    if lod.force_level.is_none() && lod.cull_distance.is_finite() && lod.cull_distance > 0.0 {
        if choice == LodChoice::Culled {
            // Culled by distance beyond the limit over the hysteresis, whatever the size.
            near = near.min(lod.cull_distance / (1.0 + lod.hysteresis_clamped()));
            far = f32::INFINITY;
        } else {
            far = far.min(lod.cull_distance);
        }
    }
    // A little inside, then checked. (No lower limit: the distance cannot fall below 0.)
    let open_near = near <= 0.0;
    let near = if near.is_finite() {
        near * (1.0 + 1e-4) + 1e-5
    } else {
        near.max(0.0)
    };
    let far = if far.is_finite() {
        far * (1.0 - 1e-4) - 1e-5
    } else {
        far
    };
    if !(near <= distance && distance <= far) {
        return 0.0;
    }
    let picks = |d: f32| {
        let d = d.min(f32::MAX);
        lod.select(size_at(camera, d, radius), d, Some(choice)) == choice
    };
    if !picks(near) || !picks(far) {
        return 0.0;
    }
    // Room for the rounding of the distances measured later.
    let room = if open_near {
        f32::INFINITY
    } else {
        distance - near
    };
    let slack = room.min(far - distance) - 1e-4 * distance - 1e-5;
    if slack.is_nan() { 0.0 } else { slack.max(0.0) }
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
    fn a_camera_within_the_slack_keeps_the_choice() {
        let level = |s: f32| LodLevel {
            mesh: MeshSource::default(),
            screen_size: s,
        };
        let cases = [
            Lod {
                levels: vec![level(0.5), level(0.25)],
                ..Lod::default()
            },
            Lod {
                levels: vec![level(0.5), level(0.1)],
                cull_screen_size: 0.02,
                hysteresis: 0.3,
                ..Lod::default()
            },
            Lod {
                levels: vec![level(0.4)],
                cull_distance: 25.0,
                ..Lod::default()
            },
            Lod {
                levels: vec![level(0.4)],
                force_level: Some(1),
                ..Lod::default()
            },
        ];
        let cameras = [
            |eye: Vec3| CameraDesc::look_at(eye, Vec3::ZERO, 1.0, 0.1, 1000.0),
            |eye: Vec3| CameraDesc::look_at(eye, Vec3::ZERO, 0.3, 0.1, 1000.0),
            |eye: Vec3| CameraDesc::orthographic(eye, Vec3::ZERO, 4.0, 0.1, 1000.0),
        ];
        // A deterministic walk: positions, then moves within the slack in all directions.
        let mut seed = 0x2545_f491_u32;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32
        };
        let (mut kept, mut moves) = (0, 0);
        for lod in &cases {
            for camera in cameras {
                for radius in [0.3f32, 1.0, 4.0] {
                    let centre = Vec3::new(1.0, -2.0, 0.5);
                    let mut previous = None;
                    for step in 0..400 {
                        let distance = 0.1 + step as f32 * 0.2;
                        let dir = Vec3::new(random() - 0.5, random() - 0.5, random() - 0.5)
                            .normalize_or(Vec3::Z);
                        let cam = camera(centre + dir * distance);
                        let (size, d) = screen_size(&cam, centre, radius);
                        let choice = lod.select(size, d, previous);
                        previous = Some(choice);
                        let slack = choice_slack(lod, choice, &cam, centre, radius);
                        assert!(slack >= 0.0);
                        kept += usize::from(slack > 0.0);
                        for _ in 0..8 {
                            let towards = Vec3::new(random() - 0.5, random() - 0.5, random() - 0.5)
                                .normalize_or(Vec3::X);
                            let moved = camera(cam.position + towards * slack.min(1e3) * random());
                            let (size, d) = screen_size(&moved, centre, radius);
                            assert_eq!(
                                lod.select(size, d, Some(choice)),
                                choice,
                                "{lod:?} r {radius} at {distance}: slack {slack}"
                            );
                            moves += 1;
                        }
                    }
                }
            }
        }
        // Most positions are well inside a level's distances.
        assert!(kept * 10 > moves / 8 * 9, "{kept} of {}", moves / 8);
        // Garbage gives no slack rather than a wrong one.
        let lod = &cases[0];
        let cam = cameras[0](Vec3::new(0.0, 0.0, 10.0));
        assert_eq!(
            choice_slack(lod, LodChoice::Level(0), &cam, Vec3::splat(f32::NAN), 1.0),
            0.0
        );
        // A choice that the camera would not keep has none.
        assert_eq!(
            choice_slack(lod, LodChoice::Level(0), &cam, Vec3::ZERO, 0.01),
            0.0
        );
        // A forced level stands wherever the camera goes.
        assert_eq!(
            choice_slack(&cases[3], LodChoice::Level(1), &cam, Vec3::ZERO, 1.0),
            f32::INFINITY
        );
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
