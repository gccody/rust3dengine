//! Execution metering: the instruction budget and the allocation budget of
//! one top-level VM call (or of one batch of calls, such as all global
//! initializers run by `Instance::init_globals`).
//!
//! Instructions are charged one unit each by the interpreter loop. Builtins
//! whose cost grows with their input (string search, case conversion,
//! concatenation, array insertion, ...) charge additional units proportional
//! to the bytes or elements they touch, so that no single instruction can do
//! an unbounded amount of work for one unit of budget. Every heap allocation
//! made by the script (strings, arrays, array growth) is charged against the
//! allocation budget.

use crate::vm::VmConfig;

/// Bytes (or elements) of work covered by one extra budget unit.
const BYTES_PER_UNIT: usize = 64;

/// Remaining budgets of the current call or batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Meter {
    /// Remaining instructions.
    pub(crate) fuel: u64,
    /// Total instruction budget (`u64::MAX` when unlimited).
    pub(crate) fuel_limit: u64,
    /// Remaining allocation bytes.
    pub(crate) heap: u64,
    /// Total allocation budget (`u64::MAX` when unlimited).
    pub(crate) heap_limit: u64,
    /// Messages that may still be sent.
    pub(crate) messages: u32,
    /// Total message budget.
    pub(crate) messages_limit: u32,
}

impl Meter {
    /// A meter with the limits of `config` and at most `messages` messages.
    pub(crate) fn new(config: &VmConfig, messages: u32) -> Self {
        let fuel = config.instruction_budget.unwrap_or(u64::MAX);
        let heap = config.max_allocation_bytes.unwrap_or(u64::MAX);
        Self {
            fuel,
            fuel_limit: fuel,
            heap,
            heap_limit: heap,
            messages,
            messages_limit: messages,
        }
    }

    /// A meter without limits (used for compile-time constant folding).
    pub(crate) fn unlimited() -> Self {
        Self {
            fuel: u64::MAX,
            fuel_limit: u64::MAX,
            heap: u64::MAX,
            heap_limit: u64::MAX,
            messages: u32::MAX,
            messages_limit: u32::MAX,
        }
    }

    /// Instructions consumed so far.
    pub(crate) fn used(&self) -> u64 {
        self.fuel_limit - self.fuel
    }

    /// The error message for an exhausted instruction budget.
    pub(crate) fn budget_message(&self) -> String {
        format!(
            "instruction budget exceeded ({} instructions); the script may contain an infinite loop",
            self.fuel_limit
        )
    }

    /// Charges `units` instructions.
    pub(crate) fn charge(&mut self, units: u64) -> Result<(), String> {
        if self.fuel < units {
            self.fuel = 0;
            return Err(self.budget_message());
        }
        self.fuel -= units;
        Ok(())
    }

    /// Charges for work proportional to `n` bytes or elements.
    pub(crate) fn charge_work(&mut self, n: usize) -> Result<(), String> {
        self.charge(u64::try_from(n / BYTES_PER_UNIT).unwrap_or(u64::MAX))
    }

    /// Charges an allocation of `bytes` bytes, plus the work of filling it.
    pub(crate) fn alloc(&mut self, bytes: usize) -> Result<(), String> {
        let b = u64::try_from(bytes).unwrap_or(u64::MAX);
        if self.heap < b {
            self.heap = 0;
            return Err(format!(
                "memory limit exceeded: a single call may allocate at most {} bytes",
                self.heap_limit
            ));
        }
        self.heap -= b;
        self.charge_work(bytes)
    }

    /// Charges one message whose value copy allocates `bytes` bytes.
    pub(crate) fn send(&mut self, bytes: usize) -> Result<(), String> {
        if self.messages == 0 {
            return Err(format!(
                "message limit exceeded: a single call may send at most {} messages",
                self.messages_limit
            ));
        }
        self.messages -= 1;
        self.alloc(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charges_and_limits() {
        let mut m = Meter::new(
            &VmConfig {
                instruction_budget: Some(10),
                max_allocation_bytes: Some(1000),
                ..VmConfig::default()
            },
            10,
        );
        m.charge(4).unwrap();
        assert_eq!(m.used(), 4);
        m.charge_work(64 * 6).unwrap();
        assert_eq!(m.fuel, 0);
        assert!(m.charge(1).unwrap_err().contains("(10 instructions)"));
        let mut m = Meter::new(
            &VmConfig {
                instruction_budget: None,
                max_allocation_bytes: Some(1000),
                ..VmConfig::default()
            },
            10,
        );
        m.alloc(600).unwrap();
        assert!(m.alloc(600).unwrap_err().contains("at most 1000 bytes"));
        let mut u = Meter::unlimited();
        u.alloc(usize::MAX).unwrap();
        let mut m = Meter::new(&VmConfig::default(), 2);
        m.send(0).unwrap();
        m.send(0).unwrap();
        assert!(m.send(0).unwrap_err().contains("at most 2 messages"));
    }
}
