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

use crate::value::Value;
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
        self.alloc_parts(bytes, bytes)
    }

    /// Charges `n` array elements of `elem_size` bytes each. The work charge
    /// counts every element as one 24-byte value slot whatever its storage
    /// (see [`crate::array`]), so instruction counts do not depend on how an
    /// array stores its elements; the allocation budget sees the real size.
    pub(crate) fn alloc_elems(&mut self, n: usize, elem_size: usize) -> Result<(), String> {
        self.alloc_parts(
            n.saturating_mul(elem_size),
            n.saturating_mul(size_of::<Value>()),
        )
    }

    /// Charges an allocation of `bytes` bytes and `work` bytes of work.
    pub(crate) fn alloc_parts(&mut self, bytes: usize, work: usize) -> Result<(), String> {
        let b = u64::try_from(bytes).unwrap_or(u64::MAX);
        if self.heap < b {
            self.heap = 0;
            return Err(format!(
                "memory limit exceeded: a single call may allocate at most {} bytes",
                self.heap_limit
            ));
        }
        self.heap -= b;
        self.charge_work(work)
    }

    /// Charges one message carrying `value` (and the deep copy of it the
    /// message keeps). The size walk stops at the remaining allocation
    /// budget, so it is bounded too.
    pub(crate) fn send(&mut self, value: &Value) -> Result<(), String> {
        if self.messages == 0 {
            return Err(format!(
                "message limit exceeded: a single call may send at most {} messages",
                self.messages_limit
            ));
        }
        self.messages -= 1;
        self.alloc_deep(value)
    }

    /// Charges a deep copy of `value`. The size walk stops at the
    /// remaining allocation budget, so it is bounded too.
    pub(crate) fn alloc_deep(&mut self, value: &Value) -> Result<(), String> {
        let limit = usize::try_from(self.heap).unwrap_or(usize::MAX);
        let cost = value.deep_cost(limit);
        self.alloc_parts(cost.heap, cost.work)
    }

    /// Compares two values like `==`, charging one instruction unit per 8
    /// values visited and failing when the instruction budget runs out
    /// during the comparison.
    pub(crate) fn compare(&mut self, a: &Value, b: &Value) -> Result<bool, String> {
        const STEPS_PER_UNIT: u64 = 8;
        let allowed = self.fuel.saturating_mul(STEPS_PER_UNIT);
        let mut steps = allowed;
        let result = a.eq_bounded(b, &mut steps);
        self.charge((allowed - steps) / STEPS_PER_UNIT)?;
        result.ok_or_else(|| {
            self.fuel = 0;
            self.budget_message()
        })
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
        m.send(&Value::Int(1)).unwrap();
        m.send(&Value::Int(1)).unwrap();
        assert!(
            m.send(&Value::Int(1))
                .unwrap_err()
                .contains("at most 2 messages")
        );
        // Array elements are charged at their real size, but their work at
        // one 24-byte slot each.
        let mut m = Meter::new(
            &VmConfig {
                instruction_budget: Some(1000),
                max_allocation_bytes: Some(1000),
                ..VmConfig::default()
            },
            1,
        );
        m.alloc_elems(100, 1).unwrap();
        assert_eq!((m.heap, m.used()), (900, 2400 / 64));
        assert!(m.alloc_elems(200, 8).unwrap_err().contains("memory limit"));
        let mut m = Meter::new(
            &VmConfig {
                instruction_budget: Some(2),
                ..VmConfig::default()
            },
            1,
        );
        let big = Value::array((0..100).map(Value::Int).collect());
        let copy = big.deep_clone();
        assert!(m.compare(&big, &big).unwrap(), "same object: free");
        assert!(
            m.compare(&big, &copy)
                .unwrap_err()
                .contains("budget exceeded")
        );
    }
}
