//! Pose evaluation: blending the clips of every layer into one pose per node.
//!
//! Only animated properties appear in a pose; everything else is left to whoever owns the
//! nodes (scripts, physics), so gameplay code can drive bones a clip does not touch.
//!
//! Within a layer, the playbacks' samples are averaged by their weights. A property whose
//! summed weight is below one (a clip fading in from nothing, or animated by only some of the
//! blended clips) is mixed with the value below it, starting from the node's rest pose, so
//! fades are smooth and frame-rate independent. Rotations are accumulated on one quaternion
//! hemisphere and normalized (normalized-lerp blending), which is order independent. Layers
//! with a bone mask only touch the nodes it includes.
//!
//! [`evaluate_into`] writes into a reusable [`PoseBuffer`] (indexed by node, no allocation
//! once warmed up), which is what the runtime uses every frame for every character;
//! [`evaluate`] returns an owned [`Pose`] map for tools and tests.

use std::collections::BTreeMap;

use glam::{Quat, Vec3, Vec4};

use crate::clip::{Channel, Clip, KeyPos, Property, slerp_shortest, wrap_time};
use crate::player::{AnimationPlayer, BlendMode, MemberSample, Playback};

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
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EvalOptions {
    /// Root-motion node: on the base layer and the slot layers, the horizontal (X/Z)
    /// translation of this node is held at each clip's first frame, so that the motion can
    /// be applied to the animated object instead (see [`root_motion_delta`]). Other layers
    /// are not pinned.
    pub root_motion_node: Option<usize>,
    /// Also hold the root-motion node's rotation about +Y (yaw) at each clip's first frame
    /// (see [`root_motion_yaw_delta`]).
    pub root_motion_yaw: bool,
    /// The up direction in the root-motion node's parent space (unit length; `None`: +Y).
    /// A rig exported Z-up has a turned node above its hips: there the vertical axis of the
    /// hips' translation is not their Y, and only the motion across it is pinned and
    /// extracted (see [`root_motion_delta_up`]).
    pub root_motion_up: Option<Vec3>,
}

/// `v` with its motion away from `start` across `up` removed (only the change along `up`
/// is kept). Exact for +Y.
fn pin_across(v: Vec3, start: Vec3, up: Option<Vec3>) -> Vec3 {
    match up {
        Some(up) if up != Vec3::Y => start + up * (v - start).dot(up),
        _ => Vec3::new(start.x, v.y, start.z),
    }
}

/// [`NodeSlot::animated`] bit of the translation.
const TRANSLATION: u32 = 1;
/// [`NodeSlot::animated`] bit of the rotation.
const ROTATION: u32 = 2;
/// [`NodeSlot::animated`] bit of the scale.
const SCALE: u32 = 4;
/// [`NodeSlot::animated`] bit of the morph-target weights.
const WEIGHTS: u32 = 8;

/// The pose of one node in a [`PoseBuffer`]: which of its properties are animated and their
/// values (the morph-target weights are kept by the buffer, see [`PoseBuffer::weights`]).
///
/// 48 bytes: a crowd's poses are written by the evaluation and read again by whoever applies
/// them, 100,000 nodes a frame for 5000 characters, more than the processor's caches hold.
/// Slots with optional values and their weights inline took twice that.
#[derive(Clone, Copy, Debug)]
pub struct NodeSlot {
    rotation: Quat,
    translation: Vec3,
    /// The properties animated, as `TRANSLATION`, `ROTATION`, `SCALE` and `WEIGHTS` bits; the
    /// values of the others are meaningless.
    animated: u32,
    scale: Vec3,
}

impl Default for NodeSlot {
    fn default() -> Self {
        Self {
            rotation: Quat::IDENTITY,
            translation: Vec3::ZERO,
            animated: 0,
            scale: Vec3::ONE,
        }
    }
}

impl PartialEq for NodeSlot {
    /// Equal animated properties (the values of properties not animated are ignored).
    fn eq(&self, other: &Self) -> bool {
        self.translation() == other.translation()
            && self.rotation() == other.rotation()
            && self.scale() == other.scale()
            && self.has_weights() == other.has_weights()
    }
}

impl NodeSlot {
    fn clear(&mut self) {
        self.animated = 0;
    }

    /// Local translation, if animated.
    #[inline]
    #[must_use]
    pub fn translation(&self) -> Option<Vec3> {
        (self.animated & TRANSLATION != 0).then_some(self.translation)
    }

    /// Local rotation, if animated.
    #[inline]
    #[must_use]
    pub fn rotation(&self) -> Option<Quat> {
        (self.animated & ROTATION != 0).then_some(self.rotation)
    }

    /// Local scale, if animated.
    #[inline]
    #[must_use]
    pub fn scale(&self) -> Option<Vec3> {
        (self.animated & SCALE != 0).then_some(self.scale)
    }

    /// Whether the morph-target weights are animated (see [`PoseBuffer::weights`]).
    #[inline]
    #[must_use]
    pub fn has_weights(&self) -> bool {
        self.animated & WEIGHTS != 0
    }

    /// Whether the translation, rotation or scale is animated.
    #[inline]
    #[must_use]
    pub fn moves(&self) -> bool {
        self.animated & (TRANSLATION | ROTATION | SCALE) != 0
    }

    /// Returns `true` when any property of the node is animated.
    #[inline]
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.animated != 0
    }

    fn set_translation(&mut self, v: Vec3) {
        self.translation = v;
        self.animated |= TRANSLATION;
    }

    fn set_rotation(&mut self, q: Quat) {
        self.rotation = q;
        self.animated |= ROTATION;
    }

    fn set_scale(&mut self, v: Vec3) {
        self.scale = v;
        self.animated |= SCALE;
    }
}

/// Weighted sums of one node's samples within a layer.
#[derive(Clone, Debug, Default)]
struct NodeAccum {
    t: Vec3,
    t_w: f32,
    r: Vec4,
    r_w: f32,
    r_ref: Option<Quat>,
    s: Vec3,
    s_w: f32,
    w: Vec<f32>,
    w_w: f32,
    active: bool,
}

impl NodeAccum {
    fn clear(&mut self) {
        self.t = Vec3::ZERO;
        self.t_w = 0.0;
        self.r = Vec4::ZERO;
        self.r_w = 0.0;
        self.r_ref = None;
        self.s = Vec3::ZERO;
        self.s_w = 0.0;
        self.w.clear();
        self.w_w = 0.0;
        self.active = false;
    }

    /// [`Self::add`] for a translation or scale sample.
    #[inline]
    fn add_vec3(&mut self, property: Property, value: Vec3, weight: f32) {
        self.active = true;
        if property == Property::Scale {
            self.s += value * weight;
            self.s_w += weight;
        } else {
            self.t += value * weight;
            self.t_w += weight;
        }
    }

    /// [`Self::add`] for a rotation sample.
    #[inline]
    fn add_quat(&mut self, mut q: Quat, weight: f32) {
        self.active = true;
        match self.r_ref {
            Some(r) if r.dot(q) < 0.0 => q = -q,
            Some(_) => {}
            None => self.r_ref = Some(q),
        }
        self.r += Vec4::from(q) * weight;
        self.r_w += weight;
    }

    fn add(&mut self, property: Property, value: &[f32], weight: f32) {
        self.active = true;
        match property {
            Property::Translation => {
                self.t += Vec3::from_slice(value) * weight;
                self.t_w += weight;
            }
            Property::Scale => {
                self.s += Vec3::from_slice(value) * weight;
                self.s_w += weight;
            }
            Property::Rotation => {
                let mut q = Quat::from_slice(value);
                match self.r_ref {
                    Some(r) if r.dot(q) < 0.0 => q = -q,
                    Some(_) => {}
                    None => self.r_ref = Some(q),
                }
                self.r += Vec4::from(q) * weight;
                self.r_w += weight;
            }
            Property::Weights => {
                if self.w.len() < value.len() {
                    self.w.resize(value.len(), 0.0);
                }
                for (s, v) in self.w.iter_mut().zip(value) {
                    *s += v * weight;
                }
                self.w_w += weight;
            }
        }
    }
}

/// Reusable output and scratch storage of [`evaluate_into`], indexed by node.
#[derive(Clone, Debug, Default)]
pub struct PoseBuffer {
    nodes: Vec<NodeSlot>,
    /// Morph-target weights per node (meaningful where [`NodeSlot::has_weights`]); empty
    /// until a node's weights are animated.
    weights: Vec<Vec<f32>>,
    /// Scratch of [`evaluate_into`] (left empty by [`evaluate_with`]).
    scratch: PoseScratch,
}

/// Working storage of a pose evaluation that does not outlive it: the per-node weighted
/// sums of a layer and sampling buffers. [`evaluate_into`] keeps one in each
/// [`PoseBuffer`]; a crowd evaluated with [`evaluate_with`] shares a few (one per thread
/// of work) instead, so each character keeps only its pose: the sums are written and read
/// again for every node of every character, and a crowd's worth of them does not fit in
/// the processor's caches.
#[derive(Clone, Debug, Default)]
pub struct PoseScratch {
    accums: Vec<NodeAccum>,
    sample: Vec<f32>,
    reference: Vec<f32>,
    /// The sampled clip's keyframe positions, per timeline (see [`Clip::keys_at`]).
    keys: Vec<KeyPos>,
}

impl PoseScratch {
    /// Empty scratch (it grows to the largest node count evaluated with it).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl PoseBuffer {
    /// An empty buffer (it grows to the node count on first use).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The pose of every node (index = node); check [`NodeSlot::is_animated`].
    #[must_use]
    pub fn nodes(&self) -> &[NodeSlot] {
        &self.nodes
    }

    /// The animated morph-target weights of `node`, if any.
    #[must_use]
    pub fn weights(&self, node: usize) -> Option<&[f32]> {
        self.nodes
            .get(node)
            .filter(|n| n.has_weights())
            .and_then(|_| self.weights.get(node))
            .map(Vec::as_slice)
    }

    /// Converts the buffer into an owned [`Pose`] map of the animated nodes.
    #[must_use]
    pub fn to_pose(&self) -> Pose {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.is_animated())
            .map(|(i, n)| {
                (
                    i,
                    NodePose {
                        translation: n.translation(),
                        rotation: n.rotation(),
                        scale: n.scale(),
                        weights: self.weights(i).map(<[f32]>::to_vec),
                    },
                )
            })
            .collect()
    }
}

/// The yaw (rotation about +Y) of a rotation, in radians.
#[must_use]
pub fn yaw_of(q: Quat) -> f32 {
    let twist = Vec4::new(0.0, q.y, 0.0, q.w);
    if twist.length_squared() < 1e-12 {
        0.0
    } else {
        2.0 * q.y.atan2(q.w)
    }
}

/// `q` with its yaw replaced by `yaw`.
fn with_yaw(q: Quat, yaw: f32) -> Quat {
    let twist = Quat::from_rotation_y(yaw_of(q));
    (Quat::from_rotation_y(yaw) * twist.inverse() * q).normalize()
}

/// The additive delta of a translation or scale sample `value` relative to the clip's
/// first frame `reference` ([`additive_delta`] on its own type).
fn additive_vec3(property: Property, value: Vec3, reference: Vec3) -> Vec3 {
    if property == Property::Scale {
        let delta = |v: f32, r: f32| if r.abs() > 1e-6 { v / r - 1.0 } else { 0.0 };
        Vec3::new(
            delta(value.x, reference.x),
            delta(value.y, reference.y),
            delta(value.z, reference.z),
        )
    } else {
        value - reference
    }
}

/// The additive delta of a rotation sample relative to the clip's first frame
/// ([`additive_delta`] on its own type).
fn additive_quat(value: Quat, reference: Quat) -> Quat {
    let q = value * reference.inverse();
    let q = if q.w < 0.0 { -q } else { q };
    q.normalize()
}

/// Additive delta of a morph-weights sample relative to the clip's first frame (`reference`
/// is scratch).
fn additive_delta(channel: &Channel, value: &mut [f32], reference: &mut Vec<f32>) {
    reference.clear();
    reference.resize(channel.width(), 0.0);
    channel.sample_into(0.0, reference);
    for (v, r) in value.iter_mut().zip(reference.iter()) {
        *v -= r;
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
    let mut buffer = PoseBuffer::new();
    evaluate_into(player, clips, rest, options, &mut buffer);
    buffer.to_pose()
}

/// [`evaluate`] into a reusable buffer: no allocation once the buffer has grown to the
/// model's node count and morph-target count.
pub fn evaluate_into(
    player: &AnimationPlayer,
    clips: &[Clip],
    rest: &[RestPose],
    options: EvalOptions,
    buffer: &mut PoseBuffer,
) {
    let PoseBuffer {
        nodes,
        weights,
        scratch,
    } = buffer;
    evaluate_nodes(player, clips, rest, options, nodes, weights, scratch);
}

/// [`evaluate_into`] with working storage of the caller's (see [`PoseScratch`]): the same
/// pose, written into `buffer`, which then holds nothing but the pose. A scratch can serve
/// any number of evaluations, one at a time.
pub fn evaluate_with(
    player: &AnimationPlayer,
    clips: &[Clip],
    rest: &[RestPose],
    options: EvalOptions,
    buffer: &mut PoseBuffer,
    scratch: &mut PoseScratch,
) {
    evaluate_nodes(
        player,
        clips,
        rest,
        options,
        &mut buffer.nodes,
        &mut buffer.weights,
        scratch,
    );
}

fn evaluate_nodes(
    player: &AnimationPlayer,
    clips: &[Clip],
    rest: &[RestPose],
    options: EvalOptions,
    nodes: &mut Vec<NodeSlot>,
    weights: &mut Vec<Vec<f32>>,
    scratch: &mut PoseScratch,
) {
    let node_count = rest.len();
    if nodes.len() != node_count {
        nodes.resize_with(node_count, NodeSlot::default);
    }
    if weights.len() != node_count {
        weights.resize_with(node_count, Vec::new);
    }
    for n in nodes.iter_mut() {
        n.clear();
    }
    if scratch.accums.len() < node_count {
        scratch.accums.resize_with(node_count, NodeAccum::default);
    }
    let PoseScratch {
        accums,
        sample: scratch,
        reference,
        keys,
    } = scratch;
    let accums = &mut accums[..node_count];
    for (layer_index, layer) in player.layers().iter().enumerate() {
        if layer.weight() <= 0.0 {
            continue;
        }
        for a in accums.iter_mut() {
            a.clear();
        }
        let additive = layer.mode() == BlendMode::Additive;
        let pin_layer =
            (layer_index == 0 || crate::player::is_slot_layer(layer_index)) && !additive;
        for playback in layer.playbacks() {
            if playback.weight <= 0.0 {
                continue;
            }
            player.members(playback, clips, |clip, member| {
                let weight = playback.weight * member.weight;
                // One keyframe search per timeline; translations and rotations (nearly
                // every channel of a skeleton) are sampled into their own types.
                clip.keys_at(member.time, keys);
                for (index, channel) in clip.channels().iter().enumerate() {
                    let node = channel.target();
                    if node >= rest.len() || !layer.includes(node) {
                        continue;
                    }
                    let key = keys
                        .get(clip.timeline_of(index))
                        .copied()
                        .unwrap_or_else(|| channel.key_at(member.time));
                    let pin = (pin_layer && options.root_motion_node == Some(node))
                        .then_some(options.root_motion_yaw);
                    let property = channel.property();
                    match property {
                        Property::Translation | Property::Scale => {
                            let mut v = channel.vec3_at(key);
                            if pin.is_some() && property == Property::Translation {
                                v = pin_across(v, channel.sample_vec3(0.0), options.root_motion_up);
                            }
                            if additive {
                                v = additive_vec3(property, v, channel.sample_vec3(0.0));
                            }
                            accums[node].add_vec3(property, v, weight);
                        }
                        Property::Rotation => {
                            let mut q = channel.quat_at(key);
                            if pin == Some(true) {
                                q = with_yaw(q, yaw_of(channel.sample_quat(0.0)));
                            }
                            if additive {
                                q = additive_quat(q, channel.sample_quat(0.0));
                            }
                            accums[node].add_quat(q, weight);
                        }
                        Property::Weights => {
                            scratch.clear();
                            scratch.resize(channel.width(), 0.0);
                            channel.sample_key_into(key, scratch);
                            if additive {
                                additive_delta(channel, scratch, reference);
                            }
                            accums[node].add(property, scratch, weight);
                        }
                    }
                }
            });
        }
        for (node, acc) in accums.iter().enumerate() {
            if !acc.active {
                continue;
            }
            let slot = &mut nodes[node];
            let weights = &mut weights[node];
            if additive {
                apply_additive(slot, weights, &rest[node], acc, layer.weight());
            } else {
                apply_override(slot, weights, &rest[node], acc, layer.weight());
            }
        }
    }
}

fn normalized_quat(v: Vec4, fallback: Quat) -> Quat {
    let q = Quat::from_vec4(v);
    if q.is_finite() && q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        fallback
    }
}

/// The node's weights to blend onto: the ones below (or the rest weights), at least `len`.
fn base_weights<'a>(
    slot: &mut NodeSlot,
    weights: &'a mut Vec<f32>,
    rest: &RestPose,
    len: usize,
) -> &'a mut Vec<f32> {
    if !slot.has_weights() {
        weights.clear();
        weights.extend_from_slice(&rest.weights);
        slot.animated |= WEIGHTS;
    }
    if weights.len() < len {
        weights.resize(len, 0.0);
    }
    weights
}

fn apply_override(
    slot: &mut NodeSlot,
    weights: &mut Vec<f32>,
    rest: &RestPose,
    acc: &NodeAccum,
    layer_weight: f32,
) {
    let coverage = |w: f32| w.min(1.0) * layer_weight;
    if acc.t_w > 0.0 {
        let base = slot.translation().unwrap_or(rest.translation);
        slot.set_translation(base.lerp(acc.t / acc.t_w, coverage(acc.t_w)));
    }
    if acc.s_w > 0.0 {
        let base = slot.scale().unwrap_or(rest.scale);
        slot.set_scale(base.lerp(acc.s / acc.s_w, coverage(acc.s_w)));
    }
    if acc.r_w > 0.0 {
        let base = slot.rotation().unwrap_or(rest.rotation);
        let target = normalized_quat(acc.r / acc.r_w, base);
        let c = coverage(acc.r_w);
        slot.set_rotation(if c >= 1.0 {
            target
        } else {
            slerp_shortest(base, target, c)
        });
    }
    if acc.w_w > 0.0 {
        let c = coverage(acc.w_w);
        let weights = base_weights(slot, weights, rest, acc.w.len());
        for (b, v) in weights.iter_mut().zip(&acc.w) {
            *b += (v / acc.w_w - *b) * c;
        }
    }
}

fn apply_additive(
    slot: &mut NodeSlot,
    weights: &mut Vec<f32>,
    rest: &RestPose,
    acc: &NodeAccum,
    layer_weight: f32,
) {
    // Deltas are summed with the playback weights (they already sum to at most one).
    if acc.t_w > 0.0 {
        let base = slot.translation().unwrap_or(rest.translation);
        slot.set_translation(base + acc.t * layer_weight);
    }
    if acc.s_w > 0.0 {
        let base = slot.scale().unwrap_or(rest.scale);
        slot.set_scale(base * (Vec3::ONE + acc.s * layer_weight));
    }
    if acc.r_w > 0.0 {
        let base = slot.rotation().unwrap_or(rest.rotation);
        // Weighted deltas plus the identity for the missing weight, normalized.
        let missing = (1.0 - acc.r_w).max(0.0);
        let d = normalized_quat(acc.r + Vec4::new(0.0, 0.0, 0.0, missing), Quat::IDENTITY);
        let d = slerp_shortest(Quat::IDENTITY, d, layer_weight);
        slot.set_rotation((d * base).normalize());
    }
    if acc.w_w > 0.0 {
        let weights = base_weights(slot, weights, rest, acc.w.len());
        for (b, d) in weights.iter_mut().zip(&acc.w) {
            *b += d * layer_weight;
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

/// Signed yaw difference `b - a`, wrapped into `(-π, π]`.
fn yaw_diff(a: f32, b: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let d = (b - a).rem_euclid(tau);
    if d > std::f32::consts::PI { d - tau } else { d }
}

/// The yaw change of `channel` (a rotation channel) for a playback step, like
/// [`displacement`]. Each segment is wrapped into `(-π, π]`, so a clip must not turn by half a
/// revolution or more between two samples of one step (or across its loop seam).
#[must_use]
pub fn yaw_displacement(
    channel: &Channel,
    from: f32,
    delta: f32,
    duration: f32,
    looping: bool,
) -> f32 {
    if delta == 0.0 || !delta.is_finite() || duration <= 0.0 {
        return 0.0;
    }
    let at = |t: f32| yaw_of(channel.sample_quat(t));
    let from = from.clamp(0.0, duration);
    if !looping {
        return yaw_diff(at(from), at((from + delta).clamp(0.0, duration)));
    }
    let lap = yaw_diff(at(0.0), at(duration));
    let end = from + delta;
    if (0.0..duration).contains(&end) {
        return yaw_diff(at(from), at(end));
    }
    if delta > 0.0 {
        let rest = delta - (duration - from);
        let laps = (rest / duration).floor();
        let partial = rest - laps * duration;
        yaw_diff(at(from), at(duration)) + lap * laps + yaw_diff(at(0.0), at(partial))
    } else {
        let rest = -delta - from;
        let laps = (rest / duration).floor();
        let partial = rest - laps * duration;
        yaw_diff(at(from), at(0.0)) - lap * laps + yaw_diff(at(duration), at(duration - partial))
    }
}

/// The weighted X/Z root-motion displacement of the base layer for the last
/// [`AnimationPlayer::advance`], in the root node's parent space. Slot layers (montages,
/// see [`crate::player::SLOT_LAYER_BASE`]) that animate the node blend their own motion
/// over it by their weight, as they do the pose.
#[must_use]
pub fn root_motion_delta(player: &AnimationPlayer, clips: &[Clip], node: usize) -> Vec3 {
    root_motion_delta_up(player, clips, node, Vec3::Y)
}

/// [`root_motion_delta`] for a parent space whose up direction is `up` (unit length; see
/// [`EvalOptions::root_motion_up`]): the displacement across `up`.
#[must_use]
pub fn root_motion_delta_up(
    player: &AnimationPlayer,
    clips: &[Clip],
    node: usize,
    up: Vec3,
) -> Vec3 {
    let total = blend_root_layers(player, node, Vec3::ZERO, |layer| {
        let mut sum = Vec3::ZERO;
        for_layer_playbacks(
            player,
            layer,
            clips,
            node,
            Property::Translation,
            |p, m, c, d, w| {
                let from = wrap_time(m.prev_time, d, p.looping);
                sum += displacement(c, from, m.delta, d, p.looping) * w;
            },
        );
        sum
    });
    if up == Vec3::Y {
        Vec3::new(total.x, 0.0, total.z)
    } else {
        total - up * total.dot(up)
    }
}

/// The weighted root-motion yaw change (radians about +Y) of the base layer (and the slot
/// layers over it, like [`root_motion_delta`]) for the last [`AnimationPlayer::advance`].
#[must_use]
pub fn root_motion_yaw_delta(player: &AnimationPlayer, clips: &[Clip], node: usize) -> f32 {
    blend_root_layers(player, node, 0.0, |layer| {
        let mut sum = 0.0;
        for_layer_playbacks(
            player,
            layer,
            clips,
            node,
            Property::Rotation,
            |p, m, c, d, w| {
                let from = wrap_time(m.prev_time, d, p.looping);
                sum += yaw_displacement(c, from, m.delta, d, p.looping) * w;
            },
        );
        sum
    })
}

/// The base layer's root motion (`of(layer 0)` scaled by its weight) with every
/// overriding slot layer that animates `node` blended over it by its weight.
fn blend_root_layers<T>(
    player: &AnimationPlayer,
    node: usize,
    zero: T,
    mut of: impl FnMut(&crate::player::Layer) -> T,
) -> T
where
    T: Copy + std::ops::Add<Output = T> + std::ops::Mul<f32, Output = T>,
{
    let usable = |l: &crate::player::Layer| {
        l.mode() == BlendMode::Override && l.weight() > 0.0 && l.includes(node)
    };
    let mut total = match player.layer(0) {
        Some(l) if usable(l) => of(l) * l.weight(),
        _ => zero,
    };
    for (index, layer) in player.layers().iter().enumerate() {
        if !crate::player::is_slot_layer(index) || !usable(layer) || layer.current().is_none() {
            continue;
        }
        let w = layer.weight();
        total = total * (1.0 - w) + of(layer) * w;
    }
    total
}

/// Calls `f(playback, member, channel, clip duration, weight within the layer)` for every
/// clip of a playback of `layer` (the clip itself, or a blend space's member clips) that
/// animates `property` of `node`.
fn for_layer_playbacks(
    player: &AnimationPlayer,
    layer: &crate::player::Layer,
    clips: &[Clip],
    node: usize,
    property: Property,
    mut f: impl FnMut(&Playback, MemberSample, &Channel, f32, f32),
) {
    for playback in layer.playbacks() {
        player.members(playback, clips, |clip, member| {
            if let Some(channel) = clip.channel(node, property) {
                f(
                    playback,
                    member,
                    channel,
                    clip.duration(),
                    playback.weight * member.weight,
                );
            }
        });
    }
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

    /// A 2 s clip moving node 0 along +X by `speed` units per second.
    fn stride(name: &str, duration: f32, speed: f32) -> Clip {
        let t = Channel::translation(
            0,
            Interpolation::Linear,
            vec![0.0, duration],
            &[Vec3::ZERO, Vec3::new(speed * duration, 0.0, 0.0)],
        )
        .unwrap();
        Clip::new(name, vec![t], 1).unwrap()
    }

    #[test]
    fn blend_spaces_sample_their_members_in_phase() {
        use crate::blend::{BlendPoint, BlendSpace};
        use glam::Vec2;
        // A 1 s walk at 1 u/s and a 0.5 s run at 4 u/s on a 1D speed axis.
        let clips = vec![stride("walk", 1.0, 1.0), stride("run", 0.5, 4.0)];
        let mut p = AnimationPlayer::new();
        let space = BlendSpace::new(vec![
            BlendPoint {
                clip: 0,
                position: Vec2::new(1.0, 0.0),
            },
            BlendPoint {
                clip: 1,
                position: Vec2::new(4.0, 0.0),
            },
        ])
        .unwrap();
        let motion = p.add_blend_space(space).unwrap();
        assert!(p.set_blend_position(motion, Vec2::new(2.5, 0.0)));
        assert_eq!(p.blend_weights(motion), Some(&[0.5, 0.5][..]));
        p.layer_mut(0).unwrap().play(motion, true, 1.0);
        // The cycle lasts 0.5 * 1 + 0.5 * 0.5 = 0.75 s: after 0.375 s both clips are halfway.
        p.advance(0.375, &clips);
        let pb = p.layer(0).unwrap().current().unwrap().clone();
        assert!((pb.time - 0.5).abs() < 1e-5, "{}", pb.time);
        let mut times = Vec::new();
        p.members(&pb, &clips, |_, m| times.push((m.clip, m.time, m.weight)));
        assert_eq!(times.len(), 2);
        assert!((times[0].1 - 0.5).abs() < 1e-5 && (times[1].1 - 0.25).abs() < 1e-5);
        let pose = evaluate(&p, &clips, &[RestPose::default()], EvalOptions::default());
        // Walk at 0.5 u, run at 1.0 u, half each.
        let x = pose[&0].translation.unwrap().x;
        assert!((x - 0.75).abs() < 1e-4, "{x}");
        // Root motion is the weighted member motion (walk moved 0.5 u, run 1.0 u).
        let opts = EvalOptions {
            root_motion_node: Some(0),
            ..EvalOptions::default()
        };
        let d = root_motion_delta(&p, &clips, 0);
        assert!((d.x - 0.75).abs() < 1e-4, "{d}");
        let pinned = evaluate(&p, &clips, &[RestPose::default()], opts);
        assert!(pinned[&0].translation.unwrap().x.abs() < 1e-4);
        // Moving the parameter mid-cycle keeps the phase; the dominant member follows.
        p.set_blend_position(motion, Vec2::new(4.0, 0.0));
        assert_eq!(p.dominant_member(&pb, &clips).unwrap().clip, 1);
        p.advance(0.25, &clips);
        let t = p.layer(0).unwrap().current().unwrap().time;
        assert!(
            t.abs() < 1e-5 || (t - 1.0).abs() < 1e-5,
            "wrapped at the run's end: {t}"
        );
        assert_eq!(p.motion_duration(motion, &clips), Some(1.0));
        assert!(p.is_playing(&clips));
        // Crossfading from a blend space to a clip and back keeps the weights normalised.
        p.layer_mut(0).unwrap().crossfade(0, 0.2, true, 1.0);
        p.advance(0.1, &clips);
        p.layer_mut(0).unwrap().crossfade(motion, 0.2, true, 1.0);
        assert!((p.layer(0).unwrap().total_weight() - 1.0).abs() < 1e-5);
        // Unknown blend spaces are refused and dropped like unknown clips.
        assert!(!p.set_blend_position(motion + 1, Vec2::ONE));
        p.layer_mut(1).unwrap().play(motion + 1, true, 1.0);
        p.advance(0.1, &clips);
        assert!(p.layer(1).unwrap().current().is_none());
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
            root_motion_yaw: false,
            ..EvalOptions::default()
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
    fn root_motion_follows_the_up_axis_of_a_turned_parent() {
        // The same walk under a parent turned −90° about X (a Z-up export): the world's up
        // is the parent's +Z, the walk's world +Z travel is the parent's −Y.
        let turn = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        let up = turn.inverse() * Vec3::Y;
        let local = |v: Vec3| turn.inverse() * v;
        let t = Channel::translation(
            0,
            Interpolation::Linear,
            vec![0.0, 0.5, 1.0],
            &[
                local(Vec3::ZERO),
                local(Vec3::new(0.0, 0.2, 1.0)),
                local(Vec3::new(0.0, 0.0, 2.0)),
            ],
        )
        .unwrap();
        let clips = vec![Clip::new("walk", vec![t], 1).unwrap()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        let opts = EvalOptions {
            root_motion_node: Some(0),
            root_motion_up: Some(up),
            ..EvalOptions::default()
        };
        p.advance(0.5, &clips);
        let d = turn * root_motion_delta_up(&p, &clips, 0, up);
        assert!(d.abs_diff_eq(Vec3::new(0.0, 0.0, 1.0), 1e-5), "{d}");
        let pinned = turn * evaluate(&p, &clips, &rest(), opts)[&0].translation.unwrap();
        assert!(
            pinned.abs_diff_eq(Vec3::new(0.0, 0.2, 0.0), 1e-5),
            "only the bob stays: {pinned}"
        );
        // Taking the parent's Y as up instead loses the travel and lifts the character by
        // the bob.
        let wrong = turn * root_motion_delta(&p, &clips, 0);
        assert!(wrong.abs_diff_eq(Vec3::new(0.0, 0.2, 0.0), 1e-5), "{wrong}");
    }

    #[test]
    fn slot_layers_pin_the_root_and_blend_their_root_motion_over_the_base() {
        // A lunge: node 0 moves +X by 1 unit in its 1 s.
        let lunge = Clip::new(
            "lunge",
            vec![
                Channel::translation(
                    0,
                    Interpolation::Linear,
                    vec![0.0, 1.0],
                    &[Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0)],
                )
                .unwrap(),
            ],
            3,
        )
        .unwrap();
        let clips = vec![walk(), lunge];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        let slot = p.layer_mut(crate::SLOT_LAYER_BASE).unwrap();
        slot.play(1, false, 1.0);
        slot.set_weight(0.5);
        p.advance(0.5, &clips);
        // Half the walk (0.5 s of 2 units/s) and half the lunge (0.5 s of 1 unit/s).
        let d = root_motion_delta(&p, &clips, 0);
        assert!(d.abs_diff_eq(Vec3::new(0.25, 0.0, 0.5), 1e-4), "{d}");
        let opts = EvalOptions {
            root_motion_node: Some(0),
            root_motion_yaw: false,
            ..EvalOptions::default()
        };
        let t = evaluate(&p, &clips, &rest(), opts)[&0].translation.unwrap();
        assert_eq!((t.x, t.z), (0.0, 0.0), "the slot layer is pinned too");
        // At full weight the slot replaces the base layer's motion.
        p.layer_mut(crate::SLOT_LAYER_BASE).unwrap().set_weight(1.0);
        p.advance(0.25, &clips);
        let d = root_motion_delta(&p, &clips, 0);
        assert!(d.abs_diff_eq(Vec3::new(0.25, 0.0, 0.0), 1e-4), "{d}");
        // A regular upper layer does not take part in root motion.
        let mut q = AnimationPlayer::new();
        q.layer_mut(0).unwrap().play(0, true, 1.0);
        q.layer_mut(1).unwrap().play(1, false, 1.0);
        q.advance(0.5, &clips);
        let d = root_motion_delta(&q, &clips, 0);
        assert!(d.abs_diff_eq(Vec3::new(0.0, 0.0, 1.0), 1e-4), "{d}");
    }

    #[test]
    fn layer_masks_restrict_nodes() {
        let clips = vec![walk(), wave()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        let upper = p.layer_mut(1).unwrap();
        upper.play(1, true, 1.0);
        // Only node 2 may be animated by the upper layer: node 1 keeps the base clip.
        upper.set_mask(Some(vec![false, false, true]));
        p.advance(0.5, &clips);
        let pose = evaluate(&p, &clips, &rest(), EvalOptions::default());
        assert!(
            pose[&1]
                .rotation
                .unwrap()
                .abs_diff_eq(Quat::from_rotation_x(0.5), 1e-5)
        );
        assert!(pose[&2].weights.is_some());
        // The buffer API gives the same result and can be reused.
        let mut buffer = PoseBuffer::new();
        evaluate_into(&p, &clips, &rest(), EvalOptions::default(), &mut buffer);
        assert_eq!(buffer.to_pose(), pose);
        evaluate_into(&p, &clips, &rest(), EvalOptions::default(), &mut buffer);
        assert_eq!(buffer.to_pose(), pose);
        assert!(buffer.nodes()[0].scale().is_none());
    }

    #[test]
    fn buffer_slots_are_compact_and_keep_weights_aside() {
        assert!(size_of::<NodeSlot>() <= 48);
        let clips = vec![walk(), wave()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        p.layer_mut(1).unwrap().play(1, true, 1.0);
        p.advance(0.75, &clips);
        let mut buffer = PoseBuffer::new();
        evaluate_into(&p, &clips, &rest(), EvalOptions::default(), &mut buffer);
        let [moving, turning, morphing] = buffer.nodes() else {
            panic!("three nodes");
        };
        assert!(moving.moves() && moving.translation().is_some());
        assert!(moving.rotation().is_none() && moving.scale().is_none());
        assert!(!moving.has_weights() && buffer.weights(0).is_none());
        assert!(turning.moves() && turning.rotation().is_some());
        assert!(!morphing.moves() && morphing.is_animated() && morphing.has_weights());
        assert_eq!(buffer.weights(2), Some(&[1.0, 0.5][..]));
        assert_eq!(buffer.weights(7), None);
        // A pose that stops animating a node clears its slot.
        let mut walking = AnimationPlayer::new();
        walking.layer_mut(0).unwrap().play(0, true, 1.0);
        evaluate_into(
            &walking,
            &clips,
            &rest(),
            EvalOptions::default(),
            &mut buffer,
        );
        assert!(!buffer.nodes()[2].is_animated());
        assert_eq!(buffer.weights(2), None);
        assert_eq!(buffer.nodes()[2], NodeSlot::default());
    }

    #[test]
    fn root_yaw_is_extracted_and_pinned() {
        // Node 0 turns 90° about +Y per 1 s loop.
        let r = Channel::rotation(
            0,
            Interpolation::Linear,
            vec![0.0, 0.5, 1.0],
            &[
                Quat::IDENTITY,
                Quat::from_rotation_y(std::f32::consts::FRAC_PI_4),
                Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
            ],
        )
        .unwrap();
        let clips = vec![Clip::new("turn", vec![r], 1).unwrap()];
        let mut p = AnimationPlayer::new();
        p.layer_mut(0).unwrap().play(0, true, 1.0);
        let mut turned = 0.0;
        for _ in 0..25 {
            p.advance(0.1, &clips);
            turned += root_motion_yaw_delta(&p, &clips, 0);
        }
        // 2.5 loops of a quarter turn each.
        assert!(
            (turned - 2.5 * std::f32::consts::FRAC_PI_2).abs() < 1e-3,
            "{turned}"
        );
        let opts = EvalOptions {
            root_motion_node: Some(0),
            root_motion_yaw: true,
            ..EvalOptions::default()
        };
        let pose = evaluate(&p, &clips, &[RestPose::default()], opts);
        assert!(
            yaw_of(pose[&0].rotation.unwrap()).abs() < 1e-5,
            "yaw pinned"
        );
        assert!((yaw_of(Quat::from_rotation_y(0.7)) - 0.7).abs() < 1e-6);
        assert!((yaw_diff(3.0, -3.0) - (std::f32::consts::TAU - 6.0)).abs() < 1e-5);
        // Masked-out or missing root nodes produce no motion.
        p.layer_mut(0).unwrap().set_mask(Some(vec![false]));
        assert_eq!(root_motion_yaw_delta(&p, &clips, 0), 0.0);
        assert_eq!(root_motion_delta(&p, &clips, 3), Vec3::ZERO);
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

    /// One scratch shared by evaluations of different players and models (as a crowd's
    /// chunk shares one) gives exactly the poses each buffer's own scratch gives, with
    /// crossfades, additive layers, morph weights and root-motion pinning.
    #[test]
    fn a_shared_scratch_gives_the_same_poses() {
        let clips = vec![walk(), wave()];
        let wide_rest: Vec<RestPose> = rest().into_iter().chain([RestPose::default()]).collect();
        let mut crossfading = AnimationPlayer::new();
        crossfading.layer_mut(0).unwrap().play(0, true, 1.0);
        crossfading.advance(0.3, &clips);
        crossfading
            .layer_mut(0)
            .unwrap()
            .crossfade(1, 1.0, true, 1.0);
        crossfading.advance(0.4, &clips);
        let mut additive = AnimationPlayer::new();
        additive.layer_mut(0).unwrap().play(1, true, 1.0);
        let add = additive.layer_mut(1).unwrap();
        add.set_mode(BlendMode::Additive);
        add.set_weight(0.7);
        add.play(0, true, 1.0);
        additive.advance(0.55, &clips);
        let pinned = EvalOptions {
            root_motion_node: Some(0),
            root_motion_yaw: true,
            ..EvalOptions::default()
        };
        let cases = [
            (&crossfading, rest(), EvalOptions::default()),
            (&additive, wide_rest.clone(), pinned),
            (&crossfading, wide_rest, pinned),
            (&additive, rest(), EvalOptions::default()),
        ];
        let mut scratch = PoseScratch::new();
        for (i, (player, rest, options)) in cases.iter().enumerate() {
            let mut own = PoseBuffer::new();
            evaluate_into(player, &clips, rest, *options, &mut own);
            let mut shared = PoseBuffer::new();
            evaluate_with(player, &clips, rest, *options, &mut shared, &mut scratch);
            assert_eq!(shared.nodes(), own.nodes(), "case {i}");
            assert!(own.nodes().iter().any(NodeSlot::is_animated), "case {i}");
        }
    }
}
