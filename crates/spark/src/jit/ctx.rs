//! The context block machine code works with, and the layout facts it
//! relies on.
//!
//! One [`JitCtx`] lives on the stack of the entry trampoline (`jit::enter`)
//! for the duration of a native run. Generated code receives a pointer to
//! it and reads or writes the fields at the start of the struct at fixed
//! offsets (`repr(C)`, offsets taken with `offset_of!`); the rest is only
//! used by the Rust helpers. The [`Value`] layout constants below are
//! checked against the real layout by `layout_matches` (and a unit test),
//! and the JIT refuses to start if they ever disagree.

use crate::meter::Meter;
use crate::rng::Rng;
use crate::value::Value;
use crate::vm::{Frame, Message, OutputBuffer};
use std::mem::offset_of;

/// The signature of a host-entry wrapper: `(ctx, frame base, fuel,
/// depth left, entry id) -> fuel left`, or a negative number after a side
/// exit (described by the `exit_*` fields).
pub(super) type HostEntry = unsafe extern "C" fn(*mut JitCtx, *mut Value, i64, i64, i64) -> i64;

/// `exit_kind`: deoptimized before the instruction at `exit_pc`.
pub(super) const EXIT_DEOPT: u32 = 0;
/// `exit_kind`: faulted (message in `fault`), `exit_pc` is past the
/// faulting instruction.
pub(super) const EXIT_FAULT: u32 = 1;

/// `exit_soft`: a native call hit the native stack floor, the call depth
/// or the register limit.
pub(super) const SOFT_LIMIT: u8 = 1;
/// `exit_soft`: the callee of a native call has no machine code (it may
/// simply not be hot yet).
pub(super) const SOFT_NO_CODE: u8 = 2;

/// State shared by machine code and helpers during one native run.
#[repr(C)]
pub(crate) struct JitCtx {
    // ---- read or written by machine code (fixed offsets) ----
    /// The instance's globals.
    pub(super) globals: *mut Value,
    /// The module's code table (internal entry address per function).
    pub(super) table: *const usize,
    /// Helper table of ahead-of-time compiled code (`aot::H` order; null
    /// for Cranelift code, which embeds helper addresses).
    pub(super) aot_helpers: *const usize,
    /// `self` entity of the running instance.
    pub(super) self_entity: u64,
    /// Side exit: bytecode pc (see `exit_kind`).
    pub(super) exit_pc: u32,
    /// Side exit: [`EXIT_DEOPT`] or [`EXIT_FAULT`].
    pub(super) exit_kind: u32,
    /// Side exit: frame base of the exiting function.
    pub(super) exit_base: *mut Value,
    /// Side exit: remaining budget, exact for the interpreter.
    pub(super) exit_fuel: i64,
    /// Side exit: function index.
    pub(super) exit_func: u32,
    /// Inside a write-back sequence (the interpreter's `critical`).
    pub(super) critical: u8,
    /// Side exit: why, if it says nothing about the function's code
    /// ([`SOFT_LIMIT`], [`SOFT_NO_CODE`]; 0 otherwise). Soft exits do not
    /// count towards abandoning the function.
    pub(super) exit_soft: u8,
    /// Always 0: the condition of the never-taken branch that keeps a
    /// cold block's parameters (see `translate::Tr::keep_params`).
    pub(super) zero: u8,
    /// A helper caught a panic (`panic` holds the payload): callers leave
    /// at once instead of becoming interpreter frames.
    pub(super) panicked: u8,
    /// Native calls deoptimize when the stack pointer is below this.
    pub(super) stack_floor: usize,
    /// Small results of helpers (branch decisions).
    pub(super) scratch: [u64; 4],
    /// Loop entries through a pre-header (see "Loop versions" in
    /// `docs/spark/jit.md`): `[0]` entered the hoisted copy, `[1]` fell
    /// back to the plain copy. Statistics only.
    pub(super) loop_counts: [u64; 2],
    /// Return value of the entered function (plain values are stored by
    /// the host-entry wrapper, others by the return helper).
    pub(super) ret: Value,
    // ---- Rust side only ----
    pub(super) regs_ptr: *mut Value,
    pub(super) regs_len: usize,
    /// The register stack itself, for nested interpreter runs
    /// (`helpers::jit_call_interp`). Its buffer starts at `regs_ptr`.
    pub(super) regs_vec: *mut Vec<Value>,
    /// The interpreter's call depth budget minus the native one: machine
    /// code counts a budget that may be smaller than the interpreter's
    /// (it also bounds the register window and the native stack, see
    /// `jit::enter`), and both drop by one per native call.
    pub(super) depth_bias: i64,
    /// The register stack's capacity covers everything a nested run can
    /// grow it to (`max_regs + vm::WINDOW`), so a nested run never moves
    /// it: only then may machine code call interpreted functions.
    pub(super) nest: bool,
    /// The last nested interpreter run was refused for a limit of that
    /// call (depth, native stack, registers) or an open write-back
    /// sequence, not because nesting is impossible in this run: the soft
    /// exit that follows does not count against the caller.
    pub(super) nest_limited: u8,
    /// The VM's register limit (`max_registers`).
    pub(super) max_regs: usize,
    /// The VM's call depth limit (`max_call_depth`).
    pub(super) call_depth_max: usize,
    /// The VM's JIT mode (for nested runs).
    pub(super) mode: crate::vm::JitMode,
    pub(super) globals_len: usize,
    /// `*const Module<C>`.
    pub(super) module: *const (),
    /// `*mut C`.
    pub(super) host: *mut (),
    pub(super) meter: *mut Meter,
    pub(super) rng: *mut Rng,
    pub(super) print_handler: *mut Option<Box<dyn FnMut(&str)>>,
    pub(super) output: *mut OutputBuffer,
    pub(super) outbox: *mut Vec<Message>,
    /// The running instance's coroutines (`StartCo`, `CoOp`).
    pub(super) co: *mut crate::coroutine::CoTable,
    /// Budget above what fits in the native `i64` fuel counter.
    pub(super) excess: u64,
    /// The interpreter's deferred write-back fault.
    pub(super) deferred: Option<String>,
    /// Fault message of an [`EXIT_FAULT`] exit.
    pub(super) fault: Option<String>,
    /// Interpreter frames of native callers, pushed while unwinding
    /// (innermost first).
    pub(super) unwind: Vec<Frame>,
    /// Interpreter frames of a nested run that faulted, outermost first:
    /// they go above the unwound native frames.
    pub(super) nested: Vec<Frame>,
    /// A panic caught in a helper, resumed once the interpreter's state is
    /// consistent again.
    pub(super) panic: Option<Box<dyn std::any::Any + Send>>,
}

impl std::fmt::Debug for JitCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitCtx")
            .field("exit_pc", &self.exit_pc)
            .field("exit_kind", &self.exit_kind)
            .finish_non_exhaustive()
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
const fn off(n: usize) -> i32 {
    n as i32
}

pub(super) const OFF_GLOBALS: i32 = off(offset_of!(JitCtx, globals));
pub(super) const OFF_TABLE: i32 = off(offset_of!(JitCtx, table));
pub(super) const OFF_AOT_HELPERS: i32 = off(offset_of!(JitCtx, aot_helpers));
pub(super) const OFF_SELF: i32 = off(offset_of!(JitCtx, self_entity));
pub(super) const OFF_EXIT_PC: i32 = off(offset_of!(JitCtx, exit_pc));
pub(super) const OFF_EXIT_KIND: i32 = off(offset_of!(JitCtx, exit_kind));
pub(super) const OFF_EXIT_BASE: i32 = off(offset_of!(JitCtx, exit_base));
pub(super) const OFF_EXIT_FUEL: i32 = off(offset_of!(JitCtx, exit_fuel));
pub(super) const OFF_EXIT_FUNC: i32 = off(offset_of!(JitCtx, exit_func));
pub(super) const OFF_CRITICAL: i32 = off(offset_of!(JitCtx, critical));
pub(super) const OFF_EXIT_SOFT: i32 = off(offset_of!(JitCtx, exit_soft));
pub(super) const OFF_ZERO: i32 = off(offset_of!(JitCtx, zero));
pub(super) const OFF_PANICKED: i32 = off(offset_of!(JitCtx, panicked));
pub(super) const OFF_STACK_FLOOR: i32 = off(offset_of!(JitCtx, stack_floor));
pub(super) const OFF_SCRATCH: i32 = off(offset_of!(JitCtx, scratch));
pub(super) const OFF_LOOP_COUNTS: i32 = off(offset_of!(JitCtx, loop_counts));
pub(super) const OFF_RET: i32 = off(offset_of!(JitCtx, ret));
pub(super) const OFF_METER: i32 = off(offset_of!(JitCtx, meter));
/// Offset of the remaining allocation budget in a [`Meter`] (checked at
/// load time with the container layout, as `Meter` is not `repr(C)`).
pub(super) const METER_HEAP: i32 = off(offset_of!(Meter, heap));

// ---- `Value` layout (`repr(C, u8)`, see `value.rs`) ----

/// Size of a register slot.
pub(super) const SLOT: i32 = 24;
/// Offset of a word-sized payload (`int`, `float`, `entity`, heap
/// pointers) in a slot.
pub(super) const PAYLOAD: i32 = 8;
/// Offset of a `bool` payload in a slot.
pub(super) const PAYLOAD_BOOL: i32 = 8;
/// Offset of the first `f32` of a `vec2`, `vec3` or `quat` in a slot.
pub(super) const PAYLOAD_F32: i32 = 8;

pub(super) const TAG_UNIT: u8 = 0;
pub(super) const TAG_BOOL: u8 = 1;
pub(super) const TAG_INT: u8 = 2;
pub(super) const TAG_FLOAT: u8 = 3;
pub(super) const TAG_VEC2: u8 = 4;
pub(super) const TAG_VEC3: u8 = 5;
pub(super) const TAG_QUAT: u8 = 6;
pub(super) const TAG_ENTITY: u8 = 7;
/// Tags at or above this own a heap object (`Value::owns_heap`).
pub(super) const TAG_FIRST_HEAP: u8 = 8;
/// `Value::Array`.
pub(super) const TAG_ARRAY: u8 = 9;
/// `Value::Struct`.
pub(super) const TAG_STRUCT: u8 = 11;
/// `Value::Enum`.
pub(super) const TAG_ENUM: u8 = 12;
/// The highest tag of a valid `Value`: `Value::Enum` is its last
/// variant (`layout.rs` checks the enum tag).
pub(super) const TAG_LAST: u8 = TAG_ENUM;

const _: () = assert!(size_of::<Value>() == SLOT as usize);
const _: () = assert!(align_of::<Value>() == 8);

/// Reads the tag byte of a value.
fn tag_of(v: &Value) -> u8 {
    // SAFETY: `Value` is `repr(C, u8)`: its first byte is the discriminant,
    // always initialized; reading it through a `u8` pointer derived from a
    // shared reference is a valid read of initialized memory.
    unsafe { *std::ptr::from_ref(v).cast::<u8>() }
}

/// Reads `N` bytes of a value's payload, starting at byte `at`.
fn payload_of<const N: usize>(v: &Value, at: i32) -> [u8; N] {
    let mut out = [0u8; N];
    let at = at as usize;
    assert!(at + N <= SLOT as usize);
    // SAFETY: only called (below) for variants whose payload is `N` bytes
    // of plain data starting at `at` (the layout this function checks), so
    // the bytes read are initialized and inside the 24-byte value (asserted
    // above).
    unsafe {
        std::ptr::copy_nonoverlapping(
            std::ptr::from_ref(v).cast::<u8>().add(at),
            out.as_mut_ptr(),
            N,
        );
    }
    out
}

/// Checks the layout facts above against the compiled `Value` type.
pub(super) fn layout_matches() -> bool {
    use glam::{Vec2, Vec3};
    let checks = [
        (Value::Unit, TAG_UNIT),
        (Value::Bool(true), TAG_BOOL),
        (Value::Int(1), TAG_INT),
        (Value::Float(1.0), TAG_FLOAT),
        (Value::Vec2(Vec2::ONE), TAG_VEC2),
        (Value::Vec3(Vec3::ONE), TAG_VEC3),
        (Value::Quat(crate::value::PackedQuat::IDENTITY), TAG_QUAT),
        (Value::Entity(1), TAG_ENTITY),
        (Value::str("x"), 8),
        (Value::array(Vec::new()), 9),
        (Value::empty_map(), 10),
    ];

    if !checks
        .iter()
        .all(|(v, t)| tag_of(v) == *t && v.owns_heap() == (*t >= TAG_FIRST_HEAP))
    {
        return false;
    }
    let int = Value::Int(-0x0123_4567_89ab_cdef);
    let entity = Value::Entity(0x0123_4567_89ab_cdef);
    let v2 = Value::Vec2(Vec2::new(-0.5, 7.0));
    let float = Value::Float(-2.5);
    let b = Value::Bool(true);
    let v3 = Value::Vec3(Vec3::new(1.5, -2.0, 3.25));
    let q = Value::Quat(crate::value::PackedQuat {
        x: 1.0,
        y: 2.0,
        z: 3.0,
        w: 4.0,
    });
    let f32s = |bytes: [u8; 16]| -> [f32; 4] {
        let mut out = [0f32; 4];
        let (chunks, _) = bytes.as_chunks::<4>();
        for (o, c) in out.iter_mut().zip(chunks) {
            *o = f32::from_le_bytes(*c);
        }
        out
    };
    i64::from_ne_bytes(payload_of::<8>(&int, PAYLOAD)) == -0x0123_4567_89ab_cdef
        && f64::from_ne_bytes(payload_of::<8>(&float, PAYLOAD)) == -2.5
        && u64::from_ne_bytes(payload_of::<8>(&entity, PAYLOAD)) == 0x0123_4567_89ab_cdef
        && payload_of::<1>(&b, PAYLOAD_BOOL) == [1]
        && f32s({
            let p = payload_of::<8>(&v2, PAYLOAD_F32);
            let mut a = [0u8; 16];
            a[..8].copy_from_slice(&p);
            a
        })[..2]
            == [-0.5, 7.0]
        && f32s({
            let p = payload_of::<12>(&v3, PAYLOAD_F32);
            let mut a = [0u8; 16];
            a[..12].copy_from_slice(&p);
            a
        })[..3]
            == [1.5, -2.0, 3.25]
        && f32s(payload_of::<16>(&q, PAYLOAD_F32)) == [1.0, 2.0, 3.0, 4.0]
}

#[cfg(test)]
mod tests {
    #[test]
    fn value_layout_matches_the_jit_constants() {
        assert!(super::layout_matches());
    }
}
