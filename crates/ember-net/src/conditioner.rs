//! A network conditioner: bad internet on purpose.
//!
//! Loopback never loses or reorders a packet, so a game tested only on one
//! machine meets packet loss for the first time in its players' hands.
//! [`ConditionedLink`] wraps a link and drops, duplicates, delays and
//! reorders what it sends, driven by the session clock and a seeded random
//! generator, so the same seed misbehaves the same way every run (the
//! editor's "Play with N clients" offers it, and the tests use it).

use std::io;
use std::time::Duration;

use crate::link::{Link, LinkAddr};

/// What the conditioner does to outgoing packets. The default does nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkConditions {
    /// Chance (0..=1) that a packet is lost.
    pub loss: f32,
    /// Chance (0..=1) that a packet arrives twice.
    pub duplicate: f32,
    /// Chance (0..=1) that a packet is held back so later ones overtake it.
    pub reorder: f32,
    /// One-way delay added to every packet.
    pub latency: Duration,
    /// Up to this much extra delay, random per packet.
    pub jitter: Duration,
    /// Seed of the random choices.
    pub seed: u64,
}

impl Default for LinkConditions {
    fn default() -> Self {
        Self {
            loss: 0.0,
            duplicate: 0.0,
            reorder: 0.0,
            latency: Duration::ZERO,
            jitter: Duration::ZERO,
            seed: 0x5eed,
        }
    }
}

impl LinkConditions {
    /// Does it change anything?
    pub fn is_active(&self) -> bool {
        self.loss > 0.0
            || self.duplicate > 0.0
            || self.reorder > 0.0
            || !self.latency.is_zero()
            || !self.jitter.is_zero()
    }

    /// Clamps chances to 0..=1 (non-finite ones to 0) and delays to 5 s.
    pub fn sanitized(mut self) -> Self {
        let chance = |c: f32| {
            if c.is_finite() {
                c.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        self.loss = chance(self.loss);
        self.duplicate = chance(self.duplicate);
        self.reorder = chance(self.reorder);
        let cap = Duration::from_secs(5);
        self.latency = self.latency.min(cap);
        self.jitter = self.jitter.min(cap);
        self
    }
}

/// Most packets held back at once; beyond it new ones are lost.
const MAX_HELD: usize = 16_384;

/// A [`Link`] that applies [`LinkConditions`] to what it sends.
#[derive(Debug)]
pub struct ConditionedLink<L: Link> {
    inner: L,
    conditions: LinkConditions,
    rng: u64,
    now: Duration,
    /// Held packets: release time, order of sending, destination, bytes.
    held: Vec<(Duration, u64, LinkAddr, Vec<u8>)>,
    sent: u64,
}

impl<L: Link> ConditionedLink<L> {
    /// Wraps `inner`.
    pub fn new(inner: L, conditions: LinkConditions) -> Self {
        let conditions = conditions.sanitized();
        Self {
            inner,
            rng: conditions.seed | 1,
            conditions,
            now: Duration::ZERO,
            held: Vec::new(),
            sent: 0,
        }
    }

    /// The wrapped link.
    pub fn inner(&self) -> &L {
        &self.inner
    }

    /// Changes the conditions from now on.
    pub fn set_conditions(&mut self, conditions: LinkConditions) {
        self.conditions = conditions.sanitized();
    }

    /// A uniform random number in 0..1 (xorshift64*).
    fn random(&mut self) -> f32 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        let v = self.rng.wrapping_mul(0x2545_f491_4f6c_dd1d);
        (v >> 40) as f32 / (1u64 << 24) as f32
    }

    fn hold(&mut self, to: LinkAddr, packet: &[u8]) {
        if self.held.len() >= MAX_HELD {
            return;
        }
        let c = self.conditions;
        let mut delay = c.latency + c.jitter.mul_f32(self.random());
        if self.random() < c.reorder {
            // Long enough for packets sent after it to overtake it.
            delay += c.latency.max(Duration::from_millis(20)) * 2;
        }
        self.sent += 1;
        self.held
            .push((self.now + delay, self.sent, to, packet.to_vec()));
    }

    fn release(&mut self) -> io::Result<()> {
        if self.held.is_empty() {
            return Ok(());
        }
        let now = self.now;
        let mut due: Vec<_> = Vec::new();
        self.held.retain(|p| {
            if p.0 <= now {
                due.push(p.clone());
                false
            } else {
                true
            }
        });
        due.sort_by_key(|p| (p.0, p.1));
        for (_, _, to, bytes) in due {
            self.inner.send(&to, &bytes)?;
        }
        Ok(())
    }
}

impl<L: Link> Link for ConditionedLink<L> {
    fn send(&mut self, to: &LinkAddr, packet: &[u8]) -> io::Result<()> {
        if !self.conditions.is_active() {
            return self.inner.send(to, packet);
        }
        if self.random() < self.conditions.loss {
            return Ok(());
        }
        self.hold(*to, packet);
        if self.random() < self.conditions.duplicate {
            self.hold(*to, packet);
        }
        // Without delays the packet can go right away (reordered ones wait).
        self.release()
    }

    fn recv(&mut self, buf: &mut [u8]) -> io::Result<Option<(LinkAddr, usize)>> {
        self.inner.recv(buf)
    }

    fn local_addr(&self) -> Option<LinkAddr> {
        self.inner.local_addr()
    }

    fn advance(&mut self, now: Duration) {
        self.now = self.now.max(now);
        self.inner.advance(now);
        if let Err(e) = self.release() {
            log::debug!("network conditioner: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::MemoryHub;

    fn drain(l: &mut impl Link) -> Vec<Vec<u8>> {
        let mut buf = [0u8; 64];
        let mut out = Vec::new();
        while let Some((_, n)) = l.recv(&mut buf).unwrap() {
            out.push(buf[..n].to_vec());
        }
        out
    }

    #[test]
    fn inactive_conditions_pass_everything_through() {
        let hub = MemoryHub::new();
        let mut b = hub.open(None);
        let mut a = ConditionedLink::new(hub.open(None), LinkConditions::default());
        for i in 0..10u8 {
            a.send(&b.local_addr().unwrap(), &[i]).unwrap();
        }
        assert_eq!(drain(&mut b).len(), 10);
    }

    #[test]
    fn loses_delays_and_reorders_reproducibly() {
        let run = || {
            let hub = MemoryHub::new();
            let mut b = hub.open(None);
            let to = b.local_addr().unwrap();
            let mut a = ConditionedLink::new(
                hub.open(None),
                LinkConditions {
                    loss: 0.25,
                    duplicate: 0.05,
                    reorder: 0.2,
                    latency: Duration::from_millis(30),
                    jitter: Duration::from_millis(10),
                    seed: 42,
                },
            );
            for i in 0..200u8 {
                a.send(&to, &[i]).unwrap();
            }
            assert!(
                drain(&mut b).is_empty(),
                "nothing arrives before the latency"
            );
            a.advance(Duration::from_secs(1));
            drain(&mut b)
        };
        let got = run();
        assert_eq!(got, run(), "the same seed misbehaves the same way");
        let n = got.len();
        assert!(
            (120..=170).contains(&n),
            "about a quarter lost: {n} arrived"
        );
        let order: Vec<u8> = got.iter().map(|p| p[0]).collect();
        assert!(
            order.windows(2).any(|w| w[0] > w[1]),
            "some packets overtake others"
        );
    }

    #[test]
    fn hostile_settings_are_clamped() {
        let c = LinkConditions {
            loss: f32::NAN,
            duplicate: 7.0,
            reorder: -1.0,
            latency: Duration::from_secs(60),
            ..LinkConditions::default()
        }
        .sanitized();
        assert_eq!((c.loss, c.duplicate, c.reorder), (0.0, 1.0, 0.0));
        assert_eq!(c.latency, Duration::from_secs(5));
    }
}
