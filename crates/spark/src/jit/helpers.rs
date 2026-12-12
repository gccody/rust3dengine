//! The Rust functions machine code calls.
//!
//! Machine code passes raw pointers (the context block, a frame base, a
//! register slot); each helper turns them back into references for the
//! duration of the call and does the actual work in safe Rust ([`step`]
//! for whole instructions). The pointer invariants every helper relies on
//! are established by `jit::enter` and by the translator:
//!
//! * `ctx` points to the live [`JitCtx`] of the current native run; no
//!   reference to it exists while machine code runs.
//! * frame bases and slots point into the register stack described by
//!   `ctx.regs_ptr`/`ctx.regs_len` (helpers check this before building a
//!   slice), at a `Value` boundary, and hold initialized values;
//! * nothing else references the register stack, the globals or the VM
//!   state behind the context's pointers while machine code runs (the
//!   interpreter turned its references into these pointers and does not
//!   use them until the native call returns).
//!
//! Every pointer argument is checked again here before it is used (a frame
//! base or slot must be a `Value` boundary inside the register stack or
//! the globals, `retp` a register slot or the context's `ret`); a pointer
//! that fails the check means the translator is broken, and the process
//! is aborted deliberately ([`bad_pointer`]) rather than risking memory
//! corruption. Out-of-range register *indices* are faults.
//!
//! Helpers never unwind into machine code: panics (from host functions or
//! print handlers called by [`step`], or any other) are caught at every
//! helper boundary ([`guarded`], or `catch_unwind` directly), carried in
//! the context and resumed by `jit::enter` once the interpreter's state is
//! consistent again.

use super::ctx::{EXIT_FAULT, JitCtx};
use super::step::{self, St, Step};
use crate::bytecode::Module;
use crate::value::{Array, Value};
use crate::vm::{Frame, put};
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

/// Addresses of the helpers, as machine code calls them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Helpers {
    pub drop_slot: usize,
    pub step: usize,
    pub push_frame: usize,
    pub release: usize,
    pub ret_mem: usize,
    pub end_critical: usize,
    pub fmod: usize,
    pub get_field: usize,
    pub get_index: usize,
    pub set_index: usize,
    pub set_index_field: usize,
    pub call_host: usize,
    pub call_interp: usize,
    pub map_get: usize,
    pub map_has: usize,
    pub set_map: usize,
    pub for_map: usize,
    pub new_value: usize,
    pub push: usize,
    pub pop: usize,
    pub move_value: usize,
}

impl Helpers {
    /// The helpers for host type `C`.
    pub(super) fn new<C>() -> Self {
        Self {
            drop_slot: jit_drop_slot as *const () as usize,
            step: jit_step::<C> as *const () as usize,
            push_frame: jit_push_frame as *const () as usize,
            release: jit_release as *const () as usize,
            ret_mem: jit_ret_mem as *const () as usize,
            end_critical: jit_end_critical as *const () as usize,
            fmod: jit_fmod as *const () as usize,
            get_field: jit_get_field as *const () as usize,
            get_index: jit_get_index as *const () as usize,
            set_index: jit_set_index as *const () as usize,
            set_index_field: jit_set_index_field as *const () as usize,
            call_host: jit_call_host::<C> as *const () as usize,
            call_interp: jit_call_interp::<C> as *const () as usize,
            map_get: jit_map_get as *const () as usize,
            map_has: jit_map_has as *const () as usize,
            set_map: jit_set_map as *const () as usize,
            for_map: jit_for_map as *const () as usize,
            new_value: jit_new::<C> as *const () as usize,
            push: jit_push as *const () as usize,
            pop: jit_pop as *const () as usize,
            move_value: jit_move as *const () as usize,
        }
    }
}

/// Ends the process: machine code passed a helper a pointer that is not
/// where every pointer it can produce must be (a translator bug).
#[cold]
#[inline(never)]
fn bad_pointer(what: &str) -> ! {
    log::error!("spark jit: internal error: invalid {what} passed to a helper");
    std::process::abort()
}

/// Records a panic caught in a helper: machine code leaves at once, and
/// `jit::enter` resumes it. The first payload is kept (the panic the
/// interpreter would have propagated).
fn record_panic(ctx: &mut JitCtx, payload: Box<dyn std::any::Any + Send>) {
    keep_first(&mut ctx.panic, payload);
    ctx.panicked = 1;
}

/// Stores `payload` in `slot` unless it already holds one.
fn keep_first(
    slot: &mut Option<Box<dyn std::any::Any + Send>>,
    payload: Box<dyn std::any::Any + Send>,
) {
    if slot.is_none() {
        *slot = Some(payload);
    }
}

/// Runs helper body `f` with `ctx`, turning a panic into a fault exit
/// whose payload `jit::enter` resumes (see the module docs): returns what
/// `f` returns, or -1.
#[inline(always)]
fn guarded(ctx: *mut JitCtx, f: impl FnOnce(&mut JitCtx) -> i64) -> i64 {
    // SAFETY: see the module docs: `ctx` is the live context, unaliased.
    let r = std::panic::catch_unwind(AssertUnwindSafe(|| f(unsafe { &mut *ctx })));
    match r {
        Ok(v) => v,
        Err(payload) => {
            // SAFETY: as above; the reference made inside `f` is gone.
            let ctx = unsafe { &mut *ctx };
            record_panic(ctx, payload);
            ctx.fault = Some(String::new());
            -1
        }
    }
}

/// Like [`guarded`] for helpers without a result of their own: returns 0,
/// or -1 after a panic (carried in the context). Machine code leaves at
/// once on -1 (`Tr::unless_panicked`, or a branch to its failure exit),
/// so nothing runs between a caught panic and its resumption by
/// `jit::enter`. (The helpers using it only move and drop `Value`s, whose
/// destructors are compiler-generated and run no user code, so they are
/// not expected to panic at all.)
#[inline(always)]
fn guarded_unit(ctx: *mut JitCtx, f: impl FnOnce(&mut JitCtx)) -> i64 {
    guarded(ctx, |c| {
        f(c);
        0
    })
}

/// Whether `p` is a slot of the globals.
fn is_global_slot(ctx: &JitCtx, p: *const Value) -> bool {
    (p as usize)
        .checked_sub(ctx.globals as usize)
        .is_some_and(|off| {
            off % size_of::<Value>() == 0 && off / size_of::<Value>() < ctx.globals_len
        })
}

/// Index of the register slot `p` in the register stack, if it is one.
fn slot_index(ctx: &JitCtx, p: *const Value) -> Option<usize> {
    let off = (p as usize).checked_sub(ctx.regs_ptr as usize)?;
    if off % size_of::<Value>() != 0 {
        return None;
    }
    let i = off / size_of::<Value>();
    (i < ctx.regs_len).then_some(i)
}

/// Records a fault exit at the instruction before `pc` of `func`.
fn fault_exit(ctx: &mut JitCtx, base: *mut Value, func: i64, pc: i64, fuel: i64, msg: String) {
    ctx.exit_kind = EXIT_FAULT;
    ctx.exit_pc = u32::try_from(pc).unwrap_or(0);
    ctx.exit_func = u32::try_from(func).unwrap_or(0);
    ctx.exit_base = base;
    ctx.exit_fuel = fuel;
    ctx.fault = Some(msg);
}

/// The native fuel counter for the meter's remaining fuel.
fn native_fuel(ctx: &JitCtx, meter_fuel: u64) -> i64 {
    i64::try_from(meter_fuel.saturating_sub(ctx.excess)).unwrap_or(i64::MAX)
}

/// Overwrites a register or global slot holding a heap value with `unit`
/// (dropping the value), before machine code stores a plain value there.
/// Returns 0, or -1 after a panic.
pub(super) extern "C" fn jit_drop_slot(ctx: *mut JitCtx, slot: *mut Value) -> i64 {
    guarded_unit(ctx, |ctx| {
        if slot_index(ctx, slot).is_none() && !is_global_slot(ctx, slot) {
            bad_pointer("slot");
        }
        // SAFETY: `slot` is a slot of the register stack or of the globals
        // (checked), which holds an initialized value and is not
        // referenced elsewhere while machine code runs.
        unsafe { *slot = Value::Unit };
    })
}

/// Pure float builtins of one argument that machine code calls directly
/// (no context, no register file, nothing to flush): each runs the
/// interpreter's own implementation (`builtins::plain1`), so the result
/// is the same bits. `None` for other builtins.
pub(super) fn math1(b: crate::builtins::Builtin) -> Option<usize> {
    use crate::builtins::Builtin as B;
    macro_rules! f {
        ($B:ident) => {{
            extern "C" fn h(x: f64) -> f64 {
                match crate::builtins::plain1(B::$B, &Value::Float(x)) {
                    Some(crate::builtins::Plain::Float(r)) => r,
                    _ => f64::NAN,
                }
            }
            h as *const () as usize
        }};
    }
    Some(match b {
        B::Sin => f!(Sin),
        B::Cos => f!(Cos),
        B::Tan => f!(Tan),
        B::Asin => f!(Asin),
        B::Acos => f!(Acos),
        B::Atan => f!(Atan),
        B::Round => f!(Round),
        B::Exp => f!(Exp),
        B::Ln => f!(Ln),
        B::Log10 => f!(Log10),
        B::SignFloat => f!(SignFloat),
        B::Radians => f!(Radians),
        B::Degrees => f!(Degrees),
        _ => return None,
    })
}

/// Pure float builtins of two arguments, as [`math1`]
/// (`builtins::plain2`).
pub(super) fn math2(b: crate::builtins::Builtin) -> Option<usize> {
    use crate::builtins::Builtin as B;
    macro_rules! f {
        ($B:ident) => {{
            extern "C" fn h(x: f64, y: f64) -> f64 {
                match crate::builtins::plain2(B::$B, &Value::Float(x), &Value::Float(y)) {
                    Some(crate::builtins::Plain::Float(r)) => r,
                    _ => f64::NAN,
                }
            }
            h as *const () as usize
        }};
    }
    Some(match b {
        B::Atan2 => f!(Atan2),
        B::Pow => f!(Pow),
        B::MinFloat => f!(MinFloat),
        B::MaxFloat => f!(MaxFloat),
        _ => return None,
    })
}

/// `x % y` on floats (Rust's `%` is C's `fmod`, which Cranelift lacks).
pub(super) extern "C" fn jit_fmod(x: f64, y: f64) -> f64 {
    x % y
}

/// Executes instruction `pc` of function `func` in the frame at `base`
/// (see [`step::exec`]). Returns the remaining fuel, `-1` after a fault
/// (exit recorded in `ctx`) or `-2` if the interpreter must execute it (no
/// effects). A branch decision is left in `ctx.scratch[0]`.
pub(super) extern "C" fn jit_step<C>(
    ctx: *mut JitCtx,
    base: *mut Value,
    func: i64,
    pc: i64,
    fuel: i64,
) -> i64 {
    // SAFETY: see the module docs: `ctx` is the live context, unaliased.
    let ctx = unsafe { &mut *ctx };
    // SAFETY: `ctx.module` was set from a `&Module<C>` by `jit::enter`
    // (with this `C`: the helper is instantiated for the module's host
    // type) and the module outlives the native run.
    let module = unsafe { &*ctx.module.cast::<Module<C>>() };
    let (Ok(fi), Ok(p)) = (usize::try_from(func), usize::try_from(pc)) else {
        return -2;
    };
    let Some(f) = module.functions.get(fi) else {
        return -2;
    };
    let Some(start) = slot_index(ctx, base) else {
        return -2;
    };
    let len = (ctx.regs_len - start).min(f.num_regs as usize);
    let mut critical = ctx.critical != 0;
    let mut deferred = ctx.deferred.take();
    let result = {
        // SAFETY: `base` is the start of slot `start` of the register stack
        // (checked above) and `start + len <= regs_len`, so the slice covers
        // initialized values of the stack only. The globals pointer and
        // length describe the instance's globals. The register stack and
        // the globals are distinct allocations, and the other pointers
        // (host context, meter, rng, print handler, output, outbox) point to
        // distinct objects owned by the interpreter, which does not use them
        // while machine code runs; `ctx` itself is a separate stack object.
        let mut s = unsafe {
            St {
                module,
                regs: std::slice::from_raw_parts_mut(base, len),
                globals: std::slice::from_raw_parts_mut(ctx.globals, ctx.globals_len),
                ctx: &mut *ctx.host.cast::<C>(),
                meter: &mut *ctx.meter,
                rng: &mut *ctx.rng,
                print_handler: &mut *ctx.print_handler,
                output: &mut *ctx.output,
                outbox: &mut *ctx.outbox,
                co: &mut *ctx.co,
                self_entity: ctx.self_entity,
                critical: &mut critical,
                deferred: &mut deferred,
            }
        };
        s.meter.fuel = u64::try_from(fuel).unwrap_or(0).saturating_add(ctx.excess);
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| step::exec(&mut s, f, p)));
        let left = s.meter.fuel;
        (r, left)
    };
    ctx.critical = u8::from(critical);
    ctx.deferred = deferred;
    let (r, left) = result;
    let left = native_fuel(ctx, left);
    match r {
        Ok(Step::Next) => left,
        Ok(Step::Branch(taken)) => {
            ctx.scratch[0] = u64::from(taken);
            left
        }
        Ok(Step::Fault(msg)) => {
            fault_exit(ctx, base, func, pc + 1, left, msg);
            -1
        }
        Ok(Step::Deopt) => -2,
        Err(payload) => {
            record_panic(ctx, payload);
            fault_exit(ctx, base, func, pc + 1, left, String::new());
            -1
        }
    }
}

/// Stack a nested interpreter run needs left (the interpreter's own
/// frames, and host functions it calls, which get the same room as from
/// any helper; machine code entered from it checks its own floor).
const NEST_STACK: usize = 128 << 10;

/// Calls function `func`, which has no machine code, from machine code:
/// its arguments are in the caller's registers from `args` on (frame
/// `base`), and the interpreter runs it on the same register stack
/// ([`vm::call_nested`](crate::vm::call_nested)) with `fuel` and
/// `depth_left` (the caller's depth budget, already checked to be
/// positive). Its result goes to the caller's register `dst`.
///
/// Returns the fuel left; `-1` when the callee faulted or a panic was
/// caught (the exit is recorded in `ctx`, with the run's interpreter frames
/// in `ctx.nested`, and the native caller unwinds like after any callee
/// that left machine code); `-2` when the call cannot be made here (no
/// reserved register stack, a write-back sequence open, too little native
/// stack, or the frame over the register limit), before any effect: the
/// caller then leaves machine code and the interpreter makes the call.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn jit_call_interp<C>(
    ctx: *mut JitCtx,
    base: *mut Value,
    func: i64,
    args: i64,
    dst: i64,
    fuel: i64,
    depth_left: i64,
) -> i64 {
    guarded(ctx, |ctx| {
        call_interp_body::<C>(ctx, base, func, args, dst, fuel, depth_left)
    })
}

#[allow(clippy::too_many_arguments)]
fn call_interp_body<C>(
    ctx: &mut JitCtx,
    base: *mut Value,
    func: i64,
    args: i64,
    dst: i64,
    fuel: i64,
    depth_left: i64,
) -> i64 {
    // SAFETY: as in `jit_step`.
    let module = unsafe { &*ctx.module.cast::<Module<C>>() };
    let Some(b) = slot_index(ctx, base) else {
        bad_pointer("frame base");
    };
    // The interpreter's depth budget (machine code counts a smaller one,
    // see `JitCtx::depth_bias`).
    let (Ok(fi), Ok(a), Ok(d), Ok(depth)) = (
        u32::try_from(func),
        usize::try_from(args),
        usize::try_from(dst),
        usize::try_from(depth_left.saturating_add(ctx.depth_bias)),
    ) else {
        return -2;
    };
    let Some(callee) = module.functions.get(fi as usize) else {
        return -2;
    };
    let callee_base = b + a;
    if !ctx.nest || b.saturating_add(d) >= ctx.regs_len {
        return -2;
    }
    // Limits of this call (depth, native stack, registers) and an open
    // write-back sequence say nothing about the caller's code: the exit
    // that follows does not count towards abandoning it, even if the
    // callee never gets machine code (deep recursion alternating between
    // machine code and the interpreter ends up here at every level).
    if ctx.critical != 0
        || depth == 0
        || !super::stack::may_nest(super::stack::here(), NEST_STACK)
        || callee_base.saturating_add(callee.num_regs as usize) > ctx.max_regs
    {
        ctx.nest_limited = 1;
        return -2;
    }
    module
        .jit
        .nested_calls
        .set(module.jit.nested_calls.get() + 1);
    module.jit.note_native_caller(fi as usize);
    // The callee's frame is `depth_left` frames below the limit.
    let depth_base = ctx.call_depth_max.saturating_sub(depth);
    let config = crate::vm::VmConfig {
        instruction_budget: None,
        max_call_depth: ctx.call_depth_max,
        max_registers: ctx.max_regs,
        max_allocation_bytes: None,
        jit: ctx.mode,
    };
    let regs_ptr = ctx.regs_ptr;
    let (outcome, left) = {
        // SAFETY: the register stack (`regs_vec`), the globals and the VM
        // state behind the other pointers are distinct objects owned by the
        // suspended interpreter, which does not use them while machine code
        // runs (see the module docs); no reference to any of them is alive
        // in this helper. Machine code is suspended for the whole nested
        // run, and the run never moves the register stack's buffer (its
        // capacity was reserved by `jit::enter`, `ctx.nest`), so the
        // pointers machine code keeps into it stay valid.
        let n = unsafe {
            crate::vm::NestedVm {
                module,
                regs: &mut *ctx.regs_vec,
                globals: globals(ctx),
                ctx: &mut *ctx.host.cast::<C>(),
                meter: &mut *ctx.meter,
                rng: &mut *ctx.rng,
                print_handler: &mut *ctx.print_handler,
                output: &mut *ctx.output,
                outbox: &mut *ctx.outbox,
                co: &mut *ctx.co,
                self_entity: ctx.self_entity,
            }
        };
        let meter: *mut crate::meter::Meter = ctx.meter;
        // SAFETY: as above (the reference ends before the run).
        unsafe {
            (*meter).fuel = u64::try_from(fuel).unwrap_or(0).saturating_add(ctx.excess);
        }
        let o = crate::vm::call_nested(n, fi, callee_base, config, depth_base);
        // SAFETY: as above; the run is over and its references are gone.
        let left = native_fuel(ctx, unsafe { (*meter).fuel });
        (o, left)
    };
    // SAFETY: as above.
    let regs = unsafe { &mut *ctx.regs_vec };
    if regs.as_mut_ptr() != regs_ptr {
        // The buffer moved under machine code: impossible with the
        // reserved capacity, and fatal if it ever happened.
        bad_pointer("register stack (moved by a nested run)");
    }
    // The stack may have grown (within its capacity): helpers may use the
    // new part. (Native calls stay within the part the depth budget was
    // computed for at entry.)
    ctx.regs_len = regs.len();
    match outcome {
        crate::vm::Nested::Done(v) => {
            if let Some(slot) = regs.get_mut(b + d) {
                put(slot, v);
            }
            left
        }
        crate::vm::Nested::Fault {
            cur,
            pc,
            base: fb,
            message,
            frames,
        } => {
            ctx.nested = frames;
            fault_exit(
                ctx,
                regs_ptr.wrapping_add(fb),
                i64::from(cur),
                i64::try_from(pc).unwrap_or(0),
                left,
                message,
            );
            -1
        }
    }
}

/// Records the interpreter frame of a native caller whose callee left
/// machine code: execution resumes at `pc` of `func` (frame `base`) when
/// the callee returns into register `ret`.
pub(super) extern "C" fn jit_push_frame(
    ctx: *mut JitCtx,
    func: i64,
    pc: i64,
    base: *mut Value,
    ret: i64,
) {
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
    let Some(b) = slot_index(ctx, base) else {
        bad_pointer("frame base");
    };
    ctx.unwind.push(Frame {
        func: u32::try_from(func).unwrap_or(0),
        pc: u32::try_from(pc).unwrap_or(0),
        base: u32::try_from(b).unwrap_or(0),
        ret: u16::try_from(ret).unwrap_or(0),
    });
}

/// Drops the heap values in registers `start..end` of the frame at `base`
/// (a returning function with `clear_on_return`; plain values may stay,
/// as in the fast loop). Returns 0, or -1 after a panic.
pub(super) extern "C" fn jit_release(
    ctx: *mut JitCtx,
    base: *mut Value,
    start: i64,
    end: i64,
) -> i64 {
    guarded_unit(ctx, |ctx| {
        #[cfg(test)]
        tests::maybe_panic();
        release(ctx, base, start, end);
    })
}

fn release(ctx: &JitCtx, base: *mut Value, start: i64, end: i64) {
    let Some(b) = slot_index(ctx, base) else {
        bad_pointer("frame base");
    };
    let end = usize::try_from(end).unwrap_or(0).min(ctx.regs_len - b);
    let start = usize::try_from(start).unwrap_or(0).min(end);
    // SAFETY: `b + end <= regs_len` (clamped above): the slice covers
    // initialized slots of the register stack, which nothing else
    // references during the call.
    let regs = unsafe { std::slice::from_raw_parts_mut(base, end) };
    for r in &mut regs[start..] {
        if r.owns_heap() {
            *r = Value::Unit;
        }
    }
}

/// `return src` of a function whose result lives in memory: takes register
/// `src`, releases the frame (`clear` with registers `start..end`) and
/// stores the value into the caller's slot `retp`. Returns 0, or -1 after
/// a panic.
pub(super) extern "C" fn jit_ret_mem(
    ctx: *mut JitCtx,
    base: *mut Value,
    src: i64,
    retp: *mut Value,
    start: i64,
    end: i64,
) -> i64 {
    guarded_unit(ctx, |c| {
        let Some(b) = slot_index(c, base) else {
            bad_pointer("frame base");
        };
        let is_ret = std::ptr::eq(retp, &raw const c.ret);
        if !is_ret && slot_index(c, retp).is_none() {
            bad_pointer("result slot");
        }
        let v = match usize::try_from(src) {
            Ok(s) if s < c.regs_len - b => {
                // SAFETY: slot `b + s` is inside the register stack.
                unsafe { std::mem::take(&mut *base.add(s)) }
            }
            _ => Value::Unit,
        };
        if start < end {
            release(c, base, start, end);
        }
        // SAFETY: `retp` is a register slot (checked: the caller's
        // destination) or the context's `ret` field (the entered
        // function), initialized and not referenced elsewhere; no
        // reference into the frame is alive here.
        unsafe { put(&mut *retp, v) };
    })
}

/// Ends a write-back sequence after machine code stored a global: raises
/// the deferred allocation fault, if any. Returns `fuel`, or `-1` after a
/// fault exit (past instruction `pc`).
pub(super) extern "C" fn jit_end_critical(
    ctx: *mut JitCtx,
    base: *mut Value,
    func: i64,
    pc: i64,
    fuel: i64,
) -> i64 {
    guarded(ctx, |ctx| end_critical_body(ctx, base, func, pc, fuel))
}

fn end_critical_body(ctx: &mut JitCtx, base: *mut Value, func: i64, pc: i64, fuel: i64) -> i64 {
    ctx.critical = 0;
    match ctx.deferred.take() {
        Some(msg) => {
            fault_exit(ctx, base, func, pc + 1, fuel, msg);
            -1
        }
        None => fuel,
    }
}

// ---- Lean helpers for the hottest heap instructions ----
//
// Each mirrors the interpreter's handler of one instruction through the
// same shared functions (`vm::get_index`, `vm::set_index_field`, ...),
// without the generic dispatch of `jit_step`. Index operands arrive either
// as a register number (`by_value == 0`) or, when machine code holds the
// index as a plain int, as the index itself. They return 0 (or the
// remaining fuel for metered ones) on success and -1 after a fault, with
// the message in `ctx.fault`; machine code records the exit position.

/// The registers of the frame at `base`, up to the end of the stack.
///
/// # Safety
///
/// `base` must come from machine code (see the module docs), and the
/// returned slice must not outlive the helper call.
unsafe fn frame<'a>(ctx: &JitCtx, base: *mut Value) -> Option<&'a mut [Value]> {
    let start = slot_index(ctx, base)?;
    // SAFETY: slot `start` is inside the register stack (checked), so the
    // slice covers initialized slots `start..regs_len`, which nothing else
    // references during the helper call.
    Some(unsafe { std::slice::from_raw_parts_mut(base, ctx.regs_len - start) })
}

/// The globals of the running instance.
///
/// # Safety
///
/// As for [`frame`].
unsafe fn globals<'a>(ctx: &JitCtx) -> &'a mut [Value] {
    // SAFETY: `globals`/`globals_len` describe the instance's globals,
    // a separate allocation not referenced elsewhere during the call.
    unsafe { std::slice::from_raw_parts_mut(ctx.globals, ctx.globals_len) }
}

/// Fails the helper with `msg` (see the section docs).
fn fail(ctx: &mut JitCtx, msg: impl Into<String>) -> i64 {
    ctx.fault = Some(msg.into());
    -1
}

/// Runs `f` with the index operand: register `idx` of `regs`, or the int
/// `idx` itself (built in place, so that reading it does not stall on the
/// stores that built it). `None` for a register out of range.
#[inline(always)]
fn with_index<R>(
    regs: &[Value],
    idx: i64,
    by_value: i64,
    f: impl FnOnce(&Value) -> R,
) -> Option<R> {
    if by_value != 0 {
        let v = Value::Int(idx);
        Some(f(&v))
    } else {
        regs.get(usize::try_from(idx).ok()?).map(f)
    }
}

/// Writes a copy of `src` into `slot` variant by variant, the way machine
/// code reads it back (a tag byte and a payload), instead of moving the
/// whole 24-byte value: a wide load of a value that was just written
/// piecewise cannot be forwarded from the store buffer and stalls.
#[inline(always)]
fn assign(slot: &mut Value, src: &Value) {
    // A slot that already holds the variant (the usual case: registers
    // keep their type) only gets its payload stored.
    macro_rules! typed {
        ($R:ident, $x:expr) => {{
            let x = *$x;
            match slot {
                Value::$R(s) => *s = x,
                s => put(s, Value::$R(x)),
            }
        }};
    }
    macro_rules! shared {
        ($R:ident, $x:expr) => {{
            let x = Rc::clone($x);
            match slot {
                Value::$R(s) => *s = x,
                s => put(s, Value::$R(x)),
            }
        }};
    }
    match src {
        Value::Bool(x) => typed!(Bool, x),
        Value::Int(x) => typed!(Int, x),
        Value::Float(x) => typed!(Float, x),
        Value::Vec2(x) => typed!(Vec2, x),
        Value::Vec3(x) => typed!(Vec3, x),
        Value::Quat(x) => typed!(Quat, x),
        Value::Entity(x) => typed!(Entity, x),
        // Heap values: a slot that holds the same variant swaps the
        // reference in place (the old one is released by the assignment);
        // `Value::clone` would build the copy in a temporary first.
        Value::Str(x) => shared!(Str, x),
        Value::Array(x) => shared!(Array, x),
        Value::Map(x) => shared!(Map, x),
        Value::Struct(x) => shared!(Struct, x),
        Value::Enum(x) => shared!(Enum, x),
        Value::Unit => put(slot, Value::Unit),
    }
}

/// Moves `v` into `slot` variant by variant (see [`assign`]).
#[inline(always)]
pub(super) fn assign_owned(slot: &mut Value, v: Value) {
    match v {
        Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Vec2(_)
        | Value::Vec3(_)
        | Value::Quat(_)
        | Value::Entity(_) => assign(slot, &v),
        other => put(slot, other),
    }
}

/// Copy of `src` read variant by variant (see [`assign`]).
#[inline(always)]
fn copy_of(src: &Value) -> Value {
    match src {
        Value::Bool(x) => Value::Bool(*x),
        Value::Int(x) => Value::Int(*x),
        Value::Float(x) => Value::Float(*x),
        Value::Vec2(x) => Value::Vec2(*x),
        Value::Vec3(x) => Value::Vec3(*x),
        Value::Quat(x) => Value::Quat(*x),
        Value::Entity(x) => Value::Entity(*x),
        other => other.clone(),
    }
}

/// Stores a helper result into register `dst`: 0, or -1 if out of range.
#[inline(always)]
fn store_result(ctx: &mut JitCtx, regs: &mut [Value], dst: i64, v: &Value) -> i64 {
    match usize::try_from(dst).ok().and_then(|r| regs.get_mut(r)) {
        Some(slot) => {
            assign(slot, v);
            0
        }
        None => fail(ctx, BAD_REG),
    }
}

/// Ends a write-back sequence (the interpreter's `end_critical!`).
fn end_critical(ctx: &mut JitCtx) -> Result<(), String> {
    if ctx.critical != 0 {
        ctx.critical = 0;
        if let Some(e) = ctx.deferred.take() {
            return Err(e);
        }
    }
    Ok(())
}

const BAD_REG: &str = "internal error: register out of range";

/// `GetField`.
pub(super) extern "C" fn jit_get_field(
    ctx: *mut JitCtx,
    base: *mut Value,
    dst: i64,
    src: i64,
    field: i64,
) -> i64 {
    guarded(ctx, |ctx| get_field_body(ctx, base, dst, src, field))
}

fn get_field_body(ctx: &mut JitCtx, base: *mut Value, dst: i64, src: i64, field: i64) -> i64 {
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let fi = usize::try_from(field).unwrap_or(usize::MAX);
    match copy_within(regs, dst, src, |v| match v {
        Value::Struct(s) => s.fields.get(fi),
        Value::Enum(e) => e.payload.get(fi),
        _ => None,
    }) {
        Copied::Done => 0,
        Copied::BadReg => fail(ctx, BAD_REG),
        Copied::Missing => fail(ctx, crate::builtins::TYPE_FAULT),
    }
}

/// Outcome of [`copy_within`].
enum Copied {
    Done,
    BadReg,
    Missing,
}

/// Copies the value `pick` finds inside register `src` into register
/// `dst`, writing it straight into the slot (see [`assign`]): a helper
/// that first builds the result as an `Option<Value>` or `Result<Value,
/// _>` moves it between misaligned stack slots, and every such move of
/// bytes just stored piecewise stalls on store forwarding (it was most of
/// a helper call's cost).
#[inline(always)]
fn copy_within(
    regs: &mut [Value],
    dst: i64,
    src: i64,
    pick: impl FnOnce(&Value) -> Option<&Value>,
) -> Copied {
    let (Ok(d), Ok(s)) = (usize::try_from(dst), usize::try_from(src)) else {
        return Copied::BadReg;
    };
    if d == s {
        let Some(v) = regs.get(s).and_then(pick).map(copy_of) else {
            return if s < regs.len() {
                Copied::Missing
            } else {
                Copied::BadReg
            };
        };
        put(&mut regs[d], v);
        return Copied::Done;
    }
    match regs.get_disjoint_mut([d, s]) {
        Ok([slot, from]) => match pick(from) {
            Some(v) => {
                assign(slot, v);
                Copied::Done
            }
            None => Copied::Missing,
        },
        Err(_) => Copied::BadReg,
    }
}

/// `GetIndex` (`glob >= 0`: `GetGlobalIndex` of that global) and
/// `GetIndexField` / `GetGlobalIndexField` (`field >= 0`).
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn jit_get_index(
    ctx: *mut JitCtx,
    base: *mut Value,
    dst: i64,
    arr: i64,
    glob: i64,
    idx: i64,
    by_value: i64,
    field: i64,
) -> i64 {
    guarded(ctx, |ctx| {
        get_index_body(ctx, base, dst, arr, glob, idx, by_value, field)
    })
}

#[allow(clippy::too_many_arguments)]
fn get_index_body(
    ctx: &mut JitCtx,
    base: *mut Value,
    dst: i64,
    arr: i64,
    glob: i64,
    idx: i64,
    by_value: i64,
    field: i64,
) -> i64 {
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    // The fast path writes the element straight into `dst` (see
    // `copy_within`); anything unusual (a fault, `dst` aliasing the array)
    // takes the interpreter's own function, which also builds the fault.
    let i = if by_value != 0 {
        Some(idx)
    } else {
        match usize::try_from(idx).ok().and_then(|k| regs.get(k)) {
            Some(Value::Int(i)) => Some(*i),
            _ => None,
        }
    };
    let field = u8::try_from(field).ok();
    if let (Some(i), Ok(d)) = (i, usize::try_from(dst)) {
        let done = if glob >= 0 {
            // SAFETY: see `globals`.
            let g = unsafe { globals(ctx) };
            match (
                usize::try_from(glob).ok().and_then(|k| g.get(k)),
                regs.get_mut(d),
            ) {
                (Some(a), Some(slot)) => load_elem(slot, a, i, field),
                _ => false,
            }
        } else {
            match usize::try_from(arr)
                .ok()
                .and_then(|a| regs.get_disjoint_mut([d, a]).ok())
            {
                Some([slot, a]) => load_elem(slot, a, i, field),
                None => false,
            }
        };
        if done {
            return 0;
        }
    }
    let r = {
        let a = if glob >= 0 {
            // SAFETY: see `globals`.
            let g = unsafe { globals(ctx) };
            match usize::try_from(glob).ok().and_then(|k| g.get(k)) {
                Some(a) => Ok(a),
                None => Err("internal error: invalid global index".to_string()),
            }
        } else {
            match usize::try_from(arr).ok().and_then(|k| regs.get(k)) {
                Some(a) => Ok(a),
                None => Err(BAD_REG.to_string()),
            }
        };
        match a {
            Ok(a) => with_index(regs, idx, by_value, |i| match field {
                Some(f) => crate::vm::get_index_field(a, i, f),
                None => crate::vm::get_index(a, i),
            })
            .unwrap_or_else(|| Err(BAD_REG.to_string())),
            Err(e) => Err(e),
        }
    };
    match &r {
        Ok(v) => store_result(ctx, regs, dst, v),
        Err(e) => fail(ctx, e.clone()),
    }
}

/// Copies element `i` of array `a` (field `field` of the struct or enum
/// there, if given) into `slot`, the way `vm::get_index` /
/// `vm::get_index_field` read it; `false`, with nothing changed, wherever
/// those would fault (left to them, to build the message).
#[inline(always)]
fn load_elem(slot: &mut Value, a: &Value, i: i64, field: Option<u8>) -> bool {
    let Value::Array(items) = a else {
        return false;
    };
    let Ok(items) = items.try_borrow() else {
        return false;
    };
    let Ok(k) = usize::try_from(i) else {
        return false;
    };
    macro_rules! typed {
        ($v:expr, $R:ident) => {{
            let Some(x) = $v.get(k) else { return false };
            let x = *x;
            match slot {
                Value::$R(s) => *s = x,
                s => put(s, Value::$R(x)),
            }
        }};
    }
    match (&*items, field) {
        (Array::Values(v), None) => match v.get(k) {
            Some(x) => assign(slot, x),
            None => return false,
        },
        (Array::Values(v), Some(f)) => {
            let x = match v.get(k) {
                Some(Value::Struct(s)) => s.fields.get(usize::from(f)),
                Some(Value::Enum(e)) => e.payload.get(usize::from(f)),
                _ => None,
            };
            match x {
                Some(x) => assign(slot, x),
                None => return false,
            }
        }
        (_, Some(_)) => return false,
        (Array::Bool(v), None) => typed!(v, Bool),
        (Array::Int(v), None) => typed!(v, Int),
        (Array::Float(v), None) => typed!(v, Float),
        (Array::Vec2(v), None) => typed!(v, Vec2),
        (Array::Vec3(v), None) => typed!(v, Vec3),
        (Array::Quat(v), None) => typed!(v, Quat),
        (Array::Entity(v), None) => typed!(v, Entity),
    }
    true
}

/// Stores `v` as element `i` of array `a` if that needs no change of the
/// storage kind and cannot fail; `false` (nothing changed) otherwise, and
/// the caller takes the general path with its error messages.
#[inline(always)]
fn store_elem(a: &Value, i: i64, v: &Value) -> bool {
    let Value::Array(items) = a else {
        return false;
    };
    let Ok(mut items) = items.try_borrow_mut() else {
        return false;
    };
    let Ok(k) = usize::try_from(i) else {
        return false;
    };
    macro_rules! typed {
        ($v:expr, $x:expr) => {{
            match $v.get_mut(k) {
                Some(s) => *s = *$x,
                None => return false,
            }
        }};
    }
    match (&mut *items, v) {
        (Array::Values(e), v) => match e.get_mut(k) {
            Some(s) => assign(s, v),
            None => return false,
        },
        (Array::Bool(e), Value::Bool(x)) => typed!(e, x),
        (Array::Int(e), Value::Int(x)) => typed!(e, x),
        (Array::Float(e), Value::Float(x)) => typed!(e, x),
        (Array::Vec2(e), Value::Vec2(x)) => typed!(e, x),
        (Array::Vec3(e), Value::Vec3(x)) => typed!(e, x),
        (Array::Quat(e), Value::Quat(x)) => typed!(e, x),
        (Array::Entity(e), Value::Entity(x)) => typed!(e, x),
        _ => return false,
    }
    true
}

/// `SetIndex`.
pub(super) extern "C" fn jit_set_index(
    ctx: *mut JitCtx,
    base: *mut Value,
    arr: i64,
    idx: i64,
    by_value: i64,
    src: i64,
) -> i64 {
    guarded(ctx, |ctx| {
        set_index_body(ctx, base, arr, idx, by_value, src)
    })
}

fn set_index_body(
    ctx: &mut JitCtx,
    base: *mut Value,
    arr: i64,
    idx: i64,
    by_value: i64,
    src: i64,
) -> i64 {
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let (Some(v), Some(a)) = (
        usize::try_from(src).ok().and_then(|s| regs.get(s)),
        usize::try_from(arr).ok().and_then(|k| regs.get(k)),
    ) else {
        return fail(ctx, BAD_REG);
    };
    // The common case — an element of the array's own kind, in bounds, the
    // array not borrowed — stores the element in place, without building
    // a copy of the value first (see `assign`).
    let i = if by_value != 0 {
        Some(idx)
    } else {
        match usize::try_from(idx).ok().and_then(|r| regs.get(r)) {
            Some(Value::Int(i)) => Some(*i),
            _ => None,
        }
    };
    if let Some(i) = i
        && store_elem(a, i, v)
    {
        return match end_critical(ctx) {
            Ok(()) => 0,
            Err(e) => fail(ctx, e),
        };
    }
    let v = copy_of(v);
    let r = with_index(regs, idx, by_value, |i| crate::vm::set_index(a, i, v))
        .unwrap_or_else(|| Err(BAD_REG.to_string()));
    match r.and_then(|()| end_critical(ctx)) {
        Ok(()) => 0,
        Err(e) => fail(ctx, e),
    }
}

/// `SetIndexField` (`glob >= 0`: `SetGlobalIndexField` of that global).
/// Metered (copy on write): takes and returns the fuel.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn jit_set_index_field(
    ctx: *mut JitCtx,
    base: *mut Value,
    arr: i64,
    glob: i64,
    idx: i64,
    by_value: i64,
    field: i64,
    src: i64,
    fuel: i64,
) -> i64 {
    guarded(ctx, |ctx| {
        set_index_field_body(ctx, base, arr, glob, idx, by_value, field, src, fuel)
    })
}

#[allow(clippy::too_many_arguments)]
fn set_index_field_body(
    ctx: &mut JitCtx,
    base: *mut Value,
    arr: i64,
    glob: i64,
    idx: i64,
    by_value: i64,
    field: i64,
    src: i64,
    fuel: i64,
) -> i64 {
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let (Some(v), Ok(field)) = (
        usize::try_from(src)
            .ok()
            .and_then(|s| regs.get(s))
            .map(copy_of),
        u8::try_from(field),
    ) else {
        return fail(ctx, BAD_REG);
    };
    // SAFETY: the meter pointer is valid and unaliased during the call
    // (see the module docs).
    let meter = unsafe { &mut *ctx.meter };
    meter.fuel = u64::try_from(fuel).unwrap_or(0).saturating_add(ctx.excess);
    let critical = ctx.critical != 0;
    // Guard facts about the array survive this helper (`docs/spark/jit.md`,
    // "What the JIT relies on"): it never reallocates, resizes or re-kinds
    // the array, it only replaces (or copies on write) one element.
    let shape = |a: &Value| match a {
        Value::Array(r) => r.try_borrow().ok().map(|x| (x.len(), x.kind())),
        _ => None,
    };
    let r = if glob >= 0 {
        // SAFETY: see `globals`.
        let g = unsafe { globals(ctx) };
        match usize::try_from(glob).ok().and_then(|k| g.get(k)) {
            Some(a) => with_index(regs, idx, by_value, |i| {
                let before = shape(a);
                let r =
                    crate::vm::set_index_field(a, i, field, v, meter, critical, &mut ctx.deferred);
                debug_assert_eq!(before, shape(a), "the field store changed its array");
                r
            }),
            None => Some(Err("internal error: invalid global index".to_string())),
        }
    } else {
        match usize::try_from(arr).ok().and_then(|k| regs.get(k)) {
            Some(a) => with_index(regs, idx, by_value, |i| {
                let before = shape(a);
                let r =
                    crate::vm::set_index_field(a, i, field, v, meter, critical, &mut ctx.deferred);
                debug_assert_eq!(before, shape(a), "the field store changed its array");
                r
            }),
            None => Some(Err(BAD_REG.to_string())),
        }
    }
    .unwrap_or_else(|| Err(BAD_REG.to_string()));
    let left = native_fuel(ctx, meter.fuel);
    ctx.exit_fuel = left;
    match r.and_then(|()| end_critical(ctx)) {
        Ok(()) => left,
        Err(e) => fail(ctx, e),
    }
}

// ---- Maps ----
//
// The map instructions' lean helpers. Each does what `step::exec` does
// for its instruction (and so what `vm::interpret` does): the common case
// first, without building owned keys or intermediate `Result`s; any
// fault through the interpreter's own functions, which build the
// message. None of them runs inside a write-back sequence differently
// from the interpreter: only `SetMap` ends one, as there.

/// The registers `rs` of the frame as indices, if all are in range.
#[inline(always)]
fn regs_in<const N: usize>(regs: &[Value], rs: [i64; N]) -> Option<[usize; N]> {
    let mut out = [0; N];
    for (o, r) in out.iter_mut().zip(rs) {
        *o = usize::try_from(r).ok().filter(|&r| r < regs.len())?;
    }
    Some(out)
}

/// `GetMap` (`default == 0`) and `MapGetOr` (the default in register
/// `key + 1`).
pub(super) extern "C" fn jit_map_get(
    ctx: *mut JitCtx,
    base: *mut Value,
    dst: i64,
    map: i64,
    key: i64,
    default: i64,
) -> i64 {
    guarded(ctx, |ctx| {
        map_get_body(ctx, base, dst, map, key, default != 0)
    })
}

fn map_get_body(
    ctx: &mut JitCtx,
    base: *mut Value,
    dst: i64,
    map: i64,
    key: i64,
    default: bool,
) -> i64 {
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let dflt = key.saturating_add(1);
    let Some([d, m, k]) = regs_in(regs, [dst, map, key]) else {
        return fail(ctx, BAD_REG);
    };
    // The common case writes the value straight into `dst` (see
    // `copy_within`: building it first as an `Option<Value>` and moving
    // it costs more than the lookup). `dst` aliasing the map or the key
    // takes the general path below.
    let hit = if default {
        let Some([dk]) = regs_in(regs, [dflt]) else {
            return fail(ctx, BAD_REG);
        };
        match regs.get_disjoint_mut([d, m, k, dk]) {
            Ok([slot, Value::Map(mm), kv, dv]) => match mm.try_borrow() {
                Ok(t) => match t.lookup(kv) {
                    Some(Some(v)) => {
                        assign(slot, v);
                        true
                    }
                    Some(None) => {
                        assign(slot, dv);
                        true
                    }
                    None => false,
                },
                Err(_) => false,
            },
            _ => false,
        }
    } else {
        match regs.get_disjoint_mut([d, m, k]) {
            Ok([slot, Value::Map(mm), kv]) => match mm.try_borrow() {
                Ok(t) => match t.lookup(kv) {
                    Some(Some(v)) => {
                        assign(slot, v);
                        true
                    }
                    _ => false,
                },
                Err(_) => false,
            },
            _ => false,
        }
    };
    if hit {
        return 0;
    }
    // Faults, a missing key without a default, and aliasing: the
    // interpreter's own steps.
    let r = if default {
        match crate::vm::map_lookup(&regs[m], &regs[k]) {
            Some(Some(v)) => Ok(v),
            Some(None) => Ok(regs[k + 1].clone()),
            None => Err(crate::vm::map_fault(&regs[m], &regs[k], false)),
        }
    } else {
        crate::vm::get_map(&regs[m], &regs[k])
    };
    match r {
        Ok(v) => {
            assign_owned(&mut regs[d], v);
            0
        }
        Err(e) => fail(ctx, e),
    }
}

/// `MapHas` (`remove == 0`) and `MapRemove`: 0 or 1 (the result, which
/// machine code keeps as a plain bool), -1 for a fault.
pub(super) extern "C" fn jit_map_has(
    ctx: *mut JitCtx,
    base: *mut Value,
    map: i64,
    key: i64,
    remove: i64,
) -> i64 {
    guarded(ctx, |ctx| map_has_body(ctx, base, map, key, remove != 0))
}

fn map_has_body(ctx: &mut JitCtx, base: *mut Value, map: i64, key: i64, remove: bool) -> i64 {
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let Some([m, k]) = regs_in(regs, [map, key]) else {
        return fail(ctx, BAD_REG);
    };
    let r = if remove {
        crate::vm::map_remove(&regs[m], &regs[k])
    } else {
        crate::vm::map_has(&regs[m], &regs[k])
    };
    match r {
        Some(b) => i64::from(b),
        None => fail(ctx, crate::vm::map_fault(&regs[m], &regs[k], remove)),
    }
}

/// `SetMap`. Metered (a new entry is an allocation): takes and returns
/// the fuel.
pub(super) extern "C" fn jit_set_map(
    ctx: *mut JitCtx,
    base: *mut Value,
    map: i64,
    key: i64,
    src: i64,
    fuel: i64,
) -> i64 {
    guarded(ctx, |ctx| set_map_body(ctx, base, map, key, src, fuel))
}

fn set_map_body(
    ctx: &mut JitCtx,
    base: *mut Value,
    map: i64,
    key: i64,
    src: i64,
    fuel: i64,
) -> i64 {
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let Some([m, k, sv]) = regs_in(regs, [map, key, src]) else {
        return fail(ctx, BAD_REG);
    };
    let Value::Map(mm) = &regs[m] else {
        return fail(ctx, crate::builtins::TYPE_FAULT);
    };
    let v = copy_of(&regs[sv]);
    // SAFETY: the meter pointer is valid and unaliased during the call
    // (see the module docs).
    let meter = unsafe { &mut *ctx.meter };
    meter.fuel = u64::try_from(fuel).unwrap_or(0).saturating_add(ctx.excess);
    let r = crate::builtins::map_set(mm, &regs[k], v, meter);
    let left = native_fuel(ctx, meter.fuel);
    ctx.exit_fuel = left;
    match r.and_then(|()| end_critical(ctx)) {
        Ok(()) => left,
        Err(e) => fail(ctx, e),
    }
}

/// `ForMap` with the loop registers at `base_reg`: 0 for another
/// iteration, 1 when the loop is done, -1 for a fault.
pub(super) extern "C" fn jit_for_map(ctx: *mut JitCtx, base: *mut Value, base_reg: i64) -> i64 {
    guarded(ctx, |ctx| {
        // SAFETY: see `frame`.
        let Some(regs) = (unsafe { frame(ctx, base) }) else {
            return fail(ctx, BAD_REG);
        };
        let Ok(b) = crate::bytecode::Reg::try_from(base_reg) else {
            return fail(ctx, BAD_REG);
        };
        match crate::vm::for_map(regs, b) {
            Ok(more) => i64::from(!more),
            Err(e) => fail(ctx, e),
        }
    })
}

// ---- Allocation ----
//
// New structs, enum values and arrays, and `push`/`pop`, through lean
// helpers that call the interpreter's own functions (`vm::new_struct`,
// `vm::new_variant`, `vm::new_array`, `builtins::array_push`): the same
// values, the same allocation charges (`Meter::alloc`, which also charges
// the work, so the metered ones take and return the fuel like
// `jit_set_index_field`), the same faults at the same instruction.

/// What [`jit_new`] builds.
pub(super) const NEW_STRUCT: i64 = 0;
/// What [`jit_new`] builds.
pub(super) const NEW_VARIANT: i64 = 1;
/// What [`jit_new`] builds.
pub(super) const NEW_ARRAY: i64 = 2;

/// `NewStruct` (`what` = the struct type), `NewVariant` (the constructor)
/// and `NewArray` (the element count), from the registers at `start`
/// into `dst`. Metered: takes and returns the fuel.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn jit_new<C>(
    ctx: *mut JitCtx,
    base: *mut Value,
    kind: i64,
    dst: i64,
    start: i64,
    what: i64,
    fuel: i64,
) -> i64 {
    guarded(ctx, |ctx| {
        new_body::<C>(ctx, base, kind, dst, start, what, fuel)
    })
}

fn new_body<C>(
    ctx: &mut JitCtx,
    base: *mut Value,
    kind: i64,
    dst: i64,
    start: i64,
    what: i64,
    fuel: i64,
) -> i64 {
    // SAFETY: as in `jit_step`.
    let module = unsafe { &*ctx.module.cast::<Module<C>>() };
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let (Some([d]), Ok(start), Ok(what)) = (
        regs_in(regs, [dst]),
        crate::bytecode::Reg::try_from(start),
        u16::try_from(what),
    ) else {
        return fail(ctx, BAD_REG);
    };
    // SAFETY: the meter pointer is valid and unaliased during the call
    // (see the module docs).
    let meter = unsafe { &mut *ctx.meter };
    meter.fuel = u64::try_from(fuel).unwrap_or(0).saturating_add(ctx.excess);
    let r = match kind {
        NEW_STRUCT => crate::vm::new_struct(module, regs, start, what, meter),
        NEW_VARIANT => crate::vm::new_variant(module, regs, start, what, meter),
        _ => crate::vm::new_array(regs, start, what, meter),
    };
    let left = native_fuel(ctx, meter.fuel);
    ctx.exit_fuel = left;
    match r {
        Ok(v) => {
            put(&mut regs[d], v);
            left
        }
        Err(e) => fail(ctx, e),
    }
}

/// `ArrayPush` (`take != 0`: the element is moved out of `src`).
/// Metered: takes and returns the fuel.
pub(super) extern "C" fn jit_push(
    ctx: *mut JitCtx,
    base: *mut Value,
    arr: i64,
    src: i64,
    take: i64,
    fuel: i64,
) -> i64 {
    guarded(ctx, |ctx| {
        // SAFETY: see `frame`.
        let Some(regs) = (unsafe { frame(ctx, base) }) else {
            return fail(ctx, BAD_REG);
        };
        let Some([a, sv]) = regs_in(regs, [arr, src]) else {
            return fail(ctx, BAD_REG);
        };
        let item = if take != 0 {
            std::mem::take(&mut regs[sv])
        } else {
            copy_of(&regs[sv])
        };
        // SAFETY: as in `jit_set_map`.
        let meter = unsafe { &mut *ctx.meter };
        meter.fuel = u64::try_from(fuel).unwrap_or(0).saturating_add(ctx.excess);
        let r = crate::builtins::array_push(Some(&regs[a]), item, meter);
        let left = native_fuel(ctx, meter.fuel);
        ctx.exit_fuel = left;
        match r {
            Ok(()) => left,
            Err(e) => fail(ctx, e),
        }
    })
}

/// `Move` of a value without a known class (a string, array, map,
/// struct or enum): `dst` gets a copy of `src`, the reference swapped in
/// place when `dst` already holds the same variant (see [`assign`]). The
/// interpreter's `Move` clones and stores the same way, so nothing but the
/// path differs; it cannot fault.
pub(super) extern "C" fn jit_move(ctx: *mut JitCtx, base: *mut Value, dst: i64, src: i64) -> i64 {
    guarded(ctx, |ctx| {
        // SAFETY: see `frame`.
        let Some(regs) = (unsafe { frame(ctx, base) }) else {
            return fail(ctx, BAD_REG);
        };
        let Some([d, s]) = regs_in(regs, [dst, src]) else {
            return fail(ctx, BAD_REG);
        };
        // (`dst == src` is a no-op, and translated inline.)
        if let Ok([slot, from]) = regs.get_disjoint_mut([d, s]) {
            assign(slot, from);
        }
        0
    })
}

/// `pop()` (`CallBuiltin1` of `ArrayPop`): the last element into `dst`.
pub(super) extern "C" fn jit_pop(ctx: *mut JitCtx, base: *mut Value, dst: i64, arr: i64) -> i64 {
    guarded(ctx, |ctx| {
        // SAFETY: see `frame`.
        let Some(regs) = (unsafe { frame(ctx, base) }) else {
            return fail(ctx, BAD_REG);
        };
        let Some([d, a]) = regs_in(regs, [dst, arr]) else {
            return fail(ctx, BAD_REG);
        };
        let popped = match &regs[a] {
            Value::Array(items) => match items.try_borrow_mut() {
                Ok(mut items) => items.pop(),
                Err(_) => None,
            },
            _ => None,
        };
        let r = match popped {
            Some(v) => Ok(v),
            // Faults (and nothing changed): the builtin itself, which
            // builds the message.
            None => {
                // SAFETY: as in `jit_set_map`; the RNG pointer likewise.
                let (meter, rng) = unsafe { (&mut *ctx.meter, &mut *ctx.rng) };
                crate::builtins::exec(
                    crate::builtins::Builtin::ArrayPop,
                    std::slice::from_ref(&regs[a]),
                    rng,
                    meter,
                )
            }
        };
        match r {
            Ok(v) => {
                assign_owned(&mut regs[d], v);
                0
            }
            Err(e) => fail(ctx, e),
        }
    })
}

/// `CallHost`.
pub(super) extern "C" fn jit_call_host<C>(
    ctx: *mut JitCtx,
    base: *mut Value,
    import: i64,
    args: i64,
    dst: i64,
) -> i64 {
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
    // SAFETY: as in `jit_step`.
    let module = unsafe { &*ctx.module.cast::<Module<C>>() };
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let (Some(imp), Ok(args)) = (
        usize::try_from(import)
            .ok()
            .and_then(|i| module.imports.get(i)),
        u16::try_from(args),
    ) else {
        return fail(ctx, "internal error: invalid host import");
    };
    // SAFETY: the host context pointer is valid and unaliased during the
    // call (see the module docs); `C` is the module's host type.
    let host = unsafe { &mut *ctx.host.cast::<C>() };
    let Some(d) = usize::try_from(dst).ok().filter(|&d| d < regs.len()) else {
        return fail(ctx, BAD_REG);
    };
    // The result goes into its register inside the closure (what
    // `vm::call_host` and the interpreter's `set!` do, inlined): returning
    // the `Result<Value, _>` out of `catch_unwind` moves it twice right
    // after the host function wrote it piece by piece, which cost a third
    // of the call (133 against 95 ms for 10 M calls of `host.noop`). A
    // separate out-of-line function for the store costs 1.2 ns more per
    // call, a typed in-place store 1.1 ns more than this plain `put`.
    let r = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let start = usize::from(args);
        let result = match regs.get(start..start + imp.argc) {
            Some(argv) => imp.call(host, argv),
            None => Err("internal error: argument window out of range".to_string()),
        };
        match result {
            Ok(v) if v.shallow_matches(&imp.ret) => {
                put(&mut regs[d], v);
                Ok(())
            }
            other => crate::vm::host_result_error(imp, other).map(|_| ()),
        }
    }));
    match r {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => fail(ctx, e),
        Err(payload) => {
            record_panic(ctx, payload);
            fail(ctx, String::new())
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;

    thread_local! {
        /// Calls of [`maybe_panic`] left before it panics (0: never).
        pub(in crate::jit) static PANIC_IN: Cell<u32> = const { Cell::new(0) };
    }

    /// Panics on the `PANIC_IN`-th call (test-only fault injection).
    pub(super) fn maybe_panic() {
        let n = PANIC_IN.with(Cell::get);
        if n > 0 {
            PANIC_IN.with(|c| c.set(n - 1));
            assert!(n != 1, "injected helper panic");
        }
    }

    /// A second caught panic does not replace the first one's payload.
    #[test]
    fn the_first_panic_payload_is_kept() {
        let mut slot = None;
        super::keep_first(&mut slot, Box::new("first"));
        super::keep_first(&mut slot, Box::new("second"));
        let got = slot.and_then(|p| p.downcast_ref::<&str>().copied());
        assert_eq!(got, Some("first"));
    }
}
