//! Recovery policy for presentation failures (lost surfaces, lost devices).
//!
//! Swapchains get lost in normal operation — display mode switches, GPU
//! driver resets (Windows TDR), sleep/resume, docking a laptop — and a game
//! that merely logs the error keeps failing (and logging) every frame
//! forever. The player instead feeds every acquire outcome into
//! [`SurfaceRecovery`], which escalates step by step: reconfigure the
//! existing swapchain, then recreate the surface from the window, then
//! recreate the whole GPU device and renderer — repeatedly, if the device
//! cannot be created yet — and finally gives up with a clear error.
//!
//! Escalation runs on **wall-clock time**, not on frame counts: a driver
//! reset or a resume from sleep takes seconds, during which every frame
//! fails (or no device can be created at all), and a fast display would
//! burn through a frame budget in a fraction of that. Steps are spaced with
//! exponential backoff (from [`INITIAL_BACKOFF`] up to [`MAX_BACKOFF`]);
//! frames in between are skipped. The policy gives up only after it has
//! spent [`GIVE_UP_AFTER`] actually *retrying* and taken at least
//! [`MIN_ATTEMPTS_BEFORE_GIVE_UP`] recovery steps. Retry time is the sum of
//! the gaps between failed attempts, each capped at [`MAX_BACKOFF`]: a
//! machine that sleeps for an hour between two failures, or a window that
//! stays minimized, has not been retrying for an hour. A skipped frame (the
//! window is minimized or occluded, or the surface was reconfigured
//! internally) restarts the retry clock without dropping back down the
//! escalation ladder, and a presented frame resets everything. Log messages
//! are emitted per escalation step, never per frame.
//!
//! Device losses are limited to [`MAX_DEVICE_RECREATIONS`] within
//! [`DEVICE_LOSS_WINDOW`]: a GPU that keeps dying is not going to work, but
//! a game left running for days may see the odd driver update.
//!
//! The policy is a pure state machine over [`Instant`]s so it can be tested
//! on a simulated time axis without a GPU or a window.

use std::time::{Duration, Instant};

/// What happened when the player tried to acquire a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcquireOutcome {
    /// A frame was acquired.
    Frame,
    /// Nothing to draw this time (minimized, occluded, timeout, surface
    /// already reconfigured internally); not a failure.
    Skipped,
    /// Acquisition failed (surface lost, validation error, ...).
    Failed(String),
}

/// What the player should do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryAction {
    /// Render the acquired frame.
    Render,
    /// Skip this frame.
    Skip,
    /// Reconfigure the swapchain with the current size and settings.
    Reconfigure,
    /// Recreate the surface from the window.
    RecreateSurface,
    /// Recreate the GPU device, surface and renderer.
    RecreateDevice,
    /// Nothing helped: exit with this error.
    GiveUp(String),
}

/// Escalation steps handled by reconfiguring.
const RECONFIGURE_ATTEMPTS: u32 = 2;
/// Further escalation steps handled by recreating the surface (the rest
/// recreate the device).
const SURFACE_ATTEMPTS: u32 = 2;
/// Wait before the second escalation step; doubles with every step.
pub const INITIAL_BACKOFF: Duration = Duration::from_millis(50);
/// Longest wait between two escalation steps.
pub const MAX_BACKOFF: Duration = Duration::from_secs(2);
/// Retry time without a presented frame after which the player gives up.
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(20);
/// Recovery steps (escalations and device recreation attempts) the policy
/// takes at least before it gives up, however long they took.
pub const MIN_ATTEMPTS_BEFORE_GIVE_UP: u32 = 8;
/// Device losses allowed within [`DEVICE_LOSS_WINDOW`] (a GPU that keeps
/// dying after recovering is not going to work reliably).
pub const MAX_DEVICE_RECREATIONS: u32 = 5;
/// Window in which [`MAX_DEVICE_RECREATIONS`] device losses end the run;
/// older losses are forgotten.
pub const DEVICE_LOSS_WINDOW: Duration = Duration::from_secs(600);

/// The escalation state machine (see the module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceRecovery {
    /// Is a failure streak (or a device rebuild) in progress?
    failing: bool,
    /// The last failed attempt since the retry clock (re)started.
    last_attempt: Option<Instant>,
    /// Time spent retrying in the streak (see the module docs).
    retry_time: Duration,
    /// Recovery steps taken in the streak (not reset by recreation).
    attempts: u32,
    /// Failed acquisitions in the streak.
    consecutive_failures: u32,
    /// Escalation steps since the last recreation.
    steps: u32,
    /// No escalation step before this time.
    next_step: Option<Instant>,
    backoff: Duration,
    /// When recent device losses happened (within [`DEVICE_LOSS_WINDOW`]).
    device_losses: Vec<Instant>,
}

impl Default for SurfaceRecovery {
    fn default() -> Self {
        Self {
            failing: false,
            last_attempt: None,
            retry_time: Duration::ZERO,
            attempts: 0,
            consecutive_failures: 0,
            steps: 0,
            next_step: None,
            backoff: INITIAL_BACKOFF,
            device_losses: Vec::new(),
        }
    }
}

impl SurfaceRecovery {
    /// A fresh policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Consecutive failed acquisitions so far.
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// When the player should wake up for the next recovery step, while a
    /// failure streak is waiting for its backoff.
    pub fn next_step_at(&self) -> Option<Instant> {
        if self.failing { self.next_step } else { None }
    }

    /// Records a failed attempt at `now`: adds the gap since the previous
    /// one (capped at [`MAX_BACKOFF`]) to the retry time.
    fn record_failure(&mut self, now: Instant) {
        self.failing = true;
        if let Some(last) = self.last_attempt {
            self.retry_time += now.saturating_duration_since(last).min(MAX_BACKOFF);
        }
        self.last_attempt = Some(now);
    }

    /// Retry time including the wait since the last attempt (capped).
    fn retried_for(&self, now: Instant) -> Duration {
        self.retry_time
            + self
                .last_attempt
                .map(|last| now.saturating_duration_since(last).min(MAX_BACKOFF))
                .unwrap_or_default()
    }

    fn give_up_reason(&self, now: Instant, reason: &str) -> Option<String> {
        let retried = self.retried_for(now);
        (retried >= GIVE_UP_AFTER && self.attempts >= MIN_ATTEMPTS_BEFORE_GIVE_UP).then(|| {
            format!(
                "cannot present frames: nothing worked for {:.0} s of retrying ({} recovery attempts, {} failed frames): {reason}",
                retried.as_secs_f64(),
                self.attempts,
                self.consecutive_failures
            )
        })
    }

    /// Is an escalation step allowed now? Schedules the next one if so.
    fn take_step(&mut self, now: Instant) -> bool {
        if self.next_step.is_some_and(|t| now < t) {
            return false;
        }
        self.steps += 1;
        self.attempts += 1;
        self.next_step = Some(now + self.backoff);
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        true
    }

    /// Decides what to do after an acquire attempt at `now`. The message is
    /// `Some` only when it should be logged (once per escalation step).
    pub fn on_acquire(
        &mut self,
        outcome: &AcquireOutcome,
        now: Instant,
    ) -> (RecoveryAction, Option<String>) {
        match outcome {
            AcquireOutcome::Frame => {
                let msg = (self.consecutive_failures > 0).then(|| {
                    format!(
                        "presentation recovered after {} failed frame(s)",
                        self.consecutive_failures
                    )
                });
                let losses = std::mem::take(&mut self.device_losses);
                *self = Self {
                    device_losses: losses,
                    ..Self::default()
                };
                (RecoveryAction::Render, msg)
            }
            AcquireOutcome::Skipped => {
                // Nothing was tried: the retry clock starts over (the
                // escalation ladder keeps its place).
                self.last_attempt = None;
                self.retry_time = Duration::ZERO;
                (RecoveryAction::Skip, None)
            }
            AcquireOutcome::Failed(reason) => {
                self.record_failure(now);
                self.consecutive_failures += 1;
                if let Some(msg) = self.give_up_reason(now, reason) {
                    return (RecoveryAction::GiveUp(msg.clone()), Some(msg));
                }
                if !self.take_step(now) {
                    return (RecoveryAction::Skip, None);
                }
                let step = self.steps;
                if step <= RECONFIGURE_ATTEMPTS {
                    let msg = (step == 1)
                        .then(|| format!("surface error ({reason}); reconfiguring the swapchain"));
                    (RecoveryAction::Reconfigure, msg)
                } else if step <= RECONFIGURE_ATTEMPTS + SURFACE_ATTEMPTS {
                    let msg = (step == RECONFIGURE_ATTEMPTS + 1).then(|| {
                        format!("surface error persists ({reason}); recreating the surface")
                    });
                    (RecoveryAction::RecreateSurface, msg)
                } else {
                    (
                        RecoveryAction::RecreateDevice,
                        Some(format!(
                            "surface error persists ({reason}); recreating the GPU device"
                        )),
                    )
                }
            }
        }
    }

    /// Decides what to do when the GPU device reports itself lost (or out
    /// of memory) at `now`.
    pub fn on_device_lost(
        &mut self,
        reason: &str,
        now: Instant,
    ) -> (RecoveryAction, Option<String>) {
        self.device_losses
            .retain(|t| now.saturating_duration_since(*t) < DEVICE_LOSS_WINDOW);
        let recent = u32::try_from(self.device_losses.len()).unwrap_or(u32::MAX);
        if recent >= MAX_DEVICE_RECREATIONS {
            let msg = format!(
                "the GPU device was lost {recent} times within {} minutes; giving up ({reason})",
                DEVICE_LOSS_WINDOW.as_secs() / 60
            );
            return (RecoveryAction::GiveUp(msg.clone()), Some(msg));
        }
        self.device_losses.push(now);
        self.record_failure(now);
        self.attempts += 1;
        (
            RecoveryAction::RecreateDevice,
            Some(format!(
                "GPU device unusable ({reason}); recreating it (loss {} of at most {MAX_DEVICE_RECREATIONS} in {} minutes)",
                recent + 1,
                DEVICE_LOSS_WINDOW.as_secs() / 60
            )),
        )
    }

    /// Call when recreating the device (or surface) failed at `now`. The
    /// player keeps its window, skips frames and asks
    /// [`SurfaceRecovery::poll_rebuild`] when to try again, until it has
    /// been retrying for [`GIVE_UP_AFTER`] (see the module docs).
    pub fn on_recreate_failed(
        &mut self,
        reason: &str,
        now: Instant,
    ) -> (RecoveryAction, Option<String>) {
        self.record_failure(now);
        self.attempts += 1;
        self.consecutive_failures += 1;
        if let Some(msg) = self.give_up_reason(now, reason) {
            return (RecoveryAction::GiveUp(msg.clone()), Some(msg));
        }
        let wait = self.backoff;
        self.next_step = Some(now + wait);
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        (
            RecoveryAction::Skip,
            Some(format!(
                "cannot recreate the GPU device ({reason}); retrying in {} ms",
                wait.as_millis()
            )),
        )
    }

    /// While the player has no GPU device (a recreation failed): what to do
    /// at `now` — wait ([`RecoveryAction::Skip`]), try again
    /// ([`RecoveryAction::RecreateDevice`]) or give up.
    pub fn poll_rebuild(&mut self, now: Instant) -> RecoveryAction {
        if let Some(msg) = self.give_up_reason(now, "no GPU device could be created") {
            return RecoveryAction::GiveUp(msg);
        }
        if self.next_step.is_some_and(|t| now < t) {
            RecoveryAction::Skip
        } else {
            RecoveryAction::RecreateDevice
        }
    }

    /// Call after graphics were recreated successfully: the escalation
    /// ladder starts over at reconfiguring (retry time and attempts keep
    /// counting until a frame is presented; device losses still count
    /// toward their limit).
    pub fn on_recreated(&mut self) {
        self.steps = 0;
        self.next_step = None;
        self.backoff = INITIAL_BACKOFF;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lost() -> AcquireOutcome {
        AcquireOutcome::Failed("surface lost".into())
    }

    fn ms(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn success_and_skips_need_no_recovery() {
        let mut r = SurfaceRecovery::new();
        let now = Instant::now();
        assert_eq!(
            r.on_acquire(&AcquireOutcome::Frame, now),
            (RecoveryAction::Render, None)
        );
        assert_eq!(
            r.on_acquire(&AcquireOutcome::Skipped, now),
            (RecoveryAction::Skip, None)
        );
        assert_eq!(r.consecutive_failures(), 0);
    }

    #[test]
    fn lost_surface_is_reconfigured_and_recovers() {
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        let (a, msg) = r.on_acquire(&lost(), t0);
        assert_eq!(a, RecoveryAction::Reconfigure);
        assert!(msg.unwrap().contains("reconfiguring"));
        // The next frame works: back to normal, recovery is logged once.
        let (a, msg) = r.on_acquire(&AcquireOutcome::Frame, ms(t0, 16));
        assert_eq!(a, RecoveryAction::Render);
        assert!(msg.unwrap().contains("recovered"));
        assert_eq!(r.on_acquire(&AcquireOutcome::Frame, ms(t0, 32)).1, None);
    }

    #[test]
    fn escalation_is_spaced_by_backoff() {
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        let mut steps = Vec::new();
        let mut logged = 0;
        // 60 fps of failures for 3 seconds.
        for i in 0..180 {
            let (a, msg) = r.on_acquire(&lost(), ms(t0, i * 16));
            logged += usize::from(msg.is_some());
            if a != RecoveryAction::Skip {
                steps.push(a);
            }
        }
        assert_eq!(
            &steps[..5],
            &[
                RecoveryAction::Reconfigure,
                RecoveryAction::Reconfigure,
                RecoveryAction::RecreateSurface,
                RecoveryAction::RecreateSurface,
                RecoveryAction::RecreateDevice,
            ]
        );
        assert!(
            steps.len() < 12,
            "backoff spaces the steps out: {}",
            steps.len()
        );
        assert!(logged <= steps.len(), "no log line per frame");
        assert!(r.next_step_at().is_some());
    }

    #[test]
    fn survives_seconds_of_failures_then_gives_up() {
        // A driver reset: every frame fails for five seconds, then frames
        // work again. The player must still be running.
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        for i in 0..(5000 / 16) {
            let (a, _) = r.on_acquire(&lost(), ms(t0, i * 16));
            assert!(!matches!(a, RecoveryAction::GiveUp(_)), "gave up at {i}");
        }
        assert_eq!(
            r.on_acquire(&AcquireOutcome::Frame, ms(t0, 5016)).0,
            RecoveryAction::Render
        );
        // A GPU that never comes back is given up on after the time limit.
        let t1 = ms(t0, 10_000);
        let mut gave_up_at = None;
        for i in 0..2000 {
            let now = ms(t1, i * 16);
            if let (RecoveryAction::GiveUp(m), _) = r.on_acquire(&lost(), now) {
                assert!(m.contains("20 s"), "{m}");
                gave_up_at = Some(now.duration_since(t1));
                break;
            }
        }
        let at = gave_up_at.expect("gives up eventually");
        assert!(at >= GIVE_UP_AFTER && at < GIVE_UP_AFTER + Duration::from_millis(50));
    }

    #[test]
    fn device_creation_is_retried_with_backoff() {
        // The device is lost and cannot be recreated for eight seconds (a
        // resume from sleep): the player keeps retrying, then recovers.
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        assert_eq!(
            r.on_device_lost("device lost", t0).0,
            RecoveryAction::RecreateDevice
        );
        let (a, msg) = r.on_recreate_failed("no adapter", t0);
        assert_eq!(a, RecoveryAction::Skip);
        assert!(msg.unwrap().contains("retrying"));
        let mut attempts = 0;
        for i in 1..(8000 / 16) {
            let now = ms(t0, i * 16);
            match r.poll_rebuild(now) {
                RecoveryAction::Skip => {}
                RecoveryAction::RecreateDevice => {
                    attempts += 1;
                    assert_eq!(
                        r.on_recreate_failed("no adapter", now).0,
                        RecoveryAction::Skip
                    );
                }
                other => panic!("{other:?} at {i}"),
            }
        }
        assert!((5..=12).contains(&attempts), "{attempts} attempts in 8 s");
        r.on_recreated();
        assert_eq!(
            r.on_acquire(&AcquireOutcome::Frame, ms(t0, 8100)).0,
            RecoveryAction::Render
        );
        // Retrying without a device for longer than the limit: give up.
        let mut r = SurfaceRecovery::new();
        r.on_device_lost("lost", t0);
        r.on_recreate_failed("no adapter", t0);
        let mut gave_up = None;
        for i in 1..3000 {
            let now = ms(t0, i * 16);
            match r.poll_rebuild(now) {
                RecoveryAction::GiveUp(_) => {
                    gave_up = Some(now.duration_since(t0));
                    break;
                }
                RecoveryAction::RecreateDevice => {
                    r.on_recreate_failed("no adapter", now);
                }
                _ => {}
            }
        }
        let at = gave_up.expect("gives up");
        assert!(at >= GIVE_UP_AFTER && at < GIVE_UP_AFTER + MAX_BACKOFF);
    }

    #[test]
    fn sleeping_between_failures_is_not_retry_time() {
        // One failure, then the machine sleeps for an hour; the next
        // failure after resume escalates instead of giving up.
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        assert_eq!(r.on_acquire(&lost(), t0).0, RecoveryAction::Reconfigure);
        let resumed = t0 + Duration::from_secs(3600);
        let (a, _) = r.on_acquire(&lost(), resumed);
        assert!(!matches!(a, RecoveryAction::GiveUp(_)), "{a:?}");
        // Same while the device is being rebuilt: an hour between two
        // recreation attempts is one attempt, not an hour of retrying.
        let mut r = SurfaceRecovery::new();
        r.on_device_lost("lost", t0);
        r.on_recreate_failed("no adapter", t0);
        assert_eq!(r.poll_rebuild(resumed), RecoveryAction::RecreateDevice);
        assert_eq!(
            r.on_recreate_failed("no adapter", resumed).0,
            RecoveryAction::Skip
        );
    }

    #[test]
    fn skipped_frames_restart_the_retry_clock() {
        // Fifteen seconds of failures, a minimized stretch (skipped frames),
        // then fifteen more: no single retry run reached the limit.
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        for i in 0..(15_000 / 16) {
            let (a, _) = r.on_acquire(&lost(), ms(t0, i * 16));
            assert!(!matches!(a, RecoveryAction::GiveUp(_)));
        }
        for i in 0..100 {
            r.on_acquire(&AcquireOutcome::Skipped, ms(t0, 15_000 + i * 100));
        }
        let t1 = ms(t0, 30_000);
        for i in 0..(15_000 / 16) {
            let (a, _) = r.on_acquire(&lost(), ms(t1, i * 16));
            assert!(!matches!(a, RecoveryAction::GiveUp(_)), "gave up at {i}");
        }
        // The escalation ladder kept its place: no second "reconfiguring".
        assert!(r.steps > RECONFIGURE_ATTEMPTS + SURFACE_ATTEMPTS);
    }

    #[test]
    fn giving_up_needs_enough_attempts() {
        // Retry time alone is not enough: the ladder must have been tried.
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        r.on_acquire(&lost(), t0);
        r.retry_time = GIVE_UP_AFTER * 2;
        let mut at = None;
        for i in 1..200 {
            let (a, _) = r.on_acquire(&lost(), t0 + MAX_BACKOFF * i);
            if matches!(a, RecoveryAction::GiveUp(_)) {
                at = Some(i);
                break;
            }
        }
        assert_eq!(at, Some(MIN_ATTEMPTS_BEFORE_GIVE_UP), "one attempt per 2 s");
    }

    #[test]
    fn device_loss_is_bounded_within_a_window() {
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        for i in 0..u64::from(MAX_DEVICE_RECREATIONS) {
            assert_eq!(
                r.on_device_lost("driver reset", ms(t0, i * 1000)).0,
                RecoveryAction::RecreateDevice
            );
            r.on_recreated();
            r.on_acquire(&AcquireOutcome::Frame, ms(t0, i * 1000 + 16));
        }
        let mut late = r.clone();
        assert!(matches!(
            r.on_device_lost("driver reset", ms(t0, 60_000)).0,
            RecoveryAction::GiveUp(_)
        ));
        // Losses older than the window are forgotten: a game running for
        // days survives the odd driver reset.
        let much_later = t0 + DEVICE_LOSS_WINDOW + Duration::from_secs(1);
        assert_eq!(
            late.on_device_lost("driver reset", much_later).0,
            RecoveryAction::RecreateDevice
        );
    }

    #[test]
    fn recreation_restarts_the_ladder() {
        let mut r = SurfaceRecovery::new();
        let t0 = Instant::now();
        for i in 0..3 {
            r.on_acquire(&lost(), ms(t0, i * 1000));
        }
        assert_eq!(r.consecutive_failures(), 3);
        r.on_recreated();
        assert_eq!(
            r.on_acquire(&lost(), ms(t0, 3000)).0,
            RecoveryAction::Reconfigure
        );
    }
}
