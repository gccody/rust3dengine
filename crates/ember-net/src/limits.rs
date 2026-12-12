//! Token buckets for what a peer may send per second.

use std::time::Duration;

/// A token bucket: `rate` tokens per second, holding at most `burst`.
/// A host keeps one per client for messages and one for bytes, so a client
/// that floods (a cheat, a bug, a denial-of-service attempt) is throttled
/// and then removed instead of starving everyone else.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    rate: f64,
    burst: f64,
    tokens: f64,
    at: Duration,
}

impl RateLimiter {
    /// A full bucket refilling `rate` tokens per second up to `burst`.
    pub fn new(rate: f64, burst: f64) -> Self {
        let burst = burst.max(rate).max(1.0);
        Self {
            rate: rate.max(0.0),
            burst,
            tokens: burst,
            at: Duration::ZERO,
        }
    }

    /// Takes `n` tokens at time `now`; `false` (taking nothing) when the
    /// bucket holds fewer.
    pub fn take(&mut self, now: Duration, n: f64) -> bool {
        let dt = now.saturating_sub(self.at).as_secs_f64();
        self.at = self.at.max(now);
        self.tokens = (self.tokens + dt * self.rate).min(self.burst);
        if self.tokens >= n {
            self.tokens -= n;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_burst_then_the_rate() {
        let mut r = RateLimiter::new(10.0, 20.0);
        let t = Duration::ZERO;
        assert_eq!((0..30).filter(|_| r.take(t, 1.0)).count(), 20);
        // Half a second refills five.
        let t = Duration::from_millis(500);
        assert_eq!((0..30).filter(|_| r.take(t, 1.0)).count(), 5);
        // Time going backwards gives nothing.
        assert!(!r.take(Duration::ZERO, 1.0));
        // Never more than the burst.
        let t = Duration::from_secs(100);
        assert_eq!((0..30).filter(|_| r.take(t, 1.0)).count(), 20);
    }
}
