//! Register-based, type-specialized bytecode and the compiled [`Module`].
//!
//! Every instruction is a fixed-size (8 byte) `Copy` value. Register operands
//! are 16-bit indices relative to the current call frame's base in the VM's
//! contiguous register stack. Because the compiler knows all types
//! statically, arithmetic is emitted as type-specialized instructions
//! (`AddFloat`, `MulVec3Float`, `MulQuatVec3`, ...) and the interpreter never
//! inspects a value's type to decide what to do.

use crate::builtins::Builtin;
use crate::diagnostic::Diagnostic;
use crate::host::{GenericHostFn, HookId, HostFn, ScriptCall, ScriptHostFn};
use crate::modules::Dependency;
use crate::span::Span;
use crate::types::{EnumType, StructType, Type};
use crate::value::Value;
use std::collections::{BTreeSet, HashMap};
use std::fmt::{self, Write as _};
use std::rc::Rc;

/// A frame-relative register index.
pub(crate) type Reg = u16;

/// A bytecode instruction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Instr {
    Move {
        dst: Reg,
        src: Reg,
    },
    LoadInt {
        dst: Reg,
        value: i32,
    },
    LoadBool {
        dst: Reg,
        value: bool,
    },
    LoadConst {
        dst: Reg,
        idx: u16,
    },
    LoadSelf {
        dst: Reg,
    },
    GetGlobal {
        dst: Reg,
        idx: u16,
    },
    SetGlobal {
        idx: u16,
        src: Reg,
    },

    IntToFloat {
        dst: Reg,
        src: Reg,
    },
    Not {
        dst: Reg,
        src: Reg,
    },
    NegInt {
        dst: Reg,
        src: Reg,
    },
    NegFloat {
        dst: Reg,
        src: Reg,
    },
    NegVec2 {
        dst: Reg,
        src: Reg,
    },
    NegVec3 {
        dst: Reg,
        src: Reg,
    },

    AddInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    SubInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    DivInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    RemInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    BitAnd {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    BitOr {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    BitXor {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// `a << b`; a runtime error unless `0 <= b <= 63`.
    Shl {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// `a >> b` (arithmetic); a runtime error unless `0 <= b <= 63`.
    Shr {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    AddFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    SubFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    DivFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    RemFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },

    LtInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    LeInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    EqInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    NeInt {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    LtFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    LeFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    EqFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    NeFloat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// Equality for bool/str/vec2/vec3/quat/entity operands of equal type.
    Eq {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// Inequality for bool/str/vec2/vec3/quat/entity operands of equal type.
    Ne {
        dst: Reg,
        a: Reg,
        b: Reg,
    },

    AddVec2 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    SubVec2 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulVec2 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    DivVec2 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulVec2Float {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    DivVec2Float {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    AddVec3 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    SubVec3 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulVec3 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    DivVec3 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulVec3Float {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    DivVec3Float {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulQuat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    MulQuatVec3 {
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    Concat {
        dst: Reg,
        a: Reg,
        b: Reg,
    },

    /// `dst = a + imm` (int, wrapping). Also used for `a - k` with `imm = -k`.
    AddIntImm {
        dst: Reg,
        a: Reg,
        imm: i16,
    },
    /// `dst = a < imm` (int).
    LtIntImm {
        dst: Reg,
        a: Reg,
        imm: i16,
    },
    /// `dst = a <= imm` (int).
    LeIntImm {
        dst: Reg,
        a: Reg,
        imm: i16,
    },
    /// `dst = a > imm` (int).
    GtIntImm {
        dst: Reg,
        a: Reg,
        imm: i16,
    },
    /// `dst = a >= imm` (int).
    GeIntImm {
        dst: Reg,
        a: Reg,
        imm: i16,
    },
    /// `dst = a == imm` (int).
    EqIntImm {
        dst: Reg,
        a: Reg,
        imm: i16,
    },
    /// `dst = a != imm` (int).
    NeIntImm {
        dst: Reg,
        a: Reg,
        imm: i16,
    },
    /// `dst = a + fconsts[k]` (float).
    AddFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a - fconsts[k]` (float).
    SubFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a * fconsts[k]` (float).
    MulFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a / fconsts[k]` (float).
    DivFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a * iconsts[k]` (int, wrapping).
    MulIntK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a / iconsts[k]` (int, wrapping; the constant is never 0).
    DivIntK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a % iconsts[k]` (int, wrapping; the constant is never 0).
    RemIntK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a * fconsts[k]` (vec2 times float).
    MulVec2FloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a / fconsts[k]` (vec2 by float).
    DivVec2FloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a * fconsts[k]` (vec3 times float).
    MulVec3FloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a / fconsts[k]` (vec3 by float).
    DivVec3FloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a < fconsts[k]` (float).
    LtFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a <= fconsts[k]` (float).
    LeFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a > fconsts[k]` (float).
    GtFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },
    /// `dst = a >= fconsts[k]` (float).
    GeFloatK {
        dst: Reg,
        a: Reg,
        k: u16,
    },

    /// `dst = src.<comp>` for vec2/vec3/quat.
    GetComp {
        dst: Reg,
        src: Reg,
        comp: u8,
    },
    /// `dst.<comp> = src` (float) for a vec2/vec3/quat held in `dst`.
    SetComp {
        dst: Reg,
        comp: u8,
        src: Reg,
    },

    NewArray {
        dst: Reg,
        start: Reg,
        count: u16,
    },
    GetIndex {
        dst: Reg,
        arr: Reg,
        idx: Reg,
    },
    SetIndex {
        arr: Reg,
        idx: Reg,
        src: Reg,
    },
    /// `dst = arr[idx].fields[field]` without copying the element.
    GetIndexField {
        dst: Reg,
        arr: Reg,
        idx: Reg,
        field: u8,
    },
    /// `arr[idx].fields[field] = src`, in place: the element (a struct) is
    /// cloned first only if it is shared (copy on write).
    SetIndexField {
        arr: Reg,
        idx: Reg,
        field: u8,
        src: Reg,
    },
    /// `arr[idx].fields[field] = unit`: detaches a field value before an
    /// in-place update of it (like `ClearIndex` for whole elements).
    ClearIndexField {
        arr: Reg,
        idx: Reg,
        field: u8,
    },
    // The same accesses on an array held in a global (`bodies[i].x` where
    // `bodies` is a global), reading the array from global `glob` directly
    // instead of first copying its reference into a register.
    /// `dst = globals[glob][idx]`.
    GetGlobalIndex {
        dst: Reg,
        glob: u16,
        idx: Reg,
    },
    /// `dst = globals[glob][idx].fields[field]`.
    GetGlobalIndexField {
        dst: Reg,
        glob: u16,
        idx: Reg,
        field: u8,
    },
    /// `globals[glob][idx].fields[field] = src` (see `SetIndexField`).
    SetGlobalIndexField {
        glob: u16,
        idx: Reg,
        field: u8,
        src: Reg,
    },
    /// `globals[glob][idx].fields[field] = unit` (see `ClearIndexField`).
    ClearGlobalIndexField {
        glob: u16,
        idx: Reg,
        field: u8,
    },

    Jump {
        target: u32,
    },
    JumpIfFalse {
        cond: Reg,
        target: u32,
    },
    JumpIfTrue {
        cond: Reg,
        target: u32,
    },

    // Fused compare-and-branch instructions for the conditions of `if`,
    // `while` and integer `match`: `JumpUnless<Op>` jumps to `target` unless
    // `a <op> b` holds, `JumpIf<Op>` jumps if it holds. They replace a
    // comparison into a temporary `bool` followed by `JumpIfFalse`/
    // `JumpIfTrue`. The target is 16 bits; functions too long for that are
    // compiled without them (see `codegen`). Integer conditions are negated
    // exactly (`not (a < b)` is `b <= a`), so integers only need the
    // `JumpUnless` forms; float comparisons are false for NaN, so the
    // polarity cannot be flipped by changing the operator and floats have
    // both forms (`==`/`!=` excepted: they are exact negations).
    /// Jumps unless `a < b` (ints).
    JumpUnlessLtInt {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a <= b` (ints).
    JumpUnlessLeInt {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a == b` (ints).
    JumpUnlessEqInt {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a != b` (ints).
    JumpUnlessNeInt {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a < imm`.
    JumpUnlessLtIntImm {
        a: Reg,
        imm: i16,
        target: u16,
    },
    /// Jumps unless `a <= imm`.
    JumpUnlessLeIntImm {
        a: Reg,
        imm: i16,
        target: u16,
    },
    /// Jumps unless `a > imm`.
    JumpUnlessGtIntImm {
        a: Reg,
        imm: i16,
        target: u16,
    },
    /// Jumps unless `a >= imm`.
    JumpUnlessGeIntImm {
        a: Reg,
        imm: i16,
        target: u16,
    },
    /// Jumps unless `a == imm`.
    JumpUnlessEqIntImm {
        a: Reg,
        imm: i16,
        target: u16,
    },
    /// Jumps unless `a != imm`.
    JumpUnlessNeIntImm {
        a: Reg,
        imm: i16,
        target: u16,
    },
    /// Jumps unless `a < b` (floats).
    JumpUnlessLtFloat {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a <= b` (floats).
    JumpUnlessLeFloat {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a == b` (floats).
    JumpUnlessEqFloat {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a != b` (floats).
    JumpUnlessNeFloat {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps unless `a < fconsts[k]`.
    JumpUnlessLtFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Jumps unless `a <= fconsts[k]`.
    JumpUnlessLeFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Jumps unless `a > fconsts[k]`.
    JumpUnlessGtFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Jumps unless `a >= fconsts[k]`.
    JumpUnlessGeFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Jumps if `a < b` (floats).
    JumpIfLtFloat {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps if `a <= b` (floats).
    JumpIfLeFloat {
        a: Reg,
        b: Reg,
        target: u16,
    },
    /// Jumps if `a < fconsts[k]`.
    JumpIfLtFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Jumps if `a <= fconsts[k]`.
    JumpIfLeFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Jumps if `a > fconsts[k]`.
    JumpIfGtFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Jumps if `a >= fconsts[k]`.
    JumpIfGeFloatK {
        a: Reg,
        k: u16,
        target: u16,
    },
    /// Integer `for` loop entry: jump to `target` unless
    /// `r[counter] < r[counter + 1]`.
    ForPrep {
        counter: Reg,
        target: u32,
    },
    /// Integer `for` loop back-edge: `r[counter] += 1`, then jump to
    /// `target` if `r[counter] < r[counter + 1]`.
    ForLoop {
        counter: Reg,
        target: u32,
    },
    /// Array `for` loop step. `r[base]` = array, `r[base+1]` = index,
    /// `r[base+2]` = element. Loads the next element or jumps to `target`.
    ForEach {
        base: Reg,
        target: u32,
    },

    /// Calls script function `func` with arguments in `args..`; the callee's
    /// frame starts at `args`.
    Call {
        func: u16,
        args: Reg,
        dst: Reg,
    },
    /// Calls host import `import` with arguments in `args..`.
    CallHost {
        import: u16,
        args: Reg,
        dst: Reg,
    },
    /// Calls a builtin with arguments in `args..`.
    CallBuiltin {
        builtin: Builtin,
        args: Reg,
        dst: Reg,
    },
    /// Calls a one-argument builtin with its argument read from `src` in
    /// place, so no argument window is filled (`len`, `math.sqrt`, ...).
    CallBuiltin1 {
        builtin: Builtin,
        dst: Reg,
        src: Reg,
    },
    /// Calls a builtin of two plain-data arguments (see
    /// `Builtin::plain_arity`) read from `a` and `b` in place.
    CallBuiltin2 {
        builtin: Builtin,
        dst: Reg,
        a: Reg,
        b: Reg,
    },
    /// `arr.push(src)` as a statement: appends `src` to the array in `arr`
    /// (moved out when `take`, because `src` is a temporary; copied
    /// otherwise). Same limits and charges as the `push` builtin, without an
    /// argument window or a result register.
    ArrayPush {
        arr: Reg,
        src: Reg,
        take: bool,
    },
    /// Prints `count` values starting at `args`.
    Print {
        args: Reg,
        count: u16,
    },

    Return {
        src: Reg,
    },
    ReturnUnit,

    /// `dst = mem::take(src)` — moves a value out of a register (used to
    /// give a `mut fn` receiver a unique reference).
    Take {
        dst: Reg,
        src: Reg,
    },
    /// `globals[idx] = unit` (drops the global's reference before an
    /// in-place update of a value loaded from it).
    ClearGlobal {
        idx: u16,
    },
    /// `arr[idx] = unit`, same purpose as `ClearGlobal`.
    ClearIndex {
        arr: Reg,
        idx: Reg,
    },

    /// Builds a struct of type `ty` (module struct table) from the
    /// registers `start..start + field count`.
    NewStruct {
        dst: Reg,
        start: Reg,
        ty: u16,
    },
    /// `dst = src.fields[field]` (struct field or enum payload value).
    GetField {
        dst: Reg,
        src: Reg,
        field: u16,
    },
    /// `dst.fields[field] = src` for a struct held in `dst` (copy on write:
    /// clones the struct only if it is shared).
    SetField {
        dst: Reg,
        field: u16,
        src: Reg,
    },
    /// `dst.fields[field] = unit` (drops the struct's reference to a field
    /// value before an in-place update of it).
    ClearField {
        dst: Reg,
        field: u16,
    },
    /// Builds enum variant `ctor` (module constructor table) from the
    /// registers `start..start + payload count`.
    NewVariant {
        dst: Reg,
        start: Reg,
        ctor: u16,
    },
    /// `dst = src.tag` (int) for an enum value.
    GetTag {
        dst: Reg,
        src: Reg,
    },
    /// Jumps to `jump_tables[table][r[src]]` (an int tag).
    Switch {
        src: Reg,
        table: u16,
    },

    /// Builds a map from `count` key/value register pairs at `start`.
    NewMap {
        dst: Reg,
        start: Reg,
        count: u16,
    },
    /// `dst = map[key]`; faults if the key is missing.
    GetMap {
        dst: Reg,
        map: Reg,
        key: Reg,
    },
    /// `dst = map.has(key)` (a `bool`).
    MapHas {
        dst: Reg,
        map: Reg,
        key: Reg,
    },
    /// `dst = map.get(key, default)`; the default is in `r[key + 1]`.
    MapGetOr {
        dst: Reg,
        map: Reg,
        key: Reg,
    },
    /// `dst = map.remove(key)` (a `bool`: whether the key was there).
    MapRemove {
        dst: Reg,
        map: Reg,
        key: Reg,
    },
    /// `map[key] = src` (inserts or replaces).
    SetMap {
        map: Reg,
        key: Reg,
        src: Reg,
    },
    /// `map[key] = unit` if the key exists (same purpose as
    /// `ClearGlobal`).
    ClearMapValue {
        map: Reg,
        key: Reg,
    },
    /// Map `for` loop step. `r[base]` = map, `r[base+1]` = cursor (the last
    /// key, or `unit` before the first step), `r[base+2]` = key,
    /// `r[base+3]` = value. Loads the next entry in key order or jumps to
    /// `target`.
    ForMap {
        base: Reg,
        target: u32,
    },
    /// Stepped integer `for` loop entry: `r[counter]`, end, step. Faults if
    /// the step is zero; jumps to `target` if the range is empty.
    ForPrepStep {
        counter: Reg,
        target: u32,
    },
    /// Stepped integer `for` loop back-edge.
    ForLoopStep {
        counter: Reg,
        target: u32,
    },
    /// Concatenates `count` strings at `start` (format strings).
    ConcatN {
        dst: Reg,
        start: Reg,
        count: u16,
    },
    /// Queues a message: `r[args]` = target entity, `r[args+1]` = value.
    Send {
        args: Reg,
    },
    /// Queues a broadcast message: `r[src]` = value.
    Broadcast {
        src: Reg,
    },
    /// Faults unless `r[a]` and `r[b]` are the same struct/enum object: the
    /// container of a `mut fn` receiver must not change during the call.
    CheckSame {
        a: Reg,
        b: Reg,
    },
    /// Suspends the running coroutine (see `docs/spark/spec.md`,
    /// "Coroutines"): `kind` is a [`WaitKind`] code, `src` its operand
    /// (seconds, frames, or the entity of a signal) and `sig` the index of
    /// the awaited signal in [`Module::wait_signals`] (signals only).
    /// Execution continues at the next instruction when the host resumes
    /// the coroutine.
    Wait {
        kind: u8,
        src: Reg,
        sig: u16,
    },
    /// Starts function `func` as a coroutine with the arguments in
    /// `args..` (copied); `dst` receives its handle. It first runs in the
    /// instance's next coroutine pass.
    StartCo {
        func: u16,
        args: Reg,
        dst: Reg,
    },
    /// A coroutine handle operation ([`CoOp`] code `op`) on `r[src]`;
    /// `running` writes a `bool` to `dst`.
    CoOp {
        op: u8,
        dst: Reg,
        src: Reg,
    },
}

/// What a [`Instr::Wait`] waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum WaitKind {
    /// `wait(seconds)`: scaled game time.
    Seconds = 0,
    /// `wait_realtime(seconds)`: unscaled time.
    Realtime = 1,
    /// `wait_frames(n)` (and each frame of `wait_until`).
    Frames = 2,
    /// `wait_signal(sig)`.
    Signal = 3,
}

impl WaitKind {
    /// The kind with code `k`.
    pub(crate) fn from_code(k: u8) -> Option<Self> {
        Some(match k {
            0 => Self::Seconds,
            1 => Self::Realtime,
            2 => Self::Frames,
            3 => Self::Signal,
            _ => return None,
        })
    }
}

/// Operations of [`Instr::CoOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum CoOp {
    /// `h.running()`.
    Running = 0,
    /// `h.stop()`.
    Stop = 1,
    /// `stop_coroutines()` (operand unused).
    StopAll = 2,
}

impl CoOp {
    /// The operation with code `k`.
    pub(crate) fn from_code(k: u8) -> Option<Self> {
        Some(match k {
            0 => Self::Running,
            1 => Self::Stop,
            2 => Self::StopAll,
            _ => return None,
        })
    }
}

impl Instr {
    /// The 16-bit jump target of a fused compare-and-branch instruction.
    pub(crate) fn short_target_mut(&mut self) -> Option<&mut u16> {
        match self {
            Instr::JumpUnlessLtInt { target, .. }
            | Instr::JumpUnlessLeInt { target, .. }
            | Instr::JumpUnlessEqInt { target, .. }
            | Instr::JumpUnlessNeInt { target, .. }
            | Instr::JumpUnlessLtIntImm { target, .. }
            | Instr::JumpUnlessLeIntImm { target, .. }
            | Instr::JumpUnlessGtIntImm { target, .. }
            | Instr::JumpUnlessGeIntImm { target, .. }
            | Instr::JumpUnlessEqIntImm { target, .. }
            | Instr::JumpUnlessNeIntImm { target, .. }
            | Instr::JumpUnlessLtFloat { target, .. }
            | Instr::JumpUnlessLeFloat { target, .. }
            | Instr::JumpUnlessEqFloat { target, .. }
            | Instr::JumpUnlessNeFloat { target, .. }
            | Instr::JumpUnlessLtFloatK { target, .. }
            | Instr::JumpUnlessLeFloatK { target, .. }
            | Instr::JumpUnlessGtFloatK { target, .. }
            | Instr::JumpUnlessGeFloatK { target, .. }
            | Instr::JumpIfLtFloat { target, .. }
            | Instr::JumpIfLeFloat { target, .. }
            | Instr::JumpIfLtFloatK { target, .. }
            | Instr::JumpIfLeFloatK { target, .. }
            | Instr::JumpIfGtFloatK { target, .. }
            | Instr::JumpIfGeFloatK { target, .. } => Some(target),
            _ => None,
        }
    }
}

/// A compiled function.
#[derive(Clone, Debug)]
pub(crate) struct Function {
    pub(crate) name: Rc<str>,
    /// Path of the source file the function was compiled from (imported
    /// functions keep their own file for error locations).
    pub(crate) path: Rc<str>,
    pub(crate) params: Vec<Type>,
    pub(crate) ret: Type,
    /// Number of registers the frame needs.
    pub(crate) num_regs: u32,
    pub(crate) code: Vec<Instr>,
    /// Source span of each instruction (parallel to `code`).
    pub(crate) spans: Vec<Span>,
    pub(crate) consts: Vec<Value>,
    /// Float constants used directly as instruction operands (`AddFloatK`...).
    pub(crate) fconsts: Vec<f64>,
    /// Int constants used directly as instruction operands (`MulIntK`...).
    pub(crate) iconsts: Vec<i64>,
    /// Whether the frame may hold reference-counted values and must be
    /// cleared on return (so memory is released deterministically).
    pub(crate) clear_on_return: bool,
    /// `mut fn` method: register 0 is not cleared on return, so the caller
    /// can write the (modified) receiver back.
    pub(crate) keep_receiver: bool,
    /// The function can suspend: it waits (`wait`, `wait_frames`, ...) or
    /// calls a function that does. It only runs inside a coroutine, always
    /// in the interpreter (the native-code tiers refuse it; what it calls
    /// is compiled as usual).
    pub(crate) suspends: bool,
    /// Jump tables of `Switch` instructions (absolute pcs, indexed by tag).
    pub(crate) jump_tables: Vec<Box<[u32]>>,
    /// Debug information: where each named local lives and when it is in
    /// scope (parameters and `this` included), for the debugger.
    pub(crate) locals: Vec<LocalDebug>,
}

/// Debug record of a named local variable of a [`Function`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LocalDebug {
    pub(crate) name: Rc<str>,
    /// Declared or inferred type (`None` if the checker could not tell).
    pub(crate) ty: Option<Type>,
    /// Frame-relative register holding the value.
    pub(crate) reg: Reg,
    /// First pc at which the local holds its value.
    pub(crate) start: u32,
    /// First pc after its scope ended.
    pub(crate) end: u32,
}

/// Where an exported value lives: a global, and for fields of exported
/// structs the path of field indices inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExportSlot {
    pub(crate) global: u32,
    pub(crate) path: Box<[u16]>,
}

/// The script's message handler.
#[derive(Clone, Debug)]
pub(crate) struct MessageHandler {
    pub(crate) func: u32,
    pub(crate) ty: Type,
    pub(crate) with_sender: bool,
}

/// A host function imported by a module.
pub(crate) struct HostImport<C> {
    pub(crate) name: Rc<str>,
    pub(crate) argc: usize,
    pub(crate) ret: Type,
    pub(crate) func: ImportFn<C>,
}

/// The implementation of a [`HostImport`].
pub(crate) enum ImportFn<C> {
    /// A function with a static signature.
    Plain(HostFn<C>),
    /// A generic function and the type this import instantiates it at.
    Generic(GenericHostFn<C>, Type),
    /// A script-handle operation, answered by the host's script handler.
    Script(ScriptHostFn<C>, Box<crate::check::ScriptImportKey>),
}

impl<C> HostImport<C> {
    /// Calls the host function.
    #[inline]
    pub(crate) fn call(&self, ctx: &mut C, args: &[Value]) -> Result<Value, String> {
        self.call_at(ctx, args, &[], None)
    }

    /// Calls the host function; a script-handle operation receives `site`,
    /// the stack of the calling code (see [`ScriptCall::site`]).
    #[inline]
    pub(crate) fn call_at(
        &self,
        ctx: &mut C,
        args: &[Value],
        site: &[crate::vm::TraceFrame],
        debugger: Option<&crate::Debugger>,
    ) -> Result<Value, String> {
        match &self.func {
            ImportFn::Plain(f) => f(ctx, args),
            ImportFn::Generic(f, ty) => f(ctx, args, ty),
            ImportFn::Script(f, op) => f(
                ctx,
                &ScriptCall {
                    script: &op.script,
                    op: &op.op,
                    params: &op.params,
                    ret: &op.ret,
                    site,
                    debugger,
                },
                args,
            ),
        }
    }

    /// Is this a call of a `pub fn` through a script handle (which may
    /// pause in the debugger, see [`ScriptCall::debugger`])?
    pub(crate) fn is_handle_call(&self) -> bool {
        matches!(&self.func, ImportFn::Script(_, k) if matches!(k.op, crate::host::ScriptOp::Call(_)))
    }

    /// Is this a signal emission (whose host call gets the emitting
    /// stack)?
    pub(crate) fn is_emit(&self) -> bool {
        matches!(&self.func, ImportFn::Script(_, k) if matches!(k.op, crate::host::ScriptOp::Emit(_)))
    }

    /// Is this a script-handle operation? Its errors are the host's whole
    /// message (they describe the script and entity themselves).
    pub(crate) fn is_script(&self) -> bool {
        matches!(self.func, ImportFn::Script(..))
    }
}

/// How a global variable is initialized.
#[derive(Clone, Debug)]
pub(crate) enum GlobalInit {
    /// The type's default value.
    Default,
    /// A compile-time constant.
    Const(Value),
    /// Run initializer function with this index.
    Func(u32),
}

/// Metadata about a script global (per-instance) variable.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobalInfo {
    /// Variable name.
    pub name: String,
    /// Declared or inferred type.
    pub ty: Type,
    /// `var` (true) or `let` (false).
    pub mutable: bool,
    /// Declared with `export`.
    pub exported: bool,
}

/// A `test "name" { ... }` block of a module compiled with tests (see
/// [`Module::tests`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestInfo {
    /// The name as written.
    pub name: String,
    /// The function to call (`Instance::call` with this name and no
    /// arguments): `test "name"`.
    pub function: String,
    /// 1-based line of the `test` keyword.
    pub line: u32,
    /// 1-based column of the `test` keyword.
    pub col: u32,
}

/// Metadata about an `export var`, for editors and serialization.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportInfo {
    /// Variable name.
    pub name: String,
    /// Variable type (always [exportable](Type::is_exportable)).
    pub ty: Type,
    /// The value of the (constant) initializer, or the type default.
    pub default: Value,
    /// The host asset or value type the variable was declared with
    /// (`export var enemy: prefab` gives `Some("prefab")`; see
    /// [`HostRegistry::asset_type`](crate::HostRegistry::asset_type)). The
    /// value of an asset type is a `str` path; editors offer files of that
    /// kind. A value type (`export var tint: color`, see
    /// [`HostRegistry::value_type`](crate::HostRegistry::value_type)) has
    /// the type it stands for; editors pick its widget by the name.
    pub asset: Option<String>,
}

/// A compiled script, ready to be instantiated any number of times.
///
/// A `Module` owns everything it needs to run (including clones of the host
/// function handles it imports), so it does not borrow the registry it was
/// compiled against. Share it between instances with `Rc<Module<C>>`.
pub struct Module<C> {
    pub(crate) path: Rc<str>,
    /// The file's `test` blocks (compiled only with
    /// `CompileOptions::tests`).
    pub(crate) tests: Vec<TestInfo>,
    pub(crate) functions: Vec<Function>,
    /// Indices of the script's own top-level functions (declaration order).
    pub(crate) root_functions: Vec<u32>,
    pub(crate) imports: Vec<HostImport<C>>,
    pub(crate) globals: Vec<GlobalInfo>,
    pub(crate) global_inits: Vec<GlobalInit>,
    pub(crate) exports: Vec<ExportInfo>,
    /// Location of each export (parallel to `exports`).
    pub(crate) export_slots: Vec<ExportSlot>,
    /// Struct types built by `NewStruct`.
    pub(crate) struct_types: Vec<Rc<StructType>>,
    /// Enum constructors used by `NewVariant`: type and tag.
    pub(crate) variant_ctors: Vec<(Rc<EnumType>, u32)>,
    /// The script's constants by name (sorted; uses are inlined), so watch
    /// expressions can read them.
    pub(crate) consts: Vec<(String, Value)>,
    /// The script's enum types by name (sorted), for watch expressions.
    pub(crate) enums: Vec<Rc<EnumType>>,
    /// The script's own non-generic struct types by name (sorted).
    pub(crate) structs: Vec<Rc<StructType>>,
    /// The message handlers, one per message type, in declaration order.
    pub(crate) message_handlers: Vec<MessageHandler>,
    pub(crate) dependencies: Vec<Dependency>,
    pub(crate) fn_map: HashMap<String, u32>,
    /// Script function implementing each registry hook (by hook id).
    pub(crate) hook_table: Vec<Option<u32>>,
    /// Name → id of every hook declared by the registry.
    pub(crate) hook_names: HashMap<String, u32>,
    pub(crate) warnings: Vec<Diagnostic>,
    /// The distinct files the functions were compiled from (the script and
    /// its imports): a debuggable call needs line checks only when one of
    /// them has breakpoints.
    pub(crate) source_paths: Box<[Rc<str>]>,
    /// Hotness counters and machine code of the native-code tier (released
    /// with the module).
    pub(crate) jit: crate::jit::JitState<C>,
    /// What other scripts see of this script.
    pub(crate) interface: crate::interface::ScriptInterface,
    /// Signals awaited by `wait_signal`: `(script path, signal name)`,
    /// indexed by [`Instr::Wait`]'s `sig`.
    pub(crate) wait_signals: Vec<(Rc<str>, Rc<str>)>,
    /// The module starts, stops or queries coroutines (it has
    /// `StartCo`/`CoOp`/`Wait` instructions): calls hand the instance's
    /// coroutine table to the VM only then.
    pub(crate) uses_coroutines: bool,
    /// String constants the script passes where a host function expects a
    /// name (see [`Module::named_literals`]).
    pub(crate) named_literals: Vec<crate::host::NamedLiteral>,
}

/// Counters of what the native-code tier did for one module
/// ([`Module::jit_stats`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitStats {
    /// Functions with machine code.
    pub compiled: usize,
    /// The compiled functions came from an ahead-of-time compiled library
    /// (`spark::aot`) rather than from the JIT.
    pub ahead_of_time: bool,
    /// Functions refused: not worth compiling, too large, or past the
    /// module's compile budget.
    pub refused: usize,
    /// Times a hot function was left interpreted until compiling it pays
    /// off (its estimated gain so far below the compile cost; see
    /// "Compile cost" in `docs/spark/jit.md`). A function counts at most
    /// twice: as an interpreted callee, and again once machine code calls
    /// it.
    pub deferred: usize,
    /// Functions the JIT's analysis accepted that then failed to translate
    /// (a JIT bug; they run interpreted).
    pub translation_failures: usize,
    /// Compiled functions abandoned after frequent side exits.
    pub abandoned: usize,
    /// Analysis work units spent, refused functions included.
    pub analysis_work: u64,
    /// IR instructions built, refused functions included.
    pub ir_instructions: usize,
    /// Bytes of machine code.
    pub code_bytes: usize,
    /// Code memory charged against the code budgets: every compiled
    /// function's code and host wrapper, each rounded up to whole pages.
    pub code_memory: usize,
    /// Native runs started by the interpreter.
    pub native_runs: u64,
    /// Native runs that ended in a side exit.
    pub side_exits: u64,
    /// Calls from machine code to functions without machine code, run by
    /// the interpreter without leaving machine code.
    pub interpreted_calls: u64,
    /// Side exits at a call because the callee had no machine code and
    /// could not be run from machine code (see `docs/spark/jit.md`).
    pub call_exits: u64,
    /// Guards the JIT left out of compiled code because a fact proved
    /// them earlier on the same path (array holder and storage kind,
    /// struct field count, uniqueness), counted at compile time.
    pub fact_hits: usize,
    /// Loops compiled with loop-invariant guards hoisted into a
    /// pre-header (compile time).
    pub hoisted_loops: usize,
    /// Loops compiled in two copies behind a pre-header, the hoisted one
    /// and the plain one (compile time).
    pub versioned_loops: usize,
    /// Guard facts that entered a block from its predecessors (the forward
    /// dataflow; compile time).
    pub facts_carried: usize,
    /// Loop entries that ran the hoisted (or drop-free) copy of a
    /// versioned loop.
    pub hoisted_entries: u64,
    /// Loop entries whose pre-header checks failed and that ran the plain
    /// copy.
    pub loop_fallbacks: u64,
    /// Map instructions (`get`, `has`, `remove`, insertion, `for k, v`)
    /// compiled to calls of their lean helpers, counted at compile time.
    pub map_helpers: usize,
    /// New structs, enum values and arrays, `push` and `pop` compiled to
    /// calls of their lean helpers, counted at compile time.
    pub alloc_helpers: usize,
    /// `Move`s of heap values compiled to calls of their lean helper
    /// (`jit_move`), counted at compile time.
    pub move_helpers: usize,
}

impl<C> Module<C> {
    /// Number of the module's functions that the native-code tier has
    /// compiled so far (always 0 without it). For tests and statistics.
    #[must_use]
    pub fn jit_compiled_functions(&self) -> usize {
        crate::jit::compiled_functions(self)
    }

    /// What the native-code tier has done for the module so far (all 0
    /// without it). For tests and statistics.
    #[must_use]
    pub fn jit_stats(&self) -> JitStats {
        crate::jit::stats(self)
    }

    /// Whether the native-code tier has compiled function `name` (and not
    /// abandoned it since). For tests and statistics.
    #[must_use]
    pub fn jit_is_compiled(&self, name: &str) -> bool {
        crate::jit::is_compiled(self, name)
    }

    /// Bytes of machine code and IR instructions the native-code tier has
    /// generated for the module so far (both 0 without it). Compilation is
    /// bounded per function and per module; for tests and statistics.
    #[must_use]
    pub fn jit_code_size(&self) -> (usize, usize) {
        crate::jit::code_size(self)
    }
}

impl<C> fmt::Debug for Module<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Module")
            .field("path", &self.path)
            .field("functions", &self.function_names().collect::<Vec<_>>())
            .field("globals", &self.globals)
            .field(
                "imports",
                &self.imports.iter().map(|i| &*i.name).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl<C> Module<C> {
    /// The path the module was compiled from (used in error messages).
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Exported variables in declaration order.
    #[must_use]
    pub fn exports(&self) -> &[ExportInfo] {
        &self.exports
    }

    /// The struct types the script declares (not imported ones, not
    /// generic ones), sorted by name: a host builds values of them from
    /// data files (see [`Value::new_struct`](crate::Value::new_struct)).
    #[must_use]
    pub fn structs(&self) -> &[Rc<StructType>] {
        &self.structs
    }

    /// All global variables in declaration order.
    #[must_use]
    pub fn globals(&self) -> &[GlobalInfo] {
        &self.globals
    }

    /// Compile warnings (e.g. unreachable code).
    #[must_use]
    pub fn warnings(&self) -> &[Diagnostic] {
        &self.warnings
    }

    /// The string constants the script's own functions pass where a host
    /// function expects a name (declared with
    /// [`HostRegistry::name_arg`](crate::HostRegistry::name_arg)), in source
    /// order: what a host checks against the project
    /// (`input.action_pressed("quiksave")` naming no action).
    #[must_use]
    pub fn named_literals(&self) -> &[crate::host::NamedLiteral] {
        &self.named_literals
    }

    /// The file's `test` blocks in source order (empty unless it was
    /// compiled with `CompileOptions::tests`).
    #[must_use]
    pub fn tests(&self) -> &[TestInfo] {
        &self.tests
    }

    /// Names of the script's own top-level functions in declaration order
    /// (imported functions and methods are not listed).
    pub fn function_names(&self) -> impl Iterator<Item = &str> {
        self.root_functions
            .iter()
            .filter_map(|&i| self.functions.get(i as usize))
            .map(|f| &*f.name)
    }

    /// Every string constant the module's code can produce (literals in its
    /// functions, its imports' functions and its global initializers, also
    /// inside constant arrays), sorted and deduplicated. Hosts use it to load
    /// the assets a script names before the script asks for them (a prefab
    /// spawned mid-game); strings built at run time are not listed.
    #[must_use]
    pub fn string_constants(&self) -> Vec<Rc<str>> {
        fn collect(v: &Value, out: &mut BTreeSet<Rc<str>>, depth: u32) {
            match v {
                Value::Str(s) => {
                    out.insert(Rc::clone(s));
                }
                // Constant arrays nest at most as deep as their literal; the
                // bound only guards against a host-built cycle.
                Value::Array(a) if depth < 16 => {
                    if let Ok(a) = a.try_borrow() {
                        for item in a.iter() {
                            collect(&item, out, depth + 1);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out = BTreeSet::new();
        let consts = self.functions.iter().flat_map(|f| &f.consts);
        let named = self.consts.iter().map(|(_, v)| v);
        let globals = self.global_inits.iter().filter_map(|g| match g {
            GlobalInit::Const(v) => Some(v),
            _ => None,
        });
        for v in consts.chain(named).chain(globals) {
            collect(v, &mut out, 0);
        }
        out.into_iter().collect()
    }

    /// Modules imported (directly or indirectly) by this script, sorted by
    /// path. Recompile the script when one of them changes.
    #[must_use]
    pub fn dependencies(&self) -> &[Dependency] {
        &self.dependencies
    }

    /// The type of message the script's first message handler accepts, if
    /// it defines one (see [`HostRegistry::enable_messages`](crate::HostRegistry::enable_messages)
    /// and [`Module::message_types`]).
    #[must_use]
    pub fn message_type(&self) -> Option<&Type> {
        self.message_handlers.first().map(|h| &h.ty)
    }

    /// What other scripts see of this script through its handle: public
    /// variables, `pub fn`s and signals (see [`crate::interface`]).
    #[must_use]
    pub fn interface(&self) -> &crate::interface::ScriptInterface {
        &self.interface
    }

    /// Is `name` a `pub fn` of the script?
    #[must_use]
    pub fn is_public_function(&self, name: &str) -> bool {
        self.interface.function(name).is_some()
    }

    /// The message types the script handles: one `on_message` handler per
    /// type, in declaration order.
    pub fn message_types(&self) -> impl Iterator<Item = &Type> {
        self.message_handlers.iter().map(|h| &h.ty)
    }

    /// The handler a message value is delivered to: the one declared for
    /// exactly its type, else (for an `int`) a `float` handler.
    pub(crate) fn message_handler_for(&self, value: &Value) -> Option<&MessageHandler> {
        self.message_handlers
            .iter()
            .find(|h| value.matches_type(&h.ty))
            .or_else(|| {
                matches!(value, Value::Int(_))
                    .then(|| self.message_handlers.iter().find(|h| h.ty == Type::Float))
                    .flatten()
            })
    }

    /// The lines of file `path` (the script or one of its imports) where a
    /// breakpoint can stop: lines with code in a function body. Lines
    /// without code (comments, blank lines, declarations, a function's
    /// closing brace) and global initializers never stop.
    #[must_use]
    pub fn breakable_lines(&self, path: &str) -> BTreeSet<u32> {
        let inits: BTreeSet<usize> = self
            .global_inits
            .iter()
            .filter_map(|g| match g {
                GlobalInit::Func(f) => Some(*f as usize),
                _ => None,
            })
            .collect();
        let mut lines = BTreeSet::new();
        for (i, f) in self.functions.iter().enumerate() {
            if &*f.path != path || inits.contains(&i) {
                continue;
            }
            let n = f.code.len();
            for (pc, (instr, span)) in f.code.iter().zip(&f.spans).enumerate() {
                // The implicit return at the end belongs to no statement
                // (the interpreter does not stop there either).
                if pc + 1 == n && matches!(instr, Instr::ReturnUnit) {
                    continue;
                }
                if span.line > 0 {
                    lines.insert(span.line);
                }
            }
        }
        lines
    }

    /// Does the script (or code it imports) start, stop or wait in
    /// coroutines? Instances of scripts that do not never have any, so
    /// hosts can skip them in coroutine passes.
    #[must_use]
    pub fn uses_coroutines(&self) -> bool {
        self.uses_coroutines
    }

    /// Does the script wait for signals (`wait_signal`)? Hosts only need
    /// to tell instances of such scripts about emitted signals
    /// ([`crate::Instance::signal_emitted`]).
    #[must_use]
    pub fn waits_for_signals(&self) -> bool {
        !self.wait_signals.is_empty()
    }

    /// Returns `true` if the script defines a function with this name.
    #[must_use]
    pub fn has_function(&self, name: &str) -> bool {
        self.fn_map.contains_key(name)
    }

    /// The parameter types of the top-level function `name`.
    #[must_use]
    pub fn function_params(&self, name: &str) -> Option<&[Type]> {
        let index = *self.fn_map.get(name)?;
        self.functions
            .get(index as usize)
            .map(|f| f.params.as_slice())
    }

    /// Returns `true` if the script implements the hook.
    #[must_use]
    pub fn has_hook_id(&self, hook: HookId) -> bool {
        self.hook_table
            .get(hook.index())
            .is_some_and(Option::is_some)
    }

    /// Returns `true` if the script implements the named hook.
    #[must_use]
    pub fn has_hook(&self, name: &str) -> bool {
        self.hook_names
            .get(name)
            .is_some_and(|&id| self.has_hook_id(HookId(id)))
    }

    /// Looks up the id of a hook declared by the registry the module was
    /// compiled against.
    #[must_use]
    pub fn hook_id(&self, name: &str) -> Option<HookId> {
        self.hook_names.get(name).map(|&id| HookId(id))
    }

    /// Total number of bytecode instructions (all functions).
    #[must_use]
    pub fn instruction_count(&self) -> usize {
        self.functions.iter().map(|f| f.code.len()).sum()
    }

    pub(crate) fn global_index(&self, name: &str) -> Option<usize> {
        self.globals.iter().position(|g| g.name == name)
    }

    /// Returns a human-readable listing of the bytecode, for debugging and
    /// tests.
    #[must_use]
    pub fn disassemble(&self) -> String {
        let mut out = String::new();
        for (i, func) in self.functions.iter().enumerate() {
            let params: Vec<String> = func.params.iter().map(ToString::to_string).collect();
            let _ = writeln!(
                out,
                "fn #{i} {}({}) -> {}  [regs: {}, consts: {}]",
                func.name,
                params.join(", "),
                func.ret,
                func.num_regs,
                func.consts.len()
            );
            for (k, c) in func.consts.iter().enumerate() {
                let _ = writeln!(out, "    const {k}: {c}");
            }
            for (k, c) in func.fconsts.iter().enumerate() {
                let _ = writeln!(out, "    fconst {k}: {c:?}");
            }
            for (k, c) in func.iconsts.iter().enumerate() {
                let _ = writeln!(out, "    iconst {k}: {c}");
            }
            for (pc, (instr, span)) in func.code.iter().zip(&func.spans).enumerate() {
                let text = match instr {
                    Instr::CallHost { import, args, dst } => format!(
                        "CallHost {{ import: {import} ({}), args: {args}, dst: {dst} }}",
                        self.imports.get(*import as usize).map_or("?", |i| &*i.name)
                    ),
                    Instr::Call { func, args, dst } => format!(
                        "Call {{ func: {func} ({}), args: {args}, dst: {dst} }}",
                        self.functions.get(*func as usize).map_or("?", |f| &*f.name)
                    ),
                    Instr::CallBuiltin { builtin, args, dst } => format!(
                        "CallBuiltin {{ builtin: {builtin:?} ({}), args: {args}, dst: {dst} }}",
                        builtin.name()
                    ),
                    Instr::CallBuiltin1 { builtin, dst, src } => format!(
                        "CallBuiltin1 {{ builtin: {builtin:?} ({}), dst: {dst}, src: {src} }}",
                        builtin.name()
                    ),
                    Instr::CallBuiltin2 { builtin, dst, a, b } => format!(
                        "CallBuiltin2 {{ builtin: {builtin:?} ({}), dst: {dst}, a: {a}, b: {b} }}",
                        builtin.name()
                    ),
                    other => format!("{other:?}"),
                };
                let _ = writeln!(out, "  {pc:04}  {text:<60} ; line {}", span.line);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_are_eight_bytes() {
        assert_eq!(size_of::<Instr>(), 8);
    }
}
