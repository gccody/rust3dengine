//! 3D audio math: distance attenuation, directional cones and doppler.
//!
//! kira pans spatial tracks between the listener's ears but only offers one
//! attenuation curve and no doppler or directivity. Ember computes all three
//! itself, once per frame per voice, and feeds the result to kira as the
//! spatial track's volume and the sound's playback rate. Keeping the math in
//! pure functions makes it unit-testable and lets headless state reports
//! (`audio.state`) show exactly the gain a voice is heard with.

use glam::Vec3;
use serde::Serialize;

/// Speed of sound in air (m/s) used for doppler.
pub const SPEED_OF_SOUND: f32 = 343.0;

/// Positions that move faster than this between two frames are treated as
/// teleports (velocity reset) instead of producing a doppler blip.
pub const TELEPORT_SPEED: f32 = SPEED_OF_SOUND;

/// Smallest and largest doppler pitch ratio applied.
pub const DOPPLER_RATIO_RANGE: (f32, f32) = (0.25, 4.0);

/// Distance attenuation model (see [`Attenuation::gain`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rolloff {
    /// Linear in decibels: `-60 dB × f × (d - min) / (max - min)`, i.e.
    /// `10^(-3 f r)`. The curve kira applies by default and every Ember game
    /// was tuned with (default).
    #[default]
    LinearDb,
    /// `1 - f * (d - min) / (max - min)`.
    Linear,
    /// `min / (min + f * (d - min))`.
    Inverse,
    /// `(d / min) ^ -f`.
    Exponential,
}

impl Rolloff {
    /// The snake_case name.
    pub fn name(self) -> &'static str {
        match self {
            Self::LinearDb => "linear_db",
            Self::Linear => "linear",
            Self::Inverse => "inverse",
            Self::Exponential => "exponential",
        }
    }

    /// Parses a model name (case-insensitive).
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::LinearDb,
            Self::Linear,
            Self::Inverse,
            Self::Exponential,
        ]
        .into_iter()
        .find(|m| m.name().eq_ignore_ascii_case(name))
    }
}

/// How a spatial voice gets quieter with distance.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Attenuation {
    /// Curve shape.
    pub rolloff: Rolloff,
    /// Steepness of the curve (1 = nominal, 0 = no attenuation inside the
    /// range).
    pub factor: f32,
    /// Full volume at or inside this distance.
    pub min_distance: f32,
    /// Silent at or beyond this distance.
    pub max_distance: f32,
}

impl Default for Attenuation {
    fn default() -> Self {
        Self {
            rolloff: Rolloff::LinearDb,
            factor: 1.0,
            min_distance: 1.0,
            max_distance: 50.0,
        }
    }
}

impl Attenuation {
    /// Replaces non-finite or inconsistent values with usable ones:
    /// `min_distance >= 0.01`, `max_distance > min_distance`, `0 <= factor <= 10`.
    pub fn sanitized(self) -> Self {
        let min = if self.min_distance.is_finite() {
            self.min_distance.clamp(0.01, 1.0e6)
        } else {
            1.0
        };
        let max = if self.max_distance.is_finite() && self.max_distance > min {
            self.max_distance.min(1.0e7)
        } else {
            (min * 50.0).max(min + 0.01)
        };
        let factor = if self.factor.is_finite() {
            self.factor.clamp(0.0, 10.0)
        } else {
            1.0
        };
        Self {
            rolloff: self.rolloff,
            factor,
            min_distance: min,
            max_distance: max,
        }
    }

    /// Linear gain (0..=1) at `distance` from the listener.
    ///
    /// The model is evaluated on the distance clamped to the range. Except
    /// for [`Rolloff::LinearDb`] (which reaches -60 dB, silence, at
    /// `max_distance` by itself) the gain additionally fades linearly to zero
    /// over the last 10 % of the range, so every model is silent at
    /// `max_distance`.
    pub fn gain(&self, distance: f32) -> f32 {
        let a = self.sanitized();
        if distance.is_nan() {
            return 0.0;
        }
        let (min, max, f) = (a.min_distance, a.max_distance, a.factor);
        if distance <= min {
            return 1.0;
        }
        if distance >= max {
            return 0.0;
        }
        let base = match a.rolloff {
            Rolloff::LinearDb => {
                let r = (f * (distance - min) / (max - min)).min(1.0);
                // Exactly kira's default: interpolate -60..0 dB, -60 = silence.
                let db = -60.0 * r;
                return if db <= -60.0 {
                    0.0
                } else {
                    10f32.powf(db / 20.0).clamp(0.0, 1.0)
                };
            }
            Rolloff::Linear => 1.0 - f * (distance - min) / (max - min),
            Rolloff::Inverse => min / (min + f * (distance - min)),
            Rolloff::Exponential => (distance / min).powf(-f),
        };
        let fade_start = max - 0.1 * (max - min);
        let window = if distance > fade_start {
            (max - distance) / (max - fade_start)
        } else {
            1.0
        };
        (base * window).clamp(0.0, 1.0)
    }
}

/// A directional emitter: full volume inside the inner cone, `outer_volume`
/// outside the outer cone, blended in between. Angles are full cone angles
/// in degrees around the emitter's facing direction.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Cone {
    /// Full-volume cone angle (degrees, 0..=360).
    pub inner_angle: f32,
    /// Cone angle beyond which `outer_volume` applies (degrees, >= inner).
    pub outer_angle: f32,
    /// Linear volume behind the outer cone (0..=1).
    pub outer_volume: f32,
}

impl Default for Cone {
    /// An omnidirectional emitter.
    fn default() -> Self {
        Self {
            inner_angle: 360.0,
            outer_angle: 360.0,
            outer_volume: 0.0,
        }
    }
}

impl Cone {
    /// Replaces non-finite values and orders the angles.
    pub fn sanitized(self) -> Self {
        let angle = |a: f32, fallback: f32| {
            if a.is_finite() {
                a.clamp(0.0, 360.0)
            } else {
                fallback
            }
        };
        let inner = angle(self.inner_angle, 360.0);
        let outer = angle(self.outer_angle, 360.0).max(inner);
        let outer_volume = if self.outer_volume.is_finite() {
            self.outer_volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            inner_angle: inner,
            outer_angle: outer,
            outer_volume,
        }
    }

    /// `true` when the cone does not affect the volume.
    pub fn is_omni(&self) -> bool {
        let c = self.sanitized();
        c.inner_angle >= 360.0
    }

    /// Linear gain for a listener in direction `to_listener` from an emitter
    /// facing `forward` (neither needs to be normalized).
    pub fn gain(&self, forward: Vec3, to_listener: Vec3) -> f32 {
        let c = self.sanitized();
        if c.inner_angle >= 360.0 {
            return 1.0;
        }
        let (Some(f), Some(d)) = (forward.try_normalize(), to_listener.try_normalize()) else {
            return 1.0;
        };
        let angle = f.dot(d).clamp(-1.0, 1.0).acos().to_degrees();
        let half_inner = c.inner_angle * 0.5;
        let half_outer = c.outer_angle * 0.5;
        if angle <= half_inner {
            1.0
        } else if angle >= half_outer {
            c.outer_volume
        } else {
            let t = (angle - half_inner) / (half_outer - half_inner);
            1.0 + (c.outer_volume - 1.0) * t
        }
    }
}

/// Doppler pitch ratio heard by a listener (1 = unchanged, > 1 when source
/// and listener approach each other). `factor` scales the effect (0 = off,
/// 1 = physical). Relative speeds are limited to 90 % of the speed of sound
/// and the ratio to [`DOPPLER_RATIO_RANGE`].
pub fn doppler_ratio(
    source_position: Vec3,
    source_velocity: Vec3,
    listener_position: Vec3,
    listener_velocity: Vec3,
    factor: f32,
) -> f32 {
    if !(factor.is_finite() && factor > 0.0) {
        return 1.0;
    }
    let Some(dir) = (listener_position - source_position).try_normalize() else {
        return 1.0;
    };
    let limit = SPEED_OF_SOUND * 0.9;
    // Positive when moving towards the other party.
    let toward_source = (-listener_velocity.dot(dir) * factor).clamp(-limit, limit);
    let toward_listener = (source_velocity.dot(dir) * factor).clamp(-limit, limit);
    if !(toward_source.is_finite() && toward_listener.is_finite()) {
        return 1.0;
    }
    let ratio = (SPEED_OF_SOUND + toward_source) / (SPEED_OF_SOUND - toward_listener);
    ratio.clamp(DOPPLER_RATIO_RANGE.0, DOPPLER_RATIO_RANGE.1)
}

/// Estimates a velocity from successive positions (for doppler on emitters
/// and listeners moved by transforms rather than physics).
///
/// Positions are often updated less often than frames are rendered (by
/// fixed physics steps, or every other frame). The tracker therefore
/// measures displacement over the time since the position last *changed*
/// and smooths with a time-weighted exponential filter, which converges to
/// the true average speed instead of saw-toothing between frames that saw a
/// step and frames that did not.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct VelocityTracker {
    previous: Option<Vec3>,
    velocity: Vec3,
    /// Real time since the position last changed.
    since_change: f32,
}

impl VelocityTracker {
    /// Smoothing time constant (seconds).
    const SMOOTHING: f32 = 0.1;
    /// A position that has not changed for this long is at rest.
    const REST_AFTER: f32 = 0.25;

    /// Records the position after `dt` seconds. Frames with `dt == 0`
    /// (paused) change nothing; jumps faster than [`TELEPORT_SPEED`] reset
    /// the estimate to zero.
    pub(crate) fn update(&mut self, position: Vec3, dt: f32) {
        if !position.is_finite() || !dt.is_finite() {
            return;
        }
        let Some(prev) = self.previous else {
            self.previous = Some(position);
            self.velocity = Vec3::ZERO;
            self.since_change = 0.0;
            return;
        };
        if dt <= 0.0 {
            return;
        }
        self.since_change += dt;
        if position == prev {
            if self.since_change > Self::REST_AFTER {
                self.velocity = Vec3::ZERO;
            }
            return;
        }
        let elapsed = self.since_change;
        self.previous = Some(position);
        self.since_change = 0.0;
        let raw = (position - prev) / elapsed;
        if !raw.is_finite() || raw.length() > TELEPORT_SPEED {
            self.velocity = Vec3::ZERO;
        } else {
            let alpha = 1.0 - (-elapsed / Self::SMOOTHING).exp();
            self.velocity = self.velocity.lerp(raw, alpha);
        }
    }

    /// Current velocity estimate.
    pub(crate) fn velocity(&self) -> Vec3 {
        self.velocity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn att(rolloff: Rolloff) -> Attenuation {
        Attenuation {
            rolloff,
            factor: 1.0,
            min_distance: 2.0,
            max_distance: 102.0,
        }
    }

    #[test]
    fn linear_db_is_krias_default_curve() {
        // The old engine: kira's spatial track with min 1, Easing::Linear,
        // interpolating -60..0 dB.
        let a = Attenuation {
            max_distance: 50.0,
            ..Attenuation::default()
        };
        assert_eq!(a.rolloff, Rolloff::LinearDb, "the default");
        for d in [1.0f32, 2.0, 5.0, 10.0, 25.0, 40.0, 49.0, 50.0, 80.0] {
            let rel = ((d.clamp(1.0, 50.0) - 1.0) / 49.0) as f64;
            let db = -60.0 + 60.0 * (1.0 - rel);
            let old = if db <= -60.0 {
                0.0
            } else {
                10f64.powf(db / 20.0)
            };
            assert!((f64::from(a.gain(d)) - old).abs() < 1e-5, "d={d}");
        }
        assert!((a.gain(10.0) - 0.2811).abs() < 1e-3, "-11 dB at 10 m");
        assert_eq!(Rolloff::from_name("linear_db"), Some(Rolloff::LinearDb));
    }

    #[test]
    fn models_are_full_inside_min_and_silent_at_max() {
        for r in [
            Rolloff::LinearDb,
            Rolloff::Linear,
            Rolloff::Inverse,
            Rolloff::Exponential,
        ] {
            let a = att(r);
            assert_eq!(a.gain(0.0), 1.0);
            assert_eq!(a.gain(2.0), 1.0);
            assert_eq!(a.gain(102.0), 0.0);
            assert_eq!(a.gain(1000.0), 0.0);
            assert_eq!(a.gain(f32::NAN), 0.0);
            // Monotonically decreasing.
            let mut last = 1.0;
            for i in 0..200 {
                let g = a.gain(2.0 + i as f32 * 0.5);
                assert!(g <= last + 1e-6, "{r:?} at {i}");
                last = g;
            }
        }
    }

    #[test]
    fn model_shapes() {
        // Halfway through the (un-windowed part of the) range.
        assert!((att(Rolloff::Linear).gain(52.0) - 0.5).abs() < 1e-5);
        // min / (min + (d - min)) = 2 / 12
        assert!((att(Rolloff::Inverse).gain(12.0) - 2.0 / 12.0).abs() < 1e-5);
        let mut e = att(Rolloff::Exponential);
        e.factor = 2.0;
        assert!((e.gain(4.0) - 0.25).abs() < 1e-5, "inverse square");
        // The window: just before max the gain approaches zero.
        let g = att(Rolloff::Linear).gain(101.0);
        assert!(g < 0.01, "{g}");
        let mut flat = att(Rolloff::Inverse);
        flat.factor = 0.0;
        assert_eq!(flat.gain(50.0), 1.0, "factor 0 disables the curve");
    }

    #[test]
    fn attenuation_sanitizes_garbage() {
        let a = Attenuation {
            rolloff: Rolloff::Linear,
            factor: f32::NAN,
            min_distance: -5.0,
            max_distance: f32::INFINITY,
        }
        .sanitized();
        assert_eq!(a.min_distance, 0.01);
        assert!(a.max_distance > a.min_distance);
        assert_eq!(a.factor, 1.0);
        let swapped = Attenuation {
            min_distance: 10.0,
            max_distance: 5.0,
            ..Attenuation::default()
        }
        .sanitized();
        assert!(swapped.max_distance > 10.0);
        assert_eq!(Rolloff::from_name("Inverse"), Some(Rolloff::Inverse));
        assert_eq!(Rolloff::from_name("log"), None);
    }

    #[test]
    fn cone_directivity() {
        let cone = Cone {
            inner_angle: 90.0,
            outer_angle: 180.0,
            outer_volume: 0.2,
        };
        let fwd = Vec3::NEG_Z;
        assert_eq!(cone.gain(fwd, Vec3::NEG_Z), 1.0, "in front");
        assert_eq!(cone.gain(fwd, Vec3::Z), 0.2, "behind");
        // 67.5 degrees: halfway between 45 and 90.
        let dir = Vec3::new(67.5f32.to_radians().sin(), 0.0, -67.5f32.to_radians().cos());
        assert!((cone.gain(fwd, dir) - 0.6).abs() < 1e-4);
        assert_eq!(Cone::default().gain(fwd, Vec3::Z), 1.0, "omni");
        assert!(Cone::default().is_omni());
        assert_eq!(cone.gain(Vec3::ZERO, Vec3::Z), 1.0, "degenerate facing");
        let bad = Cone {
            inner_angle: f32::NAN,
            outer_angle: -4.0,
            outer_volume: 7.0,
        }
        .sanitized();
        assert_eq!(bad.inner_angle, 360.0);
        assert_eq!(bad.outer_angle, 360.0);
        assert_eq!(bad.outer_volume, 1.0);
    }

    #[test]
    fn doppler_raises_pitch_when_approaching() {
        let l = Vec3::ZERO;
        let s = Vec3::new(0.0, 0.0, -20.0);
        let toward = Vec3::new(0.0, 0.0, 30.0);
        let r = doppler_ratio(s, toward, l, Vec3::ZERO, 1.0);
        assert!(
            (r - SPEED_OF_SOUND / (SPEED_OF_SOUND - 30.0)).abs() < 1e-4,
            "{r}"
        );
        let away = doppler_ratio(s, -toward, l, Vec3::ZERO, 1.0);
        assert!(away < 1.0);
        // Listener moving towards a static source.
        let lr = doppler_ratio(s, Vec3::ZERO, l, Vec3::new(0.0, 0.0, -30.0), 1.0);
        assert!((lr - (SPEED_OF_SOUND + 30.0) / SPEED_OF_SOUND).abs() < 1e-4);
        // Off, degenerate and supersonic inputs.
        assert_eq!(doppler_ratio(s, toward, l, Vec3::ZERO, 0.0), 1.0);
        assert_eq!(doppler_ratio(l, toward, l, Vec3::ZERO, 1.0), 1.0);
        assert_eq!(doppler_ratio(s, toward, l, Vec3::ZERO, f32::NAN), 1.0);
        let fast = doppler_ratio(s, Vec3::new(0.0, 0.0, 1.0e6), l, Vec3::ZERO, 1.0);
        assert!(fast <= DOPPLER_RATIO_RANGE.1 && fast.is_finite());
        // Sideways motion causes no shift.
        let side = doppler_ratio(s, Vec3::X * 30.0, l, Vec3::ZERO, 1.0);
        assert!((side - 1.0).abs() < 1e-5);
    }

    #[test]
    fn velocity_tracker_follows_motion_and_ignores_teleports() {
        let mut t = VelocityTracker::default();
        t.update(Vec3::ZERO, 0.1);
        assert_eq!(t.velocity(), Vec3::ZERO);
        let mut x = 0.0;
        for _ in 0..60 {
            x += 10.0 / 60.0;
            t.update(Vec3::new(x, 0.0, 0.0), 1.0 / 60.0);
        }
        assert!((t.velocity().x - 10.0).abs() < 0.1, "{:?}", t.velocity());
        t.update(Vec3::new(x, 0.0, 0.0), 0.0);
        assert!((t.velocity().x - 10.0).abs() < 0.1, "paused frames keep it");
        t.update(Vec3::new(x + 500.0, 0.0, 0.0), 1.0 / 60.0);
        assert_eq!(t.velocity(), Vec3::ZERO, "teleport");
        t.update(Vec3::new(f32::NAN, 0.0, 0.0), 1.0 / 60.0);
        assert_eq!(t.velocity(), Vec3::ZERO);
        for _ in 0..30 {
            t.update(Vec3::new(x + 500.0, 0.0, 0.0), 1.0 / 60.0);
        }
        assert_eq!(t.velocity(), Vec3::ZERO, "at rest");
    }

    #[test]
    fn velocity_is_stable_when_positions_change_on_fixed_steps() {
        // 144 Hz frames sampling a body moved by 60 Hz physics steps.
        let mut t = VelocityTracker::default();
        let speed = 40.0;
        let (mut sim_time, mut accumulator, mut x) = (0.0f64, 0.0f64, 0.0f32);
        let mut worst = 0.0f32;
        for frame in 0..1440 {
            sim_time += 1.0 / 144.0;
            accumulator += 1.0 / 144.0;
            while accumulator >= 1.0 / 60.0 {
                accumulator -= 1.0 / 60.0;
                x += speed / 60.0;
            }
            t.update(Vec3::new(x, 0.0, 0.0), 1.0 / 144.0);
            if frame > 144 {
                worst = worst.max((t.velocity().x - speed).abs() / speed);
            }
        }
        assert!(sim_time > 9.9);
        assert!(worst < 0.06, "worst relative error {worst}");
    }
}
