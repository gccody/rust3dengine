//! Frame-rate limiting for window hosts.
//!
//! Without a limit the player renders as fast as it can: with vsync off
//! that is hundreds of frames per second of wasted power and heat, and with
//! the window minimized or hidden (presentation skipped, so vsync no longer
//! blocks) it becomes a busy loop. [`FramePacer`] decides how long to wait
//! between frames from the game's settings (`display.set_max_fps`,
//! `display.set_background_fps`) and the window's situation, and the host
//! sleeps until the next deadline (winit's `ControlFlow::WaitUntil`) instead
//! of polling. The policy is pure so it can be tested without a window.
//!
//! Whether the window is "presenting" is decided by [`PresentTracker`]: a
//! single skipped acquire is normal (the swapchain is outdated after every
//! resize and gets reconfigured, or one acquire times out) and must not
//! drop the game to [`IDLE_FPS`] for a frame — that is a visible ~100 ms
//! hitch after each resize. Only [`MISSES_BEFORE_IDLE`] misses in a row (or
//! the window being minimized or occluded, which the host knows directly)
//! slow it down.

use std::time::{Duration, Instant};

/// Frame rate while nothing can be shown (minimized, occluded, no GPU
/// device): the game keeps running, slowly.
pub const IDLE_FPS: u32 = 10;
/// Default frame rate while the window does not have focus.
pub const DEFAULT_BACKGROUND_FPS: u32 = 30;
/// Lowest frame cap scripts may set (other than 0 = unlimited).
pub const MIN_FPS: u32 = 10;
/// Highest frame cap scripts may set.
pub const MAX_FPS: u32 = 1000;

/// Validates a script-requested frame cap: 0 (no cap) or
/// [`MIN_FPS`]..=[`MAX_FPS`].
pub fn validate_fps(fps: i64) -> Result<u32, String> {
    if fps == 0 || (i64::from(MIN_FPS)..=i64::from(MAX_FPS)).contains(&fps) {
        // In u32 range after the check.
        Ok(fps as u32)
    } else {
        Err(format!(
            "frame rate must be 0 (unlimited) or {MIN_FPS}-{MAX_FPS}, got {fps}"
        ))
    }
}

/// Consecutive frames without a presented image after which the window
/// counts as not presenting.
pub const MISSES_BEFORE_IDLE: u32 = 3;

/// Counts consecutive presentation misses (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentTracker {
    misses: u32,
}

impl PresentTracker {
    /// Records one presentation attempt and returns whether the window
    /// still counts as presenting.
    pub fn record(&mut self, presented: bool) -> bool {
        self.misses = if presented {
            0
        } else {
            self.misses.saturating_add(1)
        };
        self.presenting()
    }

    /// Fewer than [`MISSES_BEFORE_IDLE`] misses in a row?
    pub fn presenting(&self) -> bool {
        self.misses < MISSES_BEFORE_IDLE
    }

    /// Forgets earlier misses (graphics were recreated).
    pub fn reset(&mut self) {
        self.misses = 0;
    }
}

/// What the window is doing this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSituation {
    /// Does the window have keyboard focus?
    pub focused: bool,
    /// Was the last frame actually presented (not minimized/occluded, a GPU
    /// device exists)?
    pub presenting: bool,
}

/// The frame-rate policy (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramePacer {
    /// Frame cap while focused and presenting (0 = none; vsync may still
    /// limit).
    pub max_fps: u32,
    /// Frame cap while unfocused (0 = same as focused).
    pub background_fps: u32,
}

impl Default for FramePacer {
    fn default() -> Self {
        Self {
            max_fps: 0,
            background_fps: DEFAULT_BACKGROUND_FPS,
        }
    }
}

impl FramePacer {
    /// The effective frame cap (0 = none).
    pub fn fps(&self, situation: WindowSituation) -> u32 {
        let cap = |a: u32, b: u32| match (a, b) {
            (0, x) | (x, 0) => x,
            (x, y) => x.min(y),
        };
        let mut fps = self.max_fps;
        if !situation.focused {
            fps = cap(fps, self.background_fps);
        }
        if !situation.presenting {
            fps = cap(fps, IDLE_FPS);
        }
        fps
    }

    /// The minimum time between two frame starts, if capped.
    pub fn interval(&self, situation: WindowSituation) -> Option<Duration> {
        match self.fps(situation) {
            0 => None,
            fps => Some(Duration::from_secs_f64(1.0 / f64::from(fps))),
        }
    }

    /// When the next frame may start, given when the last one started
    /// (`None`: right away).
    pub fn next_frame(&self, last_start: Instant, situation: WindowSituation) -> Option<Instant> {
        self.interval(situation).map(|i| last_start + i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIVE: WindowSituation = WindowSituation {
        focused: true,
        presenting: true,
    };

    #[test]
    fn one_skipped_acquire_does_not_idle() {
        // A resize: the next acquire reports an outdated swapchain once.
        let mut t = PresentTracker::default();
        assert!(t.record(true));
        assert!(t.record(false), "one skip keeps the frame rate");
        assert!(t.record(true));
        // Several misses in a row (an occluded window without an event):
        // slow down until a frame is presented again.
        for i in 1..MISSES_BEFORE_IDLE {
            assert!(t.record(false), "miss {i}");
        }
        assert!(!t.record(false));
        assert!(!t.presenting());
        assert!(t.record(true));
        for _ in 0..10 {
            t.record(false);
        }
        t.reset();
        assert!(t.presenting());
    }

    #[test]
    fn caps_combine() {
        let p = FramePacer::default();
        assert_eq!(p.fps(ACTIVE), 0, "uncapped by default");
        assert_eq!(p.interval(ACTIVE), None);
        let unfocused = WindowSituation {
            focused: false,
            presenting: true,
        };
        assert_eq!(p.fps(unfocused), DEFAULT_BACKGROUND_FPS);
        let minimized = WindowSituation {
            focused: false,
            presenting: false,
        };
        assert_eq!(
            p.fps(minimized),
            IDLE_FPS,
            "never a busy loop while minimized"
        );
        let capped = FramePacer {
            max_fps: 60,
            background_fps: 0,
        };
        assert_eq!(capped.fps(ACTIVE), 60);
        assert_eq!(capped.fps(unfocused), 60);
        let low = FramePacer {
            max_fps: 20,
            background_fps: 30,
        };
        assert_eq!(low.fps(unfocused), 20, "the lower cap wins");
        let t = Instant::now();
        let next = capped.next_frame(t, ACTIVE).unwrap();
        let ms = next.duration_since(t).as_secs_f64() * 1000.0;
        assert!((ms - 16.667).abs() < 0.01, "{ms}");
        assert_eq!(p.next_frame(t, ACTIVE), None);
    }

    #[test]
    fn script_values_are_validated() {
        assert_eq!(validate_fps(0), Ok(0));
        assert_eq!(validate_fps(144), Ok(144));
        assert!(validate_fps(5).is_err());
        assert!(validate_fps(-60).is_err());
        assert!(validate_fps(1001).is_err());
        assert!(validate_fps(i64::MAX).is_err());
    }
}
