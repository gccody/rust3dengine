//! Frame timing and fixed-timestep accumulation.
//!
//! Gameplay time ([`Time::delta`], [`Time::elapsed`]) is scaled by
//! [`Time::time_scale`] so a game can slow down or pause the world by
//! setting the scale to 0. Pause menus, UI animations and "real time" timers
//! must keep running while the world is paused, so the unscaled clock
//! ([`Time::unscaled_delta`], [`Time::unscaled_elapsed`]) advances with the
//! same hitch clamping but ignores the scale.

/// Largest [`Time::time_scale`]: faster-than-real-time play is useful for testing, but a
/// huge scale would turn one frame into minutes of simulation for every system.
pub const MAX_TIME_SCALE: f64 = 100.0;

/// Timing information for the current frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Time {
    /// Scaled seconds since the previous frame (clamped, see [`Time::advance`]).
    pub delta: f64,
    /// Scaled seconds since play started.
    pub elapsed: f64,
    /// Real seconds since the previous frame, ignoring [`Time::time_scale`]
    /// (still clamped to [`Time::max_delta`]).
    pub unscaled_delta: f64,
    /// Real seconds since play started (sum of [`Time::unscaled_delta`]).
    pub unscaled_elapsed: f64,
    /// Frames since play started.
    pub frame: u64,
    /// Fixed simulation step in seconds.
    pub fixed_delta: f64,
    /// Multiplier applied to real time (0 pauses gameplay; at most [`MAX_TIME_SCALE`]).
    pub time_scale: f64,
    /// Largest real delta accepted per frame; longer hitches are clamped to
    /// avoid huge simulation jumps after a breakpoint or window drag.
    pub max_delta: f64,
    /// Fraction (0..1) of a fixed step that has elapsed but is not simulated
    /// yet, set by the game loop each frame. Rendered frames fall between
    /// physics steps; offsetting by `velocity * fixed_alpha * fixed_delta`
    /// removes the judder of a camera riding a physics body on displays
    /// faster than the physics rate.
    pub fixed_alpha: f64,
}

impl Default for Time {
    fn default() -> Self {
        Self {
            delta: 0.0,
            elapsed: 0.0,
            unscaled_delta: 0.0,
            unscaled_elapsed: 0.0,
            frame: 0,
            fixed_delta: 1.0 / 60.0,
            time_scale: 1.0,
            max_delta: 0.25,
            fixed_alpha: 0.0,
        }
    }
}

impl Time {
    /// Advances by `real_delta` seconds of wall-clock time.
    pub fn advance(&mut self, real_delta: f64) {
        let real = if real_delta.is_finite() {
            real_delta.clamp(0.0, self.max_delta)
        } else {
            0.0
        };
        self.unscaled_delta = real;
        self.unscaled_elapsed += real;
        let scale = if self.time_scale.is_finite() {
            self.time_scale.clamp(0.0, MAX_TIME_SCALE)
        } else {
            0.0
        };
        self.delta = real * scale;
        self.elapsed += self.delta;
        self.frame += 1;
    }
}

/// Converts variable frame deltas into a whole number of fixed steps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FixedStepper {
    step: f64,
    accumulator: f64,
    max_steps: u32,
}

impl FixedStepper {
    /// A stepper with step `step` seconds performing at most `max_steps` per
    /// frame (excess time is dropped to avoid a "spiral of death").
    pub fn new(step: f64, max_steps: u32) -> Self {
        let step = if step.is_finite() && step > 0.0 {
            step
        } else {
            1.0 / 60.0
        };
        Self {
            step,
            accumulator: 0.0,
            max_steps: max_steps.max(1),
        }
    }

    /// The step length in seconds.
    pub fn step(&self) -> f64 {
        self.step
    }

    /// Adds `delta` seconds and returns how many fixed steps to run now.
    pub fn advance(&mut self, delta: f64) -> u32 {
        if delta.is_finite() && delta > 0.0 {
            self.accumulator += delta;
        }
        let mut steps = 0;
        while self.accumulator >= self.step && steps < self.max_steps {
            self.accumulator -= self.step;
            steps += 1;
        }
        if steps == self.max_steps && self.accumulator >= self.step {
            self.accumulator %= self.step;
        }
        steps
    }

    /// Fraction of a step left in the accumulator (for interpolation).
    pub fn alpha(&self) -> f64 {
        self.accumulator / self.step
    }

    /// Clears accumulated time.
    pub fn reset(&mut self) {
        self.accumulator = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_advances_and_clamps() {
        let mut t = Time::default();
        t.advance(0.016);
        assert_eq!(t.frame, 1);
        assert!((t.delta - 0.016).abs() < 1e-12);
        t.advance(10.0);
        assert_eq!(t.delta, 0.25);
        t.advance(f64::NAN);
        assert_eq!(t.delta, 0.0);
        t.advance(-1.0);
        assert_eq!(t.delta, 0.0);
        assert!((t.elapsed - 0.266).abs() < 1e-9);
    }

    #[test]
    fn time_scale_pauses() {
        let mut t = Time {
            time_scale: 0.0,
            ..Time::default()
        };
        t.advance(0.1);
        assert_eq!(t.delta, 0.0);
        assert_eq!(t.elapsed, 0.0);
        assert!((t.unscaled_delta - 0.1).abs() < 1e-12, "real time runs on");
        t.time_scale = 2.0;
        t.advance(0.1);
        assert!((t.delta - 0.2).abs() < 1e-12);
        assert!((t.unscaled_delta - 0.1).abs() < 1e-12);
        assert!((t.unscaled_elapsed - 0.2).abs() < 1e-12);
        t.advance(f64::NAN);
        assert_eq!(t.unscaled_delta, 0.0);
        t.advance(100.0);
        assert_eq!(t.unscaled_delta, t.max_delta, "hitches are clamped too");
        // A scale set past the bound (Rust code can write the field) is capped.
        t.time_scale = 1e9;
        t.advance(0.1);
        assert!((t.delta - 0.1 * MAX_TIME_SCALE).abs() < 1e-9);
        t.time_scale = f64::NAN;
        t.advance(0.1);
        assert_eq!(t.delta, 0.0);
    }

    #[test]
    fn stepper_accumulates() {
        let mut s = FixedStepper::new(0.01, 10);
        assert_eq!(s.advance(0.005), 0);
        assert_eq!(s.advance(0.005), 1);
        assert_eq!(s.advance(0.035), 3);
        assert!((s.alpha() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn stepper_limits_steps() {
        let mut s = FixedStepper::new(0.01, 4);
        assert_eq!(s.advance(1.0), 4);
        assert!(s.alpha() < 1.0);
        assert_eq!(s.advance(0.0), 0);
    }

    #[test]
    fn stepper_rejects_bad_input() {
        let mut s = FixedStepper::new(0.0, 0);
        assert!(s.step() > 0.0);
        assert_eq!(s.advance(f64::INFINITY), 0);
        assert_eq!(s.advance(-5.0), 0);
        s.reset();
        assert_eq!(s.alpha(), 0.0);
    }
}
