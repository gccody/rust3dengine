//! The interpreter's fast loop.
//!
//! `Vm::interpret` handles every instruction, fault, the debugger and the
//! write-back sequences of in-place updates. That makes it one very large
//! function with dozens of variables live across its loop, and the register
//! allocator keeps even the program counter, the instruction budget and the
//! register pointer in stack slots there, reloading them for every
//! instruction.
//!
//! [`run`] executes the instructions of ordinary code (arithmetic, branches,
//! loops, loads and stores, calls and returns, host calls, builtins,
//! constructors, maps) in a smaller loop whose per-instruction state stays
//! in machine registers. Two details keep it that way: the state that only
//! some instructions need lives behind one pointer ([`Machine`]), and the
//! instruction is matched by reference, so each handler loads just the
//! operands it uses instead of every field being decoded into registers
//! before the dispatch.
//!
//! It hands control back to `interpret`, which then executes the
//! instruction at [`Machine::at`] itself, in two ways:
//!
//! * **Stopping** without side effects, at the instruction it cannot or
//!   should not complete: one it does not handle (write-back sequences,
//!   generic equality, shifts, `match` dispatch, messages, printing, ...),
//!   a fault detected before anything changed (an operand of an unexpected
//!   type, an index out of bounds, a missing key, a borrowed array), a
//!   shared struct to copy on write, a call that needs the frame or
//!   register stack to grow or exceeds a limit, the top-level return, or an
//!   exhausted budget. `interpret` re-executes that
//!   instruction with full semantics, including the fault and its message.
//!   Which instructions are handled here is measured, not exhaustive: each
//!   handler changes the code layout and register allocation of the whole
//!   loop, and the ones left out slowed the hot handlers by more than they
//!   would have saved.
//! * **Failing** with [`Cursor::fault`] set, for faults found after the
//!   instruction had effects (a host function that failed, a builtin or an
//!   allocation over its limit). The position is then past the
//!   instruction, as `interpret`'s own faults expect.
//!
//! Every instruction it completes behaves exactly as in `interpret`: same
//! result, same budget and allocation charges (`tests/fast_path.rs` checks
//! this by running programs both ways). `run` is only used while no
//! write-back sequence is open and no debugger watches lines.

use super::{
    Frame, concat, concat_n, for_each, for_map, host_result_error, new_array, new_map, new_struct,
    new_variant, put,
};
use crate::builtins::{self, Builtin, Plain};
use crate::bytecode::{Function, HostImport, Instr, Module, Reg};
use crate::map::KeyRef;
use crate::meter::Meter;
use crate::rng::Rng;
use crate::value::{Array, Value};
use std::rc::Rc;

/// Stores `$x` as a `Value::$R` into the place `$slot`, in place when the
/// slot already holds that variant.
macro_rules! store_typed {
    ($slot:expr, $R:ident, $x:expr) => {
        match &mut $slot {
            Value::$R(s) => *s = $x,
            s => put(s, Value::$R($x)),
        }
    };
}

/// Stores the result `$r` of a plain builtin (a [`Plain`]) into the place
/// `$slot`, typed and in place.
macro_rules! store_plain {
    ($slot:expr, $r:expr) => {
        match $r {
            Plain::Float(x) => store_typed!($slot, Float, x),
            Plain::Int(x) => store_typed!($slot, Int, x),
            Plain::Vec3(x) => store_typed!($slot, Vec3, x),
            Plain::Vec2(x) => store_typed!($slot, Vec2, x),
            Plain::Quat(x) => store_typed!($slot, Quat, x),
        }
    };
}

/// Writes a copy of `$src` (a `&Value`) into the place `$slot`.
///
/// `put(slot, src.clone())` builds the copy in a stack temporary, piece by
/// piece (tag, then payload), and copies it into the slot with wider
/// loads, which the CPU cannot forward from the narrower stores: every
/// register move, element read and element write stalled on it. Here plain
/// data goes through machine registers straight into the slot (typed, so a
/// slot that already holds that variant is just overwritten), and heap
/// values have their reference cloned into the slot the same way. `$src`
/// may live in the same register file as `$slot`:
/// its borrow ends when the payload has been read.
macro_rules! assign {
    ($slot:expr, $src:expr) => {
        match $src {
            Value::Int(x) => {
                let x = *x;
                store_typed!($slot, Int, x)
            }
            Value::Float(x) => {
                let x = *x;
                store_typed!($slot, Float, x)
            }
            Value::Bool(x) => {
                let x = *x;
                store_typed!($slot, Bool, x)
            }
            Value::Vec3(x) => {
                let x = *x;
                store_typed!($slot, Vec3, x)
            }
            Value::Vec2(x) => {
                let x = *x;
                store_typed!($slot, Vec2, x)
            }
            Value::Quat(x) => {
                let x = *x;
                store_typed!($slot, Quat, x)
            }
            Value::Entity(x) => {
                let x = *x;
                store_typed!($slot, Entity, x)
            }
            Value::Str(x) => {
                let x = Rc::clone(x);
                store_typed!($slot, Str, x)
            }
            Value::Struct(x) => {
                let x = Rc::clone(x);
                store_typed!($slot, Struct, x)
            }
            Value::Array(x) => {
                let x = Rc::clone(x);
                store_typed!($slot, Array, x)
            }
            Value::Map(x) => {
                let x = Rc::clone(x);
                store_typed!($slot, Map, x)
            }
            Value::Enum(x) => {
                let x = Rc::clone(x);
                store_typed!($slot, Enum, x)
            }
            Value::Unit => put(&mut $slot, Value::Unit),
        }
    };
}

/// Moves `v` into `slot`, typed and in place, like `assign!` does for a
/// reference: results that come back from out-of-line functions (a
/// constructor, a host function) sit in memory written piece by piece, and
/// copying them whole into the register would stall like the `put` of a
/// clone does (see `assign!`). Matching on the variant reads the tag and
/// the payload with the widths they were written with, and a reference
/// moves without a count update.
#[inline(always)]
fn put_owned(slot: &mut Value, v: Value) {
    match v {
        Value::Int(x) => store_typed!(*slot, Int, x),
        Value::Float(x) => store_typed!(*slot, Float, x),
        Value::Bool(x) => store_typed!(*slot, Bool, x),
        Value::Vec3(x) => store_typed!(*slot, Vec3, x),
        Value::Vec2(x) => store_typed!(*slot, Vec2, x),
        Value::Quat(x) => store_typed!(*slot, Quat, x),
        Value::Entity(x) => store_typed!(*slot, Entity, x),
        Value::Str(x) => store_typed!(*slot, Str, x),
        Value::Struct(x) => store_typed!(*slot, Struct, x),
        Value::Array(x) => store_typed!(*slot, Array, x),
        Value::Map(x) => store_typed!(*slot, Map, x),
        Value::Enum(x) => store_typed!(*slot, Enum, x),
        Value::Unit => put(slot, Value::Unit),
    }
}

/// Field `field` of the struct (or enum payload) `v`.
#[inline(always)]
fn field_of(v: &Value, field: usize) -> Option<&Value> {
    match v {
        Value::Struct(s) => s.fields.get(field),
        Value::Enum(e) => e.payload.get(field),
        _ => None,
    }
}

/// Copies element `k` of `items` into `slot`, typed and in place: an
/// unboxed element is stored straight into the register's payload when the
/// register already holds that variant, without building a [`Value`].
/// `false` if `k` is out of bounds. Shared with `interpret`.
#[inline(always)]
pub(super) fn load_elem(items: &Array, k: usize, slot: &mut Value) -> bool {
    macro_rules! typed {
        ($v:expr, $R:ident) => {
            match $v.get(k) {
                Some(&x) => {
                    store_typed!(*slot, $R, x);
                    true
                }
                None => false,
            }
        };
    }
    match items {
        Array::Values(v) => match v.get(k) {
            Some(x) => {
                assign!(*slot, x);
                true
            }
            None => false,
        },
        Array::Bool(v) => typed!(v, Bool),
        Array::Int(v) => typed!(v, Int),
        Array::Float(v) => typed!(v, Float),
        Array::Vec2(v) => typed!(v, Vec2),
        Array::Vec3(v) => typed!(v, Vec3),
        Array::Quat(v) => typed!(v, Quat),
        Array::Entity(v) => typed!(v, Entity),
    }
}

/// Stores a copy of `src` as element `k` of `items`, in place. `false`
/// (and no change) if `k` is out of bounds or `src` does not fit the
/// storage kind (`interpret` then generalizes the array).
#[inline(always)]
fn store_elem(items: &mut Array, k: usize, src: &Value) -> bool {
    macro_rules! typed {
        ($v:expr, $x:expr) => {
            match $v.get_mut(k) {
                Some(slot) => {
                    *slot = *$x;
                    true
                }
                None => false,
            }
        };
    }
    match (items, src) {
        (Array::Values(v), src) => match v.get_mut(k) {
            Some(slot) => {
                assign!(*slot, src);
                true
            }
            None => false,
        },
        (Array::Bool(v), Value::Bool(x)) => typed!(v, x),
        (Array::Int(v), Value::Int(x)) => typed!(v, x),
        (Array::Float(v), Value::Float(x)) => typed!(v, x),
        (Array::Vec2(v), Value::Vec2(x)) => typed!(v, x),
        (Array::Vec3(v), Value::Vec3(x)) => typed!(v, x),
        (Array::Quat(v), Value::Quat(x)) => typed!(v, x),
        (Array::Entity(v), Value::Entity(x)) => typed!(v, x),
        _ => false,
    }
}

/// Runs `$body` with `$item` bound to `arr[idx]` (a `&Value`) of an array
/// stored as values (struct elements always are), or runs `$else` for
/// anything but an in-bounds read of such an array that is not borrowed.
macro_rules! with_index {
    ($arr:expr, $idx:expr, |$item:ident| $body:expr, $else:expr) => {{
        let found = match ($arr, $idx) {
            (Value::Array(items), Value::Int(i)) => match items.try_borrow() {
                Ok(items) => match (&*items, usize::try_from(*i)) {
                    (Array::Values(items), Ok(k)) => match items.get(k) {
                        Some($item) => {
                            $body;
                            true
                        }
                        None => false,
                    },
                    _ => false,
                },
                Err(_) => false,
            },
            _ => false,
        };
        if !found {
            $else
        }
    }};
}

/// Field `field` of the struct in `arr[idx]` if that struct is not shared
/// (no copy on write needed), as a `&mut Value` for `$body`; `$else` runs
/// in every other case.
macro_rules! with_index_field_mut {
    ($arr:expr, $idx:expr, $field:expr, |$slot:ident| $body:expr, $else:expr) => {{
        let found = match ($arr, $idx) {
            (Value::Array(items), Value::Int(i)) => match items.try_borrow_mut() {
                Ok(mut items) => match (&mut *items, usize::try_from(*i)) {
                    (Array::Values(items), Ok(k)) => match items.get_mut(k) {
                        Some(Value::Struct(s)) => {
                            match Rc::get_mut(s).and_then(|s| s.fields.get_mut(usize::from($field)))
                            {
                                Some($slot) => {
                                    $body;
                                    true
                                }
                                None => false,
                            }
                        }
                        _ => false,
                    },
                    _ => false,
                },
                Err(_) => false,
            },
            _ => false,
        };
        if !found {
            $else
        }
    }};
}

/// A looked-up value on its way into a register: plain data stays in
/// machine registers and is stored typed and in place, as `assign!` does
/// (see its docs); anything else is a cloned [`Value`].
enum Got {
    Int(i64),
    Float(f64),
    Bool(bool),
    Other(Value),
}

impl Got {
    #[inline(always)]
    fn of(v: &Value) -> Got {
        match v {
            Value::Int(x) => Got::Int(*x),
            Value::Float(x) => Got::Float(*x),
            Value::Bool(x) => Got::Bool(*x),
            v => Got::Other(v.clone()),
        }
    }
}

/// `regs[dst] = map.get(key, default)` (`MapGetOr`, with the default in the
/// register after the key), or `regs[dst] = map[key]` when `default` is
/// false (`GetMap`). Returns `false`, having changed nothing, when the
/// instruction needs the full interpreter: a fault (not a map, not a valid
/// key, map borrowed by the host; `map_fault` says which), or a missing
/// key for `map[key]`.
///
/// Out of line, so that the lookup does not take machine registers from the
/// fast loop. The registers are the loop's fixed-size window, so none of
/// the accesses is bounds checked. The value is copied out of the map
/// before the result register is written (the map lives in the same file).
#[inline(never)]
fn map_get_into<const W: usize>(
    regs: &mut [Value; W],
    dst: Reg,
    map: Reg,
    key: Reg,
    default: bool,
) -> bool {
    let got = {
        let Value::Map(m) = &regs[usize::from(map) & (W - 1)] else {
            return false;
        };
        let Ok(t) = m.try_borrow() else { return false };
        match t.lookup(&regs[usize::from(key) & (W - 1)]) {
            Some(Some(v)) => Got::of(v),
            Some(None) if default => match regs.get(usize::from(key) + 1) {
                Some(d) => Got::of(d),
                None => return false,
            },
            _ => return false,
        }
    };
    let slot = &mut regs[usize::from(dst) & (W - 1)];
    match got {
        Got::Int(x) => store_typed!(*slot, Int, x),
        Got::Float(x) => store_typed!(*slot, Float, x),
        Got::Bool(x) => store_typed!(*slot, Bool, x),
        Got::Other(v) => put(slot, v),
    }
    true
}

/// `regs[dst] = map.has(key)` (`MapHas`); `false` for a fault, as
/// [`map_get_into`].
#[inline(never)]
fn map_has_into<const W: usize>(regs: &mut [Value; W], dst: Reg, map: Reg, key: Reg) -> bool {
    let has = {
        let Value::Map(m) = &regs[usize::from(map) & (W - 1)] else {
            return false;
        };
        let Ok(m) = m.try_borrow() else { return false };
        match m.lookup(&regs[usize::from(key) & (W - 1)]) {
            Some(v) => v.is_some(),
            None => return false,
        }
    };
    store_typed!(regs[usize::from(dst) & (W - 1)], Bool, has);
    true
}

/// `regs[dst] = map.remove(key)` (`MapRemove`); `false` for a fault, as
/// [`map_get_into`].
#[inline(never)]
fn map_remove_into<const W: usize>(regs: &mut [Value; W], dst: Reg, map: Reg, key: Reg) -> bool {
    let removed = {
        let Value::Map(m) = &regs[usize::from(map) & (W - 1)] else {
            return false;
        };
        let (Ok(mut m), Some(k)) = (
            m.try_borrow_mut(),
            KeyRef::from_value(&regs[usize::from(key) & (W - 1)]),
        ) else {
            return false;
        };
        m.remove_ref(k).is_some()
    };
    store_typed!(regs[usize::from(dst) & (W - 1)], Bool, removed);
    true
}

/// Calls host import `imp` with the argument window at `args` and stores
/// its checked result in register `dst` (`CallHost`; see [`call_host`]).
/// The result goes from the host function's return slot straight into the
/// register (`put_owned`), without passing through a second return value.
#[inline(never)]
fn call_host_into<C, const W: usize>(
    imp: &HostImport<C>,
    ctx: &mut C,
    regs: &mut [Value; W],
    args: Reg,
    dst: Reg,
) -> Result<(), String> {
    let start = usize::from(args);
    let result = match regs.get(start..start + imp.argc) {
        Some(argv) => (imp.func)(ctx, argv),
        None => Err("internal error: argument window out of range".to_string()),
    };
    match result {
        Ok(v) if v.shallow_matches(&imp.ret) => {
            put_owned(&mut regs[usize::from(dst) & (W - 1)], v);
            Ok(())
        }
        other => host_result_error(imp, other).map(|_| ()),
    }
}

/// Releases the heap values a returning frame of `f` holds, as
/// `finish_frame` does (a `mut fn` keeps `this` in register 0 for the
/// caller to write back). Plain data needs no clearing: no register is read
/// before it is written. Out of line, so that the loop in it does not take
/// machine registers from the fast loop.
#[inline(never)]
fn release_frame(f: &Function, regs: &mut [Value]) {
    let start = usize::from(f.keep_receiver);
    let end = (f.num_regs as usize).clamp(start, regs.len());
    for r in &mut regs[start..end] {
        if r.owns_heap() {
            *r = Value::Unit;
        }
    }
}

/// The VM state the fast loop works on besides its position.
pub(super) struct Machine<'a, 'm, C> {
    /// The whole register stack (frames are windows into it).
    pub regs: &'a mut Vec<Value>,
    pub frames: &'a mut Vec<Frame>,
    pub module: &'m Module<C>,
    pub globals: &'a mut [Value],
    pub ctx: &'a mut C,
    pub meter: &'a mut Meter,
    pub rng: &'a mut Rng,
    pub self_entity: u64,
    pub max_depth: usize,
    pub max_regs: usize,
    /// Where execution stands; [`run`] advances it.
    pub at: Cursor<'m>,
    /// Heat units per call for the JIT's hotness counters (0: off).
    pub jit_step: i32,
    /// Loop back-edges left until the next JIT poll.
    pub ticks: i32,
    /// Back-edges between JIT polls.
    pub tick_interval: i32,
    /// Set when [`run`] stopped so that `interpret` polls the JIT at the
    /// current position (a hot call target or loop header).
    pub jit_poll: bool,
}

/// A position in the program.
pub(super) struct Cursor<'m> {
    pub f: &'m Function,
    pub cur: u32,
    pub base: usize,
    pub pc: usize,
    pub budget: u64,
    /// A fault raised after the instruction before `pc` had effects.
    pub fault: Option<String>,
}

/// Runs instructions from `at` until one needs the full interpreter (see
/// the module docs).
#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
#[inline(never)]
pub(super) fn run<C, const W: usize>(m: &mut Machine<'_, '_, C>) {
    // Only the state every instruction uses lives in locals: the budget,
    // the position, the code and the register window. Everything else
    // (including the current function) is read through `m`, so that the
    // locals fit in the machine registers that survive calls.
    let mut fuel = m.at.budget;
    // One iteration per frame switch: inside a frame, the function, its
    // code and the register window are loop invariants, which keeps them
    // in machine registers.
    'frame: loop {
        let code = m.at.f.code.as_slice();
        let mut p = m.at.pc;
        let Some(regs) = m
            .regs
            .get_mut(m.at.base..)
            .and_then(|s| s.first_chunk_mut::<W>())
        else {
            break;
        };
        while let Some(ip) = code.get(p) {
            if fuel == 0 {
                break;
            }
            let mut next = p + 1;

            macro_rules! reg {
                ($r:expr) => {
                    regs[($r as usize) & (W - 1)]
                };
            }
            macro_rules! set {
                ($r:expr, $v:expr) => {{
                    let v = $v;
                    put(&mut reg!($r), v);
                }};
            }
            // Like `set!`, for a result that was built out of line (see
            // `put_owned`).
            macro_rules! set_owned {
                ($r:expr, $v:expr) => {{
                    let v = $v;
                    put_owned(&mut reg!($r), v);
                }};
            }
            // Ends the run with a fault, after the instruction had effects.
            macro_rules! fail {
                ($e:expr) => {{
                    m.at.fault = Some($e);
                    fuel -= 1;
                    p += 1;
                    break;
                }};
            }
            // Runs a metered operation with the meter's fuel in sync with
            // the budget (`interpret` charges an instruction before running
            // it; this loop after).
            macro_rules! metered {
                ($e:expr) => {{
                    m.meter.fuel = fuel - 1;
                    let r = $e;
                    fuel = m.meter.fuel + 1;
                    match r {
                        Ok(v) => v,
                        Err(e) => fail!(e),
                    }
                }};
            }
            // Writes a result of variant `$R`, in place when the register
            // already holds that variant.
            macro_rules! set_typed {
                ($r:expr, $R:ident, $v:expr) => {{
                    let v = $v;
                    match &mut reg!($r) {
                        Value::$R(slot) => *slot = v,
                        slot => put(slot, Value::$R(v)),
                    }
                }};
            }
            macro_rules! bin {
                ($dst:expr, $a:expr, $b:expr, $A:ident, $B:ident, |$x:ident, $y:ident| $R:ident($out:expr)) => {{
                    let v = match (&reg!($a), &reg!($b)) {
                        (Value::$A($x), Value::$B($y)) => {
                            let ($x, $y) = (*$x, *$y);
                            $out
                        }
                        _ => break,
                    };
                    set_typed!($dst, $R, v);
                }};
            }
            macro_rules! un {
                ($dst:expr, $src:expr, $A:ident, |$x:ident| $R:ident($out:expr)) => {{
                    let v = match &reg!($src) {
                        Value::$A($x) => {
                            let $x = *$x;
                            $out
                        }
                        _ => break,
                    };
                    set_typed!($dst, $R, v);
                }};
            }
            macro_rules! kop {
                ($pool:ident, $dst:expr, $a:expr, $k:expr, $A:ident, |$x:ident, $c:ident| $R:ident($out:expr)) => {{
                    let Some(&$c) = m.at.f.$pool.get($k as usize) else {
                        break;
                    };
                    un!($dst, $a, $A, |$x| $R($out))
                }};
            }
            macro_rules! fk {
                ($dst:expr, $a:expr, $k:expr, |$x:ident, $c:ident| $R:ident($out:expr)) => {{
                    let Some(&$c) = m.at.f.fconsts.get($k as usize) else {
                        break;
                    };
                    un!($dst, $a, Float, |$x| $R($out))
                }};
            }
            macro_rules! jcmp {
            ($a:expr, $b:expr, $A:ident, $target:expr, $when:expr, $op:tt) => {{
                let holds = match (&reg!($a), &reg!($b)) {
                    (Value::$A(x), Value::$A(y)) => *x $op *y,
                    _ => break,
                };
                if holds == $when {
                    next = $target as usize;
                }
            }};
        }
            macro_rules! jimm {
            ($a:expr, $imm:expr, $target:expr, $op:tt) => {{
                let holds = match &reg!($a) {
                    Value::Int(x) => *x $op i64::from($imm),
                    _ => break,
                };
                if !holds {
                    next = $target as usize;
                }
            }};
        }
            macro_rules! jk {
            ($a:expr, $k:expr, $target:expr, $when:expr, $op:tt) => {{
                let Some(&c) = m.at.f.fconsts.get($k as usize) else {
                    break;
                };
                let holds = match &reg!($a) {
                    Value::Float(x) => *x $op c,
                    _ => break,
                };
                if holds == $when {
                    next = $target as usize;
                }
            }};
        }

            match *ip {
                Instr::Move { dst, src } => assign!(reg!(dst), &reg!(src)),
                Instr::LoadInt { dst, value } => set!(dst, Value::Int(i64::from(value))),
                Instr::LoadBool { dst, value } => set!(dst, Value::Bool(value)),
                Instr::LoadConst { dst, idx } => match m.at.f.consts.get(idx as usize) {
                    Some(v) => assign!(reg!(dst), v),
                    None => break,
                },
                Instr::LoadSelf { dst } => set!(dst, Value::Entity(m.self_entity)),
                Instr::GetGlobal { dst, idx } => match m.globals.get(idx as usize) {
                    Some(v) => assign!(reg!(dst), v),
                    None => break,
                },
                Instr::SetGlobal { idx, src } => match m.globals.get_mut(idx as usize) {
                    Some(slot) => assign!(*slot, &reg!(src)),
                    None => break,
                },

                #[allow(clippy::cast_precision_loss)]
                Instr::IntToFloat { dst, src } => un!(dst, src, Int, |x| Float(x as f64)),
                Instr::Not { dst, src } => un!(dst, src, Bool, |x| Bool(!x)),
                Instr::NegInt { dst, src } => un!(dst, src, Int, |x| Int(x.wrapping_neg())),
                Instr::NegFloat { dst, src } => un!(dst, src, Float, |x| Float(-x)),
                Instr::NegVec2 { dst, src } => un!(dst, src, Vec2, |x| Vec2(-x)),
                Instr::NegVec3 { dst, src } => un!(dst, src, Vec3, |x| Vec3(-x)),

                Instr::AddInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Int(x.wrapping_add(y)))
                }
                Instr::SubInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Int(x.wrapping_sub(y)))
                }
                Instr::MulInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Int(x.wrapping_mul(y)))
                }
                Instr::BitAnd { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Int(x & y)),
                Instr::BitOr { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Int(x | y)),
                Instr::BitXor { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Int(x ^ y)),
                Instr::DivInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Int(match y {
                        0 => break,
                        y => x.wrapping_div(y),
                    }));
                }
                Instr::RemInt { dst, a, b } => {
                    bin!(dst, a, b, Int, Int, |x, y| Int(match y {
                        0 => break,
                        y => x.wrapping_rem(y),
                    }));
                }
                Instr::AddFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Float(x + y)),
                Instr::SubFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Float(x - y)),
                Instr::MulFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Float(x * y)),
                Instr::DivFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Float(x / y)),

                Instr::LtInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Bool(x < y)),
                Instr::LeInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Bool(x <= y)),
                Instr::EqInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Bool(x == y)),
                Instr::NeInt { dst, a, b } => bin!(dst, a, b, Int, Int, |x, y| Bool(x != y)),
                Instr::LtFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Bool(x < y)),
                Instr::LeFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Bool(x <= y)),
                #[allow(clippy::float_cmp)]
                Instr::EqFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Bool(x == y)),
                #[allow(clippy::float_cmp)]
                Instr::NeFloat { dst, a, b } => bin!(dst, a, b, Float, Float, |x, y| Bool(x != y)),

                Instr::AddVec2 { dst, a, b } => bin!(dst, a, b, Vec2, Vec2, |x, y| Vec2(x + y)),
                Instr::SubVec2 { dst, a, b } => bin!(dst, a, b, Vec2, Vec2, |x, y| Vec2(x - y)),
                Instr::MulVec2 { dst, a, b } => bin!(dst, a, b, Vec2, Vec2, |x, y| Vec2(x * y)),
                Instr::DivVec2 { dst, a, b } => bin!(dst, a, b, Vec2, Vec2, |x, y| Vec2(x / y)),
                Instr::MulVec2Float { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Float, |x, y| Vec2(x * (y as f32)));
                }
                Instr::DivVec2Float { dst, a, b } => {
                    bin!(dst, a, b, Vec2, Float, |x, y| Vec2(x / (y as f32)));
                }
                Instr::AddVec3 { dst, a, b } => bin!(dst, a, b, Vec3, Vec3, |x, y| Vec3(x + y)),
                Instr::SubVec3 { dst, a, b } => bin!(dst, a, b, Vec3, Vec3, |x, y| Vec3(x - y)),
                Instr::MulVec3 { dst, a, b } => bin!(dst, a, b, Vec3, Vec3, |x, y| Vec3(x * y)),
                Instr::DivVec3 { dst, a, b } => bin!(dst, a, b, Vec3, Vec3, |x, y| Vec3(x / y)),
                Instr::MulVec3Float { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Float, |x, y| Vec3(x * (y as f32)));
                }
                Instr::DivVec3Float { dst, a, b } => {
                    bin!(dst, a, b, Vec3, Float, |x, y| Vec3(x / (y as f32)));
                }
                Instr::MulQuat { dst, a, b } => bin!(dst, a, b, Quat, Quat, |x, y| Quat(x * y)),
                Instr::MulQuatVec3 { dst, a, b } => bin!(dst, a, b, Quat, Vec3, |x, y| Vec3(x * y)),

                Instr::AddIntImm { dst, a, imm } => {
                    un!(dst, a, Int, |x| Int(x.wrapping_add(i64::from(imm))));
                }
                Instr::LtIntImm { dst, a, imm } => un!(dst, a, Int, |x| Bool(x < i64::from(imm))),
                Instr::LeIntImm { dst, a, imm } => un!(dst, a, Int, |x| Bool(x <= i64::from(imm))),
                Instr::GtIntImm { dst, a, imm } => un!(dst, a, Int, |x| Bool(x > i64::from(imm))),
                Instr::GeIntImm { dst, a, imm } => un!(dst, a, Int, |x| Bool(x >= i64::from(imm))),
                Instr::EqIntImm { dst, a, imm } => un!(dst, a, Int, |x| Bool(x == i64::from(imm))),
                Instr::NeIntImm { dst, a, imm } => un!(dst, a, Int, |x| Bool(x != i64::from(imm))),
                Instr::AddFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Float(x + c)),
                Instr::SubFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Float(x - c)),
                Instr::MulFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Float(x * c)),
                Instr::DivFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Float(x / c)),
                Instr::MulIntK { dst, a, k } => {
                    kop!(iconsts, dst, a, k, Int, |x, c| Int(x.wrapping_mul(c)));
                }
                Instr::DivIntK { dst, a, k } => {
                    kop!(iconsts, dst, a, k, Int, |x, c| Int(match c {
                        0 => break,
                        c => x.wrapping_div(c),
                    }))
                }
                Instr::RemIntK { dst, a, k } => {
                    kop!(iconsts, dst, a, k, Int, |x, c| Int(match c {
                        0 => break,
                        c => x.wrapping_rem(c),
                    }))
                }
                Instr::MulVec2FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec2, |x, c| Vec2(x * (c as f32)));
                }
                Instr::DivVec2FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec2, |x, c| Vec2(x / (c as f32)));
                }
                Instr::MulVec3FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec3, |x, c| Vec3(x * (c as f32)));
                }
                Instr::DivVec3FloatK { dst, a, k } => {
                    kop!(fconsts, dst, a, k, Vec3, |x, c| Vec3(x / (c as f32)));
                }
                Instr::LtFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Bool(x < c)),
                Instr::LeFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Bool(x <= c)),
                Instr::GtFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Bool(x > c)),
                Instr::GeFloatK { dst, a, k } => fk!(dst, a, k, |x, c| Bool(x >= c)),

                Instr::GetComp { dst, src, comp } => {
                    let x = match (&reg!(src), comp) {
                        (Value::Vec2(v), 0) => v.x,
                        (Value::Vec2(v), 1) => v.y,
                        (Value::Vec3(v), 0) => v.x,
                        (Value::Vec3(v), 1) => v.y,
                        (Value::Vec3(v), 2) => v.z,
                        (Value::Quat(q), 0) => q.x,
                        (Value::Quat(q), 1) => q.y,
                        (Value::Quat(q), 2) => q.z,
                        (Value::Quat(q), 3) => q.w,
                        _ => break,
                    };
                    set_typed!(dst, Float, f64::from(x));
                }
                Instr::SetComp { dst, comp, src } => {
                    let Value::Float(x) = reg!(src) else { break };
                    let x = x as f32;
                    let slot = match (&mut reg!(dst), comp) {
                        (Value::Vec2(v), 0) => &mut v.x,
                        (Value::Vec2(v), 1) => &mut v.y,
                        (Value::Vec3(v), 0) => &mut v.x,
                        (Value::Vec3(v), 1) => &mut v.y,
                        (Value::Vec3(v), 2) => &mut v.z,
                        (Value::Quat(q), 0) => &mut q.x,
                        (Value::Quat(q), 1) => &mut q.y,
                        (Value::Quat(q), 2) => &mut q.z,
                        (Value::Quat(q), 3) => &mut q.w,
                        _ => break,
                    };
                    *slot = x;
                }

                Instr::GetIndex { dst, arr, idx } => {
                    // `j = next[j]` reads the index from the destination, so
                    // it is read first; a destination that is the array
                    // itself goes to `interpret`.
                    let Value::Int(i) = reg!(idx) else { break };
                    let Ok(k) = usize::try_from(i) else { break };
                    let Ok([d, a]) = regs.get_disjoint_mut([dst as usize, arr as usize]) else {
                        break;
                    };
                    let Value::Array(items) = &*a else { break };
                    let Ok(items) = items.try_borrow() else { break };
                    if !load_elem(&items, k, d) {
                        break;
                    }
                }
                Instr::SetIndex { arr, idx, src } => {
                    let (Value::Array(items), Value::Int(i)) = (&reg!(arr), &reg!(idx)) else {
                        break;
                    };
                    let Ok(k) = usize::try_from(*i) else { break };
                    let Ok(mut items) = items.try_borrow_mut() else {
                        break;
                    };
                    if !store_elem(&mut items, k, &reg!(src)) {
                        break;
                    }
                }
                Instr::GetIndexField {
                    dst,
                    arr,
                    idx,
                    field,
                } => {
                    let Value::Int(i) = reg!(idx) else { break };
                    let i = Value::Int(i);
                    let Ok([d, a]) = regs.get_disjoint_mut([dst as usize, arr as usize]) else {
                        break;
                    };
                    with_index!(
                        &*a,
                        &i,
                        |item| match field_of(item, usize::from(field)) {
                            Some(v) => assign!(*d, v),
                            None => break,
                        },
                        break
                    );
                }
                Instr::SetIndexField {
                    arr,
                    idx,
                    field,
                    src,
                } => {
                    with_index_field_mut!(
                        &reg!(arr),
                        &reg!(idx),
                        field,
                        |slot| assign!(*slot, &reg!(src)),
                        break
                    );
                }
                Instr::GetGlobalIndex { dst, glob, idx } => {
                    let Value::Int(i) = reg!(idx) else { break };
                    let Ok(k) = usize::try_from(i) else { break };
                    let Some(Value::Array(items)) = m.globals.get(glob as usize) else {
                        break;
                    };
                    let Ok(items) = items.try_borrow() else { break };
                    if !load_elem(&items, k, &mut reg!(dst)) {
                        break;
                    }
                }
                Instr::GetGlobalIndexField {
                    dst,
                    glob,
                    idx,
                    field,
                } => {
                    let Value::Int(i) = reg!(idx) else { break };
                    let i = Value::Int(i);
                    let Some(arr) = m.globals.get(glob as usize) else {
                        break;
                    };
                    with_index!(
                        arr,
                        &i,
                        |item| match field_of(item, usize::from(field)) {
                            Some(v) => assign!(reg!(dst), v),
                            None => break,
                        },
                        break
                    );
                }
                Instr::SetGlobalIndexField {
                    glob,
                    idx,
                    field,
                    src,
                } => {
                    let Some(arr) = m.globals.get(glob as usize) else {
                        break;
                    };
                    with_index_field_mut!(
                        arr,
                        &reg!(idx),
                        field,
                        |slot| assign!(*slot, &reg!(src)),
                        break
                    );
                }
                Instr::GetField { dst, src, field } => {
                    match field_of(&reg!(src), usize::from(field)) {
                        Some(v) => assign!(reg!(dst), v),
                        None => break,
                    }
                }
                Instr::SetField { dst, field, src } => {
                    let v = reg!(src).clone();
                    // A shared struct is copied on write, which is charged:
                    // `interpret` does that.
                    let slot = match &mut reg!(dst) {
                        Value::Struct(s) => {
                            Rc::get_mut(s).and_then(|s| s.fields.get_mut(usize::from(field)))
                        }
                        _ => None,
                    };
                    match slot {
                        Some(slot) => put(slot, v),
                        None => break,
                    }
                }
                Instr::Take { dst, src } => {
                    let v = std::mem::take(&mut reg!(src));
                    set!(dst, v);
                }
                Instr::GetTag { dst, src } => match &reg!(src) {
                    Value::Enum(e) => set_typed!(dst, Int, i64::from(e.tag)),
                    _ => break,
                },

                Instr::Concat { dst, a, b } => {
                    let v = metered!(concat(&reg!(a), &reg!(b), m.meter));
                    set_owned!(dst, v);
                }
                Instr::ConcatN { dst, start, count } => {
                    let v = metered!(concat_n(&regs[..], start, count, m.meter));
                    set_owned!(dst, v);
                }
                Instr::NewArray { dst, start, count } => {
                    let v = metered!(new_array(&regs[..], start, count, m.meter));
                    set_owned!(dst, v);
                }
                Instr::NewStruct { dst, start, ty } => {
                    let v = metered!(new_struct(m.module, &regs[..], start, ty, m.meter));
                    set_owned!(dst, v);
                }
                Instr::NewVariant { dst, start, ctor } => {
                    let v = metered!(new_variant(m.module, &regs[..], start, ctor, m.meter));
                    set_owned!(dst, v);
                }
                Instr::ForEach { base, target } => match for_each(&mut regs[..], base) {
                    Ok(true) => {}
                    Ok(false) => next = target as usize,
                    Err(_) => break,
                },

                Instr::NewMap { dst, start, count } => {
                    let v = metered!(new_map(&regs[..], start, count, m.meter));
                    set!(dst, v);
                }
                Instr::GetMap { dst, map, key } => {
                    if !map_get_into(regs, dst, map, key, false) {
                        break;
                    }
                }
                Instr::MapHas { dst, map, key } => {
                    if !map_has_into(regs, dst, map, key) {
                        break;
                    }
                }
                Instr::MapGetOr { dst, map, key } => {
                    if !map_get_into(regs, dst, map, key, true) {
                        break;
                    }
                }
                Instr::MapRemove { dst, map, key } => {
                    if !map_remove_into(regs, dst, map, key) {
                        break;
                    }
                }
                Instr::SetMap { map, key, src } => {
                    let (Value::Map(map), Some(_)) = (&reg!(map), KeyRef::from_value(&reg!(key)))
                    else {
                        break;
                    };
                    let v = reg!(src).clone();
                    metered!(builtins::map_set(map, &reg!(key), v, m.meter));
                }
                Instr::ForMap { base, target } => match for_map(&mut regs[..], base) {
                    Ok(true) => {}
                    Ok(false) => next = target as usize,
                    Err(_) => break,
                },

                Instr::CallHost { import, args, dst } => {
                    let Some(imp) = m.module.imports.get(import as usize) else {
                        break;
                    };
                    if let Err(e) = call_host_into(imp, m.ctx, regs, args, dst) {
                        fail!(e);
                    }
                }
                Instr::CallBuiltin { builtin, args, dst } => {
                    let argv = regs.get(args as usize..).unwrap_or(&[]);
                    let v = match builtins::pure_window(builtin, argv) {
                        Some(v) => v,
                        None => metered!(builtins::exec(builtin, argv, m.rng, m.meter)),
                    };
                    set_owned!(dst, v);
                }
                Instr::CallBuiltin2 { builtin, dst, a, b } => {
                    // The plain builtins never fail on well-typed arguments;
                    // anything else is a fault `interpret` reports.
                    match builtins::plain2(builtin, &reg!(a), &reg!(b)) {
                        Some(r) => store_plain!(reg!(dst), r),
                        None => break,
                    }
                }
                Instr::CallBuiltin1 { builtin, dst, src } => {
                    if builtin.plain_arity() == Some(1) {
                        match builtins::plain1(builtin, &reg!(src)) {
                            Some(r) => store_plain!(reg!(dst), r),
                            None => break,
                        }
                    } else {
                        let v = match (builtin, &reg!(src)) {
                            (Builtin::ArrayLen, Value::Array(items)) => match items.try_borrow() {
                                Ok(items) => {
                                    Value::Int(i64::try_from(items.len()).unwrap_or(i64::MAX))
                                }
                                Err(_) => break,
                            },
                            (Builtin::ToStr, Value::Int(i)) => {
                                metered!(builtins::int_to_str(*i, m.meter))
                            }
                            (_, arg) => metered!(builtins::exec(
                                builtin,
                                std::slice::from_ref(arg),
                                m.rng,
                                m.meter
                            )),
                        };
                        set_owned!(dst, v);
                    }
                }
                Instr::ArrayPush { arr, src, take } => {
                    let item = if take {
                        std::mem::take(&mut reg!(src))
                    } else {
                        reg!(src).clone()
                    };
                    metered!(builtins::array_push(Some(&reg!(arr)), item, m.meter));
                }

                Instr::Jump { target } => next = target as usize,
                Instr::JumpIfFalse { cond, target } => match reg!(cond) {
                    Value::Bool(false) => next = target as usize,
                    Value::Bool(true) => {}
                    _ => break,
                },
                Instr::JumpIfTrue { cond, target } => match reg!(cond) {
                    Value::Bool(true) => next = target as usize,
                    Value::Bool(false) => {}
                    _ => break,
                },
                Instr::JumpUnlessLtInt { a, b, target } => jcmp!(a, b, Int, target, false, <),
                Instr::JumpUnlessLeInt { a, b, target } => jcmp!(a, b, Int, target, false, <=),
                Instr::JumpUnlessEqInt { a, b, target } => jcmp!(a, b, Int, target, false, ==),
                Instr::JumpUnlessNeInt { a, b, target } => jcmp!(a, b, Int, target, false, !=),
                Instr::JumpUnlessLtIntImm { a, imm, target } => jimm!(a, imm, target, <),
                Instr::JumpUnlessLeIntImm { a, imm, target } => jimm!(a, imm, target, <=),
                Instr::JumpUnlessGtIntImm { a, imm, target } => jimm!(a, imm, target, >),
                Instr::JumpUnlessGeIntImm { a, imm, target } => jimm!(a, imm, target, >=),
                Instr::JumpUnlessEqIntImm { a, imm, target } => jimm!(a, imm, target, ==),
                Instr::JumpUnlessNeIntImm { a, imm, target } => jimm!(a, imm, target, !=),
                Instr::JumpUnlessLtFloat { a, b, target } => jcmp!(a, b, Float, target, false, <),
                Instr::JumpUnlessLeFloat { a, b, target } => jcmp!(a, b, Float, target, false, <=),
                Instr::JumpUnlessEqFloat { a, b, target } => jcmp!(a, b, Float, target, false, ==),
                Instr::JumpUnlessNeFloat { a, b, target } => jcmp!(a, b, Float, target, false, !=),
                Instr::JumpUnlessLtFloatK { a, k, target } => jk!(a, k, target, false, <),
                Instr::JumpUnlessLeFloatK { a, k, target } => jk!(a, k, target, false, <=),
                Instr::JumpUnlessGtFloatK { a, k, target } => jk!(a, k, target, false, >),
                Instr::JumpUnlessGeFloatK { a, k, target } => jk!(a, k, target, false, >=),
                Instr::JumpIfLtFloat { a, b, target } => jcmp!(a, b, Float, target, true, <),
                Instr::JumpIfLeFloat { a, b, target } => jcmp!(a, b, Float, target, true, <=),
                Instr::JumpIfLtFloatK { a, k, target } => jk!(a, k, target, true, <),
                Instr::JumpIfLeFloatK { a, k, target } => jk!(a, k, target, true, <=),
                Instr::JumpIfGtFloatK { a, k, target } => jk!(a, k, target, true, >),
                Instr::JumpIfGeFloatK { a, k, target } => jk!(a, k, target, true, >=),

                Instr::ForPrep { counter, target } => {
                    let c = counter as usize;
                    match (&regs[c & (W - 1)], regs.get(c + 1)) {
                        (Value::Int(x), Some(Value::Int(end))) => {
                            if x >= end {
                                next = target as usize;
                            }
                        }
                        _ => break,
                    }
                }
                Instr::ForLoop { counter, target } => {
                    let c = counter as usize;
                    let Some(&Value::Int(end)) = regs.get(c + 1) else {
                        break;
                    };
                    let Value::Int(x) = &mut regs[c & (W - 1)] else {
                        break;
                    };
                    *x = x.wrapping_add(1);
                    if *x < end {
                        next = target as usize;
                    }
                }
                Instr::ForPrepStep { counter, target } => {
                    let c = counter as usize;
                    match (&regs[c & (W - 1)], regs.get(c + 1), regs.get(c + 2)) {
                        (Value::Int(x), Some(Value::Int(end)), Some(Value::Int(step)))
                            if *step != 0 =>
                        {
                            let empty = if *step > 0 { x >= end } else { x <= end };
                            if empty {
                                next = target as usize;
                            }
                        }
                        _ => break,
                    }
                }
                Instr::ForLoopStep { counter, target } => {
                    let c = counter as usize;
                    let (Some(&Value::Int(end)), Some(&Value::Int(step))) =
                        (regs.get(c + 1), regs.get(c + 2))
                    else {
                        break;
                    };
                    let Value::Int(x) = &mut regs[c & (W - 1)] else {
                        break;
                    };
                    // Overflowing past the end of `int` ends the loop.
                    if let Some(n) = x.checked_add(step) {
                        *x = n;
                        let more = if step > 0 { n < end } else { n > end };
                        if more {
                            next = target as usize;
                        }
                    }
                }

                Instr::Call {
                    func: callee_idx,
                    args,
                    dst,
                } => {
                    // Growing the frame or register stack is left to the full
                    // interpreter, as are the depth and register limits.
                    if m.frames.len() + 1 >= m.max_depth || m.frames.len() == m.frames.capacity() {
                        break;
                    }
                    let Some(callee) = m.module.functions.get(usize::from(callee_idx)) else {
                        break;
                    };
                    let new_base = m.at.base + args as usize;
                    if new_base + callee.num_regs as usize > m.max_regs {
                        break;
                    }
                    if m.regs.len().saturating_sub(new_base) < W {
                        break;
                    }
                    m.frames.push(Frame {
                        func: m.at.cur,
                        pc: next as u32,
                        base: m.at.base as u32,
                        ret: dst,
                    });
                    m.at.f = callee;
                    m.at.cur = u32::from(callee_idx);
                    m.at.base = new_base;
                    m.at.pc = 0;
                    fuel -= 1;
                    if crate::jit::ENABLED
                        && m.jit_step != 0
                        && m.module.jit.call_heat(usize::from(callee_idx), m.jit_step)
                    {
                        m.jit_poll = true;
                        break 'frame;
                    }
                    continue 'frame;
                }
                Instr::Return { .. } | Instr::ReturnUnit => {
                    // The top-level return ends the call: the full interpreter
                    // does that.
                    let Some(&caller) = m.frames.last() else {
                        break;
                    };
                    let Some(cf) = m.module.functions.get(caller.func as usize) else {
                        break;
                    };
                    let v = match *ip {
                        Instr::Return { src } => std::mem::take(&mut reg!(src)),
                        _ => Value::Unit,
                    };
                    if m.at.f.clear_on_return {
                        release_frame(m.at.f, &mut regs[..]);
                    }
                    let cbase = caller.base as usize;
                    // The caller's window is still part of the stack (it only
                    // grows), so the slot exists.
                    let Some(slot) = m.regs.get_mut(cbase + usize::from(caller.ret)) else {
                        fail!("internal error: invalid return frame".to_string());
                    };
                    put(slot, v);
                    m.frames.pop();
                    m.at.f = cf;
                    m.at.cur = caller.func;
                    m.at.base = cbase;
                    m.at.pc = caller.pc as usize;
                    fuel -= 1;
                    continue 'frame;
                }

                _ => break,
            }
            fuel -= 1;
            // Loop back-edges count towards on-stack replacement.
            if crate::jit::ENABLED && next <= p {
                m.ticks -= 1;
                if m.ticks <= 0 {
                    m.ticks = m.tick_interval;
                    m.jit_poll = true;
                    p = next;
                    break;
                }
            }
            p = next;
        }
        m.at.pc = p;
        break;
    }
    m.at.budget = fuel;
}
