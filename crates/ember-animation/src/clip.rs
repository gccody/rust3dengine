//! Animation clips: keyframed channels and their sampling.
//!
//! A [`Clip`] is a set of [`Channel`]s, each animating one property (translation, rotation,
//! scale or morph-target weights) of one node of a model's hierarchy. Nodes are referenced by
//! index, exactly as in glTF, so a clip stays independent of the entities it is later bound to.
//!
//! Everything is validated when a channel or clip is built: keyframe times must be finite,
//! non-negative and sorted, the value count must match the interpolation mode and no value may
//! be NaN or infinite. Sampling therefore never fails and never panics, which matters because
//! clips come from untrusted asset files and are sampled every frame.

use std::collections::HashMap;

use glam::{Quat, Vec3, Vec4};

/// Largest number of morph targets a weights channel may animate.
pub const MAX_MORPH_TARGETS: usize = 256;
/// Largest number of keyframes accepted in one channel (a 1 kHz clip of 4.5 hours).
pub const MAX_KEYFRAMES: usize = 1 << 24;

/// Errors produced while building channels and clips.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ClipError {
    /// The clip has no channels at all.
    #[error("clip '{0}' has no channels")]
    NoChannels(String),
    /// A channel has no keyframes.
    #[error("channel for node {0} has no keyframes")]
    EmptyChannel(usize),
    /// A channel has more keyframes than [`MAX_KEYFRAMES`].
    #[error("channel for node {node} has {count} keyframes (limit {MAX_KEYFRAMES})")]
    TooManyKeyframes {
        /// Target node.
        node: usize,
        /// Keyframe count.
        count: usize,
    },
    /// Keyframe times are not finite, negative or decreasing.
    #[error("channel for node {0} has invalid keyframe times (must be finite, >= 0 and sorted)")]
    InvalidTimes(usize),
    /// The number of values does not match the keyframes and interpolation.
    #[error("channel for node {node} has {got} values, expected {expected}")]
    ValueCount {
        /// Target node.
        node: usize,
        /// Values present.
        got: usize,
        /// Values required.
        expected: usize,
    },
    /// A keyframe value is NaN or infinite (or a rotation has zero length).
    #[error("channel for node {0} contains non-finite or degenerate values")]
    InvalidValues(usize),
    /// A weights channel animates zero or too many morph targets.
    #[error(
        "weights channel for node {node} animates {count} morph targets (1..={MAX_MORPH_TARGETS})"
    )]
    MorphTargetCount {
        /// Target node.
        node: usize,
        /// Morph target count.
        count: usize,
    },
    /// A channel targets a node that does not exist.
    #[error("clip '{clip}' animates node {node} but the model has only {node_count} nodes")]
    MissingNode {
        /// Clip name.
        clip: String,
        /// Target node.
        node: usize,
        /// Number of nodes of the model.
        node_count: usize,
    },
    /// Two channels animate the same property of the same node.
    #[error("clip '{clip}' animates {property:?} of node {node} twice")]
    DuplicateChannel {
        /// Clip name.
        clip: String,
        /// Target node.
        node: usize,
        /// Animated property.
        property: Property,
    },
}

/// How values between two keyframes are computed (glTF `sampler.interpolation`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Interpolation {
    /// Hold the previous keyframe's value until the next keyframe.
    Step,
    /// Linear interpolation (spherical for rotations).
    #[default]
    Linear,
    /// Cubic Hermite spline with explicit in/out tangents per keyframe.
    CubicSpline,
}

impl Interpolation {
    /// Stored elements per keyframe: three (in-tangent, value, out-tangent) for cubic
    /// splines, one otherwise.
    #[must_use]
    pub fn elements_per_key(self) -> usize {
        match self {
            Self::CubicSpline => 3,
            Self::Step | Self::Linear => 1,
        }
    }
}

/// The node property a channel animates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Property {
    /// Local translation (`Vec3`).
    Translation,
    /// Local rotation (unit quaternion).
    Rotation,
    /// Local scale (`Vec3`).
    Scale,
    /// Morph-target weights of the node's mesh (one float per target).
    Weights,
}

/// One animated property of one node.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    target: usize,
    property: Property,
    interpolation: Interpolation,
    times: Vec<f32>,
    /// Flat values: `times.len() * elements_per_key * width` floats.
    values: Vec<f32>,
    /// Floats per element (3 for translation/scale, 4 for rotation, the target count for
    /// weights).
    width: usize,
}

impl Channel {
    /// A translation channel.
    pub fn translation(
        target: usize,
        interpolation: Interpolation,
        times: Vec<f32>,
        values: &[Vec3],
    ) -> Result<Self, ClipError> {
        let flat = values.iter().flat_map(|v| v.to_array()).collect();
        Self::new(target, Property::Translation, interpolation, times, flat, 3)
    }

    /// A rotation channel (quaternions are normalized; tangents of cubic splines are kept).
    pub fn rotation(
        target: usize,
        interpolation: Interpolation,
        times: Vec<f32>,
        values: &[Quat],
    ) -> Result<Self, ClipError> {
        let flat = values.iter().flat_map(|q| q.to_array()).collect();
        Self::new(target, Property::Rotation, interpolation, times, flat, 4)
    }

    /// A scale channel.
    pub fn scale(
        target: usize,
        interpolation: Interpolation,
        times: Vec<f32>,
        values: &[Vec3],
    ) -> Result<Self, ClipError> {
        let flat = values.iter().flat_map(|v| v.to_array()).collect();
        Self::new(target, Property::Scale, interpolation, times, flat, 3)
    }

    /// A morph-target weights channel animating `targets` weights.
    pub fn weights(
        target: usize,
        interpolation: Interpolation,
        times: Vec<f32>,
        targets: usize,
        values: Vec<f32>,
    ) -> Result<Self, ClipError> {
        if targets == 0 || targets > MAX_MORPH_TARGETS {
            return Err(ClipError::MorphTargetCount {
                node: target,
                count: targets,
            });
        }
        Self::new(
            target,
            Property::Weights,
            interpolation,
            times,
            values,
            targets,
        )
    }

    /// Builds a channel from flat values (`width` floats per element) and validates it.
    pub fn new(
        target: usize,
        property: Property,
        interpolation: Interpolation,
        times: Vec<f32>,
        mut values: Vec<f32>,
        width: usize,
    ) -> Result<Self, ClipError> {
        let expected_width = match property {
            Property::Translation | Property::Scale => 3,
            Property::Rotation => 4,
            Property::Weights => width,
        };
        if width != expected_width || width == 0 || width > MAX_MORPH_TARGETS {
            return Err(ClipError::MorphTargetCount {
                node: target,
                count: width,
            });
        }
        if times.is_empty() {
            return Err(ClipError::EmptyChannel(target));
        }
        if times.len() > MAX_KEYFRAMES {
            return Err(ClipError::TooManyKeyframes {
                node: target,
                count: times.len(),
            });
        }
        let sorted = times.windows(2).all(|w| w[0] <= w[1]);
        if !sorted || times.iter().any(|t| !t.is_finite() || *t < 0.0) {
            return Err(ClipError::InvalidTimes(target));
        }
        let expected = times.len() * interpolation.elements_per_key() * width;
        if values.len() != expected {
            return Err(ClipError::ValueCount {
                node: target,
                got: values.len(),
                expected,
            });
        }
        if values.iter().any(|v| !v.is_finite()) {
            return Err(ClipError::InvalidValues(target));
        }
        if property == Property::Rotation {
            // Normalize the value quaternions (not the cubic tangents, which are derivatives).
            let per_key = interpolation.elements_per_key();
            for (i, q) in values.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let is_value = per_key == 1 || i % 3 == 1;
                if !is_value {
                    continue;
                }
                let quat = Quat::from_slice(q);
                if quat.length_squared() < 1e-12 {
                    return Err(ClipError::InvalidValues(target));
                }
                q.copy_from_slice(&quat.normalize().to_array());
            }
        }
        Ok(Self {
            target,
            property,
            interpolation,
            times,
            values,
            width,
        })
    }

    /// Index of the animated node.
    #[must_use]
    pub fn target(&self) -> usize {
        self.target
    }

    /// The animated property.
    #[must_use]
    pub fn property(&self) -> Property {
        self.property
    }

    /// Interpolation mode.
    #[must_use]
    pub fn interpolation(&self) -> Interpolation {
        self.interpolation
    }

    /// Keyframe times in seconds (sorted).
    #[must_use]
    pub fn times(&self) -> &[f32] {
        &self.times
    }

    /// The stored values, flat: per keyframe `elements_per_key` elements of
    /// [`Self::width`] floats (in-tangent, value, out-tangent for cubic splines), as glTF
    /// stores them (for writing clips back out).
    #[must_use]
    pub fn values(&self) -> &[f32] {
        &self.values
    }

    /// Floats per sampled element (3, 4 or the morph target count).
    #[must_use]
    pub fn width(&self) -> usize {
        self.width
    }

    /// Time of the last keyframe.
    #[must_use]
    pub fn end_time(&self) -> f32 {
        self.times.last().copied().unwrap_or(0.0)
    }

    /// The stored element `element` (0 = in-tangent, 1 = value, 2 = out-tangent for cubic
    /// splines; always the value otherwise) of keyframe `key`.
    fn element(&self, key: usize, element: usize) -> &[f32] {
        let per_key = self.interpolation.elements_per_key();
        let slot = if per_key == 1 { key } else { key * 3 + element };
        let start = slot * self.width;
        &self.values[start..start + self.width]
    }

    /// The value of keyframe `key`.
    fn key_value(&self, key: usize) -> &[f32] {
        self.element(key, 1)
    }

    /// Where time `t` falls among the keyframes (clamped to the keyframe range): the
    /// search [`Self::sample_into`] starts with. Channels with the same keyframe times share
    /// it, so a clip searches once per [timeline](Clip::timeline_of), not per channel.
    #[must_use]
    pub fn key_at(&self, t: f32) -> KeyPos {
        key_at(&self.times, t)
    }

    /// Samples the channel at time `t` (clamped to the keyframe range) into `out`, which
    /// must hold [`Self::width`] floats (shorter buffers receive a prefix).
    ///
    /// Keyframe times return the keyframe value exactly. Rotations use shortest-path
    /// spherical interpolation and are returned normalized.
    pub fn sample_into(&self, t: f32, out: &mut [f32]) {
        self.sample_key_into(self.key_at(t), out);
    }

    /// [`Self::sample_into`] at a position found by [`Self::key_at`] (on this channel or
    /// one with the same keyframe times).
    pub fn sample_key_into(&self, key: KeyPos, out: &mut [f32]) {
        let Some((k0, k1, s, span)) = self.segment(key) else {
            copy_prefix(out, self.key_value(self.clamp_key(key.k0)));
            return;
        };
        match self.interpolation {
            Interpolation::Step => copy_prefix(out, self.key_value(k0)),
            Interpolation::Linear => {
                let (a, b) = (self.key_value(k0), self.key_value(k1));
                if self.property == Property::Rotation {
                    let q = slerp_shortest(Quat::from_slice(a), Quat::from_slice(b), s);
                    copy_prefix(out, &q.to_array());
                } else {
                    for (o, (x, y)) in out.iter_mut().zip(a.iter().zip(b)) {
                        *o = x + (y - x) * s;
                    }
                }
            }
            Interpolation::CubicSpline => {
                let v0 = self.element(k0, 1);
                let b0 = self.element(k0, 2);
                let a1 = self.element(k1, 0);
                let v1 = self.element(k1, 1);
                let [h00, h10, h01, h11] = hermite(s, span);
                for (i, o) in out.iter_mut().enumerate().take(self.width) {
                    *o = h00 * v0[i] + h10 * b0[i] + h01 * v1[i] + h11 * a1[i];
                }
                if self.property == Property::Rotation && out.len() >= 4 {
                    let q = Quat::from_slice(out);
                    let q = if q.is_finite() && q.length_squared() > 1e-12 {
                        q.normalize()
                    } else {
                        Quat::from_slice(v0)
                    };
                    copy_prefix(out, &q.to_array());
                }
            }
        }
    }

    /// A translation or scale channel's value at a position found by [`Self::key_at`]:
    /// [`Self::sample_key_into`] without the width-generic buffer (the same arithmetic, so
    /// the same bits). Other channels give their first three floats.
    #[must_use]
    pub fn vec3_at(&self, key: KeyPos) -> Vec3 {
        if self.width != 3 {
            let mut out = [0.0; 3];
            self.sample_key_into(key, &mut out);
            return Vec3::from_array(out);
        }
        let v = |k: usize, e: usize| Vec3::from_slice(self.element(k, e));
        let Some((k0, k1, s, span)) = self.segment(key) else {
            return v(self.clamp_key(key.k0), 1);
        };
        match self.interpolation {
            Interpolation::Step => v(k0, 1),
            Interpolation::Linear => {
                let (a, b) = (v(k0, 1), v(k1, 1));
                a + (b - a) * s
            }
            Interpolation::CubicSpline => {
                let [h00, h10, h01, h11] = hermite(s, span);
                v(k0, 1) * h00 + v(k0, 2) * h10 + v(k1, 1) * h01 + v(k1, 0) * h11
            }
        }
    }

    /// A rotation channel's value at a position found by [`Self::key_at`]:
    /// [`Self::sample_key_into`] without the width-generic buffer (the same arithmetic, so
    /// the same bits). Other channels give the identity.
    #[must_use]
    pub fn quat_at(&self, key: KeyPos) -> Quat {
        if self.property != Property::Rotation {
            let mut out = [0.0, 0.0, 0.0, 1.0];
            self.sample_key_into(key, &mut out);
            return Quat::from_array(out);
        }
        let q = |k: usize, e: usize| Quat::from_slice(self.element(k, e));
        let Some((k0, k1, s, span)) = self.segment(key) else {
            return q(self.clamp_key(key.k0), 1);
        };
        match self.interpolation {
            Interpolation::Step => q(k0, 1),
            Interpolation::Linear => slerp_shortest(q(k0, 1), q(k1, 1), s),
            Interpolation::CubicSpline => {
                let v = |k: usize, e: usize| Vec4::from_slice(self.element(k, e));
                let [h00, h10, h01, h11] = hermite(s, span);
                let r = v(k0, 1) * h00 + v(k0, 2) * h10 + v(k1, 1) * h01 + v(k1, 0) * h11;
                let r = Quat::from_vec4(r);
                if r.is_finite() && r.length_squared() > 1e-12 {
                    r.normalize()
                } else {
                    q(k0, 1)
                }
            }
        }
    }

    /// `key` clamped to this channel's keyframes (a position found on another channel's
    /// times is only meaningful when they are equal; this keeps a mismatch from panicking).
    fn clamp_key(&self, k: u32) -> usize {
        (k as usize).min(self.times.len() - 1)
    }

    /// The keyframes `(k0, k1, s, span)` to interpolate between at `key`, or `None` when it
    /// is exactly keyframe `key.k0`.
    #[inline]
    fn segment(&self, key: KeyPos) -> Option<(usize, usize, f32, f32)> {
        if key.k1 == key.k0 {
            return None;
        }
        let (k0, k1) = (key.k0 as usize, key.k1 as usize);
        if k1 >= self.times.len() {
            return None;
        }
        Some((k0, k1, key.s, key.span))
    }

    /// Samples a translation or scale channel.
    #[must_use]
    pub fn sample_vec3(&self, t: f32) -> Vec3 {
        let mut out = [0.0; 3];
        self.sample_into(t, &mut out);
        Vec3::from_array(out)
    }

    /// Samples a rotation channel.
    #[must_use]
    pub fn sample_quat(&self, t: f32) -> Quat {
        let mut out = [0.0, 0.0, 0.0, 1.0];
        self.sample_into(t, &mut out);
        Quat::from_array(out)
    }
}

fn copy_prefix(out: &mut [f32], src: &[f32]) {
    let n = out.len().min(src.len());
    out[..n].copy_from_slice(&src[..n]);
}

/// The cubic Hermite basis `[h00, h10, h01, h11]` at `s` for a segment `span` seconds long
/// (the tangent terms scaled by it).
#[inline]
fn hermite(s: f32, span: f32) -> [f32; 4] {
    let s2 = s * s;
    let s3 = s2 * s;
    [
        2.0 * s3 - 3.0 * s2 + 1.0,
        (s3 - 2.0 * s2 + s) * span,
        -2.0 * s3 + 3.0 * s2,
        (s3 - s2) * span,
    ]
}

/// Where a time falls among a channel's keyframes ([`Channel::key_at`]): either exactly
/// keyframe `k0` (`k1 == k0`; also before the first and after the last keyframe), or `s`
/// (`0..=1`) of the way from `k0` to `k1 = k0 + 1`, which are `span` seconds apart.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeyPos {
    k0: u32,
    k1: u32,
    s: f32,
    span: f32,
}

/// [`Channel::key_at`] on keyframe times `times` (sorted, not empty, at most
/// [`MAX_KEYFRAMES`]).
fn key_at(times: &[f32], t: f32) -> KeyPos {
    let exact = |k: usize| KeyPos {
        k0: k as u32,
        k1: k as u32,
        s: 0.0,
        span: 0.0,
    };
    let last = times.len().saturating_sub(1);
    let t = if t.is_finite() { t } else { 0.0 };
    // Index of the first keyframe strictly after `t`.
    let next = times.partition_point(|&k| k <= t);
    if next == 0 {
        return exact(0);
    }
    if next > last {
        return exact(last);
    }
    let k0 = next - 1;
    let (t0, t1) = (times[k0], times[next]);
    let span = t1 - t0;
    if t <= t0 || span <= 0.0 {
        return exact(k0);
    }
    KeyPos {
        k0: k0 as u32,
        k1: next as u32,
        s: ((t - t0) / span).clamp(0.0, 1.0),
        span,
    }
}

/// Spherical linear interpolation along the shortest arc. `s == 0` returns `a` and `s == 1`
/// returns `b` (or `-b`, the same rotation) exactly; nearly parallel inputs fall back to
/// normalized linear interpolation.
#[must_use]
pub fn slerp_shortest(a: Quat, b: Quat, s: f32) -> Quat {
    if s <= 0.0 {
        return a;
    }
    let mut dot = a.dot(b);
    let b = if dot < 0.0 {
        dot = -dot;
        -b
    } else {
        b
    };
    if s >= 1.0 {
        return b;
    }
    let (wa, wb) = if dot > 0.9995 {
        (1.0 - s, s)
    } else {
        let theta = dot.clamp(-1.0, 1.0).acos();
        let sin = theta.sin();
        (((1.0 - s) * theta).sin() / sin, (s * theta).sin() / sin)
    };
    let v = Vec4::from(a) * wa + Vec4::from(b) * wb;
    let q = Quat::from_vec4(v);
    if q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        a
    }
}

/// A named sequence of channels.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    name: String,
    duration: f32,
    channels: Vec<Channel>,
    /// Per channel, its timeline: channels with equal keyframe times share one (see
    /// [`Clip::keys_at`]).
    timelines: Vec<u32>,
    /// Per timeline, the first channel on it.
    timeline_heads: Vec<u32>,
}

impl Clip {
    /// Builds a clip for a model with `node_count` nodes. Fails when there are no channels,
    /// when a channel targets a node that does not exist, when two channels animate the same
    /// property of the same node. A clip whose keys are all at time zero is a valid *pose*
    /// clip (duration 0): it holds its values, finishes at once when not looping, and fires
    /// no events.
    pub fn new(
        name: impl Into<String>,
        channels: Vec<Channel>,
        node_count: usize,
    ) -> Result<Self, ClipError> {
        let name = name.into();
        if channels.is_empty() {
            return Err(ClipError::NoChannels(name));
        }
        let mut seen: Vec<(usize, Property)> = Vec::with_capacity(channels.len());
        for c in &channels {
            if c.target >= node_count {
                return Err(ClipError::MissingNode {
                    clip: name,
                    node: c.target,
                    node_count,
                });
            }
            seen.push((c.target, c.property));
        }
        seen.sort_unstable();
        if let Some(w) = seen.windows(2).find(|w| w[0] == w[1]) {
            return Err(ClipError::DuplicateChannel {
                clip: name,
                node: w[0].0,
                property: w[0].1,
            });
        }
        let duration = channels.iter().map(Channel::end_time).fold(0.0, f32::max);
        // Exporters usually key every channel of a clip at the same times (glTF samplers
        // often share one input accessor): those channels share one keyframe search.
        let mut timelines = Vec::with_capacity(channels.len());
        let mut timeline_heads: Vec<u32> = Vec::new();
        let mut by_times: HashMap<Vec<u32>, u32> = HashMap::new();
        for (i, c) in channels.iter().enumerate() {
            let bits = c.times.iter().map(|t| t.to_bits()).collect();
            let next = timeline_heads.len() as u32;
            let timeline = *by_times.entry(bits).or_insert(next);
            if timeline == next {
                timeline_heads.push(i as u32);
            }
            timelines.push(timeline);
        }
        Ok(Self {
            name,
            duration,
            channels,
            timelines,
            timeline_heads,
        })
    }

    /// Clip name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Length in seconds (time of the last keyframe of any channel).
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.duration
    }

    /// The channels.
    #[must_use]
    pub fn channels(&self) -> &[Channel] {
        &self.channels
    }

    /// Number of distinct keyframe timelines among the channels (channels keyed at the same
    /// times share one).
    #[must_use]
    pub fn timeline_count(&self) -> usize {
        self.timeline_heads.len()
    }

    /// The timeline of channel `index` (an index into [`Self::keys_at`]'s output); 0 for an
    /// index out of range.
    #[must_use]
    pub fn timeline_of(&self, index: usize) -> usize {
        self.timelines.get(index).map_or(0, |&t| t as usize)
    }

    /// Where time `t` falls on each timeline ([`Channel::key_at`], one search per timeline
    /// instead of one per channel), written over `out` (which keeps its capacity). Sample
    /// channel `i` at `out[self.timeline_of(i)]`.
    pub fn keys_at(&self, t: f32, out: &mut Vec<KeyPos>) {
        out.clear();
        out.extend(
            self.timeline_heads
                .iter()
                .map(|&c| self.channels[c as usize].key_at(t)),
        );
    }

    /// The channel animating `property` of `node`, if any.
    #[must_use]
    pub fn channel(&self, node: usize, property: Property) -> Option<&Channel> {
        self.channels
            .iter()
            .find(|c| c.target == node && c.property == property)
    }

    /// Indices of every animated node, ascending and without duplicates.
    #[must_use]
    pub fn targets(&self) -> Vec<usize> {
        let mut t: Vec<usize> = self.channels.iter().map(|c| c.target).collect();
        t.sort_unstable();
        t.dedup();
        t
    }

    /// Maps a playback time into the clip: wraps for looping clips (`duration` maps to 0),
    /// clamps to `[0, duration]` otherwise. Non-finite times map to 0.
    #[must_use]
    pub fn wrap_time(&self, t: f32, looping: bool) -> f32 {
        wrap_time(t, self.duration, looping)
    }
}

/// See [`Clip::wrap_time`].
#[must_use]
pub fn wrap_time(t: f32, duration: f32, looping: bool) -> f32 {
    if !t.is_finite() || duration <= 0.0 {
        return 0.0;
    }
    if looping {
        let w = t.rem_euclid(duration);
        // `rem_euclid` may round up to `duration` for tiny negative inputs.
        if w >= duration { 0.0 } else { w }
    } else {
        t.clamp(0.0, duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    fn lin_translation() -> Channel {
        Channel::translation(
            0,
            Interpolation::Linear,
            vec![0.0, 1.0, 3.0],
            &[
                Vec3::ZERO,
                Vec3::new(2.0, 0.0, 0.0),
                Vec3::new(2.0, 4.0, 0.0),
            ],
        )
        .unwrap()
    }

    #[test]
    fn linear_is_exact_at_keys_and_interpolates_between() {
        let c = lin_translation();
        assert_eq!(c.sample_vec3(0.0), Vec3::ZERO);
        assert_eq!(c.sample_vec3(1.0), Vec3::new(2.0, 0.0, 0.0));
        assert_eq!(c.sample_vec3(3.0), Vec3::new(2.0, 4.0, 0.0));
        assert!(
            c.sample_vec3(0.5)
                .abs_diff_eq(Vec3::new(1.0, 0.0, 0.0), 1e-6)
        );
        assert!(
            c.sample_vec3(2.0)
                .abs_diff_eq(Vec3::new(2.0, 2.0, 0.0), 1e-6)
        );
        // Outside the key range the ends are held.
        assert_eq!(c.sample_vec3(-1.0), Vec3::ZERO);
        assert_eq!(c.sample_vec3(10.0), Vec3::new(2.0, 4.0, 0.0));
        assert_eq!(c.sample_vec3(f32::NAN), Vec3::ZERO);
    }

    #[test]
    fn step_holds_the_previous_key() {
        let c = Channel::scale(
            3,
            Interpolation::Step,
            vec![0.0, 1.0],
            &[Vec3::ONE, Vec3::splat(2.0)],
        )
        .unwrap();
        assert_eq!(c.sample_vec3(0.0), Vec3::ONE);
        assert_eq!(c.sample_vec3(0.999), Vec3::ONE);
        assert_eq!(c.sample_vec3(1.0), Vec3::splat(2.0));
        assert_eq!(c.sample_vec3(5.0), Vec3::splat(2.0));
    }

    #[test]
    fn cubic_spline_hits_keys_and_follows_tangents() {
        // in-tangent, value, out-tangent per key. Values 0 -> 1 with zero tangents give
        // the smoothstep curve; tangents of 1 (per second) over a 2 s span bend it.
        let flat = |v: [f32; 9]| -> Vec<Vec3> { v.iter().map(|&x| Vec3::splat(x)).collect() };
        let c = Channel::translation(
            0,
            Interpolation::CubicSpline,
            vec![0.0, 1.0, 3.0],
            &flat([0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 3.0, 0.0]),
        )
        .unwrap();
        assert_eq!(c.sample_vec3(0.0), Vec3::ZERO);
        assert_eq!(c.sample_vec3(1.0), Vec3::ONE);
        assert_eq!(c.sample_vec3(3.0), Vec3::splat(3.0));
        // Smoothstep midpoint of the first segment.
        assert!(close(c.sample_vec3(0.5).x, 0.5));
        assert!(close(c.sample_vec3(0.25).x, 3.0 * 0.0625 - 2.0 * 0.015625));
        // Second segment: p0=1, m0=0, p1=3, m1=1 over span 2 at s = 0.5:
        // h00 = .5, h10 = .125, h01 = .5, h11 = -.125 -> 0.5 + 1.5 - 0.125 * 2 * 1.
        assert!(
            close(c.sample_vec3(2.0).x, 0.5 + 1.5 - 0.25),
            "{}",
            c.sample_vec3(2.0).x
        );
    }

    #[test]
    fn rotations_take_the_shortest_path() {
        let a = Quat::from_rotation_y(0.0);
        let b = Quat::from_rotation_y(170f32.to_radians());
        // The same rotation as `b`, but on the other hemisphere.
        let neg_b = -b;
        let c = Channel::rotation(0, Interpolation::Linear, vec![0.0, 1.0], &[a, neg_b]).unwrap();
        let mid = c.sample_quat(0.5);
        let expected = Quat::from_rotation_y(85f32.to_radians());
        assert!(mid.dot(expected).abs() > 0.9999, "{mid:?}");
        // Exact at keys, normalized in between.
        assert_eq!(c.sample_quat(0.0), a);
        assert!((c.sample_quat(0.3).length() - 1.0).abs() < 1e-5);
        let end = c.sample_quat(1.0);
        assert!(end.dot(b).abs() > 0.99999);
        // Unnormalized input keys are normalized at build time.
        let c = Channel::rotation(
            0,
            Interpolation::Step,
            vec![0.0],
            &[Quat::from_xyzw(0.0, 0.0, 0.0, 2.0)],
        )
        .unwrap();
        assert_eq!(c.sample_quat(0.0), Quat::IDENTITY);
    }

    #[test]
    fn slerp_helper_is_exact_at_ends_and_handles_parallel_inputs() {
        let a = Quat::from_rotation_x(0.3);
        let b = Quat::from_rotation_x(1.3);
        assert_eq!(slerp_shortest(a, b, 0.0), a);
        assert_eq!(slerp_shortest(a, b, 1.0), b);
        assert!(slerp_shortest(a, a, 0.5).abs_diff_eq(a, 1e-6));
        let mid = slerp_shortest(a, b, 0.5);
        assert!(mid.abs_diff_eq(Quat::from_rotation_x(0.8), 1e-5));
        // Opposite hemispheres: the result stays on `a`'s side.
        let mid = slerp_shortest(a, -b, 0.5);
        assert!(mid.dot(Quat::from_rotation_x(0.8)) > 0.9999);
    }

    #[test]
    fn weights_channels_sample_every_target() {
        let c = Channel::weights(
            1,
            Interpolation::Linear,
            vec![0.0, 2.0],
            2,
            vec![0.0, 1.0, 1.0, 0.0],
        )
        .unwrap();
        let mut out = [0.0; 2];
        c.sample_into(0.5, &mut out);
        assert!(close(out[0], 0.25) && close(out[1], 0.75));
        // A shorter buffer receives a prefix, a longer one keeps its tail.
        let mut short = [9.0; 1];
        c.sample_into(2.0, &mut short);
        assert_eq!(short, [1.0]);
        let mut long = [9.0; 3];
        c.sample_into(2.0, &mut long);
        assert_eq!(long, [1.0, 0.0, 9.0]);
    }

    #[test]
    fn invalid_channels_are_errors() {
        let v = [Vec3::ZERO, Vec3::ONE];
        assert_eq!(
            Channel::translation(0, Interpolation::Linear, vec![], &[]),
            Err(ClipError::EmptyChannel(0))
        );
        assert!(matches!(
            Channel::translation(0, Interpolation::Linear, vec![0.0], &v),
            Err(ClipError::ValueCount {
                got: 6,
                expected: 3,
                ..
            })
        ));
        assert!(matches!(
            Channel::translation(0, Interpolation::CubicSpline, vec![0.0, 1.0], &v),
            Err(ClipError::ValueCount { .. })
        ));
        for times in [vec![1.0, 0.5], vec![0.0, f32::NAN], vec![-1.0, 0.0]] {
            assert_eq!(
                Channel::translation(4, Interpolation::Linear, times, &v),
                Err(ClipError::InvalidTimes(4))
            );
        }
        assert_eq!(
            Channel::translation(
                2,
                Interpolation::Linear,
                vec![0.0, 1.0],
                &[Vec3::ZERO, Vec3::NAN]
            ),
            Err(ClipError::InvalidValues(2))
        );
        assert_eq!(
            Channel::rotation(
                2,
                Interpolation::Linear,
                vec![0.0],
                &[Quat::from_xyzw(0.0, 0.0, 0.0, 0.0)]
            ),
            Err(ClipError::InvalidValues(2))
        );
        assert!(matches!(
            Channel::weights(0, Interpolation::Linear, vec![0.0], 0, vec![]),
            Err(ClipError::MorphTargetCount { count: 0, .. })
        ));
        assert!(matches!(
            Channel::new(
                0,
                Property::Rotation,
                Interpolation::Linear,
                vec![0.0],
                vec![0.0; 3],
                3
            ),
            Err(ClipError::MorphTargetCount { .. })
        ));
        // Duplicate times are tolerated (a jump), never a division by zero.
        let c = Channel::translation(
            0,
            Interpolation::Linear,
            vec![0.0, 1.0, 1.0, 2.0],
            &[Vec3::ZERO, Vec3::ONE, Vec3::splat(5.0), Vec3::splat(6.0)],
        )
        .unwrap();
        assert!(c.sample_vec3(1.0).is_finite());
        assert!(c.sample_vec3(1.5).abs_diff_eq(Vec3::splat(5.5), 1e-5));
    }

    #[test]
    fn clips_validate_channels() {
        let ch = lin_translation;
        assert_eq!(
            Clip::new("empty", vec![], 4),
            Err(ClipError::NoChannels("empty".into()))
        );
        assert!(matches!(
            Clip::new("missing", vec![ch()], 0),
            Err(ClipError::MissingNode {
                node: 0,
                node_count: 0,
                ..
            })
        ));
        assert!(matches!(
            Clip::new("dup", vec![ch(), ch()], 1),
            Err(ClipError::DuplicateChannel { .. })
        ));
        // Single-key pose clips are valid, with zero duration.
        let zero = Channel::translation(0, Interpolation::Linear, vec![0.0], &[Vec3::ONE]).unwrap();
        let pose = Clip::new("pose", vec![zero], 1).unwrap();
        assert_eq!(pose.duration(), 0.0);
        assert_eq!(pose.channels()[0].sample_vec3(3.0), Vec3::ONE);
        assert_eq!(pose.wrap_time(5.0, true), 0.0);
        let clip = Clip::new("ok", vec![ch()], 1).unwrap();
        assert_eq!(clip.duration(), 3.0);
        assert_eq!(clip.targets(), vec![0]);
        assert!(clip.channel(0, Property::Translation).is_some());
        assert!(clip.channel(0, Property::Rotation).is_none());
        // Errors render readable messages.
        assert!(
            ClipError::NoChannels("x".into())
                .to_string()
                .contains("no channels")
        );
    }

    #[test]
    fn loop_wrap_at_exactly_the_length() {
        assert_eq!(wrap_time(3.0, 3.0, true), 0.0);
        assert_eq!(wrap_time(3.0, 3.0, false), 3.0);
        assert!(close(wrap_time(7.5, 3.0, true), 1.5));
        assert!(close(wrap_time(-0.5, 3.0, true), 2.5));
        assert!(wrap_time(-1e-9, 3.0, true) < 3.0);
        assert_eq!(wrap_time(-1.0, 3.0, false), 0.0);
        assert_eq!(wrap_time(f32::INFINITY, 3.0, true), 0.0);
        assert_eq!(wrap_time(1.0, 0.0, true), 0.0);
        let clip = Clip::new("loop", vec![lin_translation()], 1).unwrap();
        // Sampling the wrapped end of a loop gives the first key.
        let t = clip.wrap_time(clip.duration(), true);
        assert_eq!(clip.channels()[0].sample_vec3(t), Vec3::ZERO);
    }

    #[test]
    fn channels_keyed_at_the_same_times_share_a_timeline() {
        let times = vec![0.0, 0.5, 1.0];
        let t = |node| {
            Channel::translation(node, Interpolation::Linear, times.clone(), &[Vec3::ONE; 3])
                .unwrap()
        };
        let r =
            Channel::rotation(1, Interpolation::Step, times.clone(), &[Quat::IDENTITY; 3]).unwrap();
        let other = Channel::scale(
            2,
            Interpolation::Linear,
            vec![0.0, 2.0],
            &[Vec3::ONE, Vec3::ONE],
        )
        .unwrap();
        let clip = Clip::new("c", vec![t(0), r, other, t(2)], 3).unwrap();
        assert_eq!(clip.timeline_count(), 2);
        let timelines: Vec<usize> = (0..4).map(|i| clip.timeline_of(i)).collect();
        assert_eq!(timelines, [0, 0, 1, 0]);
        let mut keys = Vec::new();
        clip.keys_at(0.75, &mut keys);
        assert_eq!(
            keys,
            [
                clip.channels()[0].key_at(0.75),
                clip.channels()[2].key_at(0.75)
            ]
        );
        // Out of range: the first timeline, never a panic.
        assert_eq!(clip.timeline_of(99), 0);
    }

    /// The shared keyframe search and the typed samplers give exactly the bits of the
    /// width-generic [`Channel::sample_into`], for every interpolation and property.
    #[test]
    fn typed_sampling_matches_sample_into_bit_for_bit() {
        let times = vec![0.0, 0.3, 0.3, 0.7, 1.6];
        let n = times.len();
        let vecs = |per_key: usize| -> Vec<Vec3> {
            (0..n * per_key)
                .map(|i| Vec3::new(i as f32 * 0.37, -(i as f32).sin(), 2.0 - i as f32 * 0.11))
                .collect()
        };
        let quats = |per_key: usize| -> Vec<Quat> {
            (0..n * per_key)
                .map(|i| {
                    Quat::from_euler(
                        glam::EulerRot::YXZ,
                        i as f32 * 0.9,
                        (i as f32 * 0.4).cos(),
                        -0.3 * i as f32,
                    )
                })
                .collect()
        };
        let modes = [
            Interpolation::Step,
            Interpolation::Linear,
            Interpolation::CubicSpline,
        ];
        let samples: Vec<f32> = (-4..=40)
            .map(|i| i as f32 * 0.047)
            .chain([0.3, 0.7, 1.6, f32::NAN, f32::INFINITY])
            .collect();
        for mode in modes {
            let per_key = mode.elements_per_key();
            let channels = [
                Channel::translation(0, mode, times.clone(), &vecs(per_key)).unwrap(),
                Channel::scale(0, mode, times.clone(), &vecs(per_key)).unwrap(),
                Channel::rotation(0, mode, times.clone(), &quats(per_key)).unwrap(),
            ];
            for c in &channels {
                for &t in &samples {
                    let mut expected = [0.0, 0.0, 0.0, 1.0];
                    c.sample_into(t, &mut expected[..c.width()]);
                    let key = c.key_at(t);
                    let mut generic = [0.0, 0.0, 0.0, 1.0];
                    c.sample_key_into(key, &mut generic[..c.width()]);
                    assert_eq!(generic.map(f32::to_bits), expected.map(f32::to_bits));
                    let typed = if c.property() == Property::Rotation {
                        c.quat_at(key).to_array()
                    } else {
                        c.vec3_at(key).extend(1.0).to_array()
                    };
                    assert_eq!(
                        typed.map(f32::to_bits),
                        expected.map(f32::to_bits),
                        "{mode:?} {:?} at {t}",
                        c.property()
                    );
                }
            }
        }
    }
}
