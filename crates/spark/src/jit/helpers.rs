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
//! Helpers never unwind into machine code: panics (from host functions or
//! print handlers called by [`step`]) are caught, carried in the context and
//! resumed by `jit::enter` once the interpreter's state is consistent again.

use super::ctx::{EXIT_FAULT, JitCtx};
use super::step::{self, St, Step};
use crate::bytecode::Module;
use crate::value::Value;
use crate::vm::{Frame, put};
use std::panic::AssertUnwindSafe;

/// Addresses of the helpers, as machine code calls them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Helpers {
    pub drop_slot: usize,
    pub step: usize,
    pub resolve: usize,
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
}

impl Helpers {
    /// The helpers for host type `C`.
    pub(super) fn new<C>() -> Self {
        Self {
            drop_slot: jit_drop_slot as *const () as usize,
            step: jit_step::<C> as *const () as usize,
            resolve: jit_resolve::<C> as *const () as usize,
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
        }
    }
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
pub(super) extern "C" fn jit_drop_slot(slot: *mut Value) {
    // SAFETY: machine code passes a slot of the register stack or of the
    // globals (module invariants), which holds an initialized value and is
    // not referenced elsewhere while machine code runs.
    unsafe { *slot = Value::Unit };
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
            ctx.panic = Some(payload);
            fault_exit(ctx, base, func, pc + 1, left, String::new());
            -1
        }
    }
}

/// Machine code address of function `func` for a native call, compiling it
/// if it is still cold; 0 if it has none.
pub(super) extern "C" fn jit_resolve<C>(ctx: *mut JitCtx, func: i64) -> usize {
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
    // SAFETY: as in `jit_step`.
    let module = unsafe { &*ctx.module.cast::<Module<C>>() };
    match usize::try_from(func) {
        Ok(fi) => std::panic::catch_unwind(AssertUnwindSafe(|| module.jit.resolve(module, fi)))
            .unwrap_or(0),
        Err(_) => 0,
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
    let b = slot_index(ctx, base).unwrap_or(0);
    ctx.unwind.push(Frame {
        func: u32::try_from(func).unwrap_or(0),
        pc: u32::try_from(pc).unwrap_or(0),
        base: u32::try_from(b).unwrap_or(0),
        ret: u16::try_from(ret).unwrap_or(0),
    });
}

/// Drops the heap values in registers `start..end` of the frame at `base`
/// (a returning function with `clear_on_return`; plain values may stay,
/// as in the fast loop).
pub(super) extern "C" fn jit_release(ctx: *mut JitCtx, base: *mut Value, start: i64, end: i64) {
    // SAFETY: see the module docs.
    let ctx = unsafe { &*ctx };
    let Some(b) = slot_index(ctx, base) else {
        return;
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
/// stores the value into the caller's slot `retp`.
pub(super) extern "C" fn jit_ret_mem(
    ctx: *mut JitCtx,
    base: *mut Value,
    src: i64,
    retp: *mut Value,
    start: i64,
    end: i64,
) {
    let v = {
        // SAFETY: see the module docs.
        let c = unsafe { &*ctx };
        match (slot_index(c, base), usize::try_from(src)) {
            (Some(b), Ok(s)) if s < c.regs_len - b => {
                // SAFETY: slot `b + s` is inside the register stack.
                unsafe { std::mem::take(&mut *base.add(s)) }
            }
            _ => Value::Unit,
        }
    };
    if start < end {
        jit_release(ctx, base, start, end);
    }
    // SAFETY: `retp` is the caller's destination register slot (or the
    // context's `ret` field for the entered function), initialized and not
    // referenced elsewhere; no reference into the frame is alive here.
    unsafe { put(&mut *retp, v) };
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
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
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
    match src {
        Value::Bool(x) => typed!(Bool, x),
        Value::Int(x) => typed!(Int, x),
        Value::Float(x) => typed!(Float, x),
        Value::Vec2(x) => typed!(Vec2, x),
        Value::Vec3(x) => typed!(Vec3, x),
        Value::Quat(x) => typed!(Quat, x),
        Value::Entity(x) => typed!(Entity, x),
        other => put(slot, other.clone()),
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
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let fi = usize::try_from(field).unwrap_or(usize::MAX);
    let v = match usize::try_from(src).ok().and_then(|s| regs.get(s)) {
        Some(Value::Struct(s)) => s.fields.get(fi).map(copy_of),
        Some(Value::Enum(e)) => e.payload.get(fi).map(copy_of),
        _ => None,
    };
    match v {
        Some(v) => store_result(ctx, regs, dst, &v),
        None => fail(ctx, crate::builtins::TYPE_FAULT),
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
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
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
            Ok(a) => with_index(regs, idx, by_value, |i| match u8::try_from(field) {
                Ok(f) => crate::vm::get_index_field(a, i, f),
                Err(_) => crate::vm::get_index(a, i),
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

/// `SetIndex`.
pub(super) extern "C" fn jit_set_index(
    ctx: *mut JitCtx,
    base: *mut Value,
    arr: i64,
    idx: i64,
    by_value: i64,
    src: i64,
) -> i64 {
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
    // SAFETY: see `frame`.
    let Some(regs) = (unsafe { frame(ctx, base) }) else {
        return fail(ctx, BAD_REG);
    };
    let (Some(v), Some(a)) = (
        usize::try_from(src)
            .ok()
            .and_then(|s| regs.get(s))
            .map(copy_of),
        usize::try_from(arr).ok().and_then(|k| regs.get(k)),
    ) else {
        return fail(ctx, BAD_REG);
    };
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
    // SAFETY: see the module docs.
    let ctx = unsafe { &mut *ctx };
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
    let r = if glob >= 0 {
        // SAFETY: see `globals`.
        let g = unsafe { globals(ctx) };
        match usize::try_from(glob).ok().and_then(|k| g.get(k)) {
            Some(a) => with_index(regs, idx, by_value, |i| {
                crate::vm::set_index_field(a, i, field, v, meter, critical, &mut ctx.deferred)
            }),
            None => Some(Err("internal error: invalid global index".to_string())),
        }
    } else {
        match usize::try_from(arr).ok().and_then(|k| regs.get(k)) {
            Some(a) => with_index(regs, idx, by_value, |i| {
                crate::vm::set_index_field(a, i, field, v, meter, critical, &mut ctx.deferred)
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
    let r = std::panic::catch_unwind(AssertUnwindSafe(|| {
        crate::vm::call_host(imp, host, regs, args)
    }));
    match r {
        Ok(Ok(v)) => store_result(ctx, regs, dst, &v),
        Ok(Err(e)) => fail(ctx, e),
        Err(payload) => {
            ctx.panic = Some(payload);
            fail(ctx, String::new())
        }
    }
}
