//! One bytecode instruction executed by safe Rust on behalf of machine
//! code.
//!
//! Machine code never touches heap values (strings, arrays, maps, structs,
//! enums) and does not reimplement the long tail of instructions: they go
//! through [`exec`], a copy of the interpreter's handlers working on the
//! same register file. Keeping these in one function that reads like
//! `vm::interpret` makes it easy to check that both agree — same results,
//! same fault messages, same budget and allocation charges, same handling
//! of write-back sequences (`critical`) — and keeps container and string
//! representations entirely out of the JIT (other changes to them only
//! have to keep the shared helper functions in `vm.rs` working).

use crate::builtins::{self, Builtin, MAX_STRING_LEN, TYPE_FAULT};
use crate::bytecode::{Function, Instr, Module};
use crate::map::KeyRef;
use crate::meter::Meter;
use crate::rng::Rng;
use crate::value::{Array, StructValue, Value};
use crate::vm::{
    self, MAX_PENDING_MESSAGES, Message, MessageTarget, OutputBuffer, SendSite, call_host, concat,
    concat_n, for_each, for_map, get_index, get_index_field, get_map, map_fault, map_has,
    map_lookup, map_remove, new_array, new_map, new_struct, new_variant, put, set_index,
    set_index_field,
};
use std::rc::Rc;

/// The VM state one helper call works on.
pub(super) struct St<'a, C> {
    pub module: &'a Module<C>,
    /// The frame's registers (at least `num_regs` of them).
    pub regs: &'a mut [Value],
    pub globals: &'a mut [Value],
    pub ctx: &'a mut C,
    pub meter: &'a mut Meter,
    pub rng: &'a mut Rng,
    pub print_handler: &'a mut Option<Box<dyn FnMut(&str)>>,
    pub output: &'a mut OutputBuffer,
    pub outbox: &'a mut Vec<Message>,
    pub co: &'a mut crate::coroutine::CoTable,
    pub self_entity: u64,
    pub critical: &'a mut bool,
    pub deferred: &'a mut Option<String>,
}

/// Result of [`exec`].
#[derive(Debug)]
pub(super) enum Step {
    /// Done; continue with the next instruction.
    Next,
    /// A conditional branch was decided (`true`: jump to its target).
    Branch(bool),
    /// The instruction faulted (possibly after effects): raise this at it.
    Fault(String),
    /// Not executed, nothing changed: the interpreter must run it.
    Deopt,
}

/// Executes `f.code[pc]` exactly like `vm::interpret`. The instruction's
/// budget unit has already been charged.
#[allow(clippy::too_many_lines)]
pub(super) fn exec<C>(s: &mut St<'_, C>, f: &Function, pc: usize) -> Step {
    let Some(instr) = f.code.get(pc) else {
        return Step::Deopt;
    };
    let regs = &mut *s.regs;
    let meter = &mut *s.meter;
    macro_rules! fault {
        ($e:expr) => {
            return Step::Fault($e.into())
        };
    }
    macro_rules! reg {
        ($r:expr) => {
            match regs.get($r as usize) {
                Some(v) => v,
                None => fault!("internal error: register out of range"),
            }
        };
    }
    macro_rules! set {
        ($r:expr, $v:expr) => {{
            let v = $v;
            match regs.get_mut($r as usize) {
                Some(slot) => super::helpers::assign_owned(slot, v),
                None => fault!("internal error: register out of range"),
            }
        }};
    }
    macro_rules! metered {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) => fault!(e),
            }
        };
    }
    macro_rules! end_critical {
        () => {{
            if *s.critical {
                *s.critical = false;
                if let Some(e) = s.deferred.take() {
                    fault!(e);
                }
            }
        }};
    }
    macro_rules! charge_cow {
        ($n:expr) => {{
            if let Err(e) = meter.alloc($n * size_of::<Value>()) {
                if *s.critical {
                    s.deferred.get_or_insert(e);
                } else {
                    fault!(e);
                }
            }
        }};
    }
    match *instr {
        Instr::Move { dst, src } => {
            let v = reg!(src).clone();
            set!(dst, v);
        }
        Instr::LoadConst { dst, idx } => match f.consts.get(idx as usize) {
            Some(v) => set!(dst, v.clone()),
            None => fault!("internal error: invalid constant index"),
        },
        Instr::GetGlobal { dst, idx } => match s.globals.get(idx as usize) {
            Some(v) => set!(dst, v.clone()),
            None => fault!("internal error: invalid global index"),
        },
        Instr::SetGlobal { idx, src } => {
            let v = reg!(src).clone();
            match s.globals.get_mut(idx as usize) {
                Some(slot) => put(slot, v),
                None => fault!("internal error: invalid global index"),
            }
            end_critical!();
        }
        Instr::Eq { dst, a, b } | Instr::Ne { dst, a, b } => {
            let equal = match (reg!(a), reg!(b)) {
                (Value::Str(x), Value::Str(y)) => {
                    let work = x.len().min(y.len());
                    metered!(meter.charge_work(work));
                    x == y
                }
                (x @ (Value::Struct(_) | Value::Enum(_)), y) => metered!(meter.compare(x, y)),
                (x, y) => x == y,
            };
            set!(dst, Value::Bool(equal == matches!(instr, Instr::Eq { .. })));
        }
        Instr::MulQuat { dst, a, b } => {
            let v = match (reg!(a), reg!(b)) {
                (Value::Quat(x), Value::Quat(y)) => Value::Quat(*x * *y),
                _ => fault!(TYPE_FAULT),
            };
            set!(dst, v);
        }
        Instr::MulQuatVec3 { dst, a, b } => {
            let v = match (reg!(a), reg!(b)) {
                (Value::Quat(x), Value::Vec3(y)) => Value::Vec3(*x * *y),
                _ => fault!(TYPE_FAULT),
            };
            set!(dst, v);
        }
        Instr::Concat { dst, a, b } => {
            let v = metered!(concat(reg!(a), reg!(b), meter));
            set!(dst, v);
        }
        Instr::NewArray { dst, start, count } => {
            let v = metered!(new_array(regs, start, count, meter));
            set!(dst, v);
        }
        Instr::GetIndex { dst, arr, idx } => {
            let v = metered!(get_index(reg!(arr), reg!(idx)));
            set!(dst, v);
        }
        Instr::SetIndex { arr, idx, src } => {
            let v = reg!(src).clone();
            if let Err(e) = set_index(reg!(arr), reg!(idx), v) {
                fault!(e);
            }
            end_critical!();
        }
        Instr::GetIndexField {
            dst,
            arr,
            idx,
            field,
        } => {
            let v = metered!(get_index_field(reg!(arr), reg!(idx), field));
            set!(dst, v);
        }
        Instr::SetIndexField {
            arr,
            idx,
            field,
            src,
        } => {
            let v = reg!(src).clone();
            let r = set_index_field(
                reg!(arr),
                reg!(idx),
                field,
                v,
                meter,
                *s.critical,
                s.deferred,
            );
            if let Err(e) = r {
                fault!(e);
            }
            end_critical!();
        }
        Instr::ClearIndexField { arr, idx, field } => {
            let r = set_index_field(
                reg!(arr),
                reg!(idx),
                field,
                Value::Unit,
                meter,
                *s.critical,
                s.deferred,
            );
            match r {
                Ok(()) => *s.critical = true,
                Err(e) => fault!(e),
            }
        }
        Instr::GetGlobalIndex { dst, glob, idx } => {
            let r = match s.globals.get(glob as usize) {
                Some(arr) => get_index(arr, reg!(idx)),
                None => Err("internal error: invalid global index".to_string()),
            };
            set!(dst, metered!(r));
        }
        Instr::GetGlobalIndexField {
            dst,
            glob,
            idx,
            field,
        } => {
            let r = match s.globals.get(glob as usize) {
                Some(arr) => get_index_field(arr, reg!(idx), field),
                None => Err("internal error: invalid global index".to_string()),
            };
            set!(dst, metered!(r));
        }
        Instr::SetGlobalIndexField {
            glob,
            idx,
            field,
            src,
        } => {
            let v = reg!(src).clone();
            let r = match s.globals.get(glob as usize) {
                Some(arr) => {
                    set_index_field(arr, reg!(idx), field, v, meter, *s.critical, s.deferred)
                }
                None => Err("internal error: invalid global index".to_string()),
            };
            if let Err(e) = r {
                fault!(e);
            }
            end_critical!();
        }
        Instr::ClearGlobalIndexField { glob, idx, field } => {
            let r = match s.globals.get(glob as usize) {
                Some(arr) => set_index_field(
                    arr,
                    reg!(idx),
                    field,
                    Value::Unit,
                    meter,
                    *s.critical,
                    s.deferred,
                ),
                None => Err("internal error: invalid global index".to_string()),
            };
            match r {
                Ok(()) => *s.critical = true,
                Err(e) => fault!(e),
            }
        }
        Instr::ForEach { base: b, .. } => {
            return match for_each(regs, b) {
                Ok(more) => Step::Branch(!more),
                Err(e) => Step::Fault(e),
            };
        }
        Instr::ForMap { base: b, .. } => {
            return match for_map(regs, b) {
                Ok(more) => Step::Branch(!more),
                Err(e) => Step::Fault(e),
            };
        }
        Instr::CallHost { import, args, dst } => {
            let r = match s.module.imports.get(import as usize) {
                Some(imp) => call_host(imp, s.ctx, regs, args),
                None => Err("internal error: invalid host import".to_string()),
            };
            set!(dst, metered!(r));
        }
        Instr::CallBuiltin { builtin, args, dst } => {
            let start = args as usize;
            let v = metered!(builtins::exec(
                builtin,
                regs.get(start..).unwrap_or(&[]),
                s.rng,
                meter
            ));
            set!(dst, v);
        }
        Instr::CallBuiltin1 { builtin, dst, src } => {
            let v = match (builtin, reg!(src)) {
                (Builtin::Sqrt, Value::Float(x)) => Ok(Value::Float(x.sqrt())),
                (Builtin::ArrayLen, Value::Array(items)) => items
                    .try_borrow()
                    .map(|items| Value::Int(i64::try_from(items.len()).unwrap_or(i64::MAX)))
                    .map_err(|_| builtins::borrow_err()),
                (_, x) => builtins::exec(builtin, std::slice::from_ref(x), s.rng, meter),
            };
            set!(dst, metered!(v));
        }
        Instr::CallBuiltin2 { builtin, dst, a, b } => {
            let argv = [reg!(a).clone(), reg!(b).clone()];
            let v = metered!(builtins::exec(builtin, &argv, s.rng, meter));
            set!(dst, v);
        }
        Instr::ArrayPush { arr, src, take } => {
            let item = if take {
                match regs.get_mut(src as usize) {
                    Some(v) => std::mem::take(v),
                    None => fault!("internal error: register out of range"),
                }
            } else {
                reg!(src).clone()
            };
            metered!(builtins::array_push(regs.get(arr as usize), item, meter));
        }
        Instr::Print { args, count } => {
            let start = args as usize;
            let Some(window) = regs.get(start..start + count as usize) else {
                fault!("internal error: register out of range");
            };
            let mut line = String::new();
            let mut fits = true;
            for (i, v) in window.iter().enumerate() {
                if i > 0 {
                    line.push(' ');
                }
                if !v.write_bounded(&mut line, MAX_STRING_LEN) {
                    fits = false;
                    break;
                }
            }
            if !fits {
                fault!(format!(
                    "print output too large (the limit is {MAX_STRING_LEN} bytes per call)"
                ));
            }
            metered!(meter.alloc(line.len()));
            match s.print_handler {
                Some(handler) => handler(&line),
                None => s.output.push(line),
            }
        }
        Instr::Take { dst, src } => {
            let v = match regs.get_mut(src as usize) {
                Some(v) => std::mem::take(v),
                None => fault!("internal error: register out of range"),
            };
            set!(dst, v);
        }
        Instr::ClearGlobal { idx } => match s.globals.get_mut(idx as usize) {
            Some(slot) => {
                *slot = Value::Unit;
                *s.critical = true;
            }
            None => fault!("internal error: invalid global index"),
        },
        Instr::ClearIndex { arr, idx } => {
            let r = match (reg!(arr), reg!(idx)) {
                (Value::Array(items), Value::Int(i)) => match items.try_borrow_mut() {
                    Ok(mut items) => {
                        let len = items.len();
                        match usize::try_from(*i).ok().filter(|&k| k < len) {
                            Some(k) => {
                                // Unboxed elements hold no reference to
                                // drop: they stay as they are.
                                if let Array::Values(v) = &mut *items
                                    && let Some(slot) = v.get_mut(k)
                                {
                                    *slot = Value::Unit;
                                }
                                Ok(())
                            }
                            None => {
                                Err(format!("index {i} out of bounds for array of length {len}"))
                            }
                        }
                    }
                    Err(_) => Err("array is currently borrowed by the host".to_string()),
                },
                _ => Err(TYPE_FAULT.to_string()),
            };
            match r {
                Ok(()) => *s.critical = true,
                Err(e) => fault!(e),
            }
        }
        Instr::NewStruct { dst, start, ty } => {
            let v = metered!(new_struct(s.module, regs, start, ty, meter));
            set!(dst, v);
        }
        Instr::GetField { dst, src, field } => {
            let v = match reg!(src) {
                Value::Struct(st) => st.fields.get(field as usize).cloned(),
                Value::Enum(e) => e.payload.get(field as usize).cloned(),
                _ => None,
            };
            match v {
                Some(v) => set!(dst, v),
                None => fault!(TYPE_FAULT),
            }
        }
        Instr::SetField { dst, field, src } => {
            let v = reg!(src).clone();
            if let Value::Struct(st) = reg!(dst)
                && Rc::strong_count(st) > 1
            {
                charge_cow!(st.fields.len());
            }
            let ok = match regs.get_mut(dst as usize) {
                Some(Value::Struct(st)) => {
                    match StructValue::make_mut(st).get_mut(field as usize) {
                        Some(slot) => {
                            put(slot, v);
                            true
                        }
                        None => false,
                    }
                }
                _ => false,
            };
            if !ok {
                fault!(TYPE_FAULT);
            }
        }
        Instr::ClearField { dst, field } => {
            if let Value::Struct(st) = reg!(dst)
                && Rc::strong_count(st) > 1
            {
                charge_cow!(st.fields.len());
            }
            let ok = match regs.get_mut(dst as usize) {
                Some(Value::Struct(st)) => {
                    match StructValue::make_mut(st).get_mut(field as usize) {
                        Some(slot) => {
                            *slot = Value::Unit;
                            true
                        }
                        None => false,
                    }
                }
                _ => false,
            };
            if !ok {
                fault!(TYPE_FAULT);
            }
        }
        Instr::NewVariant { dst, start, ctor } => {
            let v = metered!(new_variant(s.module, regs, start, ctor, meter));
            set!(dst, v);
        }
        Instr::GetTag { dst, src } => match reg!(src) {
            Value::Enum(e) => {
                let t = i64::from(e.tag);
                set!(dst, Value::Int(t));
            }
            _ => fault!(TYPE_FAULT),
        },
        Instr::NewMap { dst, start, count } => {
            let v = metered!(new_map(regs, start, count, meter));
            set!(dst, v);
        }
        Instr::GetMap { dst, map, key } => {
            let v = metered!(get_map(reg!(map), reg!(key)));
            set!(dst, v);
        }
        Instr::MapHas { dst, map, key } => match map_has(reg!(map), reg!(key)) {
            Some(b) => set!(dst, Value::Bool(b)),
            None => {
                let e = map_fault(reg!(map), reg!(key), false);
                fault!(e)
            }
        },
        Instr::MapGetOr { dst, map, key } => match map_lookup(reg!(map), reg!(key)) {
            Some(Some(v)) => set!(dst, v),
            Some(None) => {
                let default = reg!(key.wrapping_add(1)).clone();
                set!(dst, default);
            }
            None => {
                let e = map_fault(reg!(map), reg!(key), false);
                fault!(e)
            }
        },
        Instr::MapRemove { dst, map, key } => match map_remove(reg!(map), reg!(key)) {
            Some(b) => set!(dst, Value::Bool(b)),
            None => {
                let e = map_fault(reg!(map), reg!(key), true);
                fault!(e)
            }
        },
        Instr::SetMap { map, key, src } => {
            let v = reg!(src).clone();
            let Value::Map(m) = reg!(map) else {
                fault!(TYPE_FAULT);
            };
            let m = Rc::clone(m);
            metered!(builtins::map_set(&m, reg!(key), v, meter));
            end_critical!();
        }
        Instr::ClearMapValue { map, key } => {
            let r = match (reg!(map), KeyRef::from_value(reg!(key))) {
                (Value::Map(m), Some(k)) => match m.try_borrow_mut() {
                    Ok(mut m) => {
                        if let Some(slot) = m.get_mut_ref(k) {
                            *slot = Value::Unit;
                            *s.critical = true;
                        }
                        Ok(())
                    }
                    Err(_) => Err("map is currently borrowed by the host".to_string()),
                },
                _ => Err(TYPE_FAULT.to_string()),
            };
            if let Err(e) = r {
                fault!(e);
            }
        }
        Instr::ConcatN { dst, start, count } => {
            let v = metered!(concat_n(regs, start, count, meter));
            set!(dst, v);
        }
        Instr::Send { args } => {
            let target = match reg!(args) {
                Value::Entity(e) => MessageTarget::Entity(*e),
                _ => fault!(TYPE_FAULT),
            };
            let value = reg!(args as usize + 1);
            metered!(meter.send(value));
            if s.outbox.len() >= MAX_PENDING_MESSAGES {
                fault!(format!(
                    "message queue full ({MAX_PENDING_MESSAGES} messages are waiting to be delivered)"
                ));
            }
            s.outbox.push(Message {
                sender: s.self_entity,
                target,
                value: value.deep_clone(),
                site: f.spans.get(pc).map(|sp| SendSite {
                    path: f.path.clone(),
                    line: sp.line,
                    col: sp.col,
                }),
                trace: Vec::new(),
            });
        }
        Instr::Broadcast { src } => {
            let value = reg!(src);
            metered!(meter.send(value));
            if s.outbox.len() >= MAX_PENDING_MESSAGES {
                fault!(format!(
                    "message queue full ({MAX_PENDING_MESSAGES} messages are waiting to be delivered)"
                ));
            }
            s.outbox.push(Message {
                sender: s.self_entity,
                target: MessageTarget::Broadcast,
                value: value.deep_clone(),
                site: None,
                trace: Vec::new(),
            });
        }
        Instr::CheckSame { a, b } => {
            let same = match (reg!(a), reg!(b)) {
                (Value::Struct(x), Value::Struct(y)) => Rc::ptr_eq(x, y),
                (Value::Enum(x), Value::Enum(y)) => Rc::ptr_eq(x, y),
                _ => false,
            };
            if !same {
                fault!(vm::CHECK_SAME_FAULT);
            }
        }
        Instr::StartCo { func, args, dst } => {
            let Some(callee) = s.module.functions.get(usize::from(func)) else {
                fault!("internal error: invalid function index");
            };
            let n = callee.params.len();
            let first = usize::from(args);
            let Some(window) = regs.get(first..first + n) else {
                fault!("internal error: register out of range");
            };
            let values: Vec<Value> = window.to_vec();
            metered!(meter.alloc(n * size_of::<Value>()));
            match s.co.start(u32::from(func), values) {
                Ok(id) => set!(dst, Value::Int(id)),
                Err(e) => fault!(e),
            }
        }
        Instr::CoOp { op, dst, src } => {
            let id = match reg!(src) {
                Value::Int(i) => *i,
                _ => 0,
            };
            match crate::bytecode::CoOp::from_code(op) {
                Some(crate::bytecode::CoOp::Running) => match s.co.running(id) {
                    Ok(b) => set!(dst, Value::Bool(b)),
                    Err(e) => fault!(e),
                },
                Some(crate::bytecode::CoOp::Stop) => {
                    if let Err(e) = s.co.stop(id) {
                        fault!(e);
                    }
                }
                Some(crate::bytecode::CoOp::StopAll) => {
                    s.co.stop_all();
                }
                None => fault!("internal error: invalid coroutine operation"),
            }
        }
        // Everything else is machine code; the interpreter handles any
        // other case (`Wait` only occurs in suspending functions, which
        // are never compiled).
        _ => return Step::Deopt,
    }
    Step::Next
}
