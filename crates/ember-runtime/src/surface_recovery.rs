//! Recovery policy for presentation failures (lost surfaces, lost devices).
//!
//! Swapchains get lost in normal operation — display mode switches, GPU
//! driver resets, sleep/resume, docking a laptop — and a game that merely
//! logs the error keeps failing (and logging) every frame forever. The
//! player instead feeds every acquire outcome into [`SurfaceRecovery`],
//! which escalates step by step: reconfigure the existing swapchain, then
//! recreate the surface from the window, then recreate the whole GPU device
//! and renderer, and finally give up with a clear error once nothing
//! helps. A successful frame resets the ladder. Log messages are emitted
//! once per escalation step, never once per frame.
//!
//! The policy is a pure state machine so it can be tested without a GPU
//! or a window.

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

/// Consecutive failures handled by reconfiguring.
const RECONFIGURE_ATTEMPTS: u32 = 2;
/// Further consecutive failures handled by recreating the surface.
const SURFACE_ATTEMPTS: u32 = 2;
/// Further consecutive failures handled by recreating the device.
const DEVICE_ATTEMPTS: u32 = 2;
/// Device recreations allowed per run (a GPU that keeps dying is not
/// going to recover).
pub const MAX_DEVICE_RECREATIONS: u32 = 5;

/// The escalation state machine (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceRecovery {
    consecutive_failures: u32,
    device_recreations: u32,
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

    /// Decides what to do after an acquire attempt. The message is `Some`
    /// only when it should be logged (the first failure and each
    /// escalation).
    pub fn on_acquire(&mut self, outcome: &AcquireOutcome) -> (RecoveryAction, Option<String>) {
        match outcome {
            AcquireOutcome::Frame => {
                let msg = (self.consecutive_failures > 0).then(|| {
                    format!(
                        "presentation recovered after {} failed frame(s)",
                        self.consecutive_failures
                    )
                });
                self.consecutive_failures = 0;
                (RecoveryAction::Render, msg)
            }
            AcquireOutcome::Skipped => (RecoveryAction::Skip, None),
            AcquireOutcome::Failed(reason) => {
                self.consecutive_failures += 1;
                let n = self.consecutive_failures;
                let action = if n <= RECONFIGURE_ATTEMPTS {
                    RecoveryAction::Reconfigure
                } else if n <= RECONFIGURE_ATTEMPTS + SURFACE_ATTEMPTS {
                    RecoveryAction::RecreateSurface
                } else if n <= RECONFIGURE_ATTEMPTS + SURFACE_ATTEMPTS + DEVICE_ATTEMPTS {
                    return self.device_action(reason);
                } else {
                    RecoveryAction::GiveUp(format!(
                        "cannot present frames after {n} attempts: {reason}"
                    ))
                };
                let first_of_step = n == 1
                    || n == RECONFIGURE_ATTEMPTS + 1
                    || matches!(action, RecoveryAction::GiveUp(_));
                let msg = first_of_step.then(|| match &action {
                    RecoveryAction::Reconfigure => {
                        format!("surface error ({reason}); reconfiguring the swapchain")
                    }
                    RecoveryAction::RecreateSurface => {
                        format!("surface error persists ({reason}); recreating the surface")
                    }
                    RecoveryAction::GiveUp(m) => m.clone(),
                    _ => reason.clone(),
                });
                (action, msg)
            }
        }
    }

    /// Decides what to do when the GPU device reports itself lost (or out
    /// of memory).
    pub fn on_device_lost(&mut self, reason: &str) -> (RecoveryAction, Option<String>) {
        self.device_action(reason)
    }

    fn device_action(&mut self, reason: &str) -> (RecoveryAction, Option<String>) {
        if self.device_recreations >= MAX_DEVICE_RECREATIONS {
            let msg = format!(
                "the GPU device was lost {} times; giving up ({reason})",
                self.device_recreations
            );
            return (RecoveryAction::GiveUp(msg.clone()), Some(msg));
        }
        self.device_recreations += 1;
        (
            RecoveryAction::RecreateDevice,
            Some(format!(
                "GPU device unusable ({reason}); recreating it (attempt {})",
                self.device_recreations
            )),
        )
    }

    /// Call after graphics were recreated successfully: the failure streak
    /// starts over (device recreations still count toward the run limit).
    pub fn on_recreated(&mut self) {
        self.consecutive_failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lost() -> AcquireOutcome {
        AcquireOutcome::Failed("surface lost".into())
    }

    #[test]
    fn success_and_skips_need_no_recovery() {
        let mut r = SurfaceRecovery::new();
        assert_eq!(
            r.on_acquire(&AcquireOutcome::Frame),
            (RecoveryAction::Render, None)
        );
        assert_eq!(
            r.on_acquire(&AcquireOutcome::Skipped),
            (RecoveryAction::Skip, None)
        );
        assert_eq!(r.consecutive_failures(), 0);
    }

    #[test]
    fn lost_surface_is_reconfigured_and_recovers() {
        let mut r = SurfaceRecovery::new();
        let (a, msg) = r.on_acquire(&lost());
        assert_eq!(a, RecoveryAction::Reconfigure);
        assert!(msg.unwrap().contains("reconfiguring"));
        // The next frame works: back to normal, recovery is logged once.
        let (a, msg) = r.on_acquire(&AcquireOutcome::Frame);
        assert_eq!(a, RecoveryAction::Render);
        assert!(msg.unwrap().contains("recovered"));
        assert_eq!(r.on_acquire(&AcquireOutcome::Frame).1, None);
    }

    #[test]
    fn persistent_failures_escalate_then_give_up() {
        let mut r = SurfaceRecovery::new();
        let mut actions = Vec::new();
        let mut logged = 0;
        loop {
            let (a, msg) = r.on_acquire(&lost());
            logged += usize::from(msg.is_some());
            let done = matches!(a, RecoveryAction::GiveUp(_));
            actions.push(a);
            if done {
                break;
            }
            assert!(actions.len() < 50, "must terminate");
        }
        assert_eq!(
            &actions[..6],
            &[
                RecoveryAction::Reconfigure,
                RecoveryAction::Reconfigure,
                RecoveryAction::RecreateSurface,
                RecoveryAction::RecreateSurface,
                RecoveryAction::RecreateDevice,
                RecoveryAction::RecreateDevice,
            ]
        );
        assert!(matches!(actions[6], RecoveryAction::GiveUp(_)));
        assert!(logged < actions.len(), "not every failure is logged");
    }

    #[test]
    fn device_loss_is_bounded_per_run() {
        let mut r = SurfaceRecovery::new();
        for _ in 0..MAX_DEVICE_RECREATIONS {
            assert_eq!(
                r.on_device_lost("driver reset").0,
                RecoveryAction::RecreateDevice
            );
            r.on_recreated();
        }
        assert!(matches!(
            r.on_device_lost("driver reset").0,
            RecoveryAction::GiveUp(_)
        ));
    }

    #[test]
    fn recreation_resets_the_streak() {
        let mut r = SurfaceRecovery::new();
        for _ in 0..3 {
            r.on_acquire(&lost());
        }
        assert_eq!(r.consecutive_failures(), 3);
        r.on_recreated();
        assert_eq!(r.on_acquire(&lost()).0, RecoveryAction::Reconfigure);
    }
}
