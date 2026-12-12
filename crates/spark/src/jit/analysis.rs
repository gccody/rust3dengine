//! Control flow, liveness and value-location analysis of one bytecode
//! function, ahead of translation.
//!
//! The translator keeps plain values in SSA variables and heap values in
//! the register file. To know at every block boundary which registers are
//! in which SSA variable, it needs a fixed point over the control-flow
//! graph: [`Analysis`] computes, for every basic block, the location class
//! of each register on entry ([`Ab`]), from the per-instruction
//! [`Effect`]s that the translator implements. The translator re-checks
//! the location states it relies on (classes at block boundaries, heap
//! values in memory) and refuses the function on any disagreement, so a
//! bug in the location analysis costs performance, not correctness.
//!
//! Liveness (registers whose current value may still be read) bounds what a
//! side exit has to write back and lets dead registers merge freely. It is
//! *trusted*: a register wrongly considered dead would not be written back
//! on a side exit, and the interpreter would read a stale value (a wrong
//! result). It is therefore derived from the same [`Effect`]s, which must
//! list every register an instruction may read — including the windows
//! that calls, builtins and host calls read — and is exercised by the
//! differential tests (`tests/jit.rs`), which compare every side exit's
//! continuation with the interpreter.

use crate::builtins::Builtin;
use crate::bytecode::{Function, Instr, Module, Reg};
use crate::types::Type;
use crate::value::Value;

/// Largest function the JIT analyses (instructions). Larger ones would
/// exceed the IR budget of one compile (`translate::MAX_IR`) anyway; the
/// bound keeps the analysis and translation work of a refused function
/// small too.
const MAX_CODE: usize = 4_000;
/// Largest frame the JIT compiles (registers).
const MAX_REGS: u32 = 4096;
/// Bound on `code length × registers` (the per-pc liveness sets).
const MAX_LIVE_BITS: usize = 4 << 20;

/// Work units ([`Work`]) one function's analysis may spend. A unit is
/// about one register state joined or one bit word merged (a few
/// nanoseconds); the analysis of the largest real hot functions (the
/// n-body benchmark's `advance` and its caller) take about 27 000.
pub(super) const FN_WORK: u64 = 2_000_000;

/// Work units charged per instruction effect computed (an effect is a
/// match plus a few small vectors).
const EFFECT: usize = 8;

/// Instructions [`speculate`] looks ahead for the first use of a
/// container read's result.
const LOOKAHEAD: usize = 32;

/// IR instructions an entry stub spends per register it loads (tag load,
/// compare, branch, payload load), a lower bound used to refuse functions
/// whose entry stubs alone would exceed `translate::MAX_IR`.
const STUB_IR_PER_REG: usize = 4;

/// A budget of analysis work. Every phase of [`analyze`] charges what it
/// is about to do *before* doing it, from sizes known at that point, so a
/// function too large to analyse cheaply is refused after a few
/// microseconds instead of after the expensive part. What was spent,
/// refusals included, is charged to the module's budget by the caller.
#[derive(Debug)]
pub(super) struct Work {
    left: u64,
    used: u64,
}

impl Work {
    /// A budget of `limit` units.
    pub(super) fn new(limit: u64) -> Self {
        Self {
            left: limit,
            used: 0,
        }
    }

    /// Units charged so far (also those of a refused charge).
    pub(super) fn used(&self) -> u64 {
        self.used
    }

    /// Fails, without charging anything, if `units` (an estimate of work
    /// still to come) exceed what is left.
    pub(super) fn require(&self, units: usize) -> Result<(), String> {
        if units as u64 > self.left {
            return Err("too large to analyse".to_string());
        }
        Ok(())
    }

    /// Charges `units`, or fails when they exceed what is left.
    pub(super) fn charge(&mut self, units: usize) -> Result<(), String> {
        let u = units as u64;
        self.used = self.used.saturating_add(u);
        if u > self.left {
            self.left = 0;
            return Err("too large to analyse".to_string());
        }
        self.left -= u;
        Ok(())
    }
}

/// The machine representation of a plain value kept in SSA variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Class {
    Bool,
    Int,
    Float,
    Vec2,
    Vec3,
    Quat,
    Entity,
}

impl Class {
    /// The class of values of static type `ty`, if plain.
    pub(super) fn of(ty: &Type) -> Option<Class> {
        Some(match ty {
            Type::Bool => Class::Bool,
            Type::Int | Type::Coroutine => Class::Int,
            Type::Float => Class::Float,
            Type::Vec2 => Class::Vec2,
            Type::Vec3 => Class::Vec3,
            Type::Quat => Class::Quat,
            Type::Entity | Type::Script(_) => Class::Entity,
            _ => return None,
        })
    }

    /// The class of a constant, if plain.
    pub(super) fn of_value(v: &Value) -> Option<Class> {
        Some(match v {
            Value::Bool(_) => Class::Bool,
            Value::Int(_) => Class::Int,
            Value::Float(_) => Class::Float,
            Value::Vec2(_) => Class::Vec2,
            Value::Vec3(_) => Class::Vec3,
            Value::Quat(_) => Class::Quat,
            Value::Entity(_) => Class::Entity,
            _ => return None,
        })
    }

    /// Number of machine values (SSA variables) of a value of this class.
    pub(super) fn width(self) -> usize {
        match self {
            Class::Bool | Class::Int | Class::Float | Class::Entity => 1,
            Class::Vec2 => 2,
            Class::Vec3 => 3,
            Class::Quat => 4,
        }
    }
}

/// How an instruction reads a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Use {
    /// As a plain value of this class: loaded (tag-guarded) into SSA if it
    /// is in memory.
    Plain(Class),
    /// From the register file by a helper: written back first if dirty.
    Mem,
    /// Either way, without changing where it lives (`GetComp`, `SetComp`).
    Peek,
}

/// How an instruction writes a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Def {
    /// A plain value computed by machine code (SSA).
    Plain(Class),
    /// A value written to the register file by a helper.
    Mem,
    /// A register the instruction leaves in the register file holding
    /// no heap value (the `unit` an `ArrayPush` that moves a plain value
    /// leaves behind): dead after it, nothing to drop.
    Clean,
}

/// How an instruction is executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// Inline machine code (or no-op).
    Native,
    /// `Move`/`GetGlobal`/`SetGlobal` of a value in memory: copy helper.
    Copy,
    /// A script call (native, through the code table).
    Call,
    /// A container access in machine code (array element, struct field,
    /// `for` over an array, `len`, enum tag): guarded loads and stores on
    /// the container's memory (see `jit/layout.rs`), leaving machine code
    /// or calling the instruction's helper when a guard fails.
    Inline,
    /// The generic one-instruction helper (`step`).
    Step,
}

/// What an instruction does to register locations.
#[derive(Clone, Debug)]
pub(super) struct Effect {
    pub plan: Plan,
    pub uses: Vec<(Reg, Use)>,
    pub defs: Vec<(Reg, Def)>,
    /// A call: every register from here on is overwritten by the callee's
    /// frame (and is garbage afterwards).
    pub clobber_from: Option<Reg>,
}

impl Effect {
    fn new(plan: Plan) -> Self {
        Self {
            plan,
            uses: Vec::new(),
            defs: Vec::new(),
            clobber_from: None,
        }
    }
    fn use_(mut self, r: Reg, u: Use) -> Self {
        self.uses.push((r, u));
        self
    }
    fn def(mut self, r: Reg, d: Def) -> Self {
        self.defs.push((r, d));
        self
    }
    fn use_window(mut self, start: Reg, n: usize) -> Self {
        for i in 0..n {
            if let Some(r) = usize::from(start).checked_add(i) {
                self.uses.push((r as Reg, Use::Mem));
            }
        }
        self
    }
}

/// Location class of a register at a block entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ab {
    /// No predecessor seen yet (unreachable so far).
    Unset,
    /// Live, in the SSA variables of this class on every incoming path.
    Reg(Class),
    /// Dead, and the register file holds no heap value on any path.
    Plain,
    /// In the register file (live), or dead and possibly holding a heap
    /// value.
    Mem,
}

/// Arguments of a builtin called with an argument window (`CallBuiltin`).
pub(super) fn builtin_arity(b: Builtin) -> usize {
    use Builtin as B;
    if let Some(n) = b.plain_arity() {
        return usize::from(n);
    }
    match b {
        B::Random => 0,
        B::StrToInt
        | B::StrToFloat
        | B::ToStr
        | B::Assert
        | B::Seed
        | B::StrLen
        | B::StrToUpper
        | B::StrToLower
        | B::ArrayLen
        | B::ArrayPop
        | B::ArrayClear
        | B::ArrayCopy
        | B::ArraySort
        | B::ArraySortedIndices
        | B::ArrayReverse
        | B::MapLen
        | B::MapKeys
        | B::MapValues
        | B::MapClear
        | B::MapCopy
        | B::EntityValid => 1,
        B::ToStrPrec
        | B::AssertMsg
        | B::AssertEq
        | B::AssertNe
        | B::RandomRangeInt
        | B::RandomRangeFloat
        | B::QuatFromAxisAngle
        | B::QuatLookRotation
        | B::StrContains
        | B::StrStartsWith
        | B::StrEndsWith
        | B::StrFind
        | B::StrSplit
        | B::ArrayPush
        | B::ArrayRemove
        | B::ArrayContains
        | B::ArrayJoin
        | B::MapHas
        | B::MapRemove => 2,
        B::QuatFromEuler
        | B::QuatSlerp
        | B::StrSubstring
        | B::StrReplace
        | B::ArrayInsert
        | B::MapGet
        | B::MapSet
        | B::AssertEqMsg
        | B::AssertNeMsg => 3,
        // Plain builtins returned above.
        _ => 0,
    }
}

/// The plain builtins with one argument that machine code computes
/// inline (or by a direct call of a pure function, see
/// `helpers::math1`), with the classes of argument and result.
pub(super) fn inline1(b: Builtin) -> Option<(Class, Class)> {
    use Builtin as B;
    use Class as K;
    Some(match b {
        B::Sqrt | B::AbsFloat | B::Floor | B::Ceil => (K::Float, K::Float),
        B::AbsInt => (K::Int, K::Int),
        B::FloatToInt => (K::Float, K::Int),
        B::BoolToInt => (K::Bool, K::Int),
        B::BoolToFloat => (K::Bool, K::Float),
        B::Vec2Length | B::Vec2LengthSq => (K::Vec2, K::Float),
        B::Vec3Length | B::Vec3LengthSq => (K::Vec3, K::Float),
        B::Vec2Normalized => (K::Vec2, K::Vec2),
        B::Vec3Normalized => (K::Vec3, K::Vec3),
        b if super::helpers::math1(b).is_some() => (K::Float, K::Float),
        _ => return None,
    })
}

/// The plain builtins with two arguments computed inline.
pub(super) fn inline2(b: Builtin) -> Option<(Class, Class, Class)> {
    use Builtin as B;
    use Class as K;
    Some(match b {
        B::MinInt | B::MaxInt => (K::Int, K::Int, K::Int),
        B::Vec2New => (K::Float, K::Float, K::Vec2),
        B::Vec2Dot => (K::Vec2, K::Vec2, K::Float),
        B::Vec3Dot => (K::Vec3, K::Vec3, K::Float),
        B::Vec2Distance => (K::Vec2, K::Vec2, K::Float),
        B::Vec3Distance => (K::Vec3, K::Vec3, K::Float),
        B::Vec3Cross => (K::Vec3, K::Vec3, K::Vec3),
        b if super::helpers::math2(b).is_some() => (K::Float, K::Float, K::Float),
        _ => return None,
    })
}

/// The window builtins computed inline: argument classes and result.
pub(super) fn inline_window(b: Builtin) -> Option<(&'static [Class], Class)> {
    use Builtin as B;
    use Class as K;
    Some(match b {
        B::Vec3New => (&[K::Float, K::Float, K::Float], K::Vec3),
        B::ClampInt => (&[K::Int, K::Int, K::Int], K::Int),
        B::ClampFloat | B::Lerp => (&[K::Float, K::Float, K::Float], K::Float),
        B::Vec2Lerp => (&[K::Vec2, K::Vec2, K::Float], K::Vec2),
        B::Vec3Lerp => (&[K::Vec3, K::Vec3, K::Float], K::Vec3),
        _ => return None,
    })
}

/// Reads the location class of a register in a state (`None`: unknown).
pub(super) trait Locs {
    /// `Some(class)` if register `r` is in SSA variables of that class.
    fn reg_class(&self, r: Reg) -> Option<Class>;
}

/// Everything about a function the effects depend on.
pub(super) struct Ctx<'a, C> {
    pub module: &'a Module<C>,
    pub f: &'a Function,
    /// Machine code may read containers ([`Plan::Inline`]).
    pub inline: bool,
    /// Per pc: the class of the plain value a container read loads (see
    /// [`speculate`]); empty when nothing is inline.
    pub spec: &'a [Option<Class>],
}

impl<C> Ctx<'_, C> {
    fn spec(&self, pc: usize) -> Option<Class> {
        if self.inline {
            self.spec.get(pc).copied().flatten()
        } else {
            None
        }
    }
}

/// The effect of `instr` (at `pc`) in state `s`.
#[allow(clippy::too_many_lines)]
pub(super) fn effect<C>(cx: &Ctx<'_, C>, pc: usize, instr: &Instr, s: &dyn Locs) -> Effect {
    use Class as K;
    use Def as D;
    use Instr as I;
    use Use as U;
    let native = || Effect::new(Plan::Native);
    let step = || Effect::new(Plan::Step);
    let un = |dst: Reg, src: Reg, a: Class, r: Class| {
        Effect::new(Plan::Native)
            .use_(src, U::Plain(a))
            .def(dst, D::Plain(r))
    };
    let bin = |dst: Reg, a: Reg, b: Reg, ka: Class, kb: Class, r: Class| {
        Effect::new(Plan::Native)
            .use_(a, U::Plain(ka))
            .use_(b, U::Plain(kb))
            .def(dst, D::Plain(r))
    };
    let jmp1 = |a: Reg, k: Class| Effect::new(Plan::Native).use_(a, U::Plain(k));
    let jmp2 = |a: Reg, b: Reg, k: Class| {
        Effect::new(Plan::Native)
            .use_(a, U::Plain(k))
            .use_(b, U::Plain(k))
    };
    if let Some(e) = inline_effect(cx, pc, instr, s) {
        return e;
    }
    match *instr {
        I::Move { dst, src } => {
            if dst == src {
                native()
            } else if let Some(k) = s.reg_class(src) {
                un(dst, src, k, k)
            } else {
                Effect::new(Plan::Copy).use_(src, U::Mem).def(dst, D::Mem)
            }
        }
        I::LoadInt { dst, .. } => native().def(dst, D::Plain(K::Int)),
        I::LoadBool { dst, .. } => native().def(dst, D::Plain(K::Bool)),
        I::LoadSelf { dst } => native().def(dst, D::Plain(K::Entity)),
        I::LoadConst { dst, idx } => {
            match cx.f.consts.get(usize::from(idx)).and_then(Class::of_value) {
                Some(k) => native().def(dst, D::Plain(k)),
                None => step().def(dst, D::Mem),
            }
        }
        I::GetGlobal { dst, idx } => match global_class(cx, idx) {
            Some(k) => native().def(dst, D::Plain(k)),
            None => Effect::new(Plan::Copy).def(dst, D::Mem),
        },
        I::SetGlobal { idx, src } => match global_class(cx, idx) {
            Some(k) => native().use_(src, U::Plain(k)),
            None => Effect::new(Plan::Copy).use_(src, U::Mem),
        },
        I::IntToFloat { dst, src } => un(dst, src, K::Int, K::Float),
        I::Not { dst, src } => un(dst, src, K::Bool, K::Bool),
        I::NegInt { dst, src } => un(dst, src, K::Int, K::Int),
        I::NegFloat { dst, src } => un(dst, src, K::Float, K::Float),
        I::NegVec2 { dst, src } => un(dst, src, K::Vec2, K::Vec2),
        I::NegVec3 { dst, src } => un(dst, src, K::Vec3, K::Vec3),
        I::AddInt { dst, a, b }
        | I::SubInt { dst, a, b }
        | I::MulInt { dst, a, b }
        | I::DivInt { dst, a, b }
        | I::RemInt { dst, a, b }
        | I::BitAnd { dst, a, b }
        | I::BitOr { dst, a, b }
        | I::BitXor { dst, a, b }
        | I::Shl { dst, a, b }
        | I::Shr { dst, a, b } => bin(dst, a, b, K::Int, K::Int, K::Int),
        I::AddFloat { dst, a, b }
        | I::SubFloat { dst, a, b }
        | I::MulFloat { dst, a, b }
        | I::DivFloat { dst, a, b }
        | I::RemFloat { dst, a, b } => bin(dst, a, b, K::Float, K::Float, K::Float),
        I::LtInt { dst, a, b }
        | I::LeInt { dst, a, b }
        | I::EqInt { dst, a, b }
        | I::NeInt { dst, a, b } => bin(dst, a, b, K::Int, K::Int, K::Bool),
        I::LtFloat { dst, a, b }
        | I::LeFloat { dst, a, b }
        | I::EqFloat { dst, a, b }
        | I::NeFloat { dst, a, b } => bin(dst, a, b, K::Float, K::Float, K::Bool),
        I::Eq { dst, a, b } | I::Ne { dst, a, b } => match (s.reg_class(a), s.reg_class(b)) {
            (Some(x), Some(y)) if x == y => bin(dst, a, b, x, x, K::Bool),
            _ => step().use_(a, U::Mem).use_(b, U::Mem).def(dst, D::Mem),
        },
        I::AddVec2 { dst, a, b }
        | I::SubVec2 { dst, a, b }
        | I::MulVec2 { dst, a, b }
        | I::DivVec2 { dst, a, b } => bin(dst, a, b, K::Vec2, K::Vec2, K::Vec2),
        I::MulVec2Float { dst, a, b } | I::DivVec2Float { dst, a, b } => {
            bin(dst, a, b, K::Vec2, K::Float, K::Vec2)
        }
        I::AddVec3 { dst, a, b }
        | I::SubVec3 { dst, a, b }
        | I::MulVec3 { dst, a, b }
        | I::DivVec3 { dst, a, b } => bin(dst, a, b, K::Vec3, K::Vec3, K::Vec3),
        I::MulVec3Float { dst, a, b } | I::DivVec3Float { dst, a, b } => {
            bin(dst, a, b, K::Vec3, K::Float, K::Vec3)
        }
        // glam's quaternion products: run by the helper, bit-identical.
        I::MulQuat { dst, a, b } | I::MulQuatVec3 { dst, a, b } => {
            step().use_(a, U::Mem).use_(b, U::Mem).def(dst, D::Mem)
        }
        I::Concat { dst, a, b } => step().use_(a, U::Mem).use_(b, U::Mem).def(dst, D::Mem),
        I::AddIntImm { dst, a, .. } => un(dst, a, K::Int, K::Int),
        I::LtIntImm { dst, a, .. }
        | I::LeIntImm { dst, a, .. }
        | I::GtIntImm { dst, a, .. }
        | I::GeIntImm { dst, a, .. }
        | I::EqIntImm { dst, a, .. }
        | I::NeIntImm { dst, a, .. } => un(dst, a, K::Int, K::Bool),
        I::AddFloatK { dst, a, .. }
        | I::SubFloatK { dst, a, .. }
        | I::MulFloatK { dst, a, .. }
        | I::DivFloatK { dst, a, .. } => un(dst, a, K::Float, K::Float),
        I::MulIntK { dst, a, .. } | I::DivIntK { dst, a, .. } | I::RemIntK { dst, a, .. } => {
            un(dst, a, K::Int, K::Int)
        }
        I::MulVec2FloatK { dst, a, .. } | I::DivVec2FloatK { dst, a, .. } => {
            un(dst, a, K::Vec2, K::Vec2)
        }
        I::MulVec3FloatK { dst, a, .. } | I::DivVec3FloatK { dst, a, .. } => {
            un(dst, a, K::Vec3, K::Vec3)
        }
        I::LtFloatK { dst, a, .. }
        | I::LeFloatK { dst, a, .. }
        | I::GtFloatK { dst, a, .. }
        | I::GeFloatK { dst, a, .. } => un(dst, a, K::Float, K::Bool),
        I::GetComp { dst, src, .. } => native().use_(src, U::Peek).def(dst, D::Plain(K::Float)),
        I::SetComp { dst, src, .. } => {
            let e = native().use_(src, U::Plain(K::Float)).use_(dst, U::Peek);
            match s.reg_class(dst) {
                Some(k) if dst != src => e.def(dst, D::Plain(k)),
                _ => e,
            }
        }
        I::NewArray { dst, start, count } => step()
            .use_window(start, usize::from(count))
            .def(dst, D::Mem),
        // The index of the hot element accesses may stay in a machine
        // register (the lean helpers take it by value).
        I::GetIndex { dst, arr, idx } => {
            step().use_(arr, U::Mem).use_(idx, U::Peek).def(dst, D::Mem)
        }
        I::SetIndex { arr, idx, src } => step()
            .use_(arr, U::Mem)
            .use_(idx, U::Peek)
            .use_(src, U::Mem),
        I::GetIndexField { dst, arr, idx, .. } => {
            step().use_(arr, U::Mem).use_(idx, U::Peek).def(dst, D::Mem)
        }
        I::SetIndexField { arr, idx, src, .. } => step()
            .use_(arr, U::Mem)
            .use_(idx, U::Peek)
            .use_(src, U::Mem),
        I::ClearIndexField { arr, idx, .. } | I::ClearIndex { arr, idx } => {
            step().use_(arr, U::Mem).use_(idx, U::Mem)
        }
        I::GetGlobalIndex { dst, idx, .. } | I::GetGlobalIndexField { dst, idx, .. } => {
            step().use_(idx, U::Peek).def(dst, D::Mem)
        }
        I::SetGlobalIndexField { idx, src, .. } => step().use_(idx, U::Peek).use_(src, U::Mem),
        I::ClearGlobalIndexField { idx, .. } => step().use_(idx, U::Mem),
        I::Jump { .. } => native(),
        I::JumpIfFalse { cond, .. } | I::JumpIfTrue { cond, .. } => jmp1(cond, K::Bool),
        I::JumpUnlessLtInt { a, b, .. }
        | I::JumpUnlessLeInt { a, b, .. }
        | I::JumpUnlessEqInt { a, b, .. }
        | I::JumpUnlessNeInt { a, b, .. } => jmp2(a, b, K::Int),
        I::JumpUnlessLtIntImm { a, .. }
        | I::JumpUnlessLeIntImm { a, .. }
        | I::JumpUnlessGtIntImm { a, .. }
        | I::JumpUnlessGeIntImm { a, .. }
        | I::JumpUnlessEqIntImm { a, .. }
        | I::JumpUnlessNeIntImm { a, .. } => jmp1(a, K::Int),
        I::JumpUnlessLtFloat { a, b, .. }
        | I::JumpUnlessLeFloat { a, b, .. }
        | I::JumpUnlessEqFloat { a, b, .. }
        | I::JumpUnlessNeFloat { a, b, .. }
        | I::JumpIfLtFloat { a, b, .. }
        | I::JumpIfLeFloat { a, b, .. } => jmp2(a, b, K::Float),
        I::JumpUnlessLtFloatK { a, .. }
        | I::JumpUnlessLeFloatK { a, .. }
        | I::JumpUnlessGtFloatK { a, .. }
        | I::JumpUnlessGeFloatK { a, .. }
        | I::JumpIfLtFloatK { a, .. }
        | I::JumpIfLeFloatK { a, .. }
        | I::JumpIfGtFloatK { a, .. }
        | I::JumpIfGeFloatK { a, .. } => jmp1(a, K::Float),
        I::ForPrep { counter, .. } => jmp2(counter, counter.wrapping_add(1), K::Int),
        I::ForLoop { counter, .. } => {
            jmp2(counter, counter.wrapping_add(1), K::Int).def(counter, D::Plain(K::Int))
        }
        I::ForPrepStep { counter, .. } => jmp2(counter, counter.wrapping_add(1), K::Int)
            .use_(counter.wrapping_add(2), U::Plain(K::Int)),
        I::ForLoopStep { counter, .. } => jmp2(counter, counter.wrapping_add(1), K::Int)
            .use_(counter.wrapping_add(2), U::Plain(K::Int))
            .def(counter, D::Plain(K::Int)),
        I::ForEach { base, .. } => step()
            .use_(base, U::Mem)
            .use_(base.wrapping_add(1), U::Mem)
            .def(base.wrapping_add(1), D::Mem)
            .def(base.wrapping_add(2), D::Mem),
        I::ForMap { base, .. } => step()
            .use_(base, U::Mem)
            .use_(base.wrapping_add(1), U::Mem)
            .def(base.wrapping_add(1), D::Mem)
            .def(base.wrapping_add(2), D::Mem)
            .def(base.wrapping_add(3), D::Mem),
        I::Call { func, args, dst } => {
            let mut e = Effect::new(Plan::Call);
            if let Some(callee) = cx.module.functions.get(usize::from(func)) {
                for (i, ty) in callee.params.iter().enumerate() {
                    let r = usize::from(args) + i;
                    let r = r as Reg;
                    e = e.use_(r, Class::of(ty).map_or(U::Mem, U::Plain));
                }
                e.clobber_from = Some(args);
                e = e.def(dst, Class::of(&callee.ret).map_or(D::Mem, D::Plain));
                if callee.keep_receiver {
                    e = e.def(args, D::Mem);
                }
            }
            e
        }
        I::CallHost { import, args, dst } => {
            let argc = cx
                .module
                .imports
                .get(usize::from(import))
                .map_or(0, |i| i.argc);
            step().use_window(args, argc).def(dst, D::Mem)
        }
        I::CallBuiltin { builtin, args, dst } => match inline_window(builtin) {
            Some((ks, r)) => {
                let mut e = native();
                for (i, k) in ks.iter().enumerate() {
                    e = e.use_(args.wrapping_add(i as Reg), U::Plain(*k));
                }
                e.def(dst, D::Plain(r))
            }
            None => step()
                .use_window(args, builtin_arity(builtin))
                .def(dst, D::Mem),
        },
        I::CallBuiltin1 { builtin, dst, src } => match inline1(builtin) {
            Some((a, r)) => un(dst, src, a, r),
            None => step().use_(src, U::Mem).def(dst, D::Mem),
        },
        I::CallBuiltin2 { builtin, dst, a, b } => match inline2(builtin) {
            Some((ka, kb, r)) => bin(dst, a, b, ka, kb, r),
            None => step().use_(a, U::Mem).use_(b, U::Mem).def(dst, D::Mem),
        },
        I::ArrayPush { arr, src, take } => {
            let plain = s.reg_class(src).is_some();
            let e = step().use_(arr, U::Mem).use_(src, U::Mem);
            match (take, plain) {
                (false, _) => e,
                (true, true) => e.def(src, D::Clean),
                (true, false) => e.def(src, D::Mem),
            }
        }
        I::Print { args, count } => step().use_window(args, usize::from(count)),
        I::Return { src } => {
            let e = native().use_(src, Class::of(&cx.f.ret).map_or(U::Mem, U::Plain));
            if cx.f.keep_receiver {
                e.use_(0, U::Mem)
            } else {
                e
            }
        }
        I::ReturnUnit => {
            if cx.f.keep_receiver {
                native().use_(0, U::Mem)
            } else {
                native()
            }
        }
        I::Take { dst, src } => step().use_(src, U::Mem).def(dst, D::Mem).def(src, D::Mem),
        I::ClearGlobal { .. } => step(),
        I::NewStruct { dst, start, ty } => {
            let n = cx
                .module
                .struct_types
                .get(usize::from(ty))
                .map_or(0, |t| t.fields.len());
            step().use_window(start, n).def(dst, D::Mem)
        }
        I::GetField { dst, src, .. } | I::GetTag { dst, src } => {
            step().use_(src, U::Mem).def(dst, D::Mem)
        }
        I::SetField { dst, src, .. } => step().use_(dst, U::Mem).use_(src, U::Mem).def(dst, D::Mem),
        I::ClearField { dst, .. } => step().use_(dst, U::Mem).def(dst, D::Mem),
        I::NewVariant { dst, start, ctor } => {
            let n = cx
                .module
                .variant_ctors
                .get(usize::from(ctor))
                .and_then(|(ty, tag)| ty.variants.get(*tag as usize))
                .map_or(0, |v| v.fields.len());
            step().use_window(start, n).def(dst, D::Mem)
        }
        I::Switch { src, .. } => jmp1(src, K::Int),
        I::NewMap { dst, start, count } => step()
            .use_window(start, 2 * usize::from(count))
            .def(dst, D::Mem),
        I::GetMap { dst, map, key } => step().use_(map, U::Mem).use_(key, U::Mem).def(dst, D::Mem),
        // Plain results: the lean helper returns the bool.
        I::MapHas { dst, map, key } | I::MapRemove { dst, map, key } => step()
            .use_(map, U::Mem)
            .use_(key, U::Mem)
            .def(dst, D::Plain(K::Bool)),
        I::MapGetOr { dst, map, key } => step()
            .use_(map, U::Mem)
            .use_(key, U::Mem)
            .use_(key.wrapping_add(1), U::Mem)
            .def(dst, D::Mem),
        I::SetMap { map, key, src } => step().use_(map, U::Mem).use_(key, U::Mem).use_(src, U::Mem),
        I::ClearMapValue { map, key } => step().use_(map, U::Mem).use_(key, U::Mem),
        I::ConcatN { dst, start, count } => step()
            .use_window(start, usize::from(count))
            .def(dst, D::Mem),
        I::Send { args } => step().use_(args, U::Mem).use_(args.wrapping_add(1), U::Mem),
        I::Broadcast { src } => step().use_(src, U::Mem),
        I::CheckSame { a, b } => step().use_(a, U::Mem).use_(b, U::Mem),
        I::StartCo { func, args, dst } => {
            let n = cx
                .module
                .functions
                .get(usize::from(func))
                .map_or(0, |f| f.params.len());
            step().use_window(args, n).def(dst, D::Mem)
        }
        I::CoOp { dst, src, .. } => step().use_(src, U::Mem).def(dst, D::Mem),
        // Never compiled (functions that wait are refused); described as
        // the generic helper, which leaves machine code at it.
        I::Wait { src, .. } => step().use_(src, U::Mem),
    }
}

/// The [`Plan::Inline`] effect of a container access, if machine code
/// performs it: reads need the class of the loaded value ([`speculate`]),
/// writes a source register already held as a plain value.
fn inline_effect<C>(cx: &Ctx<'_, C>, pc: usize, instr: &Instr, s: &dyn Locs) -> Option<Effect> {
    use Def as D;
    use Instr as I;
    use Use as U;
    if !cx.inline {
        return None;
    }
    let e = || Effect::new(Plan::Inline);
    Some(match *instr {
        I::GetIndex { dst, arr, idx } | I::GetIndexField { dst, arr, idx, .. } => e()
            .use_(arr, U::Mem)
            .use_(idx, U::Plain(Class::Int))
            .def(dst, D::Plain(cx.spec(pc)?)),
        I::GetGlobalIndex { dst, idx, .. } | I::GetGlobalIndexField { dst, idx, .. } => e()
            .use_(idx, U::Plain(Class::Int))
            .def(dst, D::Plain(cx.spec(pc)?)),
        I::GetField { dst, src, .. } => e().use_(src, U::Mem).def(dst, D::Plain(cx.spec(pc)?)),
        // The element goes to the loop variable's slot, as in the
        // interpreter: when the loop ends, the variable keeps its value.
        I::ForEach { base, .. } => {
            cx.spec(pc)?;
            e().use_(base, U::Mem)
                .use_(base.wrapping_add(1), U::Plain(Class::Int))
                .def(base.wrapping_add(1), D::Plain(Class::Int))
                .def(base.wrapping_add(2), D::Mem)
        }
        I::CallBuiltin1 {
            builtin: Builtin::ArrayLen,
            dst,
            src,
        }
        | I::GetTag { dst, src } => e().use_(src, U::Mem).def(dst, D::Plain(Class::Int)),
        I::SetIndex { arr, idx, src } | I::SetIndexField { arr, idx, src, .. } => {
            let k = s.reg_class(src)?;
            e().use_(arr, U::Mem)
                .use_(idx, U::Plain(Class::Int))
                .use_(src, U::Plain(k))
        }
        I::SetGlobalIndexField { idx, src, .. } => {
            let k = s.reg_class(src)?;
            e().use_(idx, U::Plain(Class::Int)).use_(src, U::Plain(k))
        }
        I::SetField { dst, src, .. } => {
            let k = s.reg_class(src)?;
            e().use_(dst, U::Mem)
                .use_(src, U::Plain(k))
                .def(dst, D::Mem)
        }
        _ => return None,
    })
}

/// The class of the plain values in an array of static type `ty`
/// (`field`: of that field of its struct elements).
fn elem_class(ty: &Type, field: Option<usize>) -> Option<Class> {
    let Type::Array(elem) = ty else { return None };
    match field {
        None => Class::of(elem),
        Some(fi) => field_class(elem, fi),
    }
}

/// The class of field `fi` of a value of static struct type `ty`.
fn field_class(ty: &Type, fi: usize) -> Option<Class> {
    match ty {
        Type::Struct(st) => st.fields.get(fi).and_then(|f| Class::of(&f.ty)),
        _ => None,
    }
}

/// The declared type of the named local (or parameter) in register `r` at
/// `pc`, if the function's debug information knows it.
fn local_type(f: &Function, r: Reg, pc: usize) -> Option<&Type> {
    f.locals
        .iter()
        .filter(|l| l.reg == r && l.start as usize <= pc && pc < l.end as usize)
        .max_by_key(|l| l.start)
        .and_then(|l| l.ty.as_ref())
}

/// Whether [`speculate`] guesses a class for `i`.
fn is_container_read(i: &Instr) -> bool {
    matches!(
        i,
        Instr::GetIndex { .. }
            | Instr::GetIndexField { .. }
            | Instr::GetGlobalIndex { .. }
            | Instr::GetGlobalIndexField { .. }
            | Instr::GetField { .. }
            | Instr::ForEach { .. }
    )
}

/// For every container read, the class of the plain value it loads, when
/// it can be told ahead of time: from the declared type of the container
/// (a global, or a named local or parameter), or else from how the next
/// instructions of the block use the result. Machine code checks the
/// value's tag (or the array's storage kind) against this class, so a wrong
/// guess costs a side exit, never correctness.
pub(super) fn speculate<C>(
    module: &Module<C>,
    f: &Function,
    blocks: &[Block],
    block_of: &[usize],
) -> Vec<Option<Class>> {
    use Instr as I;
    let cx = Ctx {
        module,
        f,
        inline: false,
        spec: &[],
    };
    let global_ty = |g: u16| module.globals.get(usize::from(g)).map(|g| &g.ty);
    // The class the first use of `r` from `from` to the end of its block
    // expects, if that use reads it as a plain value.
    let first_use = |r: Reg, from: usize| -> Option<Class> {
        let end = blocks
            .get(*block_of.get(from)?)?
            .end
            .min(from.saturating_add(LOOKAHEAD));
        for (q, instr) in f.code.iter().enumerate().take(end).skip(from) {
            let e = effect(&cx, q, instr, &AllMem);
            if let Some(&(_, u)) = e.uses.iter().find(|(x, _)| *x == r) {
                return match u {
                    Use::Plain(k) => Some(k),
                    Use::Mem | Use::Peek => None,
                };
            }
            if e.defs.iter().any(|(x, _)| *x == r) || e.clobber_from.is_some_and(|c| r >= c) {
                return None;
            }
        }
        None
    };
    f.code
        .iter()
        .enumerate()
        .map(|(pc, instr)| match *instr {
            I::GetIndex { dst, arr, .. } => local_type(f, arr, pc)
                .and_then(|t| elem_class(t, None))
                .or_else(|| first_use(dst, pc + 1)),
            I::GetIndexField {
                dst, arr, field, ..
            } => local_type(f, arr, pc)
                .and_then(|t| elem_class(t, Some(usize::from(field))))
                .or_else(|| first_use(dst, pc + 1)),
            I::GetGlobalIndex { dst, glob, .. } => global_ty(glob)
                .and_then(|t| elem_class(t, None))
                .or_else(|| first_use(dst, pc + 1)),
            I::GetGlobalIndexField {
                dst, glob, field, ..
            } => global_ty(glob)
                .and_then(|t| elem_class(t, Some(usize::from(field))))
                .or_else(|| first_use(dst, pc + 1)),
            I::GetField { dst, src, field } => local_type(f, src, pc)
                .and_then(|t| field_class(t, usize::from(field)))
                .or_else(|| first_use(dst, pc + 1)),
            I::ForEach { base, .. } => local_type(f, base, pc)
                .and_then(|t| elem_class(t, None))
                .or_else(|| local_type(f, base.wrapping_add(2), pc + 1).and_then(Class::of))
                .or_else(|| first_use(base.wrapping_add(2), pc + 1)),
            _ => None,
        })
        .collect()
}

/// For every struct access, the number of fields of the struct type its
/// container's static type names (see [`Analysis::struct_fields`]).
fn struct_counts<C>(module: &Module<C>, f: &Function) -> Vec<u16> {
    use Instr as I;
    let count = |ty: Option<&Type>, elem: bool| -> u16 {
        let ty = match (ty, elem) {
            (Some(Type::Array(e)), true) => Some(&**e),
            (t, false) => t,
            _ => None,
        };
        match ty {
            Some(Type::Struct(st)) => u16::try_from(st.fields.len()).unwrap_or(0),
            _ => 0,
        }
    };
    let global_ty = |g: u16| module.globals.get(usize::from(g)).map(|g| &g.ty);
    f.code
        .iter()
        .enumerate()
        .map(|(pc, instr)| match *instr {
            I::GetIndexField { arr, .. } | I::SetIndexField { arr, .. } => {
                count(local_type(f, arr, pc), true)
            }
            I::GetGlobalIndexField { glob, .. } | I::SetGlobalIndexField { glob, .. } => {
                count(global_ty(glob), true)
            }
            I::GetField { src, .. } => count(local_type(f, src, pc), false),
            I::SetField { dst, .. } => count(local_type(f, dst, pc), false),
            _ => 0,
        })
        .collect()
}

/// The class of global `idx` if its declared type is plain.
fn global_class<C>(cx: &Ctx<'_, C>, idx: u16) -> Option<Class> {
    cx.module
        .globals
        .get(usize::from(idx))
        .and_then(|g| Class::of(&g.ty))
}

/// `true` if the instruction may call a helper that charges the meter or
/// faults after having effects: it ends a fuel segment.
pub(super) fn ends_segment(instr: &Instr, inline: bool) -> bool {
    use Instr as I;
    match *instr {
        // Inline in machine code (leaving it on any failure, before
        // effects).
        I::GetTag { .. }
        | I::CallBuiltin1 {
            builtin: Builtin::ArrayLen,
            ..
        } if inline => false,
        I::Call { .. } | I::SetGlobal { .. } | I::Eq { .. } | I::Ne { .. } => true,
        I::CallBuiltin { builtin, .. } => inline_window(builtin).is_none(),
        I::CallBuiltin1 { builtin, .. } => inline1(builtin).is_none(),
        I::CallBuiltin2 { builtin, .. } => inline2(builtin).is_none(),
        // Helpers that never charge the meter.
        I::LoadConst { .. }
        | I::Move { .. }
        | I::GetGlobal { .. }
        | I::GetField { .. }
        | I::GetIndex { .. }
        | I::GetIndexField { .. }
        | I::GetGlobalIndex { .. }
        | I::GetGlobalIndexField { .. }
        | I::SetIndex { .. }
        | I::CallHost { .. } => false,
        _ => {
            // Everything executed by the step helper.
            let all_mem = AllMem;
            matches!(effect_plan_only(instr, &all_mem), Plan::Step)
        }
    }
}

/// Whether function `f` itself never puts a heap value into one of its
/// registers: its parameters are all plain, and none of its instructions
/// defines a register with anything but a plain value (moves only copy
/// values that exist in the frame, so with no heap source they copy plain
/// ones; calls return a plain value or `unit`). A conservative syntactic
/// check: anything else counts as a possible heap value.
fn makes_no_heap<C>(module: &Module<C>, f: &Function) -> bool {
    if !f.params.iter().all(|t| Class::of(t).is_some()) {
        return false;
    }
    let cx = Ctx {
        module,
        f,
        inline: false,
        spec: &[],
    };
    f.code.iter().enumerate().all(|(pc, instr)| match *instr {
        Instr::Move { .. } => true,
        Instr::Call { func, .. } => module
            .functions
            .get(usize::from(func))
            .is_some_and(|g| g.ret == Type::Unit || Class::of(&g.ret).is_some()),
        _ => {
            let e = effect(&cx, pc, instr, &AllMem);
            e.clobber_from.is_none() && e.defs.iter().all(|&(_, d)| matches!(d, Def::Plain(_)))
        }
    })
}

/// What the analysis of a caller knows about every function it may
/// call, computed once per module.
#[derive(Debug)]
pub(super) struct Callees {
    /// Per function: [`heap_free_calls`].
    pub heap_free: Box<[bool]>,
    /// Per function: the fuel bound of [`straight_costs`] (0: unbounded).
    pub cost: Box<[u32]>,
    /// Per function: the flat size of [`straight_costs`] (0: unbounded).
    pub flat: Box<[u32]>,
    /// Per function: a call of it cannot change the heap
    /// ([`straight_costs`]).
    pub quiet: Box<[bool]>,
}

impl Callees {
    /// The tables for `module`.
    pub(super) fn of<C>(module: &Module<C>) -> Callees {
        let heap_free = heap_free_calls(module);
        let (cost, flat, quiet) = straight_costs(module, &heap_free);
        Callees {
            heap_free,
            cost,
            flat,
            quiet,
        }
    }

    /// The most fuel a call of `func` can spend, if it is bounded
    /// ([`straight_costs`]).
    fn cost_of(&self, instr: &Instr) -> Option<u32> {
        match *instr {
            Instr::Call { func, .. } => {
                self.cost.get(usize::from(func)).copied().filter(|&c| c > 0)
            }
            _ => None,
        }
    }
}

/// Longest function [`straight_costs`] bounds.
const MAX_STRAIGHT: usize = 64;

/// Most fuel [`straight_costs`] lets one call spend, callees included.
const MAX_STRAIGHT_COST: u32 = 256;

/// Per function of `module`: the most fuel one call of it can spend, in
/// any tier, or 0 if that is not bounded by a small constant; its
/// instruction count with every call replaced by the callee's (the same
/// recursively), 0 if unbounded; and whether a call of it is *quiet*:
/// cannot change the heap.
///
/// Bounded are functions of at most [`MAX_STRAIGHT`] instructions whose
/// branches all go forward and whose instructions never charge more than
/// their own unit (no host call or helper that charges the meter:
/// [`ends_segment`] is false), except calls of bounded functions. The
/// bound is the longest path through the code, in instructions, where a
/// call weighs one plus its callee's bound (at most
/// [`MAX_STRAIGHT_COST`]). The interpreter charges exactly one unit per
/// instruction there, and machine code charges the same. A caller's fuel
/// check before such a call can cover the callee and what follows it
/// (see [`fuel_checks`]). A bounded function never reaches itself
/// through calls (each callee is bounded before its callers), so the C
/// generator can inline it, and the flat size says how much code that
/// makes.
///
/// Quiet is a bounded function that leaves no heap value behind
/// (`heap_free`, [`heap_free_calls`]) and whose instructions, in a state
/// where nothing is known about its registers, invalidate no guard fact
/// ([`fact_kills`]: plain register work, inline reads) and calls only
/// quiet functions. Its own drops of stale values in its frame are the
/// only heap effects of such a call, and nothing in it reads a reference
/// count, so a caller's early drops may span it ([`early_drops`]).
///
/// Computed in rounds: each round bounds the functions whose callees all
/// have bounds; a round that bounds nothing new ends it.
fn straight_costs<C>(
    module: &Module<C>,
    heap_free: &[bool],
) -> (Box<[u32]>, Box<[u32]>, Box<[bool]>) {
    let fs = &module.functions;
    let mut cost = vec![0u32; fs.len()];
    let mut flat = vec![0u32; fs.len()];
    let mut quiet = vec![false; fs.len()];
    let mut open: Vec<usize> = (0..fs.len())
        .filter(|&i| (1..=MAX_STRAIGHT).contains(&fs[i].code.len()))
        .collect();
    loop {
        let before = open.len();
        open.retain(
            |&i| match straight_cost(module, &fs[i], &cost, &flat, &quiet) {
                Some((0, _, _)) => true,
                Some((c, size, q)) => {
                    cost[i] = c;
                    flat[i] = size;
                    quiet[i] = q && heap_free.get(i).copied().unwrap_or(false);
                    false
                }
                None => false,
            },
        );
        if open.len() == before {
            return (cost.into(), flat.into(), quiet.into());
        }
    }
}

/// [`straight_costs`] for one function, given what is known so far:
/// `Some((bound, flat size, quiet unless it makes heap values))`,
/// `Some((0, ..))` if it calls a function without a bound yet, `None` if
/// it can never be bounded.
fn straight_cost<C>(
    module: &Module<C>,
    f: &Function,
    cost: &[u32],
    flat: &[u32],
    quiet: &[bool],
) -> Option<(u32, u32, bool)> {
    let cx = Ctx {
        module,
        f,
        inline: false,
        spec: &[],
    };
    let n = f.code.len();
    let mut longest = vec![0u32; n];
    let mut size = 0u32;
    let mut waits = false;
    let mut calm = true;
    for pc in (0..n).rev() {
        let instr = &f.code[pc];
        let weight = match *instr {
            Instr::Call { func, .. } => match cost.get(usize::from(func)) {
                Some(&0) => {
                    waits = true;
                    1
                }
                Some(&c) => {
                    size = size.saturating_add(flat[usize::from(func)]);
                    calm &= quiet[usize::from(func)];
                    c.saturating_add(1)
                }
                None => return None,
            },
            Instr::CallHost { .. } => return None,
            _ if ends_segment(instr, false) => return None,
            _ => {
                let e = effect(&cx, pc, instr, &AllMem);
                calm &= e.clobber_from.is_none()
                    && fact_kills(instr, e.plan, false) == Kills::default();
                1
            }
        };
        size = size.saturating_add(1);
        let mut more = 0;
        for s in successors(f, pc) {
            if s <= pc || s >= n {
                return None;
            }
            more = more.max(longest[s]);
        }
        longest[pc] = weight.saturating_add(more);
    }
    if waits {
        return Some((0, 0, false));
    }
    let c = longest
        .first()
        .copied()
        .filter(|&c| c <= MAX_STRAIGHT_COST)?;
    Some((c, size, calm))
}

/// Per function of `module`: a call to it leaves no heap value in any
/// register slot it or its callees use, other than those that held one
/// before the call. True when no function reachable from it through calls
/// puts a heap value into a register ([`makes_no_heap`]): those functions
/// only ever write plain values to the register stack (their results
/// included), and every slot nobody writes keeps what it held.
///
/// Computed for the whole module at once, in time linear in its code:
/// the functions that can reach one that makes heap values, found by
/// walking the call graph backwards from those.
pub(super) fn heap_free_calls<C>(module: &Module<C>) -> Box<[bool]> {
    let n = module.functions.len();
    let mut callers: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut bad: Vec<bool> = vec![false; n];
    let mut todo = Vec::new();
    for (i, f) in module.functions.iter().enumerate() {
        for instr in &f.code {
            if let Instr::Call { func, .. } = *instr {
                match callers.get_mut(usize::from(func)) {
                    Some(c) => c.push(i),
                    // A call to no function: never trusted.
                    None => bad[i] = true,
                }
            }
        }
        if !makes_no_heap(module, f) {
            bad[i] = true;
        }
    }
    for (i, b) in bad.iter().enumerate() {
        if *b {
            todo.push(i);
        }
    }
    while let Some(g) = todo.pop() {
        for &c in &callers[g] {
            if !bad[c] {
                bad[c] = true;
                todo.push(c);
            }
        }
    }
    bad.into_iter().map(|b| !b).collect()
}

/// A state where every register is in memory.
struct AllMem;
impl Locs for AllMem {
    fn reg_class(&self, _r: Reg) -> Option<Class> {
        None
    }
}

/// The plan of instructions whose plan does not depend on the module.
fn effect_plan_only(instr: &Instr, _s: &dyn Locs) -> Plan {
    use Instr as I;
    match *instr {
        I::MulQuat { .. }
        | I::MulQuatVec3 { .. }
        | I::Concat { .. }
        | I::NewArray { .. }
        | I::GetIndex { .. }
        | I::SetIndex { .. }
        | I::GetIndexField { .. }
        | I::SetIndexField { .. }
        | I::ClearIndexField { .. }
        | I::ClearIndex { .. }
        | I::GetGlobalIndex { .. }
        | I::GetGlobalIndexField { .. }
        | I::SetGlobalIndexField { .. }
        | I::ClearGlobalIndexField { .. }
        | I::ForEach { .. }
        | I::ForMap { .. }
        | I::CallHost { .. }
        | I::ArrayPush { .. }
        | I::Print { .. }
        | I::Take { .. }
        | I::ClearGlobal { .. }
        | I::NewStruct { .. }
        | I::GetField { .. }
        | I::GetTag { .. }
        | I::SetField { .. }
        | I::ClearField { .. }
        | I::NewVariant { .. }
        | I::NewMap { .. }
        | I::GetMap { .. }
        | I::MapHas { .. }
        | I::MapGetOr { .. }
        | I::MapRemove { .. }
        | I::SetMap { .. }
        | I::ClearMapValue { .. }
        | I::ConcatN { .. }
        | I::Send { .. }
        | I::Broadcast { .. }
        | I::CheckSame { .. }
        | I::Wait { .. }
        | I::StartCo { .. }
        | I::CoOp { .. } => Plan::Step,
        _ => Plan::Native,
    }
}

/// Control-flow successors of the instruction at `pc` (`None` for an
/// instruction that leaves the function).
pub(super) fn successors(f: &Function, pc: usize) -> Vec<usize> {
    use Instr as I;
    let Some(instr) = f.code.get(pc) else {
        return Vec::new();
    };
    let next = pc + 1;
    match *instr {
        I::Jump { target } => vec![target as usize],
        I::JumpIfFalse { target, .. }
        | I::JumpIfTrue { target, .. }
        | I::ForPrep { target, .. }
        | I::ForLoop { target, .. }
        | I::ForEach { target, .. }
        | I::ForMap { target, .. }
        | I::ForPrepStep { target, .. }
        | I::ForLoopStep { target, .. } => vec![target as usize, next],
        I::Switch { table, .. } => {
            let mut v: Vec<usize> = f
                .jump_tables
                .get(usize::from(table))
                .map(|t| t.iter().map(|&p| p as usize).collect())
                .unwrap_or_default();
            v.sort_unstable();
            v.dedup();
            v
        }
        I::Return { .. } | I::ReturnUnit => Vec::new(),
        ref other => {
            let mut copy = *other;
            match copy.short_target_mut() {
                Some(t) => vec![usize::from(*t), next],
                None => vec![next],
            }
        }
    }
}

/// `true` if the instruction ends a basic block.
fn ends_block(instr: &Instr) -> bool {
    use Instr as I;
    let mut copy = *instr;
    copy.short_target_mut().is_some()
        || matches!(
            instr,
            I::Jump { .. }
                | I::JumpIfFalse { .. }
                | I::JumpIfTrue { .. }
                | I::ForPrep { .. }
                | I::ForLoop { .. }
                | I::ForEach { .. }
                | I::ForMap { .. }
                | I::ForPrepStep { .. }
                | I::ForLoopStep { .. }
                | I::Switch { .. }
                | I::Return { .. }
                | I::ReturnUnit
        )
}

/// A basic block: instructions `start..end`.
#[derive(Clone, Debug)]
pub(super) struct Block {
    pub start: usize,
    pub end: usize,
    pub succs: Vec<usize>,
    pub preds: Vec<usize>,
}

/// A register set (one bit per register).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Self {
        Bits(vec![0; n.div_ceil(64)])
    }
    pub(super) fn get(&self, r: usize) -> bool {
        self.0.get(r / 64).is_some_and(|w| w >> (r % 64) & 1 == 1)
    }
    fn set(&mut self, r: usize) {
        if let Some(w) = self.0.get_mut(r / 64) {
            *w |= 1 << (r % 64);
        }
    }
    fn clear(&mut self, r: usize) {
        if let Some(w) = self.0.get_mut(r / 64) {
            *w &= !(1 << (r % 64));
        }
    }
    fn intersect(&mut self, o: &Bits) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            let n = *a & *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }
    fn fill(&mut self, v: bool) {
        self.0.fill(if v { u64::MAX } else { 0 });
    }
    fn union(&mut self, o: &Bits) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            let n = *a | *b;
            changed |= n != *a;
            *a = n;
        }
        changed
    }
}

/// The analysis result.
pub(super) struct Analysis {
    /// Container accesses may be inline ([`Plan::Inline`]).
    pub inline: bool,
    /// Classes of container reads (see [`speculate`]).
    pub spec: Vec<Option<Class>>,
    pub nregs: usize,
    pub blocks: Vec<Block>,
    /// Block index of each pc.
    pub block_of: Vec<usize>,
    /// Live registers before each pc.
    pub live_in: Vec<Bits>,
    /// Entry state of each block.
    pub entry: Vec<Vec<Ab>>,
    /// Entry state of each block without the loop-header preference for
    /// plain states (the first forward pass): the state of the plain copy
    /// of a versioned loop (see [`LoopPlan`]). Empty when no loop
    /// preferred anything (then it is `entry`).
    pub entry_plain: Vec<Vec<Ab>>,
    /// Per loop header (or entry block), the preferred registers that
    /// this function's own code may leave a heap value in, and that the
    /// edges in drop if they do (see [`early_drops`]); empty elsewhere.
    pub drop_ok: Vec<Bits>,
    /// The registers dead at the function's native entry whose heap value
    /// may be dropped there already, although the interpreter would drop
    /// it later (see [`early_drops`]): ahead-of-time code drops them all after one
    /// combined check and then defines them without drop checks.
    pub entry_drops: Bits,
    /// The loops compiled in two copies (see [`LoopPlan`]), by header
    /// block, in block order.
    pub loops: Vec<LoopPlan>,
    /// Entry points: pc 0, then the loop headers (targets of backward
    /// branches), in pc order.
    pub entries: Vec<usize>,
    /// `true` where a fuel segment starts.
    pub seg_start: Vec<bool>,
    /// Instructions charged by the segment from this pc to its end.
    pub charged_after: Vec<u32>,
    /// At the check points among the segment starts: the fuel the check
    /// must find (see [`fuel_checks`]); 0 elsewhere.
    pub fuel_check: Vec<u32>,
    /// After an instruction whose helper may spend more fuel than its
    /// segment charged but whose successor is not a check point (an inline
    /// store's slow path): the fuel that path must still have, or it
    /// leaves before the next instruction (see [`fuel_checks`]); 0
    /// elsewhere.
    pub fuel_after: Vec<u32>,
    /// Per container access: the number of fields of the struct its
    /// static type says the element (or register) holds (0: unknown, or
    /// not a struct). Machine code checks the field count against it once
    /// per struct instead of once per field.
    pub struct_fields: Vec<u16>,
    /// Where the hot code's time would go (see [`Profile`]).
    pub profile: Profile,
}

/// A static estimate of what compiling a function buys.
///
/// Every instruction in the function's loops (or in the whole function if
/// it has none) adds what it is expected to save, in [`COST_UNIT`]s, as
/// machine code over the interpreter: inline machine code saves the
/// interpreter's dispatch and decoding, a helper call costs more than the
/// interpreter's inline handler for the same instruction (see
/// [`Saving`]). Instructions in nested loops run more often, so each level
/// of nesting multiplies an instruction's weight by [`NEST_WEIGHT`] (up to
/// [`MAX_NEST`] levels). A function is worth compiling when the total is
/// positive and the functions it calls are worth compiling too.
///
/// The weights were measured on an i9-10900KF (release build) with small
/// loops of each kind, run interpreted and forced through the JIT: an
/// inline arithmetic instruction saves about 1.5 ns, an inline container
/// access about 3 ns, a native call about 3 ns; a lean helper (field and
/// element access that cannot be inline, map insertion and loop steps,
/// allocation, `push`, `pop`) loses about 2 ns, a map lookup through its
/// helper costs what the interpreter's handler costs, a copy of a
/// heap value 1.5 ns, and an instruction that machine code runs through
/// the generic `jit_step` helper about 10 ns (it writes back the registers
/// machine code keeps in CPU registers, decodes the instruction again and
/// reloads them).
#[derive(Clone, Debug, Default)]
pub(super) struct Profile {
    /// Inline machine-code instructions (arithmetic, branches, inline
    /// container accesses, native calls), unweighted; for diagnostics.
    pub native: u32,
    /// Instructions run by a helper (containers, strings, copies of heap
    /// values), unweighted; for diagnostics. Host calls are left out: they
    /// cost the same either way.
    pub helper: u32,
    /// The weighted estimate of time saved, in [`COST_UNIT`]s.
    pub gain: i64,
    /// Functions called anywhere in the function (by index), deduplicated.
    pub calls: Vec<u16>,
    /// The calls counted in `gain`, by callee, with their summed nesting
    /// weights: if a callee will not have machine code, each such call
    /// costs [`Saving::Nested`] instead of saving [`Saving::Call`].
    pub call_weights: Vec<(u16, i64)>,
}

/// The unit of [`Profile::gain`]: half a nanosecond.
pub(super) const COST_UNIT: &str = "0.5 ns";

/// Weight factor per level of loop nesting.
const NEST_WEIGHT: i64 = 4;

/// Deepest loop nesting that still raises an instruction's weight.
const MAX_NEST: u32 = 3;

/// What one execution of an instruction saves as machine code, in
/// [`COST_UNIT`]s (negative: it costs more than in the interpreter).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Saving {
    /// Plain inline machine code (measured: 0.3 ns against 1.7 ns for
    /// integer arithmetic).
    Native = 3,
    /// An inline container access.
    Inline = 6,
    /// A native call to a function with machine code (measured: a call
    /// and its return about 13 ns cheaper than the interpreter's; the
    /// return counts as [`Saving::Native`]).
    Call = 22,
    /// A host call: the same work either way.
    Neutral = 0,
    /// A lean helper (see [`has_lean_helper`]): about 2 ns more than the
    /// interpreter's handler (the flushes and the call).
    Lean = -4,
    /// The generic `jit_step` helper (measured: about 14 ns, against
    /// 1.5 ns for a simple instruction in the interpreter).
    Step = -25,
    /// A native call to a function without machine code, run by the
    /// interpreter nested under machine code (`helpers::jit_call_interp`):
    /// about 50 ns more than the interpreter's own call.
    Nested = -100,
}

/// Instructions that machine code runs through a dedicated lean helper
/// when it cannot do them inline (the translator's `lean`).
pub(super) fn has_lean_helper(instr: &Instr) -> bool {
    matches!(
        instr,
        Instr::Move { .. }
            | Instr::GetField { .. }
            | Instr::GetIndex { .. }
            | Instr::GetIndexField { .. }
            | Instr::GetGlobalIndex { .. }
            | Instr::GetGlobalIndexField { .. }
            | Instr::SetIndex { .. }
            | Instr::SetIndexField { .. }
            | Instr::SetGlobalIndexField { .. }
            | Instr::CallHost { .. }
            | Instr::GetMap { .. }
            | Instr::MapGetOr { .. }
            | Instr::MapHas { .. }
            | Instr::MapRemove { .. }
            | Instr::SetMap { .. }
            | Instr::ForMap { .. }
            | Instr::NewStruct { .. }
            | Instr::NewVariant { .. }
            | Instr::NewArray { .. }
            | Instr::ArrayPush { .. }
            | Instr::CallBuiltin1 {
                builtin: Builtin::ArrayPop,
                ..
            }
    )
}

/// What `instr`, planned as `plan`, saves per execution.
pub(super) fn saving(plan: Plan, instr: &Instr) -> Saving {
    match (plan, instr) {
        (_, Instr::CallHost { .. }) => Saving::Neutral,
        // Map lookups through their lean helpers cost what the
        // interpreter's handlers cost (measured: 8.7 ns against 8.8 ns
        // for `get`, 6.5 against 7 for `has`); inserting and `for k, v`
        // lose about 2 ns, like other lean helpers.
        (
            Plan::Step,
            Instr::GetMap { .. }
            | Instr::MapGetOr { .. }
            | Instr::MapHas { .. }
            | Instr::MapRemove { .. },
        ) => Saving::Neutral,
        (Plan::Native, _) => Saving::Native,
        (Plan::Inline, _) => Saving::Inline,
        (Plan::Call, _) => Saving::Call,
        (Plan::Step | Plan::Copy, i) if has_lean_helper(i) => Saving::Lean,
        (Plan::Step | Plan::Copy, _) => Saving::Step,
    }
}

impl Profile {
    /// The estimated gain once it is known which callees get machine code
    /// (`compiled`): calls to the others cost a nested interpreter run.
    pub(super) fn gain_with(&self, mut compiled: impl FnMut(u16) -> bool) -> i64 {
        let mut gain = self.gain;
        for &(callee, weight) in &self.call_weights {
            if !compiled(callee) {
                gain += (Saving::Nested as i64 - Saving::Call as i64) * weight;
            }
        }
        gain
    }
}

impl Analysis {
    /// Is register `r` live before `pc`?
    pub(super) fn live(&self, pc: usize, r: usize) -> bool {
        self.live_in.get(pc).is_some_and(|b| b.get(r))
    }
}

/// A state vector for the in-block transfer of [`Ab`].
struct AbState<'a>(&'a mut [Ab]);
impl Locs for AbState<'_> {
    fn reg_class(&self, r: Reg) -> Option<Class> {
        match self.0.get(usize::from(r)) {
            Some(Ab::Reg(k)) => Some(*k),
            _ => None,
        }
    }
}

/// Applies `e` to an abstract state.
pub(super) fn apply(state: &mut [Ab], e: &Effect) {
    for &(r, u) in &e.uses {
        if let (Use::Plain(k), Some(slot)) = (u, state.get_mut(usize::from(r))) {
            // A mismatching class is a definite type error; the translator
            // refuses it. Here it just keeps the analysis monotone.
            *slot = Ab::Reg(k);
        }
    }
    if let Some(from) = e.clobber_from {
        for slot in state.iter_mut().skip(usize::from(from)) {
            *slot = Ab::Mem;
        }
    }
    for &(r, d) in &e.defs {
        if let Some(slot) = state.get_mut(usize::from(r)) {
            *slot = match d {
                Def::Plain(k) => Ab::Reg(k),
                Def::Mem => Ab::Mem,
                Def::Clean => Ab::Plain,
            };
        }
    }
}

/// Joins incoming state `x` into `into` for a register that is live or not.
fn join(into: Ab, x: Ab, live: bool) -> Ab {
    match (into, x) {
        (Ab::Unset, x) => normalize(x, live),
        (a, Ab::Unset) => a,
        (a, b) => {
            let (a, b) = (normalize(a, live), normalize(b, live));
            if live {
                match (a, b) {
                    (Ab::Reg(p), Ab::Reg(q)) if p == q => a,
                    _ => Ab::Mem,
                }
            } else if a == Ab::Plain && b == Ab::Plain {
                Ab::Plain
            } else {
                Ab::Mem
            }
        }
    }
}

/// The state of a register at a block entry given its liveness.
fn normalize(x: Ab, live: bool) -> Ab {
    match (x, live) {
        (Ab::Reg(_) | Ab::Plain, false) => Ab::Plain,
        (Ab::Plain, true) => Ab::Mem,
        (x, _) => x,
    }
}

/// Analyzes function `fidx` of `module`, or explains why it cannot be
/// compiled.
#[allow(clippy::too_many_lines)]
pub(super) fn analyze<C>(
    module: &Module<C>,
    fidx: usize,
    inline: bool,
    callees: &Callees,
    work: &mut Work,
) -> Result<Analysis, String> {
    let f = module
        .functions
        .get(fidx)
        .ok_or_else(|| "no such function".to_string())?;
    if f.suspends {
        // A coroutine suspends in the interpreter, with its frames as data
        // (`crate::coroutine`); what it calls is compiled as usual.
        return Err("waits (a coroutine body)".to_string());
    }
    let n = f.code.len();
    if n == 0 || n > MAX_CODE {
        return Err(format!("{n} instructions"));
    }
    if f.num_regs > MAX_REGS {
        return Err(format!("{} registers", f.num_regs));
    }
    let nregs = f.num_regs as usize;
    if n.saturating_mul(nregs.max(1)) > MAX_LIVE_BITS {
        return Err("function too large".to_string());
    }
    // Register sets (validation, liveness) do not depend on the plans.
    let cx = Ctx {
        module,
        f,
        inline: false,
        spec: &[],
    };

    let words = nregs.div_ceil(64) + 1;
    // Validation, blocks, the effects for liveness, one liveness pass and
    // the per-pc sets: a lower bound of what follows.
    work.charge(n * (3 * EFFECT + 2 * words))?;

    // Validate operands, targets and calls.
    for (pc, instr) in f.code.iter().enumerate() {
        let e = effect(&cx, pc, instr, &AllMem);
        for &(r, _) in &e.uses {
            if usize::from(r) >= nregs {
                return Err(format!("register {r} out of range at {pc}"));
            }
        }
        for &(r, _) in &e.defs {
            if usize::from(r) >= nregs {
                return Err(format!("register {r} out of range at {pc}"));
            }
        }
        for s in successors(f, pc) {
            if s >= n {
                return Err(format!("control leaves the function at {pc}"));
            }
        }
        match *instr {
            Instr::Call { func, args, .. } => {
                let Some(callee) = module.functions.get(usize::from(func)) else {
                    return Err(format!("invalid call at {pc}"));
                };
                if usize::from(args) + callee.params.len() > nregs {
                    return Err(format!("argument window out of range at {pc}"));
                }
            }
            Instr::CallHost { import, .. } if module.imports.get(usize::from(import)).is_none() => {
                return Err(format!("invalid host import at {pc}"));
            }
            Instr::GetGlobal { idx, .. } | Instr::SetGlobal { idx, .. }
                if usize::from(idx) >= module.globals.len() =>
            {
                return Err(format!("invalid global at {pc}"));
            }
            Instr::GetComp { comp, .. } | Instr::SetComp { comp, .. } if comp > 3 => {
                return Err(format!("invalid component at {pc}"));
            }
            _ => {}
        }
    }

    // Blocks.
    let mut leader = vec![false; n];
    leader[0] = true;
    let mut entries = vec![0usize];
    for (pc, instr) in f.code.iter().enumerate() {
        let succ = successors(f, pc);
        if ends_block(instr) {
            if pc + 1 < n {
                leader[pc + 1] = true;
            }
            for &s in &succ {
                leader[s] = true;
                if s <= pc && !matches!(instr, Instr::Switch { .. }) {
                    entries.push(s);
                }
            }
        }
    }
    entries.sort_unstable();
    entries.dedup();
    let mut blocks: Vec<Block> = Vec::new();
    let mut block_of = vec![0usize; n];
    for pc in 0..n {
        if leader[pc] {
            blocks.push(Block {
                start: pc,
                end: pc + 1,
                succs: Vec::new(),
                preds: Vec::new(),
            });
        } else if let Some(b) = blocks.last_mut() {
            b.end = pc + 1;
        }
        block_of[pc] = blocks.len() - 1;
    }
    for bi in 0..blocks.len() {
        let last = blocks[bi].end - 1;
        let succs: Vec<usize> = if ends_block(&f.code[last]) {
            successors(f, last)
                .into_iter()
                .map(|s| block_of[s])
                .collect()
        } else {
            successors(f, last)
                .into_iter()
                .map(|s| block_of[s])
                .collect()
        };
        let mut succs = succs;
        succs.sort_unstable();
        succs.dedup();
        for &s in &succs {
            blocks[s].preds.push(bi);
        }
        blocks[bi].succs = succs;
    }

    // Liveness (backward), with the uses and defs of the state-independent
    // view of each instruction.
    let effects: Vec<Effect> = f
        .code
        .iter()
        .enumerate()
        .map(|(pc, i)| effect(&cx, pc, i, &AllMem))
        .collect();
    let transfer_back = |live: &mut Bits, e: &Effect| {
        for &(r, _) in &e.defs {
            live.clear(usize::from(r));
        }
        if let Some(from) = e.clobber_from {
            for r in usize::from(from)..nregs {
                live.clear(r);
            }
        }
        for &(r, _) in &e.uses {
            live.set(usize::from(r));
        }
    };
    let nb = blocks.len();
    // A lower bound of the work to come, checked before any of it: one
    // liveness pass, the per-pc sets, and the forward pass over the
    // location states, which visits every block at least once (twice if
    // there is a loop), each visit joining `nregs` states per edge.
    let visits = if entries.len() > 1 { 2 } else { 1 };
    let forward_min: usize = blocks
        .iter()
        .map(|b| nregs * (2 + b.succs.len()) + (b.end - b.start) * EFFECT)
        .sum::<usize>()
        .saturating_mul(visits);
    work.require(forward_min.saturating_add(nb * words + n * words))?;
    let mut block_live_in = vec![Bits::new(nregs); blocks.len()];
    let mut changed = true;
    while changed {
        work.charge(nb * words + n)?;
        changed = false;
        for bi in (0..blocks.len()).rev() {
            let mut live = Bits::new(nregs);
            for &s in &blocks[bi].succs {
                live.union(&block_live_in[s]);
            }
            for pc in (blocks[bi].start..blocks[bi].end).rev() {
                transfer_back(&mut live, &effects[pc]);
            }
            if block_live_in[bi].union(&live) {
                changed = true;
            }
        }
    }
    let mut live_in = vec![Bits::new(0); n];
    for (bi, b) in blocks.iter().enumerate() {
        let _ = bi;
        let mut live = Bits::new(nregs);
        for &s in &b.succs {
            live.union(&block_live_in[s]);
        }
        for pc in (b.start..b.end).rev() {
            // A call's clobbered registers must be dead afterwards (the
            // callee's machine code does not leave its values there).
            if let (Instr::Call { args, dst, func }, Some(from)) =
                (&f.code[pc], effects[pc].clobber_from)
            {
                let keep = module
                    .functions
                    .get(usize::from(*func))
                    .is_some_and(|c| c.keep_receiver);
                for r in usize::from(from)..nregs {
                    if live.get(r) && r != usize::from(*dst) && !(keep && r == usize::from(*args)) {
                        return Err(format!("register {r} is read after the call at {pc}"));
                    }
                }
            }
            transfer_back(&mut live, &effects[pc]);
            live_in[pc] = live.clone();
        }
    }

    // Container reads in machine code: the classes they load.
    let spec = if inline {
        let reads = f.code.iter().filter(|i| is_container_read(i)).count();
        work.charge(reads * (f.locals.len() + LOOKAHEAD * EFFECT))?;
        speculate(module, f, &blocks, &block_of)
    } else {
        Vec::new()
    };
    let struct_fields = if inline {
        struct_counts(module, f)
    } else {
        Vec::new()
    };
    let cx = Ctx {
        module,
        f,
        inline,
        spec: &spec,
    };

    // Forward location classes.
    // The native-call entry: plain parameters in SSA (their slots may
    // still hold stale heap values of the caller), everything else in
    // memory (possibly holding stale heap values of the caller).
    let mut start = vec![Ab::Mem; nregs];
    for (i, ty) in f.params.iter().enumerate() {
        if let (Some(k), Some(slot)) = (Class::of(ty), start.get_mut(i)) {
            *slot = Ab::Reg(k);
        }
    }
    let mut is_entry = vec![false; nb];
    for &e in &entries {
        is_entry[block_of[e]] = true;
    }
    let mut entry = forward(&cx, &blocks, &live_in, &start, &is_entry, &[], &[], work)?;
    // Second pass: at loop headers, the dead registers that the loop
    // writes, and only as plain values, are made `Plain`: the edges into
    // the loop from outside (and its entry stub) check that they hold no
    // heap value, and leave machine code before the header if one does
    // (the interpreter then drops it when it overwrites the register,
    // exactly when it would have: dropping it any earlier could change a
    // later copy on write, which is metered). So the loop body needs no
    // drop check when it writes them. The plans do not depend on that
    // distinction, so they stay as computed.
    // Each loop: its header block and the last pc branching back to it.
    let mut loop_end: Vec<Option<usize>> = vec![None; nb];
    for pc in 0..n {
        for t in successors(f, pc) {
            if t <= pc {
                let e = &mut loop_end[block_of[t]];
                *e = Some(e.map_or(pc, |x| x.max(pc)));
            }
        }
    }
    let mut prefer: Vec<Vec<bool>> = Vec::new();
    let mut picks: Vec<Option<(Vec<bool>, Vec<bool>)>> = vec![None; nb];
    let may_drop = early_drops(&cx, &blocks, &entry, nregs, callees, work)?;
    let mut drop_ok: Vec<Bits> = vec![Bits::new(0); nb];
    // Only dead registers: a live one (a heap parameter read later) still
    // holds the value the code uses; `early_drops` speaks of values
    // nothing reads before their overwrite or release.
    let mut entry_drops = Bits::new(nregs);
    if let (Some(may), Some(live)) = (may_drop.first(), live_in.first()) {
        for r in 0..nregs {
            if may.get(r) && !live.get(r) {
                entry_drops.set(r);
            }
        }
    }
    // Where this function's own code may leave a heap value in a dead
    // register: the states if no entry stub entered and the caller left
    // no heap value in the frame (stale values of the caller still reach
    // the checks, but at most until the first overwrite in each call).
    let local = if loop_end.iter().any(Option::is_some) {
        let mut st = start.clone();
        for (r, a) in st.iter_mut().enumerate() {
            if *a == Ab::Mem && r >= f.params.len() {
                *a = Ab::Plain;
            }
        }
        forward(
            &cx,
            &blocks,
            &live_in,
            &st,
            &vec![false; nb],
            &[],
            &[],
            work,
        )?
    } else {
        Vec::new()
    };
    for h in 0..nb {
        let Some(last) = loop_end[h] else { continue };
        {
            let range = blocks[h].start..blocks[block_of[last]].end;
            work.charge((block_of[last] + 1 - h) * nregs + range.len() * EFFECT + nregs)?;
            if prefer.is_empty() {
                prefer = vec![Vec::new(); nb];
            }
            // 0: not written, 1: written as plain values only, 2: also
            // written by helpers or calls.
            let mut how = vec![0u8; nregs];
            for bi in h..=block_of[last] {
                let mut state = entry[bi].clone();
                for slot in &mut state {
                    if *slot == Ab::Unset {
                        *slot = Ab::Mem;
                    }
                }
                let range = blocks[bi].start..blocks[bi].end;
                for (q, instr) in f.code[range.clone()].iter().enumerate() {
                    let q = range.start + q;
                    let e = effect(&cx, q, instr, &AbState(&mut state));
                    apply(&mut state, &e);
                    if let Some(from) = e.clobber_from {
                        // A call that leaves no heap value behind
                        // (`heap_free_calls`) writes plain values or
                        // nothing (its receiver, kept, is a definition).
                        let plain = match *instr {
                            Instr::Call { func, .. } => callees
                                .heap_free
                                .get(usize::from(func))
                                .copied()
                                .unwrap_or(false),
                            _ => false,
                        };
                        for x in &mut how[usize::from(from)..] {
                            *x = if plain { (*x).max(1) } else { 2 };
                        }
                    }
                    for &(r, d) in &e.defs {
                        let x = &mut how[usize::from(r)];
                        *x = match (d, *x) {
                            (Def::Plain(_) | Def::Clean, 0 | 1) => 1,
                            _ => 2,
                        };
                    }
                }
            }
            let pick: Vec<bool> = how.iter().map(|&x| x == 1).collect();
            let lb = block_of[last];
            // The candidates an edge from outside the loop may bring a
            // heap value of this function into: its state at the end of
            // the predecessor in `local` (without preferences, which only
            // add plain registers). The others still check, for stale
            // values of the caller (soft exits, rare).
            let mut bad = vec![false; nregs];
            for bi in h..=lb {
                for &p in &blocks[bi].preds {
                    if p >= h && p <= lb {
                        continue;
                    }
                    work.charge(nregs + (blocks[p].end - blocks[p].start) * EFFECT)?;
                    let mut state = local[p].clone();
                    if state.iter().all(|a| *a == Ab::Unset) {
                        continue;
                    }
                    for slot in &mut state {
                        if *slot == Ab::Unset {
                            *slot = Ab::Mem;
                        }
                    }
                    for (q, instr) in f.code[blocks[p].start..blocks[p].end].iter().enumerate() {
                        let e = effect(&cx, blocks[p].start + q, instr, &AbState(&mut state));
                        apply(&mut state, &e);
                    }
                    for (r, x) in bad.iter_mut().enumerate() {
                        *x |= state[r] == Ab::Mem;
                    }
                }
            }
            picks[h] = Some((pick, bad));
        }
    }
    // The loops compiled in two copies, chosen in the states without
    // preferences (the plans do not depend on them).
    let mut loop_plans = plan_loops(&cx, &blocks, &block_of, &entries, &entry, &loop_end, work)?;
    // Preferences: at the header and wherever the edges from outside
    // enter (the test of a `while` loop), a register the loop writes,
    // only as plain values, dead there. An edge that brings a heap value
    // into one drops it if that cannot be told apart from the
    // interpreter's later drop (`drop_ok`), else enters the plain copy of
    // a versioned loop; a loop without one prefers only what an edge from
    // outside cannot bring a heap value into, or it may drop.
    for (h, p) in picks.into_iter().enumerate() {
        let Some((mut pick, bad)) = p else { continue };
        let plan = loop_plans.iter().find(|lp| lp.header == h);
        let lb = loop_end[h].map_or(h, |l| block_of[l]);
        let e = loop_entry(&blocks, h, lb).filter(|&e| e != h);
        if plan.is_none() {
            for (r, x) in pick.iter_mut().enumerate() {
                *x &= !bad[r] || (may_drop[h].get(r) && e.is_none_or(|e| may_drop[e].get(r)));
            }
        }
        for t in std::iter::once(h).chain(e) {
            let mut d = Bits::new(nregs);
            for r in 0..nregs {
                if pick[r] && bad[r] && may_drop[t].get(r) {
                    d.set(r);
                }
            }
            drop_ok[t] = d;
        }
        if let Some(e) = e {
            prefer[e] = pick.clone();
        }
        prefer[h] = pick;
    }
    let mut entry_plain = Vec::new();
    if !prefer.is_empty() {
        // The plain copy of a versioned loop runs in these states: its
        // edges out of the loop bring them along.
        let mut alt: Vec<Option<(Vec<Ab>, usize, usize)>> = vec![None; nb];
        for lp in &loop_plans {
            for bi in lp.header..=lp.last {
                if blocks[bi]
                    .succs
                    .iter()
                    .all(|&t| t >= lp.header && t <= lp.last)
                {
                    continue;
                }
                work.charge(nregs + (blocks[bi].end - blocks[bi].start) * EFFECT)?;
                let mut state = entry[bi].clone();
                for slot in &mut state {
                    if *slot == Ab::Unset {
                        *slot = Ab::Mem;
                    }
                }
                for (q, instr) in f.code[blocks[bi].start..blocks[bi].end].iter().enumerate() {
                    let e = effect(&cx, blocks[bi].start + q, instr, &AbState(&mut state));
                    apply(&mut state, &e);
                }
                alt[bi] = Some((state, lp.header, lp.last));
            }
        }
        let pass2 = forward(
            &cx, &blocks, &live_in, &start, &is_entry, &prefer, &alt, work,
        )?;
        entry_plain = std::mem::replace(&mut entry, pass2);
        // Both copies of a versioned loop cache the same registers
        // (preferences only choose between `Plain` and `Mem`), checked.
        loop_plans.retain(|lp| {
            (lp.header..=lp.last).all(|bi| {
                entry[bi]
                    .iter()
                    .zip(&entry_plain[bi])
                    .all(|(a, b)| match (a, b) {
                        (Ab::Reg(x), Ab::Reg(y)) => x == y,
                        (Ab::Reg(_), _) | (_, Ab::Reg(_)) => false,
                        _ => true,
                    })
            })
        });
    }

    // The entry stubs load every register cached at their entry point:
    // refuse here if that alone would exceed the IR budget of a compile.
    work.charge(entries.len() * nregs)?;
    let stub_loads: usize = entries
        .iter()
        .map(|&e| {
            entry[block_of[e]]
                .iter()
                .filter(|a| matches!(a, Ab::Reg(_)))
                .count()
        })
        .sum();
    if stub_loads * STUB_IR_PER_REG > super::translate::MAX_IR {
        return Err(format!("entry stubs too large ({stub_loads} registers)"));
    }

    // Fuel segments.
    let mut seg_start = vec![false; n];
    for (pc, instr) in f.code.iter().enumerate() {
        if leader[pc] {
            seg_start[pc] = true;
        }
        if ends_segment(instr, inline) && pc + 1 < n {
            seg_start[pc + 1] = true;
        }
    }
    let mut charged_after = vec![0u32; n];
    let mut run = 0u32;
    for pc in (0..n).rev() {
        run += 1;
        charged_after[pc] = run;
        if seg_start[pc] {
            run = 0;
        }
    }
    // Inline stores and `push`: only their slow path (a helper that may
    // charge allocation work) can spend more fuel than the segment
    // charged, so that path checks the coverage of what follows
    // (`fuel_after`) and the next segment need not be a check point.
    let mut quiet = vec![false; n];
    work.charge(nb * nregs + n * EFFECT)?;
    for (bi, block) in blocks.iter().enumerate() {
        let mut state = entry[bi].clone();
        for slot in &mut state {
            if *slot == Ab::Unset {
                *slot = Ab::Mem;
            }
        }
        for pc in block.start..block.end {
            let instr = &f.code[pc];
            let e = effect(&cx, pc, instr, &AbState(&mut state));
            apply(&mut state, &e);
            quiet[pc] = (e.plan == Plan::Inline
                && matches!(
                    instr,
                    Instr::SetIndex { .. }
                        | Instr::SetIndexField { .. }
                        | Instr::SetGlobalIndexField { .. }
                        | Instr::SetField { .. }
                ))
                // `push`: ahead-of-time code appends in place without
                // spending fuel; only its helper may.
                || matches!(instr, Instr::ArrayPush { .. });
        }
    }
    let (fuel_check, fuel_after) = fuel_checks(
        f,
        &seg_start,
        &charged_after,
        &entries,
        inline,
        &quiet,
        callees,
    );

    // Profile: the instructions inside loops (the ranges spanned by
    // backward branches), with their plans in the final register states.
    // Nesting depth: the number of distinct loops (backward branch
    // targets) whose range contains the pc.
    let mut loops: Vec<(usize, usize)> = Vec::new();
    for pc in 0..n {
        for t in successors(f, pc) {
            if t <= pc {
                match loops.iter_mut().find(|l| l.0 == t) {
                    Some(l) => l.1 = l.1.max(pc),
                    None => loops.push((t, pc)),
                }
            }
        }
    }
    work.charge(loops.len() * n + nb * nregs + n * EFFECT)?;
    let mut depth = vec![0u32; n];
    for &(a, b) in &loops {
        depth[a..=b].iter_mut().for_each(|d| *d += 1);
    }
    let any_loop = !loops.is_empty();
    let mut profile = Profile::default();
    for (bi, block) in blocks.iter().enumerate() {
        let mut state = entry[bi].clone();
        for slot in &mut state {
            if *slot == Ab::Unset {
                *slot = Ab::Mem;
            }
        }
        for pc in block.start..block.end {
            let instr = &f.code[pc];
            let e = effect(&cx, pc, instr, &AbState(&mut state));
            apply(&mut state, &e);
            if let Instr::Call { func, .. } = instr
                && !profile.calls.contains(func)
            {
                profile.calls.push(*func);
            }
            if any_loop && depth[pc] == 0 {
                continue;
            }
            let save = saving(e.plan, instr);
            let weight = NEST_WEIGHT.pow(depth[pc].clamp(1, MAX_NEST) - 1);
            if let Instr::Call { func, .. } = instr {
                match profile.call_weights.iter_mut().find(|c| c.0 == *func) {
                    Some(c) => c.1 += weight,
                    None => profile.call_weights.push((*func, weight)),
                }
            }
            match save {
                Saving::Neutral => {}
                Saving::Native | Saving::Inline | Saving::Call => profile.native += 1,
                Saving::Lean | Saving::Step | Saving::Nested => {
                    profile.helper += 1;
                }
            }
            profile.gain += save as i64 * weight;
        }
    }

    Ok(Analysis {
        inline,
        spec,
        nregs,
        blocks,
        block_of,
        live_in,
        entry,
        entry_plain,
        drop_ok,
        entry_drops,
        loops: loop_plans,
        entries,
        seg_start,
        charged_after,
        fuel_check,
        fuel_after,
        struct_fields,
        profile,
    })
}

/// The forward fixed point of the location classes at block entries,
/// from `start` at pc 0. Dead registers at entry points are `Mem` (the
/// entry stub may find anything there), unless `prefer[b][r]` (if given)
/// makes dead register `r` `Plain` at the entry of block `b`: the edges
/// into it, entry stubs included, check that it holds no heap value
/// (`Tr::require_clean`). `alt[b]`, for a block `b` of a loop
/// `h..=last` compiled in two copies, is its state at the end in the
/// plain copy: its edges out of the loop bring that state too.
#[allow(clippy::too_many_arguments)]
fn forward<C>(
    cx: &Ctx<'_, C>,
    blocks: &[Block],
    live_in: &[Bits],
    start: &[Ab],
    is_entry: &[bool],
    prefer: &[Vec<bool>],
    alt: &[Option<(Vec<Ab>, usize, usize)>],
    budget: &mut Work,
) -> Result<Vec<Vec<Ab>>, String> {
    let f = cx.f;
    let nb = blocks.len();
    let nregs = start.len();
    let preferred =
        |b: usize, r: usize| prefer.get(b).and_then(|p| p.get(r)).copied() == Some(true);
    let mut entry: Vec<Vec<Ab>> = vec![vec![Ab::Unset; nregs]; nb];
    {
        let live0 = &live_in[0];
        for (r, slot) in entry[0].iter_mut().enumerate() {
            *slot = join(Ab::Unset, start[r], live0.get(r));
        }
    }
    let mut work: Vec<usize> = vec![0];
    let mut queued = vec![false; nb];
    queued[0] = true;
    let mut iterations = 0usize;
    while let Some(bi) = work.pop() {
        queued[bi] = false;
        let block = &blocks[bi];
        budget.charge(nregs * (2 + block.succs.len()) + (block.end - block.start) * EFFECT)?;
        iterations += 1;
        if iterations > 200_000 {
            return Err("analysis did not converge".to_string());
        }
        let mut state = entry[bi].clone();
        if state.iter().all(|a| *a == Ab::Unset) && nregs > 0 {
            continue;
        }
        for slot in &mut state {
            if *slot == Ab::Unset {
                *slot = Ab::Mem;
            }
        }
        for (pc, instr) in f.code.iter().enumerate().take(block.end).skip(block.start) {
            let e = effect(cx, pc, instr, &AbState(&mut state));
            apply(&mut state, &e);
        }
        for &s in &blocks[bi].succs {
            let live = &live_in[blocks[s].start];
            let mut changed_s = false;
            let other = alt
                .get(bi)
                .and_then(Option::as_ref)
                .filter(|(_, h, last)| s < *h || s > *last);
            for r in 0..nregs {
                let mut j = join(entry[s][r], state[r], live.get(r));
                if let Some((st, _, _)) = other {
                    j = join(j, st[r], live.get(r));
                }
                if !live.get(r) {
                    if preferred(s, r) {
                        j = Ab::Plain;
                    } else if is_entry[s] {
                        // Entry points are also reached from memory (the
                        // stub reloads plain live registers): dead
                        // registers there may hold anything.
                        j = Ab::Mem;
                    }
                }
                if j != entry[s][r] {
                    entry[s][r] = j;
                    changed_s = true;
                }
            }
            if changed_s && !queued[s] {
                queued[s] = true;
                work.push(s);
            }
        }
    }
    for bi in 0..nb {
        if is_entry[bi] {
            let live = &live_in[blocks[bi].start];
            for (r, slot) in entry[bi].iter_mut().enumerate().take(nregs) {
                if !live.get(r) && *slot != Ab::Unset {
                    *slot = if preferred(bi, r) { Ab::Plain } else { Ab::Mem };
                }
            }
        }
    }
    Ok(entry)
}

/// Longest run of instructions one fuel check covers (see
/// [`fuel_checks`]).
const MAX_COVER: u32 = 256;

/// Where the fuel segments are checked, and for how much.
///
/// Every segment is charged when it starts, but only some starts check
/// that the budget covers the charge: the *check points*, where the
/// remaining fuel is not known to cover it. Those are pc 0, the entry
/// points (loop headers, entered with whatever fuel the interpreter has),
/// the targets of backward branches, and the segment starts after an
/// instruction that may change the fuel by more than its own charge
/// (calls, helpers: [`ends_segment`]). A call whose callee's spending is
/// bounded ([`straight_costs`]) is not such an instruction: it counts as
/// that many more charges in the run through it, so the check before it
/// covers the callee and what follows, and the segment after it only
/// subtracts. A check point checks for the
/// longest run of charges from it to the next check point along any path
/// (`fuel_check[pc]`, 0 elsewhere); the starts in between only subtract.
/// Every cycle of the control-flow graph contains a backward branch, so
/// those runs are finite. A run longer than [`MAX_COVER`] gets a check
/// point in the middle, so that a check never asks for much more than the
/// next few hundred instructions need: when the budget does not cover a
/// check, the code leaves before the check point with the fuel unchanged
/// and the interpreter runs on (and faults at exactly the instruction it
/// would have).
pub(super) fn fuel_checks(
    f: &Function,
    seg_start: &[bool],
    charged_after: &[u32],
    entries: &[usize],
    inline: bool,
    quiet: &[bool],
    callees: &Callees,
) -> (Vec<u32>, Vec<u32>) {
    let n = f.code.len();
    let mut check = vec![false; n];
    if n > 0 {
        check[0] = true;
    }
    for &e in entries {
        if let Some(c) = check.get_mut(e) {
            *c = true;
        }
    }
    for (pc, instr) in f.code.iter().enumerate() {
        for s in successors(f, pc) {
            if s >= n {
                continue;
            }
            if s <= pc
                || (ends_segment(instr, inline)
                    && !quiet.get(pc).copied().unwrap_or(false)
                    && callees.cost_of(instr).is_none())
            {
                check[s] = true;
            }
        }
    }
    // The pc after each segment's last instruction: its successors.
    let mut need = vec![0u32; n];
    for pc in (0..n).rev() {
        if !seg_start[pc] {
            continue;
        }
        let len = charged_after[pc];
        let last = pc + len as usize - 1;
        // A bounded callee at the segment's end spends at most this much.
        let callee = f
            .code
            .get(last)
            .and_then(|i| callees.cost_of(i))
            .unwrap_or(0);
        let mut more = 0u32;
        for s in successors(f, last) {
            if s < n && s > pc && !check[s] {
                more = more.max(need[s]);
            }
        }
        need[pc] = len.saturating_add(callee).saturating_add(more);
        if !check[pc] && need[pc] > MAX_COVER {
            check[pc] = true;
        }
    }
    let after = (0..n)
        .map(|pc| match quiet.get(pc) {
            Some(true) if pc + 1 < n && seg_start[pc + 1] && !check[pc + 1] => need[pc + 1],
            _ => 0,
        })
        .collect();
    let at = need
        .iter()
        .zip(&check)
        .map(|(&k, &c)| if c { k.max(1) } else { 0 })
        .collect();
    (at, after)
}

/// What one instruction, as translated under its plan, may invalidate
/// among the guard facts (see "Guard facts" in `docs/spark/jit.md`).
/// Besides these, every definition of a register ends the facts keyed on
/// it (the translator's generations; the loop planner's defined set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Kills {
    /// Every fact: arrays (pointer, kind, borrow state, length), structs,
    /// fields, and "no write-back sequence is open". Anything that runs
    /// a helper other than the ones below, a callee or host code.
    pub all: bool,
    /// The struct and field facts about array elements (a field store's
    /// helper may replace an element by its copy).
    pub elements: bool,
}

impl Kills {
    fn union(self, o: Kills) -> Kills {
        Kills {
            all: self.all || o.all,
            elements: self.elements || o.elements,
        }
    }
}

/// The one description of what each instruction may invalidate, for
/// every plan (`covered`: a [`Plan::Inline`] whole-element store of a
/// plain value whose array guards, kind and borrow state, a fact proves,
/// so it has no slow path: only its index can fail, which is a fault,
/// raised by the interpreter after an exit). The
/// translator applies it after every instruction on top of its own
/// structural kills (`Tr::call_helper` ends every fact), and the loop
/// planner ([`plan_loops`]) uses it to decide which facts a loop keeps.
///
/// * Plain machine code changes no container. The float remainder and
///   the two-argument math builtins call pure functions
///   (`Tr::call_pure`). `SetGlobal` of a plain value may drop what the
///   global held: everything ends (it never appears in a loop with
///   hoisted facts).
/// * Inline reads, `len()` and enum tags leave machine code when a
///   guard fails: nothing ends.
/// * An inline field store's slow path (`set_index_field`, the `SetField`
///   step) writes one field of one struct, possibly copying it: element
///   facts end; array facts stay (see `Tr::facts_after_store_helper`).
/// * An inline whole-element store's slow path (`set_index`) may change
///   the array's storage kind: everything ends, unless the store has no
///   slow path (`covered`).
/// * `for x in array` inline drops the loop variable's old value through
///   a helper and switches blocks: everything ends.
/// * Copies, steps, lean helpers and calls: everything ends.
pub(super) fn fact_kills(instr: &Instr, plan: Plan, covered: bool) -> Kills {
    use Instr as I;
    let all = Kills {
        all: true,
        elements: true,
    };
    let none = Kills::default();
    match plan {
        Plan::Native => match instr {
            I::SetGlobal { .. } => all,
            _ => none,
        },
        Plan::Inline => match instr {
            I::ForEach { .. } => all,
            I::SetIndex { .. } if covered => none,
            I::SetIndex { .. } => all,
            I::SetIndexField { .. } | I::SetGlobalIndexField { .. } | I::SetField { .. } => Kills {
                all: false,
                elements: true,
            },
            _ => none,
        },
        Plan::Copy | Plan::Step | Plan::Call => all,
    }
}

/// Where a hoisted array is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HoistSrc {
    /// A register the loop never defines.
    Reg(usize),
    /// A global.
    Global(u16),
}

/// The storage an array's accesses in a loop expect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HoistKind {
    /// Unboxed elements of this class.
    Plain(Class),
    /// `Value` elements (structs).
    Values,
}

/// An array whose guards a loop's pre-header checks once (see
/// [`LoopPlan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HoistArr {
    pub src: HoistSrc,
    pub kind: HoistKind,
    /// Written in the loop: checked not borrowed at all.
    pub write: bool,
    /// Indexed by the loop's counter: the pre-header also checks that
    /// every value the counter takes is in bounds.
    pub ranged: bool,
}

/// A counted loop (`for i in a..b`, with or without `step`): its counter
/// register `counter` (the end in `counter + 1`, the step in
/// `counter + 2`) is defined in the loop only by the `ForLoop` at its
/// end, and the end and step not at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Counted {
    pub counter: usize,
    pub step: bool,
}

/// A loop compiled in two copies behind a pre-header (see "Loop
/// versions" in `docs/spark/jit.md`): an innermost loop whose body is
/// the blocks `header..=last` (entered only through `header`), with the
/// array guards and the write-back check its body keeps true (nothing in
/// it kills them, by [`fact_kills`]) hoisted.
#[derive(Clone, Debug)]
pub(super) struct LoopPlan {
    pub header: usize,
    /// The block the edges from outside enter: the header, or for a loop
    /// with its test at the bottom (`while`), the test's block (the
    /// header is then reached from outside only by entry stubs, which go
    /// to the plain copy).
    pub entry: usize,
    pub last: usize,
    pub arrays: Vec<HoistArr>,
    pub counted: Option<Counted>,
    /// No write-back sequence can open in the loop and it has inline
    /// stores: the pre-header checks that none is open, and the stores
    /// skip their check.
    pub no_critical: bool,
}

/// Bytecode instructions of one loop that may be compiled twice.
const MAX_VERSIONED_LOOP: usize = 400;
/// Bytecode instructions per function that may be compiled twice.
const MAX_VERSIONED: usize = 1200;

/// Per block, the registers whose heap value machine code may drop at the
/// block's entry, although the interpreter would drop it later, when it
/// overwrites the register (see "Dropping dead values early" in
/// `docs/spark/jit.md`): those that every path from there overwrites, or
/// releases by returning from a frame that clears its registers, through
/// instructions that cannot change the heap (no store, copy, call or
/// helper step: [`fact_kills`] says they kill no fact; calls only of
/// quiet functions, [`Callees::quiet`]). Nothing on such a
/// path can tell the two drops apart: only a copy on write reads a
/// reference count, the allocation budget never gives bytes back, and a
/// drop runs no user code. A path that faults (or ends otherwise) leaves
/// the value to whoever overwrites the slot later, so it allows nothing.
/// The greatest fixed point, backwards, in the states `entry`.
fn early_drops<C>(
    cx: &Ctx<'_, C>,
    blocks: &[Block],
    entry: &[Vec<Ab>],
    nregs: usize,
    callees: &Callees,
    work: &mut Work,
) -> Result<Vec<Bits>, String> {
    let f = cx.f;
    let nb = blocks.len();
    // Per block: each instruction's registers it defines, or `None` if
    // it may change the heap.
    let mut steps: Vec<Vec<Option<Vec<usize>>>> = Vec::with_capacity(nb);
    for (bi, b) in blocks.iter().enumerate() {
        work.charge(nregs + (b.end - b.start) * EFFECT)?;
        let mut state = entry[bi].clone();
        for slot in &mut state {
            if *slot == Ab::Unset {
                *slot = Ab::Mem;
            }
        }
        let mut v = Vec::with_capacity(b.end - b.start);
        for (q, instr) in f.code[b.start..b.end].iter().enumerate() {
            let e = effect(cx, b.start + q, instr, &AbState(&mut state));
            apply(&mut state, &e);
            let k = fact_kills(instr, e.plan, false);
            // A quiet call (`Callees::quiet`) changes the heap no more
            // than plain code: the registers it clobbers keep what is
            // known about them from later on.
            let quiet = match *instr {
                Instr::Call { func, .. } => callees
                    .quiet
                    .get(usize::from(func))
                    .copied()
                    .unwrap_or(false),
                _ => false,
            };
            v.push(
                (quiet || (!k.all && !k.elements && e.clobber_from.is_none()))
                    .then(|| e.defs.iter().map(|&(r, _)| usize::from(r)).collect()),
            );
        }
        steps.push(v);
    }
    let mut ok = vec![
        {
            let mut b = Bits::new(nregs);
            b.fill(true);
            b
        };
        nb
    ];
    let mut changed = true;
    let mut rounds = 0usize;
    while changed {
        changed = false;
        rounds += 1;
        if rounds > 1000 {
            return Err("analysis did not converge".to_string());
        }
        for bi in (0..nb).rev() {
            let b = &blocks[bi];
            work.charge(nregs / 8 * (b.succs.len() + 1) + (b.end - b.start) * 2)?;
            let mut cur = Bits::new(nregs);
            if b.succs.is_empty() {
                let returns = matches!(
                    f.code.get(b.end.wrapping_sub(1)),
                    Some(Instr::Return { .. } | Instr::ReturnUnit)
                );
                cur.fill(returns && f.clear_on_return);
                if f.keep_receiver {
                    cur.clear(0);
                }
            } else {
                cur.fill(true);
                for &s in &b.succs {
                    cur.intersect(&ok[s]);
                }
            }
            for step in steps[bi].iter().rev() {
                match step {
                    None => cur.fill(false),
                    Some(defs) => {
                        for &r in defs {
                            cur.set(r);
                        }
                    }
                }
            }
            if ok[bi] != cur {
                ok[bi] = cur;
                changed = true;
            }
        }
    }
    Ok(ok)
}

/// Whether the loop with header block `h` and last block `lb` can be
/// versioned, and if so, the block the edges from outside enter (see
/// [`LoopPlan::entry`]): a loop of at most [`MAX_VERSIONED_LOOP`]
/// instructions with no other loop header inside, entered from outside
/// either only at its header, or only at one other block (its header then
/// has no predecessor outside) that leads only to the header or out of
/// the loop. The edges from outside run an extra copy of that one block
/// (the test of a `while` loop), whose edges into the loop go to the
/// pre-header: a test of several blocks (`while a and b`) would leave
/// its second block without a copy for them.
fn versionable(blocks: &[Block], entries: &[usize], h: usize, lb: usize) -> Option<usize> {
    let (lo, hi) = (blocks[h].start, blocks[lb].end);
    if hi - lo > MAX_VERSIONED_LOOP || entries.iter().any(|&e| e > lo && e < hi) {
        return None;
    }
    loop_entry(blocks, h, lb)
        .filter(|&e| e == h || blocks[e].succs.iter().all(|&s| s <= h || s > lb))
}

/// The block that the edges from outside enter the loop with header
/// block `h` and last block `lb` through: the header, or one other block
/// if the header has no predecessor outside (a `while` loop, entered at
/// its test). `None` if there are several.
fn loop_entry(blocks: &[Block], h: usize, lb: usize) -> Option<usize> {
    let outside = |bi: usize| blocks[bi].preds.iter().any(|&p| p < h || p > lb);
    let mut inner = (h + 1..=lb).filter(|&bi| outside(bi));
    match (inner.next(), inner.next()) {
        (None, _) => Some(h),
        (Some(e), None) if !outside(h) => Some(e),
        _ => None,
    }
}

/// Chooses the loops to compile in two copies and what their pre-headers
/// check (see [`LoopPlan`]), in the block states `entry` without
/// loop-header preferences.
#[allow(clippy::too_many_lines)]
fn plan_loops<C>(
    cx: &Ctx<'_, C>,
    blocks: &[Block],
    block_of: &[usize],
    entries: &[usize],
    entry: &[Vec<Ab>],
    loop_end: &[Option<usize>],
    work: &mut Work,
) -> Result<Vec<LoopPlan>, String> {
    use Instr as I;
    let f = cx.f;
    let nregs = entry.first().map_or(0, Vec::len);
    let mut out = Vec::new();
    let mut budget = MAX_VERSIONED;
    for (h, end) in loop_end.iter().enumerate() {
        let Some(last_pc) = *end else { continue };
        let lb = block_of[last_pc];
        let (lo, hi) = (blocks[h].start, blocks[lb].end);
        let len = hi - lo;
        if len > budget {
            continue;
        }
        let Some(eb) = versionable(blocks, entries, h, lb) else {
            continue;
        };
        work.charge((lb + 1 - h) * nregs + len * EFFECT)?;
        // The effects as the hoisted copy plans them.
        let mut defined = Bits::new(nregs);
        let mut effects = Vec::with_capacity(len);
        for bi in h..=lb {
            let mut state = entry[bi].clone();
            for slot in &mut state {
                if *slot == Ab::Unset {
                    *slot = Ab::Mem;
                }
            }
            let start = blocks[bi].start;
            for (pc, ins) in f.code[start..blocks[bi].end].iter().enumerate() {
                let pc = start + pc;
                let e = effect(cx, pc, ins, &AbState(&mut state));
                apply(&mut state, &e);
                if pc != last_pc {
                    for &(r, _) in &e.defs {
                        defined.set(usize::from(r));
                    }
                    if let Some(from) = e.clobber_from {
                        for r in usize::from(from)..nregs {
                            defined.set(r);
                        }
                    }
                }
                effects.push((pc, e));
            }
        }
        // A counted loop: `ForPrep` just before the header, `ForLoop` at
        // the end, the counter's registers not defined in between.
        let counted = match (lo.checked_sub(1).map(|p| f.code[p]), f.code[last_pc]) {
            (
                Some(I::ForPrep { counter: a, target }),
                I::ForLoop {
                    counter: b,
                    target: back,
                },
            ) if a == b && back as usize == lo && target as usize >= hi => Some(Counted {
                counter: usize::from(a),
                step: false,
            }),
            (
                Some(I::ForPrepStep { counter: a, target }),
                I::ForLoopStep {
                    counter: b,
                    target: back,
                },
            ) if a == b && back as usize == lo && target as usize >= hi => Some(Counted {
                counter: usize::from(a),
                step: true,
            }),
            _ => None,
        }
        .filter(|c| {
            let regs = if c.step { 3 } else { 2 };
            c.counter + regs <= nregs && (0..regs).all(|i| !defined.get(c.counter + i))
        });
        // The last instruction's definitions count too for the arrays (a
        // counted loop's is its counter, never an array).
        if let Some((_, e)) = effects.last() {
            for &(r, _) in &e.defs {
                defined.set(usize::from(r));
            }
            if let Some(from) = e.clobber_from {
                for r in usize::from(from)..nregs {
                    defined.set(r);
                }
            }
        }
        // The arrays the inline accesses use.
        let mut arrays: Vec<HoistArr> = Vec::new();
        let mut conflict: Vec<HoistSrc> = Vec::new();
        let mut stores = false;
        // Inline whole-element stores of a plain value, by pc and array.
        let mut plain_stores: Vec<(usize, HoistSrc)> = Vec::new();
        for &(pc, ref e) in &effects {
            if e.plan != Plan::Inline {
                continue;
            }
            let plain_def = |r: Reg| {
                e.defs.iter().find_map(|&(x, d)| match d {
                    Def::Plain(k) if x == r => Some(k),
                    _ => None,
                })
            };
            let plain_use = |r: Reg| {
                e.uses.iter().find_map(|&(x, u)| match u {
                    Use::Plain(k) if x == r => Some(k),
                    _ => None,
                })
            };
            let access = match f.code[pc] {
                I::GetIndex { dst, arr, idx } => plain_def(dst).map(|k| {
                    (
                        HoistSrc::Reg(usize::from(arr)),
                        HoistKind::Plain(k),
                        false,
                        idx,
                    )
                }),
                I::GetIndexField { arr, idx, .. } => Some((
                    HoistSrc::Reg(usize::from(arr)),
                    HoistKind::Values,
                    false,
                    idx,
                )),
                I::GetGlobalIndex { dst, glob, idx } => plain_def(dst)
                    .map(|k| (HoistSrc::Global(glob), HoistKind::Plain(k), false, idx)),
                I::GetGlobalIndexField { glob, idx, .. } => {
                    Some((HoistSrc::Global(glob), HoistKind::Values, false, idx))
                }
                I::SetIndex { arr, idx, src } => {
                    stores = true;
                    plain_use(src).map(|k| {
                        (
                            HoistSrc::Reg(usize::from(arr)),
                            HoistKind::Plain(k),
                            true,
                            idx,
                        )
                    })
                }
                I::SetIndexField { arr, idx, .. } => {
                    stores = true;
                    Some((
                        HoistSrc::Reg(usize::from(arr)),
                        HoistKind::Values,
                        true,
                        idx,
                    ))
                }
                I::SetGlobalIndexField { glob, idx, .. } => {
                    stores = true;
                    Some((HoistSrc::Global(glob), HoistKind::Values, true, idx))
                }
                _ => None,
            };
            let Some((src, kind, write, idx)) = access else {
                continue;
            };
            if let I::SetIndex { .. } = f.code[pc] {
                plain_stores.push((pc, src));
            }
            if let HoistSrc::Reg(r) = src
                && (r >= nregs || defined.get(r))
            {
                continue;
            }
            if let HoistSrc::Global(g) = src
                && usize::from(g) >= cx.module.globals.len()
            {
                continue;
            }
            let ranged = counted.is_some_and(|c| c.counter == usize::from(idx));
            match arrays.iter_mut().find(|a| a.src == src) {
                Some(a) if a.kind == kind => {
                    a.write |= write;
                    a.ranged |= ranged;
                }
                Some(_) => conflict.push(src),
                None => arrays.push(HoistArr {
                    src,
                    kind,
                    write,
                    ranged,
                }),
            }
        }
        arrays.retain(|a| !conflict.contains(&a.src));
        // What the body kills, with the stores the hoisted facts cover: a
        // plain whole-element store into a hoisted array has no slow path
        // (only its index can fail, and that is a fault: an exit).
        let mut kills = Kills::default();
        for &(pc, ref e) in &effects {
            let covered = plain_stores
                .iter()
                .any(|&(p, src)| p == pc && arrays.iter().any(|a| a.src == src));
            kills = kills.union(fact_kills(&f.code[pc], e.plan, covered));
        }
        if kills.all {
            arrays.clear();
        }
        let no_critical = !kills.all && stores;
        if arrays.is_empty() && !no_critical {
            continue;
        }
        budget -= len;
        out.push(LoopPlan {
            header: h,
            entry: eb,
            last: lb,
            arrays,
            counted,
            no_critical,
        });
    }
    Ok(out)
}
