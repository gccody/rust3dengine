//! Pose evaluation: blending the clips of every layer into one pose per node.
//!
//! Only animated properties appear in a [`Pose`]; everything else is left to whoever owns the
//! nodes (scripts, physics), so gameplay code can drive bones a clip does not touch.
//!
//! Within a layer, the playbacks' samples are averaged by their weights. A property whose
//! summed weight is below one (a clip fading in from nothing, or animated by only some of the
//! blended clips) is mixed with the value below it, starting from the node's rest pose, so
//! fades are smooth and frame-rate independent. Rotations are accumulated on one quaternion
//! hemisphere and normalized (normalized-lerp blending), which is order independent.

use std::collections::BTreeMap;

use glam::{Quat, Vec3, Vec4};

use crate::clip::{Channel, Clip, Property, slerp_shortest, wrap_time};
use crate::player::{AnimationPlayer, BlendMode, Playback};

/// The rest (bind) transform of a node, the starting point of blending.
#[derive(Clone, Debug, PartialEq)]
pub struct RestPose {
    /// Local translation.
    pub translation: Vec3,
    /// Local rotation.
    pub rotation: Quat,
    /// Local scale.
    pub scale: Vec3,
    /// Default morph-target weights of the node's mesh (empty without morph targets).
    pub weights: Vec<f32>,
}

impl Default for RestPose {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            weights: Vec::new(),
        }
    }
}

/// The animated properties of one node. `None` means "not animated".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodePose {
    /// Local translation.
    pub translation: Option<Vec3>,
    /// Local rotation.
    pub rotation: Option<Quat>,
    /// Local scale.
    pub scale: Option<Vec3>,
    /// Morph-target weights.
    pub weights: Option<Vec<f32>>,
}

/// Animated node poses, keyed by node index (ascending, for deterministic application).
pub type Pose = BTreeMap<usize, NodePose>;

/// Evaluation options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvalOptions {
    /// Root-motion node: the horizontal (X/Z) translation of this node is held at each
    /// clip's first frame on the base layer, so that the motion can be applied to the
    /// animated object instead (see [`root_motion_delta`]).
    pub root_motion_node: Option<usize>,
}

/// Weighted sum of samples for one (node, property).
#[derive(Clone, Debug)]
struct Accum {
    sum: Vec<f32>,
    weight: f32,
    /// First rotation accumulated (hemisphere reference).
    reference: Option<Quat>,
}

impl Accum {
    fn new(width: usize) -> Self {
        Self {
            sum: vec![0.0; width],
            weight: 0.0,
            reference: None,
        }
    }

    fn add(&mut self, property: Property, value: &[f32], weight: f32) {
        if property == Property::Rotation {
            let mut q = Quat::from_slice(value);
            match self.reference {
                Some(r) if r.dot(q) < 0.0 => q = -q,
                Some(_) => {}
                None => self.reference = Some(q),
            }
            for (s, v) in self.sum.iter_mut().zip(q.to_array()) {
                *s += v * weight;
            }
        } else {
            for (s, v) in self.sum.iter_mut().zip(value) {
                *s += v * weight;
            }
        }
        self.weight += weight;
    }
}

/// Samples `channel` at `time` into `out`, holding the root-motion node's X/Z at the first
/// frame when `pin_root` is set.
fn sample(channel: &Channel, time: f32, pin_root: bool, out: &mut [f32]) {
    channel.sample_into(time, out);
    if pin_root && channel.property() == Property::Translation && out.len() >= 3 {
        let start = channel.sample_vec3(0.0);
        out[0] = start.x;
        out[2] = start.z;
    }
}

/// Additive delta of a sample relative to the clip's first frame.
fn additive_delta(channel: &Channel, value: &mut [f32]) {
    let mut reference = vec![0.0; channel.width()];
    channel.sample_into(0.0, &mut reference);
    match channel.property() {
        Property::Rotation => {
            let q = Quat::from_slice(value) * Quat::from_slice(&reference).inverse();
            let q = if q.w < 0.0 { -q } else { q };
            value[..4].copy_from_slice(&q.normalize().to_array());
        }
        Property::Scale => {
            for (v, r) in value.iter_mut().zip(&reference) {
                *v = if r.abs() > 1e-6 { *v / *r - 1.0 } else { 0.0 };
            }
        }
        Property::Translation | Property::Weights => {
            for (v, r) in value.iter_mut().zip(&reference) {
                *v -= r;
            }
        }
    }
}

/// Evaluates the pose of `player` for a model whose nodes rest at `rest` (indexed by node).
/// Channels targeting nodes outside `rest` are ignored. Missing clips are skipped.
#[must_use]
pub fn evaluate(
    player: &AnimationPlayer,
    clips: &[Clip],
    rest: &[RestPose],
    options: EvalOptions,
) -> Pose {
    let mut pose = Pose::new();
    let mut scratch = Vec::new();
    for (layer_index, layer) in player.layers().iter().enumerate() {
        if layer.weight() <= 0.0 {
            continue;
        }
        let mut accums: BTreeMap<(usize, Property), Accum> = BTreeMap::new();
        for playback in layer.playbacks() {
            if playback.weight <= 0.0 {
                continue;
            }
            let Some(clip) = clips.get(playback.clip) else {
                continue;
            };
            let pin_root = layer_index == 0 && layer.mode() == BlendMode::Override;
            for channel in clip.channels() {
                let node = channel.target();
                if node >= rest.len() {
                    continue;
                }
                scratch.clear();
                scratch.resize(channel.width(), 0.0);
                let pin = pin_root && options.root_motion_node == Some(node);
                sample(channel, playback.time, pin, &mut scratch);
                if layer.mode() == BlendMode::Additive {
                    additive_delta(channel, &mut scratch);
                }
                accums
                    .entry((node, channel.property()))
                    .or_insert_with(|| Accum::new(channel.width()))
                    .add(channel.property(), &scratch, playback.weight);
            }
        }
        for ((node, property), acc) in accums {
            if acc.weight <= 0.0 {
                continue;
            }
            let coverage = acc.weight.min(1.0) * layer.weight();
            let rest_node = &rest[node];
            let entry = pose.entry(node).or_default();
            match layer.mode() {
                BlendMode::Override => apply_override(entry, rest_node, property, &acc, coverage),
                BlendMode::Additive => {
                    apply_additive(entry, rest_node, property, &acc, layer.weight());
                }
            }
        }
    }
    pose
}

fn mean(acc: &Accum) -> Vec<f32> {
    acc.sum.iter().map(|s| s / acc.weight).collect()
}

fn normalized_quat(v: &[f32], fallback: Quat) -> Quat {
    let q = Quat::from_slice(v);
    if q.is_finite() && q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        fallback
    }
}

fn apply_override(
    entry: &mut NodePose,
    rest: &RestPose,
    property: Property,
    acc: &Accum,
    coverage: f32,
) {
    let value = mean(acc);
    match property {
        Property::Translation => {
            let base = entry.translation.unwrap_or(rest.translation);
            entry.translation = Some(base.lerp(Vec3::from_slice(&value), coverage));
        }
        Property::Scale => {
            let base = entry.scale.unwrap_or(rest.scale);
            entry.scale = Some(base.lerp(Vec3::from_slice(&value), coverage));
        }
        Property::Rotation => {
            let base = entry.rotation.unwrap_or(rest.rotation);
            let target = normalized_quat(&value, base);
            entry.rotation = Some(if coverage >= 1.0 {
                target
            } else {
                slerp_shortest(base, target, coverage)
            });
        }
        Property::Weights => {
            let mut base = entry
                .weights
                .clone()
                .unwrap_or_else(|| rest.weights.clone());
            if base.len() < value.len() {
                base.resize(value.len(), 0.0);
            }
            for (b, v) in base.iter_mut().zip(&value) {
                *b += (v - *b) * coverage;
            }
            entry.weights = Some(base);
        }
    }
}

fn apply_additive(
    entry: &mut NodePose,
    rest: &RestPose,
    property: Property,
    acc: &Accum,
    layer_weight: f32,
) {
    // Deltas are summed with the playback weights (they already sum to at most one).
    let delta = &acc.sum;
    match property {
        Property::Translation => {
            let base = entry.translation.unwrap_or(rest.translation);
            entry.translation = Some(base + Vec3::from_slice(delta) * layer_weight);
        }
        Property::Scale => {
            let base = entry.scale.unwrap_or(rest.scale);
            entry.scale = Some(base * (Vec3::ONE + Vec3::from_slice(delta) * layer_weight));
        }
        Property::Rotation => {
            let base = entry.rotation.unwrap_or(rest.rotation);
            // Weighted deltas plus the identity for the missing weight, normalized.
            let missing = (1.0 - acc.weight).max(0.0);
            let blended = Vec4::from_slice(delta) + Vec4::new(0.0, 0.0, 0.0, missing);
            let d = normalized_quat(&blended.to_array(), Quat::IDENTITY);
            let d = slerp_shortest(Quat::IDENTITY, d, layer_weight);
            entry.rotation = Some((d * base).normalize());
        }
        Property::Weights => {
            let mut base = entry
                .weights
                .clone()
                .unwrap_or_else(|| rest.weights.clone());
            if base.len() < delta.len() {
                base.resize(delta.len(), 0.0);
            }
            for (b, d) in base.iter_mut().zip(delta) {
                *b += d * layer_weight;
            }
            entry.weights = Some(base);
        }
    }
}

/// The displacement of `channel` (a translation channel) when playback moves from clip time
/// `from` by `delta` seconds, following loop wraps (each full lap adds the clip's start-to-end
/// displacement) or clamping for non-looping clips.
#[must_use]
pub fn displacement(
    channel: &Channel,
    from: f32,
    delta: f32,
    duration: f32,
    looping: bool,
) -> Vec3 {
    if delta == 0.0 || !delta.is_finite() || duration <= 0.0 {
        return Vec3::ZERO;
    }
    let at = |t: f32| channel.sample_vec3(t);
    let from = from.clamp(0.0, duration);
    if !looping {
        return at((from + delta).clamp(0.0, duration)) - at(from);
    }
    let lap = at(duration) - at(0.0);
    let end = from + delta;
    if (0.0..duration).contains(&end) {
        return at(end) - at(from);
    }
    if delta > 0.0 {
        let rest = delta - (duration - from);
        let laps = (rest / duration).floor();
        let partial = rest - laps * duration;
        (at(duration) - at(from)) + lap * laps + (at(partial) - at(0.0))
    } else {
        let rest = -delta - from;
        let laps = (rest / duration).floor();
        let partial = rest - laps * duration;
        (at(0.0) - at(from)) - lap * laps + (at(duration - partial) - at(duration))
    }
}

/// The weighted X/Z root-motion displacement of the base layer for the last
/// [`AnimationPlayer::advance`], in the root node's parent space.
#[must_use]
pub fn root_motion_delta(player: &AnimationPlayer, clips: &[Clip], node: usize) -> Vec3 {
    let Some(layer) = player.layer(0) else {
        return Vec3::ZERO;
    };
    if layer.mode() != BlendMode::Override || layer.weight() <= 0.0 {
        return Vec3::ZERO;
    }
    let mut total = Vec3::ZERO;
    for playback in layer.playbacks() {
        total += playback_motion(playback, clips, node) * playback.weight;
    }
    Vec3::new(total.x, 0.0, total.z) * layer.weight()
}

fn playback_motion(playback: &Playback, clips: &[Clip], node: usize) -> Vec3 {
    let Some(clip) = clips.get(playback.clip) else {
        return Vec3::ZERO;
    };
    let Some(channel) = clip.channel(node, Property::Translation) else {
        return Vec3::ZERO;
    };
    let from = wrap_time(playback.prev_time, clip.duration(), playback.looping);
    displacement(
        channel,
        from,
        playback.last_delta,
        clip.duration(),
        playback.looping,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::Interpolation;

    fn walk() -> Clip {
        // Node 0 walks +Z by 2 units per 1 s loop, bobbing in Y; node 1 swings its rotation.
        let t = Channel::translation(
            0,
            Interpolation::Linear,
            vec![0.0, 0.5, 1.0],
            &[
                Vec3::ZERO,
                Vec3::new(0.0, 0.2, 1.0),
                Vec3::new(0.0, 0.0, 2.0),
            ],
        )
        .unwrap();
        let r = Channel::rotation(
            1,
            Interpolation::Linear,
            vec![0.0, 1.0],
            &[Quat::IDENTITY, Quat::from_rotation_x(1.0)],
        )
        .unwrap();
        Clip::new("walk", vec![t, r], 3).unwrap()
    }

    fn wave() -> Clip {
        let r = Channel::rotation(
            1,
            Interpolation::Linear,
            vec![0.0, 1.0],
            &[Quat::from_rotation_y(1.0), Quat::from_rotation_y(1.0)],
        )
        .unwrap();
        let w = Channel::weights(
            2,
            Interpolation::Step,
            vec![0.0, 0.5],
            2,
            vec![0.0, 0.0, 1.0, 0.5],
        )
        .unwrap();
        Clip::new("wave", vec![r, w], 3).unwrap()
    }

    fn rest() -> Vec<RestPose> {
        vec![
            RestPose::default(),
            RestPose::default(),
            RestPose {
                weights: vec![0.0, 0.0],
                ..RestPose::default()
            },
        ]
    }

    #[test]
    fn single_clip_pose_matches_the_samples() {
        let clips = vec![walk()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        p.advance(0.5, &clips);
        let pose = evaluate(&p, &clips, &rest(), EvalOptions::default());
        assert_eq!(pose[&0].translation, Some(Vec3::new(0.0, 0.2, 1.0)));
        assert!(pose[&0].rotation.is_none(), "only animated properties");
        assert!(
            pose[&1]
                .rotation
                .unwrap()
                .abs_diff_eq(Quat::from_rotation_x(0.5), 1e-5)
        );
        assert!(!pose.contains_key(&2));
    }

    #[test]
    fn crossfade_blends_and_fades_from_rest() {
        let clips = vec![walk(), wave()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        p.layer_mut(0).unwrap().crossfade(1, 1.0, true, 1.0);
        p.advance(0.5, &clips);
        let pose = evaluate(&p, &clips, &rest(), EvalOptions::default());
        // Node 1 is animated by both clips: halfway between the two rotations.
        let expected = slerp_shortest(Quat::from_rotation_x(0.5), Quat::from_rotation_y(1.0), 0.5);
        assert!(pose[&1].rotation.unwrap().dot(expected).abs() > 0.999);
        // Node 0 is only animated by the clip fading out: half way back to rest.
        let t = pose[&0].translation.unwrap();
        assert!(t.abs_diff_eq(Vec3::new(0.0, 0.1, 0.5), 1e-5), "{t}");
        // Node 2 only by the clip fading in: half of its weights.
        let w = pose[&2].weights.as_ref().unwrap();
        assert!(
            (w[0] - 0.5).abs() < 1e-6 && (w[1] - 0.25).abs() < 1e-6,
            "{w:?}"
        );
    }

    #[test]
    fn override_and_additive_layers() {
        let clips = vec![walk(), wave()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        let upper = p.layer_mut(1).unwrap();
        upper.play(1, true, 1.0);
        upper.set_weight(0.5);
        p.advance(0.5, &clips);
        let pose = evaluate(&p, &clips, &rest(), EvalOptions::default());
        let expected = slerp_shortest(Quat::from_rotation_x(0.5), Quat::from_rotation_y(1.0), 0.5);
        assert!(pose[&1].rotation.unwrap().dot(expected).abs() > 0.9999);

        // Additive: the walk's motion relative to its first frame added on top of the wave.
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(1, true, 1.0);
        let add = p.layer_mut(1).unwrap();
        add.set_mode(BlendMode::Additive);
        add.play(0, true, 1.0);
        p.advance(0.5, &clips);
        let pose = evaluate(&p, &clips, &rest(), EvalOptions::default());
        let expected = Quat::from_rotation_x(0.5) * Quat::from_rotation_y(1.0);
        assert!(pose[&1].rotation.unwrap().dot(expected).abs() > 0.9999);
        assert!(
            pose[&0]
                .translation
                .unwrap()
                .abs_diff_eq(Vec3::new(0.0, 0.2, 1.0), 1e-5)
        );
        // A zero-weight layer contributes nothing.
        p.layer_mut(1).unwrap().set_weight(0.0);
        let pose = evaluate(&p, &clips, &rest(), EvalOptions::default());
        assert!(
            pose[&1]
                .rotation
                .unwrap()
                .abs_diff_eq(Quat::from_rotation_y(1.0), 1e-5)
        );
        assert!(!pose.contains_key(&0));
    }

    #[test]
    fn channels_beyond_the_rest_pose_are_ignored() {
        let clips = vec![walk()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        let pose = evaluate(&p, &clips, &rest()[..1], EvalOptions::default());
        assert_eq!(pose.keys().copied().collect::<Vec<_>>(), vec![0]);
        assert!(evaluate(&p, &[], &rest(), EvalOptions::default()).is_empty());
    }

    #[test]
    fn root_motion_pins_the_root_and_reports_the_displacement() {
        let clips = vec![walk()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        let opts = EvalOptions {
            root_motion_node: Some(0),
        };
        let mut travelled = Vec3::ZERO;
        for _ in 0..30 {
            p.advance(0.1, &clips);
            travelled += root_motion_delta(&p, &clips, 0);
            let pose = evaluate(&p, &clips, &rest(), opts);
            let t = pose[&0].translation.unwrap();
            assert_eq!((t.x, t.z), (0.0, 0.0), "X/Z pinned, Y still animated");
        }
        // Three loops of 2 units each, regardless of the wraps.
        assert!(
            travelled.abs_diff_eq(Vec3::new(0.0, 0.0, 6.0), 1e-3),
            "{travelled}"
        );
        // One giant step covering 2.5 loops.
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        p.advance(2.5, &clips);
        assert!(root_motion_delta(&p, &clips, 0).abs_diff_eq(Vec3::new(0.0, 0.0, 5.0), 1e-4));
        // A node without a translation channel moves nothing.
        assert_eq!(root_motion_delta(&p, &clips, 1), Vec3::ZERO);
    }

    #[test]
    fn displacement_handles_reverse_and_clamping() {
        let clip = walk();
        let ch = clip.channel(0, Property::Translation).unwrap();
        let d = displacement(ch, 0.5, -1.0, 1.0, true);
        // Back from 0.5 to 0 (-1), then from 1 to 0.5 (-1).
        assert!(d.abs_diff_eq(Vec3::new(0.0, 0.0, -2.0), 1e-5), "{d}");
        let d = displacement(ch, 0.5, -3.0, 1.0, true);
        assert!(d.abs_diff_eq(Vec3::new(0.0, 0.0, -6.0), 1e-4), "{d}");
        let d = displacement(ch, 0.5, 10.0, 1.0, false);
        assert!(d.abs_diff_eq(Vec3::new(0.0, -0.2, 1.0), 1e-5), "{d}");
        assert_eq!(displacement(ch, 0.5, 0.0, 1.0, true), Vec3::ZERO);
        assert_eq!(displacement(ch, 0.5, f32::NAN, 1.0, true), Vec3::ZERO);
    }
}
