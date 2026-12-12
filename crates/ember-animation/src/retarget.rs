//! Retargeting: playing one skeleton's clips on another.
//!
//! Animation libraries are bought or captured for one character and reused on many: a
//! mannequin's walk cycle on a taller hero, a Mixamo clip on a rig exported from Blender with
//! other bone names and other bone axes. A clip stores *local* bone rotations, and those only
//! mean the same pose on two skeletons whose bones point the same way at rest, which they
//! rarely do. So, like Godot's and Unreal's retargeters, this module retargets in world space
//! relative to the rest poses:
//!
//! * every bone's *world* rotation change from its rest pose on the source is applied to the
//!   matching target bone's world rest rotation (`G_t = G_s · G_s,rest⁻¹ · G_t,rest`), then
//!   turned back into a local rotation under the target parent. Different bone axes,
//!   different rest orientations of the roots (a Z-up export) and extra or missing bones in
//!   between all cancel out; the two rest poses must show the same *posture* (both in T-pose,
//!   or both in A-pose);
//! * bone lengths stay the target's: only rotations transfer, so a long-legged hero keeps
//!   its legs;
//! * the root (hips) translation transfers as a change from rest, scaled by the ratio of the
//!   two characters' leg lengths, so a walk cycle covers ground in proportion to the legs
//!   that make the steps and the feet do not slide (root motion follows, since it is read
//!   from that translation);
//! * bones match by name ([`match_bones`]): exact names first, then a canonical form that
//!   ignores namespaces (`mixamorig:`), prefixes, separators, case, side spelling
//!   (`LeftUpLeg` = `thigh_l` = `Thigh.L`) and common synonyms; an editable map overrides
//!   or removes matches.
//!
//! The work happens once, when a model's library is built, and produces ordinary [`Clip`]s
//! on the target's nodes (linear keys at the source's key times), so playing a retargeted
//! clip costs exactly what playing a native one does.

use std::collections::BTreeMap;

use glam::{Affine3A, Quat, Vec3};

use crate::clip::{Channel, Clip, ClipError, Interpolation, Property};
use crate::pose::RestPose;

/// Keyframes of one retargeted clip at most (a clip with more source keys is resampled
/// evenly).
pub const MAX_RETARGET_KEYS: usize = 1 << 16;
/// Samples per second added between the keys of cubic-spline sources (linear keys would
/// otherwise cut the curves' corners).
pub const CURVE_SAMPLE_RATE: f32 = 30.0;

/// One skeleton (a model's whole node hierarchy), borrowed from its library.
#[derive(Clone, Copy, Debug)]
pub struct Skeleton<'a> {
    /// Node names.
    pub names: &'a [String],
    /// Parent of each node.
    pub parents: &'a [Option<usize>],
    /// Rest pose of each node.
    pub rest: &'a [RestPose],
    /// Which nodes are bones (skin joints). Matching considers only bones when the model
    /// has any, so a mesh node named like a bone never takes its place. Empty: every node.
    pub bones: &'a [bool],
}

impl Skeleton<'_> {
    fn len(&self) -> usize {
        self.rest.len()
    }

    fn is_bone(&self, n: usize) -> bool {
        self.bones.is_empty() || self.bones.iter().all(|b| !b) || self.bones.get(n) == Some(&true)
    }

    fn parent(&self, n: usize) -> Option<usize> {
        self.parents
            .get(n)
            .copied()
            .flatten()
            .filter(|p| *p < self.len())
    }

    /// Nodes with every parent before its children (a parent cycle is broken where it
    /// closes).
    fn order(&self) -> Vec<usize> {
        let n = self.len();
        let depth: Vec<usize> = (0..n)
            .map(|start| {
                let mut d = 0usize;
                let mut cursor = self.parent(start);
                while let Some(p) = cursor {
                    d += 1;
                    if d > n {
                        break;
                    }
                    cursor = self.parent(p);
                }
                d
            })
            .collect();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| (depth[i], i));
        order
    }

    /// World rest rotation of every node.
    fn rest_rotations(&self, order: &[usize]) -> Vec<Quat> {
        let mut out = vec![Quat::IDENTITY; self.len()];
        for &n in order {
            let local = self.rest[n].rotation;
            out[n] = match self.parent(n) {
                Some(p) => (out[p] * local).normalize(),
                None => local,
            };
        }
        out
    }

    /// World rest transform of every node.
    fn rest_affines(&self, order: &[usize]) -> Vec<Affine3A> {
        let mut out = vec![Affine3A::IDENTITY; self.len()];
        for &n in order {
            let r = &self.rest[n];
            let local =
                Affine3A::from_scale_rotation_translation(r.scale, r.rotation, r.translation);
            out[n] = match self.parent(n) {
                Some(p) => out[p] * local,
                None => local,
            };
        }
        out
    }

    /// The length of the legs under `hips`: how high it sits above the lowest node under it
    /// at rest (its own height when nothing is below it), in world units.
    #[must_use]
    pub fn leg_length(&self, hips: usize) -> f32 {
        let order = self.order();
        let world = self.rest_affines(&order);
        let Some(top) = world.get(hips).map(|a| a.translation.y) else {
            return 1.0;
        };
        let under = |mut n: usize| {
            for _ in 0..=self.len() {
                match self.parent(n) {
                    Some(p) if p == hips => return true,
                    Some(p) => n = p,
                    None => return false,
                }
            }
            false
        };
        let lowest = (0..self.len())
            .filter(|&n| under(n))
            .map(|n| world[n].translation.y)
            .fold(f32::INFINITY, f32::min);
        let length = top - lowest;
        if length.is_finite() && length > 1e-4 {
            length
        } else if top.abs() > 1e-4 {
            top.abs()
        } else {
            1.0
        }
    }
}

/// Which source bone drives each target node, and what could not be matched.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoneMap {
    /// The source node of each target node (`None`: the node keeps its rest pose).
    pub targets: Vec<Option<usize>>,
    /// Problems with the explicit map (names that are not on either skeleton).
    pub warnings: Vec<String>,
}

impl BoneMap {
    /// Number of matched target nodes.
    #[must_use]
    pub fn matched(&self) -> usize {
        self.targets.iter().flatten().count()
    }
}

/// The side a bone name designates, if any.
fn side_token(t: &str) -> Option<char> {
    match t {
        "left" | "l" | "lft" | "lt" => Some('l'),
        "right" | "r" | "rgt" | "rt" => Some('r'),
        _ => None,
    }
}

/// Prefixes exporters put in front of every bone name.
const PREFIXES: [&str; 12] = [
    "mixamorig",
    "bip001",
    "bip01",
    "bip",
    "def",
    "org",
    "b",
    "j",
    "bn",
    "bone",
    "jnt",
    "jt",
];

/// Body-part synonyms: every spelling on the left means the part on the right.
const SYNONYMS: [(&str, &str); 26] = [
    ("pelvis", "hips"),
    ("hip", "hips"),
    ("upleg", "thigh"),
    ("upperleg", "thigh"),
    ("thigh", "thigh"),
    ("leg", "calf"),
    ("lowerleg", "calf"),
    ("calf", "calf"),
    ("shin", "calf"),
    ("knee", "calf"),
    ("ankle", "foot"),
    ("toebase", "toe"),
    ("toes", "toe"),
    ("ball", "toe"),
    ("arm", "upperarm"),
    ("uparm", "upperarm"),
    ("lowerarm", "forearm"),
    ("elbow", "forearm"),
    ("shoulder", "clavicle"),
    ("collar", "clavicle"),
    ("collarbone", "clavicle"),
    ("wrist", "hand"),
    ("little", "pinky"),
    ("pinkie", "pinky"),
    ("chest", "chest"),
    ("upperchest", "chest"),
];

/// The canonical form of a bone name used for matching: `mixamorig:LeftUpLeg`,
/// `thigh_l`, `Thigh.L` and `DEF-thigh.L` all become `l thigh`; `spine_01` and `Spine1`
/// become `spine1`; `LeftHandIndex1` and `index_01_l` become `l index1`.
#[must_use]
pub fn canonical_bone_name(name: &str) -> String {
    // A namespace (`mixamorig:`, `Armature|`) is not part of the name.
    let name = name.rsplit([':', '|']).next().unwrap_or(name);
    // Tokens: split at separators, at lower→upper case changes and between letters and
    // digits.
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut prev: Option<char> = None;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            prev = None;
            continue;
        }
        if let Some(p) = prev {
            let case_change = p.is_lowercase() && c.is_uppercase();
            let digit_change = p.is_ascii_digit() != c.is_ascii_digit();
            if (case_change || digit_change) && !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        }
        current.extend(c.to_lowercase());
        prev = Some(c);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    // Exporter prefixes go (when something is left after them).
    while tokens.len() > 1 && PREFIXES.contains(&tokens[0].as_str()) {
        tokens.remove(0);
        // `Bip01 L Thigh`: the prefix's number goes with it.
        while tokens.len() > 1 && tokens[0].chars().all(|c| c.is_ascii_digit()) {
            tokens.remove(0);
        }
    }
    let mut side = None;
    let mut word = String::new();
    let mut digits: Vec<String> = Vec::new();
    for t in &tokens {
        if let Some(s) = side_token(t) {
            side = side.or(Some(s));
        } else if t.chars().all(|c| c.is_ascii_digit()) {
            let trimmed = t.trim_start_matches('0');
            digits.push(if trimmed.is_empty() { "0" } else { trimmed }.to_string());
        } else {
            word.push_str(t);
        }
    }
    // Fingers are named with or without their hand (`LeftHandIndex1`, `index_01_l`).
    if let Some(rest) = word.strip_prefix("hand")
        && !rest.is_empty()
    {
        word = rest.to_string();
    }
    if let Some((_, to)) = SYNONYMS.iter().find(|(from, _)| *from == word) {
        word = (*to).to_string();
    }
    let mut out = String::new();
    if let Some(s) = side {
        out.push(s);
        out.push(' ');
    }
    out.push_str(&word);
    out.push_str(&digits.join("_"));
    out
}

/// Matches the target's nodes to the source's: the explicit `overrides` (target bone name
/// → source bone name; an empty source name leaves the target bone unmatched) first, then
/// equal names, then equal [`canonical_bone_name`]s when exactly one source bone has it.
/// Each source bone drives one target bone at most.
#[must_use]
pub fn match_bones(
    source: &Skeleton<'_>,
    target: &Skeleton<'_>,
    overrides: &BTreeMap<String, String>,
) -> BoneMap {
    let mut targets = vec![None; target.len()];
    let mut warnings = Vec::new();
    let mut used = vec![false; source.len()];
    let mut fixed = vec![false; target.len()];
    for (t_name, s_name) in overrides {
        let Some(t) = target.names.iter().position(|n| n == t_name) else {
            warnings.push(format!("bone map: the model has no bone `{t_name}`"));
            continue;
        };
        fixed[t] = true;
        if s_name.is_empty() {
            continue;
        }
        match source.names.iter().position(|n| n == s_name) {
            Some(s) if !used[s] => {
                targets[t] = Some(s);
                used[s] = true;
            }
            Some(_) => warnings.push(format!(
                "bone map: `{s_name}` already drives another bone (ignored for `{t_name}`)"
            )),
            None => warnings.push(format!(
                "bone map: the animations' model has no bone `{s_name}` (for `{t_name}`)"
            )),
        }
    }
    // Equal names.
    for t in 0..target.len() {
        if fixed[t] || !target.is_bone(t) {
            continue;
        }
        if let Some(s) = (0..source.len())
            .find(|&s| !used[s] && source.is_bone(s) && source.names[s] == target.names[t])
        {
            targets[t] = Some(s);
            used[s] = true;
        }
    }
    // Equal canonical names, unique on both sides.
    let canon_s: Vec<String> = source
        .names
        .iter()
        .map(|n| canonical_bone_name(n))
        .collect();
    let canon_t: Vec<String> = target
        .names
        .iter()
        .map(|n| canonical_bone_name(n))
        .collect();
    let unique = |names: &[String], is_bone: &dyn Fn(usize) -> bool, i: usize| {
        (0..names.len())
            .filter(|&j| is_bone(j) && names[j] == names[i])
            .count()
            == 1
    };
    for t in 0..target.len() {
        if fixed[t] || targets[t].is_some() || !target.is_bone(t) || canon_t[t].is_empty() {
            continue;
        }
        if !unique(&canon_t, &|j| target.is_bone(j), t) {
            continue;
        }
        let candidates: Vec<usize> = (0..source.len())
            .filter(|&s| source.is_bone(s) && canon_s[s] == canon_t[t])
            .collect();
        if let [s] = candidates[..]
            && !used[s]
        {
            targets[t] = Some(s);
            used[s] = true;
        }
    }
    BoneMap { targets, warnings }
}

/// Key times of the retargeted clip: every key of the source's rotation and translation
/// channels (plus [`CURVE_SAMPLE_RATE`] samples under cubic splines), at most
/// [`MAX_RETARGET_KEYS`] (evenly resampled beyond).
fn key_times(clip: &Clip) -> Vec<f32> {
    let mut times: Vec<f32> = Vec::new();
    let mut curves = false;
    for c in clip.channels() {
        if matches!(c.property(), Property::Rotation | Property::Translation) {
            times.extend_from_slice(c.times());
            curves |= c.interpolation() == Interpolation::CubicSpline;
        }
    }
    let duration = clip.duration();
    if curves && duration > 0.0 {
        let n = ((duration * CURVE_SAMPLE_RATE).ceil() as usize).min(MAX_RETARGET_KEYS);
        times.extend((0..=n).map(|i| duration * i as f32 / n.max(1) as f32));
    }
    times.retain(|t| t.is_finite() && *t >= 0.0);
    times.sort_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    if times.is_empty() {
        times.push(0.0);
    }
    if times.len() > MAX_RETARGET_KEYS {
        let n = MAX_RETARGET_KEYS - 1;
        times = (0..=n).map(|i| duration * i as f32 / n as f32).collect();
    }
    times
}

/// Retargets `clip` (made for `source`) onto `target` through `map` (see the module docs).
/// `root` is the source's root-motion node (the hips): its translation transfers, scaled by
/// the ratio of the leg lengths. Returns `Ok(None)` when nothing the clip moves is mapped.
///
/// # Errors
/// The retargeted channels fail [`Clip`] validation (cannot happen for valid inputs; kept so
/// a malformed source never panics).
pub fn retarget_clip(
    clip: &Clip,
    source: &Skeleton<'_>,
    target: &Skeleton<'_>,
    map: &BoneMap,
    root: Option<usize>,
) -> Result<Option<Clip>, ClipError> {
    let s_order = source.order();
    let t_order = target.order();
    let s_rest = source.rest_rotations(&s_order);
    let t_rest = target.rest_rotations(&t_order);
    let times = key_times(clip);

    let rotation_channel: Vec<Option<&Channel>> = (0..source.len())
        .map(|n| clip.channel(n, Property::Rotation))
        .collect();
    // Target nodes whose rotation follows a source bone that moves (itself or above it).
    let moved_source: Vec<bool> = {
        let mut moved = vec![false; source.len()];
        for &n in &s_order {
            moved[n] = rotation_channel[n].is_some() || source.parent(n).is_some_and(|p| moved[p]);
        }
        moved
    };
    let driven: Vec<usize> = t_order
        .iter()
        .copied()
        .filter(|&t| {
            map.targets
                .get(t)
                .copied()
                .flatten()
                .is_some_and(|s| moved_source[s])
        })
        .collect();

    let mut rotations: Vec<Vec<Quat>> = vec![Vec::new(); target.len()];
    let mut s_world = vec![Quat::IDENTITY; source.len()];
    let mut t_world = vec![Quat::IDENTITY; target.len()];
    if !driven.is_empty() {
        for &time in &times {
            for &n in &s_order {
                let local =
                    rotation_channel[n].map_or(source.rest[n].rotation, |c| c.sample_quat(time));
                s_world[n] = match source.parent(n) {
                    Some(p) => (s_world[p] * local).normalize(),
                    None => local.normalize(),
                };
            }
            for &n in &t_order {
                let parent = target.parent(n).map(|p| t_world[p]);
                let mapped = map.targets.get(n).copied().flatten();
                t_world[n] = match mapped {
                    Some(s) => (s_world[s] * s_rest[s].inverse() * t_rest[n]).normalize(),
                    None => match parent {
                        Some(p) => (p * target.rest[n].rotation).normalize(),
                        None => target.rest[n].rotation,
                    },
                };
                if mapped.is_some() {
                    let local = match parent {
                        Some(p) => (p.inverse() * t_world[n]).normalize(),
                        None => t_world[n],
                    };
                    // Keep consecutive keys on the same hemisphere for interpolation.
                    let keys = &mut rotations[n];
                    let local = match keys.last() {
                        Some(prev) if prev.dot(local) < 0.0 => -local,
                        _ => local,
                    };
                    keys.push(local);
                }
            }
        }
    }

    let mut channels = Vec::new();
    for &t in &driven {
        let keys = std::mem::take(&mut rotations[t]);
        let rest = target.rest[t].rotation;
        if keys.iter().all(|q| q.dot(rest).abs() > 1.0 - 1e-7) {
            continue;
        }
        channels.push(Channel::rotation(
            t,
            Interpolation::Linear,
            times.clone(),
            &keys,
        )?);
    }

    // The root's translation, scaled by the legs.
    if let Some(s_root) = root
        && let Some(c) = clip.channel(s_root, Property::Translation)
        && let Some(t_root) = map.targets.iter().position(|s| *s == Some(s_root))
    {
        let s_world = source.rest_affines(&s_order);
        let t_world = target.rest_affines(&t_order);
        let s_parent = source
            .parent(s_root)
            .map_or(Affine3A::IDENTITY, |p| s_world[p]);
        let t_parent = target
            .parent(t_root)
            .map_or(Affine3A::IDENTITY, |p| t_world[p]);
        let t_parent_inv = t_parent.inverse();
        let ratio = target.leg_length(t_root) / source.leg_length(s_root);
        let ratio = if ratio.is_finite() && ratio > 0.0 {
            ratio
        } else {
            1.0
        };
        let s_rest_t = source.rest[s_root].translation;
        let t_rest_t = target.rest[t_root].translation;
        let values: Vec<Vec3> = times
            .iter()
            .map(|&time| {
                let delta = s_parent.transform_vector3(c.sample_vec3(time) - s_rest_t) * ratio;
                t_rest_t + t_parent_inv.transform_vector3(delta)
            })
            .collect();
        if values.iter().all(|v| v.is_finite()) {
            channels.push(Channel::translation(
                t_root,
                Interpolation::Linear,
                times.clone(),
                &values,
            )?);
        }
    }

    if channels.is_empty() {
        return Ok(None);
    }
    Clip::new(clip.name(), channels, target.len()).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A two-legged rig standing upright: hips (at leg height) → spine, and per side
    /// thigh → calf → foot. `twist` turns every bone's rest frame (its children's offsets
    /// turned back), like an exporter with other bone axes; `root_turn` is the root's
    /// rotation, like the up-axis fix of a Z-up export (the bones under it are authored
    /// turned the other way, so the rig still stands upright).
    struct Rig {
        names: Vec<String>,
        parents: Vec<Option<usize>>,
        rest: Vec<RestPose>,
    }

    fn rig(names: [&str; 8], leg: f32, twist: Quat, root_turn: Quat) -> Rig {
        // 0 root, 1 hips, 2 spine, 3 thigh_l, 4 calf_l, 5 foot_l, 6 thigh_r, 7 calf_r.
        let parents = vec![
            None,
            Some(0),
            Some(1),
            Some(1),
            Some(3),
            Some(4),
            Some(1),
            Some(6),
        ];
        let half = leg * 0.5;
        // World offsets of each node from its parent, in the un-twisted frame.
        let offsets = [
            Vec3::ZERO,
            Vec3::new(0.0, leg, 0.0),
            Vec3::new(0.0, 0.3, 0.0),
            Vec3::new(0.1, 0.0, 0.0),
            Vec3::new(0.0, -half, 0.0),
            Vec3::new(0.0, -half, 0.0),
            Vec3::new(-0.1, 0.0, 0.0),
            Vec3::new(0.0, -half, 0.0),
        ];
        // Each bone (not the root) gets world rest rotation `twist`; local rest rotations
        // and translations follow from the parents' world rotations.
        let world_rot: Vec<Quat> = (0..8)
            .map(|i| if i == 0 { root_turn } else { twist })
            .collect();
        let rest = (0..8)
            .map(|i| {
                let (rotation, translation) = match parents[i] {
                    None => (world_rot[i], Vec3::ZERO),
                    Some(p) => (
                        world_rot[p].inverse() * world_rot[i],
                        world_rot[p].inverse() * offsets[i],
                    ),
                };
                RestPose {
                    translation,
                    rotation,
                    ..RestPose::default()
                }
            })
            .collect();
        Rig {
            names: names.iter().map(|s| (*s).to_string()).collect(),
            parents,
            rest,
        }
    }

    fn skeleton(r: &Rig) -> Skeleton<'_> {
        Skeleton {
            names: &r.names,
            parents: &r.parents,
            rest: &r.rest,
            bones: &[],
        }
    }

    /// World positions of every node with `pose` local rotations/translations over rest.
    fn world_positions(r: &Rig, clip: Option<&Clip>, time: f32) -> Vec<Vec3> {
        let mut world = vec![Affine3A::IDENTITY; r.rest.len()];
        for n in 0..r.rest.len() {
            let rest = &r.rest[n];
            let rot = clip
                .and_then(|c| c.channel(n, Property::Rotation))
                .map_or(rest.rotation, |c| c.sample_quat(time));
            let tr = clip
                .and_then(|c| c.channel(n, Property::Translation))
                .map_or(rest.translation, |c| c.sample_vec3(time));
            let local = Affine3A::from_rotation_translation(rot, tr);
            world[n] = match r.parents[n] {
                Some(p) => world[p] * local,
                None => local,
            };
        }
        world.iter().map(|a| a.translation.into()).collect()
    }

    const MIXAMO: [&str; 8] = [
        "Armature",
        "mixamorig:Hips",
        "mixamorig:Spine",
        "mixamorig:LeftUpLeg",
        "mixamorig:LeftLeg",
        "mixamorig:LeftFoot",
        "mixamorig:RightUpLeg",
        "mixamorig:RightLeg",
    ];
    const UNREAL: [&str; 8] = [
        "root", "pelvis", "spine_01", "thigh_l", "calf_l", "foot_l", "thigh_r", "calf_r",
    ];

    /// A walk on the source: the hips move 1 unit forward, the left thigh swings 40° forward
    /// and the left knee bends 30°, expressed in the source's own bone frames.
    fn walk(src: &Rig) -> Clip {
        let world_rot = |n: usize| -> Quat {
            let mut q = src.rest[n].rotation;
            let mut p = src.parents[n];
            while let Some(i) = p {
                q = src.rest[i].rotation * q;
                p = src.parents[i];
            }
            q
        };
        // A world-space swing about X applied at a bone, as a local rotation key.
        let swing = |n: usize, deg: f32| {
            let parent_world = src.parents[n].map_or(Quat::IDENTITY, world_rot);
            parent_world.inverse() * Quat::from_rotation_x(deg.to_radians()) * world_rot(n)
        };
        let thigh = Channel::rotation(
            3,
            Interpolation::Linear,
            vec![0.0, 1.0],
            &[src.rest[3].rotation, swing(3, -40.0)],
        )
        .unwrap();
        let knee_world = |deg: f32| {
            // The knee's world swing composes with the thigh's at the end key.
            let thigh_end = src.parents[3].map_or(Quat::IDENTITY, world_rot) * swing(3, -40.0);
            thigh_end.inverse()
                * Quat::from_rotation_x(deg.to_radians())
                * Quat::from_rotation_x((-40f32).to_radians())
                * world_rot(4)
        };
        let calf = Channel::rotation(
            4,
            Interpolation::Linear,
            vec![0.0, 1.0],
            &[src.rest[4].rotation, knee_world(30.0)],
        )
        .unwrap();
        let hips_rest = src.rest[1].translation;
        let root_inv = src.rest[0].rotation.inverse();
        let hips = Channel::translation(
            1,
            Interpolation::Linear,
            vec![0.0, 1.0],
            &[hips_rest, hips_rest + root_inv * Vec3::new(0.0, 0.0, 1.0)],
        )
        .unwrap();
        Clip::new("Walk", vec![thigh, calf, hips], 8).unwrap()
    }

    #[test]
    fn canonical_names_match_across_naming_conventions() {
        let c = canonical_bone_name;
        assert_eq!(c("mixamorig:LeftUpLeg"), "l thigh");
        assert_eq!(c("thigh_l"), "l thigh");
        assert_eq!(c("Thigh.L"), "l thigh");
        assert_eq!(c("DEF-thigh.L"), "l thigh");
        assert_eq!(c("mixamorig:RightLeg"), "r calf");
        assert_eq!(c("calf_r"), "r calf");
        assert_eq!(c("mixamorig:Hips"), "hips");
        assert_eq!(c("pelvis"), "hips");
        assert_eq!(c("spine_01"), "spine1");
        assert_eq!(c("Spine1"), "spine1");
        assert_eq!(c("mixamorig:LeftHandIndex1"), "l index1");
        assert_eq!(c("index_01_l"), "l index1");
        assert_eq!(c("upperarm_r"), "r upperarm");
        assert_eq!(c("mixamorig:RightArm"), "r upperarm");
        assert_eq!(c("Bip01 L Thigh"), "l thigh");
        assert_eq!(c("b"), "b", "a lone prefix-like name stays");
    }

    #[test]
    fn bones_match_by_name_and_the_map_overrides() {
        let a = rig(MIXAMO, 1.0, Quat::IDENTITY, Quat::IDENTITY);
        let b = rig(UNREAL, 1.5, Quat::IDENTITY, Quat::IDENTITY);
        let map = match_bones(&skeleton(&a), &skeleton(&b), &BTreeMap::new());
        // Root `root` ≠ `Armature`; spine (no number) ≠ spine_01; the rest matches.
        assert_eq!(
            map.targets,
            vec![
                None,
                Some(1),
                None,
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7)
            ]
        );
        let mut overrides = BTreeMap::new();
        overrides.insert("spine_01".to_string(), "mixamorig:Spine".to_string());
        overrides.insert("calf_r".to_string(), String::new());
        overrides.insert("tail".to_string(), "mixamorig:Spine".to_string());
        overrides.insert("root".to_string(), "Nope".to_string());
        let map = match_bones(&skeleton(&a), &skeleton(&b), &overrides);
        assert_eq!(map.targets[2], Some(2), "the map adds a match");
        assert_eq!(map.targets[7], None, "an empty entry removes one");
        assert_eq!(map.matched(), 6);
        assert_eq!(map.warnings.len(), 2, "{:?}", map.warnings);
    }

    #[test]
    fn rotations_transfer_in_world_space_across_bone_axes_and_proportions() {
        // Source: Y-up, identity bone frames, legs 1 long. Target: legs 1.5 long, every bone
        // frame turned (other axes), and a root turned like a Z-up export.
        let src = rig(MIXAMO, 1.0, Quat::IDENTITY, Quat::IDENTITY);
        let twist = Quat::from_euler(glam::EulerRot::YXZ, 0.7, -1.1, 0.4);
        let root_turn = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        let tgt = rig(UNREAL, 1.5, twist, root_turn);
        let clip = walk(&src);
        let map = match_bones(&skeleton(&src), &skeleton(&tgt), &BTreeMap::new());
        let out = retarget_clip(&clip, &skeleton(&src), &skeleton(&tgt), &map, Some(1))
            .unwrap()
            .unwrap();
        assert_eq!(out.name(), "Walk");
        for time in [0.0, 0.5, 1.0] {
            let s = world_positions(&src, Some(&clip), time);
            let t = world_positions(&tgt, Some(&out), time);
            // Each leg segment points the same way on both (lengths stay the target's).
            for (a, b) in [(3, 4), (4, 5)] {
                let ds = (s[b] - s[a]).normalize();
                let dt = (t[b] - t[a]).normalize();
                assert!(ds.dot(dt) > 0.9999, "t={time} {a}->{b}: {ds} vs {dt}");
                let len_t = (t[b] - t[a]).length();
                assert!((len_t - 0.75).abs() < 1e-4, "target bone keeps its length");
            }
            // The hips cover ground in proportion to the legs: 1.5 × the source's travel.
            let travel_s = s[1].z;
            let travel_t = t[1].z;
            assert!(
                (travel_t - 1.5 * travel_s).abs() < 1e-4,
                "{travel_s} {travel_t}"
            );
            assert!(
                (t[1].y - 1.5).abs() < 1e-4,
                "the hips stay at the target's height"
            );
        }
        // Unmoved bones get no channel; at rest the target keeps its own pose.
        assert!(out.channel(2, Property::Rotation).is_none());
        let rest = world_positions(&tgt, None, 0.0);
        let start = world_positions(&tgt, Some(&out), 0.0);
        for (a, b) in rest.iter().zip(&start) {
            assert!(a.distance(*b) < 1e-4);
        }
    }

    #[test]
    fn an_unmapped_clip_retargets_to_nothing_and_cubic_sources_are_sampled() {
        let src = rig(MIXAMO, 1.0, Quat::IDENTITY, Quat::IDENTITY);
        let tgt = rig(UNREAL, 1.0, Quat::IDENTITY, Quat::IDENTITY);
        let spine_only = Clip::new(
            "Lean",
            vec![
                Channel::rotation(
                    2,
                    Interpolation::Linear,
                    vec![0.0, 1.0],
                    &[Quat::IDENTITY, Quat::from_rotation_x(0.5)],
                )
                .unwrap(),
            ],
            8,
        )
        .unwrap();
        let map = match_bones(&skeleton(&src), &skeleton(&tgt), &BTreeMap::new());
        assert_eq!(
            retarget_clip(&spine_only, &skeleton(&src), &skeleton(&tgt), &map, None).unwrap(),
            None,
            "the spine is not mapped"
        );
        let zero = [0.0f32; 4];
        let values: Vec<f32> = [Quat::IDENTITY, Quat::from_rotation_x(1.0)]
            .iter()
            .flat_map(|q| [zero, q.to_array(), zero].into_iter().flatten())
            .collect();
        let curve = Clip::new(
            "Kick",
            vec![
                Channel::new(
                    3,
                    Property::Rotation,
                    Interpolation::CubicSpline,
                    vec![0.0, 1.0],
                    values,
                    4,
                )
                .unwrap(),
            ],
            8,
        )
        .unwrap();
        let out = retarget_clip(&curve, &skeleton(&src), &skeleton(&tgt), &map, None)
            .unwrap()
            .unwrap();
        let c = out.channel(3, Property::Rotation).unwrap();
        assert_eq!(c.interpolation(), Interpolation::Linear);
        assert!(c.times().len() >= 31, "{} keys", c.times().len());
        let mid = curve
            .channel(3, Property::Rotation)
            .unwrap()
            .sample_quat(0.25);
        assert!(c.sample_quat(0.25).dot(mid).abs() > 0.9999);
    }

    #[test]
    fn leg_length_is_the_height_above_the_lowest_bone() {
        let r = rig(UNREAL, 1.5, Quat::IDENTITY, Quat::IDENTITY);
        assert!((skeleton(&r).leg_length(1) - 1.5).abs() < 1e-5);
        // A bone with nothing below it: its own height.
        assert!((skeleton(&r).leg_length(2) - 1.8).abs() < 1e-5);
    }
}
