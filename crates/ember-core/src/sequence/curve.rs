//! Keyframed curves: the animated values of a sequence's tracks.
//!
//! A curve is a list of keys sorted by time. Between two keys the value follows the
//! interpolation of the left key: held (constant), straight (linear), eased in and out
//! (a smoothstep with flat ends) or a cubic Bézier through the keys' tangent handles, like
//! the curve editors of Unreal's Sequencer and Unity's Animation window. Before the first
//! key and after the last the curve holds the end values.
//!
//! Evaluation is pure and deterministic (no state, no randomness, a fixed number of
//! iterations to invert a Bézier's time axis), so a sequence plays the same on every run,
//! machine and frame rate, and the editor's scrubbing shows exactly what the game plays.

use glam::Vec2;
use serde::{Deserialize, Serialize};

/// How a key's value travels to the next key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Interp {
    /// Holds the key's value until the next key (a step).
    Constant,
    /// Straight line to the next key.
    Linear,
    /// Slow out of this key, slow into the next (smoothstep).
    #[default]
    Ease,
    /// Cubic Bézier through this key's out handle and the next key's in handle.
    Bezier,
}

impl Interp {
    /// Every mode with its label.
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::Constant, "Constant"),
        (Self::Linear, "Linear"),
        (Self::Ease, "Ease"),
        (Self::Bezier, "Bézier"),
    ];

    /// The label.
    #[must_use]
    pub fn label(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(m, _)| *m == self)
            .map_or("", |(_, l)| l)
    }
}

/// One key of a curve.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Key {
    /// Time in seconds from the start of the sequence.
    pub time: f32,
    /// The value at that time.
    pub value: f32,
    /// How the value moves to the next key.
    pub interp: Interp,
    /// Bézier handle into this key, relative to it (time ≤ 0, value offset).
    pub in_tangent: Vec2,
    /// Bézier handle out of this key, relative to it (time ≥ 0, value offset).
    pub out_tangent: Vec2,
}

impl Default for Key {
    fn default() -> Self {
        Self {
            time: 0.0,
            value: 0.0,
            interp: Interp::Ease,
            in_tangent: Vec2::new(-0.1, 0.0),
            out_tangent: Vec2::new(0.1, 0.0),
        }
    }
}

impl Key {
    /// A key at `time` with `value` and interpolation `interp` (flat handles).
    #[must_use]
    pub fn new(time: f32, value: f32, interp: Interp) -> Self {
        Self {
            time,
            value,
            interp,
            ..Self::default()
        }
    }
}

/// Keys closer than this (seconds) are the same key: adding a key there replaces it.
pub const KEY_EPSILON: f32 = 1.0e-4;

/// A keyframed value over time. An empty curve has no value (the property it animates is
/// left alone).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Curve {
    /// The keys, sorted by time (no two closer than [`KEY_EPSILON`]).
    pub keys: Vec<Key>,
}

impl Curve {
    /// Whether the curve has no keys.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The value at `time`, `None` for an empty curve.
    #[must_use]
    pub fn sample(&self, time: f32) -> Option<f32> {
        let first = self.keys.first()?;
        if self.keys.len() == 1 || time <= first.time {
            return Some(first.value);
        }
        let last = self.keys[self.keys.len() - 1];
        if time >= last.time {
            return Some(last.value);
        }
        // The segment [a, b] containing `time` (keys are sorted).
        let i = self.keys.partition_point(|k| k.time <= time).max(1) - 1;
        let a = self.keys[i];
        let b = self.keys[(i + 1).min(self.keys.len() - 1)];
        Some(segment(&a, &b, time))
    }

    /// Adds a key at `time` (replacing one within [`KEY_EPSILON`], keeping its handles) and
    /// returns its index. New keys of a Bézier curve get smooth automatic handles.
    pub fn set_key(&mut self, time: f32, value: f32, interp: Interp) -> usize {
        if let Some(i) = self.key_at(time) {
            self.keys[i].value = value;
            return i;
        }
        let i = self.keys.partition_point(|k| k.time < time);
        self.keys.insert(i, Key::new(time, value, interp));
        if interp == Interp::Bezier {
            self.auto_tangents(i);
        }
        i
    }

    /// The index of the key within [`KEY_EPSILON`] of `time`.
    #[must_use]
    pub fn key_at(&self, time: f32) -> Option<usize> {
        self.keys
            .iter()
            .position(|k| (k.time - time).abs() < KEY_EPSILON)
    }

    /// Moves key `index` to `time` (keeping the keys sorted; a key already there is
    /// replaced) and returns its new index, `None` for a bad index.
    pub fn move_key(&mut self, index: usize, time: f32) -> Option<usize> {
        if index >= self.keys.len() || !time.is_finite() {
            return None;
        }
        let mut key = self.keys.remove(index);
        key.time = time;
        if let Some(j) = self.key_at(time) {
            self.keys.remove(j);
        }
        let i = self.keys.partition_point(|k| k.time < time);
        self.keys.insert(i, key);
        Some(i)
    }

    /// Smooth handles for key `i` (Catmull-Rom slope through its neighbours, a third of
    /// each neighbouring segment long), the default of Bézier keys.
    pub fn auto_tangents(&mut self, i: usize) {
        let Some(k) = self.keys.get(i).copied() else {
            return;
        };
        let prev = i.checked_sub(1).and_then(|j| self.keys.get(j)).copied();
        let next = self.keys.get(i + 1).copied();
        let slope = match (prev, next) {
            (Some(p), Some(n)) if n.time > p.time => (n.value - p.value) / (n.time - p.time),
            _ => 0.0,
        };
        let left = prev.map_or(0.1, |p| ((k.time - p.time) / 3.0).max(1.0e-3));
        let right = next.map_or(0.1, |n| ((n.time - k.time) / 3.0).max(1.0e-3));
        let key = &mut self.keys[i];
        key.in_tangent = Vec2::new(-left, -slope * left);
        key.out_tangent = Vec2::new(right, slope * right);
    }

    /// The time of the last key (0 for an empty curve).
    #[must_use]
    pub fn end(&self) -> f32 {
        self.keys.last().map_or(0.0, |k| k.time)
    }
}

/// The value between keys `a` and `b` at `t` (`a.time <= t <= b.time`).
fn segment(a: &Key, b: &Key, t: f32) -> f32 {
    let span = b.time - a.time;
    if span <= f32::EPSILON {
        return b.value;
    }
    let u = ((t - a.time) / span).clamp(0.0, 1.0);
    match a.interp {
        Interp::Constant => a.value,
        Interp::Linear => a.value + (b.value - a.value) * u,
        Interp::Ease => {
            let s = u * u * (3.0 - 2.0 * u);
            a.value + (b.value - a.value) * s
        }
        Interp::Bezier => bezier(a, b, t),
    }
}

/// The cubic Bézier of segment `a`→`b` at time `t`. The handles' times are clamped into
/// the segment so the curve stays a function of time; the curve parameter for `t` is found
/// by bisection (a fixed 32 steps: deterministic and exact to float precision).
fn bezier(a: &Key, b: &Key, t: f32) -> f32 {
    let span = b.time - a.time;
    let p0 = Vec2::new(a.time, a.value);
    let p3 = Vec2::new(b.time, b.value);
    let p1 = Vec2::new(
        a.time + a.out_tangent.x.clamp(0.0, span),
        a.value + a.out_tangent.y,
    );
    let p2 = Vec2::new(
        b.time + b.in_tangent.x.clamp(-span, 0.0),
        b.value + b.in_tangent.y,
    );
    let at = |s: f32| {
        let r = 1.0 - s;
        p0 * (r * r * r) + p1 * (3.0 * r * r * s) + p2 * (3.0 * r * s * s) + p3 * (s * s * s)
    };
    // x(s) is monotonic because the handles stay within the segment.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..32 {
        let mid = 0.5 * (lo + hi);
        if at(mid).x < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(0.5 * (lo + hi)).y
}
