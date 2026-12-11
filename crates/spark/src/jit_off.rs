//! Stand-in for the native-code tier (`jit/`) in builds without it (the
//! `jit` feature disabled, or a CPU architecture Cranelift is not used on):
//! the same interface, doing nothing, so the interpreter needs no
//! conditional code besides the entry hook.

use crate::bytecode::Module;
use crate::vm::JitMode;
use std::marker::PhantomData;

/// The JIT tier is not part of this build.
pub(crate) const ENABLED: bool = false;

/// Heat units per call: never counted.
#[inline]
#[must_use]
pub(crate) fn call_step(_mode: JitMode) -> i32 {
    0
}

/// Back-edges between hotness polls: never.
#[inline]
#[must_use]
pub(crate) fn tick_interval(_mode: JitMode) -> i32 {
    i32::MAX
}

/// Per-module JIT state: empty.
pub(crate) struct JitState<C> {
    _host: PhantomData<fn(&mut C)>,
}

impl<C> JitState<C> {
    /// State for a module with `functions` functions.
    pub(crate) fn new(_functions: usize) -> Self {
        Self { _host: PhantomData }
    }

    /// Never asks the interpreter to poll.
    #[inline(always)]
    pub(crate) fn call_heat(&self, _func: usize, _step: i32) -> bool {
        false
    }

    /// Nothing runs as machine code.
    #[inline(always)]
    pub(crate) fn never_native(&self, _func: usize) -> bool {
        true
    }
}

/// No ahead-of-time code without the native-code tier.
pub(crate) fn attach_aot<C>(_module: &Module<C>) {}

/// Machine code never reads containers: there is none.
pub(crate) fn inline_containers() -> bool {
    false
}

/// Number of functions of `module` with machine code: none.
pub(crate) fn compiled_functions<C>(_module: &Module<C>) -> usize {
    0
}

/// Machine code bytes and IR instructions generated for `module`.
pub(crate) fn code_size<C>(_module: &Module<C>) -> (usize, usize) {
    (0, 0)
}

/// What the JIT did for `module`: nothing.
pub(crate) fn stats<C>(_module: &Module<C>) -> crate::bytecode::JitStats {
    crate::bytecode::JitStats::default()
}

/// Whether function `name` of `module` has machine code: never.
pub(crate) fn is_compiled<C>(_module: &Module<C>, _name: &str) -> bool {
    false
}
