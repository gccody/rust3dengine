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
//!   register stack to grow or exceeds a limit, a `mut fn` return, the
//!   top-level return, or an exhausted budget. `interpret` re-executes that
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
    Frame, WINDOW, call_host, concat, concat_n, for_each, for_map, get_map, new_array, new_map,
    new_struct, new_variant, put,
};
use crate::builtins::{self, Builtin};
use crate::bytecode::{Function, Instr, Module};
use crate::meter::Meter;
use crate::rng::Rng;
use crate::value::{MapKey, Value};
use std::rc::Rc;

/// Field `field` of the struct (or enum payload) `v`.
#[inline(always)]
fn field_of(v: &Value, field: usize) -> Option<&Value> {
    match v {
        Value::Struct(s) => s.fields.get(field),
        Value::Enum(e) => e.payload.get(field),
        _ => None,
    }
}

/// `arr[idx]`, or `None` for anything but an in-bounds read of an array
/// that is not borrowed.
#[inline(always)]
fn index(arr: &Value, idx: &Value) -> Option<Value> {
    let (Value::Array(items), Value::Int(i)) = (arr, idx) else {
        return None;
    };
    let items = items.try_borrow().ok()?;
    items.get(usize::try_from(*i).ok()?).cloned()
}

/// Field `field` of the struct (or enum payload) in `arr[idx]`.
#[inline(always)]
fn index_field(arr: &Value, idx: &Value, field: u8) -> Option<Value> {
    let (Value::Array(items), Value::Int(i)) = (arr, idx) else {
        return None;
    };
    let items = items.try_borrow().ok()?;
    let item = items.get(usize::try_from(*i).ok()?)?;
    field_of(item, usize::from(field)).cloned()
}

/// Stores `v` into field `field` of the struct in `arr[idx]` if that
/// struct is not shared (no copy on write needed); `Err(v)` (nothing
/// written) in every other case.
#[inline(always)]
fn set_index_field(arr: &Value, idx: &Value, field: u8, v: Value) -> Result<(), Value> {
    let (Value::Array(items), Value::Int(i)) = (arr, idx) else {
        return Err(v);
    };
    let Ok(mut items) = items.try_borrow_mut() else {
        return Err(v);
    };
    let Some(Value::Struct(s)) = usize::try_from(*i).ok().and_then(|k| items.get_mut(k)) else {
        return Err(v);
    };
    match Rc::get_mut(s).and_then(|s| s.fields.get_mut(usize::from(field))) {
        Some(slot) => {
            put(slot, v);
            Ok(())
        }
        None => Err(v),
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
pub(super) fn run<C>(m: &mut Machine<'_, '_, C>) {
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
            .and_then(|s| s.first_chunk_mut::<WINDOW>())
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
                    regs[$r as usize]
                };
            }
            macro_rules! set {
                ($r:expr, $v:expr) => {{
                    let v = $v;
                    put(&mut reg!($r), v);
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
                Instr::Move { dst, src } => {
                    let v = reg!(src).clone();
                    set!(dst, v);
                }
                Instr::LoadInt { dst, value } => set!(dst, Value::Int(i64::from(value))),
                Instr::LoadBool { dst, value } => set!(dst, Value::Bool(value)),
                Instr::LoadConst { dst, idx } => match m.at.f.consts.get(idx as usize).cloned() {
                    Some(v) => set!(dst, v),
                    None => break,
                },
                Instr::LoadSelf { dst } => set!(dst, Value::Entity(m.self_entity)),
                Instr::GetGlobal { dst, idx } => match m.globals.get(idx as usize).cloned() {
                    Some(v) => set!(dst, v),
                    None => break,
                },
                Instr::SetGlobal { idx, src } => {
                    let v = reg!(src).clone();
                    match m.globals.get_mut(idx as usize) {
                        Some(slot) => put(slot, v),
                        None => break,
                    }
                }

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

                Instr::GetIndex { dst, arr, idx } => match index(&reg!(arr), &reg!(idx)) {
                    Some(v) => set!(dst, v),
                    None => break,
                },
                Instr::SetIndex { arr, idx, src } => {
                    let v = reg!(src).clone();
                    let slot_ok = match (&reg!(arr), &reg!(idx)) {
                        (Value::Array(items), Value::Int(i)) => match items.try_borrow_mut() {
                            Ok(mut items) => {
                                match usize::try_from(*i).ok().and_then(|k| items.get_mut(k)) {
                                    Some(slot) => {
                                        put(slot, v);
                                        true
                                    }
                                    None => false,
                                }
                            }
                            Err(_) => false,
                        },
                        _ => false,
                    };
                    if !slot_ok {
                        break;
                    }
                }
                Instr::GetIndexField {
                    dst,
                    arr,
                    idx,
                    field,
                } => match index_field(&reg!(arr), &reg!(idx), field) {
                    Some(v) => set!(dst, v),
                    None => break,
                },
                Instr::SetIndexField {
                    arr,
                    idx,
                    field,
                    src,
                } => {
                    let v = reg!(src).clone();
                    if set_index_field(&reg!(arr), &reg!(idx), field, v).is_err() {
                        break;
                    }
                }
                Instr::GetGlobalIndex { dst, glob, idx } => {
                    let Some(arr) = m.globals.get(glob as usize) else {
                        break;
                    };
                    match index(arr, &reg!(idx)) {
                        Some(v) => set!(dst, v),
                        None => break,
                    }
                }
                Instr::GetGlobalIndexField {
                    dst,
                    glob,
                    idx,
                    field,
                } => {
                    let Some(arr) = m.globals.get(glob as usize) else {
                        break;
                    };
                    match index_field(arr, &reg!(idx), field) {
                        Some(v) => set!(dst, v),
                        None => break,
                    }
                }
                Instr::SetGlobalIndexField {
                    glob,
                    idx,
                    field,
                    src,
                } => {
                    let v = reg!(src).clone();
                    let Some(arr) = m.globals.get(glob as usize) else {
                        break;
                    };
                    if set_index_field(arr, &reg!(idx), field, v).is_err() {
                        break;
                    }
                }
                Instr::GetField { dst, src, field } => {
                    match field_of(&reg!(src), usize::from(field)).cloned() {
                        Some(v) => set!(dst, v),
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
                    set!(dst, v);
                }
                Instr::ConcatN { dst, start, count } => {
                    let v = metered!(concat_n(&regs[..], start, count, m.meter));
                    set!(dst, v);
                }
                Instr::NewArray { dst, start, count } => {
                    let v = metered!(new_array(&regs[..], start, count, m.meter));
                    set!(dst, v);
                }
                Instr::NewStruct { dst, start, ty } => {
                    let v = metered!(new_struct(m.module, &regs[..], start, ty, m.meter));
                    set!(dst, v);
                }
                Instr::NewVariant { dst, start, ctor } => {
                    let v = metered!(new_variant(m.module, &regs[..], start, ctor, m.meter));
                    set!(dst, v);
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
                Instr::GetMap { dst, map, key } => match get_map(&reg!(map), &reg!(key)) {
                    Ok(v) => set!(dst, v),
                    Err(_) => break,
                },
                Instr::SetMap { map, key, src } => {
                    let (Value::Map(map), Some(k)) = (&reg!(map), MapKey::from_value(&reg!(key)))
                    else {
                        break;
                    };
                    let map = Rc::clone(map);
                    let v = reg!(src).clone();
                    metered!(builtins::map_insert(&map, k, v, m.meter));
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
                    match call_host(imp, m.ctx, &regs[..], args) {
                        Ok(v) => set!(dst, v),
                        Err(e) => fail!(e),
                    }
                }
                Instr::CallBuiltin { builtin, args, dst } => {
                    let argv = regs.get(args as usize..).unwrap_or(&[]);
                    let v = metered!(builtins::exec(builtin, argv, m.rng, m.meter));
                    set!(dst, v);
                }
                Instr::CallBuiltin1 { builtin, dst, src } => {
                    let v = match (builtin, &reg!(src)) {
                        (Builtin::Sqrt, Value::Float(x)) => Value::Float(x.sqrt()),
                        (Builtin::ArrayLen, Value::Array(items)) => match items.try_borrow() {
                            Ok(items) => Value::Int(i64::try_from(items.len()).unwrap_or(i64::MAX)),
                            Err(_) => break,
                        },
                        (_, arg) => metered!(builtins::exec(
                            builtin,
                            std::slice::from_ref(arg),
                            m.rng,
                            m.meter
                        )),
                    };
                    set!(dst, v);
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
                    match (&regs[c], regs.get(c + 1)) {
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
                    let Value::Int(x) = &mut regs[c] else { break };
                    *x = x.wrapping_add(1);
                    if *x < end {
                        next = target as usize;
                    }
                }
                Instr::ForPrepStep { counter, target } => {
                    let c = counter as usize;
                    match (&regs[c], regs.get(c + 1), regs.get(c + 2)) {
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
                    let Value::Int(x) = &mut regs[c] else { break };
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
                    if m.regs.len().saturating_sub(new_base) < WINDOW {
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
                    continue 'frame;
                }
                Instr::Return { .. } | Instr::ReturnUnit => {
                    if m.at.f.clear_on_return {
                        break;
                    }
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
            p = next;
        }
        m.at.pc = p;
        break;
    }
    m.at.budget = fuel;
}
