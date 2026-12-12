//! The native-code tier: a method JIT that translates hot bytecode
//! functions to machine code with Cranelift.
//!
//! # Why
//!
//! The interpreter (`vm::interpret` and its fast loop) pays for every
//! instruction with a dispatch, a tag check per operand and a store of the
//! result to the register file in memory. On numeric code that is 5–15× the
//! cost of the arithmetic itself. Spark's bytecode is already specialized
//! by static type (`AddFloat`, `JumpUnlessLtIntImm`, ...), so a compiler can
//! keep plain values (numbers, bools, vectors, entity handles) in machine
//! registers, drop the dispatch and the tag checks, and call functions
//! natively. That is what this module does, without giving up any of the
//! interpreter's guarantees.
//!
//! # Contract (see `docs/spark/jit.md` for the full design)
//!
//! * **The interpreter stays the reference.** Machine code only runs
//!   instructions whose semantics it reproduces bit for bit; everything
//!   else is executed by safe Rust helpers that mirror the interpreter
//!   ([`step`]), and anything rare or failing *deoptimizes*: the machine code
//!   writes its live register values back to the VM's register file, every
//!   native frame on the stack turns itself into an interpreter frame, and
//!   the interpreter re-executes the instruction with full semantics (fault
//!   messages, stack traces and budget accounting stay in one place).
//! * **Exact metering.** The instruction budget is charged per straight-line
//!   segment and the unexecuted rest is given back on a side exit, so
//!   `Vm::last_instruction_count` and the instruction at which the budget
//!   runs out are identical to the interpreter's.
//! * **Memory safety does not depend on the type checker.** Every value the
//!   machine code loads from memory it did not just write itself (function
//!   parameters at an interpreter entry, globals, helper and call results)
//!   is guarded by a tag check that deoptimizes on mismatch. Heap values
//!   (strings, arrays, maps, structs, enums) are never dereferenced by
//!   machine code: they stay in the register file and are only touched by
//!   safe Rust helpers.
//! * **`unsafe` lives here only** (`#![allow(unsafe_code)]` below): calling
//!   generated code, and the helpers turning the raw pointers it passes back
//!   into references. Every block states its invariants.
//!
//! Tiering: functions start cold in the interpreter, which counts calls and
//! loop back-edges ([`JitState::call_heat`], the fast loop's tick counter).
//! A hot function is compiled once ([`translate`]); the interpreter then
//! enters it at its first instruction or, for a long-running loop, at a loop
//! header (on-stack replacement). Functions that cannot be compiled, or
//! keep deoptimizing, stay in the interpreter for good.

#![allow(unsafe_code)]

mod analysis;
pub(crate) mod aot;
mod ctx;
mod helpers;
mod layout;
mod stack;
mod step;
mod translate;

use crate::bytecode::Module;
use crate::meter::Meter;
use crate::rng::Rng;
use crate::value::Value;
use crate::vm::{Frame, JitMode, Message, OutputBuffer};
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;

pub(crate) use ctx::JitCtx;

/// The JIT tier is compiled into this build.
pub(crate) const ENABLED: bool = true;

/// Heat a function starts with in [`JitMode::Auto`]: calls cost one unit,
/// loop back-edges one unit each (counted in batches of [`TICKS_AUTO`]).
const HOT: i32 = 400;

/// Estimated fixed cost of compiling a function, in
/// [`analysis::COST_UNIT`]s: about 250 µs (Cranelift's per-function work,
/// the host-entry wrapper, code memory), measured on an i9-10900KF by
/// compiling 200 functions of 10 to 650 instructions.
const COMPILE_FIXED: i64 = 500_000;

/// Estimated compile cost per bytecode instruction, in
/// [`analysis::COST_UNIT`]s (about 1.3 µs).
const COMPILE_PER_INSTR: i64 = 2_600;

/// Loop back-edges between two hotness polls of the fast loop in
/// [`JitMode::Auto`].
pub(crate) const TICKS_AUTO: i32 = 64;

/// Heat cost of one call in [`JitMode::Eager`]: compile on the first call.
const EAGER_STEP: i32 = 1 << 30;

/// Side exits (other than faults and soft exits, see `ctx::SOFT_LIMIT`)
/// after which a function is abandoned to the interpreter for good. The
/// counts are halved every [`DEOPT_DECAY`] instructions run as machine
/// code, so a function is abandoned only if it leaves machine code more
/// often than about once per 30 000 instructions (where the cost of
/// leaving and re-entering outweighs what machine code saves), not if it
/// does so now and then over a long session.
const DEOPT_LIMIT: u32 = 64;

/// Instructions run as machine code between two halvings of the
/// side-exit counts.
const DEOPT_DECAY: u64 = 1 << 20;

/// Analysis work units ([`analysis::Work`]) one module may spend over its
/// lifetime, refused functions included. With [`analysis::FN_WORK`] per
/// function and the IR budgets of `translate` (`MAX_IR`, `MODULE_IR`),
/// this bounds the compile work a script can cause (see "Compile budget"
/// in `docs/spark/jit.md`).
const MODULE_WORK: u64 = 50_000_000;

/// Largest register limit (`VmConfig::max_registers`) for which machine
/// code calls interpreted functions itself (nested runs, see
/// `helpers::jit_call_interp`): their register stack is reserved up to
/// this many slots plus one window (about 100 MB of address space, not
/// memory). With a larger limit such calls leave machine code instead.
const MAX_NEST_REGS: usize = 1 << 22;

/// Heat units to subtract per call into `func` in `mode` (0: no counting).
#[inline]
#[must_use]
pub(crate) fn call_step(mode: JitMode) -> i32 {
    match mode {
        JitMode::Off => 0,
        JitMode::Auto => 1,
        JitMode::Eager => EAGER_STEP,
    }
}

/// Back-edges between hotness polls in `mode` (`i32::MAX`: never).
#[inline]
#[must_use]
pub(crate) fn tick_interval(mode: JitMode) -> i32 {
    match mode {
        JitMode::Off => i32::MAX,
        JitMode::Auto => TICKS_AUTO,
        JitMode::Eager => 1,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// Not compiled (yet).
    Cold,
    /// Machine code exists and may be entered.
    Compiled,
    /// Cannot be compiled, or abandoned: interpreter only.
    Failed,
}

/// Per-function tiering state.
/// What the interpreter reads of a function on every call and loop poll
/// ([`JitState::call_heat`], [`JitState::never_native`]): kept dense,
/// and the only per-function state allocated with the module.
struct FnHot {
    /// Counts down to compilation; stays at or below 0 once compiled so the
    /// interpreter keeps polling (and entering) the function.
    heat: Cell<i32>,
    status: Cell<Status>,
    /// Machine code has called the function while it had none (a nested
    /// interpreter run, see [`JitState::note_native_caller`]): compile it
    /// as soon as it is hot, without waiting for it to pay off on its own.
    native_caller: Cell<bool>,
}

/// The rest of a function's JIT state, allocated for all functions of the
/// module when the first one gets hot ([`JitState::lazy`]).
struct FnState {
    /// Address of the host-entry wrapper (see [`translate`]).
    host_entry: Cell<usize>,
    /// Bytecode pcs of the entry points, by entry id - 1 (pc 0 first, then
    /// loop headers).
    entries: RefCell<Box<[u32]>>,
    /// Side exits so far (see [`DEOPT_LIMIT`]).
    deopts: Cell<u32>,
    /// Whether compiling pays off ([`JitState::profitable`]), once known.
    profit: Cell<Profit>,
    /// The analysis [`JitState::profitable`] made for the function itself
    /// (not for callees it looked into), kept for its compilation so the
    /// function is analysed once.
    analysis: RefCell<Option<Box<analysis::Analysis>>>,
    /// Native stack bytes one activation of the machine code takes (its
    /// frame, return address and stack arguments), once compiled.
    frame: Cell<usize>,
    /// The estimated gain per call, or per loop iteration of a function
    /// with loops, in [`analysis::COST_UNIT`]s, once
    /// [`JitState::profitable`] knows it.
    gain: Cell<i64>,
    /// [`JitState::pays_off`] already looked at the function: 1 as an
    /// interpreted callee, 2 as one machine code calls.
    deferred: Cell<u8>,
}

/// Memo of [`JitState::profitable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profit {
    Unknown,
    /// Being decided (a call cycle): assumed profitable.
    Visiting,
    Yes,
    No,
}

/// Call-graph depth up to which [`JitState::profitable`] looks into callees;
/// deeper ones are assumed profitable (bounds the recursion).
const PROFIT_DEPTH: u32 = 24;

/// The JIT state of one [`Module`]: hotness counters, compiled code and the
/// code memory (released when the module is dropped).
pub(crate) struct JitState<C> {
    hot: Box<[FnHot]>,
    /// Everything else per function, made when a function first gets hot:
    /// a module that never runs machine code (`SPARK_JIT=0`, or no hot
    /// code) keeps 8 bytes per function.
    lazy: std::cell::OnceCell<Lazy>,
    backend: RefCell<Option<translate::Backend>>,
    /// The backend could not be created (unsupported CPU): never compile.
    broken: Cell<bool>,
    /// The last VM to enter ran in [`JitMode::Eager`]: compile everything,
    /// profitable or not (so tests push every function through the JIT).
    eager: Cell<bool>,
    /// Native runs started, and how many of them ended in a side exit
    /// (`SPARK_JIT_DUMP` prints them when the module is dropped).
    entries: Cell<u64>,
    exits: Cell<u64>,
    /// Instructions run as machine code since the side-exit counts were
    /// last halved (see [`DEOPT_DECAY`]).
    work: Cell<u64>,
    /// Analysis work spent so far (see [`MODULE_WORK`]).
    analysis_work: Cell<u64>,
    /// Functions refused (not profitable, too large, budget spent).
    refused: Cell<u32>,
    /// Compiles put off by [`JitState::pays_off`].
    deferred: Cell<u32>,
    /// Functions the analysis accepted that then failed to translate:
    /// always a JIT bug (tests assert that it stays 0).
    failures: Cell<u32>,
    /// Functions abandoned after repeated side exits.
    abandoned: Cell<u32>,
    /// Calls machine code made to functions without machine code through
    /// the interpreter (`helpers::jit_call_interp`).
    pub(super) nested_calls: Cell<u64>,
    /// Side exits at a native call because the callee had no machine code
    /// and could not be run nested.
    call_exits: Cell<u64>,
    /// With `SPARK_JIT_DUMP`: side exits by (function, pc, soft reason),
    /// printed when the module is dropped.
    exit_sites: RefCell<std::collections::BTreeMap<(String, u32, u8), u64>>,
    /// Loop entries into hoisted copies and fallbacks to plain copies
    /// (summed from `JitCtx::loop_counts`).
    loop_counts: [Cell<u64>; 2],
    /// The most registers any function of the module uses (bounds how far
    /// one native call can move the register window, see [`enter`]).
    max_frame_regs: std::cell::OnceCell<usize>,
    /// Per function: whether calls to it leave no new heap value in the
    /// register stack and how much fuel they can spend
    /// (`analysis::Callees`), computed when first needed.
    callees: std::cell::OnceCell<analysis::Callees>,
    /// Some compiled function calls a function other than itself: machine
    /// code may then call a function without machine code through a
    /// nested interpreter run, which needs the register stack reserved
    /// (see [`enter`]). Until then no native run reserves it.
    calls_others: Cell<bool>,
    /// Helper table of attached ahead-of-time code (`aot::helper_table`),
    /// set when a library's code is attached ([`JitState::attach_aot`]).
    aot: std::cell::OnceCell<Box<[usize]>>,
    _host: PhantomData<fn(&mut C)>,
}

/// The per-function state made lazily (see [`JitState::lazy`]).
struct Lazy {
    funcs: Box<[FnState]>,
    /// Internal entry address of each function's machine code (0: none).
    /// Machine code calls through this table, so its address must stay
    /// fixed for the module's lifetime (it is a boxed slice, made once).
    table: Box<[Cell<usize>]>,
}

impl<C> JitState<C> {
    /// Fresh state for a module with `functions` functions.
    pub(crate) fn new(functions: usize) -> Self {
        Self {
            hot: (0..functions)
                .map(|_| FnHot {
                    heat: Cell::new(HOT),
                    status: Cell::new(Status::Cold),
                    native_caller: Cell::new(false),
                })
                .collect(),
            lazy: std::cell::OnceCell::new(),
            backend: RefCell::new(None),
            broken: Cell::new(false),
            eager: Cell::new(false),
            entries: Cell::new(0),
            exits: Cell::new(0),
            work: Cell::new(0),
            analysis_work: Cell::new(0),
            refused: Cell::new(0),
            deferred: Cell::new(0),
            failures: Cell::new(0),
            abandoned: Cell::new(0),
            nested_calls: Cell::new(0),
            call_exits: Cell::new(0),
            exit_sites: RefCell::new(std::collections::BTreeMap::new()),
            loop_counts: [Cell::new(0), Cell::new(0)],
            max_frame_regs: std::cell::OnceCell::new(),
            callees: std::cell::OnceCell::new(),
            calls_others: Cell::new(false),
            aot: std::cell::OnceCell::new(),
            _host: PhantomData,
        }
    }

    /// The lazily made per-function state.
    fn lazy(&self) -> &Lazy {
        self.lazy.get_or_init(|| {
            let n = self.hot.len();
            Lazy {
                funcs: (0..n)
                    .map(|_| FnState {
                        host_entry: Cell::new(0),
                        entries: RefCell::new(Box::new([])),
                        deopts: Cell::new(0),
                        profit: Cell::new(Profit::Unknown),
                        analysis: RefCell::new(None),
                        frame: Cell::new(0),
                        gain: Cell::new(0),
                        deferred: Cell::new(0),
                    })
                    .collect(),
                table: (0..n).map(|_| Cell::new(0)).collect(),
            }
        })
    }

    /// The helper table ahead-of-time code calls through (null without
    /// attached code).
    fn aot_helpers(&self) -> *const usize {
        self.aot.get().map_or(std::ptr::null(), |t| t.as_ptr())
    }

    /// Whether the module runs ahead-of-time compiled code.
    pub(crate) fn is_aot(&self) -> bool {
        self.aot.get().is_some()
    }

    /// Attaches the ahead-of-time code `funcs` (from a loaded library,
    /// checked against `module` by `aot::attach`): those functions are
    /// compiled from the start, every other one stays interpreted (the
    /// library's code calls them through the interpreter, and they were
    /// left out because the JIT would refuse them or gain nothing).
    pub(super) fn attach_aot(
        &self,
        module: &Module<C>,
        funcs: &[aot::FnCode],
        helpers: Box<[usize]>,
    ) {
        if self.aot.set(helpers).is_err() {
            return;
        }
        for h in &self.hot {
            h.status.set(Status::Failed);
            h.heat.set(i32::MAX);
        }
        let lazy = self.lazy();
        for fc in funcs {
            let (Some(h), Some(fs)) = (self.hot.get(fc.func), lazy.funcs.get(fc.func)) else {
                continue;
            };
            fs.host_entry.set(fc.host_entry);
            *fs.entries.borrow_mut() = fc.entries.clone();
            fs.frame.set(aot::FRAME);
            fs.profit.set(Profit::Yes);
            h.status.set(Status::Compiled);
            h.heat.set(0);
            if module.functions.get(fc.func).is_some_and(|f| {
                f.code.iter().any(
                    |i| matches!(i, crate::bytecode::Instr::Call { func: c, .. } if usize::from(*c) != fc.func),
                )
            }) {
                self.calls_others.set(true);
            }
        }
        // Nothing is compiled at run time for this module.
        self.broken.set(true);
    }

    /// Function `func`'s state (both parts), if it exists.
    fn state(&self, func: usize) -> Option<(&FnHot, &FnState)> {
        let h = self.hot.get(func)?;
        Some((h, self.lazy().funcs.get(func)?))
    }

    /// Counts a call of `func` made by the interpreter; `true` when the
    /// interpreter should poll the JIT ([`enter`]) for it: the function is
    /// hot or compiled.
    #[inline(always)]
    pub(crate) fn call_heat(&self, func: usize, step: i32) -> bool {
        match self.hot.get(func) {
            Some(fs) => {
                let h = fs.heat.get().wrapping_sub(step);
                fs.heat.set(h);
                h <= 0
            }
            None => false,
        }
    }

    /// Whether `func` was refused or abandoned: it never runs as machine
    /// code again, so polling its loops is pointless. Polls leave the
    /// interpreter's fast loop; the fast loop skips them for such a
    /// function (one check per batch of back-edges).
    #[inline]
    pub(crate) fn never_native(&self, func: usize) -> bool {
        self.hot
            .get(func)
            .is_some_and(|fs| fs.status.get() == Status::Failed)
    }

    /// Number of functions with machine code (for tests and statistics).
    pub(crate) fn compiled_count(&self) -> usize {
        self.hot
            .iter()
            .filter(|f| f.status.get() == Status::Compiled)
            .count()
    }

    /// Stops entering `func` (too many side exits): its callers' native
    /// calls deoptimize from now on and the interpreter runs it.
    fn abandon(&self, func: usize) {
        if let Some(fs) = self.hot.get(func) {
            log::debug!("spark jit: abandoning function #{func} after repeated side exits");
            if fs.status.get() == Status::Compiled {
                self.abandoned.set(self.abandoned.get() + 1);
            }
            fs.status.set(Status::Failed);
            fs.heat.set(i32::MAX);
        }
        if let Some(slot) = self.lazy.get().and_then(|l| l.table.get(func)) {
            slot.set(0);
        }
    }
}

impl<C> JitState<C> {
    /// The most registers a function of `module` uses.
    fn max_frame_regs(&self, module: &Module<C>) -> usize {
        *self.max_frame_regs.get_or_init(|| {
            module
                .functions
                .iter()
                .map(|f| f.num_regs as usize)
                .max()
                .unwrap_or(0)
                .max(1)
        })
    }

    /// Whether a call to `func` leaves no new heap value in the register
    /// stack (see `analysis::heap_free_calls`).
    pub(super) fn heap_free_call(&self, module: &Module<C>, func: usize) -> bool {
        self.callees
            .get_or_init(|| analysis::Callees::of(module))
            .heap_free
            .get(func)
            .copied()
            .unwrap_or(false)
    }

    /// Analyses `func` within what is left of the module's analysis
    /// budget, and charges what the analysis spent (also when it refuses).
    fn analyze(&self, module: &Module<C>, func: usize) -> Result<analysis::Analysis, String> {
        let left = MODULE_WORK.saturating_sub(self.analysis_work.get());
        if left == 0 {
            return Err("module compile budget spent".to_string());
        }
        let mut work = analysis::Work::new(left.min(analysis::FN_WORK));
        let callees = self.callees.get_or_init(|| analysis::Callees::of(module));
        let r = analysis::analyze(module, func, layout::layout().is_some(), callees, &mut work);
        self.analysis_work
            .set(self.analysis_work.get().saturating_add(work.used()));
        r
    }

    /// Whether machine code for `func` is expected to beat the interpreter:
    /// its loops are mostly inline machine code rather than helper calls
    /// ([`analysis::Profile`]), counting each call to a function that will
    /// not be compiled itself at the cost of a nested interpreter run
    /// (machine code calls such functions without leaving, see
    /// `helpers::jit_call_interp`). Callees are judged the same way,
    /// recursively (cycles, and callees deeper than [`PROFIT_DEPTH`], are
    /// assumed to compile). Always `true` in [`JitMode::Eager`].
    fn profitable(&self, module: &Module<C>, func: usize, depth: u32) -> bool {
        if self.eager.get() {
            return true;
        }
        let Some((hs, fs)) = self.state(func) else {
            return false;
        };
        match fs.profit.get() {
            Profit::Yes | Profit::Visiting => return true,
            Profit::No => return false,
            Profit::Unknown if depth > PROFIT_DEPTH => return true,
            Profit::Unknown => {}
        }
        // A function already refused or abandoned will not be compiled.
        if hs.status.get() == Status::Failed {
            fs.profit.set(Profit::No);
            return false;
        }
        fs.profit.set(Profit::Visiting);
        let (yes, profile, gain) = match self.analyze(module, func) {
            Ok(a) => {
                let p = a.profile.clone();
                let gain = p.gain_with(|c| self.profitable(module, usize::from(c), depth + 1));
                let yes = gain > 0;
                if yes && depth == 0 {
                    *fs.analysis.borrow_mut() = Some(Box::new(a));
                }
                (yes, p, gain)
            }
            Err(_) => (false, analysis::Profile::default(), 0),
        };
        fs.gain.set(gain);
        if translate::dump_enabled() {
            let name = module.functions.get(func).map_or("?", |f| &*f.name);
            eprintln!(
                "spark jit: `{name}` profitable: {yes} ({} native, {} helper instructions in loops, estimated gain {} x {}, {} with calls to interpreted functions)",
                profile.native,
                profile.helper,
                profile.gain,
                analysis::COST_UNIT,
                gain
            );
        }
        fs.profit.set(if yes { Profit::Yes } else { Profit::No });
        yes
    }

    /// Whether `func`, hot for the first time in [`JitMode::Auto`], should
    /// be compiled now. Compiling costs about [`COMPILE_FIXED`] plus
    /// [`COMPILE_PER_INSTR`] per bytecode instruction, which a function
    /// gaining little per call or loop iteration (a tiny leaf, a short
    /// loop body) earns back only after tens of thousands of them: such a
    /// function first runs interpreted until the time it would have saved
    /// so far (heat spent, which counts calls and loop iterations, times
    /// its estimated gain per call or iteration) matches the compile cost,
    /// the break-even rule of "ski rental" (it never loses more than twice
    /// what the better choice in hindsight would have). `false` sets the
    /// heat still to go; the next time it runs out the function is
    /// compiled. A function machine code calls also saves the nested
    /// interpreter run each such call costs (see
    /// [`JitState::note_native_caller`]), so it breaks even sooner.
    /// Unprofitable functions answer `true` (refused by
    /// [`JitState::ensure_compiled`]).
    fn pays_off(&self, module: &Module<C>, func: usize) -> bool {
        let Some((hs, fs)) = self.state(func) else {
            return true;
        };
        let stage = if hs.native_caller.get() { 2 } else { 1 };
        if fs.deferred.get() >= stage || self.broken.get() {
            return true;
        }
        fs.deferred.set(stage);
        if !self.profitable(module, func, 0) {
            return true;
        }
        let len = module.functions.get(func).map_or(0, |f| f.code.len()) as i64;
        let cost = COMPILE_FIXED.saturating_add(COMPILE_PER_INSTR.saturating_mul(len));
        let gain = fs.gain.get();
        if gain <= 0 {
            return true;
        }
        let nested = if stage == 2 {
            analysis::Saving::Call as i64 - analysis::Saving::Nested as i64
        } else {
            0
        };
        let more = (cost / (gain + nested)).saturating_sub(i64::from(HOT));
        if more <= 0 {
            return true;
        }
        hs.heat.set(i32::try_from(more).unwrap_or(i32::MAX));
        self.deferred.set(self.deferred.get() + 1);
        false
    }

    /// Machine code called `func`, which has none, through a nested
    /// interpreter run (about 50 ns more than an interpreted call): if
    /// [`JitState::pays_off`] deferred it as an interpreted callee, it is
    /// looked at again within `HOT` calls, as one machine code calls.
    pub(crate) fn note_native_caller(&self, func: usize) {
        if let Some(hs) = self.hot.get(func)
            && !hs.native_caller.replace(true)
            && hs.status.get() == Status::Cold
        {
            hs.heat.set(hs.heat.get().min(HOT));
        }
    }

    /// Compiles `func` unless that was tried before; `true` if machine code
    /// exists afterwards.
    fn ensure_compiled(&self, module: &Module<C>, func: usize) -> bool {
        let Some((hs, fs)) = self.state(func) else {
            return false;
        };
        match hs.status.get() {
            Status::Compiled => return true,
            Status::Failed => return false,
            Status::Cold => {}
        }
        if self.broken.get() || !self.profitable(module, func, 0) {
            self.refused.set(self.refused.get() + 1);
            hs.status.set(Status::Failed);
            hs.heat.set(i32::MAX);
            fs.analysis.borrow_mut().take();
            return false;
        }
        let Ok(mut backend) = self.backend.try_borrow_mut() else {
            return false;
        };
        if backend.is_none() {
            // Any failure, a panic included (e.g. a code-memory primitive
            // the platform refuses), leaves the module interpreted.
            let made = std::panic::catch_unwind(translate::Backend::new)
                .unwrap_or_else(|_| Err("backend initialisation panicked".to_string()));
            match made {
                Ok(b) => *backend = Some(b),
                Err(e) => {
                    log::debug!("spark jit: disabled ({e})");
                    self.broken.set(true);
                    hs.status.set(Status::Failed);
                    return false;
                }
            }
        }
        let Some(be) = backend.as_mut() else {
            return false;
        };
        if be.broken {
            // Retired after an earlier failure (already counted).
            self.broken.set(true);
            hs.status.set(Status::Failed);
            hs.heat.set(i32::MAX);
            return false;
        }
        let helpers = helpers::Helpers::new::<C>();
        let cached = fs.analysis.borrow_mut().take();
        let an = match cached {
            Some(a) => Ok(*a),
            None => self.analyze(module, func),
        };
        // A panic in Cranelift (or here) leaves the backend in an unknown
        // state: it is retired, and the function stays interpreted.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &an {
            Ok(an) => translate::compile(be, module, func, an, &helpers),
            Err(e) => Err(translate::Refusal::Limit(e.clone())),
        }))
        .unwrap_or_else(|_| Err(translate::Refusal::Backend("compiler panicked".to_string())));
        if let Err(translate::Refusal::Backend(e)) = &r {
            log::debug!("spark jit: disabled for this module ({e})");
            be.broken = true;
            self.broken.set(true);
        }
        match r {
            Ok(code) => {
                if let Some(slot) = self.lazy().table.get(func) {
                    slot.set(code.internal);
                }
                fs.host_entry.set(code.host_entry);
                fs.frame.set(code.frame);
                if module.functions.get(func).is_some_and(|f| {
                    f.code.iter().any(
                        |i| matches!(i, crate::bytecode::Instr::Call { func: c, .. } if usize::from(*c) != func),
                    )
                }) {
                    self.calls_others.set(true);
                }
                *fs.entries.borrow_mut() = code.entries.into_boxed_slice();
                hs.status.set(Status::Compiled);
                hs.heat.set(0);
                true
            }
            Err(e) => {
                let name = module.functions.get(func).map_or("?", |f| &*f.name);
                let e = match e {
                    translate::Refusal::Limit(e) => {
                        self.refused.set(self.refused.get() + 1);
                        e
                    }
                    // The analysis accepted the function, so failing to
                    // translate it is a bug: loud in logs and counted
                    // (`JitStats::translation_failures`, asserted 0 by the
                    // tests). Its callers keep their machine code; their
                    // native calls to it leave machine code softly, and
                    // only frequent ones lead to abandoning the caller.
                    translate::Refusal::BigFrame => {
                        self.failures.set(self.failures.get() + 1);
                        "frame size unresolved".to_string()
                    }
                    translate::Refusal::Function(e) | translate::Refusal::Backend(e) => {
                        self.failures.set(self.failures.get() + 1);
                        log::warn!("spark jit: failed to translate `{name}` (#{func}): {e}");
                        debug_assert!(
                            std::env::var_os("SPARK_JIT_ALLOW_FAILURES").is_some(),
                            "spark jit: failed to translate `{name}` (#{func}): {e}"
                        );
                        e
                    }
                };
                log::debug!("spark jit: not compiling `{name}` (#{func}): {e}");
                if translate::dump_enabled() {
                    eprintln!("spark jit: not compiling `{name}` (#{func}): {e}");
                }
                hs.status.set(Status::Failed);
                hs.heat.set(i32::MAX);
                false
            }
        }
    }
}

impl<C> Drop for JitState<C> {
    fn drop(&mut self) {
        if let Some(be) = self.backend.get_mut().take() {
            if translate::dump_enabled() {
                eprintln!(
                    "spark jit: {} functions compiled ({} bytes), {} native runs, {} side exits",
                    self.compiled_count(),
                    be.code_bytes,
                    self.entries.get(),
                    self.exits.get()
                );
                let mut sites: Vec<_> = self
                    .exit_sites
                    .borrow()
                    .iter()
                    .map(|(k, v)| (*v, k.clone()))
                    .collect();
                sites.sort_unstable_by(|a, b| b.cmp(a));
                for (n, (func, pc, soft)) in sites.iter().take(20) {
                    eprintln!("spark jit:   {n} exits at `{func}` pc {pc} (soft {soft})");
                }
            }
            // SAFETY: the module owning this state is being dropped, so no
            // interpreter call can be running its code: the interpreter
            // borrows the module for the whole call, and machine code only
            // runs inside such a call. No function pointer into this code
            // memory survives the module (the table and entries are part of
            // this state).
            unsafe { be.free() };
        }
    }
}

/// Everything [`enter`] needs from the interpreter: the VM state machine
/// code and its helpers work on. The references are turned into raw
/// pointers for the duration of the native call and not used meanwhile.
pub(crate) struct Entry<'a, 'm, C> {
    pub module: &'m Module<C>,
    pub regs: &'a mut Vec<Value>,
    pub frames: &'a mut Vec<Frame>,
    pub globals: &'a mut [Value],
    pub ctx: &'a mut C,
    pub meter: &'a mut Meter,
    pub rng: &'a mut Rng,
    pub print_handler: &'a mut Option<Box<dyn FnMut(&str)>>,
    pub output: &'a mut OutputBuffer,
    pub outbox: &'a mut Vec<Message>,
    /// The running instance's coroutines (`start`, `stop`).
    pub co: &'a mut crate::coroutine::CoTable,
    pub self_entity: u64,
    /// Frames the interpreter may still push on top of `frames`.
    pub max_depth: usize,
    /// The VM's `max_call_depth` (the limit as reported).
    pub call_depth_max: usize,
    pub max_regs: usize,
    pub mode: JitMode,
    /// Inside a write-back sequence (see `critical` in the interpreter).
    pub critical: &'a mut bool,
    /// Allocation fault deferred to the end of the write-back sequence.
    pub deferred: &'a mut Option<String>,
}

/// What happened in [`enter`].
pub(crate) enum Outcome {
    /// No machine code for this position: keep interpreting.
    NotEntered,
    /// The function the machine code was entered in returned `value` (its
    /// frame is already released); `fuel` is the remaining budget.
    Returned { value: Value, fuel: u64 },
    /// The machine code left at `pc` of `func` (frame at register `base`):
    /// the interpreter's frame stack has been rebuilt, and execution
    /// continues there, raising `fault` first if it is set (the position
    /// is then past the faulting instruction, like the interpreter's own
    /// faults).
    Exited {
        func: u32,
        pc: usize,
        base: usize,
        fuel: u64,
        fault: Option<String>,
    },
}

/// Polls the JIT at the interpreter position (`cur`, `pc`, frame `base`):
/// counts heat, compiles the function when it becomes hot, and runs its
/// machine code if there is an entry point at `pc`. `osr` marks a poll
/// from loop back-edges (adds a batch of heat instead of one call).
#[allow(clippy::too_many_lines)]
pub(crate) fn enter<C>(
    e: Entry<'_, '_, C>,
    cur: u32,
    pc: usize,
    base: usize,
    budget: u64,
    osr: bool,
) -> Outcome {
    let module = e.module;
    let st = &module.jit;
    let fidx = cur as usize;
    let Some(hs) = st.hot.get(fidx) else {
        return Outcome::NotEntered;
    };
    match hs.status.get() {
        Status::Failed => {
            hs.heat.set(i32::MAX);
            return Outcome::NotEntered;
        }
        Status::Cold => {
            st.eager.set(e.mode == JitMode::Eager);
            let cost = match (e.mode, osr) {
                (JitMode::Off, _) => return Outcome::NotEntered,
                (JitMode::Eager, _) => EAGER_STEP,
                (JitMode::Auto, true) => TICKS_AUTO,
                (JitMode::Auto, false) => 1,
            };
            let h = hs.heat.get().saturating_sub(cost);
            hs.heat.set(h);
            if h > 0 {
                return Outcome::NotEntered;
            }
            if !stack::may_compile(stack::here(), false) {
                // Too little stack to compile, or a stack the platform
                // does not know (a fiber): try again after another round
                // of heat, not at every call.
                hs.heat.set(HOT);
                return Outcome::NotEntered;
            }
            if e.mode == JitMode::Auto && !st.pays_off(module, fidx) {
                return Outcome::NotEntered;
            }
            if !st.ensure_compiled(module, fidx) {
                return Outcome::NotEntered;
            }
        }
        Status::Compiled => hs.heat.set(0),
    }
    // (The rest of the state exists from here on: the function is hot.)
    let Some((_, fs)) = st.state(fidx) else {
        return Outcome::NotEntered;
    };
    let Ok(pc32) = u32::try_from(pc) else {
        return Outcome::NotEntered;
    };
    let Some(id) = fs.entries.borrow().iter().position(|&p| p == pc32) else {
        return Outcome::NotEntered;
    };
    let Some(f) = module.functions.get(fidx) else {
        return Outcome::NotEntered;
    };
    let host_entry = fs.host_entry.get();
    if host_entry == 0
        || e.globals.len() != module.globals.len()
        || base.saturating_add(f.num_regs as usize) > e.regs.len()
    {
        return Outcome::NotEntered;
    }

    let native_fuel = budget.min(i64::MAX as u64);
    let excess = budget - native_fuel;
    // Nested interpreter runs (calls from machine code to functions
    // without machine code) must never move the register stack: reserve
    // now, before any pointer into it exists, what the interpreter can
    // ever grow it to. Capacity is address space; pages are touched only
    // when the stack really grows (but on Windows, and under strict
    // overcommit, it is committed memory: so only once some compiled
    // function calls another function, the only way machine code reaches
    // a nested run; functions compiled during this run are compiled by
    // nested runs, so none can appear while `calls_others` is unset).
    let nest_cap = e.max_regs.checked_add(crate::vm::WINDOW);
    let nest = match nest_cap {
        Some(_) if !st.calls_others.get() => false,
        Some(cap) if e.max_regs <= MAX_NEST_REGS => {
            cap <= e.regs.capacity()
                || e.regs
                    .try_reserve_exact(cap.saturating_sub(e.regs.len()))
                    .is_ok()
        }
        _ => false,
    };
    let regs_len = e.regs.len();
    let limit = regs_len.min(e.max_regs);
    let regs_ptr = e.regs.as_mut_ptr();
    // (Made after `regs_ptr`: a pointer to the `Vec` itself, not to its
    // buffer, for nested runs.)
    let regs_vec: *mut Vec<Value> = &raw mut *e.regs;
    let depth_left = (e.max_depth as i64)
        .saturating_sub(1)
        .saturating_sub(e.frames.len() as i64);
    let here = stack::here();
    let Some(stack_floor) = stack::floor(here) else {
        // Too little stack left, or a foreign one: the interpreter runs
        // the function; polled again after a round of heat, not at every
        // call.
        hs.heat.set(HOT);
        return Outcome::NotEntered;
    };
    // One budget bounds every native call (see "Calls" in
    // `docs/spark/jit.md`): machine code only checks that the budget is
    // positive and passes one less to the callee, so it also bounds
    //
    // * the register window: each native call moves it up by at most
    //   `max_frame_regs` slots (`args <= num_regs`, checked by the
    //   translator) and the callee's frame takes at most that many, so
    //   `depth` more levels fit below `limit` if `(depth + 1) *
    //   max_frame_regs` slots do;
    // * the native stack: each level whose frame fits in
    //   `stack::FRAME_UNIT` takes at most that much, so `depth` more levels
    //   stay above the floor if `depth` units fit between the entered
    //   function's frame and the floor. Larger frames of functions that
    //   make calls check `sp >= floor + depth * FRAME_UNIT` in their
    //   prologue (`Tr::build`), which keeps this true below them.
    //
    // The interpreter's own depth is the budget plus `depth_bias` (for
    // nested interpreter runs). Running out of the budget before the
    // interpreter's limit is a soft exit: the interpreter makes the call
    // and machine code is entered again with a fresh budget.
    let max_frame = st.max_frame_regs(module);
    let regs_room = limit.saturating_sub(base) / max_frame;
    let stack_room = here
        .saturating_sub(stack_floor)
        .saturating_sub(stack::ENTRY_SLACK)
        .saturating_sub(fs.frame.get())
        / stack::FRAME_UNIT;
    let room = i64::try_from(regs_room.saturating_sub(1).min(stack_room)).unwrap_or(i64::MAX);
    let native_depth = depth_left.min(room);
    let depth_bias = depth_left - native_depth;
    let mut jctx = JitCtx {
        globals: e.globals.as_mut_ptr(),
        table: st.lazy().table.as_ptr().cast::<usize>(),
        aot_helpers: st.aot_helpers(),
        self_entity: e.self_entity,
        exit_pc: 0,
        exit_kind: 0,
        exit_base: std::ptr::null_mut(),
        exit_fuel: 0,
        exit_func: 0,
        critical: u8::from(*e.critical),
        exit_soft: 0,
        zero: 0,
        panicked: 0,
        stack_floor,
        scratch: [0; 4],
        loop_counts: [0; 2],
        ret: Value::Unit,
        regs_ptr,
        regs_len,
        regs_vec,
        depth_bias,
        nest,
        nest_limited: 0,
        max_regs: e.max_regs,
        call_depth_max: e.call_depth_max,
        mode: e.mode,
        globals_len: e.globals.len(),
        module: std::ptr::from_ref(module).cast(),
        host: std::ptr::from_mut(e.ctx).cast(),
        meter: std::ptr::from_mut(e.meter),
        rng: std::ptr::from_mut(e.rng),
        print_handler: std::ptr::from_mut(e.print_handler),
        output: std::ptr::from_mut(e.output),
        outbox: std::ptr::from_mut(e.outbox),
        co: std::ptr::from_mut(e.co),
        excess,
        deferred: e.deferred.take(),
        fault: None,
        unwind: Vec::new(),
        nested: Vec::new(),
        panic: None,
    };
    // `base + num_regs <= len` was checked above.
    let base_ptr = regs_ptr.wrapping_add(base);
    let entry_id = i64::try_from(id + 1).unwrap_or(0);
    st.entries.set(st.entries.get() + 1);
    // SAFETY: `host_entry` is the address of the host-entry wrapper that
    // `translate::compile` generated for `cur`, with exactly this
    // signature and the platform's C calling convention; its code memory
    // lives as long as `module`, which outlives this call. The wrapper and
    // everything it calls only access: `jctx` (alive for the call), the
    // frame `base..base + num_regs` of the register stack (checked above)
    // and the frames of native callees (within `limit`: bounded by the
    // depth budget `native_depth`, see above), the globals (`globals_len` matches
    // the module, so constant global indices validated at compile time are
    // in bounds), and the VM state behind the other pointers, through safe
    // helpers. None of the references those pointers were derived from is
    // used until the call returns, and the register stack is not resized
    // meanwhile (machine code deoptimizes instead of growing it).
    let r = unsafe {
        let entry: ctx::HostEntry = std::mem::transmute::<usize, ctx::HostEntry>(host_entry);
        entry(
            &raw mut jctx,
            base_ptr,
            native_fuel as i64,
            native_depth,
            entry_id,
        )
    };
    *e.critical = jctx.critical != 0;
    *e.deferred = jctx.deferred.take();
    st.loop_counts[0].set(st.loop_counts[0].get() + jctx.loop_counts[0]);
    st.loop_counts[1].set(st.loop_counts[1].get() + jctx.loop_counts[1]);
    let left = if r >= 0 { r } else { jctx.exit_fuel };
    let work = st.work.get() + (native_fuel as i64).saturating_sub(left).max(0) as u64;
    if work >= DEOPT_DECAY {
        for f in &st.lazy().funcs {
            f.deopts.set(f.deopts.get() / 2);
        }
        st.work.set(0);
    } else {
        st.work.set(work);
    }
    if r >= 0 {
        if let Some(payload) = jctx.panic.take() {
            std::panic::resume_unwind(payload);
        }
        let value = std::mem::take(&mut jctx.ret);
        return Outcome::Returned {
            value,
            fuel: (r as u64).saturating_add(excess),
        };
    }
    if let Some(payload) = jctx.panic.take() {
        // Not a side exit: the panic continues as in the interpreter.
        std::panic::resume_unwind(payload);
    }
    st.exits.set(st.exits.get() + 1);
    if translate::dump_enabled() {
        *st.exit_sites
            .borrow_mut()
            .entry((
                module
                    .functions
                    .get(jctx.exit_func as usize)
                    .map_or_else(String::new, |f| f.name.to_string()),
                jctx.exit_pc,
                jctx.exit_soft,
            ))
            .or_insert(0) += 1;
    }
    // A side exit: rebuild the interpreter's frames for the native callers
    // (each pushed its frame while unwinding, innermost first).
    e.frames.extend(jctx.unwind.drain(..).rev());
    e.frames.append(&mut jctx.nested);
    let fuel = u64::try_from(jctx.exit_fuel)
        .unwrap_or(0)
        .saturating_add(excess);
    let exit_base = (jctx.exit_base as usize).wrapping_sub(regs_ptr as usize) / size_of::<Value>();
    let fault = jctx.fault.take();
    let counts = match jctx.exit_soft {
        0 => true,
        // A native call to a function that is not compiled (yet): only
        // count it if the callee never will be.
        ctx::SOFT_NO_CODE => {
            st.call_exits.set(st.call_exits.get() + 1);
            jctx.nest_limited == 0
                && module
                    .functions
                    .get(jctx.exit_func as usize)
                    .and_then(|f| f.code.get(jctx.exit_pc as usize))
                    .is_some_and(|i| match i {
                        crate::bytecode::Instr::Call { func, .. } => st
                            .hot
                            .get(usize::from(*func))
                            .is_none_or(|c| c.status.get() == Status::Failed),
                        _ => true,
                    })
        }
        _ => false,
    };
    if jctx.exit_kind == ctx::EXIT_DEOPT
        && counts
        && let Some(xs) = st.lazy().funcs.get(jctx.exit_func as usize)
    {
        let n = xs.deopts.get() + 1;
        xs.deopts.set(n);
        if n > DEOPT_LIMIT {
            st.abandon(jctx.exit_func as usize);
        }
    }
    Outcome::Exited {
        func: jctx.exit_func,
        pc: jctx.exit_pc as usize,
        base: exit_base,
        fuel,
        fault,
    }
}

/// Attaches ahead-of-time code from a loaded library to a freshly
/// compiled `module`, if a library has code for it (see [`aot`]).
pub(crate) fn attach_aot<C>(module: &Module<C>) {
    aot::attach(module);
}

/// Whether machine code reads containers itself ([`layout::layout`]).
pub(crate) fn inline_containers() -> bool {
    layout::layout().is_some()
}

/// Number of functions of `module` with machine code.
pub(crate) fn compiled_functions<C>(module: &Module<C>) -> usize {
    module.jit.compiled_count()
}

/// What the JIT did for `module` so far.
pub(crate) fn stats<C>(module: &Module<C>) -> crate::bytecode::JitStats {
    let st = &module.jit;
    let (code_bytes, ir_instructions) = code_size(module);
    crate::bytecode::JitStats {
        compiled: st.compiled_count(),
        ahead_of_time: st.is_aot(),
        refused: st.refused.get() as usize,
        deferred: st.deferred.get() as usize,
        translation_failures: st.failures.get() as usize,
        abandoned: st.abandoned.get() as usize,
        analysis_work: st.analysis_work.get(),
        ir_instructions,
        code_bytes,
        native_runs: st.entries.get(),
        side_exits: st.exits.get(),
        interpreted_calls: st.nested_calls.get(),
        call_exits: st.call_exits.get(),
        fact_hits: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.fact_hits),
            Err(_) => 0,
        },
        hoisted_loops: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.hoisted_loops),
            Err(_) => 0,
        },
        versioned_loops: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.versioned_loops),
            Err(_) => 0,
        },
        facts_carried: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.facts_carried),
            Err(_) => 0,
        },
        hoisted_entries: st.loop_counts[0].get(),
        loop_fallbacks: st.loop_counts[1].get(),
        alloc_helpers: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.alloc_helpers),
            Err(_) => 0,
        },
        move_helpers: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.move_helpers),
            Err(_) => 0,
        },
        map_helpers: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.map_helpers),
            Err(_) => 0,
        },
        code_memory: match module.jit.backend.try_borrow() {
            Ok(b) => b.as_ref().map_or(0, |be| be.mem_bytes),
            Err(_) => 0,
        },
    }
}

/// Whether function `name` of `module` has machine code.
pub(crate) fn is_compiled<C>(module: &Module<C>, name: &str) -> bool {
    module
        .functions
        .iter()
        .position(|f| &*f.name == name)
        .and_then(|i| module.jit.hot.get(i))
        .is_some_and(|fs| fs.status.get() == Status::Compiled)
}

/// Machine code bytes and IR instructions generated for `module`.
pub(crate) fn code_size<C>(module: &Module<C>) -> (usize, usize) {
    match module.jit.backend.try_borrow() {
        Ok(b) => b.as_ref().map_or((0, 0), |be| (be.code_bytes, be.ir_total)),
        Err(_) => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use crate::{HostRegistry, Instance, JitMode, Value, Vm};
    use std::rc::Rc;

    /// A backend retired after a failed compile (or panic) compiles
    /// nothing more, and everything keeps running in the interpreter with
    /// the same results; functions compiled before keep their code.
    #[test]
    fn a_retired_backend_leaves_the_module_interpreted() {
        let src = "fn a(n: int) -> int {
    var s = 0
    for i in 0..n { s = (s + i * 7) % 1009 }
    return s
}
fn b(n: int) -> int {
    var s = 1
    for i in 0..n { s = (s * 3 + i) % 1013 }
    return s
}";
        let reg: HostRegistry<()> = HostRegistry::new();
        let module = Rc::new(crate::compile(src, "t.spark", &reg).unwrap());
        let call = |f: &str, mode: JitMode| {
            let mut vm = Vm::new();
            vm.config_mut().jit = mode;
            let mut inst = Instance::new(Rc::clone(&module), 1);
            inst.init_globals(&mut vm, &mut ()).unwrap();
            inst.call(&mut vm, f, &[Value::Int(500)], &mut ()).unwrap()
        };
        let want_b = call("b", JitMode::Off);
        call("a", JitMode::Eager);
        if module.jit_compiled_functions() == 0 {
            return; // no JIT on this machine
        }
        assert_eq!(module.jit_compiled_functions(), 1);
        if let Some(be) = module.jit.backend.borrow_mut().as_mut() {
            be.broken = true;
        }
        assert_eq!(call("b", JitMode::Eager), want_b);
        assert_eq!(module.jit_compiled_functions(), 1);
        assert!(module.jit.broken.get());
        call("a", JitMode::Eager);
    }

    /// Code over the per-function size budget is generated again without
    /// optimizations, and refused if still over: the function stays
    /// interpreted, with the same results. Unoptimized code generation
    /// (what a module switches to after a slow compile) computes the
    /// same as optimized code.
    #[test]
    fn code_budgets_replan_or_refuse_and_plain_code_agrees() {
        let src = "fn a(n: int) -> int {
    var s = 0
    for i in 0..n { s = (s + i * 7) % 1009 }
    return s
}
fn b(n: int) -> int {
    var s = 1.5
    var t = 0
    for i in 0..n {
        s = s * 0.75 + float(i % 7)
        if s > 3.0 { t += i } else { t -= 1 }
    }
    return t + int(s)
}
fn c(n: int) -> int {
    var s = 1
    for i in 0..n { s = (s * 3 + i) % 1013 }
    return s
}";
        let reg: HostRegistry<()> = HostRegistry::new();
        let module = Rc::new(crate::compile(src, "t.spark", &reg).unwrap());
        let call = |f: &str, mode: JitMode| {
            let mut vm = Vm::new();
            vm.config_mut().jit = mode;
            let mut inst = Instance::new(Rc::clone(&module), 1);
            inst.init_globals(&mut vm, &mut ()).unwrap();
            inst.call(&mut vm, f, &[Value::Int(500)], &mut ()).unwrap()
        };
        let want: Vec<Value> = ["a", "b", "c"]
            .iter()
            .map(|f| call(f, JitMode::Off))
            .collect();
        assert_eq!(call("a", JitMode::Eager), want[0]);
        if module.jit_compiled_functions() == 0 {
            return; // no JIT on this machine
        }
        let set = |cap: (usize, usize), plain: bool| {
            if let Some(be) = module.jit.backend.borrow_mut().as_mut() {
                be.code_cap = cap;
                be.plain = plain;
            }
        };
        let replans = || {
            module
                .jit
                .backend
                .borrow()
                .as_ref()
                .map_or(0, |be| be.replans)
        };
        // No room at all: replanned, then refused.
        set((0, 0), false);
        assert_eq!(call("b", JitMode::Eager), want[1]);
        assert!(!module.jit_is_compiled("b"));
        assert_eq!(replans(), 1);
        // Unoptimized from the start (no replanning): compiled, the same.
        set((super::translate::CODE_PER_IR, 1 << 20), true);
        assert_eq!(call("c", JitMode::Eager), want[2]);
        assert!(module.jit_is_compiled("c"));
        assert_eq!(replans(), 1);
        assert_eq!(call("c", JitMode::Eager), want[2]);
    }

    /// A panic caught in a helper without a result of its own ends the
    /// native run at once (the panic is resumed by `enter`): machine code
    /// does not keep running after it.
    #[test]
    fn a_panic_in_a_unit_helper_stops_machine_code_at_once() {
        let src = "var g = 0
fn inner(n: int) -> int {
    let s = str(n) + \"x\"
    return s.len()
}
fn outer(n: int) -> int {
    var t = 0
    for i in 0..n {
        t += inner(i)
        g += 1
    }
    return t
}";
        let reg: HostRegistry<()> = HostRegistry::new();
        let module = Rc::new(crate::compile(src, "t.spark", &reg).unwrap());
        let mut vm = Vm::new();
        vm.config_mut().jit = JitMode::Eager;
        let mut inst = Instance::new(Rc::clone(&module), 1);
        inst.init_globals(&mut vm, &mut ()).unwrap();
        // Warm up: both functions compiled, `inner` releases its string
        // through `jit_release` on every return.
        inst.call(&mut vm, "outer", &[Value::Int(3)], &mut ())
            .unwrap();
        if !module.jit_is_compiled("inner") || !module.jit_is_compiled("outer") {
            return; // no JIT on this machine
        }
        inst.set_global("g", Value::Int(0)).unwrap();
        let exits = module.jit_stats().side_exits;
        super::helpers::tests::PANIC_IN.with(|c| c.set(3));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            inst.call(&mut vm, "outer", &[Value::Int(100)], &mut ())
        }));
        super::helpers::tests::PANIC_IN.with(|c| c.set(0));
        assert!(r.is_err(), "the injected panic was not resumed");
        // Two iterations completed; the third panicked inside `inner`'s
        // return, before `g += 1`.
        assert_eq!(inst.get_global("g"), Some(&Value::Int(2)));
        // `outer` left at once, without becoming an interpreter frame: no
        // side exit was taken.
        assert_eq!(module.jit_stats().side_exits, exits);
    }

    /// The register stack is reserved for nested interpreter runs only
    /// once a compiled function calls a function other than itself; code
    /// memory is charged in whole pages per function and wrapper; a
    /// function with a large frame that makes calls is compiled with a
    /// stack check in its prologue rather than refused.
    #[test]
    fn reservation_code_memory_and_large_frames() {
        let mut locals = String::new();
        let mut sum = String::from("a");
        for i in 0..40 {
            locals.push_str(&format!("    let v{i} = a + {i}.25\n"));
            sum.push_str(&format!(" + v{i}"));
        }
        let src = format!(
            "fn fib(n: int) -> int {{ if n < 2 {{ return n }} return fib(n - 1) + fib(n - 2) }}
fn deep(n: int, a: float) -> float {{
    if n == 0 {{ return a }}
{locals}    return deep(n - 1, ({sum}) * 0.0001)
}}
fn leaf(n: int) -> int {{ return n * 2 }}
fn other(n: int) -> int {{ return leaf(n) + 1 }}"
        );
        let reg: HostRegistry<()> = HostRegistry::new();
        let module = Rc::new(crate::compile(&src, "t.spark", &reg).unwrap());
        let mut vm = Vm::new();
        vm.config_mut().jit = JitMode::Eager;
        let mut inst = Instance::new(Rc::clone(&module), 1);
        inst.init_globals(&mut vm, &mut ()).unwrap();
        let want = Value::Int(610);
        assert_eq!(
            inst.call(&mut vm, "fib", &[Value::Int(15)], &mut ())
                .unwrap(),
            want
        );
        if !module.jit_is_compiled("fib") {
            return; // no JIT on this machine
        }
        let st = module.jit_stats();
        let page = super::translate::page_size();
        assert!(st.code_bytes < page, "{st:?}");
        // `fib` (no globals to initialize): code and wrapper each.
        assert_eq!(st.code_memory, 2 * page, "{st:?}");
        assert!(
            vm.regs_capacity() < vm.config().max_registers,
            "{}",
            vm.regs_capacity()
        );
        // Self recursion with a frame larger than a frame unit.
        inst.call(
            &mut vm,
            "deep",
            &[Value::Int(50), Value::Float(1.0)],
            &mut (),
        )
        .unwrap();
        assert!(module.jit_is_compiled("deep"));
        let fidx = module
            .functions
            .iter()
            .position(|f| &*f.name == "deep")
            .unwrap();
        assert!(module.jit.lazy().funcs[fidx].frame.get() > super::stack::FRAME_UNIT);
        assert!(vm.regs_capacity() < vm.config().max_registers);
        // A call to another function: reserved from the next native run.
        inst.call(&mut vm, "other", &[Value::Int(5)], &mut ())
            .unwrap();
        assert!(module.jit_is_compiled("other"));
        inst.call(&mut vm, "other", &[Value::Int(5)], &mut ())
            .unwrap();
        assert!(vm.regs_capacity() >= vm.config().max_registers);
    }

    /// Per-function state beyond the heat counters exists only once a
    /// function got hot; the compiler contexts are released after a large
    /// function and kept after small ones.
    #[test]
    fn jit_state_is_lazy_and_large_compiles_release_the_contexts() {
        let mut big = String::from("fn big(d: int) -> int {\n");
        for i in 0..40 {
            big.push_str(&format!("    var a{i} = d + {i}\n"));
        }
        for j in 0..400 {
            big.push_str(&format!(
                "    a{} = a{} * 3 + a{} - {j}\n",
                j % 40,
                (j * 7 + 1) % 40,
                (j * 13 + 2) % 40
            ));
        }
        big.push_str("    return a0 + a39\n}\n");
        let src = format!("{big}fn small(n: int) -> int {{ return n * 2 + 1 }}");
        let reg: HostRegistry<()> = HostRegistry::new();
        let module = Rc::new(crate::compile(&src, "t.spark", &reg).unwrap());
        let call = |f: &str, mode: JitMode| {
            let mut vm = Vm::new();
            vm.config_mut().jit = mode;
            let mut inst = Instance::new(Rc::clone(&module), 1);
            inst.init_globals(&mut vm, &mut ()).unwrap();
            inst.call(&mut vm, f, &[Value::Int(3)], &mut ()).unwrap()
        };
        let want = call("big", JitMode::Off);
        call("small", JitMode::Off);
        assert!(module.jit.lazy.get().is_none());
        assert_eq!(call("small", JitMode::Eager), Value::Int(7));
        if !module.jit_is_compiled("small") {
            return; // no JIT on this machine
        }
        assert!(module.jit.lazy.get().is_some());
        let last_ir = || {
            module
                .jit
                .backend
                .borrow()
                .as_ref()
                .map_or(usize::MAX, |be| be.last_ir)
        };
        assert!(last_ir() > 0 && last_ir() <= super::translate::KEEP_CONTEXT_IR);
        assert_eq!(call("big", JitMode::Eager), want);
        assert!(module.jit_is_compiled("big"));
        assert!(module.jit_stats().ir_instructions > super::translate::KEEP_CONTEXT_IR);
        assert_eq!(last_ir(), 0);
    }

    fn call_a_off(module: &Rc<crate::Module<()>>) -> i64 {
        let mut vm = Vm::new();
        vm.config_mut().jit = JitMode::Off;
        let mut inst = Instance::new(Rc::clone(module), 1);
        inst.init_globals(&mut vm, &mut ()).unwrap();
        match inst.call(&mut vm, "a", &[Value::Int(50)], &mut ()).unwrap() {
            Value::Int(v) => v,
            v => panic!("{v:?}"),
        }
    }

    /// Once a module's analysis or IR budget is spent, further functions
    /// are refused at once, without any work charged.
    #[test]
    fn a_spent_module_budget_refuses_without_work() {
        let src = "fn a(n: int) -> int {
    var s = 0
    for i in 0..n { s = (s + i * 7) % 1009 }
    return s
}
fn b(n: int) -> int { return a(n) + 1 }
fn c(n: int) -> int { return b(n) + 1 }";
        let reg: HostRegistry<()> = HostRegistry::new();
        let module = Rc::new(crate::compile(src, "t.spark", &reg).unwrap());
        let call = |f: &str| {
            let mut vm = Vm::new();
            vm.config_mut().jit = JitMode::Eager;
            let mut inst = Instance::new(Rc::clone(&module), 1);
            inst.init_globals(&mut vm, &mut ()).unwrap();
            inst.call(&mut vm, f, &[Value::Int(50)], &mut ()).unwrap()
        };
        call("a");
        if module.jit_compiled_functions() == 0 {
            return; // no JIT on this machine
        }
        // IR budget spent: `b` is analysed, then refused before any IR.
        let ir = module.jit_code_size().1;
        if let Some(be) = module.jit.backend.borrow_mut().as_mut() {
            be.ir_total = super::translate::MODULE_IR;
        }
        assert_eq!(call("b"), Value::Int(call_a_off(&module) + 1));
        let st = module.jit_stats();
        assert_eq!((st.compiled, st.refused), (1, 1), "{st:?}");
        assert!(st.ir_instructions >= ir);
        // Analysis budget spent: `c` costs nothing at all.
        module.jit.analysis_work.set(super::MODULE_WORK);
        call("c");
        let st2 = module.jit_stats();
        assert_eq!((st2.compiled, st2.refused), (1, 2), "{st2:?}");
        assert_eq!(st2.analysis_work, super::MODULE_WORK);
        assert_eq!(st2.translation_failures, 0);
    }
}
